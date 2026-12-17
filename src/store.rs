use crate::{Error, Result, setting};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub fn nonce() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

pub fn validate_id(id: &str) -> Result<()> {
    if !(8..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(Error(2, "Invalid task_id"));
    }
    Ok(())
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() {
        return Err(Error(2, "Invalid queue directory"));
    }
    if info.permissions().mode() & 0o7777 != 0o700 {
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub struct Temp(pub PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn temporary(dir: &Path) -> Result<(Temp, File)> {
    let path = dir.join(format!(".tmp.{}.{}", std::process::id(), nonce()?));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    Ok((Temp(path), file))
}
pub fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let (tmp, mut file) = temporary(path.parent().ok_or(Error(2, "Invalid path"))?)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&tmp.0, path)?;
    Ok(())
}
pub fn read_regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error(2, "Regular files only"));
    }
    Ok(file)
}
pub struct Store {
    pub home: PathBuf,
}
impl Store {
    pub fn open() -> Result<Self> {
        let home = setting("T3_GEMINI_REVIEW_HOME", ".t3/run/gemini-review")?;
        // A configured alias may point to an existing private queue. Never
        // chmod a symlink target or follow links in the queue itself.
        let home = if std::env::var_os("T3_GEMINI_REVIEW_HOME").is_some_and(|s| !s.is_empty())
            && home.is_symlink()
        {
            let target = home.canonicalize()?;
            let info = fs::symlink_metadata(&target)?;
            if !info.is_dir() || info.permissions().mode() & 0o7777 != 0o700 {
                return Err(Error(2, "Invalid queue directory"));
            }
            target
        } else {
            private_dir(&home)?;
            home
        };
        for name in ["tasks", "results", "telemetry", "staging", "receipts"] {
            private_dir(&home.join(name))?
        }
        Ok(Self { home })
    }
    pub fn path(&self, id: &str, result: bool) -> Result<PathBuf> {
        validate_id(id)?;
        let dir = self.home.join(if result { "results" } else { "tasks" });
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(Error(2, "Invalid queue directory"));
        }
        Ok(dir.join(format!("{id}.json")))
    }
    pub fn task(&self, id: &str) -> Result<Value> {
        let file = read_regular(&self.path(id, false)?).map_err(|_| Error(2, "Unknown task_id"))?;
        let task: Value = serde_json::from_reader(std::io::BufReader::new(file))?;
        if task["taskId"] != id {
            return Err(Error(2, "Task mismatch"));
        }
        Ok(task)
    }
}

// Persistent lock inode: never unlink it while a waiter can hold a descriptor.
pub(crate) fn lock(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(Error(2, "Invalid lock"));
    }
    f.lock()?;
    Ok(f)
}
impl Store {
    pub(crate) fn terminal(&self, id: &str) -> Result<File> {
        lock(&self.path(id, true)?.with_extension("lock"))
    }
    pub(crate) fn ensure_open(&self, id: &str) -> Result<()> {
        if self.path(id, true)?.try_exists()?
            || self
                .home
                .join(format!("telemetry/{id}.json"))
                .try_exists()?
        {
            return Err(Error(2, "TASK_TERMINAL"));
        }
        Ok(())
    }
}
pub(crate) fn timestamp() -> Result<String> {
    let time = std::process::Command::new("/bin/date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()?;
    if !time.status.success() {
        return Err(Error(2, "Timestamp unavailable"));
    }
    Ok(String::from_utf8_lossy(&time.stdout).trim().to_owned())
}
