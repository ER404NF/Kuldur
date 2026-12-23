//! Finding files by name and text by pattern. Both skip what .gitignore and
//! common sense exclude, and check every path with the sandbox before it is
//! opened or shown.

use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};

use super::{ToolOutcome, files::may_read, schema, string_arg};
use crate::{
    permissions::{FileOp, TurnState},
    sandbox::{ConfirmFn, Sandbox},
};

pub const TOOLS: &[&str] = &["find_files", "search_code"];

const MAX_FILES: usize = 150;
const MAX_MATCHES: usize = 80;
const MAX_PER_FILE: usize = 15;
const MAX_OUTPUT: usize = 5_500;
const MAX_LINE: usize = 200;
const MAX_FILE_BYTES: u64 = 2_000_000;
const TIME_LIMIT: Duration = Duration::from_secs(15);

/// Dependencies, build output and caches. Never what a search is about.
pub(super) const BUILD_FOLDERS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".next",
    ".nuxt",
    ".cache",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".gradle",
    ".tox",
    "obj",
    "coverage",
];

pub fn schemas() -> Vec<Value> {
    let string = || json!({"type":"string"});
    vec![
        schema(
            "find_files",
            "Find files by name, for example *.py or src/**/*.js. Searches subfolders; skips ignored and build folders.",
            json!({"pattern":string(), "path":string()}),
            &["pattern"],
        ),
        schema(
            "search_code",
            "Search inside files for a regular expression. Returns file:line: text. files limits it by name, for example *.py.",
            json!({"pattern":string(), "path":string(), "files":string()}),
            &["pattern"],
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
    let pattern = match string_arg(args, "pattern") {
        Ok(pattern) if !pattern.trim().is_empty() => pattern,
        Ok(_) => return ToolOutcome::invalid("`pattern` must be non-empty"),
        Err(error) => return ToolOutcome::invalid(error),
    };
    let raw = match args.get("path").and_then(Value::as_str) {
        Some(path) if !path.trim().is_empty() => path,
        _ => ".",
    };
    let root = match sandbox.resolve_path(raw) {
        Ok(root) => root,
        Err(error) => return ToolOutcome::denied(format!("blocked by sandbox - {error}")),
    };
    let verdict = sandbox.file_verdict(&root, FileOp::Read, Some(state));
    let describe = format!("{name} in {}", root.display());
    let permit = match super::permit(sandbox, verdict, confirm, &describe, state) {
        Ok(permit) => permit,
        Err(refused) => return refused.explain(&format!("{name} not done")),
    };
    if !root.exists() {
        return permit.result(Err(format!("does not exist: {raw}")));
    }
    let walk = Walk::new(&root, sandbox, state);
    permit.result(if name == "find_files" {
        find_files(walk, pattern)
    } else {
        search_code(walk, pattern, args.get("files").and_then(Value::as_str))
    })
}

struct Walk<'a> {
    root: PathBuf,
    sandbox: &'a Sandbox,
    state: &'a TurnState,
    skipped: Arc<Mutex<BTreeSet<String>>>,
    deadline: Instant,
}

impl<'a> Walk<'a> {
    fn new(root: &Path, sandbox: &'a Sandbox, state: &'a TurnState) -> Self {
        Self {
            root: root.into(),
            sandbox,
            state,
            skipped: Arc::default(),
            deadline: Instant::now() + TIME_LIMIT,
        }
    }

    /// Visit every file whose name fits `names`. `visit` returns false to stop.
    /// Returns false when the time ran out first.
    fn each(&self, names: Option<&Names>, mut visit: impl FnMut(&Path) -> bool) -> bool {
        let skipped = self.skipped.clone();
        let entries = WalkBuilder::new(&self.root)
            .hidden(false)
            // The workspace itself is ignored by Kuldur's own repository, so
            // rules from above the searched folder must not count.
            .parents(false)
            .git_global(false)
            .require_git(false)
            .follow_links(false)
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(move |entry| {
                let name = entry.file_name().to_string_lossy();
                let skip = entry.depth() > 0
                    && entry.file_type().is_some_and(|t| t.is_dir())
                    && BUILD_FOLDERS.contains(&name.as_ref());
                if skip && name != ".git" && let Ok(mut skipped) = skipped.lock() {
                    skipped.insert(name.into_owned());
                }
                !skip
            })
            .build();
        let rule = self
            .sandbox
            .permissions
            .folder_for(&self.root)
            .map(|f| &f.path);
        for entry in entries.filter_map(Result::ok) {
            if Instant::now() > self.deadline {
                return false;
            }
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&self.root).unwrap_or(path);
            // Searching one named file: there is no relative part to match.
            let single = relative.as_os_str().is_empty();
            if !single && names.is_some_and(|n| !n.fit(relative)) {
                continue;
            }
            if may_read(self.sandbox, path, rule, self.state) && !visit(path) {
                break;
            }
        }
        true
    }

    fn notes(&self, finished: bool) -> String {
        let mut out = String::new();
        if let Ok(skipped) = self.skipped.lock()
            && !skipped.is_empty()
        {
            let names: Vec<&str> = skipped.iter().map(String::as_str).collect();
            out.push_str(&format!("\n(not searched: {})", names.join(", ")));
        }
        if !finished {
            out.push_str("\n(stopped after 15 seconds; search a smaller folder)");
        }
        out
    }
}

struct Names {
    glob: GlobMatcher,
    whole_path: bool,
}

impl Names {
    fn new(pattern: &str) -> Result<Self, String> {
        let pattern = pattern.trim().trim_matches('"').replace('\\', "/");
        let pattern = pattern.trim_start_matches("./").trim_start_matches('/');
        // A bare word means "anything with this in its name".
        let pattern = if pattern.contains(['*', '?', '[', '{', '/', '.']) {
            pattern.to_string()
        } else {
            format!("*{pattern}*")
        };
        let glob = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .case_insensitive(true)
            .build()
            .map_err(|e| format!("not a valid file pattern: {e}"))?;
        Ok(Self {
            glob: glob.compile_matcher(),
            whole_path: pattern.contains('/'),
        })
    }

    fn fit(&self, relative: &Path) -> bool {
        if self.whole_path {
            self.glob.is_match(relative)
        } else {
            relative.file_name().is_some_and(|n| self.glob.is_match(n))
        }
    }
}

fn find_files(walk: Walk<'_>, pattern: &str) -> Result<String, String> {
    let names = Names::new(pattern)?;
    let mut found = Vec::new();
    let mut size = 0;
    let mut more = 0;
    let finished = walk.each(Some(&names), |path| {
        let shown = walk.sandbox.show(path);
        if found.len() < MAX_FILES && size + shown.len() < MAX_OUTPUT {
            size += shown.len() + 1;
            found.push(shown);
        } else {
            more += 1;
        }
        true
    });
    let notes = walk.notes(finished);
    if found.is_empty() {
        return Ok(format!("no files match {pattern}{notes}"));
    }
    let mut out = found.join("\n");
    if more > 0 {
        out.push_str(&format!("\n... {more} more; use a narrower pattern or path"));
    }
    Ok(out + &notes)
}

/// The text of a file, or `None` for binary and very large files.
fn text_of(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = vec![0; 8192];
    let count = file.read(&mut bytes).ok()?;
    bytes.truncate(count);
    if bytes.contains(&0) {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn search_code(walk: Walk<'_>, pattern: &str, files: Option<&str>) -> Result<String, String> {
    let names = match files {
        Some(files) if !files.trim().is_empty() => Some(Names::new(files)?),
        _ => None,
    };
    // Lower case finds any case; a capital letter means the case matters.
    let any_case = !pattern.chars().any(char::is_uppercase);
    let build = |text: &str| {
        RegexBuilder::new(text)
            .case_insensitive(any_case)
            .size_limit(1 << 20)
            .build()
    };
    let (rx, literal) = match build(pattern) {
        Ok(rx) => (rx, false),
        // `foo(` is not a valid expression, but it is clear what is wanted.
        Err(_) => (
            build(&regex::escape(pattern)).map_err(|e| e.to_string())?,
            true,
        ),
    };
    let mut lines: Vec<String> = Vec::new();
    let mut size = 0;
    let mut full = false;
    let finished = walk.each(names.as_ref(), |path| {
        let Some(text) = text_of(path) else {
            return true;
        };
        let shown = walk.sandbox.show(path);
        let mut here = 0;
        for (number, line) in text.lines().enumerate() {
            if !rx.is_match(line) {
                continue;
            }
            here += 1;
            if here > MAX_PER_FILE {
                continue;
            }
            let short: String = line.trim().chars().take(MAX_LINE).collect();
            let entry = format!("{shown}:{}: {short}", number + 1);
            if lines.len() >= MAX_MATCHES || size + entry.len() > MAX_OUTPUT {
                full = true;
                return false;
            }
            size += entry.len() + 1;
            lines.push(entry);
        }
        if here > MAX_PER_FILE {
            lines.push(format!("{shown}: {} more matches", here - MAX_PER_FILE));
        }
        true
    });
    let mut out = if lines.is_empty() {
        format!("no matches for {pattern}")
    } else {
        lines.join("\n")
    };
    if full {
        out.push_str("\n... more matches; use a narrower pattern, path or files");
    }
    if literal {
        out.push_str("\n(not a valid regular expression, so it was searched as plain text)");
    }
    Ok(out + &walk.notes(finished))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_patterns_work_the_way_people_write_them() {
        let fits = |pattern: &str, path: &str| Names::new(pattern).unwrap().fit(Path::new(path));
        assert!(fits("*.py", "a/b/c.py"));
        assert!(fits("src/**/*.js", "src/a/b.js") && fits("src/**/*.js", "src/b.js"));
        assert!(!fits("src/*.js", "src/a/b.js"));
        assert!(fits("./src/*.js", "src/b.js") && fits(".\\src\\*.js", "src/b.js"));
        assert!(fits("config", "app/my_config.toml") && fits("README.md", "docs/readme.md"));
        assert!(fits("*.{ts,tsx}", "a/b.tsx"));
        assert!(Names::new("a[").is_err());
    }
}
