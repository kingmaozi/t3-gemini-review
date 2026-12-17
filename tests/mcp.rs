mod common;
use common::{Fixture, Test, output};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{PermissionsExt, symlink},
    process::Stdio,
};

fn exchange(f: &Fixture, requests: Vec<Value>) -> Test<Vec<Value>> {
    let mut child = f
        .command(env!("CARGO_BIN_EXE_gemini-review-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("stdin")?;
    let mut reader = BufReader::new(child.stdout.take().ok_or("stdout")?);
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )?;
    let mut replies = Vec::new();
    for (i, req) in requests.into_iter().enumerate() {
        let body = req.to_string();
        let mut line = String::new();
        if i % 2 == 0 {
            write!(
                input,
                "Content-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
                body.len()
            )?;
            reader.read_line(&mut line)?;
            let n: usize = line
                .trim()
                .strip_prefix("Content-Length: ")
                .ok_or("missing frame")?
                .parse()?;
            line.clear();
            reader.read_line(&mut line)?;
            assert_eq!(line, "\r\n");
            let mut bytes = vec![0; n];
            reader.read_exact(&mut bytes)?;
            line = String::from_utf8(bytes)?;
        } else {
            writeln!(input, "{body}")?;
            reader.read_line(&mut line)?;
        }
        let reply: Value = serde_json::from_str(&line)?;
        assert_eq!(reply["id"], req["id"]);
        replies.push(reply["result"].clone());
    }
    drop(input);
    assert!(child.wait()?.success());
    Ok(replies)
}
fn call(name: &str, id: &Value, mut args: Value) -> Value {
    args["task_id"] = id.clone();
    json!({"jsonrpc":"2.0","id":"中文","method":"tools/call","params":{"name":format!("review_{name}"),"arguments":args}})
}
fn content(reply: &Value) -> Test<Value> {
    assert!(reply["isError"].is_null(), "{reply}");
    Ok(serde_json::from_str(
        reply["content"][0]["text"]
            .as_str()
            .ok_or("missing content")?,
    )?)
}
#[test]
fn protocols_and_tools() -> Test {
    let f = Fixture::new()?;
    fs::write(f.repo.join("lib.rs"), "one\r\ntwo 中文\nthree\n")?;
    fs::write(f.dir.join("change.diff"), "测".repeat(25000))?;
    let task = output(f.cli("pack").output()?, 0)?;
    let id = &task["taskId"];
    let result = json!({"verdict":"BLOCK","summary":"问题","blocks":[{"file":"lib.rs","line":"1-3","title":"a","trigger":"b","expected":"c","actual":"d","impact":"e","evidence_type":"static_trace"}],"notes":[{"title":"ok","detail":"yes","line":2}],"unchecked_scope":"manual"});
    let r = exchange(
        &f,
        vec![
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call("get_brief", id, json!({})),
            call("list_files", id, json!({})),
            call(
                "read_file",
                id,
                json!({"rel_path":"lib.rs","start_line":2,"end_line":2}),
            ),
            call("search_code", id, json!({"pattern":"^two","is_regex":true})),
            call("search_code", id, json!({"pattern":"^two"})),
            call("submit_result", id, result),
        ],
    )?;
    assert_eq!(r[0]["protocolVersion"], "2025-06-18");
    assert_eq!(r[1], json!({}));
    let tools = r[2]["tools"].as_array().ok_or("tools")?;
    assert_eq!(tools.len(), 7);
    for tool in tools {
        let readonly = tool["name"] != "review_submit_result"
            && tool["name"] != "advise_submit_result"
            && tool["name"] != "advise_stage_edits";
        assert_eq!(
            tool["annotations"],
            json!({"readOnlyHint":readonly,"destructiveHint":false,"idempotentHint":true})
        );
    }
    let brief = content(&r[3])?;
    assert!(brief.get("repoRoot").is_none());
    assert_eq!(brief["diffTruncated"], true);
    assert_eq!(brief["diff"].as_str().ok_or("diff")?.len(), 65535);
    assert_eq!(content(&r[4])?["entries"], json!(["lib.rs"]));
    assert_eq!(r[5]["content"][0]["text"], "L2: two 中文\n");
    assert_eq!(content(&r[6])?["matches"][0]["line"], 2);
    assert_eq!(content(&r[7])?["matches"], json!([]));
    assert_eq!(content(&r[8])?["verdict"], "BLOCK");
    let result = f
        .queue
        .join("results")
        .join(format!("{}.json", id.as_str().ok_or("id")?));
    assert_eq!(fs::metadata(&result)?.permissions().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_slice(&fs::read(result)?)?;
    assert!(saved["submittedAt"].is_string());
    assert_eq!(saved["task_id"], *id);
    Ok(())
}
#[test]
fn sandbox_and_schema_rejections() -> Test {
    let f = Fixture::new()?;
    let id = output(f.cli("pack").output()?, 0)?["taskId"].take();
    symlink(&f.dir, f.repo.join("outside"))?;
    symlink(".env", f.repo.join("alias"))?;
    for name in [
        ".git",
        "node_modules",
        "target",
        "dist",
        ".next",
        ".venv",
        "__pycache__",
    ] {
        fs::create_dir(f.repo.join(name))?;
        fs::write(f.repo.join(name).join("config"), "hidden")?;
    }
    let mut reqs = Vec::new();
    for name in [
        ".env",
        ".ENV.local",
        "a.secret",
        "credential.json",
        "x.pem",
        "x.KEY",
        "id_rsa.pub",
        ".npmrc",
        ".pypirc",
        "config.toml",
    ] {
        fs::write(f.repo.join(name), "hidden")?;
        reqs.push(call("read_file", &id, json!({"rel_path":name})))
    }
    for path in [
        "../policy.json",
        "..\\policy.json",
        "outside/policy.json",
        "alias",
        "/etc/passwd",
        "C:\\test",
        ".git/config",
        ".git/credentials",
        "a\0b",
    ] {
        reqs.push(call("read_file", &id, json!({"rel_path":path})))
    }
    reqs.extend([call("get_brief",&json!("../wrong"),json!({})),call("get_brief",&id,json!({"extra":1})),
    call("list_files",&id,json!({"rel_dir":"outside"})),call("list_files",&id,json!({"max_entries":501})),
    call("search_code",&id,json!({"pattern":"[","is_regex":true})),call("search_code",&id,json!({"pattern":"a","max_matches":151})),
    call("submit_result",&id,json!({"verdict":"BLOCK","blocks":[],"notes":[],"summary":"x"})),
    call("submit_result",&id,json!({"verdict":"PASS","blocks":[],"notes":[{"title":"a","detail":"x","line":"3-1"}],"summary":"x"}))]);
    let mut block = json!({"file":"lib.rs","title":"a","trigger":"b","expected":"c","actual":"d","impact":"e","evidence_type":"measured"});
    for verdict in ["PASS", "BLOCK", "BLOCK"] {
        reqs.push(call(
            "submit_result",
            &id,
            json!({"verdict":verdict,"blocks":[block],"notes":[],"summary":"x"}),
        ));
        if verdict == "PASS" {
            block["evidence_type"] = json!("guess")
        } else {
            block = json!({"title":"missing"})
        }
    }
    for reply in exchange(&f, reqs)? {
        assert_eq!(reply["isError"], true, "{reply}")
    }
    assert!(fs::read_dir(f.queue.join("results"))?.next().is_none());
    let r = exchange(
        &f,
        vec![
            call("list_files", &id, json!({})),
            call("search_code", &id, json!({"pattern":"hidden"})),
        ],
    )?;
    assert_eq!(content(&r[0])?["entries"], json!([]));
    assert_eq!(content(&r[1])?["matches"], json!([]));
    Ok(())
}
#[test]
fn bounded_reads_and_searches() -> Test {
    let f = Fixture::new()?;
    let id = output(f.cli("pack").output()?, 0)?["taskId"].take();
    fs::write(f.repo.join("a"), "needle\0")?;
    fs::write(f.repo.join("b"), "needle".repeat(180000))?;
    fs::write(f.repo.join("c"), "needle\n".repeat(600))?;
    fs::write(
        f.repo.join("d"),
        format!("{}\n", "词".repeat(500)).repeat(100),
    )?;
    let r = exchange(
        &f,
        vec![
            call("list_files", &id, json!({"max_entries":1})),
            call("read_file", &id, json!({"rel_path":"c","end_line":1000})),
            call("read_file", &id, json!({"rel_path":"d"})),
            call("search_code", &id, json!({"pattern":"needle"})),
            call(
                "search_code",
                &id,
                json!({"pattern":"词","max_matches":150}),
            ),
        ],
    )?;
    assert_eq!(content(&r[0])?, json!({"entries":["a"],"truncated":true}));
    assert_eq!(
        r[1]["content"][0]["text"]
            .as_str()
            .ok_or("lines")?
            .lines()
            .count(),
        400
    );
    assert!(r[2]["content"][0]["text"].as_str().ok_or("read")?.len() <= 32768);
    let hits = content(&r[3])?;
    assert_eq!(hits["matches"].as_array().ok_or("hits")?.len(), 50);
    assert_eq!(hits["matches"][0]["file"], "c");
    assert!(r[4]["content"][0]["text"].as_str().ok_or("matches")?.len() <= 32768);
    let hits = content(&r[4])?;
    assert_eq!(hits["truncated"], true);
    assert_eq!(
        hits["matches"][0]["text"]
            .as_str()
            .ok_or("line")?
            .chars()
            .count(),
        240
    );
    Ok(())
}

#[test]
fn malformed_request_does_not_break_next_frame() -> Test {
    let f = Fixture::new()?;
    let mut child = f
        .command(env!("CARGO_BIN_EXE_gemini-review-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing input")?;
    writeln!(input, "{{")?;
    writeln!(input, "{}", json!({"method":"ping","id":1}))?;
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"unknown","id":2})
    )?;
    writeln!(input, "{}", json!({"jsonrpc":"2.0","method":"ping","id":3}))?;
    drop(input);
    let out = child.wait_with_output()?;
    assert!(out.status.success());
    let replies = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(replies.len(), 4);
    for (reply, code) in replies.iter().zip([-32700, -32600, -32601]) {
        assert_eq!(reply["error"]["code"], code);
    }
    assert_eq!(replies[3]["result"], json!({}));
    Ok(())
}

#[test]
fn rejects_invalid_task_binding_and_queue_symlinks() -> Test {
    let f = Fixture::new()?;
    let task = output(f.cli("pack").output()?, 0)?;
    let id = task["taskId"].as_str().ok_or("task id")?;
    let original = f.queue.join("tasks").join(format!("{id}.json"));
    fs::copy(&original, f.queue.join("tasks/mismatch.json"))?;
    symlink(&original, f.queue.join("tasks/linked_id.json"))?;
    let requests = [
        "mismatch",
        "linked_id",
        "missing_id",
        "1234567",
        "a:bcd12345",
        &"x".repeat(65),
    ]
    .iter()
    .map(|s| call("get_brief", &json!(s), json!({})))
    .collect();
    for reply in exchange(&f, requests)? {
        assert_eq!(reply["isError"], true);
    }
    Ok(())
}

fn advice(mode: &str) -> Value {
    json!({"mode":mode,"summary":"blueprint",
        "plan":[{"file":"src/lib.rs","action":"modify","symbols":["run"],"rationale":"why","key_snippet":"example"}],
        "invariants":[],"test_cases":["empty"],"risks":[]})
}

fn submit_advice(id: &Value, args: Value) -> Value {
    let mut req = call("submit_result", id, args);
    req["params"]["name"] = json!("advise_submit_result");
    req
}

fn advice_task(f: &Fixture, mode: &str) -> Test<Value> {
    output(
        f.cli("advise")
            .args([
                "--brief",
                "design",
                "--mode",
                mode,
                "--allow-path",
                "src/",
                "--allow-path",
                "README.md",
                "--focus",
                "src/lib.rs",
                "--dry-run",
            ])
            .output()?,
        0,
    )
}

#[test]
fn advice_brief_sandbox_and_submissions() -> Test {
    let f = Fixture::new()?;
    fs::write(f.repo.join("readme"), "example\n")?;
    for mode in ["plan", "patch"] {
        let task = advice_task(&f, mode)?;
        let id = &task["taskId"];
        let mut args = advice(mode);
        if mode == "patch" {
            let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"advise_stage_edits","arguments":{"task_id":id,"edits":[{"op":"create","path":"src/lib.rs","content":"new\n"}]}}});
            assert_eq!(content(&exchange(&f, vec![req])?[0])?["ok"], true);
            args["patch"] = json!("@staged");
        }
        let r = exchange(
            &f,
            vec![
                call("get_brief", id, json!({})),
                call("read_file", id, json!({"rel_path":"readme"})),
                call("read_file", id, json!({"rel_path":"../policy.json"})),
                submit_advice(id, args.clone()),
            ],
        )?;
        let brief = content(&r[0])?;
        for key in [
            "kind",
            "mode",
            "repo",
            "head",
            "taskId",
            "brief",
            "allowedPaths",
            "focusFiles",
        ] {
            assert_eq!(brief.get(key).ok_or("missing brief field")?, &task[key]);
        }
        assert!(brief.get("repoRoot").is_none());
        assert_eq!(r[1]["content"][0]["text"], "L1: example\n");
        assert_eq!(r[2]["isError"], true);
        assert_eq!(content(&r[3])?["mode"], mode);
        let path = f
            .queue
            .join("results")
            .join(format!("{}.json", id.as_str().ok_or("id")?));
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        let saved: Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert!(saved["submittedAt"].is_string());
        assert_eq!(saved["kind"], "advise");
        assert_eq!(saved["task_id"], *id);
        if mode == "patch" {
            assert!(
                saved["patch"]
                    .as_str()
                    .ok_or("patch")?
                    .contains("--- /dev/null\n+++ b/src/lib.rs")
            );
        } else {
            assert_eq!(saved["patch"], args["patch"]);
        }
    }
    Ok(())
}

#[test]
fn advice_rejects_wrong_kind_mode_and_schema() -> Test {
    let f = Fixture::new()?;
    let review = output(f.cli("pack").output()?, 0)?;
    let plan = advice_task(&f, "plan")?;
    let patch = advice_task(&f, "patch")?;
    let id = &plan["taskId"];
    let mut patched = advice("plan");
    patched["patch"] = json!("--- a/src/file\n+++ b/src/file\n");
    let mut requests = vec![
        submit_advice(&review["taskId"], advice("plan")),
        call(
            "submit_result",
            id,
            json!({"summary":"pass","verdict":"PASS","blocks":[],"notes":[]}),
        ),
        submit_advice(&patch["taskId"], advice("plan")),
        submit_advice(&patch["taskId"], advice("patch")),
        submit_advice(id, patched),
        submit_advice(&json!("unknown_id"), advice("plan")),
    ];
    for (k, v) in [
        ("summary", json!(" ")),
        ("plan", json!([])),
        ("extra", json!(true)),
        ("risks", json!([1])),
        ("invariants", json!(null)),
        ("test_cases", json!("test")),
    ] {
        let mut args = advice("plan");
        args[k] = v;
        requests.push(submit_advice(id, args));
    }
    for (k, v) in [
        ("file", json!(" ")),
        ("action", json!("rename")),
        ("symbols", json!([false])),
        ("rationale", json!("")),
        ("extra", json!(1)),
        ("key_snippet", json!([])),
    ] {
        let mut args = advice("plan");
        args["plan"][0][k] = v;
        requests.push(submit_advice(id, args));
    }
    for reply in exchange(&f, requests)? {
        assert_eq!(reply["isError"], true, "{reply}");
    }
    assert_eq!(fs::read_dir(f.queue.join("results"))?.count(), 0);
    Ok(())
}

#[test]
fn advice_rejects_unsafe_and_out_of_scope_paths() -> Test {
    let f = Fixture::new()?;
    let task = advice_task(&f, "patch")?;
    let mut requests = Vec::new();
    for bad in [
        "",
        "no headers",
        "--- /dev/null\n+++ /dev/null",
        "--- a/other\n+++ b/src/ok",
        "diff --git a/src/x b/src2/x",
        "diff --git a/README.md.bak b/src/ok",
        "+++ b/src/.env.local",
        "--- a/src/Foo.PEM",
        "+++ b/src/t.key",
        "+++ b/src/.git/config",
        "+++ b/src/../other",
        "+++ b/src/x\0y",
        "+++ b//src/x",
        "+++ b/src/./x",
        "+++ b/src//x",
        "+++ b/src/dir\\x",
        "+++ b/src/ok\n+++ b/other",
        "+++ b/src/ok\nrename to other",
        "+++ b/src/ok\ncopy from src/.env",
        "+++ b/src/ok\n+++ \"b/bad\"",
        "+++ b/src/ok\ndiff --git \"a/other\" \"b/other\"",
    ] {
        let mut args = advice("patch");
        args["patch"] = json!(bad);
        requests.push(submit_advice(&task["taskId"], args));
    }
    for reply in exchange(&f, requests)? {
        assert_eq!(reply["isError"], true, "{reply}");
    }
    assert_eq!(fs::read_dir(f.queue.join("results"))?.count(), 0);
    Ok(())
}

#[test]
fn legacy_review_and_empty_advice_allowlist() -> Test {
    let f = Fixture::new()?;
    let mut review = output(f.cli("pack").output()?, 0)?;
    review.as_object_mut().ok_or("review")?.remove("kind");
    let id = &review["taskId"];
    fs::write(
        f.queue
            .join("tasks")
            .join(format!("{}.json", id.as_str().ok_or("id")?)),
        review.to_string(),
    )?;
    let task = output(
        f.cli("advise")
            .args(["--mode", "patch", "--brief", "request", "--dry-run"])
            .output()?,
        0,
    )?;
    let mut ok = advice("patch");
    ok["patch"] =
        json!("diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n@@ -1 +1 @@\n-x\n+y\n");
    let mut bad = advice("patch");
    bad["patch"] = json!("diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/.git/config\n");
    let r = exchange(
        &f,
        vec![
            call("get_brief", id, json!({})),
            call(
                "submit_result",
                id,
                json!({"verdict":"PASS","summary":"ok","blocks":[],"notes":[]}),
            ),
            submit_advice(&task["taskId"], bad),
            submit_advice(&task["taskId"], ok),
        ],
    )?;
    assert_eq!(content(&r[0])?["kind"], "review");
    assert_eq!(content(&r[1])?["verdict"], "PASS");
    assert_eq!(r[2]["isError"], true);
    assert_eq!(r[3]["isError"], true);
    Ok(())
}

fn reject_ambiguous_headers(headers: &[&str], restrict_to_src: bool) -> Test {
    let f = Fixture::new()?;
    let mut cmd = f.cli("advise");
    cmd.args(["--mode", "patch", "--brief", "check paths", "--dry-run"]);
    if restrict_to_src {
        cmd.args(["--allow-path", "src"]);
    }
    let task = output(cmd.output()?, 0)?;
    let requests = headers
        .iter()
        .map(|header| {
            let mut args = advice("patch");
            let hunk = if header.starts_with("--- /dev/null\n") {
                "@@ -0,0 +1 @@\n+new\n"
            } else {
                "@@ -1 +1 @@\n-old\n+new\n"
            };
            args["patch"] = json!(format!("{header}\n{hunk}"));
            submit_advice(&task["taskId"], args)
        })
        .collect();
    for (header, reply) in headers.iter().zip(exchange(&f, requests)?) {
        assert_eq!(reply["isError"], true, "{header}: {reply}");
    }
    assert_eq!(fs::read_dir(f.queue.join("results"))?.count(), 0);
    Ok(())
}

#[test]
fn advice_rejects_timestamped_sensitive_destinations_in_allowed_dir() -> Test {
    reject_ambiguous_headers(
        &[
            "--- /dev/null\n+++ b/src/evil.pem 2026-01-01",
            "--- /dev/null\n+++ b/src/evil.pem 2026-01-01\t12:34:56 +0000",
            "--- /dev/null\n+++ b/src/.git 2026-01-01",
            "--- /dev/null\n+++ b/src/evil.key 2026-01-01 12:34:56 +0000",
        ],
        true,
    )
}

#[test]
fn advice_rejects_timestamped_exact_names_without_allowlist() -> Test {
    reject_ambiguous_headers(
        &[
            "--- /dev/null\n+++ b/config.toml 2026-01-01",
            "--- a/.npmrc 2026-01-01\n+++ b/ok",
            "--- a/.pypirc 2026-01-01\n+++ b/ok",
            "--- a/.cc-connect-data 2026-01-01\n+++ b/ok",
        ],
        false,
    )
}

#[test]
fn audit_brief_submit_and_advise_rejection() -> Test {
    let f = Fixture::new()?;
    let task = output(
        f.cli("audit")
            .args([
                "--brief",
                "hunt bugs",
                "--focus",
                "src/lib.rs",
                "--focus",
                "dir/",
                "--dry-run",
            ])
            .output()?,
        0,
    )?;
    assert_eq!(task["kind"], "audit");
    assert_eq!(task["focusFiles"], json!(["src/lib.rs", "dir"]));
    let id = &task["taskId"];
    let r = exchange(
        &f,
        vec![
            call("get_brief", id, json!({})),
            submit_advice(id, advice("plan")),
        ],
    )?;
    let brief = content(&r[0])?;
    for key in ["taskId", "kind", "repo", "head", "brief", "focusFiles"] {
        assert_eq!(
            brief.get(key).ok_or("missing brief field")?,
            &task[key],
            "{key}"
        );
    }
    assert!(brief.get("diff").is_none());
    assert!(brief.get("repoRoot").is_none());
    assert_eq!(r[1]["isError"], true, "{:?}", r[1]);
    assert_eq!(fs::read_dir(f.queue.join("results"))?.count(), 0);
    let r = exchange(
        &f,
        vec![call(
            "submit_result",
            id,
            json!({"verdict": "PASS", "summary": "clean", "blocks": [], "notes": [], "unchecked_scope": "manual"}),
        )],
    )?;
    assert_eq!(content(&r[0])?["verdict"], "PASS");
    let path = f
        .queue
        .join("results")
        .join(format!("{}.json", id.as_str().ok_or("id")?));
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert!(saved["submittedAt"].is_string());
    assert_eq!(saved["task_id"], *id);
    assert_eq!(saved["verdict"], "PASS");
    Ok(())
}

#[test]
fn advice_rejects_ambiguous_git_and_extended_headers() -> Test {
    reject_ambiguous_headers(
        &[
            "diff --git a/src/evil.pem 2026-01-01 b/src/ok",
            "diff --git a/src/ok b/src/evil.key 2026-01-01",
            "diff --git a/src/ok b/src/new\nrename to src/.git 2026-01-01",
            "diff --git a/src/ok b/src/new\ncopy from src/.npmrc 2026-01-01",
        ],
        true,
    )
}

#[test]
fn frozen_pages_preserve_deletion_and_hunks() -> Test {
    let f = Fixture::new()?;
    let mut diff = "diff --git a/file b/file\n--- a/file\n+++ b/file\n".to_owned();
    for i in 1..=5 {
        diff += &format!("@@ -{i} +{i} @@\n-old\n+{}\n", "文".repeat(10000));
    }
    let deleted = "diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-last\n";
    diff += deleted;
    fs::write(f.dir.join("change.diff"), &diff)?;
    let task = output(f.cli("pack").output()?, 0)?;
    let get = |a| content(&exchange(&f, vec![call("get_brief", &task["taskId"], a)])?[0]);
    let mut page = get(json!({}))?;
    assert_eq!(page["filesIndex"][1]["status"], "deleted");
    assert_eq!(page["filesIndex"][0]["hunks"], 5);
    assert_eq!(page["filesIndex"][1]["removedLines"], 1);
    let mut all = String::new();
    for _ in 0..8 {
        let d = page["diff"].as_str().ok_or("diff")?;
        assert!(d.ends_with('\n') && d.len() <= 65536);
        all += d;
        if page["hasMore"] == false {
            break;
        }
        page = get(json!({"diff_cursor":page["nextCursor"]}))?;
    }
    assert_eq!(all, diff);
    assert_eq!(
        get(json!({"diff_cursor":0,"diff_file":"gone","diff_limit_bytes":128}))?["diff"],
        deleted
    );
    Ok(())
}
#[test]
fn timeout_rejects_late_submit() -> Test {
    let f = Fixture::new()?;
    output(
        f.cli("run")
            .env("MOCK_MODE", "busy")
            .args(["--timeout", "0.25"])
            .output()?,
        4,
    )?;
    let t: Value = serde_json::from_slice(&fs::read(
        fs::read_dir(f.queue.join("tasks"))?
            .next()
            .ok_or("task")??
            .path(),
    )?)?;
    let id = t["taskId"].as_str().ok_or("id")?;
    let path = f.queue.join(format!("telemetry/{id}.json"));
    let bytes = fs::read(&path)?;
    let tel: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(tel["exitCode"], 4);
    assert_eq!(tel["rawError"], "REVIEW_TIMEOUT");
    assert!(matches!(
        tel["errorCode"].as_str(),
        Some("RUN_TIMEOUT" | "DISPATCH_TIMEOUT")
    ));
    for field in ["queueWaitMs", "dispatchMs", "modelRunMs", "slotIndex"] {
        assert!(tel[field].is_number());
    }
    let reply = exchange(
        &f,
        vec![call(
            "submit_result",
            &t["taskId"],
            json!({"verdict":"PASS","summary":"late","blocks":[],"notes":[]}),
        )],
    )?;
    assert_eq!(reply[0]["isError"], true);
    assert!(!f.queue.join(format!("results/{id}.json")).exists());
    assert_eq!(bytes, fs::read(path)?);
    Ok(())
}

#[test]
fn regression_repeated_diff_file_pages() -> Test {
    let f = Fixture::new()?;
    let first = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+文\n";
    let other = "diff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-b\n+c\n";
    let second = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-文\n+d\n";
    let last = "@@ -10 +10 @@\n-e\n+f\n";
    fs::write(
        f.dir.join("change.diff"),
        format!("{first}{other}{second}{last}"),
    )?;
    let task = output(f.cli("pack").output()?, 0)?;
    let get = |a| content(&exchange(&f, vec![call("get_brief", &task["taskId"], a)])?[0]);
    let all = get(json!({"diff_file":"x"}))?;
    assert_eq!(all["diff"], format!("{first}{second}{last}"));
    assert_eq!(all["filesIndex"][0]["hunks"], 1);
    assert_eq!(all["filesIndex"][2]["hunks"], 2);
    let mut cursor = 0;
    for chunk in [first, second, last] {
        let page = get(json!({"diff_file":"x","diff_cursor":cursor,"diff_limit_bytes":1}))?;
        assert_eq!(page["filesIndex"], all["filesIndex"]);
        assert_eq!(page["diff"], chunk);
        cursor += chunk.len();
        assert_eq!(page["nextCursor"], json!((chunk != last).then_some(cursor)));
    }
    Ok(())
}

#[test]
fn v2_flat_schema_and_precise_argument_errors() -> Test {
    let f = Fixture::new()?;
    let task = output(f.cli("pack").output()?, 0)?;
    let req = |edit: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"advise_stage_edits","arguments":{"task_id":task["taskId"],"edits":[edit]}}});
    let r = exchange(
        &f,
        vec![
            json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}),
            req(json!({"op":"replace"})),
            req(json!({"op":"create","path":"x","content":42})),
            req(json!({"op":"delete","path":"x"})),
            req(json!({"op":"create","path":"x","extra":true})),
        ],
    )?;
    let tools = r[0]["tools"].as_array().ok_or("tools")?;
    assert_eq!(tools.len(), 7);
    let schema = &tools
        .iter()
        .find(|v| v["name"] == "advise_stage_edits")
        .ok_or("stage")?["inputSchema"]["properties"]["edits"]["items"];
    assert_eq!(schema["type"], "object");
    assert!(schema.get("oneOf").is_none());
    assert_eq!(schema["required"], json!(["op", "path"]));
    assert_eq!(schema["additionalProperties"], false);
    for key in ["op", "path", "old_text", "new_text", "content"] {
        assert!(schema["properties"][key]["description"].is_string());
    }
    for (reply, key) in r[1..].iter().zip(["path", "content", "op", "extra"]) {
        assert_eq!(reply["isError"], true);
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .is_some_and(|s| s.contains(&format!("edits[0].{key}"))),
            "{reply}"
        );
    }
    Ok(())
}

#[test]
fn v2_batch_limits_outline_context_and_sandbox() -> Test {
    let f = Fixture::new()?;
    fs::write(
        f.repo.join("a.rs"),
        "// start\npub(crate) async fn hello() {}\nstruct World;\n",
    )?;
    fs::write(f.repo.join("b.ts"), "export const name = 1;\n".repeat(40))?;
    fs::write(
        f.repo.join("big"),
        format!("{}\n", "测\"\\".repeat(65)).repeat(510),
    )?;
    fs::write(f.repo.join("lines"), "row\n".repeat(401))?;
    symlink(f.dir.join("policy.json"), f.repo.join("link"))?;
    let task = output(f.cli("pack").output()?, 0)?;
    let id = &task["taskId"];
    let batch = |v: Value| call("read_file", id, json!({"requests":v}));
    let mut reqs = vec![
        batch(
            json!([{"rel_path":"a.rs","start_line":2,"end_line":2},{"rel_path":"lines"},{"rel_path":"big"},{"rel_path":"big"}]),
        ),
        call("list_files", id, json!({"include_outline":true})),
        call(
            "search_code",
            id,
            json!({"pattern":"hello","context_lines":1}),
        ),
        call("search_code", id, json!({"pattern":"测","context_lines":5})),
        batch(json!(vec![json!({"rel_path":"a.rs"}); 12])),
        batch(json!(vec![json!({"rel_path":"a.rs"}); 13])),
        batch(json!([])),
        call("read_file", id, json!({})),
        call(
            "read_file",
            id,
            json!({"rel_path":"a.rs","requests":[{"rel_path":"big"}]}),
        ),
        call("search_code", id, json!({"pattern":"x","context_lines":6})),
    ];
    for name in ["../policy.json", "link", ".env"] {
        reqs.push(batch(json!([{"rel_path":"a.rs"},{"rel_path":name}])));
    }
    let r = exchange(&f, reqs)?;
    let data = content(&r[0])?;
    assert!((90000..=96 * 1024).contains(&data.to_string().len()));
    let items = &data["items"];
    assert_eq!(items[0]["content"], "L2: pub(crate) async fn hello() {}\n");
    assert_eq!(items[0]["truncated"], false);
    assert_eq!(items[1]["nextLine"], 401);
    assert_eq!(items[1]["totalLines"], 401);
    for i in [2, 3] {
        assert_eq!(items[i]["truncated"], true);
        assert_eq!(items[i]["totalLines"], 510);
        assert_eq!(
            items[i]["nextLine"].as_u64(),
            items[i]["endLine"].as_u64().map(|n| n + 1)
        );
    }
    let out = content(&r[1])?;
    assert_eq!(out["outlines"]["a.rs"][0]["line"], 2);
    assert_eq!(
        out["outlines"]["b.ts"].as_array().ok_or("outline")?.len(),
        25
    );
    assert!(out.to_string().len() <= 48 * 1024);
    let hit = &content(&r[2])?["matches"][0];
    assert_eq!(hit["before"], json!(["// start"]));
    assert_eq!(hit["after"], json!(["struct World;"]));
    let hits = content(&r[3])?;
    assert_eq!(hits["truncated"], true);
    assert!(hits.to_string().len() <= 32 * 1024);
    assert_eq!(
        content(&r[4])?["items"].as_array().ok_or("items")?.len(),
        12
    );
    for reply in &r[5..] {
        assert_eq!(reply["isError"], true, "{reply}");
    }
    Ok(())
}

#[test]
fn v2_outline_languages_and_total_budget() -> Test {
    let f = Fixture::new()?;
    for (path, signature) in [
        ("a.rs", "impl<T> Container<T> {"),
        ("b.ts", "export interface Box {"),
        ("c.tsx", "export type State = {};"),
        ("d.js", "export default class Example {}"),
        ("e.jsx", "export function Example() {}"),
        ("f.mjs", "export const value = 5;"),
        ("g.cjs", "function run() {}"),
        ("h.py", "    async def run(self):"),
        ("i.go", "func (s Server) Run() {"),
    ] {
        fs::write(f.repo.join(path), format!("\n{signature}\n"))?;
    }
    for i in 0..20 {
        fs::write(
            f.repo.join(format!("z{i}.rs")),
            format!("pub fn {}() {{}}\n", "x".repeat(201)).repeat(30),
        )?;
    }
    let task = output(f.cli("pack").output()?, 0)?;
    let replies = exchange(
        &f,
        vec![call(
            "list_files",
            &task["taskId"],
            json!({"include_outline":true}),
        )],
    )?;
    let data = content(&replies[0])?;
    assert!((46000..=48 * 1024).contains(&data.to_string().len()));
    assert_eq!(data["truncated"], true);
    for path in [
        "a.rs", "b.ts", "c.tsx", "d.js", "e.jsx", "f.mjs", "g.cjs", "h.py", "i.go",
    ] {
        assert_eq!(data["outlines"][path][0]["line"], 2, "{path}");
    }
    Ok(())
}

#[test]
fn v2_oversized_line_makes_progress() -> Test {
    let f = Fixture::new()?;
    fs::write(
        f.repo.join("huge"),
        format!("{}\nnext\n", "界".repeat(50000)),
    )?;
    let task = output(f.cli("pack").output()?, 0)?;
    let read = |n: u64| {
        call(
            "read_file",
            &task["taskId"],
            json!({"requests":[{"rel_path":"huge","start_line":n}]}),
        )
    };
    let r = exchange(&f, vec![read(1), read(2)])?;
    let item = &content(&r[0])?["items"][0];
    assert_eq!(item["totalLines"], 2);
    assert_eq!(item["truncated"], true);
    assert_eq!(item["partialLine"], 1);
    assert_eq!(item["nextLine"], 2);
    assert!(
        item["content"]
            .as_str()
            .is_some_and(|s| s.starts_with("L1: 界") && s.ends_with('界'))
    );
    assert_eq!(content(&r[1])?["items"][0]["content"], "L2: next\n");
    Ok(())
}
