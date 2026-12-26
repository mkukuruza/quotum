//! File access that never follows a planted symlink, never blocks on a FIFO,
//! and never re-resolves a name it already validated.
//!
//! Reads: open once with `O_NOFOLLOW|O_NONBLOCK`, `fstat` that descriptor,
//! read at most `max + 1` bytes from it. Writes: unpredictable temporary
//! created `O_EXCL|O_NOFOLLOW` at 0600, `fsync`, `rename`.

use crate::error::{QuotumError, Result};
use rustix::fs::{
    AtFlags, CWD, FileType, FlockOperation, Mode, OFlags, flock, fstat, fsync, open, statat,
};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn errno(err: rustix::io::Errno) -> io::Error {
    io::Error::from(err)
}

pub fn read_regular_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| QuotumError::io_at(path, errno(e)))?;
    let st = fstat(&fd).map_err(|e| QuotumError::io_at(path, errno(e)))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(QuotumError::UnsafePath {
            path: path.to_path_buf(),
            reason: "not a regular file",
        });
    }
    if st.st_uid != euid() {
        return Err(QuotumError::UnsafePath {
            path: path.to_path_buf(),
            reason: "owned by another user",
        });
    }
    let mut out = Vec::new();
    File::from(fd)
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| QuotumError::io_at(path, e))?;
    if out.len() > max_bytes {
        return Err(QuotumError::BodyTooLarge);
    }
    Ok(out)
}

/// A directory only this user can write, created 0700 when missing. A
/// symlink in its place is refused, not repaired.
pub(crate) fn ensure_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| QuotumError::io_at(path, e))?;
    let st = statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| QuotumError::io_at(path, errno(e)))?;
    let unsafe_dir = |reason| QuotumError::UnsafePath {
        path: path.to_path_buf(),
        reason,
    };
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
        return Err(unsafe_dir("not a real directory"));
    }
    if st.st_uid != euid() {
        return Err(unsafe_dir("owned by another user"));
    }
    if st.st_mode & 0o022 != 0 {
        return Err(unsafe_dir("writable by group or others"));
    }
    Ok(())
}

fn random_u64() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub fn write_atomic_private(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(QuotumError::UnsafePath {
        path: path.to_path_buf(),
        reason: "no parent directory",
    })?;
    ensure_private_dir(parent)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(QuotumError::UnsafePath {
            path: path.to_path_buf(),
            reason: "file name is not UTF-8",
        })?;
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for _ in 0..8 {
        let nonce = random_u64().map_err(|e| QuotumError::io_at(path, e))?;
        let tmp: PathBuf = parent.join(format!(".{name}.{nonce:016x}.tmp"));
        let created = open(
            &tmp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        );
        let fd = match created {
            Ok(fd) => fd,
            Err(e) if e == rustix::io::Errno::EXIST => {
                last = errno(e);
                continue;
            }
            Err(e) => return Err(QuotumError::io_at(&tmp, errno(e))),
        };
        let finished = (|| -> io::Result<()> {
            let mut file = File::from(fd);
            file.write_all(data)?;
            file.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if let Err(e) = finished {
            let _ = std::fs::remove_file(&tmp);
            return Err(QuotumError::io_at(path, e));
        }
        if let Ok(dir) = open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            // korsai-ignore[silent-error]: the rename already happened; syncing the directory only narrows a crash window
            let _ = fsync(&dir);
        }
        return Ok(());
    }
    Err(QuotumError::io_at(path, last))
}

/// Exclusive advisory lock, released when dropped.
pub struct FileLock {
    _fd: OwnedFd,
}

impl FileLock {
    pub fn acquire(path: &Path, timeout: Duration) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let fd = open(
            path,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|e| QuotumError::io_at(path, errno(e)))?;
        let st = fstat(&fd).map_err(|e| QuotumError::io_at(path, errno(e)))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_uid != euid() {
            return Err(QuotumError::UnsafePath {
                path: path.to_path_buf(),
                reason: "lock file is not ours",
            });
        }
        let start = Instant::now();
        loop {
            match flock(&fd, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Self { _fd: fd }),
                Err(e) if e == rustix::io::Errno::WOULDBLOCK => {
                    if start.elapsed() >= timeout {
                        return Err(QuotumError::io_at(
                            path,
                            io::Error::from(io::ErrorKind::TimedOut),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(QuotumError::io_at(path, errno(e))),
            }
        }
    }
}
