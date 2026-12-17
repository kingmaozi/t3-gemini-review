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
            "invariants":strings,"test_cases":strings,"patch":{"type":"string"},"patchReceipt":{"type":"object"},"telemetry":{"type":"object"},"risks":strings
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
// Annotations (description, default) never constrain the input. Report paths,
// not argument values: edits and diagnostics may contain private source text.
pub fn valid(schema: &Value, value: &Value) -> bool {
    validate(schema, value, "$").is_ok()
}
pub fn validate(schema: &Value, value: &Value, path: &str) -> std::result::Result<(), String> {
    if let Some(options) = schema["oneOf"].as_array() {
        if options.iter().any(|s| valid(s, value)) {
            return Ok(());
        }
        return Err(format!("{path}: expected one of {options:?}"));
    }
    let kind = schema["type"].as_str().unwrap_or("unknown");
    let wrong = || format!("{path}: expected {kind}");
    match kind {
        "object" => {
            let obj = value.as_object().ok_or_else(wrong)?;
            let Some(props) = schema.get("properties") else {
                return Ok(());
            };
            for key in schema["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !obj.contains_key(key) {
                    return Err(format!("{path}.{key}: missing required field"));
                }
            }
            for (key, v) in obj {
                let Some(prop) = props.get(key) else {
                    return Err(format!(
                        "{path}.{}: unexpected field",
                        crate::sandbox::clip(key, 80)
                    ));
                };
                validate(prop, v, &format!("{path}.{key}"))?;
            }
        }
        "array" => {
            let items = value.as_array().ok_or_else(wrong)?;
            let min = schema["minItems"].as_u64().unwrap_or(0);
            let max = schema["maxItems"].as_u64().unwrap_or(MAX);
            if !(min..=max).contains(&(items.len() as u64)) {
                return Err(format!("{path}: expected {min}..={max} items"));
            }
            for (i, v) in items.iter().enumerate() {
                validate(&schema["items"], v, &format!("{path}[{i}]"))?;
            }
        }
        "integer" => {
            let min = schema["minimum"].as_u64().unwrap_or(0);
            let max = schema["maximum"].as_u64().unwrap_or(MAX);
            if !value.as_u64().is_some_and(|n| (min..=max).contains(&n)) {
                return Err(format!("{path}: expected integer in {min}..={max}"));
            }
        }
        "string" => {
            let s = value.as_str().ok_or_else(wrong)?;
            if let Some(opts) = schema["enum"].as_array()
                && !opts.contains(value)
            {
                return Err(format!("{path}: expected one of {}", schema["enum"]));
            }
            if let Some(max) = schema["maxLength"].as_u64()
                && s.chars().count() as u64 > max
            {
                return Err(format!("{path}: maximum length {max}"));
            }
            if let Some(min) = schema["minLength"].as_u64()
                && (s.chars().count() as u64) < min
            {
                return Err(format!("{path}: minimum length {min}"));
            }
            match schema["pattern"].as_str() {
                None => (),
                Some(ID) if store::validate_id(s).is_ok() => (),
                Some(LINE) if valid_lines(s) => (),
                Some(NONEMPTY) if !s.trim().is_empty() => (),
                _ => {
                    return Err(format!(
                        "{path}: invalid string, expected pattern {}",
                        schema["pattern"]
                    ));
                }
            }
        }
        "boolean" if value.is_boolean() => (),
        _ => return Err(wrong()),
    }
    Ok(())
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

pub fn read_file() -> Value {
    let fields = json!({"rel_path":text(),"start_line":positive(),"end_line":positive()});
    let mut props = fields.clone();
    props["task_id"] = id();
    props["requests"] =
        json!({"type":"array","minItems":1,"maxItems":12,"items":object(fields,&["rel_path"])});
    object(props, &["task_id"])
}

pub fn stage() -> Value {
    let mut path = text();
    path["description"] = json!("Path relative to repoRoot, within allowedPaths.");
    let item = object(
        json!({
            "op":{"type":"string","enum":["replace","create"],"description":"Edit kind: 'replace' needs path+old_text+new_text; 'create' needs path+content."},
            "path":path,
            "old_text":{"type":"string","description":"Exact unique substring to replace (required for op='replace', omit line-number prefixes)."},
            "new_text":{"type":"string","description":"Replacement text (required for op='replace')."},
            "content":{"type":"string","description":"Full file content (required for op='create')."}
        }),
        &["op", "path"],
    );
    object(
        json!({"task_id":id(),"edits":{"type":"array","minItems":1,"items":item}}),
        &["task_id", "edits"],
    )
}
