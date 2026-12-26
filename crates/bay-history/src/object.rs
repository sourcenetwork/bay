use crate::{Result, check, disk};
use fastcdc::v2020::StreamCDC;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Seek, Take, Write};
use std::path::Path;

const MIN: u32 = 64 << 10;
const AVERAGE: u32 = 256 << 10;
const MAX: u32 = 1 << 20;
const HEADER: usize = 13;
const RAW: u8 = 0;
const ZSTD: u8 = 1;

// File and encrypted-session chunks share a private directory, never an
// address. Keep the digest itself canonical in manifests and on verification.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Space {
    Files,
    Sessions,
}

impl Space {
    pub fn key(self, hash: &str) -> Cow<'_, str> {
        match self {
            Self::Files => Cow::Borrowed(hash),
            Self::Sessions => Cow::Owned(format!("session-{hash}")),
        }
    }
}

pub(crate) fn valid_object(key: &str) -> bool {
    disk::valid_hash(key.strip_prefix("session-").unwrap_or(key))
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Chunk {
    pub sha256: String,
    len: u32,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Content {
    pub size: u64,
    pub sha256: String,
    pub chunks: Vec<Chunk>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    #[default]
    Auto,
    Off,
}

impl Compression {
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Deduplication {
    #[default]
    Chunked,
    File,
}

impl Deduplication {
    pub fn is_chunked(&self) -> bool {
        *self == Self::Chunked
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Encoding {
    pub compression: Compression,
    pub deduplication: Deduplication,
}

#[derive(Clone, Copy)]
pub(crate) struct Destination<'a> {
    pub dir: &'a Path,
    pub encoding: Encoding,
}

enum Source<'a> {
    File(&'a mut File),
    Bytes(&'a [u8]),
}

pub(crate) struct Writer<'store> {
    directory: Option<Destination<'store>>,
    encoder: Option<zstd::bulk::Compressor<'static>>,
    small: Vec<u8>,
}

impl<'store> Writer<'store> {
    pub fn new(directory: Option<Destination<'store>>) -> Self {
        Self {
            directory,
            encoder: None,
            small: Vec::new(),
        }
    }

    pub fn capture(&mut self, file: &mut File, size: u64) -> Result<Content> {
        if size <= MAX as u64 {
            self.small.resize(size as usize, 0);
            file.read_exact(&mut self.small)?;
            let chunk = store(self.directory, &mut self.encoder, &self.small, Space::Files)?;
            return Ok(Content {
                size,
                sha256: chunk.sha256.clone(),
                chunks: vec![chunk],
            });
        }
        self.capture_large(Source::File(file), size)
    }

    fn capture_large(&mut self, mut source: Source<'_>, size: u64) -> Result<Content> {
        // Discover the address before staging anything: an unchanged large
        // file must not require enough free space for another copy.
        let content = match &mut source {
            Source::File(file) => self.scan_large(&mut **file, size)?,
            Source::Bytes(bytes) => self.scan_large(*bytes, size)?,
        };
        let Some(dest) = self
            .directory
            .filter(|d| content.packed(d.encoding.deduplication))
        else {
            return Ok(content);
        };
        let path = dest.dir.join(&content.sha256);
        if path.try_exists()? {
            return Ok(content);
        }

        let mut pack = disk::Pack::new(dest.dir)?;
        if let Source::File(file) = &mut source {
            file.rewind()?;
        }
        for chunk in &content.chunks {
            let len = chunk.len as usize;
            let raw = match &mut source {
                Source::File(file) => {
                    if self.small.len() < len {
                        self.small.resize(len, 0);
                    }
                    let raw = &mut self.small[..len];
                    file.read_exact(raw)?;
                    check(
                        disk::hash(raw) == chunk.sha256,
                        "file changed during capture",
                    )?;
                    &*raw
                }
                Source::Bytes(bytes) => {
                    let (raw, tail) = bytes.split_at(len);
                    *bytes = tail;
                    raw
                }
            };
            encode(
                raw,
                dest.encoding.compression,
                &mut self.encoder,
                FrameTarget::Pack(&mut pack),
            )?;
        }
        if let Source::File(file) = source {
            check(
                file.read(&mut [0])? == 0,
                "file size changed during capture",
            )?;
        }
        pack.finish(&path)?;
        Ok(content)
    }

    fn scan_large<R>(&mut self, file: R, size: u64) -> Result<Content>
    where
        R: Read,
    {
        let directory = self
            .directory
            .filter(|d| d.encoding.deduplication.is_chunked());
        let mut total = 0;
        let mut hash = Sha256::new();
        let mut chunks = Vec::new();
        for chunk in StreamCDC::new(file, MIN, AVERAGE, MAX) {
            let data = chunk?.data;
            total += data.len() as u64;
            check(total <= size, "file size changed during capture")?;
            hash.update(&data);
            chunks.push(store(directory, &mut self.encoder, &data, Space::Files)?);
        }
        check(total == size, "file size changed during capture")?;
        Ok(Content {
            size,
            sha256: format!("{:x}", hash.finalize()),
            chunks,
        })
    }
}

fn store(
    dir: Option<Destination<'_>>,
    encoder: &mut Option<zstd::bulk::Compressor<'static>>,
    raw: &[u8],
    space: Space,
) -> Result<Chunk> {
    let chunk = Chunk {
        sha256: disk::hash(raw),
        len: raw.len() as u32,
    };
    let Some(Destination { dir, encoding }) = dir else {
        return Ok(chunk);
    };
    let path = dir.join(space.key(&chunk.sha256).as_ref());
    // Reused objects are checked by the same read-back pass as new ones.
    if path.try_exists()? {
        return Ok(chunk);
    }
    encode(
        raw,
        encoding.compression,
        encoder,
        FrameTarget::Object(&path),
    )?;
    Ok(chunk)
}

enum FrameTarget<'a> {
    Object(&'a Path),
    Pack(&'a mut disk::Pack),
}

fn encode(
    raw: &[u8],
    compression: Compression,
    encoder: &mut Option<zstd::bulk::Compressor<'static>>,
    target: FrameTarget<'_>,
) -> Result<()> {
    let mut codec = RAW;
    let mut data = raw;
    let compressed;
    if compression.is_auto()
        && raw.len() > 48
        && ![
            b"PK\x03\x04".as_slice(),
            b"\x1f\x8b",
            b"\x89PNG",
            b"\xff\xd8\xff",
            b"\x28\xb5\x2f\xfd",
        ]
        .iter()
        .any(|magic| raw.starts_with(magic))
    {
        let compressor = match encoder {
            Some(c) => c,
            None => encoder.insert(zstd::bulk::Compressor::new(3)?),
        };
        compressed = compressor.compress(raw)?;
        if compressed.len() < raw.len() {
            codec = ZSTD;
            data = &compressed;
        }
    }
    let len = (raw.len() as u32).to_le_bytes();
    let stored = (data.len() as u32).to_le_bytes();
    let parts: &[&[u8]] = &[b"BAY1", &[codec], &len, &stored, data];
    match target {
        FrameTarget::Object(path) => disk::write_file(path, parts, false),
        FrameTarget::Pack(pack) => pack.append(parts),
    }
}

// An ordinary object contains exactly one frame. A packed file contains one
// per descriptor, including repeated chunks, in manifest order.
struct Frames {
    input: Take<File>,
    size: u64,
}

impl Frames {
    fn open(path: &Path, limit: u64) -> Result<Self> {
        let (file, size) = disk::open_file(path, limit)?;
        Ok(Self {
            input: file.take(size),
            size,
        })
    }

    fn read<'a>(&mut self, chunk: &Chunk, encoded: &'a mut Vec<u8>) -> Result<Cow<'a, [u8]>> {
        let mut header = [0; HEADER];
        self.input.read_exact(&mut header)?;
        let stored = u32::from_le_bytes(header[9..13].try_into().unwrap());
        check(
            &header[..4] == b"BAY1"
                && header[5..9] == chunk.len.to_le_bytes()
                && stored <= chunk.len,
            "bad checkpoint object header",
        )?;
        if encoded.len() < stored as usize {
            encoded.resize(stored as usize, 0);
        }
        let encoded = &mut encoded[..stored as usize];
        self.input.read_exact(encoded)?;
        let raw = match header[4] {
            RAW => Cow::Borrowed(&*encoded),
            ZSTD => {
                check(
                    stored < chunk.len
                        && zstd::zstd_safe::find_frame_compressed_size(encoded)
                            == Ok(encoded.len()),
                    "invalid Zstandard frame",
                )?;
                Cow::Owned(zstd::bulk::decompress(encoded, chunk.len as usize)?)
            }
            _ => return Err(crate::Error::Invalid("unknown checkpoint codec")),
        };
        check(
            raw.len() == chunk.len as usize && disk::hash(&raw) == chunk.sha256,
            "object checksum or length mismatch",
        )?;
        Ok(raw)
    }

    fn finish(&self) -> Result<()> {
        check(
            self.input.limit() == 0 && self.input.get_ref().metadata()?.len() == self.size,
            "history file changed during read or contains trailing data",
        )
    }
}

/// Framed ciphertext: magic followed by big-endian u32 lengths and opaque
/// payloads. The final payload authenticates the preceding ordered bytes.
pub const FRAMED_SESSION: &[u8] = b"BAY-AUTO\x02";

/// Return borrowed payloads, without interpreting the encryption format.
/// The caller must authenticate the entire sequence before using any record.
pub fn session_frames(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    let malformed = || crate::Error::Invalid("invalid encrypted session framing");
    let mut rest = bytes.strip_prefix(FRAMED_SESSION).ok_or_else(malformed)?;
    let mut frames = Vec::new();
    while !rest.is_empty() {
        let (length, tail) = rest.split_first_chunk::<4>().ok_or_else(malformed)?;
        let length = u32::from_be_bytes(*length) as usize;
        check(
            frames.len() < 1024 && (1..=MAX as usize - 4).contains(&length),
            "invalid encrypted session frame limit",
        )?;
        let (frame, tail) = tail.split_at_checked(length).ok_or_else(malformed)?;
        frames.push(frame);
        rest = tail;
    }
    check(frames.len() >= 2, "incomplete encrypted session")?;
    Ok(frames)
}

impl Content {
    pub(crate) fn capture_bytes(dest: Destination<'_>, bytes: &[u8]) -> Result<Self> {
        let dir = dest.dir;
        if bytes.len() > MAX as usize {
            let content =
                Writer::new(Some(dest)).capture_large(Source::Bytes(bytes), bytes.len() as u64)?;
            disk::private_dir(dir)?.sync_all()?;
            return Ok(content);
        }
        let chunk = store(Some(dest), &mut None, bytes, Space::Files)?;
        disk::private_dir(dir)?.sync_all()?;
        Ok(Self {
            size: bytes.len() as u64,
            sha256: chunk.sha256.clone(),
            chunks: vec![chunk],
        })
    }

    pub fn capture_ciphertext(dir: &Path, bytes: &[u8]) -> Result<Self> {
        let dest = Destination {
            dir,
            encoding: Encoding {
                compression: Compression::Off,
                ..Encoding::default()
            },
        };
        let capture = |raw: &[u8]| store(Some(dest), &mut None, raw, Space::Sessions);
        let chunks = if bytes.starts_with(FRAMED_SESSION) {
            let frames = session_frames(bytes)?;
            let mut chunks = Vec::with_capacity(frames.len() + 1);
            chunks.push(capture(FRAMED_SESSION)?);
            let mut offset = FRAMED_SESSION.len();
            for payload in frames {
                let end = offset + 4 + payload.len();
                chunks.push(capture(&bytes[offset..end])?);
                offset = end;
            }
            chunks
        } else {
            bytes
                .chunks(MAX as usize)
                .map(capture)
                .collect::<Result<Vec<_>>>()?
        };
        disk::private_dir(dir)?.sync_all()?;
        let sha256 = match chunks.as_slice() {
            [chunk] => chunk.sha256.clone(),
            _ => disk::hash(bytes),
        };
        Ok(Self {
            size: bytes.len() as u64,
            sha256,
            chunks,
        })
    }

    pub fn packed(&self, deduplication: Deduplication) -> bool {
        deduplication == Deduplication::File && self.size > MAX as u64
    }

    pub fn stream<W>(&self, dir: &Path, deduplication: Deduplication, out: W) -> Result<()>
    where
        W: Write,
    {
        if !self.packed(deduplication) {
            return self.stream_from(dir, Space::Files, out);
        }
        check(
            disk::valid_hash(&self.sha256),
            "invalid packed file address",
        )?;
        let headers = (self.chunks.len() as u64).saturating_mul(HEADER as u64);
        let pack = Frames::open(&dir.join(&self.sha256), self.size.saturating_add(headers))?;
        self.stream_chunks(dir, Space::Files, Some(pack), out)
    }

    pub fn stream_from<W>(&self, dir: &Path, space: Space, out: W) -> Result<()>
    where
        W: Write,
    {
        self.stream_chunks(dir, space, None, out)
    }

    fn stream_chunks<W>(
        &self,
        dir: &Path,
        space: Space,
        mut pack: Option<Frames>,
        mut out: W,
    ) -> Result<()>
    where
        W: Write,
    {
        check(!self.chunks.is_empty(), "missing file content")?;
        let mut encoded = Vec::new();
        let packed = pack.is_some();
        let mut hash = Sha256::new();
        let mut remaining = self.size;
        // Adjacent references to the same immutable object need one verified
        // read, but every occurrence contributes to the ordered file digest.
        for run in self.chunks.chunk_by(|a, b| !packed && a == b) {
            let chunk = &run[0];
            check(
                disk::valid_hash(&chunk.sha256) && chunk.len <= MAX,
                "invalid chunk address or length",
            )?;
            let length = (chunk.len as u64)
                .checked_mul(run.len() as u64)
                .ok_or(crate::Error::Invalid("invalid chunk lengths"))?;
            check(
                (chunk.len > 0 || self.size == 0 && self.chunks.len() == 1) && length <= remaining,
                "invalid chunk lengths",
            )?;
            let mut single;
            let frames = if let Some(pack) = &mut pack {
                pack
            } else {
                single = Frames::open(
                    &dir.join(space.key(&chunk.sha256).as_ref()),
                    HEADER as u64 + chunk.len as u64,
                )?;
                &mut single
            };
            let raw = frames.read(chunk, &mut encoded)?;
            if !packed {
                frames.finish()?;
            }
            for _ in run {
                if self.chunks.len() > 1 {
                    hash.update(&raw);
                }
                out.write_all(&raw)?;
            }
            remaining -= length;
        }
        if let Some(pack) = pack {
            pack.finish()?;
        }
        let valid = if self.chunks.len() == 1 {
            self.sha256 == self.chunks[0].sha256
        } else {
            format!("{:x}", hash.finalize()) == self.sha256
        };
        check(
            remaining == 0 && valid,
            "reconstructed file checksum or length mismatch",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io;
    use std::os::unix::fs::MetadataExt;

    fn destination(dir: &Path, compression: Compression) -> Destination<'_> {
        Destination {
            dir,
            encoding: Encoding {
                compression,
                deduplication: Deduplication::File,
            },
        }
    }

    #[test]
    fn file_dedup_keeps_descriptors_and_reuses_the_whole_object() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("objects");
        disk::mkdir(&dir)?;
        let path = tmp.path().join("source");
        let mut data = vec![42; 2 * MAX as usize];
        data.push(7);
        fs::write(&path, &data)?;
        let size = data.len() as u64;
        let expected = Writer::new(None).capture(&mut File::open(&path)?, size)?;
        let mut writer = Writer::new(Some(destination(&dir, Compression::Off)));
        let saved = writer.capture(&mut File::open(path)?, size)?;
        assert_eq!(saved, expected);
        let object = dir.join(&saved.sha256);
        let stored = object.metadata()?;
        assert_eq!(stored.len(), size + (saved.chunks.len() * HEADER) as u64);
        assert_eq!(stored.mode() & 0o777, 0o400);
        let again = Content::capture_bytes(destination(&dir, Compression::Auto), &data)?;
        assert_eq!(again, saved);
        assert_eq!(object.metadata()?.ino(), stored.ino());
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        let mut restored = Vec::new();
        saved.stream(&dir, Deduplication::File, &mut restored)?;
        assert_eq!(restored, data);

        let small = &data[..MAX as usize];
        let ordinary = Content::capture_bytes(destination(&dir, Compression::Auto), small)?;
        restored.clear();
        ordinary.stream(&dir, Deduplication::Chunked, &mut restored)?;
        assert_eq!(restored, small);
        Ok(())
    }

    #[test]
    fn packed_frames_require_exact_order_lengths_and_end_of_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("objects");
        disk::mkdir(&dir)?;
        let mut data = vec![0; MAX as usize];
        data.extend_from_slice(b"tail");
        let mut content = Content::capture_bytes(destination(&dir, Compression::Auto), &data)?;
        let path = dir.join(&content.sha256);
        let mut encoded = fs::read(&path)?;
        assert!(encoded.len() < data.len());
        let verify = |c: &Content| c.stream(&dir, Deduplication::File, io::sink());
        verify(&content)?;
        content.chunks.reverse();
        assert!(verify(&content).is_err());
        content.chunks.reverse();
        let alias = tmp.path().join("alias");
        fs::hard_link(&path, &alias)?;
        assert!(verify(&content).is_err());
        fs::remove_file(alias)?;

        let reject = |parts: &[&[u8]]| -> Result<()> {
            fs::remove_file(&path)?;
            disk::write_file(&path, parts, false)?;
            assert!(verify(&content).is_err());
            Ok(())
        };
        reject(&[&encoded, b"x"])?;
        reject(&[&encoded[..encoded.len() - 1]])?;
        *encoded.last_mut().unwrap() ^= 1;
        reject(&[&encoded])?;
        *encoded.last_mut().unwrap() ^= 1;
        encoded[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        reject(&[&encoded])?;
        Ok(())
    }

    #[test]
    fn packed_capture_rejects_short_or_growing_input_without_staging() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut file = tempfile::tempfile()?;
        let size = MAX as u64 + 2;
        file.set_len(size)?;
        let mut writer = Writer::new(Some(destination(tmp.path(), Compression::Off)));
        assert!(writer.capture(&mut file, size + 1).is_err());
        file.rewind()?;
        assert!(writer.capture(&mut file, size - 1).is_err());
        assert_eq!(fs::read_dir(tmp.path())?.count(), 0);
        Ok(())
    }
}
