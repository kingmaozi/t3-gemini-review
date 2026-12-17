mod common;
use common::{Fixture, Test, output};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Stdio},
};

fn rpc(f: &Fixture, id: &str, name: &str, args: Value) -> Test<Value> {
    rpc_command(
        f.command(env!("CARGO_BIN_EXE_gemini-review-mcp")),
        id,
        name,
        args,
    )
}
fn rpc_command(mut cmd: Command, id: &str, name: &str, mut args: Value) -> Test<Value> {
    args["task_id"] = json!(id);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    writeln!(
        child.stdin.take().ok_or("stdin")?,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
    )?;
    let r = output(child.wait_with_output()?, 0)?;
    let result = &r["result"];
    let s = result["content"][0]["text"].as_str().ok_or("content")?;
    if result["isError"] == true {
        return Ok(json!({"error":s}));
    }
    Ok(serde_json::from_str(s).unwrap_or_else(|_| json!(s)))
}
fn fixture() -> Test<(Fixture, String)> {
    fixture_with_mode(0o644)
}
fn fixture_with_mode(mode: u32) -> Test<(Fixture, String)> {
    let f = Fixture::new()?;
    assert!(f.command("git").args(["init", "-q"]).status()?.success());
    fs::create_dir(f.repo.join("src"))?;
    fs::write(f.repo.join("src/a"), "foo\r\nbar\r\nbar\r\n")?;
    fs::write(f.repo.join("src/b"), "before")?;
    fs::set_permissions(f.repo.join("src/a"), fs::Permissions::from_mode(mode))?;
    let t = output(
        f.cli("advise")
            .args([
                "--mode",
                "patch",
                "--cwd",
                "src",
                "--allow-path",
                "a",
                "--allow-path",
                "b",
                "--allow-path",
                "new",
                "--brief",
                "test",
                "--dry-run",
            ])
            .output()?,
        0,
    )?;
    Ok((f, t["taskId"].as_str().ok_or("id")?.into()))
}
fn replace() -> Value {
    json!({"op":"replace","path":"src/a","old_text":"foo","new_text":"foo()"})
}
fn stage(f: &Fixture, id: &str, edits: Value) -> Test<Value> {
    rpc(f, id, "advise_stage_edits", json!({"edits":edits}))
}
fn submit(f: &Fixture, id: &str) -> Test<Value> {
    rpc(f, id, "advise_submit_result", submission())
}
fn submission() -> Value {
    json!({"mode":"patch","summary":"ok","plan":[{"file":"src/a","action":"modify","rationale":"ok"}],"invariants":[],"test_cases":[]})
}
#[test]
fn idempotent_overlay_replay_and_apply() -> Test {
    let (f, id) = fixture()?;
    let edits = json!([replace(),{"op":"replace","path":"src/b","old_text":"before","new_text":"after"},{"op":"create","path":"src/new/file","content":"after\n"}]);
    let res = stage(&f, &id, edits.clone())?;
    assert_eq!(res["appliesCleanly"], true, "{res}");
    assert_eq!(res, stage(&f, &id, edits)?);
    assert_eq!(
        rpc(&f, &id, "review_read_file", json!({"rel_path":"src/a"}))?,
        "L1: foo()\r\nL2: bar\r\nL3: bar\r\n"
    );
    assert_eq!(
        rpc(&f, &id, "review_list_files", json!({}))?["entries"],
        json!(["src/a", "src/b", "src/new/file"])
    );
    assert_eq!(
        rpc(&f, &id, "review_search_code", json!({"pattern":"after"}))?["matches"]
            .as_array()
            .ok_or("matches")?
            .len(),
        2
    );
    assert_eq!(
        rpc(&f, &id, "review_search_code", json!({"pattern":"before"}))?["matches"],
        json!([])
    );
    let s = submit(&f, &id)?;
    assert_eq!(s["ok"], true, "{s}");
    assert!(stage(&f, &id, json!([replace()]))?["error"].is_string());
    assert_eq!(fs::read_to_string(f.repo.join("src/b"))?, "before");
    let out = f.dir.join("receipt.json");
    let receipt = output(
        f.cli("apply-verified")
            .args(["--task-id", &id, "--cwd", "src", "--receipt-out"])
            .arg(&out)
            .output()?,
        0,
    )?;
    assert_eq!(receipt["schema"], "t3-fusion-receipt/1");
    assert_eq!(
        fs::read_to_string(f.repo.join("src/a"))?,
        "foo()\r\nbar\r\nbar\r\n"
    );
    assert_eq!(fs::read_to_string(f.repo.join("src/b"))?, "after");
    assert_eq!(fs::read_to_string(f.repo.join("src/new/file"))?, "after\n");
    assert_eq!(
        fs::read(&out)?,
        fs::read(f.queue.join(format!("receipts/{id}.json")))?
    );
    assert_eq!(fs::metadata(out)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}
#[test]
fn rollback_rejections_and_counts() -> Test {
    let (f, id) = fixture()?;
    for (old, code) in [
        ("bar", "OLD_TEXT_AMBIGUOUS"),
        ("missing", "OLD_TEXT_NOT_FOUND"),
    ] {
        let r = stage(
            &f,
            &id,
            json!([replace(),{"op":"replace","path":"src/a","old_text":old,"new_text":"x"}]),
        )?;
        let msg = r["error"].as_str().ok_or("error")?;
        assert!(msg.contains(code) && msg.contains('1'), "{msg}");
        if old == "bar" {
            assert!(msg.contains('2') && msg.contains('3'));
        }
    }
    symlink(&f.dir, f.repo.join("src/new"))?;
    assert!(
        stage(
            &f,
            &id,
            json!([{"op":"create","path":"src/new/file","content":"link"}])
        )?["error"]
            .is_string()
    );
    fs::remove_file(f.repo.join("src/new"))?;
    for (p, s) in [
        ("src/a", "override"),
        ("other", "x"),
        ("src/new/.env", "x"),
        ("src/new", "\0"),
        ("src/new", &"z".repeat(524289)),
        ("src/new", &format!("sk-{}", "x".repeat(30))),
    ] {
        assert!(
            stage(&f, &id, json!([{"op":"create","path":p,"content":s}]))?["error"].is_string()
        );
    }
    assert_eq!(
        fs::read_to_string(f.queue.join(format!("staging/{id}/work/src/a")))?,
        "foo\r\nbar\r\nbar\r\n"
    );
    assert!(submit(&f, &id)?["error"].is_string());
    let tel: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("telemetry/{id}.mcp.json")))?)?;
    assert_eq!(tel["stageAttempts"], 9);
    assert_eq!(tel["stageRejects"], 9);
    assert_eq!(tel["submitAttempts"], 1);
    Ok(())
}
#[test]
fn drift_or_tampering_never_writes() -> Test {
    for drift in [true, false] {
        let (f, id) = fixture()?;
        assert_eq!(stage(&f, &id, json!([replace()]))?["ok"], true);
        assert_eq!(submit(&f, &id)?["ok"], true);
        if drift {
            fs::write(f.repo.join("src/b"), "moved")?;
        } else {
            let path = f.queue.join(format!("results/{id}.json"));
            let mut r: Value = serde_json::from_slice(&fs::read(&path)?)?;
            r["patch"] = json!("forged");
            fs::write(path, r.to_string())?;
        }
        let r = output(
            f.cli("apply-verified").args(["--task-id", &id]).output()?,
            2,
        )?;
        if drift {
            assert_eq!(r["error"], "BASE_MOVED");
            assert_eq!(r["driftedFiles"], json!(["src/b"]));
        }
        assert_eq!(
            fs::read_to_string(f.repo.join("src/a"))?,
            "foo\r\nbar\r\nbar\r\n"
        );
        assert!(!f.queue.join(format!("receipts/{id}.json")).exists());
    }
    Ok(())
}
#[test]
fn other_modes_cannot_stage() -> Test {
    let f = Fixture::new()?;
    for name in ["advise", "audit", "pack"] {
        let t = output(
            f.cli(name)
                .args(["--brief", "test", "--dry-run"])
                .output()?,
            0,
        )?;
        let e = stage(&f, t["taskId"].as_str().ok_or("id")?, json!([replace()]))?;
        assert!(e["error"].is_string() && e["error"] != "Unknown tool");
    }
    Ok(())
}

#[test]
fn private_mirrors_quoted_paths_and_header_like_lines() -> Test {
    let (f, id) = fixture()?;
    let stage_dir = f.queue.join(format!("staging/{id}"));
    for path in ["manifest.json", "before/src/a", "work/src/b"] {
        assert_eq!(
            fs::metadata(stage_dir.join(path))?.permissions().mode() & 0o777,
            0o600
        );
    }
    let name = "src/new/中\" 文";
    let edits = json!([{"op":"create","path":name,"content":"++ b/work/test\n-- a/before/test\n"}]);
    let res = stage(&f, &id, edits)?;
    assert_eq!(res["appliesCleanly"], true, "{res}");
    assert_eq!(res["filesChanged"], json!([name]));
    assert_eq!(submit(&f, &id)?["ok"], true);
    output(
        f.cli("apply-verified").args(["--task-id", &id]).output()?,
        0,
    )?;
    assert_eq!(
        fs::read_to_string(f.repo.join(name))?,
        "++ b/work/test\n-- a/before/test\n"
    );
    Ok(())
}
#[test]
fn frozen_unmodified_view_and_failed_check_do_not_seal() -> Test {
    let (f, id) = fixture()?;
    fs::write(f.repo.join("src/a"), "moved\n")?;
    let r = stage(&f, &id, json!([replace()]))?;
    assert_eq!(r["appliesCleanly"], false);
    assert_eq!(submit(&f, &id)?["error"], "APPLY_CHECK_FAILED");
    assert!(!f.queue.join(format!("results/{id}.json")).exists());
    fs::write(f.repo.join("src/a"), "foo\r\nbar\r\nbar\r\n")?;
    fs::remove_file(f.repo.join("src/b"))?;
    assert_eq!(
        rpc(&f, &id, "review_read_file", json!({"rel_path":"src/b"}))?,
        "L1: before"
    );
    assert_eq!(
        rpc(&f, &id, "review_search_code", json!({"pattern":"before"}))?["matches"][0]["file"],
        "src/b"
    );
    assert_eq!(submit(&f, &id)?["ok"], true);
    Ok(())
}
#[test]
fn overlapping_matches_and_invalid_schema_are_rejected() -> Test {
    let (f, id) = fixture()?;
    let start = stage(
        &f,
        &id,
        json!([{"op":"create","path":"src/new","content":"aaa"}]),
    )?;
    assert_eq!(start["ok"], true);
    for edit in [
        json!({"op":"replace","path":"src/new","old_text":"aa","new_text":"b"}),
        json!({"op":"replace","path":"src/a","old_text":"","new_text":"b"}),
        json!({"op":"replace_all","path":"src/a","old_text":"foo","new_text":"bar"}),
        json!({"op":"create","path":"src/new","content":"test","rev":3}),
    ] {
        assert!(stage(&f, &id, json!([edit]))?["error"].is_string());
    }
    assert_eq!(
        rpc(&f, &id, "review_read_file", json!({"rel_path":"src/new"}))?,
        "L1: aaa"
    );
    Ok(())
}

fn replace_mode(mode: u32, expected: u32) -> Test {
    let (f, id) = fixture_with_mode(mode)?;
    assert_eq!(stage(&f, &id, json!([replace()]))?["ok"], true);
    let sealed = submit(&f, &id)?;
    assert_eq!(sealed["ok"], true, "{sealed}");
    let saved: Value =
        serde_json::from_slice(&fs::read(f.queue.join(format!("results/{id}.json")))?)?;
    for key in ["baseFiles", "targetFiles"] {
        assert_eq!(saved["patchReceipt"][key]["src/a"]["mode"], expected);
    }
    let file = f.repo.join("src/a");
    // Changing only sharing permissions must not count as baseline drift.
    fs::set_permissions(&file, fs::Permissions::from_mode(mode ^ 0o040))?;
    let receipt = output(
        f.cli("apply-verified").args(["--task-id", &id]).output()?,
        0,
    )?;
    assert_eq!(
        receipt["appliedFiles"]["src/a"],
        saved["patchReceipt"]["targetFiles"]["src/a"]["sha256"]
    );
    assert_eq!(
        fs::metadata(&file)?.permissions().mode() & 0o100,
        expected & 0o100
    );
    assert_eq!(fs::read_to_string(file)?, "foo()\r\nbar\r\nbar\r\n");
    Ok(())
}
#[test]
fn regression_regular_modes() -> Test {
    for mode in [0o600, 0o640, 0o664, 0o610] {
        replace_mode(mode, 0o644)?;
    }
    Ok(())
}
#[test]
fn regression_executable_modes() -> Test {
    for mode in [0o700, 0o750, 0o775] {
        replace_mode(mode, 0o755)?;
    }
    Ok(())
}

fn masked(f: &Fixture, mask: &str, binary: &str) -> Command {
    let mut cmd = f.command("sh");
    cmd.args([
        "-c",
        r#"umask "$1" && shift && exec "$@""#,
        "sh",
        mask,
        binary,
    ]);
    cmd
}
fn create_mask(seal_mask: &str, apply_mask: &str, mode: u32) -> Test {
    let (f, id) = fixture()?;
    let edits = json!([{"op":"create","path":"src/new","content":"new\n"}]);
    assert_eq!(stage(&f, &id, edits)?["ok"], true);
    let sealed = rpc_command(
        masked(&f, seal_mask, env!("CARGO_BIN_EXE_gemini-review-mcp")),
        &id,
        "advise_submit_result",
        submission(),
    )?;
    assert_eq!(sealed["ok"], true, "{sealed}");
    let receipt = output(
        masked(&f, apply_mask, env!("CARGO_BIN_EXE_t3-gemini-review"))
            .args(["apply-verified", "--task-id", &id])
            .output()?,
        0,
    )?;
    assert_eq!(receipt["schema"], "t3-fusion-receipt/1");
    assert_eq!(receipt["taskId"], id);
    assert_eq!(
        receipt["appliedFiles"]["src/new"],
        t3_gemini_review::hash::sha256(b"new\n")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(f.queue.join(format!("receipts/{id}.json")))?)?,
        receipt
    );
    assert_eq!(
        fs::metadata(f.repo.join("src/new"))?.permissions().mode() & 0o777,
        mode
    );
    Ok(())
}
#[test]
fn regression_restrictive_replay_umask() -> Test {
    create_mask("077", "022", 0o644)
}
#[test]
fn regression_restrictive_apply_umask() -> Test {
    create_mask("022", "077", 0o600)
}

#[test]
fn regression_actual_target_tampering_is_rejected() -> Test {
    for fault in ["content", "mode"] {
        let (f, id) = fixture_with_mode(0o755)?;
        assert_eq!(stage(&f, &id, json!([replace()]))?["ok"], true);
        assert_eq!(submit(&f, &id)?["ok"], true);
        // Simulate a change after the real git apply, before the CLI verifies its result.
        let wrapper = f.dir.join("git");
        fs::write(
            &wrapper,
            r#"#!/bin/sh
export PATH="$ORIGINAL_PATH"
git "$@" || exit $?
case " $* " in
  *" --check "*) ;;
  *" apply "*) if [ "$FAULT" = mode ]; then chmod u-x src/a; else printf 'bad()\r\nbar\r\nbar\r\n' >src/a; fi ;;
esac
"#,
        )?;
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700))?;
        let path = std::env::var("PATH")?;
        let result = output(
            f.cli("apply-verified")
                .args(["--task-id", &id])
                .env("PATH", format!("{}:{path}", f.dir.display()))
                .env("ORIGINAL_PATH", path)
                .env("FAULT", fault)
                .output()?,
            2,
        )?;
        assert_eq!(result["error"], "TARGET_MISMATCH", "{fault}");
        assert!(!f.queue.join(format!("receipts/{id}.json")).exists());
    }
    Ok(())
}

#[test]
fn regression_symlinked_home_overlay() -> Test {
    let (mut f, id) = fixture()?;
    let alias = f.dir.join("alias");
    symlink(&f.dir, &alias)?;
    f.queue = alias.join("queue");
    let edits = json!([replace(), {"op":"create","path":"src/new","content":"overlay\n"}]);
    assert_eq!(stage(&f, &id, edits)?["ok"], true);
    fs::write(f.dir.join("external"), "overlay")?;
    symlink(&f.dir, f.repo.join("escape"))?;
    let listing = rpc(&f, &id, "review_list_files", json!({}))?;
    assert_eq!(
        listing["entries"],
        json!(["src/a", "src/b", "src/new"]),
        "{listing}"
    );
    let search = rpc(&f, &id, "review_search_code", json!({"pattern":"overlay"}))?;
    assert_eq!(
        search["matches"],
        json!([{"file":"src/new","line":1,"text":"overlay"}])
    );
    assert_eq!(
        rpc(&f, &id, "review_read_file", json!({"rel_path":"src/a"}))?,
        "L1: foo()\r\nL2: bar\r\nL3: bar\r\n"
    );
    for (name, args) in [
        ("review_list_files", json!({"rel_dir":"escape"})),
        (
            "review_search_code",
            json!({"rel_dir":"escape","pattern":"overlay"}),
        ),
        ("review_read_file", json!({"rel_path":"escape/external"})),
    ] {
        assert_eq!(rpc(&f, &id, name, args)?["error"], "Forbidden path");
    }
    Ok(())
}

#[test]
fn regression_queue_alias_does_not_allow_replaced_layers() -> Test {
    let (mut f, id) = fixture()?;
    let alias = f.dir.join("queue-alias");
    symlink(&f.queue, &alias)?;
    f.queue = alias;
    let listing = rpc(&f, &id, "review_list_files", json!({}))?;
    assert_eq!(listing["entries"], json!(["src/a", "src/b"]), "{listing}");
    let dir = f.queue.join(format!("staging/{id}"));
    for layer in ["work", "before"] {
        let root = dir.join(layer);
        let original = dir.join("original");
        fs::rename(&root, &original)?;
        symlink(&f.dir, &root)?;
        assert_eq!(
            rpc(&f, &id, "review_list_files", json!({}))?["error"],
            "Forbidden path"
        );
        fs::remove_file(&root)?;
        fs::rename(original, root)?;
    }
    Ok(())
}

#[test]
fn queue_alias_does_not_change_nonprivate_target_permissions() -> Test {
    let f = Fixture::new()?;
    let target = f.dir.join("shared");
    fs::create_dir(&target)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    symlink(&target, &f.queue)?;
    let err = output(
        f.cli("advise")
            .args(["--brief", "test", "--dry-run"])
            .output()?,
        2,
    )?;
    assert_eq!(err["error"], "Invalid queue directory");
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::read_dir(&target)?.count(), 0);
    Ok(())
}

#[test]
fn private_mirror_permissions_and_baseline_exec_remain_strict() -> Test {
    let (f, id) = fixture_with_mode(0o700)?;
    let work = f.queue.join(format!("staging/{id}/work/src/a"));
    fs::set_permissions(&work, fs::Permissions::from_mode(0o755))?;
    assert_eq!(
        stage(&f, &id, json!([replace()]))?["error"],
        "MIRROR_MISMATCH"
    );
    fs::set_permissions(work, fs::Permissions::from_mode(0o700))?;
    assert_eq!(stage(&f, &id, json!([replace()]))?["ok"], true);
    assert_eq!(submit(&f, &id)?["ok"], true);
    let path = f.repo.join("src/a");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let result = output(
        f.cli("apply-verified").args(["--task-id", &id]).output()?,
        2,
    )?;
    assert_eq!(result["error"], "BASE_MOVED");
    assert_eq!(fs::read_to_string(path)?, "foo\r\nbar\r\nbar\r\n");
    Ok(())
}

#[test]
fn v2_stage_field_feedback_and_overlay() -> Test {
    let (f, id) = fixture()?;
    for (edit, code, field) in [
        (
            json!({"op":"replace","path":"src/a","new_text":"x"}),
            "MISSING_FIELD",
            "old_text",
        ),
        (
            json!({"op":"replace","path":"src/a","old_text":"foo"}),
            "MISSING_FIELD",
            "new_text",
        ),
        (
            json!({"op":"replace","path":"src/a","old_text":"","new_text":"x"}),
            "EMPTY_OLD_TEXT",
            "old_text",
        ),
        (
            json!({"op":"replace","path":"src/a","old_text":"foo","new_text":"x","content":""}),
            "UNEXPECTED_FIELD",
            "content",
        ),
        (
            json!({"op":"create","path":"src/new"}),
            "MISSING_FIELD",
            "content",
        ),
        (
            json!({"op":"create","path":"src/new","content":"x","old_text":"x"}),
            "UNEXPECTED_FIELD",
            "old_text",
        ),
        (
            json!({"op":"create","path":"src/new","content":"x","new_text":"x"}),
            "UNEXPECTED_FIELD",
            "new_text",
        ),
    ] {
        let reply = stage(&f, &id, json!([edit]))?;
        let err: Value = serde_json::from_str(reply["error"].as_str().ok_or("expected error")?)?;
        assert_eq!(err["code"], code);
        assert_eq!(err["opIndex"], 0);
        assert!(err["hint"].as_str().is_some_and(|s| s.contains(field)));
    }
    let mut edit = replace();
    edit["old_text"] = json!("L2: bar\nwrong");
    let reply = stage(&f, &id, json!([edit]))?;
    let err: Value = serde_json::from_str(reply["error"].as_str().ok_or("expected error")?)?;
    assert_eq!(err["code"], "OLD_TEXT_NOT_FOUND");
    assert_eq!(err["nearLines"], json!([2, 3]));
    assert_eq!(err["totalLines"], 3);
    assert!(
        err["hint"]
            .as_str()
            .is_some_and(|s| s.contains("review_read_file"))
    );
    assert_eq!(
        stage(
            &f,
            &id,
            json!([replace(),{"op":"create","path":"src/new/lib.rs","content":"fn added() {}"}])
        )?["ok"],
        true
    );
    let read = rpc(
        &f,
        &id,
        "review_read_file",
        json!({"requests":[{"rel_path":"src/a"},{"rel_path":"src/new/lib.rs"}]}),
    )?;
    assert_eq!(
        read["items"][0]["content"],
        "L1: foo()\r\nL2: bar\r\nL3: bar\r\n"
    );
    assert_eq!(read["items"][1]["content"], "L1: fn added() {}");
    assert_eq!(
        rpc(
            &f,
            &id,
            "review_list_files",
            json!({"include_outline":true})
        )?["outlines"]["src/new/lib.rs"][0]["line"],
        1
    );
    Ok(())
}

#[test]
fn v2_retry_brief_clips_utf8_and_rechecks_previous_receipt() -> Test {
    let (f, id) = fixture()?;
    let edit = json!({"op":"create","path":"src/new","content":"你".repeat(10000)});
    assert_eq!(stage(&f, &id, json!([edit]))?["ok"], true);
    assert_eq!(submit(&f, &id)?["ok"], true);
    let diag = f.dir.join("diag.txt");
    fs::write(&diag, "a".repeat(16 * 1024))?;
    let retry = || {
        let mut cmd = f.cli("advise");
        cmd.args([
            "--mode",
            "patch",
            "--brief",
            "fix",
            "--retry-from",
            &id,
            "--allow-path",
            "src/a",
            "--dry-run",
            "--diag-file",
        ])
        .arg(&diag);
        cmd
    };
    let task = output(retry().output()?, 0)?;
    let brief = rpc(
        &f,
        task["taskId"].as_str().ok_or("id")?,
        "review_get_brief",
        json!({}),
    )?;
    let ctx = &brief["retryContext"];
    assert_eq!(ctx["summary"], "ok");
    assert_eq!(ctx["patchTruncated"], true);
    assert!((24574..=24576).contains(&ctx["patch"].as_str().ok_or("patch")?.len()));
    assert_eq!(ctx["diagnostics"].as_str().ok_or("diag")?.len(), 16384);
    assert_eq!(brief["allowedPaths"], json!(["src/a"]));
    assert!(brief.get("repoRoot").is_none());
    let path = f.queue.join(format!("results/{id}.json"));
    let mut prev: Value = serde_json::from_slice(&fs::read(&path)?)?;
    prev["patch"] = json!("changed");
    fs::write(path, prev.to_string())?;
    assert_eq!(
        output(retry().output()?, 2)?["error"],
        "INVALID_PATCH_RECEIPT"
    );
    Ok(())
}
