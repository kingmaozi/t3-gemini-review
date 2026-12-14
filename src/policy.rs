use crate::{Error, Result, setting, store};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    schema: String,
    pub enabled: bool,
    allow_release: bool,
    allow_red_hard: bool,
    max_round: u8,
    pub timeout_sec: u64,
    #[serde(flatten)]
    other: Map<String, Value>,
}
fn path() -> Result<std::path::PathBuf> {
    setting(
        "T3_GEMINI_REVIEW_POLICY_PATH",
        ".t3/hub/gemini-review-policy.json",
    )
}
impl Policy {
    pub(crate) fn advice_timeout() -> Result<u64> {
        if !path()?.try_exists()? {
            return Ok(180);
        }
        Ok(Self::load()?.timeout_sec)
    }
    pub fn load() -> Result<Self> {
        let p: Self = serde_json::from_reader(store::read_regular(&path()?)?)
            .map_err(|_| Error(2, "INVALID_POLICY"))?;
        if p.schema != "t3-gemini-review-policy/1"
            || !(1..=3).contains(&p.max_round)
            || !(1..=9_007_199_254_740_991).contains(&p.timeout_sec)
        {
            return Err(Error(2, "INVALID_POLICY"));
        }
        Ok(p)
    }
    pub fn save(&self) -> Result<()> {
        store::atomic(&path()?, &serde_json::to_vec_pretty(self)?)
    }
}
