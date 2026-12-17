use super::{BAD_ARGS, resolve_repo_root};
use crate::{
    Error, Result,
    hash::sha256,
    sandbox::Sandbox,
    staging,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
};

const INVALID: Error = Error(2, "INVALID_PATCH_RECEIPT");
pub(super) fn execute(mut args: impl Iterator<Item = String>) -> Result<(u8, Value)> {
    let (mut id, mut cwd, mut out) = (None, None, None);
    while let Some(arg) = args.next() {
        let (k, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
        let v = inline
            .or_else(|| args.next())
            .filter(|s| !s.is_empty() && !s.starts_with("--"))
            .ok_or(BAD_ARGS)?;
        match k {
            "--task-id" if id.is_none() => id = Some(v),
            "--cwd" if cwd.is_none() => cwd = Some(PathBuf::from(v)),
            "--receipt-out" if out.is_none() => out = Some(PathBuf::from(v)),
            _ => return Err(BAD_ARGS),
        }
    }
    let id = id.ok_or(BAD_ARGS)?;
    let store = Store::open()?;
    let task = store.task(&id)?;
    let root = Path::new(task["repoRoot"].as_str().ok_or(INVALID)?);
    let cwd = cwd.as_deref().unwrap_or(root).canonicalize()?;
    if resolve_repo_root(&cwd)? != root {
        return Err(Error(2, "REPO_ROOT_MISMATCH"));
    }
    let dir = staging::directory(&store, &task)?;
    let _stage = store::lock(&dir.join("stage.lock"))?;

    let result: Value = serde_json::from_reader(std::io::BufReader::new(store::read_regular(
        &store.path(&id, true)?,
    )?))?;
    let r = &result["patchReceipt"];
    if result["task_id"] != id || result["mode"] != "patch" || result["kind"] != "advise" {
        return Err(INVALID);
    }
    crate::mcp::verify(&store, &task, &result)?;
    let patch = result["patch"].as_str().ok_or(INVALID)?;
    let base = r["baseFiles"].as_object().ok_or(INVALID)?;
    let targets = r["targetFiles"].as_object().ok_or(INVALID)?;
    let locks = store.home.join("locks");
    store::private_dir(&locks)?;
    let lockdir = locks.join(sha256(root.as_os_str().as_encoded_bytes()));
    store::private_dir(&lockdir)?;
    let _guard = store::lock(&lockdir.join("apply.lock"))?;
    let sandbox = Sandbox::at(root.to_owned())?;
    let drifted: Vec<_> = base
        .iter()
        .filter_map(|(rel, state)| {
            (!staging::current(&sandbox, rel).is_ok_and(|v| v == *state)).then_some(rel)
        })
        .collect();
    if !drifted.is_empty() {
        return Ok((2, json!({"error":"BASE_MOVED","driftedFiles":drifted})));
    }
    if let Some(path) = &out {
        let absolute = env::current_dir()?.join(path);
        let dst = absolute
            .parent()
            .ok_or(BAD_ARGS)?
            .canonicalize()?
            .join(absolute.file_name().ok_or(BAD_ARGS)?);
        if dst.starts_with(store.home.canonicalize()?)
            || dst.is_dir()
            || base.keys().any(|p| root.join(p) == dst)
        {
            return Err(BAD_ARGS);
        }
    }
    for (name, target) in targets {
        if base.get(name) != Some(target) {
            staging::allowed(&task, name)?;
        }
    }
    staging::apply(root, patch, true, &dir)?;
    staging::apply(root, patch, false, &dir)?;
    let mut applied = json!({});
    for (rel, want) in targets {
        let got = staging::current(&sandbox, rel)?;
        if got != *want {
            return Err(Error(2, "TARGET_MISMATCH"));
        }
        if base.get(rel) != Some(want) {
            applied[rel] = got["sha256"].clone();
        }
    }
    let receipt = json!({"schema":"t3-fusion-receipt/1","taskId":id,"repoRoot":root,"baseHead":r["baseHead"],"patchSha256":r["patchSha256"],"appliedFiles":applied,"appliedAt":store::timestamp()?});
    let bytes = serde_json::to_vec_pretty(&receipt)?;
    store::atomic(&store.home.join(format!("receipts/{id}.json")), &bytes)?;
    if let Some(path) = out {
        store::atomic(&path, &bytes)?;
    }
    Ok((0, receipt))
}
