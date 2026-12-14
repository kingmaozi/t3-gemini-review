use super::schema;
use crate::{Error, Result, sandbox::check_target};
use serde_json::Value;
use std::path::Path;

const INVALID: Error = Error(2, "Invalid unified diff path");

pub(crate) fn validate_advice(task: &Value, args: &Value) -> Result<()> {
    if task["kind"] != "advise"
        || task["mode"] != args["mode"]
        || !schema::valid(&schema::advice(), args)
    {
        return Err(Error(2, "Invalid advice result schema or task mode"));
    }
    let patch = args["patch"].as_str().unwrap_or("");
    if args["mode"] == "plan" {
        return if patch.is_empty() {
            Ok(())
        } else {
            Err(Error(2, "Plan cannot contain a patch"))
        };
    }
    let mut allowed = Vec::new();
    if let Some(paths) = task.get("allowedPaths") {
        for path in paths.as_array().ok_or(INVALID)? {
            let raw = path.as_str().ok_or(INVALID)?;
            let rel = raw.strip_suffix('/').unwrap_or(raw);
            check_target(rel)?;
            allowed.push(Path::new(rel));
        }
    }
    validate_patch(patch, &allowed)
}

// Check every source and destination, including extended Git headers. Reject
// quoted/ambiguous syntax instead of guessing how git apply would unescape it.
fn validate_patch(patch: &str, allowed: &[&Path]) -> Result<()> {
    let mut found = false;
    let mut target = |raw: &str, prefix: &str| -> Result<()> {
        if raw == "/dev/null" && !prefix.is_empty() {
            return Ok(());
        }
        let rel = raw.strip_prefix(prefix).ok_or(INVALID)?;
        // Git can strip a trailing timestamp. Never check a different filename
        // from the one it applies, even for rename/copy or diff --git headers.
        if rel.starts_with('"') || rel.contains(char::is_whitespace) {
            return Err(INVALID);
        }
        check_target(rel)?;
        if !allowed.is_empty() && !allowed.iter().any(|p| Path::new(rel).starts_with(p)) {
            return Err(Error(2, "Patch outside allowedPaths"));
        }
        found |= !prefix.is_empty();
        Ok(())
    };
    for line in patch.lines() {
        if let Some(pair) = line.strip_prefix("diff --git ") {
            let (old, new) = if let Some((old, _)) = pair.split_once(" b/") {
                (old, &pair[old.len() + 1..])
            } else {
                (pair.strip_suffix(" /dev/null").ok_or(INVALID)?, "/dev/null")
            };
            if new.contains(" b/") || new.contains(" /dev/null") {
                return Err(INVALID);
            }
            target(old, "a/")?;
            target(new, "b/")?;
        } else if let Some(old) = line.strip_prefix("--- ") {
            target(old, "a/")?;
        } else if let Some(new) = line.strip_prefix("+++ ") {
            target(new, "b/")?;
        } else if let Some(rel) = [
            "rename from ",
            "rename to ",
            "copy from ",
            "copy to ",
            "rename old ",
            "rename new ",
        ]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        {
            target(rel, "")?;
        } else if ["diff ", "---\t", "+++\t"]
            .iter()
            .any(|p| line.starts_with(p))
        {
            return Err(INVALID);
        }
    }
    if !found {
        return Err(INVALID);
    }
    Ok(())
}
