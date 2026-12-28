//! Single-instance lock for a Freeside core.
//!
//! One Freeside process supervises one Splash instance and owns the state
//! directory (`stateFile` parent). The lock file there is held with an
//! advisory `flock` for the lifetime of the process, so a second core
//! started with the same configuration exits cleanly before touching the
//! running instance. Stale files from crashes are harmless: the kernel
//! releases the lock with the process, and the next start overwrites it.

use anyhow::{Context, Result, bail};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

const LOCK_FILE: &str = "freeside.lock";

/// A held single-instance lock. Dropping it closes the file and releases it.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Acquires the lock in `state_dir`, creating the directory if needed.
    pub fn acquire(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)
            .with_context(|| format!("cannot create state directory {}", state_dir.display()))?;
        let path = state_dir.join(LOCK_FILE);
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&path)
            .with_context(|| format!("cannot open instance lock {}", path.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("cannot set permissions on {}", path.display()))?;
        }
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if matches!(
                error.raw_os_error(),
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
            ) {
                let owner = read_pid(&path);
                match owner {
                    Some(pid) => bail!(
                        "another Freeside instance is already running for {} (pid {pid}, lock {})",
                        state_dir.display(),
                        path.display()
                    ),
                    None => bail!(
                        "another Freeside instance is already running for {} (lock {})",
                        state_dir.display(),
                        path.display()
                    ),
                }
            }
            return Err(error)
                .with_context(|| format!("cannot lock instance lock {}", path.display()));
        }
        let pid = std::process::id();
        file.set_len(0)
            .with_context(|| format!("cannot truncate instance lock {}", path.display()))?;
        file.seek(SeekFrom::Start(0))
            .with_context(|| format!("cannot seek instance lock {}", path.display()))?;
        writeln!(file, "{pid}")
            .with_context(|| format!("cannot write instance lock {}", path.display()))?;
        file.flush()
            .with_context(|| format!("cannot flush instance lock {}", path.display()))?;
        Ok(Self { _file: file, path })
    }

    /// The lock file, for diagnostics and logging.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Returns the PID of the Freeside server holding the instance lock in
/// `state_dir`, or `None` when no server is running (including stale lock
/// files). The lock is probed with a non-blocking `flock`.
pub fn running_pid(state_dir: &Path) -> Result<Option<u32>> {
    let path = state_dir.join(LOCK_FILE);
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("open instance lock {}", path.display()));
        }
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        // No running server holds the lock; release it immediately.
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        return Ok(None);
    }
    let error = std::io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    ) {
        return Ok(read_pid(&path));
    }
    Err(error).with_context(|| format!("probe instance lock {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_for_the_same_state_directory_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let first = InstanceLock::acquire(dir.path()).unwrap();
        assert_eq!(first.path(), dir.path().join(LOCK_FILE));
        let pid: u32 = fs::read_to_string(first.path())
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(pid, std::process::id());

        let err = InstanceLock::acquire(dir.path()).unwrap_err().to_string();
        assert!(err.contains("already running"), "unexpected error: {err}");
        assert!(
            err.contains(&format!("pid {pid}")),
            "unexpected error: {err}"
        );
        assert!(dir.path().join(LOCK_FILE).is_file());
    }

    #[test]
    fn lock_is_released_when_the_guard_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        {
            let _first = InstanceLock::acquire(dir.path()).unwrap();
        }
        let second = InstanceLock::acquire(dir.path()).unwrap();
        assert_eq!(second.path(), dir.path().join(LOCK_FILE));
    }

    #[test]
    fn stale_lock_file_does_not_block_a_new_instance() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(LOCK_FILE), "999999\n").unwrap();
        let lock = InstanceLock::acquire(dir.path()).unwrap();
        assert_eq!(
            fs::read_to_string(lock.path()).unwrap().trim(),
            std::process::id().to_string()
        );
    }
}
