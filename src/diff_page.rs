//! Cursors are byte offsets into the frozen diff (or the selected file).
use crate::{Error, Result};
use serde_json::{Value, json};

fn path(raw: &str) -> String {
    let raw = raw.split('\t').next().unwrap_or(raw);
    let Some(quoted) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return raw.to_owned();
    };
    let mut out = Vec::new();
    let mut bytes = quoted.bytes();
    while let Some(c) = bytes.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        match bytes.next() {
            Some(d @ b'0'..=b'3') => {
                let (Some(e @ b'0'..=b'7'), Some(f @ b'0'..=b'7')) = (bytes.next(), bytes.next())
                else {
                    return raw.to_owned();
                };
                out.push((d - b'0') * 64 + (e - b'0') * 8 + (f - b'0'));
            }
            Some(b't') => out.push(b'\t'),
            Some(b'n') => out.push(b'\n'),
            Some(b'r') => out.push(b'\r'),
            Some(d) => out.push(d),
            None => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hunk_counts(line: &str) -> Option<(usize, usize)> {
    fn count(range: &str) -> Option<usize> {
        let (start, len) = range.split_once(',').unwrap_or((range, "1"));
        start.parse::<usize>().ok()?;
        len.parse().ok()
    }
    let (ranges, _) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    Some((count(old)?, count(new)?))
}

// Consume one file (or a leading preamble), keeping offsets in the original bytes.
fn index_next(input: &str, start: usize, bounds: &mut Vec<usize>) -> (usize, Option<Value>) {
    let mut waiting_for_pair = input.starts_with("diff --git ");
    let mut is_file = waiting_for_pair;
    let mut name = String::new();
    let mut status = "modified";
    let (mut added, mut removed, mut hunks) = (0, 0, 0);
    let (mut old_rem, mut new_rem) = (0usize, 0usize);
    let mut body = false;
    let mut offset = 0;
    let mut lines = input.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let l = line.trim_end_matches(['\r', '\n']);
        if old_rem > 0 || new_rem > 0 {
            // A deletion and addition can spell a complete ---/+++ header.
            match l.as_bytes().first() {
                Some(b' ') => {
                    old_rem = old_rem.saturating_sub(1);
                    new_rem = new_rem.saturating_sub(1);
                }
                Some(b'-') => {
                    old_rem = old_rem.saturating_sub(1);
                    removed += 1;
                }
                Some(b'+') => {
                    new_rem = new_rem.saturating_sub(1);
                    added += 1;
                }
                _ => {} // Includes "\ No newline at end of file".
            }
        } else if let Some(pair) = l.strip_prefix("diff --git ") {
            if offset != 0 {
                break;
            }
            if let Some((_, p)) = pair.split_once(" b/") {
                name = p.to_owned();
            } else if let Some((_, p)) = pair.split_once(" \"b/") {
                name = path(&format!("\"b/{p}")).chars().skip(2).collect();
            }
        } else if let Some(old) = l.strip_prefix("--- ")
            && let Some(next) = lines.peek().and_then(|s| s.strip_prefix("+++ "))
        {
            if offset != 0 && !waiting_for_pair {
                break;
            }
            let new = path(next.trim_end_matches(['\r', '\n']));
            let old = path(old);
            let file = match (old.as_str(), new.as_str()) {
                (_, "/dev/null") => {
                    status = "deleted";
                    old
                }
                ("/dev/null", _) => {
                    status = "added";
                    new
                }
                _ => new,
            };
            name = file
                .strip_prefix("a/")
                .or_else(|| file.strip_prefix("b/"))
                .unwrap_or(&file)
                .to_owned();
            is_file = true;
            waiting_for_pair = false;
            body = true;
            // The next line is the second half of this header.
            offset += lines.next().map_or(0, str::len);
        } else if is_file && let Some(counts) = hunk_counts(l) {
            if hunks > 0 {
                bounds.push(start + offset);
            }
            hunks += 1;
            (old_rem, new_rem) = counts;
            waiting_for_pair = false;
            body = true;
        } else if body {
            // t3-gate also emits added files without an @@ range.
            added += usize::from(hunks == 0 && status == "added" && l.starts_with('+'));
        } else if l.starts_with("new file mode ") {
            status = "added";
        } else if l.starts_with("deleted file mode ") {
            status = "deleted";
        } else if let Some(to) = l.strip_prefix("rename to ") {
            status = "renamed";
            name = path(to);
        } else if l.is_empty() || l.starts_with("Binary files ") || l == "GIT binary patch" {
            waiting_for_pair = false;
        }
        offset += line.len();
    }
    let file = is_file.then(|| json!({"path":name,"status":status,"addedLines":added,"removedLines":removed,"bytes":offset,"hunks":hunks}));
    (offset, file)
}

pub(crate) fn page(data: &mut Value, diff: &str, args: &Value) -> Result<()> {
    let selected = args["diff_file"].as_str();
    let mut files = Vec::new();
    let mut bounds = Vec::new();
    let mut filtered = selected.map(|_| String::new());
    let mut offset = 0;
    while offset < diff.len() {
        // Selected cursors refer to the concatenated matching sections.
        let start = filtered.as_ref().map_or(offset, String::len);
        let previous = bounds.len();
        bounds.push(start);
        let (len, file) = index_next(&diff[offset..], start, &mut bounds);
        let chunk = &diff[offset..offset + len];
        offset += len;
        if let (Some(name), Some(view)) = (selected, &mut filtered) {
            if file.as_ref().is_some_and(|f| f["path"] == name) {
                view.push_str(chunk);
            } else {
                bounds.truncate(previous);
            }
        }
        files.extend(file);
    }
    if filtered.as_ref().is_some_and(String::is_empty) {
        return Err(Error(2, "UNKNOWN_DIFF_FILE"));
    }
    let view = filtered.as_deref().unwrap_or(diff);
    bounds.push(view.len());
    let cursor = args["diff_cursor"].as_u64().unwrap_or(0) as usize;
    let limit = args["diff_limit_bytes"].as_u64().unwrap_or(65536) as usize;
    if !view.is_char_boundary(cursor) {
        return Err(Error(2, "INVALID_CURSOR"));
    }
    let end = if files.is_empty() {
        let end = view.floor_char_boundary((cursor + limit).min(view.len()));
        if end == cursor && end < view.len() {
            view.ceil_char_boundary(cursor + 1)
        } else {
            end
        }
    } else {
        if bounds.binary_search(&cursor).is_err() {
            return Err(Error(2, "INVALID_CURSOR"));
        }
        let mut end = cursor;
        for &b in &bounds {
            if b <= cursor {
                continue;
            }
            if b - cursor > limit && end > cursor {
                break;
            }
            end = b;
        }
        end
    };
    let more = end < view.len();
    data["filesIndex"] = json!(files);
    data["diff"] = json!(&view[cursor..end]);
    data["diffTruncated"] = json!(more);
    data["hasMore"] = json!(more);
    data["nextCursor"] = json!(more.then_some(end));
    if more {
        data["hint"] =
            json!("Continue review_get_brief with diff_cursor=nextCursor and the same diff_file.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(diff: &str, args: Value) -> Result<Value> {
        let mut data = json!({});
        page(&mut data, diff, &args)?;
        Ok(data)
    }

    #[test]
    fn mixed_files_have_independent_index_filters_and_pages() -> Result<()> {
        let tracked =
            "diff --git a/x b/x\nindex 123..456 100644\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let first = "--- /dev/null\n+++ b/one.rs\n@@ -0,0 +1,2 @@\n+文\n+two\n";
        let last = "--- /dev/null\n+++ b/two.rs\n@@ -0,0 +1 @@\n+last\n";
        let diff = format!("{tracked}{first}{last}");
        let index = json!([
            {"path":"x","status":"modified","addedLines":1,"removedLines":1,"bytes":tracked.len(),"hunks":1},
            {"path":"one.rs","status":"added","addedLines":2,"removedLines":0,"bytes":first.len(),"hunks":1},
            {"path":"two.rs","status":"added","addedLines":1,"removedLines":0,"bytes":last.len(),"hunks":1}
        ]);
        let mut cursor = 0;
        for (name, chunk) in [("x", tracked), ("one.rs", first), ("two.rs", last)] {
            let data = read(
                &diff,
                json!({"diff_cursor":cursor,"diff_limit_bytes":chunk.len()}),
            )?;
            assert_eq!(data["filesIndex"], index);
            assert_eq!(data["diff"], chunk);
            cursor += chunk.len();
            assert_eq!(
                data["nextCursor"],
                json!((cursor < diff.len()).then_some(cursor))
            );
            assert_eq!(read(&diff, json!({"diff_file":name}))?["diff"], chunk);
        }
        Ok(())
    }

    #[test]
    fn pure_unified_files_are_separate() -> Result<()> {
        let first = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let last = "--- a/y\n+++ b/y\n@@ -2,2 +2,1 @@\n same\n-removed\n";
        let data = read(&format!("{first}{last}"), json!({}))?;
        assert_eq!(
            data["filesIndex"],
            json!([
                {"path":"x","status":"modified","addedLines":1,"removedLines":1,"bytes":first.len(),"hunks":1},
                {"path":"y","status":"modified","addedLines":0,"removedLines":1,"bytes":last.len(),"hunks":1}
            ])
        );
        Ok(())
    }

    #[test]
    fn hunk_content_cannot_start_a_file() -> Result<()> {
        let real = "--- a/real\n+++ b/real\n@@ -1 +1 @@ title\n--- old heading\n+++ new heading\n@@ -5,2 +5,2 @@\n same\n\\ No newline at end of file\n--- /dev/null\n+++ b/fake.rs\n";
        let gone = "--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-last";
        let data = read(&format!("{real}{gone}"), json!({}))?;
        assert_eq!(
            data["filesIndex"],
            json!([
                {"path":"real","status":"modified","addedLines":2,"removedLines":2,"bytes":real.len(),"hunks":2},
                {"path":"gone","status":"deleted","addedLines":0,"removedLines":1,"bytes":gone.len(),"hunks":1}
            ])
        );
        Ok(())
    }

    #[test]
    fn unpaired_preamble_does_not_create_a_file_or_open_a_hunk() -> Result<()> {
        let rename = "diff --git a/old b/new\nsimilarity index 80%\nrename from old\nrename to new\n--- a/old\n+++ b/new\n@@ -1 +1 @@\n-old\n+new\n";
        let diff = format!("--- notes\n@@ -1 +1 @@\n{rename}");
        let data = read(&diff, json!({"diff_file":"new"}))?;
        assert_eq!(data["diff"], rename);
        assert_eq!(
            data["filesIndex"],
            json!([
                {"path":"new","status":"renamed","addedLines":1,"removedLines":1,"bytes":rename.len(),"hunks":1}
            ])
        );
        Ok(())
    }

    #[test]
    fn gate_untracked_sections_without_hunk_headers() -> Result<()> {
        let first = "--- /dev/null\n+++ b/one\n+text\n+++ b/content\n\n";
        let last = "--- /dev/null\n+++ b/two\n+two\n";
        let data = read(&format!("\n{first}{last}"), json!({"diff_file":"one"}))?;
        assert_eq!(data["diff"], first);
        assert_eq!(
            data["filesIndex"],
            json!([
                {"path":"one","status":"added","addedLines":2,"removedLines":0,"bytes":first.len(),"hunks":0},
                {"path":"two","status":"added","addedLines":1,"removedLines":0,"bytes":last.len(),"hunks":0}
            ])
        );
        Ok(())
    }
}
