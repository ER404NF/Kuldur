//! Local dictation with whisper.cpp. Audio is written to a temporary file,
//! transcribed on this machine, and deleted.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

pub struct Whisper {
    cli: PathBuf,
    model: PathBuf,
}

impl Whisper {
    /// Find whisper.cpp and a model: environment variables first, then `tools/whisper/`.
    pub fn locate(root: &Path) -> Option<Self> {
        let folder = root.join("tools").join("whisper");
        let exe = if cfg!(windows) {
            "whisper-cli.exe"
        } else {
            "whisper-cli"
        };
        let cli = std::env::var("KULDUR_WHISPER_CLI")
            .map(PathBuf::from)
            .unwrap_or_else(|_| folder.join(exe));
        let model = std::env::var("KULDUR_WHISPER_MODEL")
            .map(PathBuf::from)
            .unwrap_or_else(|_| folder.join("ggml-base.bin"));
        (cli.is_file() && model.is_file()).then_some(Self { cli, model })
    }

    pub async fn transcribe(&self, wav: &[u8], temp_dir: &Path) -> Result<String> {
        check_wav(wav)?;
        std::fs::create_dir_all(temp_dir)?;
        let path = temp_dir.join(format!("{}.wav", Uuid::new_v4()));
        std::fs::write(&path, wav)?;
        let mut command = tokio::process::Command::new(&self.cli);
        command
            .arg("-m")
            .arg(&self.model)
            .arg("-f")
            .arg(&path)
            .args(["-nt", "-np", "-l", "auto"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // no console window
        let output = tokio::time::timeout(Duration::from_secs(600), command.output()).await;
        let _ = std::fs::remove_file(&path);
        let output = output
            .context("transcription timed out")?
            .context("could not start whisper")?;
        if !output.status.success() {
            bail!(
                "whisper failed: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(300)
                    .collect::<String>()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "))
    }
}

fn check_wav(wav: &[u8]) -> Result<()> {
    if wav.len() < 44 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        bail!("audio must be a WAV recording");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_wav_uploads() {
        assert!(check_wav(b"not audio").is_err());
        let mut wav = vec![0u8; 44];
        wav[..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        assert!(check_wav(&wav).is_ok());
    }
}
