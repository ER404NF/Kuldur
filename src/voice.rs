//! Local speech to text with whisper.cpp. A recording is written to a temporary
//! file, transcribed on this machine, and deleted. Live listening uses [`Warm`],
//! which hands the sound over directly and keeps nothing on disk.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

#[derive(Clone)]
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

    /// Speech as plain text.
    pub async fn transcribe(&self, wav: &[u8], temp_dir: &Path) -> Result<String> {
        let text = self.run(wav, temp_dir, &["-nt"]).await?;
        Ok(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// Speech in short lines, each with its time in the recording.
    pub async fn transcribe_timed(&self, wav: &[u8], temp_dir: &Path) -> Result<Vec<Segment>> {
        Ok(parse_segments(&self.run(wav, temp_dir, &[]).await?))
    }

    async fn run(&self, wav: &[u8], temp_dir: &Path, options: &[&str]) -> Result<String> {
        check_wav(wav)?;
        std::fs::create_dir_all(temp_dir)?;
        let file = TempFile(temp_dir.join(format!("{}.wav", Uuid::new_v4())));
        std::fs::write(&file.0, wav)?;
        let mut command = tokio::process::Command::new(&self.cli);
        command
            .arg("-m")
            .arg(&self.model)
            .arg("-f")
            .arg(&file.0)
            .args(["-np", "-l", "auto"])
            .args(options)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // no console window
        let output = tokio::time::timeout(Duration::from_secs(600), command.output())
            .await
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
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Keeps one whisper process ready with its model loaded, waiting for sound on
/// its standard input. whisper-cli handles one recording per process, so the
/// next one is started as soon as one is used, and nobody waits for the model.
pub struct Warm {
    whisper: Whisper,
    language: String,
    ready: Option<tokio::process::Child>,
}

impl Warm {
    pub fn new(whisper: Whisper, language: &str) -> Self {
        let mut warm = Self { whisper, language: language.into(), ready: None };
        warm.ready = warm.start().ok();
        warm
    }

    fn start(&self) -> Result<tokio::process::Child> {
        let mut command = tokio::process::Command::new(&self.whisper.cli);
        command
            .arg("-m")
            .arg(&self.whisper.model)
            // A window of about 10 seconds instead of 30, and no second guesses:
            // several times less work, for pieces that are never longer.
            .args(["-f", "-", "-nt", "-np", "-sns", "-nf", "-ac", "512", "-bs", "1", "-bo", "1", "-t", "4", "-l"])
            .arg(&self.language)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000 | 0x4000); // no console window, below normal priority
        command.spawn().context("could not start whisper")
    }

    /// Text of a short piece of 16 kHz mono sound (at most 10 seconds).
    pub async fn transcribe(&mut self, samples: &[i16]) -> Result<String> {
        let mut bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        // Whisper ignores anything shorter than a second.
        bytes.resize(bytes.len().max(35_200), 0);
        let mut child = match self.ready.take() {
            Some(child) => child,
            None => self.start()?,
        };
        let work = async {
            let mut input = child.stdin.take().context("whisper does not listen")?;
            input.write_all(&crate::media::wav(&bytes)).await.context("whisper stopped")?;
            input.shutdown().await.context("whisper stopped")?;
            drop(input);
            child.wait_with_output().await.context("whisper stopped")
        };
        let output = tokio::time::timeout(Duration::from_secs(30), work).await;
        self.ready = self.start().ok();
        let output = output.context("transcription timed out")??;
        if !output.status.success() {
            bail!("whisper could not read the sound (exit {})", output.status.code().unwrap_or(-1));
        }
        Ok(String::from_utf8_lossy(&output.stdout).split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Deleted when dropped, also when the turn is interrupted halfway.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// One line of speech; times are seconds from the start of the recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Lines such as "[00:00:01.500 --> 00:00:04.000]   Hello."
fn parse_segments(output: &str) -> Vec<Segment> {
    let line = regex::Regex::new(
        r"(?m)^\[(\d+):(\d+):(\d+\.\d+) --> (\d+):(\d+):(\d+\.\d+)\]\s*(.*?)\s*$",
    )
    .expect("fixed pattern");
    line.captures_iter(output)
        .filter_map(|c| {
            let number = |i: usize| c[i].parse::<f64>().unwrap_or(0.0);
            let text = c[7].to_string();
            // Whisper marks sound without speech as [BLANK_AUDIO], (music) and so on.
            let mark = (text.starts_with('[') && text.ends_with(']'))
                || (text.starts_with('(') && text.ends_with(')'));
            (!text.is_empty() && !mark).then(|| Segment {
                start: number(1) * 3600.0 + number(2) * 60.0 + number(3),
                end: number(4) * 3600.0 + number(5) * 60.0 + number(6),
                text,
            })
        })
        .collect()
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
    fn reads_timed_lines_and_drops_sound_marks() {
        let output = "\n[00:00:00.000 --> 00:00:02.500]   Hello there.\n[00:01:02.500 --> 00:01:04.000]  [BLANK_AUDIO]\n[01:00:04.000 --> 01:00:05.000]  (music)\n[01:00:05.250 --> 01:00:06.000]  Bye.\r\nnoise\n";
        let lines = parse_segments(output);
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].start, lines[0].end, lines[0].text.as_str()), (0.0, 2.5, "Hello there."));
        assert_eq!((lines[1].start, lines[1].text.as_str()), (3605.25, "Bye."));
    }

    #[test]
    fn rejects_non_wav_uploads() {
        assert!(check_wav(b"not audio").is_err());
        let mut wav = vec![0u8; 44];
        wav[..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        assert!(check_wav(&wav).is_ok());
    }
}
