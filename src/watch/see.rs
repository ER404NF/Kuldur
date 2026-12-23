//! Follows one window or the screen. A cheap picture every second shows whether
//! anything changed; only then is the text read, and only when text says too
//! little is the vision model asked.

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    Shared,
    timeline::{Kind, one_line},
};
use crate::desktop::{self, Access, Area, Frame, Page, Rect, Screen, Window, access};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Window(isize),
    /// A monitor by number, 0 is the main one.
    Screen(usize),
}

pub struct Look {
    pub text: String,
    /// The chat model had to leave the graphics card for this.
    pub swapped: bool,
}

/// The vision model.
#[async_trait]
pub trait Eyes: Send + Sync {
    /// Describe a picture (base64 JPEG).
    async fn look(&self, picture: String) -> Result<Look, String>;
}

const TICK: Duration = Duration::from_secs(1);
const GRID: (usize, usize) = (48, 27);
/// Part of the picture that must differ before the text alone is not enough.
const BIG_CHANGE: f32 = 0.15;
/// Fewer letters than this say too little about a window.
const LITTLE_TEXT: usize = 200;
const LONGEST_WAIT: Duration = Duration::from_secs(16);
/// Time between looks when both models fit, when they do not, and after a failure.
const LOOK_EVERY: Duration = Duration::from_secs(20);
const LOOK_EVERY_SWAPPED: Duration = Duration::from_secs(120);
const LOOK_AFTER_FAILURE: Duration = Duration::from_secs(300);
/// Chat must have been quiet this long, so a follow-up question does not wait.
const CHAT_QUIET: Duration = Duration::from_secs(10);

/// A picture reduced to the brightness of a small grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Sketch {
    size: (u32, u32),
    cells: Vec<f32>,
}

impl Sketch {
    pub fn of(frame: &Frame) -> Self {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let mut sums = vec![(0u32, 0u32); GRID.0 * GRID.1];
        for y in (0..height).step_by(2) {
            let row = y * GRID.1 / height * GRID.0;
            // Every other pixel, shifted per row so thin lines are not missed.
            for x in (y / 2 % 2..width).step_by(2) {
                let at = (y * width + x) * 3;
                let Some(p) = frame.rgb.get(at..at + 3) else { continue };
                let cell = &mut sums[row + x * GRID.0 / width];
                cell.0 += (u32::from(p[0]) * 3 + u32::from(p[1]) * 6 + u32::from(p[2])) / 10;
                cell.1 += 1;
            }
        }
        Self { size: (frame.width, frame.height), cells: sums.into_iter().map(|(sum, n)| sum as f32 / n.max(1) as f32).collect() }
    }

    /// Part of the picture that differs, 0 to 1.
    pub fn change(&self, other: &Self) -> f32 {
        if self.size != other.size {
            return 1.0;
        }
        let changed = self.cells.iter().zip(&other.cells).filter(|(a, b)| (*a - *b).abs() > 0.4).count();
        changed as f32 / self.cells.len() as f32
    }
}

/// What a window says, one entry per control, text before buttons.
/// Password fields never have a value here.
fn lines(page: &Page) -> Vec<String> {
    let content = |kind: &str| matches!(kind, "document" | "text field" | "text" | "list item" | "row" | "link" | "dialog" | "status bar" | "tree item" | "item" | "progress" | "picture");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut add = |wanted: &dyn Fn(&str) -> bool| {
        for control in page.controls.iter().filter(|c| wanted(c.kind)) {
            let text = match (control.name.trim(), control.value.trim()) {
                (name, _) if control.password => format!("{name} (password field)"),
                (name, "") => name.to_string(),
                ("", value) => value.to_string(),
                // Its name is often just a label or its own text again.
                (name, value) if value.contains(name) || control.kind == "document" => value.to_string(),
                (name, value) => format!("{name}: {value}"),
            };
            if !text.trim().is_empty() && seen.insert(text.clone()) {
                out.push(text);
            }
        }
        out.iter().map(|l: &String| l.len()).sum::<usize>()
    };
    if add(&|k| matches!(k, "document" | "text field")) < 4000 && add(&content) < LITTLE_TEXT {
        add(&|k| !content(k));
    }
    out
}

/// What is new compared with before: new lines, or the new end of a line that grew.
fn news(old: &[String], new: &[String]) -> String {
    let before: HashSet<&String> = old.iter().collect();
    let mut parts = Vec::new();
    for line in new.iter().filter(|l| !before.contains(l)) {
        // Clocks and counters are not news.
        if !line.chars().any(char::is_alphabetic) {
            continue;
        }
        let same = old
            .iter()
            .map(|o| o.chars().zip(line.chars()).take_while(|(a, b)| a == b).count())
            .max()
            .unwrap_or(0);
        if same >= 20 {
            // Back to the start of the word.
            let start: Vec<char> = line.chars().take(same).collect();
            let word = if line.chars().nth(same) == Some(' ') { same + 1 } else { start.iter().rposition(|c| *c == ' ').map_or(0, |p| p + 1) };
            let end: String = line.chars().skip(word).collect();
            if end.chars().any(char::is_alphabetic) {
                parts.push(format!("...{end}"));
            }
        } else {
            parts.push(line.clone());
        }
    }
    parts.join(" | ")
}

#[derive(Debug, Default, PartialEq)]
pub struct Seen {
    /// New text for the timeline.
    pub note: Option<String>,
    /// What the window says now, when it was read: its name and text.
    pub now: Option<(String, String)>,
    /// Nothing can be seen, and why.
    pub hidden: Option<String>,
    pub want_look: bool,
    /// The window is closed; there is nothing left to watch.
    pub gone: bool,
}

pub struct Watcher {
    screen: Arc<dyn Screen>,
    target: Target,
    /// The program a watched window belongs to; Windows reuses window numbers.
    program: String,
    sketch: Option<Sketch>,
    /// Changes since the last look or read.
    changed: f32,
    unread: bool,
    said: (isize, Vec<String>),
    wait: Duration,
    next_read: Option<Instant>,
}

fn name(window: &Window) -> String {
    format!("{} \"{}\"", window.label(), one_line(&window.title, 80))
}

/// Whether a window may be watched; the reason when not.
pub fn allowed(window: &Window) -> Result<(), String> {
    match access(window) {
        Access::Refused(why) => Err(format!("Kuldur may not look at {}: {why}", window.label())),
        _ => Ok(()),
    }
}

fn on_screen(window: &Window, screen: &Rect) -> bool {
    let middle = |a: i32, b: i32| a + (b - a) / 2;
    !window.minimized && screen.contains(middle(window.rect.left, window.rect.right), middle(window.rect.top, window.rect.bottom))
}

impl Watcher {
    /// Fails when the target does not exist or is off limits.
    pub fn new(screen: Arc<dyn Screen>, target: Target) -> Result<(Self, String), String> {
        let (program, label) = match target {
            Target::Window(id) => {
                let window = screen.windows()?.into_iter().find(|w| w.id == id).ok_or("that window is closed; choose another one")?;
                allowed(&window)?;
                (window.key().to_string(), name(&window))
            }
            Target::Screen(number) => {
                desktop::capture(screen.as_ref(), Area::Monitor(number))?;
                (String::new(), if number == 0 { "the main screen".into() } else { format!("screen {}", number + 1) })
            }
        };
        let watcher = Self { screen, target, program, sketch: None, changed: 0.0, unread: false, said: (0, Vec::new()), wait: TICK, next_read: None };
        Ok((watcher, label))
    }

    fn area(&self) -> Area {
        match self.target {
            Target::Window(id) => Area::Window(id),
            Target::Screen(number) => Area::Monitor(number),
        }
    }

    /// The window to read: the chosen one, or the frontmost readable one on the screen.
    fn window(&self, place: Option<&Rect>) -> Result<Option<Window>, String> {
        let windows = self.screen.windows()?;
        Ok(match self.target {
            Target::Window(id) => windows.into_iter().find(|w| w.id == id && w.key() == self.program),
            Target::Screen(_) => windows.into_iter().find(|w| allowed(w).is_ok() && place.is_none_or(|p| on_screen(w, p))),
        })
    }

    pub fn tick(&mut self, now: Instant) -> Result<Seen, String> {
        let nothing = |why: String| Ok(Seen { hidden: Some(why), ..Default::default() });
        if let Target::Window(_) = self.target {
            // Asked every time: a browser window may now show Kuldur or a sign-in.
            let Some(window) = self.window(None)? else { return Ok(Seen { gone: true, ..Default::default() }) };
            if let Err(why) = allowed(&window) {
                self.forget();
                return nothing(why);
            }
            if window.minimized {
                self.forget();
                return nothing(format!("{} is minimized", window.label()));
            }
        }
        let frame = desktop::capture(self.screen.as_ref(), self.area())?;
        let sketch = Sketch::of(&frame);
        let change = self.sketch.as_ref().map_or(1.0, |old| old.change(&sketch));
        self.sketch = Some(sketch);
        self.changed = self.changed.max(change);
        self.unread |= change > 0.0;
        if !self.unread || self.next_read.is_some_and(|at| now < at) {
            return Ok(Seen::default());
        }
        let Some(window) = self.window(Some(&frame.rect))? else {
            self.unread = false;
            return nothing("no window is open that Kuldur may look at".into());
        };
        let page = self.screen.read(window.id)?;
        // It may have changed to something private while it was being read.
        if self.window(Some(&frame.rect))?.is_none_or(|w| w.id != window.id || w.title != window.title || allowed(&w).is_err()) {
            return Ok(Seen::default());
        }
        self.unread = false;
        let text = lines(&page);
        let first = self.said.0 != window.id;
        let new = if first { text.join(" | ") } else { news(&self.said.1, &text) };
        let quiet = new.is_empty();
        // A video or a game changes all the time without new text: read it less often.
        self.wait = if quiet { (self.wait * 2).min(LONGEST_WAIT) } else { TICK };
        self.next_read = Some(now + self.wait);
        let all = text.join(" | ");
        let want_look = self.changed >= BIG_CHANGE && (quiet || all.chars().filter(|c| c.is_alphabetic()).count() < LITTLE_TEXT);
        self.changed = 0.0;
        self.said = (window.id, text);
        Ok(Seen {
            note: (!quiet).then(|| format!("{}: {new}", window.label())),
            now: Some((name(&window), all)),
            want_look,
            ..Default::default()
        })
    }

    fn forget(&mut self) {
        self.sketch = None;
        self.said = (0, Vec::new());
        self.next_read = None;
        self.wait = TICK;
    }
}

/// A picture for the vision model, taken now. Everything off limits is black:
/// refused windows, password fields, and windows whose fields cannot be checked.
pub fn picture(screen: &dyn Screen, target: Target) -> Result<String, String> {
    let private = |place: Option<&Rect>| -> Result<Vec<Rect>, String> {
        let mut places = Vec::new();
        for window in screen.all_windows()? {
            match target {
                Target::Window(id) if window.id == id => {
                    allowed(&window)?;
                    places.extend(screen.passwords(id)?);
                    return Ok(places);
                }
                Target::Screen(_) if allowed(&window).is_ok() && !window.minimized && place.is_none_or(|p| !overlap(p, &window.rect).is_empty()) => {
                    places.extend(screen.passwords(window.id).unwrap_or_else(|_| vec![window.rect]));
                }
                _ => {}
            }
        }
        match target {
            Target::Window(_) => Err("that window is closed".into()),
            Target::Screen(_) => Ok(places),
        }
    };
    let area = match target {
        Target::Window(id) => Area::Window(id),
        Target::Screen(number) => Area::Monitor(number),
    };
    // Before and after, in case something moved in between.
    let before = private(None)?;
    let mut frame = desktop::capture(screen, area)?;
    frame.hide(&before);
    frame.hide(&private(Some(&frame.rect))?);
    Ok(base64::engine::general_purpose::STANDARD.encode(frame.jpeg(1000)?))
}

fn overlap(a: &Rect, b: &Rect) -> Rect {
    Rect { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) }
}

/// Follow the target on its own thread until the session stops.
pub fn follow(shared: &Arc<Shared>, mut watcher: Watcher) {
    let shared = shared.clone();
    let _ = std::thread::Builder::new().name("live-screen".into()).spawn(move || {
        while !shared.stopped() {
            match watcher.tick(Instant::now()) {
                Ok(seen) if seen.gone => {
                    shared.show(None);
                    shared.problem("screen", Some("The window was closed, so Kuldur is no longer watching it.".into()));
                    return;
                }
                Ok(seen) => {
                    if let Some(why) = seen.hidden {
                        shared.show(None);
                        shared.problem("screen", Some(format!("Nothing to see right now: {why}.")));
                    } else if seen.now.is_some() {
                        shared.problem("screen", None);
                        shared.show(seen.now);
                    }
                    if let Some(note) = seen.note {
                        shared.note(Kind::Screen, &note);
                        shared.send(json!({"type":"seen", "source":"screen", "text":one_line(&note, 300)}));
                    }
                    if seen.want_look {
                        shared.want_look.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Err(error) => {
                    // Read again once it works, which also clears the problem.
                    watcher.unread = true;
                    shared.problem("screen", Some(format!("Kuldur cannot see it right now: {error}.")));
                }
            }
            for _ in 0..10 {
                if shared.stopped() {
                    return;
                }
                std::thread::sleep(TICK / 10);
            }
        }
    });
}

/// When the vision model may look. Chat always goes first.
pub struct Pace {
    last: Option<Instant>,
    every: Duration,
    chatted: Option<Instant>,
}

impl Default for Pace {
    fn default() -> Self {
        Self { last: None, every: LOOK_EVERY, chatted: None }
    }
}

impl Pace {
    pub fn may_look(&mut self, now: Instant, chatting: bool) -> bool {
        if chatting {
            self.chatted = Some(now);
        }
        let since = |at: Option<Instant>, time: Duration| at.is_none_or(|at| now.saturating_duration_since(at) >= time);
        since(self.chatted, CHAT_QUIET) && since(self.last, self.every)
    }
    pub fn looked(&mut self, now: Instant, result: &Result<Look, String>) {
        self.last = Some(now);
        self.every = match result {
            Ok(look) if look.swapped => LOOK_EVERY_SWAPPED,
            Ok(_) => LOOK_EVERY,
            Err(_) => LOOK_AFTER_FAILURE,
        };
    }
}

/// Look at the target now and then. The picture is taken only when its turn has
/// come, so it is always the newest, and a chat message ends a look at once.
pub async fn look(shared: Arc<Shared>, target: Target) {
    use std::sync::atomic::Ordering;
    let mut pace = Pace::default();
    let chatting = || shared.parts.busy.available_permits() == 0;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if !pace.may_look(Instant::now(), chatting()) || !shared.want_look.swap(false, Ordering::Relaxed) {
            continue;
        }
        let screen = shared.parts.screen.clone();
        let Ok(Ok(picture)) = tokio::task::spawn_blocking(move || picture(screen.as_ref(), target)).await else { continue };
        let interrupted = async {
            while !chatting() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let result = tokio::select! {
            result = shared.parts.eyes.look(picture) => result,
            _ = interrupted => {
                shared.want_look.store(true, Ordering::Relaxed);
                continue;
            }
        };
        pace.looked(Instant::now(), &result);
        match result {
            Ok(look) => {
                shared.problem("vision", None);
                shared.note(Kind::Picture, &look.text);
                shared.send(json!({"type":"seen", "source":"picture", "text":one_line(&look.text, 600)}));
            }
            Err(error) => shared.problem("vision", Some(error)),
        }
    }
}
