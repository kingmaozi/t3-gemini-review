mod advice;
mod schema;
use crate::{
    Error, Result,
    sandbox::{Sandbox, clip},
    store::{self, Store},
};
pub(crate) use advice::validate_advice;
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
        "Read the task kind and brief. Review diffs are capped at 64 KiB. Advice includes mode, allowedPaths and focusFiles. Audit includes repo, head, brief and focusFiles.",
        object(json!({"task_id":id()}), task),
        true,
        |_, t, _| brief(t),
    );
    register(
        "review_read_file",
        "Read current repository lines (1-based inclusive, up to 400 lines or 32 KiB).",
        object(
            json!({"task_id":id(),"rel_path":text(),"start_line":positive(),"end_line":positive()}),
            &["task_id", "rel_path"],
        ),
        true,
        |_, t, a| Sandbox::new(t)?.read(&a),
    );
    register(
        "review_list_files",
        "List repository-relative paths recursively under rel_dir.",
        object(
            json!({"task_id":id(),"rel_dir":text(),"max_entries":{"type":"integer","minimum":1,"maximum":500,"default":200}}),
            task,
        ),
        true,
        |_, t, a| Sandbox::new(t)?.list(&a),
    );
    let mut pattern = text();
    pattern["maxLength"] = json!(200);
    register(
        "review_search_code",
        "Case-sensitive line search, literal by default, optional linear-time regex.",
        object(
            json!({"task_id":id(),"pattern":pattern,"rel_dir":text(),"is_regex":{"type":"boolean","default":false},
            "max_matches":{"type":"integer","minimum":1,"maximum":150,"default":50}}),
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
        "advise_submit_result",
        "Submit a plan or a plan with a unified diff in the requested mode. Respect allowedPaths.",
        schema::advice(),
        false,
        |store, task, mut args| {
            validate_advice(task, &args)?;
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
fn brief(task: &Value) -> Result<Value> {
    if task["kind"] == "audit" {
        return Ok(json!({"taskId":task["taskId"], "kind":"audit",
            "repo":task["repo"],"head":task["head"],"brief":task["brief"],
            "focusFiles":task["focusFiles"]}));
    }
    if task["kind"] == "advise" {
        return Ok(
            json!({"taskId":task["taskId"], "kind":"advise","mode":task["mode"],
            "repo":task["repo"],"head":task["head"],"brief":task["brief"],
            "allowedPaths":task["allowedPaths"],"focusFiles":task["focusFiles"]}),
        );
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
    data["diff"] = json!(clip(diff, 65536));
    if diff.len() > 65536 {
        data["diffTruncated"] = json!(true);
        data["hint"] = json!("Diff truncated at 64 KiB. Use review_read_file for more context.");
    }
    Ok(data)
}
fn submit(store: &Store, task: &Value, mut args: Value) -> Result<Value> {
    let id = task["taskId"].as_str().ok_or(Error(2, "Task mismatch"))?;
    let time = std::process::Command::new("/bin/date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()?;
    if !time.status.success() {
        return Err(Error(2, "Timestamp unavailable"));
    }
    args["submittedAt"] = json!(String::from_utf8_lossy(&time.stdout).trim());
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
    if !schema::valid(&tool.spec["inputSchema"], &args) {
        return Err(Error(2, "Invalid arguments"));
    }
    let store = Store::open()?;
    let task = store.task(
        args["task_id"]
            .as_str()
            .ok_or(Error(2, "Invalid task_id"))?,
    )?;
    (tool.run)(&store, &task, args)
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
    fn brief_keeps_only_factual_review_hints() {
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
                "派 gemini-review 子代理执行 /Users/longxiaking/.t3/bin/t3-gemini-review run",
                123
            ],
            "diff": "diff --git a/src/lib.rs b/src/lib.rs"
        });
        let out = brief(&task).expect("brief");
        assert_eq!(
            out["reviewHints"],
            json!(["本次微调既有测试文件(tests/a.rs(-2L)，共删 2 行)"])
        );
    }
}
