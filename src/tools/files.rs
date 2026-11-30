use std::{fs, path::Path};

use crate::{
    events::{EmitFn, Event},
    permissions::FolderRule,
};

const MAX_READ_CHARS: usize = 20_000;
const MAX_LIST_ENTRIES: usize = 200;

fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let mut out = format!("--- a/{path}\n+++ b/{path}\n@@\n");
    for line in old.lines() {
        out.push_str(&format!("-{line}\n"));
    }
    for line in new.lines() {
        out.push_str(&format!("+{line}\n"));
    }
    out
}

pub fn read_file(path: &Path, start_line: usize, max_lines: usize) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("not a file: {}", path.display()));
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let lines: Vec<_> = text.lines().collect();
    let start = start_line.max(1);
    let mut out = lines
        .iter()
        .skip(start - 1)
        .take(max_lines)
        .enumerate()
        .map(|(i, line)| format!("{}: {line}", start + i))
        .collect::<Vec<_>>()
        .join("\n");
    if out.len() > MAX_READ_CHARS {
        out.truncate(MAX_READ_CHARS);
        out.push_str("\n... [truncated; use start_line to read further]");
    } else if start - 1 + max_lines < lines.len() {
        out.push_str(&format!(
            "\n... [{} lines total; use start_line={} for more]",
            lines.len(),
            start + max_lines
        ));
    }
    Ok(if out.is_empty() {
        "(empty file)".into()
    } else {
        out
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
        fs::read_to_string(path).map_err(|e| e.to_string())?
    } else {
        String::new()
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, content).map_err(|e| e.to_string())?;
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

pub fn edit_file(
    path: &Path,
    display: &str,
    old: &str,
    new: &str,
    emit: Option<&mut EmitFn<'_>>,
) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("not a file: {display}"));
    }
    if old.is_empty() {
        return Err("`old` must be non-empty".into());
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let count = text.matches(old).count();
    if count == 0 {
        return Err("`old` text not found; read the file again and copy it exactly".into());
    }
    if count > 1 {
        return Err(format!(
            "`old` matches {count} places; include more surrounding lines to make it unique"
        ));
    }
    let updated = text.replacen(old, new, 1);
    fs::write(path, &updated).map_err(|e| e.to_string())?;
    if let Some(emit) = emit {
        emit(Event::CodeEdit {
            path: display.into(),
            diff: unified_diff(display, &text, &updated),
        });
    }
    Ok(format!("edited {display}"))
}

pub fn list_dir(path: &Path) -> Result<String, String> {
    if !path.is_dir() {
        return Err(format!("not a directory: {}", path.display()));
    }
    let mut entries = fs::read_dir(path)
        .map_err(|e| e.to_string())?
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
