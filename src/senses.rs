//! Kuldur's eyes and ears, used by the browser and by files the owner gives it.
//!
//! Seeing: screenshots, picture files and video frames go to a small local
//! vision model (Ollama), which describes them in words for the agent.
//! Hearing: a video's sound is recorded in the page and turned into text by
//! the same whisper.cpp Kuldur uses for dictation. Everything stays on this
//! machine.

use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use crate::config::Config;

/// The vision model Kuldur suggests: small enough to sit beside other apps.
pub const VISION_MODEL: &str = "qwen3-vl:4b-instruct";
pub const VISION_GIGABYTES: f64 = 3.3;

/// Names of models that can look at pictures.
fn sees(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["-vl", "vl:", "vision", "llava", "gemma3", "minicpm-v", "moondream", "granite3.2-vision", "mistral-small3"]
        .iter()
        .any(|mark| name.contains(mark))
}

fn config() -> Result<Config, String> {
    Config::load(None).map_err(|e| format!("could not read Kuldur's settings: {e}"))
}

/// The vision model to use: the suggested one if installed, else any installed model that sees.
pub async fn vision_model() -> Result<(Config, String), String> {
    let config = config()?;
    if config.backend != "ollama" {
        return Err("seeing needs Ollama; this Kuldur uses a llama.cpp server".into());
    }
    let installed = crate::setup::installed_models(&config.ollama_host)
        .await
        .ok_or("Ollama is not running, so Kuldur cannot see right now")?;
    if let Ok(chosen) = std::env::var("KULDUR_VISION_MODEL")
        && crate::setup::has_model(&installed, &chosen)
    {
        return Ok((config, chosen));
    }
    if crate::setup::has_model(&installed, VISION_MODEL) {
        return Ok((config, VISION_MODEL.to_string()));
    }
    match installed.into_iter().find(|name| sees(name)) {
        Some(name) => Ok((config, name)),
        None => Err(format!(
            "Kuldur has no vision model, so it cannot see. The owner can download {VISION_MODEL} ({VISION_GIGABYTES} GB) in Settings > Setup (optional item \"Seeing\")."
        )),
    }
}

/// Ask the vision model about one or more pictures (base64 JPEG or PNG).
pub async fn look(images: &[String], prompt: &str) -> Result<String, String> {
    look_for(images, prompt, 700).await
}

/// Like `look`, with a limit on the length of the answer in tokens.
pub async fn look_for(images: &[String], prompt: &str, max_tokens: u32) -> Result<String, String> {
    let (config, model) = vision_model().await?;
    let client = crate::http_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let body = json!({
        "model": model,
        "stream": false,
        // Unload soon after, so the model does not hold memory other apps need.
        "keep_alive": "2m",
        "messages": [{"role": "user", "content": prompt, "images": images}],
        "options": {"temperature": 0.2, "num_predict": max_tokens, "num_ctx": 8192},
    });
    let reply: Value = client
        .post(format!("{}/api/chat", config.ollama_host.trim_end_matches('/')))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("the vision model did not answer: {e}"))?
        .json()
        .await
        .map_err(|e| format!("the vision model gave a bad answer: {e}"))?;
    if let Some(error) = reply.get("error").and_then(Value::as_str) {
        return Err(format!("vision model: {error}"));
    }
    let text = reply.pointer("/message/content").and_then(Value::as_str).unwrap_or("").trim();
    // Some models think out loud first; keep only the answer.
    let text = text.rsplit("</think>").next().unwrap_or(text).trim();
    if text.is_empty() {
        return Err("the vision model returned nothing".into());
    }
    Ok(text.to_string())
}

/// Speech in a recording (base64 WAV) as text, with whisper.cpp.
pub async fn hear(wav_base64: &str) -> Result<String, String> {
    let root = crate::runtime_root();
    let whisper = crate::voice::Whisper::locate(&root).ok_or("the speech program (whisper) is not installed")?;
    let wav = base64::engine::general_purpose::STANDARD
        .decode(wav_base64)
        .map_err(|e| format!("bad recording: {e}"))?;
    whisper
        .transcribe(&wav, &root.join("data").join("tmp"))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::sees;

    #[test]
    fn knows_vision_models_by_name() {
        assert!(sees("qwen3-vl:4b-instruct"));
        assert!(sees("qwen2.5vl:3b"));
        assert!(sees("llava:7b"));
        assert!(sees("gemma3:4b"));
        assert!(!sees("huihui_ai/qwen3-abliterated:8b"));
        assert!(!sees("nomic-embed-text:latest"));
    }
}
