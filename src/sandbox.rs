use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow, bail};
use regex::Regex;

use crate::permissions::{FileOp, Level, Permissions, SETTINGS_ERROR, TurnState, contains_path};

pub const DELETE_HINT: &str = "deleting from the terminal is disabled so deleted files can go to the Recycle Bin/Trash. Use the delete_file tool instead";

const DEFAULT_RISKY: &[&str] = &[
    "format",
    "shutdown",
    "stop-computer",
    "restart-computer",
    "invoke-expression",
    "iex",
    "invoke-webrequest",
    "iwr",
    "irm",
    "invoke-restmethod",
    "curl",
    "wget",
    "start-process",
    "reg",
    "regedit",
    "setx",
    "schtasks",
    "sc",
    "net",
    "taskkill",
    "stop-process",
    "git push",
    "pip install",
    "npm install",
    "move-item",
    "mv",
    "move",
    "set-executionpolicy",
    "powershell",
    "pwsh",
    "cmd",
    "sudo",
    "su",
    "chmod",
    "chown",
    "launchctl",
    "osascript",
    "brew",
    "kill",
    "killall",
    "reboot",
    "halt",
];

/// Variables that change where programs are found or where files land.
const SYSTEM_VARIABLES: &[&str] = &[
    "path",
    "pathext",
    "comspec",
    "psmodulepath",
    "home",
    "homepath",
    "userprofile",
    "appdata",
    "localappdata",
    "systemroot",
    "windir",
    "temp",
    "tmp",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Allow,
    Confirm,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub action: Action,
    pub reason: String,
    pub human: bool,
}

impl Verdict {
    fn allow() -> Self {
        Self {
            action: Action::Allow,
            reason: String::new(),
            human: false,
        }
    }
    fn confirm(reason: impl Into<String>) -> Self {
        Self {
            action: Action::Confirm,
            reason: reason.into(),
            human: false,
        }
    }
    fn human(reason: impl Into<String>) -> Self {
        Self {
            action: Action::Confirm,
            reason: reason.into(),
            human: true,
        }
    }
    fn deny(reason: impl Into<String>) -> Self {
        Self {
            action: Action::Deny,
            reason: reason.into(),
            human: false,
        }
    }

    /// The stricter of two verdicts, for one call that touches two things
    /// (a move has a source and a destination). A denial always wins.
    pub fn combine(self, other: Verdict) -> Verdict {
        match (self.action, other.action) {
            (Action::Deny, _) | (_, Action::Allow) => self,
            (_, Action::Deny) | (Action::Allow, _) => other,
            _ => Verdict {
                action: Action::Confirm,
                human: self.human || other.human,
                reason: if self.reason == other.reason {
                    self.reason
                } else {
                    format!("{}; {}", self.reason, other.reason)
                },
            },
        }
    }
}

pub type ConfirmFn<'a> = dyn FnMut(&str, &str, bool) -> bool + Send + 'a;

#[derive(Debug)]
pub struct Authorization {
    pub allowed: bool,
    pub reason: String,
    pub how: &'static str,
}

pub struct Sandbox {
    pub workspace: PathBuf,
    pub permissions: Permissions,
    pub audit: Option<crate::permissions::AuditLog>,
    pub confirm_risky: bool,
    risky: Vec<(String, Regex)>,
}

const OUTSIDE: &str = "path is outside the allowed directories";

fn canonicalize_flexible(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .ok_or_else(|| anyhow!("path has no existing ancestor: {}", path.display()))?;
        tail.push(name.to_os_string());
        if !existing.pop() {
            bail!("path has no existing ancestor: {}", path.display());
        }
    }
    let mut resolved = dunce::canonicalize(&existing)
        .map_err(|e| anyhow!("cannot resolve {}: {e}", path.display()))?;
    for part in tail.iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn expand_home(path: &str) -> PathBuf {
    if (path == "~" || path.starts_with("~/") || path.starts_with("~\\"))
        && let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
    {
        return PathBuf::from(home)
            .join(path.trim_start_matches('~').trim_start_matches(['/', '\\']));
    }
    PathBuf::from(path)
}

impl Sandbox {
    pub fn new(
        workspace: PathBuf,
        allowed_dirs: Vec<PathBuf>,
        risky_patterns: Vec<String>,
        confirm_risky: bool,
        permissions: Option<Permissions>,
        audit: Option<crate::permissions::AuditLog>,
    ) -> Result<Self> {
        let workspace = canonicalize_flexible(&workspace)?;
        let permissions = match permissions {
            Some(p) => p,
            None => Permissions {
                folders: std::iter::once(workspace.clone())
                    .chain(allowed_dirs)
                    .map(crate::permissions::FolderRule::new)
                    .collect(),
                terminal: Level::Allow,
                git: Level::Allow,
                web: Level::Ask,
                downloads: Level::Ask,
                desktop: Level::Off,
                auto_approve: false,
                protected: Vec::new(),
                private: crate::access::private_places(),
                source: PathBuf::new(),
                original: None,
                digest: None,
            },
        };
        let mut names: BTreeSet<String> = DEFAULT_RISKY.iter().map(|s| s.to_string()).collect();
        names.extend(
            risky_patterns
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
        );
        let risky = names
            .into_iter()
            .map(|name| {
                // "npm install" must also catch "npm.cmd install".
                let words: Vec<String> = name.split_whitespace().map(regex::escape).collect();
                let pattern = format!("(?i){}", words.join(r"(?:\.(?:cmd|exe|bat|ps1))?\s+"));
                let rx = Regex::new(&pattern).expect("escaped risky pattern must compile");
                (name, rx)
            })
            .collect();
        Ok(Self {
            workspace,
            permissions,
            audit,
            confirm_risky,
            risky,
        })
    }

    fn allowed_dirs(&self) -> Vec<&Path> {
        let mut dirs: Vec<&Path> = self
            .permissions
            .folders
            .iter()
            .filter(|f| [f.read, f.write, f.delete].iter().any(|v| *v != Level::Off))
            .map(|f| f.path.as_path())
            .collect();
        if !dirs
            .iter()
            .any(|p| contains_path(p, &self.workspace) && contains_path(&self.workspace, p))
        {
            dirs.push(&self.workspace);
        }
        dirs
    }

    fn inside(&self, path: &Path) -> bool {
        self.allowed_dirs()
            .iter()
            .any(|base| contains_path(base, path))
    }

    pub fn resolve_path(&self, raw: &str) -> Result<PathBuf> {
        let raw = raw.trim().trim_matches('"');
        if raw.is_empty() {
            bail!("empty path");
        }
        if raw.contains('\0') {
            bail!("null byte in path");
        }
        if raw.starts_with("\\\\") || raw.starts_with("//") {
            bail!("UNC/device paths are not allowed: {raw}");
        }
        if !cfg!(windows) && raw.contains(':') {
            bail!("Windows drive-relative and alternate data stream paths are not allowed: {raw}");
        }
        if cfg!(windows) {
            let bytes = raw.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                if bytes.get(2).is_none_or(|b| *b != b'\\' && *b != b'/') {
                    bail!("drive-relative paths are not allowed: {raw}");
                }
                if raw[2..].contains(':') {
                    bail!("alternate data streams are not allowed: {raw}");
                }
            } else if raw.contains(':') {
                bail!("alternate data streams are not allowed: {raw}");
            }
        }
        let candidate = expand_home(raw);
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            self.workspace.join(candidate)
        };
        let resolved = canonicalize_flexible(&candidate)?;
        if self.permissions.is_protected(&resolved) {
            bail!("that path holds Kuldur's own settings, code or logs; {SETTINGS_ERROR}");
        }
        if self.permissions.is_private(&resolved) {
            bail!("{}", crate::access::PRIVATE_ERROR);
        }
        if !self.inside(&resolved) {
            bail!("{OUTSIDE}: {raw}. The user has been shown buttons to give you access. Say in one sentence what you need it for, then stop; do not put the files somewhere else instead.");
        }
        Ok(resolved)
    }

    /// A path the way the agent should write it: relative to the workspace when
    /// it is inside, with forward slashes.
    pub fn show(&self, path: &Path) -> String {
        let text = match path.strip_prefix(&self.workspace) {
            Ok(relative) if relative.as_os_str().is_empty() => ".".into(),
            Ok(relative) => relative.to_string_lossy(),
            Err(_) => path.to_string_lossy(),
        };
        if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.into_owned()
        }
    }

    /// For a path refused as outside every folder: the folder the owner could open.
    pub fn folder_to_offer(&self, raw: &str) -> Option<PathBuf> {
        let refused = self.resolve_path(raw).err()?.to_string();
        if !refused.starts_with(OUTSIDE) {
            return None;
        }
        let path = expand_home(raw.trim().trim_matches('"'));
        let path = if path.is_absolute() { path } else { self.workspace.join(path) };
        let folder = crate::access::folder_to_offer(&canonicalize_flexible(&path).ok()?)?;
        let closed = self.permissions.is_protected(&folder) || self.permissions.is_private(&folder);
        (!closed).then_some(folder)
    }

    pub fn is_path_allowed(&self, path: &str) -> bool {
        self.resolve_path(path).is_ok()
    }

    pub fn file_verdict(&self, path: &Path, op: FileOp, state: Option<&TurnState>) -> Verdict {
        let Some(folder) = self.permissions.folder_for(path) else {
            return Verdict::deny("path is not in any folder you gave the agent access to");
        };
        let level = folder.level(op);
        if op == FileOp::Delete && self.permissions.holds_vital(path) {
            return Verdict::deny("that folder holds the user's home folder, saved keys or Kuldur itself, so it is never moved or deleted as a whole");
        }
        if level == Level::Off {
            return Verdict::deny(format!(
                "{op} access is turned off for {}",
                folder.path.display()
            ));
        }
        let tainted_write = state.is_some_and(|s| s.tainted) && op != FileOp::Read;
        if level == Level::Ask {
            let reason = format!("{op} in {} is set to ask", folder.path.display());
            return if tainted_write {
                Verdict::human(reason)
            } else {
                Verdict::confirm(reason)
            };
        }
        if tainted_write {
            return Verdict::human(format!("{op} after reading untrusted content"));
        }
        Verdict::allow()
    }

    pub fn check_command(&self, command: &str, state: Option<&TurnState>) -> Verdict {
        let command = command.trim();
        if command.is_empty() {
            return Verdict::deny("empty command");
        }
        let original = command;
        // Commit messages are data: "git commit -m 'rm old code'" deletes nothing.
        let scrubbed = scrub_git_data(command);
        let command = scrubbed.as_str();
        let hard_denies = [
            r"(?i)\bformat-volume\b",
            r"(?i)\bdiskpart\b",
            r"(?i)\bbcdedit\b",
            r"(?i)\bcipher\s+/w\b",
            // Not `--format x:`, which is an option of many developer tools.
            r"(?i)(?:^|[^\w-])format(?:\.com)?\s+(?:/\S+\s+)*[a-z]:",
            r"(?i)\bclear-disk\b",
            r"(?i)\binitialize-disk\b",
            r"(?i)\bmkfs(?:\.\w+)?\b",
            r"(?i)\bdd\b[^\n]*\bof=/dev/",
            r"(?i)\bdiskutil\s+(?:erase|partition|zero)",
        ];
        for pattern in hard_denies {
            if Regex::new(pattern).unwrap().is_match(command) {
                return Verdict::deny(format!("blocked command pattern: {pattern}"));
            }
        }
        if command.contains(":()") && command.contains('{') {
            return Verdict::deny("blocked fork-bomb pattern");
        }
        if self.permissions.terminal == Level::Off {
            return Verdict::deny("terminal access is turned off");
        }
        if self.names_own_files(command) {
            return Verdict::deny(format!(
                "the command names Kuldur's own settings, code or logs; {SETTINGS_ERROR}"
            ));
        }
        if crate::access::names_private(command) {
            return Verdict::deny(crate::access::PRIVATE_ERROR);
        }
        let delete = Regex::new(r"(?i)(^|[^\w./\\-])(?:rm|del|erase|rd|rmdir|ri|remove-item|unlink|shred|clear-content)($|[^\w.-])").unwrap();
        if delete.is_match(command) {
            return Verdict::deny(DELETE_HINT);
        }
        let git = Regex::new(r"(?i)(^|[^\w-])git($|[^\w-])").unwrap();
        if git.is_match(command) {
            if self.permissions.git == Level::Off {
                return Verdict::deny("git access is turned off");
            }
            let danger = Regex::new(r"(?i)\bgit\b[^\n;|&]*?(?:\s(?:push|clean|rebase|filter-branch)(?:$|[^\w./\\-])|\breset\s+--hard\b|\bbranch\s+-D\b|--force\b|\s-f\b)").unwrap();
            // `git stash push` only shelves local changes.
            let stash = Regex::new(r"(?i)\bstash\s+push\b").unwrap();
            if danger.is_match(&stash.replace_all(command, "stash save")) {
                return Verdict::confirm("git command that publishes or rewrites history");
            }
            if self.permissions.git == Level::Ask {
                return Verdict::confirm("git is set to ask");
            }
        }
        if let Some(reason) = self.outside_reference(command) {
            return Verdict::confirm(reason);
        }
        let inline_delete = Regex::new(r"(?i)shutil\.rmtree|os\.(?:remove|unlink|rmdir)|\.unlink\(|\.rmdir\(|File\.Delete|Directory\.Delete").unwrap();
        if inline_delete.is_match(command) {
            return Verdict::confirm("inline code that deletes files (bypasses the Recycle Bin)");
        }
        // Mouse, keyboard and screen access belong to the desktop tools, which
        // have their own permission and refusals.
        let desktop = Regex::new(r"(?i)\bsendkeys\b|\bsendinput\b|\bmouse_event\b|\bkeybd_event\b|\bsetcursorpos\b|\bappactivate\b|\buiautomationclient\b|\bcopyfromscreen\b|\bpyautogui\b|\bpywinauto\b|\bpynput\b|\bautohotkey\b|\bxdotool\b|\bcliclick\b|\bscreencapture\b").unwrap();
        if desktop.is_match(command) {
            return Verdict::human("controls the mouse, keyboard or screen from the terminal");
        }
        if self.confirm_risky {
            for (name, rx) in &self.risky {
                if names_program(rx, command) {
                    return Verdict::confirm(format!("risky command: '{name}'"));
                }
            }
        }
        if self.permissions.terminal == Level::Ask {
            return Verdict::confirm("terminal is set to ask");
        }
        if state.is_some_and(|s| s.tainted) && !is_readonly(original) {
            return Verdict::human("command after reading untrusted content");
        }
        Verdict::allow()
    }

    /// True when a command points at Kuldur's own settings, code or logs.
    ///
    /// Names such as `Cargo.toml` or `app/src/` also exist in the projects the
    /// agent builds, so a match by name is excused only when the command is plain
    /// enough to know which file it means and that file is inside an allowed
    /// folder and not protected. Anything unclear stays denied.
    fn names_own_files(&self, command: &str) -> bool {
        let lower = command.to_ascii_lowercase().replace('/', "\\");
        for protected in &self.permissions.protected {
            let name = protected
                .to_string_lossy()
                .to_ascii_lowercase()
                .replace('/', "\\");
            if lower.match_indices(&name).any(|(at, _)| {
                // `D:\Kuldur\database` is not inside `D:\Kuldur\data`.
                !lower[at + name.len()..]
                    .starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
            }) {
                return true;
            }
        }
        let secret = Regex::new(
            r#"(?i)(?:^|[\s'"\\/])(?:permissions\.ya?ml|\.env)(?:$|[\s'";&|])|\.git[\\/]hooks[\\/]"#,
        )
        .unwrap();
        if secret.is_match(command) {
            return true;
        }
        let file = Regex::new(
            r#"(?i)(?:^|[\s'"\\/])(?:config\.ya?ml|cargo\.toml|cargo\.lock)(?:$|[\s'";&|])"#,
        )
        .unwrap();
        let folder = Regex::new(r"(?i)(?:^|[\\/])(?:backend|src|logs)[\\/]").unwrap();
        if !file.is_match(command) && !folder.is_match(command) {
            return false;
        }
        let climbs = command
            .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '/' | '\\' | '='))
            .any(|part| part == "..");
        if climbs || command.contains(['~', '%', '*', '?', '[']) {
            return true;
        }
        let Some(segments) = split_plain(command) else {
            return true;
        };
        let mut cwd = self.workspace.clone();
        for tokens in &segments {
            let Some(first) = tokens.first() else {
                continue;
            };
            let program = first.text.to_ascii_lowercase();
            if matches!(program.as_str(), "popd" | "pop-location") {
                return true;
            }
            if matches!(
                program.as_str(),
                "cd" | "chdir" | "sl" | "set-location" | "pushd" | "push-location"
            ) {
                let [_, target] = tokens.as_slice() else {
                    return true;
                };
                match self.resolve_path(&cwd.join(&target.text).to_string_lossy()) {
                    Ok(path) if path.is_dir() => cwd = path,
                    _ => return true,
                }
                continue;
            }
            for token in tokens {
                // Inline code can go anywhere, whatever names it mentions.
                if matches!(
                    token.text.to_ascii_lowercase().as_str(),
                    "-c" | "/c" | "/k" | "-e" | "-p" | "-command" | "-encodedcommand" | "--eval" | "eval"
                ) {
                    return true;
                }
                let named_file = file.is_match(&token.text);
                if !named_file && !folder.is_match(&token.text) {
                    continue;
                }
                let value = token.text.rsplit('=').next().unwrap_or_default();
                if value.starts_with('-') || value.contains(char::is_whitespace) {
                    return true;
                }
                match self.resolve_path(&cwd.join(value).to_string_lossy()) {
                    Ok(path) if !named_file || path.is_file() => {}
                    _ => return true,
                }
            }
        }
        false
    }

    fn outside_reference(&self, command: &str) -> Option<String> {
        // A URL is not a file path ("http://x" used to read as drive P:), but it
        // still needs a yes. That includes localhost: Kuldur's own settings API
        // listens there.
        let url = Regex::new(r#"(?i)[a-z][a-z0-9+.-]+://[^\s"'|;&<>]*"#).unwrap();
        if let Some(found) = url.find(command) {
            let shown: String = found.as_str().chars().take(80).collect();
            return Some(format!("uses a network address: {shown}"));
        }
        if cfg!(windows) {
            let abs = Regex::new(r#"(?i)[a-z]:[\\/][^\s\"'|;&<>]*|\\\\[^\s\"'|;&<>]+"#).unwrap();
            let spaced = Regex::new(r#"(?i)"([a-z]:[\\/][^":|;&<>]*)"|'([a-z]:[\\/][^':|;&<>]*)'"#).unwrap();
            // One quoted path may hold spaces: check it whole, then drop it.
            let rest = spaced.replace_all(command, |c: &regex::Captures<'_>| {
                let text = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
                match canonicalize_flexible(Path::new(text)) {
                    Ok(path) if self.inside(&path) => "PATH".to_string(),
                    _ => c[0].to_string(),
                }
            });
            for found in abs.find_iter(&rest) {
                let text = found.as_str().trim_end_matches(['.', ',', ')']);
                let path =
                    canonicalize_flexible(Path::new(text)).unwrap_or_else(|_| PathBuf::from(text));
                if !self.inside(&path) {
                    return Some(format!(
                        "touches a path outside the allowed directories: {text}"
                    ));
                }
            }
            let home = Regex::new(r#"(?i)(^|[\s'"])(?:~|%(?:userprofile|appdata|homepath|systemroot|windir|temp)%|\$env:)"#).unwrap();
            // `$env:PORT=3000; npm start` sets a variable for its own process only.
            let assign = Regex::new(r"(?i)\$env:(\w+)\s*=").unwrap();
            let rest = assign.replace_all(command, |c: &regex::Captures<'_>| {
                if SYSTEM_VARIABLES.contains(&c[1].to_ascii_lowercase().as_str()) {
                    c[0].to_string()
                } else {
                    "SET= ".to_string()
                }
            });
            if home.is_match(&rest) {
                return Some(
                    "references the home/system directory or environment variables".into(),
                );
            }
        } else {
            let abs = Regex::new(r#"(?:^|[\s\"'])/[^\s\"'|;&<>]+"#).unwrap();
            for found in abs.find_iter(command) {
                let text = found
                    .as_str()
                    .trim()
                    .trim_matches(['"', '\''])
                    .trim_end_matches(['.', ',', ')']);
                if text == "/dev/null" {
                    continue;
                }
                let path =
                    canonicalize_flexible(Path::new(text)).unwrap_or_else(|_| PathBuf::from(text));
                if !self.inside(&path) {
                    return Some(format!(
                        "touches a path outside the allowed directories: {text}"
                    ));
                }
            }
            let home = Regex::new(r#"(^|[\s'"])(?:~|\$\{?HOME\b|\$\{?USER\b)"#).unwrap();
            if home.is_match(command) {
                return Some(
                    "references the home/system directory or environment variables".into(),
                );
            }
        }
        let traversal = command
            .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '/' | '\\'))
            .any(|part| part == "..");
        if traversal {
            return Some("uses '..' to leave the working directory".into());
        }
        None
    }

    /// Decision for a browser action under the owner's `web` area level.
    /// `human` marks actions that could submit or change something: those always
    /// need the owner, even when the area is `allow` or auto-approve is on.
    pub fn web_verdict(&self, human: bool, what: &str) -> Verdict {
        match self.permissions.web {
            Level::Off => Verdict::deny("web access is turned off in the owner's permissions"),
            Level::Ask if human => Verdict::human(what),
            Level::Ask => Verdict::confirm(what),
            Level::Allow if human => Verdict::human(what),
            Level::Allow => Verdict::allow(),
        }
    }

    pub fn web_verdict_denied(&self, reason: &str) -> Verdict {
        Verdict::deny(reason)
    }

    /// Decision for seeing or using one of the owner's programs. The owner
    /// answers once per program and job; `auto_approve` never answers for them.
    /// `key` identifies the program, `program` is its name for the owner.
    pub fn desktop_verdict(&self, key: &str, program: &str, state: &TurnState) -> Verdict {
        let question = || Verdict::human(format!("Kuldur wants to see and use {program} until this job is done"));
        match self.permissions.desktop {
            Level::Off => Verdict::deny("desktop control is turned off. Only the owner can turn it on, in Settings > Permissions"),
            _ if state.desktop.approved.contains(key) => Verdict::allow(),
            Level::Ask => question(),
            // Text from the web, a file or another program could be steering this.
            Level::Allow if state.desktop.influenced(key) => question(),
            Level::Allow => Verdict::allow(),
        }
    }

    /// Whether text on the screen or text to type names Kuldur's own files, so a
    /// program's Open or Save window cannot be used to change them.
    pub fn mentions_own_files(&self, text: &str) -> bool {
        let text = text.to_ascii_lowercase().replace('/', "\\");
        text.contains("permissions.yaml")
            || self.permissions.protected.iter().any(|path| {
                let name = path.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
                text.match_indices(&name).any(|(at, _)| {
                    !text[at + name.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
                })
            })
    }

    pub fn authorize(
        &self,
        verdict: &Verdict,
        mut confirm: Option<&mut ConfirmFn<'_>>,
        describe: &str,
        state: &mut TurnState,
    ) -> Authorization {
        match verdict.action {
            Action::Allow => Authorization { allowed: true, reason: String::new(), how: "allowed" },
            Action::Deny => Authorization { allowed: false, reason: verdict.reason.clone(), how: "denied" },
            Action::Confirm if state.declined => Authorization {
                allowed: false,
                reason: "you already declined an action this turn, so nothing that needs approval will run. Do not try again or look for another way. Tell the user what you wanted to do and why, and let them decide.".into(),
                how: "blocked-after-decline",
            },
            Action::Confirm if self.permissions.auto_approve && !state.tainted && !verdict.human => Authorization { allowed: true, reason: String::new(), how: "auto-approved" },
            Action::Confirm => match confirm.as_mut() {
                None => Authorization { allowed: false, reason: format!("needs confirmation ({}) but no confirmation channel is available", verdict.reason), how: "no-confirmation-channel" },
                Some(callback) => {
                    if callback(describe, &verdict.reason, verdict.human) {
                        Authorization { allowed: true, reason: String::new(), how: "confirmed" }
                    } else {
                        state.declined = true;
                        Authorization { allowed: false, reason: format!("user declined ({}). Do NOT retry this or an equivalent action (another alias or spelling); tell the user it needs their approval and what they could do instead", verdict.reason), how: "declined" }
                    }
                }
            },
        }
    }
}

/// One word of a command line, with its byte range in the original text.
struct Token {
    start: usize,
    end: usize,
    /// The whole word is a single quoted string.
    quoted: bool,
    text: String,
}

/// Split a simple command line into its commands and words. Returns `None` for
/// anything whose meaning depends on the shell (variables, sub-expressions,
/// escapes, here-strings, comments), so callers fall back to the strict rules.
fn split_plain(command: &str) -> Option<Vec<Vec<Token>>> {
    if command.contains(['`', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}', '\u{201c}', '\u{201d}', '\u{201e}'])
        || command.contains("--%")
        || command.contains("\\\"")
        || command.contains("\\'")
        || command.contains("@\"")
        || command.contains("@'")
    {
        return None;
    }
    let mut segments = vec![Vec::new()];
    let mut current: Option<Token> = None;
    let mut quote: Option<char> = None;
    for (at, c) in command.char_indices() {
        let next = at + c.len_utf8();
        if let Some(open) = quote {
            let token = current.as_mut()?;
            token.end = next;
            if c == open {
                quote = None;
            } else if open == '"' && (c == '$' || (c == '\\' && !cfg!(windows))) {
                return None;
            } else {
                token.text.push(c);
            }
            continue;
        }
        let ends_word = c.is_whitespace() || matches!(c, ';' | '|' | '&' | '>');
        if ends_word && let Some(token) = current.take() {
            segments.last_mut()?.push(token);
        }
        match c {
            '\n' | '\r' | ';' | '|' | '&' => segments.push(Vec::new()),
            '>' => segments.last_mut()?.push(Token {
                start: at,
                end: next,
                quoted: false,
                text: ">".into(),
            }),
            _ if ends_word => {}
            '$' | '(' | ')' | '{' | '}' | '<' => return None,
            '\\' if !cfg!(windows) => return None,
            '#' if current.is_none() => return None,
            '"' | '\'' => {
                quote = Some(c);
                match current.as_mut() {
                    Some(token) => {
                        token.quoted = false;
                        token.end = next;
                    }
                    None => {
                        current = Some(Token {
                            start: at,
                            end: next,
                            quoted: true,
                            text: String::new(),
                        });
                    }
                }
            }
            _ => {
                let token = current.get_or_insert(Token {
                    start: at,
                    end: next,
                    quoted: false,
                    text: String::new(),
                });
                token.quoted = false;
                token.end = next;
                token.text.push(c);
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if let Some(token) = current {
        segments.last_mut()?.push(token);
    }
    Some(segments)
}

/// Blank out the parts of git commands that are text, not actions: quoted
/// messages, and the `rm` of `git rm --cached`, which leaves the file on disk.
fn scrub_git_data(command: &str) -> String {
    let mut ranges = Vec::new();
    for tokens in split_plain(command).unwrap_or_default() {
        let [program, action, rest @ ..] = tokens.as_slice() else {
            continue;
        };
        if !matches!(program.text.to_ascii_lowercase().as_str(), "git" | "git.exe") {
            continue;
        }
        match action.text.as_str() {
            "commit" | "tag" | "merge" | "stash" => {
                for pair in rest.windows(2) {
                    if matches!(pair[0].text.as_str(), "-m" | "-am" | "--message") && pair[1].quoted {
                        ranges.push((pair[1].start, pair[1].end));
                    }
                }
            }
            "rm" if rest.iter().any(|t| t.text == "--cached") => {
                ranges.push((action.start, action.end));
            }
            _ => {}
        }
    }
    let mut out = command.to_string();
    for (start, end) in ranges.into_iter().rev() {
        out.replace_range(start..end, "TEXT");
    }
    out
}

/// True when a risky name appears as a program, not as part of a file name
/// (`format.py`), folder (`cmd/server`), script (`npm run format`) or option.
fn names_program(rx: &Regex, command: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    rx.find_iter(command).any(|found| {
        let before = &command[..found.start()];
        let after = &command[found.end()..];
        if before.ends_with(|c: char| word(c) || c == '-' || c == '.') {
            return false;
        }
        let mut chars = after.chars();
        let next = chars.next();
        let tail: String = chars.take_while(|c| word(*c)).collect();
        let continues = match next {
            Some(c) if word(c) => true,
            Some('-') => !tail.is_empty(),
            Some('=') => true,
            Some(':') => !tail.is_empty() || after.starts_with(":%"),
            Some('.') => {
                !tail.is_empty()
                    && !matches!(
                        tail.to_ascii_lowercase().as_str(),
                        "exe" | "cmd" | "bat" | "com" | "ps1"
                    )
            }
            Some('/' | '\\') => tail.chars().count() > 1,
            _ => false,
        };
        if continues {
            return false;
        }
        let before = before.to_ascii_lowercase();
        let words: Vec<&str> = before.split_whitespace().rev().take(2).collect();
        let spaced = before.ends_with(char::is_whitespace);
        let runner = |w: &&str| {
            matches!(
                w.trim_end_matches(".cmd"),
                "npm" | "pnpm" | "yarn" | "bun"
            )
        };
        let script = spaced
            && matches!(words.first(), Some(&"run" | &"run-script"))
            && words.get(1).is_some_and(runner);
        let subcommand = spaced
            && match found.as_str().to_ascii_lowercase().as_str() {
                "format" => matches!(
                    words.first(),
                    Some(&"ruff" | &"dotnet" | &"dart" | &"mix" | &"biome" | &"yarn" | &"pnpm")
                ),
                "mv" => words.first() == Some(&"git"),
                _ => false,
            };
        !(script || subcommand)
    })
}

fn is_readonly(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    if matches!(
        first,
        "dir" | "ls" | "cat" | "type" | "pwd" | "echo" | "get-content" | "get-childitem"
    ) {
        return !lower
            .chars()
            .any(|c| matches!(c, ';' | '&' | '|' | '<' | '>' | '`' | '$'));
    }
    if first == "git" {
        return matches!(
            lower.split_whitespace().nth(1),
            Some("status" | "log" | "diff" | "branch")
        );
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn sandbox() -> (tempfile::TempDir, Sandbox) {
        let tmp = tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir(&ws).unwrap();
        fs::create_dir(tmp.path().join("workspace2")).unwrap();
        fs::write(tmp.path().join("secret.txt"), "secret").unwrap();
        let sb = Sandbox::new(ws.clone(), vec![ws], vec!["curl".into()], true, None, None).unwrap();
        (tmp, sb)
    }

    #[test]
    fn paths_stay_inside_boundary() {
        let (tmp, sb) = sandbox();
        assert_eq!(
            sb.resolve_path("a/b.txt").unwrap(),
            dunce::canonicalize(tmp.path()).unwrap().join("workspace/a/b.txt")
        );
        for bad in [
            "../secret.txt",
            "a/../../secret.txt",
            "",
            "   ",
            r"\\server\share\x",
            "//server/share/x",
            "C:foo",
            "file.txt:hidden",
        ] {
            assert!(sb.resolve_path(bad).is_err(), "{bad}");
        }
        assert!(
            sb.resolve_path(tmp.path().join("workspace2/x").to_str().unwrap())
                .is_err()
        );
    }

    #[test]
    fn command_classes_match_reference() {
        let (_tmp, sb) = sandbox();
        for safe in [
            "python hello.py",
            "dir",
            "git status",
            "echo hi",
            "pytest -q",
            "Get-Content notes.txt",
        ] {
            assert_eq!(sb.check_command(safe, None).action, Action::Allow, "{safe}");
        }
        for risky in [
            "curl http://x",
            "git push origin main",
            "shutdown /s",
            "pip install foo",
            "sudo ls",
            "python -c \"import shutil; shutil.rmtree('x')\"",
        ] {
            assert_eq!(
                sb.check_command(risky, None).action,
                Action::Confirm,
                "{risky}"
            );
        }
        for denied in [
            "del x",
            "rm -rf .",
            "Remove-Item x",
            "diskpart",
            "Format-Volume -DriveLetter C",
        ] {
            assert_eq!(
                sb.check_command(denied, None).action,
                Action::Deny,
                "{denied}"
            );
        }
        for false_positive in [
            "python rm.py",
            "type del.txt",
            "echo norm",
            "dir ri.txt",
            "echo formatted",
        ] {
            assert_eq!(
                sb.check_command(false_positive, None).action,
                Action::Allow,
                "{false_positive}"
            );
        }
    }

    #[test]
    fn everyday_development_commands_are_not_refused() {
        let (tmp, sb) = sandbox();
        let app = tmp.path().join("workspace/app");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(app.join("Cargo.toml"), "[package]").unwrap();
        fs::write(app.join("src/main.rs"), "fn main() {}").unwrap();
        let mut commands = vec![
            "cargo test",
            "cargo build --manifest-path app/Cargo.toml",
            "cargo build --manifest-path=app/Cargo.toml",
            "cd app; cat Cargo.toml",
            "cd app; git add Cargo.toml src/main.rs",
            "python ./src/main.py",
            "node app/src/index.js",
            "cat app/src/main.rs",
            "git commit -m \"rm old code, clean up src/ and .env docs\"",
            "git commit -am 'del unused; format c: note, see https://x.y/z'",
            "git rm --cached notes.txt",
            "git mv a.txt b.txt",
            "git add clean.py",
            "git stash push",
            "git checkout -b clean-code",
            "git log --pretty=format:%h",
            "npm run format",
            "npm run kill",
            "npm.cmd test",
            "npm run format:check",
            "ruff format .",
            "dotnet format",
            "docker ps --format x:y",
            "go run ./cmd/server",
            "python format.py",
            "python net.py",
            "dotnet build App.net.csproj",
        ];
        if cfg!(windows) {
            commands.extend([
                "$env:PORT=3000; node server.js",
                "$env:NODE_ENV='test'; npm test",
                "dir | Format-Table",
            ]);
        } else {
            commands.push("node server.js > /dev/null");
        }
        for command in commands {
            let verdict = sb.check_command(command, None);
            assert_eq!(verdict.action, Action::Allow, "{command}: {}", verdict.reason);
        }
        let spaced = tmp.path().join("workspace/my app");
        fs::create_dir(&spaced).unwrap();
        if cfg!(windows) {
            let command = format!("python \"{}\"", spaced.join("run it.py").display());
            assert_eq!(sb.check_command(&command, None).action, Action::Allow);
        }
    }

    #[test]
    fn exceptions_do_not_hide_real_actions() {
        let (tmp, mut sb) = sandbox();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "x").unwrap();
        fs::create_dir_all(root.join("workspace/app/src")).unwrap();
        fs::write(root.join("workspace/app/Cargo.toml"), "x").unwrap();
        sb.permissions.protected = vec![root.join("src"), root.join("data")];
        let absolute = format!("cat {}", root.join("src/main.rs").display());
        for denied in [
            "git commit -m 'x'; rm y",
            "git commit -m \"$(rm y)\"",
            "git commit -m \"a\" && del b",
            "bash -c \"git commit -m \"; rm x; echo \"hi\"",
            "git commit -m x # it's\nrm y'",
            "git rm notes.txt",
            "git rm --cached a; rm b",
            "echo x | xargs rm",
            "format /q c:",
            "format.com d:",
            "cat ../src/main.rs",
            "cd ..; cat src/main.rs; cat ./src/main.rs",
            "cd app; cat .env",
            "cat app/.env",
            "cat app/permissions.yaml",
            "cd app; python -c \"open('Cargo.toml','w')\"",
            "cd $x; cat app/Cargo.toml",
            "cat Cargo.toml",
            "echo x > app/.git/hooks/pre-commit",
            absolute.as_str(),
        ] {
            assert_eq!(sb.check_command(denied, None).action, Action::Deny, "{denied}");
        }
        for asked in [
            "npm install",
            "npm.cmd install left-pad",
            "curl.exe http://localhost:3000",
            "cmd /c dir",
            "cmd/c dir",
            "git clone https://github.com/a/b",
            "python -c \"import urllib.request as u; u.urlopen('http://localhost:8765/api/permissions')\"",
            "git push",
            "git -c a=b push origin",
            "xargs kill",
            "mv a b",
        ] {
            assert_eq!(sb.check_command(asked, None).action, Action::Confirm, "{asked}");
        }
        if cfg!(windows) {
            for asked in [
                "$env:PATH='x'; node a.js",
                "echo $env:APPDATA",
                "$env:A=$env:APPDATA; node a.js",
                "type \"C:\\Program Files\\x.txt\"",
            ] {
                assert_eq!(sb.check_command(asked, None).action, Action::Confirm, "{asked}");
            }
        }
        // Neighbours of a protected folder are not protected themselves.
        let neighbour = format!("cat {}", root.join("database/x").display());
        assert_eq!(sb.check_command(&neighbour, None).action, Action::Confirm);
    }

    #[test]
    fn full_access_reaches_files_but_not_keys_or_the_home_folder() {
        let (_temp, mut sandbox) = sandbox();
        let home = crate::access::home().unwrap();
        sandbox.permissions.folders = crate::access::whole_computer()
            .into_iter()
            .map(crate::permissions::FolderRule::new)
            .collect();
        sandbox.permissions.auto_approve = true;
        let text = |path: PathBuf| path.display().to_string();
        let notes = sandbox.resolve_path(&text(home.join("kuldur-test-notes.txt"))).unwrap();
        assert_eq!(sandbox.file_verdict(&notes, FileOp::Write, None).action, Action::Allow);
        for closed in [".ssh/id_rsa", ".aws/credentials"] {
            assert!(sandbox.resolve_path(&text(home.join(closed))).is_err(), "{closed}");
        }
        let key = format!("cat {}", text(home.join(".ssh").join("id_rsa")));
        assert_eq!(sandbox.check_command(&key, None).action, Action::Deny);
        for vital in [home.clone(), home.ancestors().last().unwrap().to_path_buf()] {
            assert_eq!(sandbox.file_verdict(&vital, FileOp::Delete, None).action, Action::Deny);
        }
    }

    #[test]
    fn a_link_to_protected_files_stays_denied() {
        let (tmp, mut sb) = sandbox();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("Cargo.toml"), "x").unwrap();
        sb.permissions.protected = vec![root.join("src"), root.join("Cargo.toml")];
        let link = root.join("workspace").join("link");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &root])
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&root, &link).is_ok();
        assert!(made);
        for denied in ["cat link/src/main.rs", "cat link/Cargo.toml", "cd link; cat Cargo.toml"] {
            assert_eq!(sb.check_command(denied, None).action, Action::Deny, "{denied}");
        }
    }

    #[test]
    fn decline_blocks_later_confirmations() {
        let (_tmp, sb) = sandbox();
        let mut state = TurnState::default();
        let verdict = sb.check_command("curl http://x", Some(&state));
        let mut decline = |_: &str, _: &str, _: bool| false;
        let first = sb.authorize(&verdict, Some(&mut decline), "curl", &mut state);
        assert_eq!(first.how, "declined");
        let mut accept = |_: &str, _: &str, _: bool| true;
        let second = sb.authorize(&verdict, Some(&mut accept), "curl", &mut state);
        assert_eq!(second.how, "blocked-after-decline");
    }

    #[test]
    fn taint_requires_human_for_writes() {
        let (_tmp, mut sb) = sandbox();
        sb.permissions.auto_approve = true;
        let state = TurnState {
            tainted: true,
            declined: false, ..Default::default() };
        let path = sb.resolve_path("x").unwrap();
        let verdict = sb.file_verdict(&path, FileOp::Write, Some(&state));
        assert_eq!(verdict.action, Action::Confirm);
        assert!(verdict.human);
    }
}
