use super::{BAD_ARGS, Options};
use crate::{
    Error, Result, cua,
    policy::Policy,
    secret_scan,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{
    io::{BufReader, Read},
    path::PathBuf,
};

pub(super) struct Advice {
    pub mode: String,
    pub allowed: Vec<String>,
    pub focus: Vec<String>,
    pub patch_out: Option<PathBuf>,
    pub retry_from: Option<String>,
    pub diag_file: Option<PathBuf>,
}

impl Default for Advice {
    fn default() -> Self {
        Self {
            mode: "plan".into(),
            allowed: Vec::new(),
            focus: Vec::new(),
            patch_out: None,
            retry_from: None,
            diag_file: None,
        }
    }
}

impl Advice {
    fn retry_context(&self, store: &Store, task: &mut Value) -> Result<()> {
        let mut context = json!({});
        if let Some(path) = &self.diag_file {
            let mut bytes = Vec::new();
            store::read_regular(path)?
                .take(16385)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 16384 {
                return Err(Error(2, "DIAGNOSTICS_TOO_LARGE"));
            }
            let text = String::from_utf8(bytes).map_err(|_| BAD_ARGS)?;
            secret_scan::scan_brief(&text)?;
            context["diagnostics"] = Value::String(text);
        }
        if let Some(id) = &self.retry_from {
            let prev = store.task(id)?;
            if prev["repoRoot"] != task["repoRoot"] {
                return Err(Error(2, "REPO_ROOT_MISMATCH"));
            }
            if prev.get("retryFrom").is_some() {
                return Err(Error(2, "MAX_RETRY_DEPTH_EXCEEDED"));
            }
            if prev["kind"] != "advise" || prev["mode"] != "patch" {
                return Err(BAD_ARGS);
            }
            let result: Value = serde_json::from_reader(BufReader::new(store::read_regular(
                &store.path(id, true)?,
            )?))?;
            if result["task_id"] != id.as_str()
                || result["kind"] != "advise"
                || result["mode"] != "patch"
            {
                return Err(BAD_ARGS);
            }
            crate::mcp::verify(store, &prev, &result)?;
            let patch = result["patch"].as_str().ok_or(BAD_ARGS)?;
            let summary = result["summary"].as_str().ok_or(BAD_ARGS)?;
            secret_scan::scan_brief(patch)?;
            secret_scan::scan_brief(summary)?;
            context["patch"] = json!(crate::sandbox::clip(patch, 24 * 1024));
            context["patchTruncated"] = json!(patch.len() > 24 * 1024);
            context["summary"] = json!(crate::sandbox::clip(summary, 4096));
            task["retryFrom"] = json!(id);
        }
        if self.retry_from.is_some() || self.diag_file.is_some() {
            task["retryContext"] = context;
        }
        Ok(())
    }

    pub fn execute(&self, opt: &Options, store: &Store, id: &str) -> Result<(u8, Value)> {
        let brief = opt
            .brief
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or(BAD_ARGS)?;
        if !matches!(self.mode.as_str(), "plan" | "patch")
            || (self.mode != "patch" && (self.retry_from.is_some() || self.diag_file.is_some()))
            || (self.patch_out.is_some() && (self.mode != "patch" || self.patch_out == opt.out))
        {
            return Err(BAD_ARGS);
        }
        secret_scan::scan_brief(brief)?;
        let root = super::resolve_repo_root(&opt.cwd)?;
        let focus = super::normalize(&opt.cwd, &root, &self.focus)?;
        let allowed = super::normalize(&opt.cwd, &root, &self.allowed)?;
        let head = super::git(&root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?;
        let head = head
            .status
            .success()
            .then(|| String::from_utf8_lossy(&head.stdout).trim().to_owned());
        let policy = Policy::for_advice()?;
        let model = policy.resolve_model(opt.model.as_deref())?;
        let mut task = json!({"taskId":id,"kind":"advise","mode":self.mode,"repoRoot":root,
            "repo":root.file_name().and_then(|s|s.to_str()),"head":head,"brief":brief,
            "allowedPaths":allowed,"focusFiles":focus});
        task["model"] = json!(model);
        if self.mode == "patch" {
            self.retry_context(store, &mut task)?;
            crate::staging::init_staging(store, &task)?;
        }
        store::atomic(&store.path(id, false)?, &serde_json::to_vec_pretty(&task)?)?;
        if opt.dry_run {
            task["dryRun"] = json!(true);
            return Ok((0, task));
        }
        let result = cua::run(store, &task, &policy, opt.timeout, &model)?;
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
    let model = task["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Neon");
    let mut lines = vec![
        format!("# Gemini {model} 实施蓝图 · {}\n", text(&result["mode"])),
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
