//! Seeing the page, and playing, watching and reading videos in it.

use std::time::Duration;

use serde_json::{Value, json};

use super::{Session, wrap_untrusted};

/// Characters of a transcript per part.
const PART: usize = 4_000;

impl Session {
    /// A JPEG of the screen, or of a part of it (CSS pixels), as base64.
    async fn screenshot(&self, clip: Option<(f64, f64, f64, f64)>) -> Result<String, String> {
        let id = self.session_id()?;
        let mut params = json!({"format": "jpeg", "quality": 72});
        if let Some((x, y, width, height)) = clip {
            params["clip"] = json!({"x": x, "y": y, "width": width, "height": height, "scale": 1});
        }
        let shot = self.cdp.call("Page.captureScreenshot", params, Some(&id)).await?;
        shot.get("data")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "the browser gave no screenshot".to_string())
    }

    /// Look at the screen with the vision model.
    pub(super) async fn look(&self, question: &str) -> Result<String, String> {
        let shot = self.screenshot(None).await?;
        let page = self.eval("({url: location.href, title: document.title})").await?;
        let url = page.get("url").and_then(Value::as_str).unwrap_or("").to_string();
        let title = page.get("title").and_then(Value::as_str).unwrap_or("");
        let mut prompt = format!(
            "This is a screenshot of the web page \"{title}\" ({url}). Describe what is on the screen: the layout, the main content, \
             pictures and what they show, buttons and menus, any pop-up, and text that stands out. Be concrete and brief."
        );
        if !question.trim().is_empty() {
            prompt.push_str(&format!(" Then answer this about the screen: {}", question.trim()));
        }
        let seen = crate::senses::look(&[shot], &prompt).await?;
        Ok(wrap_untrusted(&url, &format!("What Kuldur sees on the screen now:\n{seen}")))
    }

    /// Watch the video for a while: frames for the vision model, sound for whisper.
    async fn watch(&self, seconds: f64) -> Result<String, String> {
        let seconds = if seconds > 0.0 { seconds.clamp(5.0, 90.0) } else { 20.0 };
        let started = std::time::Instant::now();
        let listen = format!("({})({seconds})", include_str!("../scripts/listen.js").trim());
        if self.eval(&listen).await?.as_str() == Some("no video") {
            return Err("there is no video on this page".into());
        }
        let where_ = "(() => { const v = [...document.querySelectorAll('video')].sort((a, b) => b.clientWidth * b.clientHeight - a.clientWidth * a.clientHeight)[0]; \
            if (!v) return null; const r = v.getBoundingClientRect(); \
            const x = Math.max(0, r.left), y = Math.max(0, r.top), w = Math.min(innerWidth, r.right) - x, h = Math.min(innerHeight, r.bottom) - y; \
            return {x, y, w, h, t: v.currentTime, title: document.title, url: location.href}; })()";
        let count = ((seconds / 4.0).ceil() as usize).clamp(2, 8);
        let gap = Duration::from_secs_f64(seconds / count as f64);
        let mut frames = Vec::new();
        let mut times = Vec::new();
        let (mut title, mut url) = (String::new(), String::new());
        for index in 0..count {
            tokio::time::sleep(if index == 0 { gap / 2 } else { gap }).await;
            let spot = self.eval(where_).await?;
            let num = |k: &str| spot.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            title = spot.get("title").and_then(Value::as_str).unwrap_or("").to_string();
            url = spot.get("url").and_then(Value::as_str).unwrap_or("").to_string();
            let clip = (num("w") >= 160.0 && num("h") >= 90.0).then(|| (num("x"), num("y"), num("w"), num("h")));
            if index == 0 && let Some((x, y, w, h)) = clip {
                crate::live::cursor(x + w / 2.0, y + h / 2.0, "watching");
            }
            frames.push(self.screenshot(clip).await?);
            let t = num("t") as u64;
            times.push(format!("{}:{:02}", t / 60, t % 60));
        }
        let left = Duration::from_secs_f64(seconds + 0.8).saturating_sub(started.elapsed());
        tokio::time::sleep(left).await;
        let audio = self.eval("window.__kuldurAudio").await.unwrap_or(Value::Null);

        let mut out = format!("Watched \"{title}\" from {} to {}.\n", times[0], times[times.len() - 1]);
        let prompt = format!(
            "These {count} pictures are frames from the video \"{title}\", taken in order at {}. Go frame by frame: for each, say \
             what is shown (people, places, objects, text on screen) and what is happening. Then say in two or three sentences \
             what happens across the frames.",
            times.join(", ")
        );
        match crate::senses::look(&frames, &prompt).await {
            Ok(seen) => out.push_str(&format!("\nWhat Kuldur saw, frame by frame:\n{seen}\n")),
            Err(error) => out.push_str(&format!("\nKuldur could not see the frames: {error}\n")),
        }
        match (audio.get("wav").and_then(Value::as_str), audio.get("error").and_then(Value::as_str)) {
            (Some(wav), _) if audio.get("peak").and_then(Value::as_f64).unwrap_or(1.0) < 0.002 => {
                let _ = wav;
                out.push_str("\nWhat Kuldur heard: silence (no sound came from the video).\n");
            }
            (Some(wav), _) => match crate::senses::hear(wav).await {
                Ok(text) if !text.trim().is_empty() => out.push_str(&format!("\nWhat Kuldur heard (speech, written down by whisper):\n{text}\n")),
                Ok(_) => out.push_str("\nWhat Kuldur heard: sound, but no speech it could write down (music or noise).\n"),
                Err(error) => out.push_str(&format!("\nKuldur could not hear the video: {error}\n")),
            },
            (None, Some(error)) => out.push_str(&format!("\nKuldur could not hear the video: {error}\n")),
            _ => out.push_str("\nKuldur could not hear the video.\n"),
        }
        Ok(wrap_untrusted(&url, &out))
    }

    pub(super) async fn video(&self, action: &str, seconds: f64, from: usize) -> Result<String, String> {
        if action == "watch" {
            return self.watch(seconds).await;
        }
        let script = format!(
            "({})({}, {})",
            include_str!("../scripts/video.js").trim(),
            serde_json::to_string(action).unwrap_or_else(|_| "\"info\"".into()),
            seconds
        );
        let info = self.eval(&script).await?;
        if info.get("found").and_then(Value::as_bool) != Some(true) {
            return Err("there is no video on this page".into());
        }
        if matches!(action, "play" | "pause" | "seek")
            && let (Some(x), Some(y)) = (info.get("x").and_then(Value::as_f64), info.get("y").and_then(Value::as_f64))
        {
            crate::live::cursor(x, y, action);
        }
        let get = |key: &str| info.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let flag = |key: &str| info.get(key).and_then(Value::as_bool).unwrap_or(false);
        let mut out = format!(
            "Video: {}\nPosition: {} of {} ({}{})\n",
            get("title"),
            get("time"),
            get("duration"),
            if flag("paused") { "paused" } else { "playing" },
            if flag("muted") { ", muted" } else { "" }
        );
        let about = get("about");
        if !about.is_empty() {
            out.push_str(&format!("\nDescription:\n{about}\n"));
        }
        if action == "transcript" {
            match info.get("transcript").filter(|t| !t.is_null()) {
                Some(t) => {
                    let text = t.get("text").and_then(Value::as_str).unwrap_or("");
                    let total = text.chars().count();
                    let from = from.min(total);
                    let part: String = text.chars().skip(from).take(PART).collect();
                    let to = from + part.chars().count();
                    out.push_str(&format!(
                        "\nTranscript from {} (characters {from}-{to} of {total}):\n{part}\n",
                        t.get("source").and_then(Value::as_str).unwrap_or("the page")
                    ));
                    if to < total {
                        out.push_str(&format!("[More: browser_video action=transcript from={to}]\n"));
                    }
                }
                None => out.push_str(
                    "\nNo transcript or captions are available for this video. Say so; you can only describe it from its title, description and the page.\n",
                ),
            }
        }
        let url = self.location().await.unwrap_or_default();
        Ok(wrap_untrusted(&url, &out))
    }
}

