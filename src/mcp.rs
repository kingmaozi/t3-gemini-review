mod advice;
mod schema;
use crate::{
    Error, Result,
    sandbox::Sandbox,
    store::{self, Store},
};
pub(crate) use advice::{validate_advice, verify};
pub use schema::validate_result;
use schema::{id, object, positive, text};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

struct Tool {
    spec: Value,
    run: fn(&Store, &Value, Value) -> Result<Value>,
}
fn registry() -> Vec<Tool> {
    let task = &["task_id"];
    let mut tools = Vec::new();
    let mut register = |name: &str,
                        description: &str,
                        schema: Value,
                        readonly: bool,
                        run: fn(&Store, &Value, Value) -> Result<Value>| {
        tools.push(Tool {
            spec: json!({"name":name,"description":description,"inputSchema":schema,
            "annotations":{"readOnlyHint":readonly,"destructiveHint":false,"idempotentHint":true}}),
            run,
        });
    };
    register(
        "review_get_brief",
        "Read the task kind and brief. Page frozen review hunks (64 KiB target). Continue with diff_cursor=nextCursor or select diff_file. Advice includes mode, allowedPaths and focusFiles. Audit includes repo, head, brief and focusFiles.",
        object(
            json!({"task_id":id(),"diff_cursor":{"type":"integer","minimum":0},"diff_file":text(),"diff_limit_bytes":positive()}),
            task,
        ),
        true,
        |_, t, a| brief(t, &a),
    );
    register(
        "review_read_file",
        "Read rel_path (1-based inclusive, 400 lines or 32 KiB) OR requests (1-12 ranges, 400 lines each, 96 KiB shared).",
        schema::read_file(),
        true,
        |_, t, a| Sandbox::new(t)?.read(&a),
    );
    register(
        "review_list_files",
        "List repository-relative paths recursively under rel_dir. Set include_outline for source signatures and line numbers.",
        object(
            json!({"task_id":id(),"rel_dir":text(),"include_outline":{"type":"boolean","default":false},"max_entries":{"type":"integer","minimum":1,"maximum":500,"default":200}}),
            task,
        ),
        true,
        |_, t, a| Sandbox::new(t)?.list(&a),
    );
    let mut pattern = text();
    pattern["maxLength"] = json!(200);
    register(
        "review_search_code",
        "Case-sensitive line search, literal by default, optional linear-time regex and context_lines (0-5).",
        object(
            json!({"task_id":id(),"pattern":pattern,"rel_dir":text(),"is_regex":{"type":"boolean","default":false},
            "context_lines":{"type":"integer","minimum":0,"maximum":5,"default":0},"max_matches":{"type":"integer","minimum":1,"maximum":150,"default":50}}),
            &["task_id", "pattern"],
        ),
        true,
        |_, t, a| Sandbox::new(t)?.search(&a),
    );
    register(
        "review_submit_result",
        "Submit review. PASS requires zero blocks, BLOCK requires at least one.",
        schema::submission(),
        false,
        |store, task, args| {
            if task
                .get("kind")
                .is_some_and(|kind| kind != "review" && kind != "audit")
            {
                return Err(Error(2, "Expected review or audit task"));
            }
            validate_result(&args)?;
            submit(store, task, args)
        },
    );
    register(
        "advise_stage_edits",
        r#"Stage atomic edits in allowedPaths (advise/patch only). Each item in edits: {op:"replace", path, old_text, new_text} or {op:"create", path, content}."#,
        schema::stage(),
        false,
        crate::staging::stage,
    );
    register(
        "advise_submit_result",
        "Submit plan or seal advise_stage_edits. Omit patch, never write a diff.",
        schema::advice(),
        false,
        |store, task, mut args| {
            advice::validate_input(task, &args)?;
            if task["mode"] == "patch" {
                return crate::staging::seal(store, task, args, submit);
            }

            args["kind"] = json!("advise");
            submit(store, task, args)
        },
    );
    tools
}
fn factual_review_hints(v: &Value) -> Value {
    let Some(items) = v.as_array() else {
        return json!([]);
    };
    const FACTUAL_PREFIX: &str = "本次微调既有测试文件";
    let filtered: Vec<Value> = items
        .iter()
        .filter_map(|item| {
            let s = item.as_str()?.trim();
            let rest = s.strip_prefix(FACTUAL_PREFIX)?;
            let fact = rest
                .split_once('：')
                .map_or(s, |(head, _)| &s[..FACTUAL_PREFIX.len() + head.len()]);
            Some(Value::String(fact.to_owned()))
        })
        .collect();
    Value::Array(filtered)
}
fn brief(task: &Value, args: &Value) -> Result<Value> {
    if task["kind"] == "audit" {
        return Ok(json!({"taskId":task["taskId"], "kind":"audit",
            "repo":task["repo"],"head":task["head"],"brief":task["brief"],
            "focusFiles":task["focusFiles"]}));
    }
    if task["kind"] == "advise" {
        let mut data = json!({"taskId":task["taskId"], "kind":"advise","mode":task["mode"],
            "repo":task["repo"],"head":task["head"],"brief":task["brief"],
            "allowedPaths":task["allowedPaths"],"focusFiles":task["focusFiles"]});
        if let Some(context) = task.get("retryContext") {
            data["retryContext"] = context.clone();
        }
        return Ok(data);
    }
    let mut data = json!({"kind":"review"});
    for key in [
        "taskId",
        "repo",
        "head",
        "base",
        "snapshotHash",
        "author",
        "round",
        "lane",
        "files",
        "reviewHints",
        "reReviewNote",
        "brief",
    ] {
        if let Some(v) = task.get(key) {
            data[key] = if key == "reviewHints" {
                factual_review_hints(v)
            } else {
                v.clone()
            };
        }
    }
    let diff = task["diff"].as_str().ok_or(Error(2, "Invalid task"))?;
    crate::diff_page::page(&mut data, diff, args)?;
    Ok(data)
}
fn submit(store: &Store, task: &Value, mut args: Value) -> Result<Value> {
    let id = task["taskId"].as_str().ok_or(Error(2, "Task mismatch"))?;
    args["submittedAt"] = json!(store::timestamp()?);
    let _terminal = store.terminal(id)?;
    store.ensure_open(id)?;
    store::atomic(&store.path(id, true)?, &serde_json::to_vec_pretty(&args)?)?;
    if args["kind"] == "advise" {
        Ok(json!({"ok":true,"task_id":id,"kind":"advise","mode":args["mode"]}))
    } else {
        Ok(json!({"ok":true,"task_id":id,"verdict":args["verdict"]}))
    }
}
fn call(tools: &[Tool], mut params: Value) -> Result<Value> {
    let tool = tools
        .iter()
        .find(|t| t.spec["name"] == params["name"])
        .ok_or(Error(2, "Unknown tool"))?;
    let args = params["arguments"].take();
    let start = std::time::Instant::now();
    let store = Store::open()?;
    let id = args["task_id"]
        .as_str()
        .ok_or(Error(2, "Invalid task_id"))?
        .to_owned();
    let task = store.task(&id)?;
    let name = tool.spec["name"].as_str().ok_or(Error(2, "Unknown tool"))?;
    let outcome = if let Err(reason) = schema::validate(&tool.spec["inputSchema"], &args, "$") {
        Ok(json!({"argumentError":format!("Invalid arguments: {reason}")}))
    } else {
        (tool.run)(&store, &task, args)
    };
    let rejected = !outcome
        .as_ref()
        .is_ok_and(|v| v.get("stageError").is_none() && v.get("argumentError").is_none());
    let _ = crate::telemetry::record(&store, &id, name, start, rejected);
    outcome
}
fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn dispatch(tools: &[Tool], mut request: Value) -> Option<Value> {
    if request["jsonrpc"] != "2.0" || !request["method"].is_string() {
        return Some(rpc_error(&Value::Null, -32600, "Invalid Request"));
    }
    let id = request.get("id")?.clone();
    let params = request["params"].take();
    let result = match request["method"].as_str()? {
        "notifications/initialized" => return None,
        "initialize" => {
            json!({"protocolVersion":params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities":{"tools":{}},"serverInfo":{"name":"gemini-review","version":"1.0.0"}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools.iter().map(|t|&t.spec).collect::<Vec<_>>()}),
        "tools/call" => match call(tools, params) {
            Ok(data) if data.get("argumentError").is_some() => {
                json!({"isError":true,"content":[{"type":"text","text":data["argumentError"]}]})
            }
            Ok(data) if data.get("stageError").is_some() => {
                json!({"isError":true,"content":[{"type":"text","text":data["stageError"].to_string()}]})
            }
            Ok(data) => {
                json!({"content":[{"type":"text","text":match data {Value::String(s)=>s,v=>v.to_string()}}]})
            }
            Err(e) => json!({"isError":true,"content":[{"type":"text","text":e.1}]}),
        },
        _ => return Some(rpc_error(&id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
const MAX_FRAME: usize = 16 << 20;
pub fn serve(mut reader: impl BufRead, mut writer: impl Write) -> io::Result<()> {
    let tools = registry();
    loop {
        let mut buf = Vec::new();
        if reader
            .by_ref()
            .take((MAX_FRAME + 1) as u64)
            .read_until(b'\n', &mut buf)?
            == 0
        {
            return Ok(());
        }
        if buf.len() > MAX_FRAME {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let first = buf.trim_ascii();
        if first.is_empty() {
            continue;
        }
        let framed = first
            .get(..15)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"Content-Length:"));
        if framed {
            let len = std::str::from_utf8(&first[15..])
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|n| *n <= MAX_FRAME)
                .ok_or(io::ErrorKind::InvalidData)?;
            let mut left = 8192;
            loop {
                buf.clear();
                let n = reader.by_ref().take(left).read_until(b'\n', &mut buf)?;
                if n == 0 || !buf.ends_with(b"\n") {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                left -= n as u64;
                if buf.trim_ascii().is_empty() {
                    break;
                }
            }
            buf.resize(len, 0);
            reader.read_exact(&mut buf)?;
        }
        let response = match serde_json::from_slice(&buf) {
            Ok(request) => dispatch(&tools, request),
            Err(_) => Some(rpc_error(&Value::Null, -32700, "Parse error")),
        };
        if let Some(value) = response {
            let bytes = serde_json::to_vec(&value)?;
            if framed {
                write!(writer, "Content-Length: {}\r\n\r\n", bytes.len())?
            }
            writer.write_all(&bytes)?;
            if !framed {
                writeln!(writer)?
            }
            writer.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_keeps_only_factual_review_hints() -> Result<()> {
        let task = json!({
            "taskId": "0123456789abcdef0123456789abcdef",
            "kind": "review",
            "repo": "demo",
            "head": "abc123",
            "snapshotHash": "deadbeef",
            "author": "gpt",
            "round": 1,
            "lane": "YELLOW",
            "files": ["src/lib.rs"],
            "reviewHints": [
                "【原会话续跑与连续2败回落铁律】任何子代理提前返回或失败 1 次...",
                "  本次微调既有测试文件(tests/a.rs(-2L)，共删 2 行)：审查首步必核查 test diff，严禁削弱或删除原有断言",
                "跨文件改 ORM/SQL 或高基数表查询时，先用免费 Ember 30s 切出关联 Schema/索引定义与上下游调用链喂给审查员",
                "Dots Fusion 优先省本地：能用云端 Dots 优先走 Dots",
                "派 gemini-review 子代理执行 ~/.t3/bin/t3-gemini-review run",
                123
            ],
            "diff": "diff --git a/src/lib.rs b/src/lib.rs"
        });
        let out = brief(&task, &json!({}))?;
        assert_eq!(
            out["reviewHints"],
            json!(["本次微调既有测试文件(tests/a.rs(-2L)，共删 2 行)"])
        );
        Ok(())
    }
}
