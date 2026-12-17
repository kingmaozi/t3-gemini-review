use super::{BAD_ARGS, Options, report};
use crate::{
    Result, cua,
    policy::Policy,
    secret_scan,
    store::{self, Store},
};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Audit {
    pub focus: Vec<String>,
}

impl Audit {
    pub fn execute(&self, opt: &Options, store: &Store, id: &str) -> Result<(u8, Value)> {
        let brief = opt
            .brief
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or(BAD_ARGS)?;
        secret_scan::scan_brief(brief)?;
        let root = super::resolve_repo_root(&opt.cwd)?;
        let focus = super::normalize(&opt.cwd, &root, &self.focus)?;
        let head = super::git(&root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?;
        let head = head
            .status
            .success()
            .then(|| String::from_utf8_lossy(&head.stdout).trim().to_owned());
        let policy = Policy::for_advice()?;
        let model = policy.resolve_model(opt.model.as_deref())?;
        let mut task = json!({"taskId":id,"kind":"audit","repoRoot":root,
            "repo":root.file_name().and_then(|s|s.to_str()),"head":head,"brief":brief,
            "focusFiles":focus});
        task["model"] = json!(model);
        store::atomic(&store.path(id, false)?, &serde_json::to_vec_pretty(&task)?)?;
        if opt.dry_run {
            task["dryRun"] = json!(true);
            return Ok((0, task));
        }
        let result = cua::run(store, &task, &policy, opt.timeout, &model)?;
        if let Some(out) = &opt.out {
            store::atomic(out, report(&task, &result).as_bytes())?;
        }
        Ok((0, result))
    }
}
