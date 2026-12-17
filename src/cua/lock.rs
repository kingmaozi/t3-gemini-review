use super::{remaining, timing};
use crate::{
    Error, Result,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub struct FileLock {
    path: PathBuf,
    file: File,
}

pub type DispatchLock = FileLock;
pub type SlotLock = FileLock;

fn owns(path: &Path, file: &File) -> io::Result<bool> {
    let held = file.metadata()?;
    Ok(fs::symlink_metadata(path)
        .is_ok_and(|current| (held.dev(), held.ino()) == (current.dev(), current.ino())))
}

// A reaper that opened the old inode must never unlink its successor.
fn remove_owned(path: &Path, file: &File) -> io::Result<()> {
    if owns(path, file)? {
        fs::remove_file(path)?;
    }
    Ok(())
}
impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = remove_owned(&self.path, &self.file);
    }
}
fn dead(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 probes a positive PID without delivering any signal.
    unsafe {
        libc::kill(pid, 0) == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn recover(path: &Path, stale: Duration) -> Result<bool> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Err(Error(5, "INVALID_DISPATCH_LOCK")),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Error(5, "INVALID_DISPATCH_LOCK"));
    }
    let owner: Value = serde_json::from_reader((&file).take(4096)).unwrap_or(Value::Null);
    let age = match owner["createdAtMs"]
        .as_u64()
        .or_else(|| owner["createdAt"].as_u64())
    {
        Some(ms) => Duration::from_millis(now().saturating_sub(ms)),
        None => meta.modified()?.elapsed().unwrap_or_default(),
    };
    if age > stale
        || owner["pid"]
            .as_i64()
            .and_then(|pid| i32::try_from(pid).ok())
            .is_some_and(dead)
    {
        // Never wait on another reaper beyond the caller's lock deadline.
        match file.try_lock() {
            Ok(()) => remove_owned(path, &file)?,
            Err(fs::TryLockError::WouldBlock) => return Ok(false),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        return Ok(true);
    }
    Ok(false)
}

fn acquire_any(paths: &[PathBuf], id: &str, deadline: Instant, timeout: Error) -> Result<FileLock> {
    let stale = timing("LOCK_STALE", 60000)?;
    loop {
        let mut retry = false;
        for path in paths {
            if Instant::now() >= deadline {
                return Err(timeout);
            }
            let file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(path)
            {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    retry |= recover(path, stale)?;
                    continue;
                }
                Err(_) => return Err(Error(5, "INVALID_DISPATCH_LOCK")),
            };
            // Keep the advisory lock throughout ownership. A review can legitimately
            // outlast LOCK_STALE, which only permits reclaiming unheld files.
            match file.try_lock() {
                Ok(()) => (),
                Err(fs::TryLockError::WouldBlock) => {
                    retry = true;
                    continue;
                }
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
            if !owns(path, &file)? {
                retry = true;
                continue;
            }
            let mut guard = FileLock {
                path: path.clone(),
                file,
            };
            let owner = json!({"pid":std::process::id(),"taskId":id,"createdAtMs":now()});
            guard.file.write_all(&serde_json::to_vec(&owner)?)?;
            return Ok(guard);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timeout);
        }
        if !retry {
            thread::sleep(left.min(Duration::from_millis(50)));
            if Instant::now() >= deadline {
                return Err(timeout);
            }
        }
    }
}

const DEFAULT_MAX_CONCURRENT: usize = 8;
pub fn acquire_slot(
    store: &Store,
    id: &str,
    deadline: Instant,
    concurrent: Option<usize>,
) -> Result<(SlotLock, usize)> {
    let count = match env::var("T3_GEMINI_REVIEW_MAX_CONCURRENT") {
        Err(env::VarError::NotPresent) => concurrent.unwrap_or(DEFAULT_MAX_CONCURRENT),
        value => value
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| (1..=16).contains(n))
            .ok_or(Error(2, "INVALID_CONCURRENCY"))?,
    };
    let dir = store.home.join("slots");
    store::private_dir(&dir)?;
    let paths: Vec<_> = (0..count)
        .map(|n| dir.join(format!("slot-{n}.lock")))
        .collect();
    let guard = acquire_any(&paths, id, deadline, Error(4, "REVIEW_TIMEOUT"))?;
    let index = paths
        .iter()
        .position(|p| p == &guard.path)
        .ok_or(Error(2, "INVALID_SLOT"))?;
    Ok((guard, index))
}

pub fn acquire_dispatch(store: &Store, id: &str, deadline: Instant) -> Result<DispatchLock> {
    let left = remaining(deadline)?;
    let wait = timing("LOCK_TIMEOUT", left.as_millis() as u64 + 1)?;
    let (until, error) = if wait < left {
        (
            deadline.min(Instant::now() + wait),
            Error(4, "DISPATCH_LOCK_TIMEOUT"),
        )
    } else {
        (deadline, Error(4, "REVIEW_TIMEOUT"))
    };
    let guard = acquire_any(&[store.home.join("dispatch.lock")], id, until, error)?;
    // A persistent generation marker avoids relying on filesystem mtime granularity.
    store::atomic(&store.home.join("current"), id.as_bytes())?;
    Ok(guard)
}
pub fn current(store: &Store, id: &str) -> bool {
    !store.home.join("dispatch.lock").exists()
        && fs::read(store.home.join("current")).is_ok_and(|s| s == id.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_guard_survives_expiry_and_preserves_successor() -> Result<()> {
        let path = store::Temp(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(store::nonce()?),
        );
        let guard = acquire_any(
            std::slice::from_ref(&path.0),
            "slot-owner",
            Instant::now() + Duration::from_secs(1),
            Error(4, "REVIEW_TIMEOUT"),
        )?;
        fs::write(&path.0, br#"{"createdAtMs":1}"#)?;
        assert!(!recover(&path.0, Duration::ZERO)?);
        store::atomic(&path.0, b"successor")?;
        drop(guard);
        assert_eq!(fs::read(&path.0)?, b"successor");
        Ok(())
    }
}
