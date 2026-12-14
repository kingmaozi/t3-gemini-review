use crate::{Error, Result, store};
use serde_json::{Value, json};

pub const ID: &str = "^[a-zA-Z0-9_-]{8,64}$";
const LINE: &str = "^[1-9][0-9]*(?:-[1-9][0-9]*)?$";
const NONEMPTY: &str = r"\S";
const MAX: u64 = 9_007_199_254_740_991;
pub fn text() -> Value {
    json!({"type":"string","pattern":NONEMPTY})
}
pub fn id() -> Value {
    json!({"type":"string","pattern":ID})
}
pub fn positive() -> Value {
    json!({"type":"integer","minimum":1})
}
pub fn object(props: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":props,"required":required,"additionalProperties":false})
}
pub fn submission() -> Value {
    let line = json!({"oneOf":[positive(),{"type":"string","pattern":LINE}]});
    let block = object(
        json!({"file":text(),"line":line,"title":text(),"trigger":text(),"expected":text(),"actual":text(),"impact":text(),
        "evidence_type":{"type":"string","enum":["measured","static_trace"]}}),
        &[
            "file",
            "title",
            "trigger",
            "expected",
            "actual",
            "impact",
            "evidence_type",
        ],
    );
    let note = object(
        json!({"title":text(),"detail":text(),"file":text(),"line":line,"upgrade_condition":text()}),
        &["title", "detail"],
    );
    object(
        json!({"task_id":id(),"verdict":{"type":"string","enum":["PASS","BLOCK"]},"summary":text(),
        "blocks":{"type":"array","items":block},"notes":{"type":"array","items":note},
        "unchecked_scope":{"oneOf":[{"type":"string"},{"type":"array","items":text()}]}}),
        &["task_id", "verdict", "summary", "blocks", "notes"],
    )
}
pub fn advice() -> Value {
    let strings = json!({"type":"array","items":{"type":"string"}});
    let step = object(
        json!({
            "file":text(),"action":{"type":"string","enum":["create","modify","delete"]},
            "symbols":strings,"rationale":text(),"key_snippet":{"type":"string"}
        }),
        &["file", "action", "rationale"],
    );
    object(
        json!({
            "task_id":id(),"mode":{"type":"string","enum":["plan","patch"]},"summary":text(),
            "plan":{"type":"array","items":step,"minItems":1},
            "invariants":strings,"test_cases":strings,"patch":{"type":"string"},"risks":strings
        }),
        &[
            "task_id",
            "mode",
            "summary",
            "plan",
            "invariants",
            "test_cases",
        ],
    )
}

fn valid_lines(s: &str) -> bool {
    let parse = |v: &str| {
        v.parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && *n <= MAX && !v.starts_with(['0', '+']))
    };
    let (first, last) = s.split_once('-').unwrap_or((s, s));
    matches!((parse(first),parse(last)),(Some(a),Some(b)) if a<=b)
}
// Only the keywords advertised by this registry are supported.
pub fn valid(schema: &Value, value: &Value) -> bool {
    if let Some(options) = schema["oneOf"].as_array() {
        return options.iter().any(|s| valid(s, value));
    }
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|obj| {
            schema["required"].as_array().is_some_and(|keys| {
                keys.iter()
                    .all(|key| key.as_str().is_some_and(|k| obj.contains_key(k)))
            }) && obj
                .iter()
                .all(|(key, v)| valid(&schema["properties"][key], v))
        }),
        Some("array") => value.as_array().is_some_and(|a| {
            a.len() as u64 >= schema["minItems"].as_u64().unwrap_or(0)
                && a.iter().all(|v| valid(&schema["items"], v))
        }),
        Some("boolean") => value.is_boolean(),
        Some("integer") => value
            .as_u64()
            .is_some_and(|n| n >= 1 && n <= schema["maximum"].as_u64().unwrap_or(MAX)),
        Some("string") => value.as_str().is_some_and(|s| {
            schema["enum"]
                .as_array()
                .is_none_or(|opts| opts.contains(value))
                && schema["maxLength"]
                    .as_u64()
                    .is_none_or(|m| s.chars().count() <= m as usize)
                && match schema["pattern"].as_str() {
                    None => true,
                    Some(ID) => store::validate_id(s).is_ok(),
                    Some(LINE) => valid_lines(s),
                    Some(NONEMPTY) => !s.trim().is_empty(),
                    _ => false,
                }
        }),
        _ => false,
    }
}
pub fn validate_result(payload: &Value) -> Result<()> {
    if !valid(&submission(), payload)
        || (payload["verdict"] == "PASS") != payload["blocks"].as_array().is_some_and(Vec::is_empty)
    {
        return Err(Error(
            2,
            "Invalid review result schema or verdict/block count",
        ));
    }
    Ok(())
}
