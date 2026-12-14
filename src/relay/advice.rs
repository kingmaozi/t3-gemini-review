use super::{BAD_ARGS, Options};
use crate::{
    Error, Result,
    cua::{self, Driver},
    policy::Policy,
    sandbox::check_target,
    secret_scan,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command, time::Duration};

pub(super) struct Advice {
    pub mode: String,
    pub allowed: Vec<String>,
    pub focus: Vec<String>,
    pub patch_out: Option<PathBuf>,
}

impl Default for Advice {
    fn default() -> Self {
        Self {
            mode: "plan".into(),
            allowed: Vec::new(),
            focus: Vec::new(),
            patch_out: None,
        }
    }
}

impl Advice {
    pub fn execute(&self, opt: &Options, store: &Store, id: &str) -> Result<(u8, Value)> {
        let brief = opt
            .brief
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or(BAD_ARGS)?;
        if !matches!(self.mode.as_str(), "plan" | "patch")
            || (self.patch_out.is_some() && (self.mode != "patch" || self.patch_out == opt.out))
        {
            return Err(BAD_ARGS);
        }
        secret_scan::scan_brief(brief)?;
        for path in self.allowed.iter().chain(&self.focus) {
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
        let mut task = json!({"taskId":id,"kind":"advise","mode":self.mode,"repoRoot":opt.cwd,
            "repo":opt.cwd.file_name().and_then(|s|s.to_str()),"head":head,"brief":brief,
            "allowedPaths":self.allowed,"focusFiles":self.focus});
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
        if let Some(out) = &self.patch_out {
            store::atomic(
                out,
                result["patch"]
                    .as_str()
                    .ok_or(Error(2, "Missing patch"))?
                    .as_bytes(),
            )?;
        }
        Ok((0, result))
    }
}

fn report(task: &Value, result: &Value) -> String {
    fn text(v: &Value) -> &str {
        v.as_str().unwrap_or("")
    }
    let mut lines = vec![
        format!("# Gemini Neon 实施蓝图 · {}\n", text(&result["mode"])),
        format!(
            "{} · {} · {}\n",
            text(&task["repo"]),
            text(&task["head"]),
            text(&task["taskId"])
        ),
        text(&result["summary"]).to_owned(),
    ];
    for step in result["plan"].as_array().into_iter().flatten() {
        lines.push(format!(
            "\n## {} · `{}`\n\n{}",
            text(&step["action"]),
            text(&step["file"]),
            text(&step["rationale"])
        ));
        if let Some(symbols) = step["symbols"].as_array().filter(|s| !s.is_empty()) {
            lines.push(format!(
                "\n涉及符号　{}",
                symbols.iter().map(text).collect::<Vec<_>>().join("、")
            ));
        }
        if let Some(snippet) = step["key_snippet"].as_str() {
            lines.push(format!("\n```\n{snippet}\n```"));
        }
    }
    for (key, title) in [
        ("invariants", "不变量"),
        ("test_cases", "测试用例"),
        ("risks", "风险"),
    ] {
        if let Some(items) = result[key].as_array().filter(|a| !a.is_empty()) {
            lines.push(format!("\n## {title}\n"));
            lines.extend(items.iter().map(|item| format!("- {}", text(item))));
        }
    }
    if let Some(patch) = result["patch"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("\n## 补丁提案\n\n```diff\n{patch}\n```"));
    }
    lines.join("\n") + "\n"
}
