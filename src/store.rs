//! Owner data: projects and chat sessions, stored as JSON under `data/`.
//! The agent has no tool for this folder and it is a protected path.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The message box puts this between the owner's words and the attached paths.
pub const ATTACHED: &str = "\n\nRead the attached files (use read_document, look_at_image or watch_media):";

const DEFAULT_TITLE: &str = "New chat";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub instructions: String,
}

/// One visible item in a conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// "user", "assistant", "activity" or "error".
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub updated: u64,
    #[serde(default)]
    pub transcript: Vec<Entry>,
    /// Model-facing history, kept so a reopened chat keeps its context.
    #[serde(default)]
    pub history: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMeta {
    pub id: String,
    pub title: String,
    pub project_id: Option<String>,
    pub updated: u64,
}

pub struct Store {
    root: PathBuf,
    lock: Mutex<()>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Ids come from the browser and become file names, so only real UUIDs pass.
fn checked_id(id: &str) -> Result<&str> {
    Uuid::parse_str(id).map_err(|_| anyhow!("invalid id"))?;
    Ok(id)
}

fn clean_name(value: &str, what: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 120 {
        bail!("{what} must be 1-120 characters");
    }
    Ok(value.to_string())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("no parent folder")?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)?;
    Ok(())
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lock: Mutex::new(()),
        }
    }

    fn chat_path(&self, id: &str) -> Result<PathBuf> {
        Ok(self
            .root
            .join("chats")
            .join(format!("{}.json", checked_id(id)?)))
    }

    fn projects_path(&self) -> PathBuf {
        self.root.join("projects.json")
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        match fs::read(self.projects_path()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("projects.json is damaged")?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    fn save_projects(&self, projects: &[Project]) -> Result<()> {
        write_atomic(&self.projects_path(), &serde_json::to_vec_pretty(projects)?)
    }

    pub fn create_project(&self, name: &str) -> Result<Project> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        let mut projects = self.projects()?;
        let project = Project {
            id: Uuid::new_v4().to_string(),
            name: clean_name(name, "project name")?,
            instructions: String::new(),
        };
        projects.push(project.clone());
        self.save_projects(&projects)?;
        Ok(project)
    }

    pub fn update_project(&self, id: &str, name: &str, instructions: &str) -> Result<Project> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        if instructions.chars().count() > 4_000 {
            bail!("project instructions are limited to 4000 characters");
        }
        let mut projects = self.projects()?;
        let project = projects
            .iter_mut()
            .find(|p| p.id == id)
            .context("no such project")?;
        project.name = clean_name(name, "project name")?;
        project.instructions = instructions.trim().to_string();
        let updated = project.clone();
        self.save_projects(&projects)?;
        Ok(updated)
    }

    /// Delete a project. Its chats are kept and become unassigned.
    pub fn delete_project(&self, id: &str) -> Result<()> {
        let metas = self.chats()?;
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        let mut projects = self.projects()?;
        projects.retain(|p| p.id != id);
        self.save_projects(&projects)?;
        for meta in metas.iter().filter(|m| m.project_id.as_deref() == Some(id)) {
            let mut chat = self.chat(&meta.id)?;
            chat.project_id = None;
            self.write_chat(&chat)?;
        }
        Ok(())
    }

    /// Newest first. Damaged files are skipped rather than hiding every chat.
    pub fn chats(&self) -> Result<Vec<ChatMeta>> {
        let entries = match fs::read_dir(self.root.join("chats")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut chats: Vec<ChatMeta> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_slice::<Chat>(&fs::read(e.path()).ok()?).ok())
            .map(|c| ChatMeta {
                id: c.id,
                title: c.title,
                project_id: c.project_id,
                updated: c.updated,
            })
            .collect();
        chats.sort_by_key(|a| std::cmp::Reverse(a.updated));
        Ok(chats)
    }

    pub fn chat(&self, id: &str) -> Result<Chat> {
        let bytes = fs::read(self.chat_path(id)?).context("no such chat")?;
        serde_json::from_slice(&bytes).context("chat file is damaged")
    }

    fn write_chat(&self, chat: &Chat) -> Result<()> {
        write_atomic(&self.chat_path(&chat.id)?, &serde_json::to_vec(chat)?)
    }

    pub fn create_chat(&self, project_id: Option<String>) -> Result<Chat> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        if let Some(id) = &project_id
            && !self.projects()?.iter().any(|p| &p.id == id)
        {
            bail!("no such project");
        }
        let chat = Chat {
            id: Uuid::new_v4().to_string(),
            title: DEFAULT_TITLE.into(),
            project_id,
            updated: now(),
            transcript: Vec::new(),
            history: Vec::new(),
        };
        self.write_chat(&chat)?;
        Ok(chat)
    }

    /// Persist the result of a turn. A chat deleted meanwhile stays deleted.
    /// The title and project are taken from disk so a rename is not undone.
    pub fn save_turn(&self, chat: &Chat) -> Result<()> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        let Ok(current) = self.chat(&chat.id) else {
            return Ok(());
        };
        let mut chat = chat.clone();
        chat.title = current.title;
        chat.project_id = current.project_id;
        if chat.title == DEFAULT_TITLE
            && let Some(first) = chat.transcript.iter().find(|e| e.kind == "user")
        {
            let words = first.text.split(ATTACHED.trim_start()).next().unwrap_or_default();
            let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
            chat.title = line.chars().take(48).collect();
        }
        chat.updated = now();
        self.write_chat(&chat)
    }

    pub fn rename_chat(&self, id: &str, title: &str) -> Result<()> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        let mut chat = self.chat(id)?;
        chat.title = clean_name(title, "title")?;
        self.write_chat(&chat)
    }

    /// Like every other delete in Kuldur, this goes to the Recycle Bin/Trash.
    pub fn delete_chat(&self, id: &str) -> Result<()> {
        let _guard = self.lock.lock().map_err(|_| anyhow!("store poisoned"))?;
        let path = self.chat_path(id)?;
        trash::delete(&path).context("could not move the chat to the Recycle Bin/Trash")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn chats_and_projects_round_trip() {
        let tmp = tempdir().unwrap();
        let store = Store::new(tmp.path().join("data"));
        assert!(store.chats().unwrap().is_empty());
        let project = store.create_project(" Kuldur ").unwrap();
        assert_eq!(project.name, "Kuldur");
        let mut chat = store.create_chat(Some(project.id.clone())).unwrap();
        chat.transcript.push(Entry {
            kind: "user".into(),
            text: format!("  Fix   the\nbug {ATTACHED}\n- attachments/x/a.pdf"),
        });
        store.save_turn(&chat).unwrap();
        assert_eq!(store.chats().unwrap()[0].title, "Fix the bug");
        store.rename_chat(&chat.id, "Bug").unwrap();
        store.save_turn(&chat).unwrap();
        assert_eq!(store.chat(&chat.id).unwrap().title, "Bug");
        store.delete_project(&project.id).unwrap();
        assert_eq!(store.chat(&chat.id).unwrap().project_id, None);
    }

    #[test]
    fn ids_cannot_escape_the_data_folder() {
        let tmp = tempdir().unwrap();
        let store = Store::new(tmp.path());
        for bad in ["../config/permissions", "a", ""] {
            assert!(store.chat(bad).is_err());
            assert!(store.delete_chat(bad).is_err());
        }
        assert!(store.create_chat(Some("missing".into())).is_err());
    }
}
