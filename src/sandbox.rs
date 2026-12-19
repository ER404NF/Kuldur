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
                auto_approve: false,
                protected: Vec::new(),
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
                let pattern = format!(r"(?i)(^|[^\w-]){}($|[^\w])", regex::escape(&name));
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
        if !self.inside(&resolved) {
            bail!("path is outside the allowed directories: {raw}");
        }
        Ok(resolved)
    }

    pub fn is_path_allowed(&self, path: &str) -> bool {
        self.resolve_path(path).is_ok()
    }

    pub fn file_verdict(&self, path: &Path, op: FileOp, state: Option<&TurnState>) -> Verdict {
        let Some(folder) = self.permissions.folder_for(path) else {
            return Verdict::deny("path is not in any folder you gave the agent access to");
        };
        let level = folder.level(op);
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
            return Verdict::human(format!("{op} after reading untrusted web content"));
        }
        Verdict::allow()
    }

    pub fn check_command(&self, command: &str, state: Option<&TurnState>) -> Verdict {
        let command = command.trim();
        if command.is_empty() {
            return Verdict::deny("empty command");
        }
        let hard_denies = [
            r"(?i)\bformat-volume\b",
            r"(?i)\bdiskpart\b",
            r"(?i)\bbcdedit\b",
            r"(?i)\bcipher\s+/w\b",
            r"(?i)\bformat\s+[a-z]:",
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
        let lower = command.to_ascii_lowercase().replace('/', "\\");
        let protected_name = Regex::new(r#"(?i)(?:^|[\s'"\\/])(?:permissions\.ya?ml|config\.ya?ml|\.env|cargo\.toml|cargo\.lock)(?:$|[\s'";&|])|(?:^|[\\/])(?:backend|src|logs|\.git[\\/]hooks)[\\/]"#).unwrap();
        let absolute_protected =
            self.permissions.protected.iter().any(|p| {
                lower.contains(&p.to_string_lossy().to_ascii_lowercase().replace('/', "\\"))
            });
        if protected_name.is_match(command) || absolute_protected {
            return Verdict::deny(format!(
                "the command names Kuldur's own settings, code or logs; {SETTINGS_ERROR}"
            ));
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
            let danger = Regex::new(r"(?i)\bgit\b[^\n;|&]*?(?:\bpush\b|\breset\s+--hard\b|\bclean\b|\brebase\b|\bfilter-branch\b|\bbranch\s+-D\b|--force\b|\s-f\b)").unwrap();
            if danger.is_match(command) {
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
        if self.confirm_risky {
            for (name, rx) in &self.risky {
                if rx.is_match(command) {
                    return Verdict::confirm(format!("risky command: '{name}'"));
                }
            }
        }
        if self.permissions.terminal == Level::Ask {
            return Verdict::confirm("terminal is set to ask");
        }
        if state.is_some_and(|s| s.tainted) && !is_readonly(command) {
            return Verdict::human("command after reading untrusted web content");
        }
        Verdict::allow()
    }

    fn outside_reference(&self, command: &str) -> Option<String> {
        if cfg!(windows) {
            let abs = Regex::new(r#"(?i)[a-z]:[\\/][^\s\"'|;&<>]*|\\\\[^\s\"'|;&<>]+"#).unwrap();
            for found in abs.find_iter(command) {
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
            if home.is_match(command) {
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
            tmp.path().join("workspace/a/b.txt")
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
            declined: false,
        };
        let path = sb.resolve_path("x").unwrap();
        let verdict = sb.file_verdict(&path, FileOp::Write, Some(&state));
        assert_eq!(verdict.action, Action::Confirm);
        assert!(verdict.human);
    }
}
