use crate::{Error, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    ffi::CString,
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
};

const LIMIT: usize = 32 * 1024;
const SOURCE: u64 = 1024 * 1024;
const FORBIDDEN: Error = Error(2, "Forbidden path");
pub fn clip(text: &str, n: usize) -> &str {
    &text[..text.floor_char_boundary(n.min(text.len()))]
}

fn forbidden(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".." | ".git"
            | "node_modules"
            | "target"
            | "dist"
            | ".next"
            | ".venv"
            | "__pycache__"
            | ".npmrc"
            | ".pypirc"
            | "config.toml"
            | ".cc-connect-data"
    ) || lower.starts_with(".env")
        || lower.starts_with("id_rsa")
        || lower.contains("secret")
        || lower.contains("credential")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
}
fn check(rel: &str) -> Result<()> {
    if rel.starts_with('/')
        || rel.as_bytes().get(1) == Some(&b':')
        || rel.contains(['\0', '\\'])
        || rel.split('/').any(forbidden)
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

pub(crate) fn check_target(rel: &str) -> Result<()> {
    if rel.trim() != rel
        || rel.contains(char::is_control)
        || rel.split('/').any(|part| part.is_empty() || part == ".")
    {
        return Err(FORBIDDEN);
    }
    check(rel)
}

pub struct Sandbox {
    root: PathBuf,
    dir: File,
}
impl Sandbox {
    pub fn new(task: &Value) -> Result<Self> {
        let root = fs::canonicalize(task["repoRoot"].as_str().ok_or(FORBIDDEN)?)?;
        let dir = File::open(&root)?;
        if !dir.metadata()?.is_dir() {
            return Err(FORBIDDEN);
        }
        Ok(Self { root, dir })
    }
    fn relative<'a>(&self, path: &'a Path) -> Result<&'a str> {
        let rel = path
            .strip_prefix(&self.root)
            .ok()
            .and_then(Path::to_str)
            .ok_or(FORBIDDEN)?;
        check(rel)?;
        Ok(rel)
    }
    fn resolve(&self, rel: &str) -> Result<PathBuf> {
        check(rel)?;
        let path = fs::canonicalize(self.root.join(rel))?;
        self.relative(&path)?;
        Ok(path)
    }
    // Bind every component to its already opened parent, even if a checkout
    // replaces a directory with a symlink after canonicalization.
    fn open(&self, path: &Path) -> Result<File> {
        let mut parent = self.dir.try_clone()?;
        for part in Path::new(self.relative(path)?).iter() {
            let name = CString::new(part.as_bytes()).map_err(|_| FORBIDDEN)?;
            let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
            // SAFETY: parent and the NUL-terminated name live for the call. No creation flags.
            let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return Err(FORBIDDEN);
            }
            // SAFETY: openat returned a fresh owned descriptor, transferred once.
            parent = unsafe { File::from_raw_fd(fd) };
        }
        if !parent.metadata()?.is_file() {
            return Err(Error(2, "Regular files only"));
        }
        Ok(parent)
    }
    pub fn read(&self, args: &Value) -> Result<Value> {
        let path = self.resolve(args["rel_path"].as_str().ok_or(FORBIDDEN)?)?;
        let start = args["start_line"].as_u64().unwrap_or(1);
        let last = args["end_line"]
            .as_u64()
            .unwrap_or(u64::MAX)
            .min(start.saturating_add(399));
        if last < start {
            return Err(Error(2, "Invalid range"));
        }
        let mut reader = BufReader::new(self.open(&path)?);
        for _ in 1..start {
            if reader.skip_until(b'\n')? == 0 {
                return Ok(json!(""));
            }
        }
        let mut out = String::new();
        let mut line = Vec::new();
        for n in start..=last {
            line.clear();
            if reader
                .by_ref()
                .take((LIMIT - out.len()) as u64)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            out.push_str(&format!("L{n}: "));
            out.push_str(&String::from_utf8_lossy(&line));
            if out.len() >= LIMIT {
                break;
            }
        }
        Ok(json!(clip(&out, LIMIT)))
    }
    fn visit(
        &self,
        args: &Value,
        mut emit: impl FnMut(&Path, &str) -> Result<bool>,
    ) -> Result<bool> {
        let mut pending = vec![self.resolve(args["rel_dir"].as_str().unwrap_or("."))?];
        if !pending[0].is_dir() {
            return Err(FORBIDDEN);
        }
        while let Some(path) = pending.pop() {
            let rel = self.relative(&path)?;
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                if self.resolve(rel)? != path {
                    return Err(FORBIDDEN);
                }
                let mut children = Vec::new();
                for entry in fs::read_dir(&path)? {
                    let child = entry?.path();
                    if self.relative(&child).is_ok() {
                        children.push(child)
                    }
                }
                children.sort_unstable();
                pending.extend(children.into_iter().rev());
            } else if meta.is_file() {
                if self.resolve(rel)? != path {
                    return Err(FORBIDDEN);
                }
                if emit(&path, rel)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    pub fn list(&self, args: &Value) -> Result<Value> {
        let max = args["max_entries"].as_u64().unwrap_or(200).min(500) as usize;
        let mut entries = Vec::new();
        let truncated = self.visit(args, |_, rel| {
            if entries.len() >= max {
                return Ok(true);
            }
            entries.push(rel.to_owned());
            Ok(false)
        })?;
        Ok(json!({"entries":entries,"truncated":truncated}))
    }
    pub fn search(&self, args: &Value) -> Result<Value> {
        let pattern = args["pattern"]
            .as_str()
            .ok_or(Error(2, "Invalid pattern"))?;
        let re =
            if args["is_regex"] == true {
                Some(Regex::new(pattern).map_err(|_| {
                    Error(2, "Invalid or unsupported linear-time regular expression")
                })?)
            } else {
                None
            };
        let max = args["max_matches"].as_u64().unwrap_or(50).min(150) as usize;
        let mut matches = Vec::new();
        let mut size = r#"{"matches":[],"truncated":false}"#.len();
        let truncated = self.visit(args, |path, rel| {
            let file = self.open(path)?;
            if file.metadata()?.len() > SOURCE {
                return Ok(false);
            }
            let mut source = Vec::new();
            file.take(SOURCE + 1).read_to_end(&mut source)?;
            if source.len() > SOURCE as usize || source.contains(&0) {
                return Ok(false);
            }
            let Ok(text) = std::str::from_utf8(&source) else {
                return Ok(false);
            };
            for (i, line) in text.lines().enumerate() {
                let found = match &re {
                    Some(regex) => regex.is_match(line),
                    None => line.contains(pattern),
                };
                if !found {
                    continue;
                }
                let excerpt = line.chars().take(240).collect::<String>();
                let hit = json!({"file":rel,"line":i+1,"text":excerpt});
                size += serde_json::to_vec(&hit)?.len() + usize::from(!matches.is_empty());
                if size > LIMIT || matches.len() >= max {
                    return Ok(true);
                }
                matches.push(hit);
            }
            Ok(false)
        })?;
        Ok(json!({"matches":matches,"truncated":truncated}))
    }
}
