use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::runtime_root;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub agent_model: String,
    pub coder_model: String,
    pub embed_model: String,
    pub ollama_host: String,
    pub max_context_tokens: usize,
    pub brain_vault: PathBuf,
    pub skills_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub allowed_dirs: Vec<PathBuf>,
    pub confirm_risky: bool,
    pub risky_patterns: Vec<String>,
    pub max_steps: usize,
    pub command_timeout: u64,
    /// How long Ollama keeps an idle model in memory ("30m", or -1 for always).
    pub keep_alive: String,
    /// "ollama" or "llamacpp" (llama-server's OpenAI-style API).
    pub backend: String,
    /// Key for a llama-server started with --api-key. Environment only.
    pub api_key: Option<String>,
    /// Set per turn from the chat's project.
    pub project_instructions: String,
    /// Set for a job that goes on while the owner is away.
    pub work: Option<crate::work::Work>,
}

#[derive(Debug, Default, Deserialize)]
struct RawConfig {
    #[serde(default)]
    models: Models,
    #[serde(default)]
    ollama: Ollama,
    #[serde(default)]
    paths: Paths,
    #[serde(default)]
    safety: Safety,
    #[serde(default)]
    agent: Agent,
}

#[derive(Debug, Default, Deserialize)]
struct Models {
    agent: Option<String>,
    coder: Option<String>,
    embed: Option<String>,
}
#[derive(Debug, Default, Deserialize)]
struct Ollama {
    host: Option<String>,
    max_context_tokens: Option<usize>,
    keep_alive: Option<String>,
    backend: Option<String>,
}
#[derive(Debug, Default, Deserialize)]
struct Paths {
    brain_vault: Option<String>,
    skills_dir: Option<String>,
    workspace_dir: Option<String>,
}
#[derive(Debug, Default, Deserialize)]
struct Safety {
    confirm_risky_commands: Option<bool>,
    #[serde(default)]
    risky_patterns: Vec<String>,
    #[serde(default)]
    allowed_dirs: Vec<String>,
}
#[derive(Debug, Default, Deserialize)]
struct Agent {
    max_steps: Option<usize>,
    command_timeout: Option<u64>,
}

fn rooted(root: &Path, value: impl AsRef<Path>) -> PathBuf {
    let value = value.as_ref();
    if value.is_absolute() {
        value.to_path_buf()
    } else {
        root.join(value)
    }
}

fn env_or(key: &str, fallback: String) -> String {
    env::var(key).unwrap_or(fallback)
}

fn env_bool(key: &str, fallback: bool) -> bool {
    env::var(key)
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(fallback)
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let root = runtime_root();
        let selected = path.map(PathBuf::from).unwrap_or_else(|| {
            let user = root.join("config/config.yaml");
            if user.exists() {
                user
            } else {
                root.join("config/config.example.yaml")
            }
        });
        Self::load_from(&selected, &root)
    }

    pub fn load_from(path: &Path, root: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read configuration {}", path.display()))?;
        let raw: RawConfig = serde_yaml_ng::from_str(&text)
            .with_context(|| format!("invalid YAML in {}", path.display()))?;
        let workspace = rooted(
            root,
            env_or(
                "WORKSPACE_DIR",
                raw.paths
                    .workspace_dir
                    .unwrap_or_else(|| "./workspace".into()),
            ),
        );
        let allowed = if raw.safety.allowed_dirs.is_empty() {
            vec![workspace.clone()]
        } else {
            raw.safety
                .allowed_dirs
                .iter()
                .map(|p| rooted(root, p))
                .collect()
        };
        let backend = env_or(
            "KULDUR_BACKEND",
            raw.ollama.backend.unwrap_or_else(|| "ollama".into()),
        );
        anyhow::ensure!(
            matches!(backend.as_str(), "ollama" | "llamacpp"),
            "backend must be \"ollama\" or \"llamacpp\""
        );
        Ok(Self {
            backend,
            api_key: env::var("KULDUR_MODEL_API_KEY").ok(),
            project_instructions: String::new(),
            work: None,
            agent_model: env_or("AGENT_MODEL", raw.models.agent.unwrap_or_default()),
            coder_model: env_or("CODER_MODEL", raw.models.coder.unwrap_or_default()),
            embed_model: env_or(
                "EMBED_MODEL",
                raw.models
                    .embed
                    .unwrap_or_else(|| "nomic-embed-text".into()),
            ),
            ollama_host: env_or(
                "OLLAMA_HOST",
                raw.ollama
                    .host
                    .unwrap_or_else(|| "http://localhost:11434".into()),
            ),
            max_context_tokens: env_or(
                "MAX_CONTEXT_TOKENS",
                raw.ollama.max_context_tokens.unwrap_or(8192).to_string(),
            )
            .parse()
            .context("MAX_CONTEXT_TOKENS must be a positive integer")?,
            keep_alive: env_or(
                "KULDUR_KEEP_ALIVE",
                raw.ollama.keep_alive.unwrap_or_else(|| "30m".into()),
            ),
            brain_vault: rooted(
                root,
                env_or(
                    "BRAIN_VAULT",
                    raw.paths
                        .brain_vault
                        .unwrap_or_else(|| "./brain/vault".into()),
                ),
            ),
            skills_dir: rooted(
                root,
                env_or(
                    "SKILLS_DIR",
                    raw.paths.skills_dir.unwrap_or_else(|| "./skills".into()),
                ),
            ),
            workspace_dir: workspace,
            allowed_dirs: allowed,
            confirm_risky: env_bool(
                "CONFIRM_RISKY_COMMANDS",
                raw.safety.confirm_risky_commands.unwrap_or(true),
            ),
            risky_patterns: raw.safety.risky_patterns,
            max_steps: raw.agent.max_steps.unwrap_or(40),
            command_timeout: raw.agent.command_timeout.unwrap_or(60),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_defaults_and_rooted_paths() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(
            &path,
            "models:\n  agent: a\n  coder: c\npaths:\n  workspace_dir: work\n",
        )
        .unwrap();
        let cfg = Config::load_from(&path, dir.path()).unwrap();
        assert_eq!(cfg.agent_model, "a");
        assert_eq!(cfg.coder_model, "c");
        assert_eq!(cfg.workspace_dir, dir.path().join("work"));
        assert_eq!(cfg.max_context_tokens, 8192);
        assert_eq!(cfg.max_steps, 40);
        assert!(cfg.confirm_risky);
    }

    #[test]
    fn reads_project_example() {
        let cfg = Config::load(None).unwrap();
        assert_eq!(cfg.agent_model, "huihui_ai/qwen3-abliterated:8b");
        assert_eq!(cfg.coder_model, "huihui_ai/qwen3-coder-abliterated:30b");
        assert_eq!(cfg.max_context_tokens, 8192);
        assert_eq!(cfg.max_steps, 40);
    }
}
