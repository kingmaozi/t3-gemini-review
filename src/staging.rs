//! A task owns two private mirrors. Readers and publishers share stage.lock.
//! Edits are prepared off to the side; only a completely valid batch is published.
mod git;
mod tree;
use crate::{
    Error, Result,
    hash::sha256,
    sandbox::{Sandbox, check_target},
    secret_scan,
    store::{self, Store},
};
pub(crate) use git::apply;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub(crate) use tree::current;
use tree::{Source, Tree};

const INVALID: Error = Error(2, "INVALID_STAGING");
fn id(task: &Value) -> Result<&str> {
    if task["kind"] != "advise" || task["mode"] != "patch" {
        return Err(Error(2, "EXPECTED_ADVISE_PATCH"));
    }
    let id = task["taskId"].as_str().ok_or(INVALID)?;
    store::validate_id(id)?;
    Ok(id)
}
pub(crate) fn directory(store: &Store, task: &Value) -> Result<PathBuf> {
    let path = store.home.join("staging").join(id(task)?);
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(INVALID);
    }
    Ok(path)
}
fn repo(task: &Value) -> Result<PathBuf> {
    Ok(task["repoRoot"].as_str().ok_or(INVALID)?.into())
}
pub(crate) fn allowed(task: &Value, path: &str) -> Result<()> {
    check_target(path)?;
    if !task["allowedPaths"]
        .as_array()
        .ok_or(INVALID)?
        .iter()
        .filter_map(Value::as_str)
        .any(|p| Path::new(path).starts_with(p))
    {
        return Err(Error(2, "Patch outside allowedPaths"));
    }
    Ok(())
}
fn freeze(
    root: &Sandbox,
    rel: &str,
    manifest: &mut Value,
    before: &mut Tree,
    work: &mut Tree,
) -> Result<()> {
    if manifest["baseFiles"].get(rel).is_some() {
        return Ok(());
    }
    if let Some(file) = Source::load(root, rel)? {
        manifest["baseFiles"][rel] = file.metadata();
        before.insert(rel.to_owned(), file.clone());
        work.insert(rel.to_owned(), file);
    } else {
        manifest["baseFiles"][rel] = json!({"state":"absent"});
    }
    Ok(())
}
fn save(dir: &Path, m: &Value) -> Result<()> {
    store::atomic(&dir.join("manifest.json"), &serde_json::to_vec_pretty(m)?)
}
pub(crate) fn manifest(dir: &Path, task: &Value) -> Result<Value> {
    let m: Value = serde_json::from_reader(store::read_regular(&dir.join("manifest.json"))?)?;
    if m["taskId"] != task["taskId"]
        || m["repoRoot"] != task["repoRoot"]
        || m["allowedPaths"] != task["allowedPaths"]
    {
        return Err(INVALID);
    }
    Ok(m)
}
pub(crate) fn init_staging(store: &Store, task: &Value) -> Result<()> {
    let dir = store.home.join("staging").join(id(task)?);
    store::private_dir(&dir)?;
    let _guard = store::lock(&dir.join("stage.lock"))?;
    let root = Sandbox::at(repo(task)?)?;
    let mut m = json!({"taskId":task["taskId"],"repoRoot":task["repoRoot"],"baseHead":task["head"],"allowedPaths":task["allowedPaths"],"baseFiles":{},"sealed":false});
    let (mut before, mut work) = (Tree::new(), Tree::new());
    for key in ["allowedPaths", "focusFiles"] {
        for path in task[key].as_array().ok_or(INVALID)? {
            let rel = path.as_str().ok_or(INVALID)?;
            check_target(rel)?;
            secret_scan::scan_brief(rel)?;
            if !root.metadata(rel)?.is_some_and(|meta| meta.is_dir()) {
                freeze(&root, rel, &mut m, &mut before, &mut work)?;
            }
        }
    }
    tree::copy(&dir.join("before"), &before, true)?;
    tree::copy(&dir.join("work"), &work, true)?;
    m["workFiles"] = tree::describe(&work);
    save(&dir, &m)
}
fn mirrors(dir: &Path, m: &Value) -> Result<(Tree, Tree)> {
    let mut base = m["baseFiles"].clone();
    base.as_object_mut()
        .ok_or(INVALID)?
        .retain(|_, v| v["state"] != "absent");
    let before = tree::mirror(&dir.join("before"), &base)?;
    let work = tree::mirror(&dir.join("work"), &m["workFiles"])?;
    Ok((before, work))
}

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn prepare(dir: &Path, before: &Tree, work: &Tree) -> Result<Temporary> {
    let temp = Temporary(dir.join(store::nonce()?));
    tree::copy(&temp.0.join("before"), before, true)?;
    tree::copy(&temp.0.join("work"), work, true)?;
    Ok(temp)
}
fn publish(dir: &Path, temp: &Path, m: &Value) -> Result<()> {
    let mut moved = Vec::new();
    for name in ["before", "work"] {
        for (src, dst) in [
            (dir.join(name), temp.join(format!("{name}.old"))),
            (temp.join(name), dir.join(name)),
        ] {
            if let Err(e) = fs::rename(&src, &dst) {
                for (from, to) in moved.into_iter().rev() {
                    fs::rename(to, from)?;
                }
                return Err(e.into());
            }
            moved.push((src, dst));
        }
    }
    if let Err(e) = save(dir, m) {
        for (from, to) in moved.into_iter().rev() {
            fs::rename(to, from)?;
        }
        return Err(e);
    }
    Ok(())
}
fn field_error(edit: &Value, index: usize) -> Option<Value> {
    let replace = ["old_text", "new_text"];
    let create = ["content"];
    let (required, unexpected): (&[&str], &[&str]) = if edit["op"] == "replace" {
        (&replace, &create)
    } else {
        (&create, &replace)
    };
    let error = |code: &str, field: &str, reason: &str| {
        json!({"stageError":{
            "code":code,"field":field,"opIndex":index,
            "hint":format!("edits[{index}].{field}: {reason} for op={}",edit["op"])
        }})
    };
    for key in unexpected {
        if edit.get(*key).is_some() {
            return Some(error("UNEXPECTED_FIELD", key, "omit this field"));
        }
    }
    for key in required {
        if edit.get(*key).is_none() {
            return Some(error("MISSING_FIELD", key, "supply a string"));
        }
    }
    (edit["old_text"] == "").then(|| {
        error(
            "EMPTY_OLD_TEXT",
            "old_text",
            "supply a nonempty unique substring",
        )
    })
}

fn near_lines(text: &str, old: &str) -> Vec<usize> {
    let Some(first) = old.lines().map(str::trim).find(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let needle = first
        .strip_prefix('L')
        .and_then(|s| s.split_once(':'))
        .filter(|(n, _)| n.parse::<usize>().is_ok())
        .map_or(first, |(_, s)| s.trim());
    if needle.is_empty() {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter_map(|(i, line)| line.contains(needle).then_some(i + 1))
        .take(8)
        .collect()
}
fn change(file: &mut Source, old: &str, new: &str, index: usize) -> Result<Option<Value>> {
    let mut hits = Vec::new();
    let mut start = 0;
    while let Some(pos) = file.text[start..].find(old) {
        let offset = start + pos;
        hits.push(offset);
        if hits.len() == 32 {
            break;
        }
        start = offset + old.chars().next().ok_or(INVALID)?.len_utf8();
    }
    if hits.is_empty() {
        return Ok(Some(
            json!({"stageError":{"code":"OLD_TEXT_NOT_FOUND","opIndex":index,"lines":[],
            "totalLines":file.text.lines().count(),"nearLines":near_lines(&file.text,old),
            "hint":"Check indentation and line endings (LF/CRLF). Re-read nearby lines and omit review_read_file line prefixes such as L12: from old_text."}}),
        ));
    }
    if hits.len() != 1 {
        let lines: Vec<_> = hits
            .iter()
            .map(|&i| 1 + file.text[..i].bytes().filter(|&c| c == b'\n').count())
            .collect();
        return Ok(Some(
            json!({"stageError":{"code":"OLD_TEXT_AMBIGUOUS","opIndex":index,"lines":lines}}),
        ));
    }
    file.text.replace_range(hits[0]..hits[0] + old.len(), new);
    file.validate(tree::MAX)?;
    Ok(None)
}
pub(crate) fn stage(store: &Store, task: &Value, args: Value) -> Result<Value> {
    let dir = directory(store, task)?;
    let _guard = store::lock(&dir.join("stage.lock"))?;
    store.ensure_open(id(task)?)?;
    let mut m = manifest(&dir, task)?;
    if m["sealed"] != false {
        return Err(Error(2, "TASK_SEALED"));
    }
    let (mut before, mut work) = mirrors(&dir, &m)?;
    // serde_json's default object map sorts keys, preserving array order.
    let hash = sha256(&serde_json::to_vec(&args["edits"])?);
    if m["lastBatch"]["sha256"] == hash {
        return Ok(m["lastBatch"]["reply"].take());
    }
    let root = Sandbox::at(repo(task)?)?;
    for (index, edit) in args["edits"].as_array().ok_or(INVALID)?.iter().enumerate() {
        let rel = edit["path"].as_str().ok_or(INVALID)?;
        allowed(task, rel)?;
        if let Some(error) = field_error(edit, index) {
            return Ok(error);
        }
        secret_scan::scan_brief(rel)?;
        freeze(&root, rel, &mut m, &mut before, &mut work)?;
        match edit["op"].as_str() {
            Some("create") => {
                if m["baseFiles"][rel]["state"] != "absent" || root.metadata(rel)?.is_some() {
                    return Err(Error(2, "FILE_EXISTS"));
                }
                let file = Source {
                    text: edit["content"].as_str().ok_or(INVALID)?.to_owned(),
                    mode: 0o644,
                };
                file.validate(512 * 1024)?;
                work.insert(rel.to_owned(), file);
            }
            Some("replace") => {
                let file = work.get_mut(rel).ok_or(Error(2, "FILE_NOT_FOUND"))?;
                if let Some(error) = change(
                    file,
                    edit["old_text"].as_str().ok_or(INVALID)?,
                    edit["new_text"].as_str().ok_or(INVALID)?,
                    index,
                )? {
                    return Ok(error);
                }
            }
            _ => return Err(INVALID),
        }
    }
    let temp = prepare(&dir, &before, &work)?;
    let patch = git::generate(&temp.0)?;
    let mut page = json!({});
    crate::diff_page::page(&mut page, &patch, &json!({}))?;
    let files = page["filesIndex"].as_array().ok_or(INVALID)?;
    let names: Vec<_> = files.iter().map(|f| &f["path"]).collect();
    let count = |k: &str| files.iter().filter_map(|f| f[k].as_u64()).sum::<u64>();
    let check = git::apply(&repo(task)?, &patch, true, &dir);
    let mut reply = json!({"ok":true,"filesChanged":names,"addedLines":count("addedLines"),"removedLines":count("removedLines"),"appliesCleanly":check.is_ok()});
    if let Err(e) = check {
        reply["checkError"] = json!(e.1);
    }
    m["lastBatch"] = json!({"sha256":hash,"reply":reply});
    m["workFiles"] = tree::describe(&work);
    publish(&dir, &temp.0, &m)?;
    Ok(reply)
}

pub(crate) fn seal(
    store: &Store,
    task: &Value,
    mut args: Value,
    submit: fn(&Store, &Value, Value) -> Result<Value>,
) -> Result<Value> {
    let dir = directory(store, task)?;
    let _guard = store::lock(&dir.join("stage.lock"))?;
    store.ensure_open(id(task)?)?;
    let mut m = manifest(&dir, task)?;
    if m["sealed"] != false {
        return Err(Error(2, "TASK_SEALED"));
    }
    let (before, work) = mirrors(&dir, &m)?;
    let patch = git::generate(&dir)?;
    if patch.is_empty() {
        return Err(Error(2, "EMPTY_STAGED_DIFF"));
    }
    secret_scan::scan(&patch, &[])?;
    let replay = Temporary(dir.join("replay"));
    if replay.0.try_exists()? {
        fs::remove_dir_all(&replay.0)?;
    }
    tree::copy(&replay.0, &before, false)?;
    apply(&replay.0, &patch, false, &dir)?;
    let target = tree::describe(&work);
    if tree::describe(&tree::snapshot(&replay.0)?) != target {
        return Err(Error(2, "REPLAY_MISMATCH"));
    }
    let root = repo(task)?;
    if crate::relay::resolve_repo_root(&root)? != root {
        return Err(Error(2, "INVALID_REPO_ROOT"));
    }
    apply(&root, &patch, true, &dir)?;
    args["kind"] = json!("advise");
    args["patchReceipt"] = json!({"taskId":task["taskId"],"baseHead":m["baseHead"],"patchSha256":sha256(patch.as_bytes()),"baseFiles":m["baseFiles"],"targetFiles":target,"replayVerified":true,"generatedBy":"staging_git_diff_v2"});
    args["patch"] = Value::String(patch);
    m["sealed"] = json!(true);
    m["patchReceipt"] = args["patchReceipt"].clone();
    save(&dir, &m)?;
    let outcome = submit(store, task, args);
    if outcome.is_err() {
        m["sealed"] = json!(false);
        save(&dir, &m)?;
    }
    outcome
}
