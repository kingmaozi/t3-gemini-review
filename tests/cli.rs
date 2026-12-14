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
for(const x of ['--no-gemini-app','--feature','--complex','--release','--final','--base','main','--diff-out']) if(!args.includes(x)) process.exit(2);
fs.writeFileSync(args[args.indexOf('--diff-out')+1],'+change\n');
console.log(JSON.stringify({repo:'repo',repoRoot:process.cwd(),head:'abc',snapshotHash:'123456',lane:'YELLOW',files:[process.env.PATH_SAMPLE||'lib.rs'],reviewPromptHints:['hint'],reReviewNote:'again'}));"#,
    )?;
    let pack = || {
        let mut c = f.command(env!("CARGO_BIN_EXE_t3-gemini-review"));
        c.args([
            "pack",
            "--author",
            "GPT",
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
        "+-----BEGIN RSA PRIVATE KEY-----".to_owned(),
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
        ("slow", 4, "REVIEW_TIMEOUT"),
        ("busy", 4, "REVIEW_TIMEOUT"),
        ("mismatch", 2, "RESULT_TASK_MISMATCH"),
    ] {
        let timeout = if code == 4 { "0.1" } else { "2" };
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
    assert_eq!(err["error"], "DISPATCH_LOCK_TIMEOUT");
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
    assert_eq!(locked["error"], "DISPATCH_LOCK_TIMEOUT");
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
