mod common;
use common::{Fixture, Test, output};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[test]
fn policy_status_and_pack() -> Test {
    let f = Fixture::new()?;
    let status = output(f.cli("status").output()?, 0)?;
    assert_eq!(status["window_id"], 8);
    assert_eq!(status["policy"]["enabled"], false);
    let off = output(
        f.cli("status")
            .env("CUA_DRIVER_BIN", f.dir.join("absent"))
            .output()?,
        5,
    )?;
    assert_eq!(off["available"], false);
    for (cmd, enabled) in [("enable", true), ("disable", false)] {
        let p = output(f.cli(cmd).output()?, 0)?;
        assert_eq!(p["enabled"], enabled);
        assert_eq!(p["custom"], 1);
        let saved: Value = serde_json::from_slice(&fs::read(f.dir.join("policy.json"))?)?;
        assert_eq!(p, saved)
    }
    let task = output(
        f.cli("pack")
            .args(["--round=2", "--brief", "hello"])
            .output()?,
        0,
    )?;
    assert_eq!(task["files"], json!(["src/lib.rs"]));
    assert_eq!(task["round"], 2);
    assert_eq!(task["author"], "gpt");
    assert_eq!(task["brief"], "hello");
    assert_eq!(task["snapshotHash"].as_str().ok_or("hash")?.len(), 16);
    let saved = f
        .queue
        .join("tasks")
        .join(format!("{}.json", task["taskId"].as_str().ok_or("id")?));
    assert_eq!(fs::metadata(saved)?.permissions().mode() & 0o777, 0o600);
    for p in [&f.queue, &f.queue.join("tasks"), &f.queue.join("results")] {
        assert_eq!(fs::metadata(p)?.permissions().mode() & 0o777, 0o700)
    }
    assert_eq!(
        output(f.cli("run").arg("--dry-run").output()?, 0)?["dryRun"],
        true
    );
    output(f.cli("pack").args(["--round", "4"]).output()?, 2)?;
    fs::write(f.dir.join("policy.json"), "{}")?;
    assert_eq!(
        output(f.cli("status").output()?, 2)?["error"],
        "INVALID_POLICY"
    );
    Ok(())
}
#[test]
fn gate_contract_and_fail_closed() -> Test {
    let f = Fixture::new()?;
    fs::write(
        f.dir.join("gate.mjs"),
        r#"import fs from 'node:fs';
const args=process.argv.slice(2);
for(const x of ['--no-gemini-app','--co-author','neon,ember','--feature','--complex','--release','--final','--base','main','--diff-out']) if(!args.includes(x)) process.exit(2);
fs.writeFileSync(args[args.indexOf('--diff-out')+1],'+change\n');
console.log(JSON.stringify({repo:'repo',repoRoot:process.cwd(),head:'abc',snapshotHash:'123456',lane:'YELLOW',files:[process.env.PATH_SAMPLE||'lib.rs'],reviewPromptHints:['hint'],reReviewNote:'again'}));"#,
    )?;
    let pack = || {
        let mut c = f.command(env!("CARGO_BIN_EXE_t3-gemini-review"));
        c.args([
            "pack",
            "--author",
            "GPT",
            "--co-author",
            "neon,ember",
            "--feature",
            "--complex",
            "--final",
            "--release",
            "--base",
            "main",
        ]);
        c
    };
    let task = output(pack().output()?, 0)?;
    assert_eq!(task["diff"], "+change\n");
    assert_eq!(task["reviewHints"], json!(["hint"]));
    assert_eq!(task["reReviewNote"], "again");
    output(pack().env("PATH_SAMPLE", "src/.env.local").output()?, 11)?;
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), 1);
    Ok(())
}
#[test]
fn added_secrets_and_diff_headers() -> Test {
    let f = Fixture::new()?;
    let fake = "X".repeat(36);
    for diff in [
        "+++ b/.env.production".to_owned(),
        "rename from secrets/.ENV".to_owned(),
        "diff --git \"a/a b/.env\" \"b/ok\"".to_owned(),
        concat!("+-----BEGIN RSA ", "PRIVATE KEY-----").to_owned(),
        format!("+AKIA{fake}"),
        format!("+ghp_{fake}"),
        format!("+sk-{fake}"),
        format!("+AIza{fake}"),
    ] {
        fs::write(f.dir.join("change.diff"), diff)?;
        assert_eq!(
            output(f.cli("run").output()?, 11)?["error"],
            "SENSITIVE_DIFF"
        );
    }
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), 0);
    assert!(!f.queue.join("calls").exists());
    fs::write(f.dir.join("change.diff"), format!("-ghp_{fake}\n+ok"))?;
    output(f.cli("pack").output()?, 0)?;
    Ok(())
}
#[test]
fn success_background_and_menu() -> Test {
    for mode in ["pass", "menu"] {
        let f = Fixture::new()?;
        let path = f.dir.join("review.md");
        let result = output(
            f.cli("run")
                .env("MOCK_MODE", mode)
                .arg("--out")
                .arg(&path)
                .output()?,
            0,
        )?;
        assert_eq!(result["verdict"], "PASS");
        assert_eq!(result["lane"], "INLINE");
        assert!(fs::read_to_string(&path)?.contains("## 未验范围\n\nmanual"));
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
        let calls = fs::read_to_string(f.queue.join("calls"))?;
        assert_eq!(calls.contains("invoke_menu"), mode == "menu");
        assert!(calls.contains("type_text"));
        assert!(!calls.contains("+added"));
        assert!(!f.queue.join("dispatch.lock").exists());
    }
    Ok(())
}
#[test]
fn failure_modes_and_release() -> Test {
    let f = Fixture::new()?;
    for (mode, code, error) in [
        ("unavailable", 5, "GEMINI_WINDOW_UNAVAILABLE"),
        ("other", 5, "MODEL_NOT_NEON"),
        ("mode", 5, "TASK_MODE_UNAVAILABLE"),
        ("refused", 5, "CUA_UNAVAILABLE"),
        ("missing", 3, "RESULT_NOT_SUBMITTED"),
        ("permission", 3, "NEEDS_INTERACTION"),
        ("slow", 4, "RUN_TIMEOUT"),
        ("busy", 4, "RUN_TIMEOUT"),
        ("mismatch", 2, "RESULT_TASK_MISMATCH"),
    ] {
        let timeout = if code == 4 { "0.8" } else { "2" };
        let r = output(
            f.cli("run")
                .env("MOCK_MODE", mode)
                .args(["--timeout", timeout])
                .output()?,
            code,
        )?;
        assert_eq!(r["error"], error, "{mode}");
        assert!(!f.queue.join("dispatch.lock").exists(), "{mode}");
    }
    Ok(())
}
#[test]
fn stale_dead_and_live_locks() -> Test {
    let f = Fixture::new()?;
    fs::create_dir(&f.queue)?;
    let path = f.queue.join("dispatch.lock");
    let live = std::process::id();
    fs::write(
        &path,
        json!({"pid":live,"taskId":"living_owner"}).to_string(),
    )?;
    let err = output(
        f.cli("run")
            .env("T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS", "30")
            .output()?,
        4,
    )?;
    assert_eq!(err["error"], "DISPATCH_TIMEOUT");
    assert!(path.exists());
    let reaper = fs::File::open(&path)?;
    reaper.lock()?;
    fs::write(&path, json!({"pid":live,"createdAtMs":1}).to_string())?;
    let locked = output(
        f.cli("run")
            .env("T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS", "30")
            .output()?,
        4,
    )?;
    assert_eq!(locked["error"], "DISPATCH_TIMEOUT");
    drop(reaper);
    for lock in [
        json!({"pid":live,"createdAtMs":1}),
        json!({"pid":2147483647}),
    ] {
        fs::write(&path, lock.to_string())?;
        output(f.cli("run").output()?, 0)?;
        assert!(!path.exists());
    }
    Ok(())
}
#[test]
fn serialized_dispatch_parallel_wait() -> Test {
    let f = Fixture::new()?;
    let spawn = || {
        f.cli("run")
            .env("MOCK_MODE", "busy")
            .args(["--timeout", "6"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    let first = spawn()?;
    let second = spawn()?;
    let start = Instant::now();
    let log = loop {
        let s = fs::read_to_string(f.queue.join("sequence")).unwrap_or_default();
        if s.lines().count() >= 4 && !f.queue.join("dispatch.lock").exists() {
            break s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "failed to overlap result polling: {s}"
        );
        thread::sleep(Duration::from_millis(10))
    };
    let rows: Vec<_> = log.lines().collect();
    let a = rows[0].strip_prefix("start ").ok_or("first")?;
    let b = rows[2].strip_prefix("start ").ok_or("second")?;
    assert_ne!(a, b);
    assert_eq!(rows[1], format!("end {a}"));
    assert_eq!(rows[3], format!("end {b}"));
    for id in [b, a] {
        let result = json!({"task_id":id,"verdict":"PASS","summary":id,"blocks":[],"notes":[]});
        let tmp = f.queue.join("test.tmp");
        fs::write(&tmp, result.to_string())?;
        fs::rename(tmp, f.queue.join("results").join(format!("{id}.json")))?;
    }
    for child in [first, second] {
        let r = output(child.wait_with_output()?, 0)?;
        assert_eq!(r["summary"], r["task_id"]);
    }
    Ok(())
}

#[test]
fn advice_dry_run_and_input_validation() -> Test {
    let f = Fixture::new()?;
    fs::remove_file(f.dir.join("policy.json"))?;
    let dry = || {
        let mut c = f.cli("advise");
        c.env("CUA_DRIVER_BIN", f.dir.join("absent"))
            .arg("--dry-run");
        c
    };
    for args in [
        vec![],
        vec!["--brief", " "],
        vec!["--brief", "task", "--mode", "review"],
        vec!["--brief", "task", "--author", "gpt"],
        vec!["--brief", "task", "--focus", "../escape"],
        vec!["--brief", "task", "--allow-path", "/src"],
        vec!["--brief", "task", "--allow-path", "src/.env"],
        vec!["--brief", "task", "--timeout", "0"],
    ] {
        output(dry().args(args).output()?, 2)?;
    }
    let fake = format!("goal\nhidden sk-{}", "X".repeat(32));
    let result = output(dry().args(["--brief", &fake]).output()?, 11)?;
    assert_eq!(result, json!({"error":"SENSITIVE_BRIEF"}));
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), 0);
    let task = output(
        dry()
            .current_dir(&f.dir)
            .arg("--cwd")
            .arg(&f.repo)
            .args([
                "--brief",
                "goal",
                "--allow-path",
                "src/",
                "--allow-path=README.md",
                "--focus",
                "src/lib.rs",
                "--focus=README.md",
            ])
            .output()?,
        0,
    )?;
    assert_eq!(task["mode"], "plan");
    assert_eq!(task["kind"], "advise");
    assert_eq!(task["dryRun"], true);
    assert_eq!(task["repoRoot"], json!(f.repo.canonicalize()?));
    assert_eq!(task["allowedPaths"], json!(["src", "README.md"]));
    assert_eq!(task["focusFiles"], json!(["src/lib.rs", "README.md"]));
    let file = f
        .queue
        .join("tasks")
        .join(format!("{}.json", task["taskId"].as_str().ok_or("id")?));
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_slice(&fs::read(file)?)?;
    assert!(saved.get("dryRun").is_none());
    assert_eq!(saved["brief"], "goal");
    assert!(!f.queue.join("calls").exists());
    Ok(())
}

#[test]
fn advice_background_plan_patch_and_artifacts() -> Test {
    for mode in ["plan", "patch"] {
        let f = Fixture::new()?;
        let report = f.dir.join("advice.md");
        let diff = f.dir.join("proposal.diff");
        let mut c = f.cli("advise");
        c.env("MOCK_MODE", mode)
            .args(["--brief", "private goal", "--allow-path", "src", "--out"])
            .arg(&report);
        if mode == "patch" {
            fs::create_dir(f.repo.join("src"))?;
            fs::write(f.repo.join("src/lib.rs"), "old\n")?;
            c.args(["--mode", "patch", "--patch-out"]).arg(&diff);
        } else {
            fs::remove_file(f.dir.join("policy.json"))?;
        }
        let result = output(c.output()?, 0)?;
        assert_eq!(result["kind"], "advise");
        assert_eq!(result["mode"], mode);
        assert!(result["submittedAt"].is_string());
        assert!(result.get("verdict").is_none());
        assert_eq!(fs::metadata(&report)?.permissions().mode() & 0o777, 0o600);
        let md = fs::read_to_string(report)?;
        for text in [
            "blueprint",
            "src/lib.rs",
            "why",
            "run",
            "sample",
            "stable",
            "empty",
            "risk",
        ] {
            assert!(md.contains(text), "{text}");
        }
        if mode == "patch" {
            let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
            assert!(fs::read_to_string(&diff)?.ends_with(patch));
            assert_eq!(result["patchReceipt"]["replayVerified"], true);
            assert_eq!(result["patch"], fs::read_to_string(&diff)?);
            assert!(md.contains(patch));
            assert_eq!(fs::metadata(&diff)?.permissions().mode() & 0o777, 0o600);
        } else {
            assert!(!diff.exists());
        }
        let calls = fs::read_to_string(f.queue.join("calls"))?;
        assert!(calls.contains("advise_submit_result"));
        assert!(!calls.contains("private goal"));
        assert!(!f.queue.join("dispatch.lock").exists());
    }
    Ok(())
}

#[test]
fn advice_rechecks_export_and_permission_buttons() -> Test {
    let f = Fixture::new()?;
    let diff = f.dir.join("proposal.diff");
    for (mode, code, error) in [
        ("forged", 2, "INVALID_PATCH_RECEIPT"),
        ("bare", 3, "NEEDS_INTERACTION"),
        ("missing", 3, "RESULT_NOT_SUBMITTED"),
        ("busy", 4, "RUN_TIMEOUT"),
        ("other", 5, "MODEL_NOT_NEON"),
    ] {
        let timeout = if code == 4 { "0.8" } else { "2" };
        let result = output(
            f.cli("advise")
                .env("MOCK_MODE", mode)
                .args([
                    "--brief",
                    "goal",
                    "--mode",
                    "patch",
                    "--allow-path",
                    "tests",
                    "--timeout",
                    timeout,
                    "--patch-out",
                ])
                .arg(&diff)
                .output()?,
            code,
        )?;
        assert_eq!(result["error"], error, "{mode}");
        assert!(!diff.exists());
    }
    assert!(fs::read_to_string(f.queue.join("calls"))?.contains("|允许|Allow"));
    Ok(())
}

#[test]
fn audit_dry_run_and_input_validation() -> Test {
    let f = Fixture::new()?;
    let dry = || {
        let mut c = f.cli("audit");
        c.env("CUA_DRIVER_BIN", f.dir.join("absent"))
            .arg("--dry-run");
        c
    };
    for args in [
        vec![],
        vec!["--brief", " "],
        vec!["--brief", "goal", "--author", "gpt"],
        vec!["--brief", "goal", "--mode", "plan"],
        vec!["--brief", "goal", "--round", "1"],
        vec!["--brief", "goal", "--base", "main"],
        vec!["--brief", "goal", "--inline-diff", "change.diff"],
        vec!["--brief", "goal", "--allow-path", "src"],
        vec!["--brief", "goal", "--patch-out", "p.diff"],
        vec!["--brief", "goal", "--feature"],
        vec!["--brief", "goal", "--complex"],
        vec!["--brief", "goal", "--final"],
        vec!["--brief", "goal", "--release"],
        vec!["--brief", "goal", "--focus", "../x"],
        vec!["--brief", "goal", "--focus", ".env"],
        vec!["--brief", "goal", "--timeout", "0"],
    ] {
        output(dry().args(args).output()?, 2)?;
    }
    let fake = format!("hunt sk-{}", "X".repeat(32));
    let result = output(dry().args(["--brief", &fake]).output()?, 11)?;
    assert_eq!(result, json!({"error": "SENSITIVE_BRIEF"}));
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), 0);
    let task = output(
        dry()
            .current_dir(&f.dir)
            .arg("--cwd")
            .arg(&f.repo)
            .args([
                "--brief",
                "hunt bugs",
                "--focus",
                "src/lib.rs",
                "--focus",
                "dir/",
                "--focus=README.md",
            ])
            .output()?,
        0,
    )?;
    assert_eq!(task["kind"], "audit");
    assert_eq!(task["dryRun"], true);
    assert_eq!(task["brief"], "hunt bugs");
    assert_eq!(
        task["focusFiles"],
        json!(["src/lib.rs", "dir", "README.md"])
    );
    assert_eq!(task["repoRoot"], json!(f.repo.canonicalize()?));
    assert_eq!(task["repo"], "repo");
    let file = f
        .queue
        .join("tasks")
        .join(format!("{}.json", task["taskId"].as_str().ok_or("id")?));
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_slice(&fs::read(file)?)?;
    assert!(saved.get("dryRun").is_none());
    assert_eq!(saved["kind"], "audit");
    assert_eq!(
        saved["focusFiles"],
        json!(["src/lib.rs", "dir", "README.md"])
    );
    assert_eq!(saved["head"], task["head"]);
    assert!(!f.queue.join("calls").exists());
    Ok(())
}

#[test]
fn audit_background_report() -> Test {
    let f = Fixture::new()?;
    let path = f.dir.join("audit.md");
    let result = output(
        f.cli("audit")
            .env("MOCK_MODE", "auditblock")
            .args(["--brief", "hunt bugs", "--focus", "src/lib.rs", "--out"])
            .arg(&path)
            .output()?,
        0,
    )?;
    assert_eq!(result["verdict"], "BLOCK");
    assert_eq!(result["summary"], "found bug");
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let md = fs::read_to_string(&path)?;
    assert!(md.contains("# Gemini Neon 扫仓找 Bug · BLOCK"), "{md}");
    assert!(md.contains("## BLOCK · race"), "{md}");
    assert!(md.contains("src/lib.rs:3"), "{md}");
    assert!(md.contains("升级条件"), "{md}");
    assert!(md.contains("repro"), "{md}");
    assert!(md.contains("## 未验范围\n\nmanual"), "{md}");
    assert!(!md.contains("null"), "{md}");
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(calls.contains("review_submit_result"), "{calls}");
    assert!(!calls.contains("advise_submit_result"), "{calls}");
    assert!(!f.queue.join("dispatch.lock").exists());
    Ok(())
}

#[test]
fn subdirectory_and_git_env() -> Test {
    let f = Fixture::new()?;
    assert!(f.command("git").args(["init", "-q"]).status()?.success());
    fs::create_dir(f.repo.join("src"))?;
    for cmd in ["advise", "audit"] {
        let mut c = f.cli(cmd);
        if cmd == "advise" {
            c.args(["--mode", "patch", "--allow-path", "lib.rs"]);
        }
        let task = output(
            c.args([
                "--cwd",
                "src",
                "--brief",
                "check",
                "--focus",
                "lib.rs",
                "--dry-run",
            ])
            .env("GIT_DIR", "bogus")
            .env("GIT_WORK_TREE", "bogus")
            .output()?,
            0,
        )?;
        assert_eq!(task["repoRoot"], json!(f.repo.canonicalize()?));
        assert_eq!(task["focusFiles"], json!(["src/lib.rs"]));
        if cmd == "advise" {
            assert_eq!(task["allowedPaths"], task["focusFiles"]);
        }
    }
    Ok(())
}

#[test]
fn matching_hash_without_sealed_manifest_is_rejected() -> Test {
    let f = Fixture::new()?;
    let child = f
        .cli("advise")
        .env("MOCK_MODE", "busy")
        .args([
            "--brief",
            "test",
            "--mode",
            "patch",
            "--allow-path",
            "src",
            "--timeout",
            "5",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let start = Instant::now();
    let id = loop {
        let log = fs::read_to_string(f.queue.join("sequence")).unwrap_or_default();
        if let Some(id) = log.lines().find_map(|s| s.strip_prefix("end ")) {
            break id.to_owned();
        }
        assert!(start.elapsed() < Duration::from_secs(4));
        thread::sleep(Duration::from_millis(10));
    };
    let patch = "--- a/other\n+++ b/other\n@@ -1 +1 @@\n-old\n+new\n";
    let forged = json!({"kind":"advise","task_id":id,"mode":"patch","plan":[{"file":"other","action":"modify","rationale":"test"}],"summary":"done","invariants":[],"test_cases":[],"patch":patch,
        "patchReceipt":{"taskId":id,"patchSha256":t3_gemini_review::hash::sha256(patch.as_bytes()),"generatedBy":"staging_git_diff_v2","replayVerified":true,"baseFiles":{},"targetFiles":{}}});
    let path = f.queue.join(format!("results/{id}.json"));
    t3_gemini_review::store::atomic(&path, &serde_json::to_vec(&forged)?).map_err(|e| e.1)?;
    assert_eq!(
        output(child.wait_with_output()?, 2)?["error"],
        "INVALID_PATCH_RECEIPT"
    );
    Ok(())
}

#[test]
fn regression_advise_focus_directory() -> Test {
    let f = Fixture::new()?;
    fs::create_dir(f.repo.join("src"))?;
    let task = output(
        f.cli("advise")
            .args([
                "--mode",
                "patch",
                "--brief",
                "test",
                "--allow-path",
                "src/",
                "--focus",
                "src/",
                "--dry-run",
            ])
            .output()?,
        0,
    )?;
    assert_eq!(task["focusFiles"], json!(["src"]));
    assert_eq!(task["allowedPaths"], task["focusFiles"]);
    Ok(())
}

#[test]
fn v2_retry_context_and_rejections() -> Test {
    let f = Fixture::new()?;
    fs::create_dir(f.repo.join("src"))?;
    fs::write(f.repo.join("src/lib.rs"), "old\n")?;
    let patch = || {
        let mut cmd = f.cli("advise");
        cmd.args([
            "--brief",
            "fix",
            "--mode",
            "patch",
            "--allow-path",
            "src/lib.rs",
        ]);
        cmd
    };
    let first = output(patch().env("MOCK_MODE", "patch").output()?, 0)?;
    let prev = first["task_id"].as_str().ok_or("id")?;
    let diag = f.dir.join("diagnostics");
    fs::write(&diag, "assertion failed")?;
    let retry = |id: &str| {
        let mut cmd = patch();
        cmd.args(["--dry-run", "--retry-from", id, "--diag-file"])
            .arg(&diag);
        cmd
    };
    let task = output(retry(prev).output()?, 0)?;
    assert_eq!(task["retryFrom"], prev);
    assert_eq!(task["retryContext"]["patch"], first["patch"]);
    assert_eq!(task["retryContext"]["summary"], first["summary"]);
    assert_eq!(task["retryContext"]["diagnostics"], "assertion failed");
    assert_eq!(
        output(retry(task["taskId"].as_str().ok_or("retry")?).output()?, 2)?["error"],
        "MAX_RETRY_DEPTH_EXCEEDED"
    );
    output(retry("../invalid").output()?, 2)?;
    output(retry("missing123").output()?, 2)?;
    output(
        retry(prev)
            .args(["--cwd", f.dir.to_str().ok_or("dir")?])
            .output()?,
        2,
    )?;
    for mode in ["audit", "run", "advise"] {
        output(
            f.cli(mode)
                .args(["--dry-run", "--brief", "fix", "--retry-from", prev])
                .output()?,
            2,
        )?;
        output(
            f.cli(mode)
                .args(["--dry-run", "--brief", "fix", "--diag-file"])
                .arg(&diag)
                .output()?,
            2,
        )?;
    }
    fs::write(&diag, "x".repeat(16385))?;
    output(retry(prev).output()?, 2)?;
    fs::write(&diag, format!("sk-{}", "x".repeat(25)))?;
    output(retry(prev).output()?, 11)?;
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), 2);
    Ok(())
}

#[test]
fn policy_model_normalization_and_rejection() -> Test {
    let f = Fixture::new()?;
    let path = f.dir.join("policy.json");
    let base: Value = serde_json::from_slice(&fs::read(&path)?)?;
    for (raw, expected) in [("carbon", "Carbon"), ("CARBON", "Carbon"), ("neon", "Neon")] {
        let mut p = base.clone();
        p["model"] = json!(raw);
        fs::write(&path, p.to_string())?;
        let status = output(f.cli("status").output()?, 0)?;
        assert_eq!(status["policy"]["model"], expected);
    }
    for bad in [json!("Hydrogen"), json!(""), json!(123), json!(null)] {
        let mut p = base.clone();
        p["model"] = bad;
        fs::write(&path, p.to_string())?;
        assert_eq!(
            output(f.cli("status").output()?, 2)?["error"],
            "INVALID_POLICY"
        );
    }
    let mut budget = base;
    budget["timeoutSec"] = json!(1800);
    budget["activityExtendSec"] = json!(300);
    budget["activityMaxSec"] = json!(1800);
    budget["totalHardCapSec"] = json!(1950);
    fs::write(&path, budget.to_string())?;
    let status = output(f.cli("status").output()?, 0)?;
    let p = &status["policy"];
    assert_eq!(p["model"], "Neon");
    assert_eq!(p["timeoutSec"], 1800);
    assert_eq!(p["activityExtendSec"], 300);
    assert_eq!(p["activityMaxSec"], 1800);
    assert_eq!(p["totalHardCapSec"], 1950);
    Ok(())
}

#[test]
fn model_priority_cli_env_policy() -> Test {
    let f = Fixture::new()?;
    let path = f.dir.join("policy.json");
    let base: Value = serde_json::from_slice(&fs::read(&path)?)?;

    let mut carbon_policy = base.clone();
    carbon_policy["model"] = json!("Carbon");
    fs::write(&path, carbon_policy.to_string())?;
    let res = output(f.cli("run").env("MOCK_MODE", "carbon").output()?, 0)?;
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");

    fs::write(&path, base.to_string())?;
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbon")
            .env("T3_GEMINI_REVIEW_MODEL", "carbon")
            .output()?,
        0,
    )?;
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");

    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbon")
            .env("T3_GEMINI_REVIEW_MODEL", "Neon")
            .args(["--model", "carbon"])
            .output()?,
        0,
    )?;
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");

    output(f.cli("run").args(["--model", "Hydrogen"]).output()?, 2)?;
    output(f.cli("run").arg("--model=").output()?, 2)?;
    output(
        f.cli("run")
            .env("T3_GEMINI_REVIEW_MODEL", "Hydrogen")
            .output()?,
        2,
    )?;
    for cmd in ["advise", "audit"] {
        output(
            f.cli(cmd)
                .args(["--dry-run", "--brief", "goal", "--model", "Hydrogen"])
                .output()?,
            2,
        )?;
    }
    Ok(())
}

#[test]
fn carbon_auto_switch() -> Test {
    let f = Fixture::new()?;
    let report = f.dir.join("report.md");
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbon")
            .args(["--model", "carbon", "--out"])
            .arg(&report)
            .output()?,
        0,
    )?;
    assert_eq!(res["verdict"], "PASS");
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(calls.contains(":3\""), "{calls}");
    assert!(calls.contains(":10\""), "{calls}");
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");
    let md = fs::read_to_string(&report)?;
    assert!(md.contains("# Gemini Carbon 审查 · PASS"), "{md}");
    Ok(())
}

#[test]
fn carbon_audit_report_title() -> Test {
    let f = Fixture::new()?;
    let report = f.dir.join("audit.md");
    let res = output(
        f.cli("audit")
            .env("MOCK_MODE", "carbonaudit")
            .args([
                "--model",
                "carbon",
                "--brief",
                "hunt bugs",
                "--focus",
                "src/lib.rs",
                "--out",
            ])
            .arg(&report)
            .output()?,
        0,
    )?;
    assert_eq!(res["verdict"], "BLOCK");
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");
    let md = fs::read_to_string(&report)?;
    assert!(md.contains("# Gemini Carbon 扫仓找 Bug · BLOCK"), "{md}");
    Ok(())
}

#[test]
fn pack_persists_resolved_model_and_validates_env_before_landing() -> Test {
    let f = Fixture::new()?;
    let saved_model = |task: &Value| -> Test<String> {
        let id = task["taskId"].as_str().ok_or("taskId")?;
        let saved: Value =
            serde_json::from_slice(&fs::read(f.queue.join(format!("tasks/{id}.json")))?)?;
        assert_eq!(saved, *task);
        Ok(saved["model"].as_str().ok_or("saved model")?.to_owned())
    };
    let task = output(f.cli("pack").args(["--model", "Carbon"]).output()?, 0)?;
    assert_eq!(task["model"], "Carbon");
    assert_eq!(saved_model(&task)?, "Carbon");

    let before = fs::read_dir(f.queue.join("tasks"))?.count();
    let bad = output(
        f.cli("pack")
            .env("T3_GEMINI_REVIEW_MODEL", "Hydrogen")
            .output()?,
        2,
    )?;
    assert_eq!(bad["error"], "INVALID_ARGUMENTS");
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), before);

    let path = f.dir.join("policy.json");
    let mut p: Value = serde_json::from_slice(&fs::read(&path)?)?;
    p["model"] = json!("Carbon");
    fs::write(&path, p.to_string())?;
    let task = output(f.cli("pack").output()?, 0)?;
    assert_eq!(task["model"], "Carbon");
    assert_eq!(saved_model(&task)?, "Carbon");
    Ok(())
}

#[test]
fn empty_model_env_is_rejected_without_cli_override() -> Test {
    let f = Fixture::new()?;
    for raw in ["", "   "] {
        output(
            f.cli("run")
                .env("T3_GEMINI_REVIEW_MODEL", raw)
                .arg("--dry-run")
                .output()?,
            2,
        )?;
    }
    let before = fs::read_dir(f.queue.join("tasks"))?.count();
    let bad = output(f.cli("pack").env("T3_GEMINI_REVIEW_MODEL", "").output()?, 2)?;
    assert_eq!(bad["error"], "INVALID_ARGUMENTS");
    assert_eq!(fs::read_dir(f.queue.join("tasks"))?.count(), before);

    // An explicit valid --model keeps highest priority over a bad env value.
    let task = output(
        f.cli("pack")
            .env("T3_GEMINI_REVIEW_MODEL", "")
            .args(["--model", "Carbon"])
            .output()?,
        0,
    )?;
    assert_eq!(task["model"], "Carbon");
    Ok(())
}
