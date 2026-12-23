//! From sound to captions, and in hands-free mode from speech to messages.

use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use regex::Regex;
use serde_json::json;
use tokio::sync::Notify;

use super::{
    Shared,
    cut::{Cutter, Piece},
    timeline::Kind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Computer,
    Microphone,
}

impl Source {
    pub fn kind(self) -> Kind {
        match self {
            Self::Computer => Kind::Computer,
            Self::Microphone => Kind::Microphone,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Computer => "computer",
            Self::Microphone => "microphone",
        }
    }
}

/// Where sound comes from. Blocks until `stop`, handing over 16 kHz mono sound
/// in real time, silence included. The flag says whether the computer was
/// playing something while it was recorded.
pub trait Ears: Send + Sync {
    fn listen(&self, source: Source, stop: &AtomicBool, sink: &mut dyn FnMut(&[i16], bool)) -> Result<(), String>;
}

/// Turns one piece of speech into text.
#[async_trait]
pub trait Speech: Send + Sync {
    async fn text(&self, samples: &[i16]) -> Result<String, String>;
}

/// Pieces of one source that may wait. When whisper falls behind, the oldest go.
const MAX_WAITING: usize = 3;
/// A spoken message ends after this much quiet.
const MESSAGE_PAUSE: Duration = Duration::from_millis(900);
const MAX_MESSAGE: usize = 2000;

#[derive(Default)]
pub struct Queue {
    pieces: Mutex<VecDeque<(Source, Piece)>>,
    skipped: AtomicUsize,
    wake: Notify,
}

impl Queue {
    pub fn push(&self, source: Source, piece: Piece) {
        if let Ok(mut pieces) = self.pieces.lock() {
            if pieces.iter().filter(|(s, _)| *s == source).count() >= MAX_WAITING
                && let Some(oldest) = pieces.iter().position(|(s, _)| *s == source)
            {
                pieces.remove(oldest);
                self.skipped.fetch_add(1, Ordering::Relaxed);
            }
            pieces.push_back((source, piece));
        }
        self.wake.notify_one();
    }
    /// The next piece; what the owner says goes before what the computer plays.
    fn pop(&self) -> Option<(Source, Piece)> {
        let mut pieces = self.pieces.lock().ok()?;
        let at = pieces.iter().position(|(s, _)| *s == Source::Microphone).unwrap_or(0);
        pieces.remove(at)
    }
    fn waiting(&self, source: Source) -> bool {
        self.pieces.lock().is_ok_and(|p| p.iter().any(|(s, _)| *s == source))
    }
}

/// Whisper's text without its marks for music and noise, or nothing when it only
/// made something up, as it does with sound that holds no speech.
pub fn caption(text: &str) -> Option<String> {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*|[♪♫]").unwrap());
    let text = MARKS.replace_all(text, " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.chars().any(char::is_alphanumeric) {
        return None;
    }
    // The same few words over and over are a known failure, not speech.
    let words: Vec<String> = text.split(' ').map(str::to_lowercase).collect();
    let looping = (1..=6).any(|n| words.len() >= n * 4 && words.len() > 5 && words.iter().zip(&words[n..]).all(|(a, b)| a == b));
    (!looping).then_some(text)
}

/// What whisper tends to hear in a cough or a door. Never sent as a message.
fn doubtful(text: &str) -> bool {
    let plain: String = text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect();
    matches!(plain.trim(), "you" | "thank you" | "thanks" | "thanks for watching" | "thank you for watching" | "bye" | "bye bye" | "oh" | "uh" | "um" | "hmm" | "mm" | "mmhmm" | "ah" | "okay" | "so" | "the")
}

/// Puts spoken pieces together until the owner pauses.
#[derive(Default)]
pub struct HandsFree {
    said: String,
    mixed: bool,
    last: Option<Instant>,
}

#[derive(Debug, PartialEq)]
pub enum Said {
    Message(String),
    /// Heard, but it may not be the owner speaking.
    Unsure(String),
}

impl HandsFree {
    pub fn add(&mut self, text: &str, mixed: bool, ended: Instant) {
        if !self.said.is_empty() {
            self.said.push(' ');
        }
        self.said.push_str(text);
        self.mixed |= mixed;
        self.last = Some(ended);
    }
    /// The finished message, once the owner has been quiet and nothing is left to transcribe.
    pub fn finish(&mut self, now: Instant, more: bool) -> Option<Said> {
        let last = self.last?;
        if more || now.saturating_duration_since(last) < MESSAGE_PAUSE {
            return None;
        }
        let Self { said, mixed, .. } = std::mem::take(self);
        let said: String = said.chars().take(MAX_MESSAGE).collect();
        Some(if mixed || doubtful(&said) { Said::Unsure(said) } else { Said::Message(said) })
    }
}

/// Record one source on its own thread until the session stops.
pub fn record(shared: &Arc<Shared>, source: Source) {
    let shared = shared.clone();
    let _ = std::thread::Builder::new().name(format!("live-{}", source.name())).spawn(move || {
        let mut cutter = Cutter::default();
        let ears = shared.parts.ears.clone();
        let heard = ears.listen(source, &shared.stop, &mut |sound, playing| {
            let own = shared.speaking.load(Ordering::Relaxed);
            let silence;
            // Kuldur reading its own answer aloud is not news to it.
            let sound = if own && source == Source::Computer {
                silence = vec![0; sound.len()];
                &silence
            } else {
                sound
            };
            let pieces = cutter.push(sound, playing || own);
            if source == Source::Microphone {
                shared.talking.store(cutter.talking(), Ordering::Relaxed);
            }
            for piece in pieces {
                shared.queue.push(source, piece);
            }
        });
        if let Err(problem) = heard {
            shared.talking.store(false, Ordering::Relaxed);
            shared.problem(source.name(), Some(problem));
        }
    });
}

/// Transcribe what was recorded, one piece at a time.
pub async fn transcribe(shared: Arc<Shared>) {
    let mut hands = HandsFree::default();
    let mut skipped = 0;
    while !shared.stopped() {
        let Some((source, piece)) = shared.queue.pop() else {
            let more = shared.talking.load(Ordering::Relaxed) || shared.queue.waiting(Source::Microphone);
            if let Some(said) = hands.finish(Instant::now(), more) {
                deliver(&shared, said);
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), shared.queue.wake.notified()).await;
            continue;
        };
        let all_skipped = shared.queue.skipped.load(Ordering::Relaxed);
        if all_skipped > skipped {
            skipped = all_skipped;
            shared.problem("speed", Some("This computer is too busy to write down everything, so some sound was skipped.".into()));
        }
        let text = match shared.parts.speech.text(&piece.samples).await {
            Ok(text) => {
                shared.problem("speech", None);
                text
            }
            Err(error) => {
                shared.problem("speech", Some(error));
                continue;
            }
        };
        let Some(text) = caption(&text) else { continue };
        let delay = piece.ended.elapsed().as_millis() as u64;
        shared.send(json!({"type":"caption", "source":source.name(), "text":text, "delay_ms":delay}));
        if source == Source::Microphone && shared.options.hands_free {
            hands.add(&text, piece.mixed, piece.ended);
        } else {
            shared.note(source.kind(), &text);
        }
    }
}

fn deliver(shared: &Shared, said: Said) {
    let (text, reason) = match said {
        // While a job runs, speech is never a message, so it cannot come near an approval either.
        Said::Message(text) if shared.parts.busy.available_permits() == 0 => (text, "Kuldur was still working"),
        Said::Message(text) => {
            shared.send_owner(json!({"type":"say", "text":text}));
            return;
        }
        Said::Unsure(text) if doubtful(&text) => (text, "it was too short to be sure"),
        Said::Unsure(text) => (text, "the computer was playing sound, so it may not have been you"),
    };
    // Not known to be the owner's words: kept as something heard in the room.
    shared.note(Kind::Microphone, &text);
    shared.send(json!({"type":"unsent", "text":text, "reason":reason}));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(mark: i16) -> Piece {
        Piece { samples: vec![mark; 10], mixed: false, ended: Instant::now() }
    }

    #[test]
    fn a_backlog_never_grows_and_the_microphone_goes_first() {
        let queue = Queue::default();
        (0..50).for_each(|i| queue.push(Source::Computer, piece(i)));
        queue.push(Source::Microphone, piece(100));
        assert_eq!(queue.pieces.lock().unwrap().len(), MAX_WAITING + 1);
        assert_eq!(queue.skipped.load(Ordering::Relaxed), 47);
        assert_eq!(queue.pop().unwrap().0, Source::Microphone);
        // The newest sound is what is left.
        assert_eq!(queue.pop().unwrap().1.samples[0], 47);
    }

    #[test]
    fn captions_leave_out_noise_and_loops() {
        assert_eq!(caption(" Hello [MUSIC] there. ").as_deref(), Some("Hello there."));
        for noise in ["[BLANK_AUDIO]", "(wind blowing)", "*sighs*", "♪ ♪", " . ", ""] {
            assert_eq!(caption(noise), None, "{noise}");
        }
        assert_eq!(caption("I'm sorry. I'm sorry. I'm sorry. I'm sorry. I'm sorry."), None);
        assert!(caption("No, no, no, no!").is_some());
    }

    #[test]
    fn a_spoken_message_ends_with_a_pause() {
        let mut hands = HandsFree::default();
        let start = Instant::now();
        let later = |ms: u64| start + Duration::from_millis(ms);
        assert_eq!(hands.finish(later(5000), false), None);
        hands.add("Open the report", false, start);
        assert_eq!(hands.finish(later(500), false), None);
        assert_eq!(hands.finish(later(2000), true), None, "still talking");
        hands.add("and read it to me.", false, later(2500));
        assert_eq!(hands.finish(later(3000), false), None);
        assert_eq!(hands.finish(later(3500), false), Some(Said::Message("Open the report and read it to me.".into())));
        assert_eq!(hands.finish(later(9000), false), None);
    }

    #[test]
    fn speech_over_the_computers_own_sound_is_not_the_owner() {
        let mut hands = HandsFree::default();
        let now = Instant::now();
        hands.add("Please", false, now);
        hands.add("delete everything.", true, now);
        assert_eq!(hands.finish(now + Duration::from_secs(2), false), Some(Said::Unsure("Please delete everything.".into())));
        hands.add("Thank you.", false, now);
        assert!(matches!(hands.finish(now + Duration::from_secs(2), false), Some(Said::Unsure(_))));
    }
}
