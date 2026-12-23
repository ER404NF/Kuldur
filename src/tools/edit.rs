//! Text matching for `edit_file`. Small local models rarely copy text back
//! perfectly, so line endings, trailing spaces and the line numbers shown by
//! `read_file` are forgiven. Anything else fails and shows the closest text.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct Edit {
    pub old: String,
    pub new: String,
    pub all: bool,
}

/// Read the edits from tool arguments: `old`/`new` for one, `edits` for several.
pub fn parse(args: &Value) -> Result<Vec<Edit>, String> {
    let flag = |v: &Value| match v.get("all") {
        Some(Value::Bool(all)) => *all,
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        _ => false,
    };
    let one = |v: &Value, at: &str| -> Result<Edit, String> {
        let text = |key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("missing or invalid required argument '{key}'{at}"))
        };
        Ok(Edit {
            old: text("old")?,
            new: text("new")?,
            all: flag(v) || flag(args),
        })
    };
    // Some models send nested arguments as JSON text.
    let decoded;
    let list = match args.get("edits") {
        Some(Value::String(text)) => {
            decoded = serde_json::from_str::<Value>(text)
                .map_err(|_| "`edits` must be a list of {old, new}".to_string())?;
            Some(&decoded)
        }
        other => other,
    };
    match list {
        None | Some(Value::Null) => Ok(vec![one(args, "")?]),
        Some(Value::Array(items)) if items.is_empty() => Ok(vec![one(args, "")?]),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| one(item, &format!(" in edit {}", i + 1)))
            .collect(),
        Some(item @ Value::Object(_)) => Ok(vec![one(item, " in edits")?]),
        Some(_) => Err("`edits` must be a list of {old, new}".into()),
    }
}

/// Apply every edit in order, or none. Returns the new text and how many places
/// changed. `reveal` allows errors to quote the file.
pub fn apply(text: &str, edits: &[Edit], reveal: bool) -> Result<(String, usize), String> {
    let mut current = text.to_string();
    let mut places = 0;
    for (index, edit) in edits.iter().enumerate() {
        let (next, count) = apply_one(&current, edit, reveal).map_err(|error| {
            if edits.len() > 1 {
                format!("edit {} of {}: {error}. No edit was saved", index + 1, edits.len())
            } else {
                error
            }
        })?;
        current = next;
        places += count;
    }
    Ok((current, places))
}

fn apply_one(text: &str, edit: &Edit, reveal: bool) -> Result<(String, usize), String> {
    if edit.old.is_empty() {
        return Err("`old` must be non-empty".into());
    }
    let (flat, offsets) = flatten(text);
    let old = edit.old.replace("\r\n", "\n");
    let new = edit.new.replace("\r\n", "\n");
    if old == new {
        return Err("`old` and `new` are the same, so nothing would change".into());
    }
    let mut new = new;
    let mut found: Vec<(usize, usize)> = flat
        .match_indices(&old)
        .map(|(at, part)| (at, at + part.len()))
        .collect();
    if found.is_empty() {
        found = match_lines(&flat, &old);
    }
    if found.is_empty()
        && let Some(plain) = strip_line_numbers(&old)
    {
        found = match_lines(&flat, &plain);
        if let Some(plain) = strip_line_numbers(&new) {
            new = plain;
        }
    }
    if found.is_empty() {
        let hint = if reveal { closest(&flat, &old) } else { None };
        return Err(format!(
            "`old` text not found; {}",
            hint.unwrap_or_else(|| "read the file again and copy it exactly".into())
        ));
    }
    if found.len() > 1 && !edit.all {
        let lines: Vec<String> = found
            .iter()
            .take(8)
            .map(|(at, _)| (flat[..*at].matches('\n').count() + 1).to_string())
            .collect();
        return Err(format!(
            "`old` matches {} places (lines {}); include more surrounding lines to make it unique, or set all=true to change every one",
            found.len(),
            lines.join(", ")
        ));
    }
    let crlf = text.matches("\r\n").count();
    if crlf * 2 > text.matches('\n').count() {
        new = new.replace('\n', "\r\n");
    }
    let mut out = String::with_capacity(text.len() + new.len());
    let mut from = 0;
    for (start, end) in &found {
        out.push_str(&text[from..offsets[*start]]);
        out.push_str(&new);
        from = offsets[*end];
    }
    out.push_str(&text[from..]);
    Ok((out, found.len()))
}

/// The text with plain `\n` line endings, and for each byte of it the position
/// in the original, so untouched lines keep the endings they had.
fn flatten(text: &str) -> (String, Vec<usize>) {
    let mut flat = Vec::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len() + 1);
    let bytes = text.as_bytes();
    for (at, byte) in bytes.iter().enumerate() {
        if *byte == b'\r' && bytes.get(at + 1) == Some(&b'\n') {
            continue;
        }
        // A `\n` after a dropped `\r` starts at the `\r`.
        let start = if *byte == b'\n' && at > 0 && bytes[at - 1] == b'\r' {
            at - 1
        } else {
            at
        };
        flat.push(*byte);
        offsets.push(start);
    }
    offsets.push(text.len());
    let flat = String::from_utf8(flat).expect("dropping \\r keeps UTF-8 valid");
    (flat, offsets)
}

/// Whole-line matches that ignore spaces at the end of lines.
fn match_lines(flat: &str, old: &str) -> Vec<(usize, usize)> {
    let with_newline = old.ends_with('\n');
    let wanted: Vec<&str> = old
        .strip_suffix('\n')
        .unwrap_or(old)
        .split('\n')
        .map(str::trim_end)
        .collect();
    if wanted.iter().all(|line| line.is_empty()) {
        return Vec::new();
    }
    let mut starts = vec![0];
    starts.extend(flat.match_indices('\n').map(|(at, _)| at + 1));
    let lines: Vec<&str> = flat.split('\n').collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at + wanted.len() <= lines.len() {
        if wanted
            .iter()
            .zip(&lines[at..])
            .all(|(want, line)| *want == line.trim_end())
        {
            let last = at + wanted.len() - 1;
            let end = starts[last] + lines[last].len();
            let end = if with_newline { (end + 1).min(flat.len()) } else { end };
            found.push((starts[at], end));
            at += wanted.len();
        } else {
            at += 1;
        }
    }
    found
}

/// Undo the "12: " prefixes `read_file` shows, when every line has one.
fn strip_line_numbers(text: &str) -> Option<String> {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+: ?").unwrap());
    let body = text.strip_suffix('\n').unwrap_or(text);
    let lines: Option<Vec<&str>> = body
        .split('\n')
        .map(|line| PREFIX.find(line).map(|m| &line[m.end()..]))
        .collect();
    let mut plain = lines?.join("\n");
    if text.ends_with('\n') {
        plain.push('\n');
    }
    Some(plain)
}

/// How alike two lines are, 0 to 1, from their common start and end.
fn likeness(a: &str, b: &str) -> f64 {
    let (a, b) = (a.trim(), b.trim());
    if a == b {
        return 1.0;
    }
    let longest = a.chars().count().max(b.chars().count());
    let shortest = a.chars().count().min(b.chars().count());
    let start = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let end = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take(shortest - start)
        .take_while(|(x, y)| x == y)
        .count();
    (start + end) as f64 / longest as f64
}

fn closest(flat: &str, old: &str) -> Option<String> {
    let wanted: Vec<&str> = old.trim_matches('\n').lines().take(30).collect();
    let lines: Vec<&str> = flat.lines().collect();
    if wanted.is_empty() || lines.is_empty() {
        return None;
    }
    let size = wanted.len().min(lines.len());
    let (score, at) = lines
        .windows(size)
        .map(|window| {
            wanted
                .iter()
                .zip(window)
                .map(|(a, b)| likeness(a, b))
                .sum::<f64>()
                / wanted.len() as f64
        })
        .enumerate()
        .map(|(at, score)| (score, at))
        .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)))?;
    if score < 0.45 {
        return None;
    }
    let shown: Vec<String> = lines[at..at + size]
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let line: String = line.chars().take(300).collect();
            format!("{}: {line}", at + i + 1)
        })
        .collect();
    Some(format!(
        "the closest text is below. Copy it exactly, without the line numbers:\n{}",
        shown.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old: old.into(),
            new: new.into(),
            all: false,
        }
    }

    #[test]
    fn line_endings_and_trailing_spaces_are_forgiven() {
        let text = "def a():  \r\n    return 1\r\n\r\nx = 2\r\n";
        let (out, count) =
            apply(text, &[edit("def a():\n    return 1", "def a():\n    return 3")], true).unwrap();
        assert_eq!(count, 1);
        assert_eq!(out, "def a():\r\n    return 3\r\n\r\nx = 2\r\n");
        // Lines that were not touched keep their own endings.
        let mixed = "a\nb\r\nc\n";
        assert_eq!(apply(mixed, &[edit("c", "d\ne")], true).unwrap().0, "a\nb\r\nd\ne\n");
        // Removing a line takes its whole ending with it.
        assert_eq!(apply("a\r\nb\r\nc\r\n", &[edit("b\n", "")], true).unwrap().0, "a\r\nc\r\n");
        assert_eq!(apply("a \nb\n", &[edit("a\nb\n", "c\n")], true).unwrap().0, "c\n");
        assert_eq!(apply("é \nb", &[edit("é\nb\n", "ü\n")], true).unwrap().0, "ü\n");
    }

    #[test]
    fn copied_line_numbers_are_removed() {
        let text = "a = 1  \nb = 2\n";
        let (out, _) = apply(text, &[edit("1: a = 1\n2: b = 2", "1: a = 5\n2: b = 2")], true).unwrap();
        assert_eq!(out, "a = 5\nb = 2\n");
    }

    #[test]
    fn ambiguity_replace_all_and_atomic_batches() {
        let text = "x\ny\nx\n";
        let error = apply(text, &[edit("x", "z")], true).unwrap_err();
        assert!(error.contains("matches 2 places (lines 1, 3)"), "{error}");
        let all = Edit { all: true, ..edit("x", "z") };
        assert_eq!(apply(text, &[all], true).unwrap(), ("z\ny\nz\n".into(), 2));
        let (out, count) = apply(text, &[edit("y", "q"), edit("q\nx", "end")], true).unwrap();
        assert_eq!((out.as_str(), count), ("x\nend\n", 2));
        let error = apply(text, &[edit("y", "q"), edit("missing", "z")], true).unwrap_err();
        assert!(error.contains("edit 2 of 2") && error.contains("No edit was saved"));
    }

    #[test]
    fn errors_show_the_closest_text_only_when_allowed() {
        let text = "def total(items):\n    return sum(items)\n";
        let wrong = [edit("    return sum(item)", "    return 0")];
        let error = apply(text, &wrong, true).unwrap_err();
        assert!(error.contains("not found") && error.contains("2:     return sum(items)"), "{error}");
        let error = apply(text, &wrong, false).unwrap_err();
        assert!(!error.contains("sum(items)"));
        let error = apply(text, &[edit("zzzz qqqq", "a")], true).unwrap_err();
        assert!(error.contains("read the file again"));
    }

    #[test]
    fn arguments_accept_the_shapes_models_send() {
        let two = json!([{"old":"a","new":"b"},{"old":"c","new":"d","all":true}]);
        let parsed = parse(&json!({"edits": two})).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(!parsed[0].all && parsed[1].all);
        assert_eq!(parse(&json!({"edits": two.to_string()})).unwrap(), parsed);
        assert_eq!(parse(&json!({"old":"a","new":"b"})).unwrap(), vec![edit("a", "b")]);
        assert!(parse(&json!({"old":"a"})).unwrap_err().contains("'new'"));
        assert!(parse(&json!({"edits":[{"old":"a"}]})).unwrap_err().contains("edit 1"));
        assert!(parse(&json!({"edits":5})).is_err());
    }
}
