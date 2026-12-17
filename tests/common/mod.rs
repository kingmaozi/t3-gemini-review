use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};
pub type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
pub struct Fixture {
    pub dir: PathBuf,
    pub repo: PathBuf,
    pub queue: PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Fixture {
    pub fn new() -> Test<Self> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "fixture-{}",
                t3_gemini_review::store::nonce().map_err(|e| e.1)?
            ));
        fs::create_dir(&dir)?;
        let fixture = Self {
            repo: dir.join("repo"),
            queue: dir.join("queue"),
            dir,
        };
        fs::create_dir(&fixture.repo)?;
        fs::write(fixture.dir.join("policy.json"),json!({"schema":"t3-gemini-review-policy/1","enabled":false,"maxRound":2,"allowRedHard":false,"allowRelease":false,"timeoutSec":3,"custom":1}).to_string())?;
        fs::write(
            fixture.dir.join("change.diff"),
            "+++ b/src/lib.rs\n+added\n",
        )?;
        Ok(fixture)
    }
    pub fn command(&self, binary: &str) -> Command {
        let mut c = Command::new(binary);
        c.current_dir(&self.repo)
            .env("HOME", &self.dir)
            .env("GIT_CEILING_DIRECTORIES", &self.dir)
            .env("T3_GEMINI_REVIEW_HOME", &self.queue)
            .env("T3_GEMINI_REVIEW_POLICY_PATH", self.dir.join("policy.json"))
            .env("T3_GATE_BIN", self.dir.join("gate.mjs"))
            .env(
                "CUA_DRIVER_BIN",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/common/driver.sh"),
            )
            .env("MOCK_MCP", env!("CARGO_BIN_EXE_gemini-review-mcp"))
            .env("MOCK_MODE", "pass")
            .env_remove("T3_GEMINI_REVIEW_MAX_CONCURRENT")
            .env_remove("T3_GEMINI_REVIEW_MODEL")
            .env("T3_GEMINI_REVIEW_UI_RETRY_MS", "400")
            .env("T3_GEMINI_REVIEW_POLL_MS", "10")
            .env("T3_GEMINI_REVIEW_SETTLE_MS", "15")
            .env("T3_GEMINI_REVIEW_LOCK_STALE_MS", "60000")
            .env("T3_GEMINI_REVIEW_LOCK_TIMEOUT_MS", "2000");
        c
    }
    pub fn cli(&self, cmd: &str) -> Command {
        let mut c = self.command(env!("CARGO_BIN_EXE_t3-gemini-review"));
        c.arg(cmd);
        if matches!(cmd, "run" | "pack") {
            c.arg("--inline-diff").arg(self.dir.join("change.diff"));
        }
        c
    }
}
pub fn output(out: Output, code: i32) -> Test<Value> {
    assert_eq!(
        out.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    })?)
}
