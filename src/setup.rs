//! First-run setup: finds missing models and downloads them when the owner asks.
//! Nothing here runs on its own; every download starts from an owner click or
//! the `--setup` command.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    config::Config,
    models::{Prefs, SUGGESTIONS},
};

const WHISPER_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin";
const WHISPER_BYTES: u64 = 147_951_465;
const WHISPER_SHA256: &str = "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: &'static str,
    pub label: String,
    pub size: String,
    pub installed: bool,
    /// False when Kuldur cannot fetch it itself.
    pub downloadable: bool,
    /// Kuldur works without it; the owner decides whether to download it.
    pub optional: bool,
    pub note: &'static str,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Job {
    pub id: String,
    pub status: String,
    pub percent: f64,
    pub done: bool,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Jobs(Mutex<Option<Job>>);

impl Jobs {
    pub fn current(&self) -> Option<Job> {
        self.0.lock().ok()?.clone()
    }

    fn set(&self, job: Job) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(job);
        }
    }

    fn update(&self, change: impl FnOnce(&mut Job)) {
        if let Ok(mut slot) = self.0.lock()
            && let Some(job) = slot.as_mut()
        {
            change(job);
        }
    }

    /// Start a download unless one is already running.
    pub fn start(self: &Arc<Self>, id: &str, config: Arc<Config>, root: PathBuf) -> Result<()> {
        if self.current().is_some_and(|j| !j.done) {
            bail!("another download is already running");
        }
        if !matches!(id, "agent-model" | "deep-model" | "embed-model" | "whisper-model" | "vision-model") {
            bail!("unknown setup item");
        }
        if id != "whisper-model" && config.backend != "ollama" {
            bail!("models are managed by the llama.cpp server, not by Kuldur");
        }
        self.set(Job {
            id: id.into(),
            status: "Starting".into(),
            ..Job::default()
        });
        let jobs = self.clone();
        let id = id.to_string();
        let prefs = Prefs::load(&root, &config);
        tokio::spawn(async move {
            let result = match id.as_str() {
                "agent-model" => pull(&jobs, &config.ollama_host, &prefs.balanced).await,
                "deep-model" => pull(&jobs, &config.ollama_host, &prefs.deep).await,
                "embed-model" => pull(&jobs, &config.ollama_host, &config.embed_model).await,
                "vision-model" => pull(&jobs, &config.ollama_host, crate::senses::VISION_MODEL).await,
                _ => whisper_model(&jobs, &whisper_folder(&root)).await,
            };
            jobs.update(|job| {
                job.done = true;
                match result {
                    Ok(()) => {
                        job.percent = 100.0;
                        job.status = "Finished".into();
                    }
                    Err(error) => {
                        job.status = "Failed".into();
                        job.error = Some(error.to_string());
                    }
                }
            });
        });
        Ok(())
    }
}

impl Jobs {
    /// Download any model by name (owner's choice from the Models page).
    pub fn start_pull(self: &Arc<Self>, name: &str, config: Arc<Config>) -> Result<()> {
        crate::models::valid_name(name)?;
        if config.backend != "ollama" {
            bail!("models are managed by the llama.cpp server, not by Kuldur");
        }
        if self.current().is_some_and(|j| !j.done) {
            bail!("another download is already running");
        }
        self.set(Job {
            id: format!("model:{name}"),
            status: "Starting".into(),
            ..Job::default()
        });
        let jobs = self.clone();
        let name = name.to_string();
        tokio::spawn(async move {
            let result = pull(&jobs, &config.ollama_host, &name).await;
            jobs.update(|job| {
                job.done = true;
                match result {
                    Ok(()) => {
                        job.percent = 100.0;
                        job.status = "Finished".into();
                    }
                    Err(error) => {
                        job.status = "Failed".into();
                        job.error = Some(error.to_string());
                    }
                }
            });
        });
        Ok(())
    }
}

/// Remove a model from Ollama's disk store.
pub async fn delete_model(host: &str, name: &str) -> Result<()> {
    crate::models::valid_name(name)?;
    let response = http(Duration::from_secs(30))?
        .delete(format!("{}/api/delete", host.trim_end_matches('/')))
        .json(&json!({"model": name}))
        .send()
        .await
        .context("Ollama is not running")?;
    if !response.status().is_success() {
        bail!("Ollama could not remove it: {}", response.text().await.unwrap_or_default().chars().take(200).collect::<String>());
    }
    Ok(())
}

pub fn whisper_folder(root: &Path) -> PathBuf {
    root.join("tools").join("whisper")
}

fn http(timeout: Duration) -> Result<reqwest::Client> {
    Ok(crate::http_builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(timeout)
        .build()?)
}

pub async fn installed_models(host: &str) -> Option<Vec<String>> {
    let client = http(Duration::from_secs(3)).ok()?;
    let body: Value = client
        .get(format!("{}/api/tags", host.trim_end_matches('/')))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    Some(
        body.get("models")?
            .as_array()?
            .iter()
            .filter_map(|m| m.get("name")?.as_str().map(str::to_string))
            .collect(),
    )
}

pub fn has_model(installed: &[String], wanted: &str) -> bool {
    let wanted = wanted.strip_suffix(":latest").unwrap_or(wanted);
    installed
        .iter()
        .any(|name| name.strip_suffix(":latest").unwrap_or(name) == wanted)
}

#[derive(Debug, Serialize)]
pub struct Status {
    /// None when the backend is not Ollama.
    pub ollama_running: Option<bool>,
    pub items: Vec<Item>,
}

/// Download size of a model Kuldur knows.
fn size_of(model: &str) -> String {
    SUGGESTIONS
        .iter()
        .find(|s| s.name == model)
        .map_or("size unknown".into(), |s| format!("about {} GB", s.gigabytes))
}

pub async fn status(config: &Config, root: &Path) -> Status {
    let mut items = Vec::new();
    let mut running = None;
    if config.backend == "ollama" {
        let models = installed_models(&config.ollama_host).await;
        running = Some(models.is_some());
        let have = models.unwrap_or_default();
        let prefs = Prefs::load(root, config);
        let deep = has_model(&have, &prefs.deep);
        items.push(Item {
            id: "agent-model",
            label: prefs.balanced.clone(),
            size: size_of(&prefs.balanced),
            installed: has_model(&have, &prefs.balanced),
            downloadable: running == Some(true),
            // Kuldur can already chat with the big model alone.
            optional: deep && prefs.deep != prefs.balanced,
            note: "The everyday chat and tool model.",
        });
        if prefs.deep != prefs.balanced {
            items.push(Item {
                id: "deep-model",
                label: prefs.deep.clone(),
                size: size_of(&prefs.deep),
                installed: deep,
                downloadable: running == Some(true),
                optional: true,
                note: "Optional. Better at hard coding, but slow on a small graphics card.",
            });
        }
        items.push(Item {
            id: "embed-model",
            label: config.embed_model.clone(),
            size: "about 0.3 GB".into(),
            installed: has_model(&have, &config.embed_model),
            downloadable: running == Some(true),
            optional: false,
            note: "Used for memory search later.",
        });
        items.push(Item {
            id: "vision-model",
            label: format!("Seeing ({})", crate::senses::VISION_MODEL),
            size: "about 3.3 GB".into(),
            installed: has_model(&have, crate::senses::VISION_MODEL),
            downloadable: running == Some(true),
            optional: true,
            note: "Optional. Lets Kuldur look at web pages and video frames on the Research tab. Without it Kuldur still reads pages and hears videos.",
        });
    }
    let folder = whisper_folder(root);
    items.push(Item {
        id: "whisper-model",
        label: "Speech model (ggml-base.bin)".into(),
        size: "about 0.15 GB".into(),
        installed: folder.join("ggml-base.bin").is_file(),
        downloadable: true,
        optional: false,
        note: "Dictation runs on this machine.",
    });
    let cli = if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    };
    items.push(Item {
        id: "whisper-cli",
        label: "Speech program (whisper-cli)".into(),
        size: "about 2 MB".into(),
        installed: folder.join(cli).is_file(),
        downloadable: false,
        optional: false,
        note: "Ships with the installer; no download is offered here.",
    });
    Status {
        ollama_running: running,
        items,
    }
}

async fn pull(jobs: &Jobs, host: &str, model: &str) -> Result<()> {
    let client = http(Duration::from_secs(300))?;
    let response = client
        .post(format!("{}/api/pull", host.trim_end_matches('/')))
        .json(&json!({"model": model, "stream": true}))
        .send()
        .await
        .context("Ollama is not running. Start it, then try again")?;
    if !response.status().is_success() {
        bail!(
            "Ollama refused the download: {}",
            response.text().await.unwrap_or_default().chars().take(200).collect::<String>()
        );
    }
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::<u8>::new();
    while let Some(chunk) = stream.next().await {
        buffer.extend_from_slice(&chunk.context("the download was interrupted")?);
        while let Some(pos) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buffer.drain(..=pos).collect();
            let Ok(value) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Some(error) = value.get("error").and_then(Value::as_str) {
                bail!("{error}");
            }
            let status = value.get("status").and_then(Value::as_str).unwrap_or("");
            let total = value.get("total").and_then(Value::as_f64).unwrap_or(0.0);
            let done = value.get("completed").and_then(Value::as_f64).unwrap_or(0.0);
            jobs.update(|job| {
                job.status = status.to_string();
                if total > 0.0 {
                    job.percent = (done / total * 100.0).min(99.9);
                }
            });
        }
    }
    Ok(())
}

async fn whisper_model(jobs: &Jobs, folder: &Path) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let target = folder.join("ggml-base.bin");
    let temp = folder.join(".ggml-base.bin.part");
    let client = http(Duration::from_secs(60))?;
    let response = client.get(WHISPER_URL).send().await?.error_for_status()?;
    let mut stream = response.bytes_stream();
    let mut file = std::fs::File::create(&temp)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let outcome: Result<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("the download was interrupted")?;
            std::io::Write::write_all(&mut file, &chunk)?;
            hasher.update(&chunk);
            size += chunk.len() as u64;
            if size > WHISPER_BYTES {
                bail!("the download is larger than expected");
            }
            jobs.update(|job| {
                job.status = "Downloading speech model".into();
                job.percent = (size as f64 / WHISPER_BYTES as f64 * 100.0).min(99.9);
            });
        }
        let digest: String = hasher
            .finalize_reset()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if size != WHISPER_BYTES || digest != WHISPER_SHA256 {
            bail!("the downloaded file failed its integrity check");
        }
        Ok(())
    }
    .await;
    drop(file);
    match outcome {
        Ok(()) => std::fs::rename(&temp, &target).context("could not save the model"),
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// `kuldur --setup`: show what is missing and ask before each download.
pub async fn run_cli(config: Arc<Config>, root: PathBuf) -> Result<()> {
    let jobs = Arc::new(Jobs::default());
    let state = status(&config, &root).await;
    if state.ollama_running == Some(false) {
        println!("Ollama is not running. Install it from https://ollama.com/download and start it.");
    }
    for item in &state.items {
        let mark = if item.installed {
            "ok      "
        } else if item.optional {
            "optional"
        } else {
            "MISSING "
        };
        println!("[{mark}] {} ({})", item.label, item.size);
        if item.installed || !item.downloadable {
            continue;
        }
        print!("Download it now? [y/N] ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !answer.trim().eq_ignore_ascii_case("y") {
            continue;
        }
        jobs.start(item.id, config.clone(), root.clone())?;
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let Some(job) = jobs.current() else { break };
            print!("\r  {} {:.0}%        ", job.status, job.percent);
            std::io::Write::flush(&mut std::io::stdout())?;
            if job.done {
                println!();
                if let Some(error) = job.error {
                    println!("  Failed: {error}");
                }
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_match_with_or_without_latest_tag() {
        let have = vec!["nomic-embed-text:latest".to_string(), "a/b:30b".to_string()];
        assert!(has_model(&have, "nomic-embed-text"));
        assert!(has_model(&have, "a/b:30b"));
        assert!(!has_model(&have, "a/b:7b"));
    }

    #[tokio::test]
    async fn unknown_items_and_second_jobs_are_refused() {
        let jobs = Arc::new(Jobs::default());
        let tmp = tempfile::tempdir().unwrap();
        let config = Arc::new(Config::load(None).unwrap());
        assert!(jobs.start("../etc", config.clone(), tmp.path().into()).is_err());
        jobs.set(Job {
            id: "x".into(),
            ..Job::default()
        });
        assert!(jobs.start("whisper-model", config, tmp.path().into()).is_err());
    }
}
