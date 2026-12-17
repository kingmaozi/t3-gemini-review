use crate::{
    Error, Result,
    hash::sha256,
    sandbox::{Sandbox, check_target},
    secret_scan, store,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io::Read, os::unix::fs::PermissionsExt, path::Path};

pub(super) const MAX: usize = 1 << 20;
#[derive(Clone)]
pub(super) struct Source {
    pub text: String,
    pub mode: u32,
}
pub(super) type Tree = BTreeMap<String, Source>;
impl Source {
    pub fn metadata(&self) -> Value {
        // Git records only the owner's execute bit. Keep the physical mode
        // separate for checking the stricter permissions of private mirrors.
        let mode = if self.mode & 0o100 == 0 { 0o644 } else { 0o755 };
        json!({"state":"present","mode":mode,"bytes":self.text.len(),"sha256":sha256(self.text.as_bytes())})
    }
    pub fn validate(&self, limit: usize) -> Result<()> {
        if self.text.len() > limit || self.text.contains('\0') {
            return Err(Error(2, "INVALID_SOURCE"));
        }
        secret_scan::scan_brief(&self.text)
    }
    pub fn load(root: &Sandbox, rel: &str) -> Result<Option<Self>> {
        check_target(rel)?;
        let Some(meta) = root.metadata(rel)? else {
            return Ok(None);
        };
        if !meta.is_file() || meta.len() > MAX as u64 {
            return Err(Error(2, "INVALID_SOURCE"));
        }
        let f = root.file(rel)?;
        let mode = f.metadata()?.permissions().mode() & 0o777;
        let mut text = String::new();
        f.take((MAX + 1) as u64).read_to_string(&mut text)?;
        let source = Self { text, mode };
        source.validate(MAX)?;
        Ok(Some(source))
    }
    pub fn write(&self, dir: &Path, rel: &str, private: bool) -> Result<()> {
        let path = dir.join(rel);
        store::private_dir(path.parent().ok_or(Error(2, "INVALID_PATH"))?)?;
        store::atomic(&path, self.text.as_bytes())?;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(if private {
                private_mode(self.mode)
            } else {
                self.mode
            }),
        )?;
        Ok(())
    }
}
pub(super) fn snapshot(dir: &Path) -> Result<Tree> {
    let root = Sandbox::at(dir.to_owned())?;
    let mut tree = Tree::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(path) = dirs.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path
                .strip_prefix(dir)
                .ok()
                .and_then(Path::to_str)
                .ok_or(Error(2, "INVALID_PATH"))?;
            check_target(rel)?;
            if entry.file_type()?.is_dir() {
                dirs.push(path);
            } else {
                let file = Source::load(&root, rel)?.ok_or(Error(2, "MISSING_FILE"))?;
                tree.insert(rel.to_owned(), file);
            }
        }
    }
    Ok(tree)
}
pub(super) fn describe(tree: &Tree) -> Value {
    Value::Object(
        tree.iter()
            .map(|(k, v)| (k.to_owned(), v.metadata()))
            .collect(),
    )
}
fn private_mode(mode: u32) -> u32 {
    0o600 | (mode & 0o100)
}
pub(super) fn mirror(dir: &Path, expected: &Value) -> Result<Tree> {
    let mut files = snapshot(dir)?;
    for (rel, file) in files.iter_mut() {
        let mode = expected[rel]["mode"]
            .as_u64()
            .ok_or(Error(2, "MIRROR_MISMATCH"))? as u32;
        if file.mode != private_mode(mode) {
            return Err(Error(2, "MIRROR_MISMATCH"));
        }
        file.mode = mode;
    }
    if describe(&files) != *expected {
        return Err(Error(2, "MIRROR_MISMATCH"));
    }
    Ok(files)
}
pub(super) fn copy(dir: &Path, tree: &Tree, private: bool) -> Result<()> {
    store::private_dir(dir)?;
    for (name, file) in tree {
        file.write(dir, name, private)?;
    }
    Ok(())
}
pub(crate) fn current(root: &Sandbox, rel: &str) -> Result<Value> {
    Ok(Source::load(root, rel)?.map_or_else(|| json!({"state":"absent"}), |s| s.metadata()))
}
