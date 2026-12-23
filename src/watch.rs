//! Live: following the owner's screen, the computer's sound and the microphone
//! while the owner has it switched on.
//!
//! Only the owner starts a session, from the workbench; there is no tool for it.
//! It belongs to the window that started it and ends with it. Everything stays
//! in memory: the notes go to the model with a message and are not saved.
//! (`live.rs` is something else: the view of Kuldur's own browser.)
//!
//! `cut.rs` finds the pauses, `listen.rs` makes captions and spoken messages,
//! `see.rs` follows the screen, `timeline.rs` remembers, `sound.rs` records.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast};

pub mod cut;
pub mod listen;
pub mod see;
pub mod timeline;
#[cfg(windows)]
mod sound;

use crate::{desktop::Screen, permissions::AuditLog};
use listen::{Ears, Source, Speech};
use see::{Eyes, Target, Watcher};
use timeline::{Kind, Timeline};

pub const AVAILABLE: bool = cfg!(windows);
pub const UNAVAILABLE: &str = "Live is only available on Windows for now, not on this system yet";

/// What the owner switched on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub computer: bool,
    pub microphone: bool,
    /// A spoken sentence becomes a chat message.
    pub hands_free: bool,
    pub watch: Option<Target>,
    /// Let the vision model describe what text cannot.
    pub look: bool,
}

impl Options {
    pub fn any(&self) -> bool {
        self.computer || self.microphone || self.watch.is_some()
    }
    pub fn sound(&self) -> bool {
        self.computer || self.microphone
    }
    /// Whether these see or hear more than `old`.
    fn adds_to(&self, old: &Self) -> bool {
        (self.computer && !old.computer)
            || (self.microphone && !old.microphone)
            || (self.hands_free && !old.hands_free)
            || (self.look && !old.look)
            || (self.watch.is_some() && self.watch != old.watch)
    }
}

/// What a session works with. Tests put stand-ins here.
#[derive(Clone)]
pub struct Parts {
    pub ears: Arc<dyn Ears>,
    pub speech: Arc<dyn Speech>,
    pub screen: Arc<dyn Screen>,
    pub eyes: Arc<dyn Eyes>,
    /// Has no permit left while a chat turn runs.
    pub busy: Arc<Semaphore>,
}

/// The real sound card.
pub fn ears() -> Arc<dyn Ears> {
    #[cfg(windows)]
    return Arc::new(sound::Native);
    #[cfg(not(windows))]
    {
        struct Deaf;
        impl Ears for Deaf {
            fn listen(&self, _: Source, _: &AtomicBool, _: &mut dyn FnMut(&[i16], bool)) -> Result<(), String> {
                Err(UNAVAILABLE.into())
            }
        }
        Arc::new(Deaf)
    }
}

/// A message for the workbench: to every window, or only to the one that started the session.
#[derive(Debug, Clone)]
pub struct Message {
    pub only: Option<u64>,
    pub body: Value,
}

/// One running session, shared by its threads.
pub struct Shared {
    owner: u64,
    options: Options,
    parts: Parts,
    stop: AtomicBool,
    /// Kuldur is reading an answer aloud.
    speaking: AtomicBool,
    /// Someone is speaking into the microphone.
    talking: AtomicBool,
    want_look: AtomicBool,
    queue: listen::Queue,
    timeline: Arc<Mutex<Timeline>>,
    /// Name of the watched window or screen.
    watching: Option<String>,
    problems: Mutex<BTreeMap<&'static str, String>>,
    feed: broadcast::Sender<Message>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
    fn emit(&self, only: Option<u64>, body: Value) {
        if !self.stopped() {
            let _ = self.feed.send(Message { only, body });
        }
    }
    fn send(&self, body: Value) {
        self.emit(None, body);
    }
    fn send_owner(&self, body: Value) {
        self.emit(Some(self.owner), body);
    }
    fn note(&self, kind: Kind, text: &str) {
        if !self.stopped()
            && let Ok(mut timeline) = self.timeline.lock()
        {
            timeline.add(kind, text);
        }
    }
    fn show(&self, now: Option<(String, String)>) {
        if !self.stopped()
            && let Ok(mut timeline) = self.timeline.lock()
        {
            timeline.show(now);
        }
    }
    /// Set or clear a problem; the windows hear about it only when it changes.
    fn problem(&self, part: &'static str, text: Option<String>) {
        let changed = self.problems.lock().is_ok_and(|mut problems| match text {
            Some(text) => problems.insert(part, text.clone()).as_ref() != Some(&text),
            None => problems.remove(part).is_some(),
        });
        if changed {
            self.send(self.status());
        }
    }
    fn status(&self) -> Value {
        json!({
            "type": "status", "on": true, "owner": self.owner, "options": self.options, "watching": self.watching,
            "problems": self.problems.lock().map(|p| p.clone()).unwrap_or_default(),
        })
    }
    /// Sources by name only, never what they show or say.
    fn sources(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (on, name) in [
            (self.options.computer, "computer sound"),
            (self.options.microphone, "microphone"),
            (self.options.hands_free, "hands-free"),
            (matches!(self.options.watch, Some(Target::Window(_))), "one window"),
            (matches!(self.options.watch, Some(Target::Screen(_))), "screen"),
            (self.options.watch.is_some() && self.options.look, "vision model"),
        ] {
            if on {
                names.push(name.to_string());
            }
        }
        names
    }
}

struct Session {
    shared: Arc<Shared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Ends a running whisper process or look with it.
        self.tasks.iter().for_each(|task| task.abort());
    }
}

/// The one live session of this Kuldur, off until the owner starts it.
pub struct Hub {
    session: Mutex<Option<Session>>,
    feed: broadcast::Sender<Message>,
}

impl Default for Hub {
    fn default() -> Self {
        Self { session: Mutex::new(None), feed: broadcast::channel(256).0 }
    }
}

fn off() -> Value {
    json!({"type":"status", "on":false})
}

fn record(audit: Option<&AuditLog>, event: &str, sources: Vec<String>) {
    if let Some(audit) = audit {
        audit.record(json!({"event":event, "source":"owner_web_ui", "sources":sources}));
    }
}

impl Hub {
    pub fn subscribe(&self) -> (Value, broadcast::Receiver<Message>) {
        let feed = self.feed.subscribe();
        let status = self.session.lock().ok().and_then(|s| s.as_ref().map(|s| s.shared.status()));
        (status.unwrap_or_else(off), feed)
    }

    /// Start or change the session of the workbench window `owner`. Blocks for a
    /// moment to check the window. Call it inside the async runtime.
    pub fn set(&self, owner: u64, mut options: Options, parts: Parts, audit: Option<&AuditLog>) -> Result<(), String> {
        options.hands_free &= options.microphone;
        options.look &= options.watch.is_some();
        if !options.any() {
            self.stop(audit);
            return Ok(());
        }
        let mut slot = self.session.lock().map_err(|_| "Live failed; restart Kuldur")?;
        let running = slot.as_ref().map(|s| s.shared.clone());
        if running.as_ref().is_some_and(|r| r.owner != owner) {
            return Err("Live is already on in another Kuldur window. Stop it there first".into());
        }
        // Commands the model runs could reach this address, so nothing new is
        // switched on while it works. Switching off always works.
        let before = running.as_ref().map(|r| r.options.clone()).unwrap_or_default();
        if options.adds_to(&before) && parts.busy.available_permits() == 0 {
            return Err("Kuldur is working. Switch this on when it has finished".into());
        }
        let (watcher, watching) = match options.watch {
            Some(target) => {
                let (watcher, label) = Watcher::new(parts.screen.clone(), target)?;
                (Some(watcher), Some(label))
            }
            None => (None, None),
        };
        let timeline = running.as_ref().map(|r| r.timeline.clone()).unwrap_or_default();
        if options.watch != before.watch
            && let Ok(mut timeline) = timeline.lock()
        {
            timeline.show(None);
        }
        *slot = None;
        let shared = Arc::new(Shared {
            owner,
            parts,
            stop: AtomicBool::new(false),
            speaking: AtomicBool::new(false),
            talking: AtomicBool::new(false),
            want_look: AtomicBool::new(false),
            queue: Default::default(),
            timeline,
            watching,
            problems: Default::default(),
            feed: self.feed.clone(),
            options,
        });
        record(audit, if running.is_some() { "live_change" } else { "live_start" }, shared.sources());
        let mut tasks = Vec::new();
        if shared.options.computer {
            listen::record(&shared, Source::Computer);
        }
        if shared.options.microphone {
            listen::record(&shared, Source::Microphone);
        }
        if shared.options.sound() {
            tasks.push(tokio::spawn(listen::transcribe(shared.clone())));
        }
        if let (Some(watcher), Some(target)) = (watcher, shared.options.watch) {
            see::follow(&shared, watcher);
            if shared.options.look {
                tasks.push(tokio::spawn(see::look(shared.clone(), target)));
            }
        }
        shared.send(shared.status());
        *slot = Some(Session { shared, tasks });
        Ok(())
    }

    /// Ends the session and forgets everything it saw and heard. Any window may do this.
    pub fn stop(&self, audit: Option<&AuditLog>) {
        self.stop_if(audit, |_| true);
    }

    /// The window that started it is gone.
    pub fn left(&self, owner: u64, audit: Option<&AuditLog>) {
        self.stop_if(audit, |shared| shared.owner == owner);
    }

    fn stop_if(&self, audit: Option<&AuditLog>, ends: impl Fn(&Shared) -> bool) {
        let Ok(mut slot) = self.session.lock() else { return };
        if slot.as_ref().is_some_and(|s| ends(&s.shared))
            && let Some(session) = slot.take()
        {
            record(audit, "live_stop", session.shared.sources());
            drop(session);
            let _ = self.feed.send(Message { only: None, body: off() });
        }
    }

    /// The owner's window started or finished reading an answer aloud.
    pub fn speaking(&self, owner: u64, on: bool) {
        if let Ok(slot) = self.session.lock()
            && let Some(session) = slot.as_ref().filter(|s| s.shared.owner == owner)
        {
            session.shared.speaking.store(on, Ordering::Relaxed);
        }
    }

    /// What goes to the model with a message, if anything was seen or heard.
    pub fn notes(&self, question: &str) -> Option<String> {
        let slot = self.session.lock().ok()?;
        let timeline = slot.as_ref()?.shared.timeline.lock().ok()?;
        timeline.notes(question)
    }
}

#[cfg(test)]
pub mod tests;
