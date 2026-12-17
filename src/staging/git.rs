use crate::{Error, Result, relay::git, store};
use std::{io::Write, path::Path, process::Command};
fn fixed(dir: &Path) -> Command {
    let mut c = git(dir);
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap_or(dir))
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "diff.noprefix=false",
            "-c",
            "core.quotePath=false",
        ]);
    c
}
pub(super) fn generate(dir: &Path) -> Result<String> {
    let out = fixed(dir)
        .args([
            "diff",
            "--no-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--binary",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--",
            "before",
            "work",
        ])
        .output()?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(Error(2, "DIFF_FAILED"));
    }
    let raw = String::from_utf8(out.stdout).map_err(|_| Error(2, "INVALID_DIFF"))?;
    let mut patch = String::new();
    let mut header = false;
    for line in raw.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            header = true;
        }
        if line.starts_with("@@ ") {
            header = false;
        }
        if let Some(pair) = line.strip_prefix("diff --git ") {
            // No renames or deletions: the two Git-quoted relative names
            // must be identical, even when a name contains " b/work/".
            let quote = if pair.starts_with('"') { "\"" } else { "" };
            let old = pair
                .strip_prefix(quote)
                .and_then(|p| {
                    p.strip_prefix("a/before/")
                        .or_else(|| p.strip_prefix("a/work/"))
                })
                .ok_or(Error(2, "INVALID_DIFF"))?;
            let pair = old.trim_end_matches('\n');
            let sep = format!(" {quote}b/work/");
            let size = pair
                .len()
                .checked_sub(sep.len())
                .ok_or(Error(2, "INVALID_DIFF"))?
                / 2;
            let name = pair.get(..size).ok_or(Error(2, "INVALID_DIFF"))?;
            if pair[size..].strip_prefix(&sep) != Some(name) {
                return Err(Error(2, "INVALID_DIFF"));
            }
            patch.push_str(&format!("diff --git {quote}a/{name} {quote}b/{name}\n"));
        } else if header && line.starts_with("--- ") {
            patch.push_str(&line.replacen("a/before/", "a/", 1));
        } else if header && line.starts_with("+++ ") {
            patch.push_str(&line.replacen("b/work/", "b/", 1));
        } else {
            patch.push_str(line);
        }
    }
    Ok(patch)
}
pub(crate) fn apply(dir: &Path, patch: &str, check: bool, temp: &Path) -> Result<()> {
    let (tmp, mut file) = store::temporary(temp)?;
    file.write_all(patch.as_bytes())?;
    drop(file);
    let mut cmd = fixed(dir);
    cmd.args(["apply", "--whitespace=nowarn", "--verbose"]);
    if check {
        cmd.arg("--check");
    }
    let output = cmd.arg(tmp.0.canonicalize()?).output()?;
    if !output.status.success() || String::from_utf8_lossy(&output.stderr).contains("Skipped patch")
    {
        return Err(Error(
            2,
            if check {
                "APPLY_CHECK_FAILED"
            } else {
                "APPLY_FAILED"
            },
        ));
    }
    Ok(())
}
