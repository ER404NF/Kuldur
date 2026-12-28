use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use super::{ToolOutcome, edit, schema, string_arg};
use crate::{
    events::{EmitFn, Event},
    permissions::{FileOp, FolderRule, TurnState, contains_path},
    sandbox::{Action, ConfirmFn, Sandbox},
};

/// Tools of this module that `run` handles. The older single-path tools are
/// authorized in the dispatcher.
pub const TOOLS: &[&str] = &["create_folder", "move_file", "copy_file"];

/// Below the agent loop's 6000-character cut, so a long file ends with the hint
/// that says where to continue instead of just stopping.
const MAX_READ_CHARS: usize = 5_600;
const MAX_COPY_FILES: usize = 5_000;
const MAX_LIST_ENTRIES: usize = 200;

/// A single-hunk diff: the changed lines with a little context around them.
fn unified_diff(path: &str, old: &str, new: &str) -> String {
    const CONTEXT: usize = 3;
    if old == new {
        return String::new();
    }
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let shortest = a.len().min(b.len());
    let same_end = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(shortest - same)
        .take_while(|(x, y)| x == y)
        .count();
    let from = same.saturating_sub(CONTEXT);
    let after = same_end.min(CONTEXT);
    let (a_end, b_end) = (a.len() - same_end, b.len() - same_end);
    let mut out = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
        from + 1,
        a_end + after - from,
        from + 1,
        b_end + after - from
    );
    let mut add = |mark: char, lines: &[&str]| {
        for line in lines {
            out.push(mark);
            out.push_str(line);
            out.push('\n');
        }
    };
    add(' ', &a[from..same]);
    add('-', &a[same..a_end]);
    add('+', &b[same..b_end]);
    add(' ', &a[a_end..a_end + after]);
    out
}

pub fn read_file(path: &Path, start_line: usize, max_lines: usize) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("not a file: {}", path.display()));
    }
    let text = fs::read_to_string(path).map_err(|e| crate::access::explain(&e))?;
    let lines: Vec<_> = text.lines().collect();
    let start = start_line.max(1);
    let mut out = String::new();
    let mut next = start;
    for line in lines.iter().skip(start - 1).take(max_lines) {
        let mut shown = format!("{next}: {line}");
        if shown.len() > MAX_READ_CHARS {
            shown = shown.chars().take(MAX_READ_CHARS / 4).collect();
            shown.push_str(" ... [line cut]");
        }
        if !out.is_empty() {
            if out.len() + shown.len() > MAX_READ_CHARS {
                break;
            }
            out.push('\n');
        }
        out.push_str(&shown);
        next += 1;
    }
    if next <= lines.len() {
        out.push_str(&format!(
            "\n... [{} lines total; use start_line={next} for more]",
            lines.len()
        ));
    }
    Ok(if !out.is_empty() {
        out
    } else if lines.is_empty() {
        "(empty file)".into()
    } else {
        format!("(nothing at line {start}; the file has {} lines)", lines.len())
    })
}

pub fn write_file(
    path: &Path,
    display: &str,
    content: &str,
    emit: Option<&mut EmitFn<'_>>,
) -> Result<String, String> {
    if path.is_dir() {
        return Err(format!("is a directory: {display}"));
    }
    let old = if path.exists() {
        fs::read_to_string(path).map_err(|e| crate::access::explain(&e))?
    } else {
        String::new()
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| crate::access::explain(&e))?;
    }
    fs::write(path, content).map_err(|e| crate::access::explain(&e))?;
    if let Some(emit) = emit {
        emit(Event::CodeEdit {
            path: display.into(),
            diff: unified_diff(display, &old, content),
        });
    }
    Ok(format!(
        "wrote {} chars to {display}",
        content.chars().count()
    ))
}

/// `reveal` allows errors to quote the file (the owner allows reading it).
pub fn edit_file(
    path: &Path,
    display: &str,
    edits: &[edit::Edit],
    reveal: bool,
    emit: Option<&mut EmitFn<'_>>,
) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("not a file: {display}"));
    }
    let text = fs::read_to_string(path).map_err(|e| crate::access::explain(&e))?;
    let (updated, places) = edit::apply(&text, edits, reveal)?;
    fs::write(path, &updated).map_err(|e| crate::access::explain(&e))?;
    if let Some(emit) = emit {
        emit(Event::CodeEdit {
            path: display.into(),
            diff: unified_diff(display, &text, &updated),
        });
    }
    Ok(if places == 1 {
        format!("edited {display}")
    } else {
        format!("edited {display} ({places} places)")
    })
}

pub fn list_dir(path: &Path) -> Result<String, String> {
    if !path.is_dir() {
        return Err(format!("not a directory: {}", path.display()));
    }
    let mut entries = fs::read_dir(path)
        .map_err(|e| crate::access::explain(&e))?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    entries.sort_by_key(|e| {
        (
            !e.path().is_dir(),
            e.file_name().to_string_lossy().to_ascii_lowercase(),
        )
    });
    let mut lines = entries
        .iter()
        .take(MAX_LIST_ENTRIES)
        .map(|entry| {
            if entry.path().is_dir() {
                format!("{}/", entry.file_name().to_string_lossy())
            } else {
                format!(
                    "{}  ({} bytes)",
                    entry.file_name().to_string_lossy(),
                    entry.metadata().map(|m| m.len()).unwrap_or(0)
                )
            }
        })
        .collect::<Vec<_>>();
    if entries.len() > MAX_LIST_ENTRIES {
        lines.push(format!("... {} more", entries.len() - MAX_LIST_ENTRIES));
    }
    Ok(if lines.is_empty() {
        "(empty directory)".into()
    } else {
        lines.join("\n")
    })
}

pub fn delete_file(
    path: &Path,
    display: &str,
    workspace: &Path,
    folders: &[FolderRule],
) -> Result<String, String> {
    if !path.exists() {
        return Err(format!("does not exist: {display}"));
    }
    if path == workspace || folders.iter().any(|f| path == f.path) {
        return Err("refusing to delete a whole configured folder; delete items inside it".into());
    }
    trash::delete(path).map_err(|e| format!("failed to move to Recycle Bin/Trash: {e}"))?;
    Ok(format!(
        "moved to the Recycle Bin/Trash (restorable): {display}"
    ))
}

pub fn schemas() -> Vec<Value> {
    let string = || json!({"type":"string"});
    vec![
        schema(
            "create_folder",
            "Create a folder, with any missing parent folders.",
            json!({"path":string()}),
            &["path"],
        ),
        schema(
            "move_file",
            "Move or rename a file or folder. Never overwrites.",
            json!({"from":string(), "to":string()}),
            &["from", "to"],
        ),
        schema(
            "copy_file",
            "Copy a file or folder. Never overwrites.",
            json!({"from":string(), "to":string()}),
            &["from", "to"],
        ),
    ]
}

pub fn run(
    name: &str,
    args: &Value,
    sandbox: &Sandbox,
    confirm: Option<&mut ConfirmFn<'_>>,
    state: &mut TurnState,
) -> ToolOutcome {
    let blocked = |e: anyhow::Error| ToolOutcome::denied(format!("blocked by sandbox - {e}"));
    if name == "create_folder" {
        let raw = match string_arg(args, "path") {
            Ok(raw) => raw,
            Err(error) => return ToolOutcome::invalid(error),
        };
        let path = match sandbox.resolve_path(raw) {
            Ok(path) => path,
            Err(error) => return blocked(error),
        };
        let verdict = sandbox.file_verdict(&path, FileOp::Write, Some(state));
        let describe = format!("create_folder {}", path.display());
        return match super::permit(sandbox, verdict, confirm, &describe, state) {
            Ok(permit) => permit.result(create_folder(&path, raw)),
            Err(refused) => refused.explain("create_folder not done"),
        };
    }

    let (raw_from, raw_to) = match (string_arg(args, "from"), string_arg(args, "to")) {
        (Ok(from), Ok(to)) => (from, to),
        (Err(error), _) | (_, Err(error)) => return ToolOutcome::invalid(error),
    };
    let from = match sandbox.resolve_path(raw_from) {
        Ok(path) => path,
        Err(error) => return blocked(error),
    };
    let mut to = match sandbox.resolve_path(raw_to) {
        Ok(path) => path,
        Err(error) => return blocked(error),
    };
    // Like `mv`: an existing folder as the destination means "into it". The final
    // path is checked again, since it may be a link or a protected name.
    if to.is_dir()
        && to != from
        && let Some(name) = from.file_name()
    {
        to = match sandbox.resolve_path(&to.join(name).to_string_lossy()) {
            Ok(path) => path,
            Err(error) => return blocked(error),
        };
    }
    let same_rule = match (
        sandbox.permissions.folder_for(&from),
        sandbox.permissions.folder_for(&to),
    ) {
        (Some(a), Some(b)) => a.path == b.path,
        _ => false,
    };
    let mut verdict = sandbox
        .file_verdict(&from, FileOp::Read, Some(state))
        .combine(sandbox.file_verdict(&to, FileOp::Write, Some(state)));
    if name == "move_file" {
        // Renaming inside one folder is a change; moving out of it also takes
        // the file away from there, which is what its delete level is about.
        let op = if same_rule {
            FileOp::Write
        } else {
            FileOp::Delete
        };
        verdict = verdict.combine(sandbox.file_verdict(&from, op, Some(state)));
        if sandbox.permissions.holds_vital(&from) {
            verdict = verdict.combine(sandbox.file_verdict(&from, FileOp::Delete, Some(state)));
        }
    }
    let describe = format!("{name} {} -> {}", from.display(), to.display());
    match super::permit(sandbox, verdict, confirm, &describe, state) {
        Err(refused) => refused.explain(&format!("{name} not done")),
        Ok(permit) => permit.result(
            check_transfer(&from, &to, raw_from, raw_to).and_then(|()| {
                if name == "move_file" {
                    move_path(&from, &to, raw_from, sandbox)
                } else {
                    copy_path(&from, &to, raw_from, sandbox, state)
                }
            }),
        ),
    }
}

fn create_folder(path: &Path, display: &str) -> Result<String, String> {
    if path.is_dir() {
        return Ok(format!("folder already exists: {display}"));
    }
    if path.exists() {
        return Err(format!("a file with that name exists: {display}"));
    }
    fs::create_dir_all(path).map_err(|e| crate::access::explain(&e))?;
    Ok(format!("created folder {display}"))
}

fn check_transfer(from: &Path, to: &Path, raw_from: &str, raw_to: &str) -> Result<(), String> {
    if !from.exists() {
        return Err(format!("does not exist: {raw_from}"));
    }
    if contains_path(from, to) {
        return Err("the destination is the same as, or inside, the source".into());
    }
    if to.exists() {
        return Err(format!(
            "already exists: {raw_to}. Pick another name, or delete_file it first"
        ));
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| crate::access::explain(&e))?;
    }
    Ok(())
}

fn move_path(from: &Path, to: &Path, raw: &str, sandbox: &Sandbox) -> Result<String, String> {
    let permissions = &sandbox.permissions;
    let holds = |path: &Path| contains_path(from, path);
    if holds(&sandbox.workspace)
        || permissions.folders.iter().any(|f| holds(&f.path))
        || permissions.protected.iter().any(|p| holds(p))
    {
        return Err(
            "refusing to move a folder that has its own permissions; move items inside it".into(),
        );
    }
    fs::rename(from, to).map_err(|e| {
        format!("could not move it: {e}. If it is on another drive, use copy_file and then delete_file")
    })?;
    Ok(format!("moved {raw} to {}", sandbox.show(to)))
}

fn copy_path(
    from: &Path,
    to: &Path,
    raw: &str,
    sandbox: &Sandbox,
    state: &TurnState,
) -> Result<String, String> {
    if from.is_file() {
        fs::copy(from, to).map_err(|e| crate::access::explain(&e))?;
        return Ok(format!("copied {raw} to {}", sandbox.show(to)));
    }
    // List first, so a refusal or a huge folder leaves nothing half copied.
    // Every file is checked: a folder inside may have stricter permissions.
    let rule = sandbox.permissions.folder_for(from).map(|f| &f.path);
    let mut folders = vec![from.to_path_buf()];
    let mut files: Vec<PathBuf> = Vec::new();
    let mut skipped = 0;
    let mut at = 0;
    while at < folders.len() {
        for entry in fs::read_dir(&folders[at]).map_err(|e| crate::access::explain(&e))? {
            let entry = entry.map_err(|e| crate::access::explain(&e))?;
            let kind = entry.file_type().map_err(|e| crate::access::explain(&e))?;
            let path = entry.path();
            if kind.is_symlink() || !may_read(sandbox, &path, rule, state) {
                skipped += 1;
            } else if kind.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
            if files.len() + folders.len() > MAX_COPY_FILES {
                return Err(format!(
                    "that folder holds more than {MAX_COPY_FILES} files. Copy the parts you need, without build folders such as node_modules"
                ));
            }
        }
        at += 1;
    }
    let target = |path: &Path| to.join(path.strip_prefix(from).unwrap_or(path));
    for folder in &folders {
        fs::create_dir_all(target(folder)).map_err(|e| crate::access::explain(&e))?;
    }
    for file in &files {
        fs::copy(file, target(file)).map_err(|e| format!("{}: {e}", sandbox.show(file)))?;
    }
    let mut out = format!("copied {raw} to {} ({} files)", sandbox.show(to), files.len());
    if skipped > 0 {
        out.push_str(&format!("; skipped {skipped} links or files that may not be read"));
    }
    Ok(out)
}

/// Whether a path found while walking may be read without asking. The folder
/// rule the owner just approved (`rule`) counts; any other needs `allow`.
pub(super) fn may_read(
    sandbox: &Sandbox,
    path: &Path,
    rule: Option<&PathBuf>,
    state: &TurnState,
) -> bool {
    let Ok(resolved) = sandbox.resolve_path(&path.to_string_lossy()) else {
        return false;
    };
    match sandbox
        .file_verdict(&resolved, FileOp::Read, Some(state))
        .action
    {
        Action::Allow => true,
        Action::Deny => false,
        Action::Confirm => sandbox.permissions.folder_for(&resolved).map(|f| &f.path) == rule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_show_only_what_changed() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = old.replace("5\n", "five\nfive and a half\n");
        assert_eq!(
            unified_diff("a", old, &new),
            "--- a/a\n+++ b/a\n@@ -2,7 +2,8 @@\n 2\n 3\n 4\n-5\n+five\n+five and a half\n 6\n 7\n 8\n"
        );
        assert_eq!(unified_diff("a", "", "x\n"), "--- a/a\n+++ b/a\n@@ -1,0 +1,1 @@\n+x\n");
        assert_eq!(unified_diff("a", "x\nx\n", "x\n"), "--- a/a\n+++ b/a\n@@ -1,2 +1,1 @@\n x\n-x\n");
    }

    #[test]
    fn long_files_are_read_in_parts_that_continue() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("long.txt");
        let text: String = (1..=900).map(|n| format!("línea número {n}\n")).collect();
        fs::write(&path, text).unwrap();
        let mut start = 1;
        let mut seen = 0;
        loop {
            let part = read_file(&path, start, 400).unwrap();
            assert!(part.len() < 6000);
            seen += part.lines().filter(|l| l.contains("línea")).count();
            let Some((_, rest)) = part.split_once("use start_line=") else {
                break;
            };
            start = rest.split(' ').next().unwrap().parse().unwrap();
        }
        assert_eq!(seen, 900);
        fs::write(&path, "é".repeat(30_000)).unwrap();
        assert!(read_file(&path, 1, 400).unwrap().contains("[line cut]"));
        assert!(read_file(&path, 9, 400).unwrap().contains("the file has 1 lines"));
    }
}
