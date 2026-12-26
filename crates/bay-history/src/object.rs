use crate::{Result, check, disk};
use fastcdc::v2020::StreamCDC;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs::File;
use std::io::{Read, Write};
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

#[derive(Clone, Copy)]
pub(crate) struct Destination<'a> {
    pub dir: &'a Path,
    pub compression: Compression,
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
        self.capture_large(file, size)
    }

    fn capture_large<R>(&mut self, file: R, size: u64) -> Result<Content>
    where
        R: Read,
    {
        let mut total = 0;
        let mut hash = Sha256::new();
        let mut chunks = Vec::new();
        for chunk in StreamCDC::new(file, MIN, AVERAGE, MAX) {
            let data = chunk?.data;
            total += data.len() as u64;
            hash.update(&data);
            chunks.push(store(
                self.directory,
                &mut self.encoder,
                &data,
                Space::Files,
            )?);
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
    let Some(Destination { dir, compression }) = dir else {
        return Ok(chunk);
    };
    let path = dir.join(space.key(&chunk.sha256).as_ref());
    // Reused objects are checked by the same read-back pass as new ones.
    if path.try_exists()? {
        return Ok(chunk);
    }
    let mut codec = RAW;
    let mut data = raw;
    let compressed;
    if space == Space::Files
        && compression.is_auto()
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
    let stored = (data.len() as u32).to_le_bytes();
    disk::write_file(
        &path,
        &[b"BAY1", &[codec], &chunk.len.to_le_bytes(), &stored, data],
        false,
    )?;
    Ok(chunk)
}

impl Chunk {
    fn read(&self, dir: &Path, space: Space) -> Result<Vec<u8>> {
        check(
            disk::valid_hash(&self.sha256) && self.len <= MAX,
            "invalid chunk address or length",
        )?;
        let bytes = disk::read_file(
            &dir.join(space.key(&self.sha256).as_ref()),
            HEADER + self.len as usize,
        )?;
        check(
            bytes.len() >= HEADER
                && &bytes[..4] == b"BAY1"
                && bytes[5..9] == self.len.to_le_bytes()
                && bytes[9..13] == ((bytes.len() - HEADER) as u32).to_le_bytes(),
            "bad checkpoint object header",
        )?;
        let encoded = &bytes[HEADER..];
        let (data, offset) = match bytes[4] {
            RAW => (bytes, HEADER),
            ZSTD => {
                check(
                    encoded.len() < self.len as usize
                        && zstd::zstd_safe::find_frame_compressed_size(encoded)
                            == Ok(encoded.len()),
                    "invalid Zstandard frame",
                )?;
                (zstd::bulk::decompress(encoded, self.len as usize)?, 0)
            }
            _ => return Err(crate::Error::Invalid("unknown checkpoint codec")),
        };
        let raw = &data[offset..];
        check(
            raw.len() == self.len as usize && disk::hash(raw) == self.sha256,
            "object checksum or length mismatch",
        )?;
        Ok(data)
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
            let content = Writer::new(Some(dest)).capture_large(bytes, bytes.len() as u64)?;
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
            compression: Compression::Off,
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

    pub fn stream<W>(&self, dir: &Path, out: W) -> Result<()>
    where
        W: Write,
    {
        self.stream_from(dir, Space::Files, out)
    }

    pub fn stream_from<W>(&self, dir: &Path, space: Space, mut out: W) -> Result<()>
    where
        W: Write,
    {
        check(!self.chunks.is_empty(), "missing file content")?;
        let mut hash = Sha256::new();
        let mut remaining = self.size;
        // Adjacent references to the same immutable object need one verified
        // read, but every occurrence contributes to the ordered file digest.
        for run in self.chunks.chunk_by(PartialEq::eq) {
            let chunk = &run[0];
            let length = (chunk.len as u64)
                .checked_mul(run.len() as u64)
                .ok_or(crate::Error::Invalid("invalid chunk lengths"))?;
            check(
                (chunk.len > 0 || self.size == 0 && self.chunks.len() == 1) && length <= remaining,
                "invalid chunk lengths",
            )?;
            let bytes = chunk.read(dir, space)?;
            let raw = &bytes[bytes.len() - chunk.len as usize..];
            for _ in run {
                if self.chunks.len() > 1 {
                    hash.update(raw);
                }
                out.write_all(raw)?;
            }
            remaining -= length;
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
