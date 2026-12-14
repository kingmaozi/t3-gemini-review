use super::timing;
use crate::{
    Error, Result,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub struct DispatchLock {
    path: PathBuf,
    file: File,
}

// Only serialize inode comparison and removal. A stale guard can coexist
// with a successor but must never unlink the successor's lock.
fn remove_owned(path: &Path, file: &File) -> io::Result<()> {
    let held = file.metadata()?;
    if let Ok(current) = fs::symlink_metadata(path)
        && (held.dev(), held.ino()) == (current.dev(), current.ino())
    {
        fs::remove_file(path)?;
    }
    Ok(())
}
impl Drop for DispatchLock {
    fn drop(&mut self) {
        if self.file.lock().is_ok() {
            let _ = remove_owned(&self.path, &self.file);
        }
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

pub fn acquire(store: &Store, id: &str) -> Result<DispatchLock> {
    let timeout = timing("LOCK_TIMEOUT", 30000)?;
    let stale = timing("LOCK_STALE", 60000)?;
    let start = Instant::now();
    let path = store.home.join("dispatch.lock");
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => {
                let mut guard = DispatchLock { path, file };
                let owner = json!({"pid":std::process::id(),"taskId":id,"createdAtMs":now()});
                guard.file.write_all(&serde_json::to_vec(&owner)?)?;
                // A persistent generation marker avoids relying on filesystem mtime granularity.
                store::atomic(&store.home.join("current"), id.as_bytes())?;
                return Ok(guard);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let recovered = recover(&path, stale)?;
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(Error(4, "DISPATCH_LOCK_TIMEOUT"));
                }
                if !recovered {
                    thread::sleep(remaining.min(Duration::from_millis(50)))
                }
            }
            Err(_) => return Err(Error(5, "INVALID_DISPATCH_LOCK")),
        }
    }
}
pub fn current(store: &Store, id: &str) -> bool {
    !store.home.join("dispatch.lock").exists()
        && fs::read(store.home.join("current")).is_ok_and(|s| s == id.as_bytes())
}
