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
    assert_eq!(tools.len(), 5);
    for tool in tools {
        assert_eq!(
            tool["annotations"]["readOnlyHint"],
            tool["name"] != "review_submit_result"
        )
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
