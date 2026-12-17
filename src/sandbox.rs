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
    layers: Vec<Self>,
    _guard: Option<File>,
}
impl Sandbox {
    pub fn new(task: &Value) -> Result<Self> {
        let root = fs::canonicalize(task["repoRoot"].as_str().ok_or(FORBIDDEN)?)?;
        let mut view = Self::at(root)?;
        if task["kind"] == "advise" && task["mode"] == "patch" {
            let store = crate::store::Store::open()?;
            // Resolve queue aliases before adding the layers. Self::at must
            // still reject a symlink replacing work or before itself.
            let dir = fs::canonicalize(crate::staging::directory(&store, task)?)?;
            view._guard = Some(crate::store::lock(&dir.join("stage.lock"))?);
            for name in ["work", "before"] {
                view.layers.push(Self::at(dir.join(name))?);
            }
        }
        Ok(view)
    }
    pub(crate) fn at(root: PathBuf) -> Result<Self> {
        if !fs::symlink_metadata(&root)?.is_dir() {
            return Err(FORBIDDEN);
        }
        let dir = File::open(&root)?;
        if !dir.metadata()?.is_dir() {
            return Err(FORBIDDEN);
        }
        Ok(Self {
            root,
            dir,
            layers: Vec::new(),
            _guard: None,
        })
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
    // Missing paths are allowed only when no existing component is a link.
    pub(crate) fn metadata(&self, rel: &str) -> Result<Option<fs::Metadata>> {
        check(rel)?;
        let mut path = self.root.clone();
        let mut meta = fs::symlink_metadata(&path)?;
        for part in Path::new(rel).iter() {
            path.push(part);
            match fs::symlink_metadata(&path) {
                Ok(m) if !m.is_symlink() => meta = m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                _ => return Err(FORBIDDEN),
            }
        }
        Ok(Some(meta))
    }
    pub(crate) fn file(&self, rel: &str) -> Result<File> {
        check(rel)?;
        for layer in &self.layers {
            if layer.metadata(rel)?.is_some() {
                return layer.open(&layer.root.join(rel));
            }
        }
        self.open(&self.root.join(rel))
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
        if let Some(requests) = args["requests"].as_array() {
            if ["rel_path", "start_line", "end_line"]
                .iter()
                .any(|key| args.get(key).is_some())
            {
                return Err(Error(
                    2,
                    "Use requests or rel_path/start_line/end_line, not both",
                ));
            }
            return self.batch(requests);
        }
        let rel = args["rel_path"]
            .as_str()
            .ok_or(Error(2, "Provide rel_path or requests"))?;
        let start = args["start_line"].as_u64().unwrap_or(1);
        let last = args["end_line"]
            .as_u64()
            .unwrap_or(u64::MAX)
            .min(start.saturating_add(399));
        if last < start {
            return Err(Error(2, "Invalid range"));
        }
        let mut reader = BufReader::new(self.file(rel)?);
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
    fn batch(&self, requests: &[Value]) -> Result<Value> {
        // Reserve the envelope and worst-case metadata for every item, even
        // when the first file uses all available source bytes.
        let mut left = 96 * 1024usize - r#"{"items":[]}"#.len();
        for req in requests {
            left = left
                .checked_sub(serde_json::to_vec(&req["rel_path"])?.len() + 224)
                .ok_or(Error(2, "Batch paths exceed output budget"))?;
        }
        let mut items = Vec::new();
        for req in requests {
            let rel = req["rel_path"].as_str().ok_or(FORBIDDEN)?;
            let start = req["start_line"].as_u64().unwrap_or(1);
            let last = req["end_line"].as_u64().unwrap_or(u64::MAX);
            if last < start {
                return Err(Error(2, "Invalid range"));
            }
            let mut reader = BufReader::new(self.file(rel)?);
            let mut total = 0u64;
            let mut end = start - 1;
            let mut content = String::new();
            let mut buf = Vec::new();
            let mut full = false;
            let mut partial = false;
            loop {
                let n = total + 1;
                if full || n < start || n > last || n - start >= 400 || left == 0 {
                    if reader.skip_until(b'\n')? == 0 {
                        break;
                    }
                } else {
                    buf.clear();
                    if reader
                        .by_ref()
                        .take(left as u64 + 1)
                        .read_until(b'\n', &mut buf)?
                        == 0
                    {
                        break;
                    }
                    if buf.len() > left && !buf.ends_with(b"\n") {
                        reader.skip_until(b'\n')?;
                    }
                    let line = format!("L{n}: {}", String::from_utf8_lossy(&buf));
                    let cost = serde_json::to_vec(&line)?.len() - 2;
                    if cost <= left {
                        left -= cost;
                        content.push_str(&line);
                        end = n;
                    } else {
                        full = true;
                        // A single oversized line still yields a UTF-8 safe preview.
                        // Only advance past a partial line if even a fresh
                        // batch cannot return it. Otherwise retry it next time.
                        if content.is_empty() && items.is_empty() {
                            end = n;
                            partial = true;
                            let part = escaped_prefix(&line, left);
                            left -= serde_json::to_vec(part)?.len() - 2;
                            content.push_str(part);
                        }
                    }
                }
                total = n;
            }
            let truncated = partial || end < last.min(total);
            let mut item = json!({"rel_path":rel,"startLine":start,"endLine":end,"totalLines":total,
                "truncated":truncated,"content":content});
            if partial {
                item["partialLine"] = json!(end);
            }
            if truncated {
                item["nextLine"] = json!(end + 1);
            }
            items.push(item);
        }
        Ok(json!({"items":items}))
    }
    fn source(&self, rel: &str) -> Result<Option<String>> {
        let file = self.file(rel)?;
        if file.metadata()?.len() > SOURCE {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(SOURCE + 1).read_to_end(&mut bytes)?;
        if bytes.len() > SOURCE as usize || bytes.contains(&0) {
            return Ok(None);
        }
        Ok(String::from_utf8(bytes).ok())
    }
    fn visit(
        &self,
        args: &Value,
        mut emit: impl FnMut(&Path, &str) -> Result<bool>,
    ) -> Result<bool> {
        let requested = args["rel_dir"].as_str().unwrap_or(".");
        check(requested)?;
        let mut pending = vec![if requested == "." {
            String::new()
        } else {
            requested.to_owned()
        }];
        while let Some(rel) = pending.pop() {
            let mut children = std::collections::BTreeSet::new();
            let mut found = false;
            for layer in self.layers.iter().chain(std::iter::once(self)) {
                let Some(meta) = layer.metadata(&rel)? else {
                    continue;
                };
                if meta.is_file() {
                    if !found && (rel == requested || emit(&layer.root.join(&rel), &rel)?) {
                        if rel == requested {
                            return Err(FORBIDDEN);
                        }
                        return Ok(true);
                    }
                    found = true;
                    break;
                }
                if !meta.is_dir() {
                    return Err(FORBIDDEN);
                }
                found = true;
                let dir = layer.root.join(&rel);
                if dir.canonicalize()? != dir {
                    return Err(FORBIDDEN);
                }
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    let kind = entry.file_type()?;
                    if (kind.is_file() || kind.is_dir())
                        && let Ok(child) = layer.relative(&entry.path())
                    {
                        children.insert(child.to_owned());
                    }
                }
            }
            if !found {
                return Err(FORBIDDEN);
            }
            pending.extend(children.into_iter().rev());
        }
        Ok(false)
    }
    pub fn list(&self, args: &Value) -> Result<Value> {
        let max = args["max_entries"].as_u64().unwrap_or(200).min(500) as usize;
        let mut entries = Vec::new();
        let mut outlines = json!({});
        let include = args["include_outline"] == true;
        let mut size = r#"{"entries":[],"outlines":{},"truncated":false}"#.len();
        let mut clipped = false;
        let mut truncated = self.visit(args, |_, rel| {
            if entries.len() >= max {
                return Ok(true);
            }
            if include {
                size += serde_json::to_vec(rel)?.len() + 1;
                if size > 48 * 1024 {
                    return Ok(true);
                }
                if matches!(
                    Path::new(rel).extension().and_then(|e| e.to_str()),
                    Some("rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go")
                ) && let Some(source) = self.source(rel)?
                {
                    let pattern = signature()?;
                    let mut rows = Vec::new();
                    size += serde_json::to_vec(rel)?.len() + 4;
                    if size > 48 * 1024 {
                        return Ok(true);
                    }
                    for (i, line) in source.lines().enumerate() {
                        if !pattern.is_match(line) {
                            continue;
                        }
                        if rows.len() == 25 {
                            clipped = true;
                            break;
                        }
                        let row = json!({"line":i+1,"signature":clip(line.trim(),240)});
                        size += serde_json::to_vec(&row)?.len() + 1;
                        if size > 48 * 1024 {
                            clipped = true;
                            break;
                        }
                        rows.push(row);
                    }
                    outlines[rel] = Value::Array(rows);
                }
            }
            entries.push(rel.to_owned());
            Ok(false)
        })?;
        truncated |= clipped;
        let mut data = json!({"entries":entries,"truncated":truncated});
        if include {
            data["outlines"] = outlines;
        }
        Ok(data)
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
        let truncated = self.visit(args, |_, rel| {
            let Some(text) = self.source(rel)? else {
                return Ok(false);
            };
            let context = args["context_lines"].as_u64().unwrap_or(0).min(5) as usize;
            let mut previous = std::collections::VecDeque::new();
            let mut last_line = "";
            let mut lines = text.lines().enumerate();
            while let Some((i, line)) = lines.next() {
                if context > 0 && i > 0 {
                    if previous.len() == context {
                        previous.pop_front();
                    }
                    previous.push_back(last_line);
                }
                last_line = line;
                let found = match &re {
                    Some(regex) => regex.is_match(line),
                    None => line.contains(pattern),
                };
                if !found {
                    continue;
                }
                let excerpt = line.chars().take(240).collect::<String>();
                let mut hit = json!({"file":rel,"line":i+1,"text":excerpt});
                if context > 0 {
                    hit["before"] =
                        json!(previous.iter().map(|s| clip(s, 240)).collect::<Vec<_>>());
                    hit["after"] = json!(
                        lines
                            .clone()
                            .take(context)
                            .map(|(_, s)| clip(s, 240))
                            .collect::<Vec<_>>()
                    );
                }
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

fn escaped_prefix(s: &str, budget: usize) -> &str {
    let mut left = budget;
    for (i, c) in s.char_indices() {
        let cost = match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
            '\x00'..='\x1f' => 6,
            _ => c.len_utf8(),
        };
        let Some(rest) = left.checked_sub(cost) else {
            return &s[..i];
        };
        left = rest;
    }
    s
}

fn signature() -> Result<&'static Regex> {
    static SIGNATURE: std::sync::OnceLock<std::result::Result<Regex, regex::Error>> =
        std::sync::OnceLock::new();
    const EXPRESSION: &str = concat!(
        r#"^\s*(?:(?:pub(?:\([^)]*\))?|async|unsafe|const|extern(?:\s+"[^"]*")?|export|default|abstract|declare|static|public|protected|private)\s+)*"#,
        r"(?:fn|struct|enum|trait|impl|function|class|interface|type|export\s+const|def|func)\b"
    );
    SIGNATURE
        .get_or_init(|| Regex::new(EXPRESSION))
        .as_ref()
        .map_err(|_| Error(2, "Invalid outline expression"))
}
