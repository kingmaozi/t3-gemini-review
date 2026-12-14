use super::{BAD_ARGS, Options, report};
use crate::{
    Result,
    cua::{self, Driver},
    policy::Policy,
    sandbox::check_target,
    secret_scan,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{process::Command, time::Duration};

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
        for path in &self.focus {
            check_target(path)?;
        }
        let head = Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(&opt.cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()?;
        let head = head
            .status
            .success()
            .then(|| String::from_utf8_lossy(&head.stdout).trim().to_owned());
        let mut task = json!({"taskId":id,"kind":"audit","repoRoot":opt.cwd,
            "repo":opt.cwd.file_name().and_then(|s|s.to_str()),"head":head,"brief":brief,
            "focusFiles":self.focus});
        store::atomic(&store.path(id, false)?, &serde_json::to_vec_pretty(&task)?)?;
        if opt.dry_run {
            task["dryRun"] = json!(true);
            return Ok((0, task));
        }
        let timeout = match opt.timeout {
            Some(t) => t,
            None => Duration::from_secs(Policy::advice_timeout()?),
        };
        let result = cua::run(&Driver::check()?, store, &task, timeout)?;
        if let Some(out) = &opt.out {
            store::atomic(out, report(&task, &result).as_bytes())?;
        }
        Ok((0, result))
    }
}
