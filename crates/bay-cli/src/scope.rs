use crate::{Error, Result, store};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn wait_for(path: &Path, event: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !fs::read_to_string(path.join("cgroup.events"))?
        .lines()
        .any(|line| line == event)
    {
        require!(Instant::now() < deadline, "cannot verify cgroup {event}");
        thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

// An opt-in systemd scope splits controllers from work so the kernel can
// delegate memory to a populated session's descendants. Never climb from
// an ordinary service or select a sibling based on its name alone.
fn work_parent(parent: &Path) -> Result<PathBuf> {
    require!(
        !parent
            .components()
            .any(|c| c == std::path::Component::ParentDir),
        "invalid delegated cgroup"
    );
    let Some(unit) = parent.parent().filter(|_| parent.ends_with("bay-control")) else {
        return Ok(parent.to_owned());
    };
    let Some(nonce) = unit
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("bay-meter-"))
        .and_then(|s| s.strip_suffix(".scope"))
    else {
        return Ok(parent.to_owned());
    };
    require!(
        Uuid::parse_str(nonce).is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == nonce),
        "invalid Bay delegation identity"
    );
    let work = unit.join("bay-work");
    for dir in [unit, parent, work.as_path()] {
        use std::os::unix::fs::MetadataExt;
        let meta = dir.symlink_metadata()?;
        require!(
            meta.is_dir() && meta.uid() == rustix::process::getuid().as_raw(),
            "untrusted Bay delegation"
        );
    }
    for dir in [unit, work.as_path()] {
        require!(
            fs::read_to_string(dir.join("cgroup.subtree_control"))?
                .split_whitespace()
                .any(|v| v == "memory"),
            "missing Bay memory delegation"
        );
    }
    for (file, expected) in [
        ("memory.max", "max"),
        ("memory.high", "max"),
        ("memory.swap.max", "max"),
        ("pids.max", "max"),
        ("cpu.max", "max"),
        ("io.max", ""),
    ] {
        match fs::read_to_string(parent.join(file)) {
            Ok(limit) => require!(
                limit.split_whitespace().next().unwrap_or("") == expected,
                "set shared limits on the Bay scope, not its controller leaf"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(work)
}

/// The controller is outside this private cgroup. Only its own children join.
pub(crate) struct Scope {
    dir: PathBuf,
    pub(crate) directory: File,
    pub(crate) epoch: Uuid,
    record: PathBuf,
}
impl Scope {
    pub(crate) fn path(&self) -> &Path {
        &self.dir
    }
    pub fn reconcile(ws: &Path) -> Result<()> {
        Self::retire(ws, false)
    }
    pub(crate) fn reconcile_shutdown(ws: &Path) -> Result<()> {
        Self::retire(ws, true)
    }
    pub(crate) fn recorded_epoch(ws: &Path) -> Result<Uuid> {
        Self::recorded(&ws.join("scope")).map(|(_, epoch)| epoch)
    }
    fn recorded(record: &Path) -> Result<(PathBuf, Uuid)> {
        let old = PathBuf::from(store::read(record)?);
        let id = old
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("bay-"));
        let epoch = id
            .and_then(|s| Uuid::parse_str(s).ok())
            .filter(|uuid| uuid.get_version_num() == 4 && Some(uuid.to_string().as_str()) == id)
            .ok_or_else(|| Error::Refused("invalid previous scope".into()))?;
        require!(
            old.starts_with("/sys/fs/cgroup")
                && !old
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "invalid previous scope"
        );
        Ok((old, epoch))
    }
    fn retire(ws: &Path, draining: bool) -> Result<()> {
        let record = ws.join("scope");
        let old = match Self::recorded(&record) {
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?.0,
        };
        if old.try_exists()? {
            if draining {
                wait_for(&old, "populated 0")?;
            } else {
                require!(
                    fs::read_to_string(old.join("cgroup.events"))?
                        .lines()
                        .any(|line| line == "populated 0"),
                    "previous run has surviving tasks; reconcile it first"
                );
            }
            fs::remove_dir(old)?;
        }
        fs::remove_file(&record)?;
        Ok(())
    }
    pub fn create(ws: &Path) -> Result<Self> {
        let record = ws.join("scope");
        let current = fs::read_to_string("/proc/self/cgroup")?;
        let parent = current
            .trim()
            .strip_prefix("0::/")
            .ok_or_else(|| Error::Refused("unified cgroup v2 required".into()))?;
        let epoch = Uuid::new_v4();
        let parent = work_parent(&Path::new("/sys/fs/cgroup").join(parent))?;
        let dir = parent.join(format!("bay-{epoch}"));
        fs::create_dir(&dir).map_err(|e| {
            Error::Refused(format!(
                "delegated cgroup v2 required ({e}); launch from a delegated systemd user scope"
            ))
        })?;
        let directory = File::open(&dir).inspect_err(|_| {
            let _ = fs::remove_dir(&dir);
        })?;
        let scope = Self {
            dir,
            directory,
            epoch,
            record,
        };
        scope.write("cgroup.freeze", b"0")?;
        OpenOptions::new()
            .write(true)
            .open(scope.dir.join("cgroup.kill"))?;
        store::put(&scope.record, scope.dir.as_os_str().as_encoded_bytes())?;
        Ok(scope)
    }
    fn write(&self, key: &str, value: &[u8]) -> Result<()> {
        fs::write(self.dir.join(key), value)?;
        Ok(())
    }
    pub fn join(&self, command: &mut Command) -> Result<()> {
        let group = File::options()
            .write(true)
            .open(self.dir.join("cgroup.procs"))?;
        // SAFETY: Only an async-signal-safe write between fork and exec. The
        // captured file stays open through the write and closes on exec.
        unsafe {
            command.pre_exec(move || {
                if libc::write(group.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
    pub(crate) fn account(&self, usage: &mut bay_execution::Usage) {
        usage.cpu_us = fs::read_to_string(self.dir.join("cpu.stat"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|line| line.strip_prefix("usage_usec ")?.parse().ok())
            });
        usage.peak_bytes = fs::read_to_string(self.dir.join("memory.peak"))
            .ok()
            .and_then(|s| s.trim().parse().ok());
    }
    pub(crate) fn verified_empty(&self) -> bool {
        fs::read_to_string(self.dir.join("cgroup.events"))
            .is_ok_and(|events| events.lines().any(|line| line == "populated 0"))
    }

    pub fn freeze(&self) -> Result<()> {
        self.write("cgroup.freeze", b"1")?;
        if let Err(e) = wait_for(&self.dir, "frozen 1") {
            self.thaw()?;
            return Err(e);
        }
        Ok(())
    }
    pub fn thaw(&self) -> Result<()> {
        self.write("cgroup.freeze", b"0")
    }
    pub fn clear(&self) -> Result<()> {
        self.write("cgroup.kill", b"1")?;
        wait_for(&self.dir, "populated 0")
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        if self.clear().is_ok() && fs::remove_dir(&self.dir).is_ok() {
            let _ = fs::remove_file(&self.record);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_complete_delegations_can_use_a_sibling_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let ordinary = tmp.path().join("other.scope/bay-control");
        assert_eq!(work_parent(&ordinary).unwrap(), ordinary);
        let malformed = tmp.path().join("bay-meter-bad.scope/bay-control");
        assert!(work_parent(&malformed).is_err());
        let unit = tmp
            .path()
            .join(format!("bay-meter-{}.scope", Uuid::new_v4()));
        let control = unit.join("bay-control");
        let work = unit.join("bay-work");
        fs::create_dir_all(&control).unwrap();
        assert!(work_parent(&control).is_err());
        fs::create_dir(&work).unwrap();
        fs::write(unit.join("cgroup.subtree_control"), "cpu memory").unwrap();
        fs::write(work.join("cgroup.subtree_control"), "cpu").unwrap();
        assert!(work_parent(&control).is_err());
        fs::write(work.join("cgroup.subtree_control"), "cpu memory").unwrap();
        fs::write(control.join("memory.max"), "1048576").unwrap();
        assert!(work_parent(&control).is_err());
        fs::write(control.join("memory.max"), "max").unwrap();
        assert_eq!(work_parent(&control).unwrap(), work);
    }
}
