use crate::{Error, Result};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub const LIMIT: Duration = Duration::from_secs(10);
const FAILED: Error = Error(5, "CUA_UNAVAILABLE");
pub struct Driver(PathBuf);
impl Driver {
    pub fn check() -> Result<Self> {
        let path = env::var_os("CUA_DRIVER_BIN")
            .filter(|s| !s.is_empty())
            .map_or_else(
                || PathBuf::from("/Users/longxiaking/.local/bin/cua-driver"),
                PathBuf::from,
            );
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
            return Err(Error(5, "CUA_NOT_EXECUTABLE"));
        }
        Ok(Self(path))
    }
    pub fn call(&self, tool: &str, mut args: Value, timeout: Duration) -> Result<Value> {
        match tool {
            "click" | "type_text" | "invoke_menu" => args["delivery_mode"] = json!("background"),
            "list_windows" | "get_window_state" => {}
            _ => return Err(Error(5, "UNSUPPORTED_AX_ACTION")),
        }
        let mut child = Command::new(&self.0)
            .args(["call", tool, &args.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| FAILED)?;
        let stdout = child.stdout.take().ok_or(FAILED)?;
        let (send, recv) = mpsc::channel();
        // Drain the pipe while the driver runs so a large AX tree cannot deadlock wait().
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if stdout.take((16 << 20) + 1).read_to_end(&mut bytes).is_ok()
                && bytes.len() <= 16 << 20
            {
                let _ = send.send(bytes);
            }
        });
        let started = Instant::now();
        let bytes = recv.recv_timeout(timeout);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    return Err(FAILED);
                }
                break;
            }
            if started.elapsed() >= timeout || bytes.is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if timeout < LIMIT && started.elapsed() >= timeout {
                    Error(4, "REVIEW_TIMEOUT")
                } else {
                    FAILED
                });
            }
            thread::sleep(Duration::from_millis(1));
        }
        let mut raw: Value =
            serde_json::from_slice(&bytes.map_err(|_| FAILED)?).map_err(|_| FAILED)?;
        if raw["isError"] == true {
            return Err(FAILED);
        }
        let result = if !raw["structuredContent"].is_null() {
            raw["structuredContent"].take()
        } else if !raw["result"].is_null() {
            raw["result"].take()
        } else {
            raw
        };
        if !(result.is_object() || result.is_array())
            || !result["error"].is_null()
            || result["ok"] == false
            || result["effect"] == "refused"
            || result["isError"] == true
        {
            return Err(FAILED);
        }
        Ok(result)
    }
    pub fn window(&self, session: &str) -> Result<Value> {
        let listing = self.call(
            "list_windows",
            json!({"app":"Gemini","session":session}),
            LIMIT,
        )?;
        let windows = listing
            .as_array()
            .or_else(|| listing["windows"].as_array())
            .ok_or(Error(5, "GEMINI_WINDOW_UNAVAILABLE"))?;
        let mut best = None;
        let mut score = (false, 0.0);
        for win in windows {
            if win["layer"] != 0
                || win["kind"] == "window_sharing_indicator"
                || !win["pid"].as_u64().is_some_and(|p| p > 0)
                || win["window_id"].is_null()
            {
                continue;
            }
            let title = win["title"].as_str().unwrap_or("").trim().to_lowercase();
            let label = title
                .strip_prefix("gemini")
                .unwrap_or(&title)
                .trim_start_matches([' ', '-', '–', '—', ':']);
            if matches!(
                label,
                "常规" | "通用" | "设置" | "偏好设置" | "settings" | "preferences" | "general"
            ) {
                continue;
            }
            let bounds = win
                .get("bounds")
                .or_else(|| win.get("frame"))
                .unwrap_or(win);
            let area = bounds["width"]
                .as_f64()
                .or_else(|| bounds["w"].as_f64())
                .unwrap_or(0.0)
                * bounds["height"]
                    .as_f64()
                    .or_else(|| bounds["h"].as_f64())
                    .unwrap_or(0.0);
            let rank = (title.is_empty() || title.starts_with("gemini"), area);
            if best.is_none() || rank > score {
                best =
                    Some(json!({"pid":win["pid"],"window_id":win["window_id"],"session":session}));
                score = rank;
            }
        }
        best.ok_or(Error(5, "GEMINI_WINDOW_UNAVAILABLE"))
    }
    pub fn state(&self, win: &Value, query: &str, timeout: Duration) -> Result<Snapshot> {
        let mut args = win.clone();
        args["query"] = json!(query);
        args["tree_format"] = json!("both");
        args["include_screenshot"] = json!(false);
        Ok(Snapshot(self.call("get_window_state", args, timeout)?))
    }
}
pub struct Snapshot(Value);
impl Snapshot {
    pub fn rows(&self) -> impl Iterator<Item = &str> {
        self.0["tree_markdown"].as_str().unwrap_or("").lines()
    }
    pub fn find(&self, needle: &str) -> Option<&str> {
        self.rows().find(|s| s.contains(needle))
    }
    pub fn by_id(&self, id: &str) -> Option<&str> {
        self.rows().find(|s| {
            s.split(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | ',' | '{'))
                .any(|field| {
                    field
                        .strip_prefix("id=")
                        .is_some_and(|v| v.trim_matches(['\'', '"', ',', ')', ']', '}']) == id)
                })
        })
    }
    pub fn token(&self, row: &str) -> Result<String> {
        let index = row
            .split_once('[')
            .and_then(|(_, s)| s.split_once(']'))
            .and_then(|(s, _)| s.parse::<u64>().ok())
            .ok_or(Error(5, "AX_TARGET_UNAVAILABLE"))?;
        if let Some(elements) = self.0["elements"].as_array()
            && let Some(t) = elements
                .iter()
                .find(|e| {
                    let value = e.get("element_index").unwrap_or(&e["index"]);
                    value == index
                        || value.as_str().and_then(|s| s.parse::<u64>().ok()) == Some(index)
                })
                .and_then(|e| e["element_token"].as_str())
                .filter(|s| !s.is_empty())
        {
            return Ok(t.to_owned());
        }
        let snap = self.0["snapshot_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Error(5, "AX_TARGET_UNAVAILABLE"))?;
        Ok(format!("{snap}:{index}"))
    }
}
