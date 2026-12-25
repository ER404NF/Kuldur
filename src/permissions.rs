use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value as JsonValue, json};
use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const SETTINGS_ERROR: &str = "you cannot change your own settings or permissions. Only the user can, from outside the agent. Tell the user what you need and why.";

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Off,
    Ask,
    Allow,
}

impl Level {
    fn parse(value: Option<&Value>, default: Level) -> Result<Self> {
        match value {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(false)) => Ok(Level::Off),
            Some(Value::Bool(true)) => {
                bail!("permission level `on`/`true` is ambiguous; write ask or allow")
            }
            Some(Value::String(v)) => match v.trim().to_ascii_lowercase().as_str() {
                "off" => Ok(Level::Off),
                "ask" => Ok(Level::Ask),
                "allow" => Ok(Level::Allow),
                _ => bail!("permission level must be off, ask, or allow; got {v:?}"),
            },
            Some(other) => bail!("permission level must be off, ask, or allow; got {other:?}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FolderRule {
    pub path: PathBuf,
    pub read: Level,
    pub write: Level,
    pub delete: Level,
}

impl FolderRule {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            read: Level::Allow,
            write: Level::Allow,
            delete: Level::Ask,
        }
    }
    pub fn level(&self, op: FileOp) -> Level {
        match op {
            FileOp::Read => self.read,
            FileOp::Write => self.write,
            FileOp::Delete => self.delete,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    Read,
    Write,
    Delete,
}

impl std::fmt::Display for FileOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct TurnState {
    pub declined: bool,
    pub tainted: bool,
    /// Desktop programs the owner approved for this job, and what was seen there.
    pub desktop: crate::desktop::Job,
}

#[derive(Debug, Clone)]
pub struct Permissions {
    pub folders: Vec<FolderRule>,
    pub terminal: Level,
    pub git: Level,
    pub web: Level,
    pub downloads: Level,
    /// Seeing and using the owner's programs. Off unless the owner turns it on.
    pub desktop: Level,
    pub auto_approve: bool,
    pub protected: Vec<PathBuf>,
    /// Keys, password stores and browser profiles; closed below any wider rule.
    pub private: Vec<PathBuf>,
    pub source: PathBuf,
    pub(crate) original: Option<Vec<u8>>,
    pub(crate) digest: Option<String>,
}

fn yaml_get<'a>(map: &'a Mapping, key: &str) -> Option<&'a Value> {
    map.get(Value::String(key.into()))
}

fn expand_home(value: &str) -> PathBuf {
    if (value == "~" || value.starts_with("~/") || value.starts_with("~\\"))
        && let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
    {
        return PathBuf::from(home).join(
            value
                .trim_start_matches('~')
                .trim_start_matches(['/', '\\']),
        );
    }
    PathBuf::from(value)
}

pub(crate) fn normalized(path: &Path) -> String {
    let text = path
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string();
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

pub(crate) fn contains_path(base: &Path, candidate: &Path) -> bool {
    let base = normalized(base);
    let candidate = normalized(candidate);
    candidate == base || candidate.starts_with(&(base + "\\"))
}

fn stable_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Permissions {
    pub fn load(
        path: &Path,
        root: &Path,
        workspace: &Path,
        extra_dirs: &[PathBuf],
    ) -> Result<Self> {
        let original = if path.exists() {
            Some(fs::read(path)?)
        } else {
            None
        };
        let raw: Value = match &original {
            Some(bytes) => serde_yaml_ng::from_slice(bytes).context("invalid permissions YAML")?,
            None => Value::Mapping(Mapping::new()),
        };
        let top = raw
            .as_mapping()
            .ok_or_else(|| anyhow!("permissions YAML must be an object"))?;
        let areas = yaml_get(top, "areas").and_then(Value::as_mapping);
        let area =
            |name: &str, default| Level::parse(areas.and_then(|m| yaml_get(m, name)), default);
        let mut folders = Vec::new();
        if let Some(seq) = yaml_get(top, "folders").and_then(Value::as_sequence) {
            for item in seq {
                let map = item
                    .as_mapping()
                    .ok_or_else(|| anyhow!("each folder rule must be an object"))?;
                let text = yaml_get(map, "path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("folder rule requires path"))?;
                let p = expand_home(text);
                let p = if p.is_absolute() { p } else { root.join(p) };
                folders.push(FolderRule {
                    path: stable_path(&p),
                    read: Level::parse(yaml_get(map, "read"), Level::Allow)?,
                    write: Level::parse(yaml_get(map, "write"), Level::Allow)?,
                    delete: Level::parse(yaml_get(map, "delete"), Level::Ask)?,
                });
            }
        }
        if folders.is_empty() {
            for item in std::iter::once(workspace.to_path_buf()).chain(extra_dirs.iter().cloned()) {
                let item = stable_path(&item);
                if !folders
                    .iter()
                    .any(|f| normalized(&f.path) == normalized(&item))
                {
                    folders.push(FolderRule::new(item));
                }
            }
        }
        let mut protected: Vec<PathBuf> = [
            "config",
            "backend",
            "data",
            "tools",
            "frontend",
            "logs",
            ".env",
            ".git/hooks",
            "src",
            "Cargo.toml",
            "Cargo.lock",
        ]
        .iter()
        .map(|p| stable_path(&root.join(p)))
        .collect();
        // With wide access the program itself must stay out of reach as well.
        if let Ok(program) = std::env::current_exe() {
            let program = stable_path(&program);
            // Inside a macOS app the launcher script sits beside it.
            let bundle = program.parent().filter(|dir| dir.ends_with("Contents/MacOS"));
            protected.push(bundle.map(Path::to_path_buf).unwrap_or(program));
        }
        let digest = original.as_ref().map(sha256_hex);
        Ok(Self {
            folders,
            terminal: area("terminal", Level::Allow)?,
            git: area("git", Level::Allow)?,
            web: area("web", Level::Ask)?,
            downloads: area("downloads", Level::Ask)?,
            desktop: area("desktop", Level::Off)?,
            auto_approve: yaml_get(top, "auto_approve")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            protected,
            private: crate::access::private_places(),
            source: path.to_path_buf(),
            original,
            digest,
        })
    }

    pub fn verify_unchanged(&self, audit: Option<&AuditLog>) -> Result<()> {
        let now = if self.source.exists() {
            fs::read(&self.source).ok().map(sha256_hex)
        } else {
            None
        };
        if now == self.digest {
            return Ok(());
        }
        let restored = match &self.original {
            Some(bytes) => fs::write(&self.source, bytes).is_ok(),
            None => !self.source.exists() || fs::remove_file(&self.source).is_ok(),
        };
        if let Some(audit) = audit {
            audit.record(json!({"event":"tamper", "file":self.source, "restored":restored}));
        }
        bail!(
            "the permissions file was modified while running (restored from memory). Refusing this action. {SETTINGS_ERROR}"
        )
    }

    pub fn is_protected(&self, path: &Path) -> bool {
        self.protected.iter().any(|base| contains_path(base, path))
    }

    /// Whether deleting or moving `path` would take the home folder, Kuldur
    /// itself or a private place with it.
    pub fn holds_vital(&self, path: &Path) -> bool {
        crate::access::home()
            .iter()
            .chain(&self.protected)
            .chain(self.private.iter().filter(|place| place.exists()))
            .any(|vital| contains_path(path, vital))
    }

    pub fn is_private(&self, path: &Path) -> bool {
        crate::access::is_private(&self.private, self.folders.iter().map(|f| f.path.as_path()), path)
    }

    pub fn folder_for(&self, path: &Path) -> Option<&FolderRule> {
        self.folders
            .iter()
            .filter(|f| contains_path(&f.path, path))
            .max_by_key(|f| normalized(&f.path).len())
    }

    pub fn summary(&self) -> String {
        let mut lines = vec![
            format!("auto_approve: {}", self.auto_approve),
            format!(
                "terminal: {:?}   git: {:?}   web: {:?}   downloads: {:?}   desktop: {:?}",
                self.terminal, self.git, self.web, self.downloads, self.desktop
            ),
            "folders:".into(),
        ];
        lines.extend(self.folders.iter().map(|f| {
            format!(
                "  {}  read={:?} write={:?} delete={:?}",
                f.path.display(),
                f.read,
                f.write,
                f.delete
            )
        }));
        lines.join("\n")
    }
}

#[derive(Debug, Clone)]
pub struct AuditLog {
    directory: PathBuf,
    session: String,
    lock: Arc<Mutex<()>>,
}

impl AuditLog {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            session: Uuid::new_v4().simple().to_string()[..8].into(),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn summarize_args(args: &JsonValue) -> JsonValue {
        let Some(map) = args.as_object() else {
            return json!({"_": args.to_string().chars().take(100).collect::<String>()});
        };
        let mut out = BTreeMap::new();
        for (key, value) in map {
            if matches!(key.as_str(), "content" | "old" | "new")
                && let Some(text) = value.as_str()
            {
                out.insert(key.clone(), json!({"len":text.len(), "sha256":sha256_hex(text.as_bytes())[..10].to_string()}));
                continue;
            }
            let sanitized = if value.is_number() || value.is_boolean() || value.is_null() {
                value.clone()
            } else {
                JsonValue::String(
                    value
                        .as_str()
                        .unwrap_or(&value.to_string())
                        .chars()
                        .take(300)
                        .collect(),
                )
            };
            out.insert(key.clone(), sanitized);
        }
        serde_json::to_value(out).unwrap_or(JsonValue::Null)
    }

    pub fn record(&self, mut event: JsonValue) {
        let Ok(_guard) = self.lock.lock() else {
            return;
        };
        let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let Some(map) = event.as_object_mut() else {
            return;
        };
        let (date, clock) = utc_date_time(elapsed.as_secs());
        map.insert("ts".into(), json!(format!("{date}T{clock}Z")));
        map.insert("session".into(), json!(self.session));
        if fs::create_dir_all(&self.directory).is_err() {
            return;
        }
        let path = self
            .directory
            .join(format!("audit-{}.jsonl", date.replace('-', "")));
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{}", event);
        }
    }
}

/// Convert Unix seconds to a UTC ("YYYY-MM-DD", "HH:MM:SS") pair without a date crate.
fn utc_date_time(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{:02}:{:02}:{:02}", rem / 3_600, rem % 3_600 / 60, rem % 60),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn utc_formatting_matches_known_dates() {
        assert_eq!(utc_date_time(0), ("1970-01-01".into(), "00:00:00".into()));
        assert_eq!(
            utc_date_time(1_709_164_800 + 3_661),
            ("2024-02-29".into(), "01:01:01".into())
        );
        assert_eq!(utc_date_time(1_796_000_000).0, "2026-11-30");
    }

    fn layout() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("project");
        let workspace = root.join("workspace");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        // macOS reaches its temporary folder through a link.
        let (root, workspace) = (stable_path(&root), stable_path(&workspace));
        let file = root.join("config/permissions.yaml");
        (tmp, root, workspace, file)
    }

    #[test]
    fn safe_defaults_and_rust_sources_are_protected() {
        let (_tmp, root, workspace, file) = layout();
        let perms = Permissions::load(&file, &root, &workspace, &[]).unwrap();
        assert!(!perms.auto_approve);
        assert_eq!(perms.desktop, Level::Off);
        assert_eq!(
            perms.folder_for(&workspace.join("x")).unwrap().delete,
            Level::Ask
        );
        assert!(perms.is_protected(&root.join("src/main.rs")));
        assert!(perms.is_protected(&root.join("Cargo.toml")));
    }

    #[test]
    fn parses_levels_and_most_specific_folder() {
        let (_tmp, root, workspace, file) = layout();
        fs::create_dir_all(workspace.join("locked")).unwrap();
        fs::write(&file, format!("areas: {{terminal: allow, git: ask}}\nfolders:\n  - {{path: '{}', read: allow, write: allow, delete: ask}}\n  - {{path: '{}', read: allow, write: off, delete: off}}\n", workspace.display(), workspace.join("locked").display())).unwrap();
        let perms = Permissions::load(&file, &root, &workspace, &[]).unwrap();
        assert_eq!(
            perms.folder_for(&workspace.join("locked/x")).unwrap().write,
            Level::Off
        );
        assert_eq!(
            perms.folder_for(&workspace.join("ok")).unwrap().write,
            Level::Allow
        );
        assert_eq!(perms.git, Level::Ask);
        // A file written before desktop control existed must not switch it on.
        assert_eq!(perms.desktop, Level::Off);
    }

    #[test]
    fn rejects_yaml_true_as_ambiguous() {
        let (_tmp, root, workspace, file) = layout();
        fs::write(&file, "folders:\n  - {path: x, write: true}\n").unwrap();
        assert!(
            Permissions::load(&file, &root, &workspace, &[])
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
    }

    #[test]
    fn restores_tampered_file() {
        let (_tmp, root, workspace, file) = layout();
        fs::write(&file, "auto_approve: false\n").unwrap();
        let perms = Permissions::load(&file, &root, &workspace, &[]).unwrap();
        fs::write(&file, "auto_approve: true\n").unwrap();
        assert!(perms.verify_unchanged(None).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "auto_approve: false\n");
        assert!(perms.verify_unchanged(None).is_ok());
    }

    #[test]
    fn removes_permissions_file_created_after_safe_default_load() {
        let (_tmp, root, workspace, file) = layout();
        let perms = Permissions::load(&file, &root, &workspace, &[]).unwrap();
        fs::write(&file, "auto_approve: true\n").unwrap();
        assert!(perms.verify_unchanged(None).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn audit_failure_does_not_crash() {
        let tmp = tempdir().unwrap();
        let parent = tmp.path().join("file.txt");
        fs::write(&parent, "x").unwrap();
        AuditLog::new(parent.join("sub")).record(json!({"event":"test"}));
    }

    #[test]
    fn audit_hides_content() {
        let tmp = tempdir().unwrap();
        let args = json!({"path":"x", "content":"TOP-SECRET"});
        let summary = AuditLog::summarize_args(&args);
        assert_eq!(summary["content"]["len"], 10);
        assert!(!summary.to_string().contains("TOP-SECRET"));
        let log = AuditLog::new(tmp.path().to_path_buf());
        log.record(json!({"event":"test"}));
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
