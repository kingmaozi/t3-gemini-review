use crate::{Error, Result, setting, store};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::env;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    schema: String,
    pub enabled: bool,
    allow_release: bool,
    allow_red_hard: bool,
    max_round: u8,
    pub timeout_sec: u64,
    #[serde(default = "model_default")]
    pub model: String,
    #[serde(default = "queue_default")]
    pub queue_timeout_sec: u64,
    #[serde(default = "dispatch_default")]
    pub dispatch_timeout_sec: u64,
    #[serde(default = "extend_default")]
    pub activity_extend_sec: u64,
    #[serde(
        default,
        deserialize_with = "activity_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub activity_max_sec: Option<u64>,
    #[serde(default = "hard_default")]
    pub total_hard_cap_sec: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    #[serde(flatten)]
    other: Map<String, Value>,
}
fn path() -> Result<std::path::PathBuf> {
    setting(
        "T3_GEMINI_REVIEW_POLICY_PATH",
        ".t3/hub/gemini-review-policy.json",
    )
}
// A missing limit follows the legacy model budget. Explicit null is invalid.
fn activity_limit<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}
fn queue_default() -> u64 {
    90
}
fn dispatch_default() -> u64 {
    60
}
fn extend_default() -> u64 {
    90
}
fn hard_default() -> u64 {
    750
}
fn model_default() -> String {
    "Neon".into()
}
pub(crate) fn normalize_model(value: &str) -> Option<&'static str> {
    if value.eq_ignore_ascii_case("neon") {
        Some("Neon")
    } else if value.eq_ignore_ascii_case("carbon") {
        Some("Carbon")
    } else {
        None
    }
}

impl Policy {
    pub(crate) fn for_advice() -> Result<Self> {
        if path()?.try_exists()? {
            return Self::load();
        }
        Ok(Self {
            schema: "t3-gemini-review-policy/1".into(),
            enabled: false,
            allow_release: false,
            allow_red_hard: false,
            max_round: 1,
            timeout_sec: 180,
            model: model_default(),
            max_concurrent: None,
            queue_timeout_sec: queue_default(),
            dispatch_timeout_sec: dispatch_default(),
            activity_extend_sec: extend_default(),
            activity_max_sec: None,
            total_hard_cap_sec: hard_default(),
            other: Map::new(),
        })
    }
    pub fn resolve_model(&self, cli: Option<&str>) -> Result<String> {
        if let Some(raw) = cli {
            return normalize_model(raw)
                .map(str::to_owned)
                .ok_or(Error(2, "INVALID_ARGUMENTS"));
        }
        match env::var("T3_GEMINI_REVIEW_MODEL") {
            Ok(raw) => normalize_model(raw.trim())
                .map(str::to_owned)
                .ok_or(Error(2, "INVALID_ARGUMENTS")),
            Err(env::VarError::NotPresent) => Ok(self.model.clone()),
            Err(env::VarError::NotUnicode(_)) => Err(Error(2, "INVALID_ARGUMENTS")),
        }
    }
    pub(crate) fn activity_max(&self) -> u64 {
        self.activity_max_sec.unwrap_or(600.max(self.timeout_sec))
    }
    pub fn load() -> Result<Self> {
        let mut p: Self = serde_json::from_reader(store::read_regular(&path()?)?)
            .map_err(|_| Error(2, "INVALID_POLICY"))?;
        if p.schema != "t3-gemini-review-policy/1"
            || p.max_concurrent.is_some_and(|n| !(1..=16).contains(&n))
            || !(1..=3).contains(&p.max_round)
            || !(1..=9_007_199_254_740_991).contains(&p.timeout_sec)
            || [
                p.queue_timeout_sec,
                p.dispatch_timeout_sec,
                p.activity_extend_sec,
                p.total_hard_cap_sec,
            ]
            .into_iter()
            .any(|n| !(1..=86400).contains(&n))
            || p.activity_max_sec
                .is_some_and(|n| !(p.timeout_sec..=86400).contains(&n))
        {
            return Err(Error(2, "INVALID_POLICY"));
        }
        // Keep older, very large timeoutSec values round-trippable. The hard
        // cap still bounds actual wall time independently.
        if p.timeout_sec <= 86400 {
            p.activity_max_sec = Some(p.activity_max());
        }
        p.model = normalize_model(&p.model)
            .ok_or(Error(2, "INVALID_POLICY"))?
            .to_owned();
        Ok(p)
    }
    pub fn save(&self) -> Result<()> {
        store::atomic(&path()?, &serde_json::to_vec_pretty(self)?)
    }
}
