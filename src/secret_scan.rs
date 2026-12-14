use crate::{Error, Result};
use regex::Regex;
use std::collections::HashSet;

fn key_pattern() -> Result<Regex> {
    Regex::new(concat!(
        r"-----BEGIN (?:.* )?PRIVATE KEY-----|AKIA[0-9A-Z]{16}|",
        r"gh[pousr]_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{20,}|AIza[0-9A-Za-z_-]{35}"
    ))
    .map_err(|_| Error(11, "SCAN_UNAVAILABLE"))
}

pub fn scan_brief(brief: &str) -> Result<()> {
    if key_pattern()?.is_match(brief) {
        return Err(Error(11, "SENSITIVE_BRIEF"));
    }
    Ok(())
}

pub fn scan(diff: &str, files: &[String]) -> Result<Vec<String>> {
    let sensitive = Error(11, "SENSITIVE_DIFF");
    let keys = key_pattern()?;
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    let mut add = |p: &str| -> Result<()> {
        let path = p.trim_matches('"');
        if path
            .split(['/', '\\'])
            .any(|c| c.to_ascii_lowercase().starts_with(".env"))
            || keys.is_match(path)
        {
            return Err(Error(11, "SENSITIVE_DIFF"));
        }
        if path != "/dev/null" && seen.insert(path.to_owned()) {
            paths.push(path.to_owned())
        }
        Ok(())
    };
    for f in files {
        add(f)?
    }
    for line in diff.lines() {
        if line.starts_with('+') && keys.is_match(line) {
            return Err(sensitive);
        }
        if let Some(pair) = line.strip_prefix("diff --git ") {
            if let Some((a, b)) = pair.split_once(" b/").or_else(|| pair.split_once(" \"b/")) {
                let a = a.trim_matches('"');
                add(a.strip_prefix("a/").unwrap_or(a))?;
                add(b)?;
            } else {
                add(pair)?
            }
        } else if let Some(rest) = [
            "+++ ",
            "--- ",
            "rename from ",
            "rename to ",
            "copy from ",
            "copy to ",
        ]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim_matches('"');
            add(path
                .strip_prefix("a/")
                .or_else(|| path.strip_prefix("b/"))
                .unwrap_or(path))?;
        }
    }
    Ok(paths)
}
