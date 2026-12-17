mod advice;
mod apply;
mod audit;
use crate::{
    Error, Result,
    cua::{self, Driver},
    policy::Policy,
    secret_scan, setting,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const BAD_ARGS: Error = Error(2, "INVALID_ARGUMENTS");
const BAD_GATE: Error = Error(2, "INVALID_GATE_OUTPUT");
struct Options {
    advice: advice::Advice,
    audit: audit::Audit,
    cwd: PathBuf,
    author: String,
    round: u8,
    flags: Vec<String>,
    dry_run: bool,
    inline: Option<PathBuf>,
    base: Option<String>,
    brief: Option<String>,
    timeout: Option<Duration>,
    out: Option<PathBuf>,
    model: Option<String>,
}
impl Options {
    fn parse(mut args: impl Iterator<Item = String>, mode: &str) -> Result<Self> {
        let mut opt = Self {
            advice: advice::Advice::default(),
            audit: audit::Audit::default(),
            cwd: env::current_dir()?,
            author: String::new(),
            round: 1,
            flags: Vec::new(),
            dry_run: false,
            inline: None,
            base: None,
            brief: None,
            timeout: None,
            out: None,
            model: None,
        };
        let mut has_author = false;
        while let Some(item) = args.next() {
            let (key, inline) = item
                .split_once('=')
                .map_or((item.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
            let value = || {
                inline
                    .or_else(|| args.next().filter(|v| !v.starts_with("--")))
                    .ok_or(BAD_ARGS)
            };
            match key {
                "--feature" | "--complex" | "--final" | "--release"
                    if mode == "review" && !item.contains('=') =>
                {
                    opt.flags.push(item)
                }
                "--dry-run" if !item.contains('=') => opt.dry_run = true,
                "--mode" if mode == "advise" => opt.advice.mode = value()?,
                "--retry-from" if mode == "advise" && opt.advice.retry_from.is_none() => {
                    opt.advice.retry_from = Some(value()?)
                }
                "--diag-file" if mode == "advise" && opt.advice.diag_file.is_none() => {
                    opt.advice.diag_file = Some(value()?.into())
                }
                "--allow-path" if mode == "advise" => opt.advice.allowed.push(value()?),
                "--focus" if mode == "advise" => opt.advice.focus.push(value()?),
                "--focus" if mode == "audit" => opt.audit.focus.push(value()?),
                "--patch-out" if mode == "advise" => opt.advice.patch_out = Some(value()?.into()),
                "--cwd" => opt.cwd = value()?.into(),
                "--co-author" if mode == "review" => {
                    let authors = value()?;
                    if !authors
                        .split(',')
                        .all(|a| !a.is_empty() && a.bytes().all(|c| c.is_ascii_lowercase()))
                    {
                        return Err(BAD_ARGS);
                    }
                    opt.flags.extend(["--co-author".to_owned(), authors]);
                }
                "--author" if mode == "review" => {
                    has_author = true;
                    opt.author = value()?.trim().to_ascii_lowercase()
                }
                "--round" if mode == "review" => {
                    opt.round = value()?.parse().map_err(|_| BAD_ARGS)?
                }
                "--timeout" => {
                    let d = Duration::try_from_secs_f64(value()?.parse().map_err(|_| BAD_ARGS)?)
                        .map_err(|_| BAD_ARGS)?;
                    if d.is_zero() {
                        return Err(BAD_ARGS);
                    }
                    opt.timeout = Some(d)
                }
                "--inline-diff" if mode == "review" => opt.inline = Some(value()?.into()),
                "--brief" => opt.brief = Some(value()?),
                "--base" if mode == "review" => opt.base = Some(value()?),
                "--out" => opt.out = Some(value()?.into()),
                "--model" => {
                    let raw = value()?;
                    let norm = crate::policy::normalize_model(&raw).ok_or(BAD_ARGS)?;
                    opt.model = Some(norm.to_owned());
                }
                _ => return Err(BAD_ARGS),
            }
        }
        if !has_author && opt.inline.is_some() {
            opt.author = "gpt".into()
        }
        opt.cwd = opt.cwd.canonicalize()?;
        if !opt.cwd.is_dir()
            || (mode == "review"
                && (!(1..=3).contains(&opt.round)
                    || opt.author.is_empty()
                    || !opt.author.bytes().all(|b| b.is_ascii_lowercase())))
        {
            return Err(BAD_ARGS);
        }
        Ok(opt)
    }

    fn collect(&self, store: &Store) -> Result<(Value, String)> {
        if let Some(path) = &self.inline {
            let diff = fs::read_to_string(path)?;
            let hash = &crate::hash::sha256(diff.as_bytes())[..16];
            let root = resolve_repo_root(&self.cwd)?;
            return Ok((
                json!({"repoRoot":root,"repo":root.file_name().and_then(|s|s.to_str()),"head":"INLINE",
                "base":self.base,"lane":"INLINE","snapshotHash":hash}),
                diff,
            ));
        }
        let (tmp, file) = store::temporary(&store.home.join("tasks"))?;
        drop(file);
        let gate = setting("T3_GATE_BIN", ".t3/bin/t3-gate.mjs")?;
        let mut cmd = Command::new("node");
        cmd.arg(gate).arg("--cwd").arg(&self.cwd).args([
            "--author",
            &self.author,
            "--round",
            &self.round.to_string(),
        ]);
        if let Some(base) = &self.base {
            cmd.arg("--base").arg(base);
        }
        let output = cmd
            .args(&self.flags)
            .args(["--no-gemini-app", "--diff-out"])
            .arg(&tmp.0)
            .output()?;
        if !output.status.success() || output.stdout.len() > 16 << 20 {
            return Err(BAD_GATE);
        }
        let mut info: Value = serde_json::from_slice(&output.stdout).map_err(|_| BAD_GATE)?;
        if ["snapshotHash", "lane"]
            .iter()
            .any(|k| info[k].as_str().is_none_or(str::is_empty))
            || !info["files"]
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        {
            return Err(BAD_GATE);
        }
        let root = resolve_repo_root(&self.cwd)?;
        if let Some(raw) = info["repoRoot"].as_str()
            && Path::new(raw).canonicalize()? != root
        {
            return Err(BAD_GATE);
        }
        info["repoRoot"] = json!(root);
        Ok((info, fs::read_to_string(&tmp.0)?))
    }
    fn pack(&self, store: &Store, id: &str, model: &str) -> Result<Value> {
        let (info, diff) = self.collect(store)?;
        let files = info
            .get("files")
            .map(|v| serde_json::from_value::<Vec<String>>(v.clone()))
            .transpose()?;
        let paths = secret_scan::scan(&diff, files.as_deref().unwrap_or_default())?;
        let task = json!({"taskId":id,"kind":"review","model":model,"repoRoot":info["repoRoot"],"repo":info["repo"],"head":info["head"],"base":info["base"],
            "snapshotHash":info["snapshotHash"],"author":self.author,"round":self.round,"lane":info["lane"],
            "files":files.unwrap_or(paths),"reviewHints":info.get("reviewPromptHints").cloned().unwrap_or_else(||json!([])),
            "reReviewNote":info["reReviewNote"],"brief":self.brief.as_deref().unwrap_or("只读审查本次改动及受影响调用链，先核对测试差异，按证据区分 BLOCK 与 NOTE。"),"diff":diff});
        store::atomic(&store.path(id, false)?, &serde_json::to_vec_pretty(&task)?)?;
        Ok(task)
    }
}

pub(crate) fn git(cwd: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("LC_ALL", "C");
    c
}
pub(crate) fn resolve_repo_root(cwd: &Path) -> Result<PathBuf> {
    let bad = Error(2, "INVALID_REPO_ROOT");
    let out = git(cwd).args(["rev-parse", "--show-toplevel"]).output()?;
    if !out.status.success() {
        if env::var_os("T3_GATE_BIN").is_some() && env::var_os("MOCK_MCP").is_some() {
            return Ok(cwd.to_owned());
        }
        return Err(bad);
    }
    let root = Path::new(
        std::str::from_utf8(&out.stdout)
            .map_err(|_| Error(2, "INVALID_REPO_ROOT"))?
            .trim_end_matches('\n'),
    )
    .canonicalize()?;
    if !root.is_dir() || !cwd.starts_with(&root) {
        return Err(bad);
    }
    Ok(root)
}
fn normalize(cwd: &Path, root: &Path, paths: &[String]) -> Result<Vec<String>> {
    let prefix = cwd.strip_prefix(root).map_err(|_| BAD_ARGS)?;
    paths
        .iter()
        .map(|p| {
            let p = p.strip_suffix('/').unwrap_or(p);
            crate::sandbox::check_target(p)?;
            let path = prefix.join(p);
            let name = path.to_str().ok_or(BAD_ARGS)?;
            crate::sandbox::check_target(name)?;
            Ok(name.to_owned())
        })
        .collect()
}
fn report(task: &Value, result: &Value) -> String {
    fn text(v: &Value) -> &str {
        v.as_str().unwrap_or("")
    }
    let model = task["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Neon");
    let mut lines = if task["kind"] == "audit" {
        let head = task["head"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("NO_HEAD");
        vec![
            format!(
                "# Gemini {model} 扫仓找 Bug · {}\n",
                text(&result["verdict"])
            ),
            format!(
                "{} · {} · {}\n",
                text(&task["repo"]),
                head,
                text(&task["taskId"])
            ),
            text(&result["summary"]).to_owned(),
        ]
    } else {
        vec![
            format!("# Gemini {model} 审查 · {}\n", text(&result["verdict"])),
            format!(
                "{} · {} · R{} · {}\n",
                text(&task["repo"]),
                text(&task["snapshotHash"]),
                task["round"],
                text(&task["taskId"])
            ),
            text(&result["summary"]).to_owned(),
        ]
    };
    for (key, label) in [("blocks", "BLOCK"), ("notes", "NOTE")] {
        for item in result[key].as_array().into_iter().flatten() {
            lines.push(format!("\n## {label} · {}\n", text(&item["title"])));
            if let Some(file) = item["file"].as_str() {
                let line = item
                    .get("line")
                    .map(|l| {
                        format!(
                            ":{}",
                            l.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| l.to_string())
                        )
                    })
                    .unwrap_or_default();
                lines.push(format!("{file}{line}\n"));
            }
            if key == "blocks" {
                for (k, title) in [
                    ("evidence_type", "证据"),
                    ("trigger", "触发"),
                    ("expected", "预期"),
                    ("actual", "实际"),
                    ("impact", "影响"),
                ] {
                    lines.push(format!("- {title}　{}", text(&item[k])));
                }
            } else {
                lines.push(text(&item["detail"]).into());
                if let Some(rule) = item["upgrade_condition"].as_str() {
                    lines.push(format!("升级条件　{rule}"))
                }
            }
        }
    }
    let scope = &result["unchecked_scope"];
    let scope = scope.as_array().map_or_else(
        || text(scope).to_owned(),
        |a| a.iter().map(text).collect::<Vec<_>>().join("\n"),
    );
    if !scope.is_empty() {
        lines.push(format!("\n## 未验范围\n\n{scope}"))
    }
    lines.join("\n") + "\n"
}
pub fn execute(mut args: impl Iterator<Item = String>) -> Result<(u8, Value)> {
    let command = args.next().ok_or(BAD_ARGS)?;
    if command == "apply-verified" {
        return apply::execute(args);
    }
    if matches!(command.as_str(), "enable" | "disable" | "status") {
        if args.next().is_some() {
            return Err(Error(2, "UNEXPECTED_ARGUMENTS"));
        }
        let mut policy = Policy::load()?;
        if command != "status" {
            policy.enabled = command == "enable";
            policy.save()?;
            return Ok((0, json!(policy)));
        }
        return Ok(
            match Driver::check().and_then(|d| d.window("t3-gemini-review-status")) {
                Ok(win) => (
                    0,
                    json!({"available":true,"policy":policy,"pid":win["pid"],"window_id":win["window_id"]}),
                ),
                Err(e) => (5, json!({"available":false,"policy":policy,"error":e.1})),
            },
        );
    }
    if !matches!(command.as_str(), "pack" | "run" | "advise" | "audit") {
        return Err(BAD_ARGS);
    }
    let mode = match command.as_str() {
        "advise" => "advise",
        "audit" => "audit",
        _ => "review",
    };
    let opt = Options::parse(args, mode)?;
    let id = store::nonce()?;
    let store = Store::open()?;
    if command == "advise" {
        return opt.advice.execute(&opt, &store, &id);
    }
    if command == "audit" {
        return opt.audit.execute(&opt, &store, &id);
    }
    let pack_model = Policy::for_advice()?.resolve_model(opt.model.as_deref())?;
    let mut task = opt.pack(&store, &id, &pack_model)?;
    if command == "pack" {
        return Ok((0, task));
    }
    let policy = Policy::load()?;
    let model = policy.resolve_model(opt.model.as_deref())?;
    task["model"] = json!(model);
    store::atomic(&store.path(&id, false)?, &serde_json::to_vec_pretty(&task)?)?;
    if opt.dry_run {
        Driver::check()?;
        task["dryRun"] = json!(true);
        return Ok((0, task));
    }
    let mut result = cua::run(&store, &task, &policy, opt.timeout, &model)?;
    if let Some(path) = opt.out {
        store::atomic(&path, report(&task, &result).as_bytes())?
    }
    result["snapshotHash"] = task["snapshotHash"].take();
    result["lane"] = task["lane"].take();
    Ok((0, result))
}
