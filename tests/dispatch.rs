mod common;
use common::{Fixture, Test, output};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::symlink,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[test]
fn delayed_chat_mode_model_send_and_confirmation() -> Test {
    let f = Fixture::new()?;
    let result = output(
        f.cli("run")
            .env("MOCK_MODE", "delayed")
            .env_remove("T3_GEMINI_REVIEW_UI_RETRY_MS")
            .args(["--timeout", "6"])
            .output()?,
        0,
    )?;
    let id = result["task_id"].as_str().ok_or("task id")?;
    for marker in ["new", "anim", "model", "ready", "confirm"] {
        assert!(f.queue.join(format!("{marker}-{id}")).exists(), "{marker}");
    }
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert_eq!(calls.matches("send_button|stop_button").count(), 3);
    assert_eq!(calls.matches(" type_text ").count(), 1);
    Ok(())
}

#[test]
fn slow_ax_reads_keep_a_full_budget_after_resend() -> Test {
    let f = Fixture::new()?;
    output(
        f.cli("run")
            .env("MOCK_MODE", "slowretry")
            .env("T3_GEMINI_REVIEW_UI_RETRY_MS", "3000")
            .args(["--timeout", "15"])
            .output()?,
        0,
    )?;
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    let mut reads = calls
        .lines()
        .filter_map(|line| line.split_once(" get_window_state ").map(|(_, args)| args))
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    assert_eq!(
        reads.next().ok_or("missing initial snapshot")?["timeout_ms"],
        5000
    );
    let checks: Vec<_> = reads
        .filter(|args| args["query"] == "send_button|stop_button|AXTextArea")
        .collect();
    assert!(checks.len() >= 2);
    for args in checks {
        assert_eq!(args["timeout_ms"], 2500);
    }
    assert_eq!(
        fs::read_to_string(f.queue.join("sequence"))?
            .matches("end ")
            .count(),
        2
    );
    Ok(())
}

#[test]
fn draft_is_cleared_and_input_token_refreshed() -> Test {
    for mode in [
        "draft",
        "drafttext",
        "draftbutton",
        "draftprompt",
        "uncleared",
    ] {
        let f = Fixture::new()?;
        let out = f.cli("run").env("MOCK_MODE", mode).output()?;
        let calls = fs::read_to_string(f.queue.join("calls"))?;
        assert_eq!(calls.matches(" set_value ").count(), 1, "{mode}");
        if mode == "uncleared" {
            output(out, 5)?;
            assert!(!calls.contains(" type_text "));
        } else {
            output(out, 0)?;
            assert_eq!(calls.matches(" type_text ").count(), 1);
        }
    }
    Ok(())
}

#[test]
fn resend_once_or_clean_failed_prompt() -> Test {
    for (mode, code, presses, error) in [
        ("retry", 0, 2, ""),
        ("stuck", 5, 2, "SEND_NOT_CONFIRMED"),
        ("stalled", 5, 1, "SEND_NOT_CONFIRMED"),
        ("nosend", 5, 0, "AX_TARGET_UNAVAILABLE"),
    ] {
        let f = Fixture::new()?;
        let mut command = f.cli("run");
        if mode == "retry" {
            command
                .env_remove("T3_GEMINI_REVIEW_UI_RETRY_MS")
                .args(["--timeout", "6"]);
        }
        let start = Instant::now();
        let result = output(command.env("MOCK_MODE", mode).output()?, code)?;
        if mode == "retry" {
            assert!(start.elapsed() >= Duration::from_millis(1500));
        }
        let log = fs::read_to_string(f.queue.join("sequence"))?;
        assert_eq!(log.matches("end ").count(), presses, "{mode}");
        let calls = fs::read_to_string(f.queue.join("calls"))?;
        assert_eq!(calls.matches(" type_text ").count(), 1);
        assert_eq!(calls.matches(" set_value ").count(), usize::from(code != 0));
        if code != 0 {
            assert_eq!(result["error"], error);
        }
        assert!(!f.queue.join("dispatch.lock").exists());
        assert_eq!(fs::read_dir(f.queue.join("slots"))?.count(), 0);
    }
    Ok(())
}

#[test]
fn default_five_slots_queue_until_result() -> Test {
    let f = Fixture::new()?;
    let slots = f.queue.join("slots");
    fs::create_dir_all(&slots)?;
    let live = json!({"pid":std::process::id()}).to_string();
    for i in 0..4 {
        fs::write(slots.join(format!("slot-{i}.lock")), &live)?;
    }
    let mut first = f
        .cli("run")
        .env("MOCK_MODE", "busy")
        .args(["--timeout", "6"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let id = loop {
        let log = fs::read_to_string(f.queue.join("sequence")).unwrap_or_default();
        if !f.queue.join("dispatch.lock").exists()
            && let Some(id) = log.lines().find_map(|s| s.strip_prefix("end "))
        {
            break id.to_owned();
        }
        assert!(
            first.try_wait()?.is_none(),
            "first task exited before dispatch: {log}"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert!(slots.join("slot-4.lock").exists());
    let blocked = output(f.cli("run").args(["--timeout", "0.2"]).output()?, 4)?;
    assert_eq!(blocked["error"], "REVIEW_TIMEOUT");
    assert_eq!(
        fs::read_to_string(f.queue.join("sequence"))?
            .lines()
            .count(),
        2
    );
    let mut queued = f
        .cli("run")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    thread::sleep(Duration::from_millis(150));
    assert!(queued.try_wait()?.is_none());
    assert_eq!(
        fs::read_to_string(f.queue.join("sequence"))?
            .lines()
            .count(),
        2
    );
    let tmp = f.queue.join("test.tmp");
    fs::write(
        &tmp,
        json!({"task_id":id,"verdict":"PASS","summary":"first","blocks":[],"notes":[]}).to_string(),
    )?;
    fs::rename(tmp, f.queue.join(format!("results/{id}.json")))?;
    output(first.wait_with_output()?, 0)?;
    output(queued.wait_with_output()?, 0)?;
    assert_eq!(fs::read_dir(slots)?.count(), 4);
    Ok(())
}

#[test]
fn slot_config_dead_stale_and_symlink() -> Test {
    let f = Fixture::new()?;
    let run = |n: &str| {
        let mut cmd = f.cli("run");
        cmd.env("T3_GEMINI_REVIEW_MAX_CONCURRENT", n);
        cmd
    };
    for n in ["", "0", "17", "x", "-1"] {
        assert_eq!(output(run(n).output()?, 2)?["error"], "INVALID_CONCURRENCY");
    }
    assert!(!f.queue.join("calls").exists());
    let slots = f.queue.join("slots");
    fs::create_dir_all(&slots)?;
    let path = slots.join("slot-0.lock");
    let live = std::process::id();
    fs::write(&path, json!({"pid":live}).to_string())?;
    assert_eq!(
        output(run("1").args(["--timeout", "0.15"]).output()?, 4)?["error"],
        "REVIEW_TIMEOUT"
    );
    output(run("16").output()?, 0)?;
    assert!(path.exists());
    for owner in [
        json!({"pid":2147483647}),
        json!({"pid":live,"createdAtMs":1}),
    ] {
        fs::write(&path, owner.to_string())?;
        output(run("1").output()?, 0)?;
        assert!(!path.exists());
    }
    let target = f.dir.join("target-lock");
    fs::write(&target, "unchanged")?;
    symlink(&target, &path)?;
    output(run("1").output()?, 5)?;
    assert_eq!(fs::read_to_string(&target)?, "unchanged");
    Ok(())
}
