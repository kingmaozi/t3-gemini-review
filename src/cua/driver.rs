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
        let path = match env::var_os("CUA_DRIVER_BIN").filter(|s| !s.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|home| PathBuf::from(home).join(".local/bin/cua-driver"))
                .ok_or(Error(5, "CUA_NOT_EXECUTABLE"))?,
        };
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
            return Err(Error(5, "CUA_NOT_EXECUTABLE"));
        }
        Ok(Self(path))
    }
    pub fn call(&self, tool: &str, mut args: Value, timeout: Duration) -> Result<Value> {
        match tool {
            "click" | "type_text" | "invoke_menu" => args["delivery_mode"] = json!("background"),
            "list_windows" | "get_window_state" | "set_value" => {}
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
        self.window_with_timeout(session, LIMIT)
    }
    pub(super) fn window_with_timeout(&self, session: &str, timeout: Duration) -> Result<Value> {
        let listing = self.call(
            "list_windows",
            json!({"app":"Gemini","session":session}),
            timeout,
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
        // Leave time for the child to serialize the AX tree and exit.
        args["timeout_ms"] = json!(timeout.as_millis().saturating_sub(500).clamp(100, 5000));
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
    pub fn by_role(&self, role: &str) -> Option<&str> {
        self.rows().find(|row| {
            Self::indexed_row(row).is_some_and(|(_, fields)| {
                fields
                    .split(|c: char| c.is_whitespace() || matches!(c, '[' | '(' | '=' | '{' | ':'))
                    .next()
                    == Some(role)
            })
        })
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
    fn indexed_row(row: &str) -> Option<(u64, &str)> {
        let (_, indexed) = row.split_once('[')?;
        let (index, fields) = indexed.split_once(']')?;
        Some((index.parse().ok()?, fields.trim_start()))
    }
    fn element(&self, index: u64) -> Option<&Value> {
        self.0["elements"].as_array()?.iter().find(|e| {
            let value = e.get("element_index").unwrap_or(&e["index"]);
            value == index || value.as_str().and_then(|s| s.parse::<u64>().ok()) == Some(index)
        })
    }
    pub fn input_value(&self) -> Option<&str> {
        let row = self.by_role("AXTextArea")?;
        let (index, fields) = Self::indexed_row(row)?;
        if let Some(value) = self.element(index).and_then(|e| e["value"].as_str()) {
            return Some(value);
        }
        let rest = fields.strip_prefix("AXTextArea")?;
        let value = rest
            .trim_start()
            .strip_prefix('=')
            .or_else(|| {
                rest.split_once("value=")
                    .or_else(|| rest.split_once("value: "))
                    .map(|(_, text)| text)
            })
            .map(|text| text.trim().trim_matches(['"', '\'', ']', ')']));
        value.or_else(|| rest.contains("@t3-gemini-review").then_some(rest))
    }
    pub fn complete(&self) -> bool {
        self.0["truncated"] != true && self.0["degraded_reason"].is_null()
    }
    pub fn token(&self, row: &str) -> Result<String> {
        let (index, _) = Self::indexed_row(row).ok_or(Error(5, "AX_TARGET_UNAVAILABLE"))?;
        if let Some(t) = self
            .element(index)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_uses_truncation_and_degradation_flags() {
        let mut view = Snapshot(json!({"elements_complete":false,"truncated":false,
            "truncation_reason":null,"degraded_reason":null}));
        assert!(view.complete());
        view.0["truncated"] = json!(true);
        assert!(!view.complete());
        view.0["truncated"] = json!(false);
        view.0["degraded_reason"] = json!("incomplete walk");
        assert!(!view.complete());
    }

    #[test]
    fn input_ignores_titles_scroll_values_and_longer_roles() -> Result<()> {
        let view = Snapshot(json!({
            "tree_markdown": "[1] AXButton \"讨论 AXTextArea\"\n[2] AXScrollArea = \"AXTextArea\"\n[3] AXTextAreaExtra\n  [309] AXTextArea = \"draft\"",
            "snapshot_id":"s00000001"
        }));
        assert_eq!(view.input_value(), Some("draft"));
        let row = view
            .by_role("AXTextArea")
            .ok_or(Error(5, "missing input"))?;
        assert_eq!(view.token(row)?, "s00000001:309");
        Ok(())
    }
}
