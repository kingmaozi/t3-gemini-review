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
fn default_eight_slots_queue_until_result() -> Test {
    let f = Fixture::new()?;
    let slots = f.queue.join("slots");
    fs::create_dir_all(&slots)?;
    let mut active = Vec::new();
    for _ in 0..8 {
        active.push(
            f.cli("run")
                .env("MOCK_MODE", "busy")
                .env("T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS", "12000")
                .args(["--timeout", "15"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
    }
    let start = Instant::now();
    let ids = loop {
        let log = fs::read_to_string(f.queue.join("sequence")).unwrap_or_default();
        let ids: Vec<_> = log
            .lines()
            .filter_map(|s| s.strip_prefix("end ").map(str::to_owned))
            .collect();
        if ids.len() == 8 && !f.queue.join("dispatch.lock").exists() {
            break ids;
        }
        assert!(
            start.elapsed() < Duration::from_secs(11),
            "failed dispatch: {log}"
        );
        thread::sleep(Duration::from_millis(10));
    };
    for index in 0..8 {
        assert!(slots.join(format!("slot-{index}.lock")).exists());
    }
    let blocked = output(f.cli("run").args(["--timeout", "0.2"]).output()?, 4)?;
    assert_eq!(blocked["error"], "QUEUE_TIMEOUT");
    assert_eq!(
        fs::read_to_string(f.queue.join("sequence"))?
            .lines()
            .count(),
        16
    );
    let tel: serde_json::Value = serde_json::from_slice(&fs::read(
        fs::read_dir(f.queue.join("telemetry"))?
            .next()
            .ok_or("queued timeout")??
            .path(),
    )?)?;
    assert_eq!(tel["errorCode"], "QUEUE_TIMEOUT");
    assert!(tel["slotIndex"].is_null());
    let tasks_dir = f.queue.join("tasks");
    let prior_tasks = fs::read_dir(&tasks_dir)?.count();
    let mut queued = f
        .cli("run")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let wait_queued = Instant::now();
    while fs::read_dir(&tasks_dir)?.count() <= prior_tasks {
        assert!(
            wait_queued.elapsed() < Duration::from_secs(5),
            "queued task did not write tasks/<id>.json in time"
        );
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(120));
    assert!(queued.try_wait()?.is_none());
    assert_eq!(
        fs::read_to_string(f.queue.join("sequence"))?
            .lines()
            .count(),
        16
    );
    for id in ids {
        let tmp = f.queue.join("test.tmp");
        fs::write(
            &tmp,
            json!({"task_id":id,"verdict":"PASS","summary":"first","blocks":[],"notes":[]})
                .to_string(),
        )?;
        fs::rename(tmp, f.queue.join(format!("results/{id}.json")))?;
    }
    for child in active {
        output(child.wait_with_output()?, 0)?;
    }
    let result = output(queued.wait_with_output()?, 0)?;
    let id = result["task_id"].as_str().ok_or("task")?;
    let tel: serde_json::Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["errorCode"], "OK");
    assert!(tel["queueWaitMs"].as_u64().is_some_and(|ms| ms >= 50));
    assert_eq!(fs::read_dir(slots)?.count(), 0);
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
        "QUEUE_TIMEOUT"
    );
    let path_policy = f.dir.join("policy.json");
    let mut p: serde_json::Value = serde_json::from_slice(&fs::read(&path_policy)?)?;
    for n in [0, 17, 1] {
        p["maxConcurrent"] = json!(n);
        fs::write(&path_policy, p.to_string())?;
        let reply = output(
            f.cli("run").args(["--timeout", "0.15"]).output()?,
            if n == 1 { 4 } else { 2 },
        )?;
        assert_eq!(
            reply["error"],
            if n == 1 {
                "QUEUE_TIMEOUT"
            } else {
                "INVALID_POLICY"
            }
        );
    }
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

fn budgets(f: &Fixture, settings: serde_json::Value) -> Test {
    let path = f.dir.join("policy.json");
    let mut p: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    for (key, value) in settings.as_object().ok_or("settings")? {
        p[key] = value.clone();
    }
    fs::write(path, p.to_string())?;
    Ok(())
}

#[test]
fn v2_policy_range_checks() -> Test {
    for bad in [
        json!({"queueTimeoutSec":0}),
        json!({"dispatchTimeoutSec":0}),
        json!({"activityExtendSec":0}),
        json!({"activityMaxSec":2}),
        json!({"totalHardCapSec":0}),
    ] {
        let f = Fixture::new()?;
        budgets(&f, bad)?;
        assert_eq!(
            output(f.cli("run").arg("--dry-run").output()?, 2)?["error"],
            "INVALID_POLICY"
        );
    }
    Ok(())
}

#[test]
fn v2_phase_deadlines_and_telemetry() -> Test {
    for code in ["QUEUE_TIMEOUT", "DISPATCH_TIMEOUT", "RUN_TIMEOUT"] {
        let f = Fixture::new()?;
        budgets(
            &f,
            json!({"maxConcurrent":1,"queueTimeoutSec":1,"dispatchTimeoutSec":1,"timeoutSec":1}),
        )?;
        fs::create_dir_all(f.queue.join("slots"))?;
        if code != "RUN_TIMEOUT" {
            let lock = if code == "QUEUE_TIMEOUT" {
                "slots/slot-0.lock"
            } else {
                "dispatch.lock"
            };
            fs::write(
                f.queue.join(lock),
                json!({"pid":std::process::id()}).to_string(),
            )?;
        }
        let start = Instant::now();
        let reply = output(
            f.cli("run")
                .env("MOCK_MODE", "busy")
                .args(["--timeout", "3"])
                .output()?,
            4,
        )?;
        assert_eq!(reply["error"], code);
        let tel: serde_json::Value = serde_json::from_slice(&fs::read(
            fs::read_dir(f.queue.join("telemetry"))?
                .next()
                .ok_or("telemetry")??
                .path(),
        )?)?;
        assert_eq!(tel["errorCode"], code);
        let phase_key = match code {
            "QUEUE_TIMEOUT" => "queueWaitMs",
            "DISPATCH_TIMEOUT" => "dispatchMs",
            _ => "modelRunMs",
        };
        assert!(
            tel[phase_key]
                .as_u64()
                .is_some_and(|ms| (950..2500).contains(&ms)),
            "{code} {phase_key} out of 1s phase budget: {tel} (wall {:?})",
            start.elapsed()
        );
    }
    Ok(())
}

#[test]
fn v2_activity_renews_only_up_to_caps() -> Test {
    for (cap, cli, limit) in [(5, None, 2.0), (1, None, 1.0), (5, Some("1.25"), 1.25)] {
        let f = Fixture::new()?;
        budgets(
            &f,
            json!({"timeoutSec":1,"activityExtendSec":3,"activityMaxSec":2,"totalHardCapSec":cap}),
        )?;
        let mut cmd = f.cli("run");
        if let Some(t) = cli {
            cmd.args(["--timeout", t]);
        }
        let start = Instant::now();
        let child = cmd
            .env("MOCK_MODE", "busy")
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let id = loop {
            if let Ok(id) = fs::read_to_string(f.queue.join("current"))
                && !f.queue.join("dispatch.lock").exists()
            {
                break id;
            }
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(10));
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        fs::write(
            f.queue.join(format!("telemetry/{id}.mcp.json")),
            json!({"lastActivityAtMs":now}).to_string(),
        )?;
        let reply = output(child.wait_with_output()?, 4)?;
        let tel: serde_json::Value =
            serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
        let ms = |key: &str| tel[key].as_u64().ok_or("timing");
        // The model cap starts after AX confirmation. Total caps include
        // queue and dispatch, but never process startup or task packing.
        let elapsed = if cli.is_none() && cap == 5 {
            ms("modelRunMs")?
        } else {
            ms("queueWaitMs")? + ms("dispatchMs")? + ms("modelRunMs")?
        } as f64
            / 1000.;
        assert!((limit - 0.02..limit + 0.30).contains(&elapsed), "{tel}");
        assert_eq!(reply["error"], "RUN_TIMEOUT");
    }
    Ok(())
}

#[test]
fn v2_default_and_invalid_activity_limits() -> Test {
    let f = Fixture::new()?;
    let status = output(f.cli("status").output()?, 0)?;
    let p = &status["policy"];
    for (key, n) in [
        ("queueTimeoutSec", 90),
        ("dispatchTimeoutSec", 60),
        ("activityExtendSec", 90),
        ("activityMaxSec", 600),
        ("totalHardCapSec", 750),
    ] {
        assert_eq!(p[key], n);
    }
    budgets(&f, json!({"timeoutSec":700}))?;
    assert_eq!(
        output(f.cli("status").output()?, 0)?["policy"]["activityMaxSec"],
        700
    );
    for bad in [json!(null), json!(0), json!(86401), json!(2.5)] {
        budgets(&f, json!({"activityMaxSec":bad}))?;
        assert_eq!(
            output(f.cli("status").output()?, 2)?["error"],
            "INVALID_POLICY"
        );
    }
    Ok(())
}

#[test]
fn carbon_missing_menu_item_fails() -> Test {
    let f = Fixture::new()?;
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbonfail")
            .args(["--model", "carbon"])
            .output()?,
        5,
    )?;
    assert_eq!(res["error"], "MODEL_NOT_CARBON");
    Ok(())
}

#[test]
fn carboninit_auto_switches_back_to_neon() -> Test {
    let f = Fixture::new()?;
    let report = f.dir.join("report.md");
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carboninit")
            .arg("--out")
            .arg(&report)
            .output()?,
        0,
    )?;
    assert_eq!(res["verdict"], "PASS");
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(calls.contains(":3\""), "{calls}");
    assert!(calls.contains(":11\""), "{calls}");
    let tel: serde_json::Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Neon");
    let md = fs::read_to_string(&report)?;
    assert!(md.contains("# Gemini Neon 审查 · PASS"), "{md}");
    Ok(())
}

#[test]
fn carbon_menu_skips_sidebar_shadow_and_clicks_real_item() -> Test {
    let f = Fixture::new()?;
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbonshadow")
            .args(["--model", "carbon"])
            .output()?,
        0,
    )?;
    assert_eq!(res["verdict"], "PASS");
    let id = res["task_id"].as_str().ok_or("task_id")?;
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(calls.contains(":10\""), "{calls}");
    assert!(!calls.contains(":8\""), "{calls}");
    let tel: serde_json::Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.json")))?)?;
    assert_eq!(tel["model"], "Carbon");
    Ok(())
}

#[test]
fn carbon_ambiguous_menu_candidates_are_not_clicked() -> Test {
    let f = Fixture::new()?;
    let res = output(
        f.cli("run")
            .env("MOCK_MODE", "carbonambiguous")
            .args(["--model", "carbon"])
            .output()?,
        5,
    )?;
    assert_eq!(res["error"], "MODEL_NOT_CARBON");
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(!calls.contains(":10\""), "{calls}");
    assert!(!calls.contains(":12\""), "{calls}");
    Ok(())
}

fn assert_incomplete_carbon_menu_rejected(mode: &str) -> Test {
    let f = Fixture::new()?;
    let out = f
        .cli("run")
        .env("MOCK_MODE", mode)
        .args(["--model", "carbon"])
        .output()?;
    let calls = fs::read_to_string(f.queue.join("calls"))?;
    assert!(calls.contains(":3\""), "{calls}");
    assert!(!calls.contains(":10\""), "{calls}");
    assert_eq!(output(out, 5)?["error"], "MODEL_NOT_CARBON");
    Ok(())
}

#[test]
fn carbon_incomplete_menu_truncated_is_not_clicked() -> Test {
    assert_incomplete_carbon_menu_rejected("carbontruncated")
}

#[test]
fn carbon_incomplete_menu_degraded_is_not_clicked() -> Test {
    assert_incomplete_carbon_menu_rejected("carbondegraded")
}
