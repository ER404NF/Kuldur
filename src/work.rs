//! Long jobs: work that goes on while the owner is away, with updates on time.

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use regex::Regex;

/// Ends a job that never finishes by itself.
pub const LONGEST: Duration = Duration::from_secs(12 * 3600);
const SHORTEST_GAP: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Work {
    /// Time between updates.
    pub every: Option<Duration>,
    /// When the owner said they would look. They get an update then; the work
    /// goes on after it.
    pub check_in: Option<Duration>,
}

fn span(number: &str, unit: &str) -> Option<Duration> {
    let number = number.trim().to_ascii_lowercase();
    let count = match number.as_str() {
        "" | "a" | "an" | "one" => 1.0,
        "half an" | "half a" | "half" => 0.5,
        "two" | "a couple of" | "couple of" => 2.0,
        "three" => 3.0,
        "four" => 4.0,
        "five" => 5.0,
        "ten" => 10.0,
        "fifteen" => 15.0,
        "twenty" => 20.0,
        "thirty" => 30.0,
        "forty five" | "forty-five" => 45.0,
        other => other.replace(',', ".").parse::<f64>().ok()?,
    };
    let seconds = if unit.to_ascii_lowercase().starts_with('h') { 3600.0 } else { 60.0 };
    let total = count * seconds;
    (total > 0.0 && total <= 7.0 * 86_400.0).then(|| Duration::from_secs_f64(total))
}

const NUMBER: &str = r"(\d+(?:[.,]\d+)?|half an?|an?|one|two|a couple of|three|four|five|ten|fifteen|twenty|thirty|forty[ -]five)?";
const UNIT: &str = r"(h(?:ou)?rs?|h|min(?:ute)?s?)\b";

impl Work {
    /// What the owner's own words ask for, or None for an ordinary message.
    pub fn from_text(text: &str) -> Option<Self> {
        static EVERY: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!(r"(?i)\bevery\s+{NUMBER}\s*{UNIT}")).unwrap());
        static UPDATE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)\b(?:updates?|update me|reports?|status|progress|tell me|let me know|message me)\b").unwrap()
        });
        static CHECK: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
                r"(?i)\b(?:check|look|be back|come back|return|see you|back)\b[^.!?\n]{{0,30}}?\b(?:in|after)\s+(?:about\s+)?{NUMBER}\s*{UNIT}"
            ))
            .unwrap()
        });
        static KEEP: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)\b(?:keep (?:working|going)|(?:don'?t|do not|never) stop|work (?:on (?:it|this|your own)|through the night|overnight)|while i(?:'m| am) (?:away|gone|out|asleep|sleeping)|until (?:it(?:'s| is)|you(?:'re| are)|everything is|all is) (?:\w+ )?(?:done|finished|ready|complete|working))\b").unwrap()
        });
        let found = |rx: &Regex| {
            let c = rx.captures(text)?;
            span(c.get(1).map_or("", |m| m.as_str()), &c[2])
        };
        // "Write a script that runs every hour" is not a wish for updates.
        let every = if UPDATE.is_match(text) { found(&EVERY) } else { None };
        // A question about checking ("can you check in 5 minutes if…") has no work in it.
        let check_in = found(&CHECK).filter(|_| {
            static OWNER: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?i)\b(?:i(?:'ll| will|'m|’ll| am| can)|see you|be back|brb)\b").unwrap()
            });
            OWNER.is_match(text)
        });
        (every.is_some() || check_in.is_some() || KEEP.is_match(text))
            .then(|| Self { every, check_in }.sane())
    }

    pub fn sane(self) -> Self {
        Self {
            every: self.every.map(|gap| gap.max(SHORTEST_GAP)),
            check_in: self.check_in,
        }
    }
}

/// Keeps the time of one long job.
pub struct Clock {
    work: Work,
    started: Instant,
    next: Option<Instant>,
    check_in: Option<Instant>,
}

impl Clock {
    pub fn start(work: Work) -> Self {
        let started = Instant::now();
        Self {
            work,
            started,
            next: work.every.map(|gap| started + gap),
            check_in: work.check_in.map(|gap| started + gap),
        }
    }

    pub fn over(&self) -> bool {
        self.started.elapsed() > LONGEST
    }

    pub fn minutes(&self) -> u64 {
        self.started.elapsed().as_secs() / 60
    }

    /// True once for each time that has come. Missed times count as one.
    pub fn due(&mut self) -> bool {
        let now = Instant::now();
        let mut due = false;
        if self.check_in.is_some_and(|at| now >= at) {
            self.check_in = None;
            due = true;
        }
        if let (Some(at), Some(gap)) = (self.next, self.work.every)
            && now >= at
        {
            self.next = Some(now + gap);
            due = true;
        }
        due
    }
}

/// Keeps the computer awake while it lives. The screen may still turn off.
pub struct Awake {
    #[cfg(target_os = "macos")]
    helper: Option<std::process::Child>,
}

impl Awake {
    /// On Windows this belongs to the calling thread, which must run the job.
    pub fn start() -> Self {
        #[cfg(windows)]
        // SAFETY: a plain call with constant flags and no memory involved.
        unsafe {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Self {
            #[cfg(target_os = "macos")]
            helper: std::process::Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &std::process::id().to_string()])
                .spawn()
                .ok(),
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: as above; this clears the request again.
        unsafe {
            use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
            SetThreadExecutionState(ES_CONTINUOUS);
        }
        #[cfg(target_os = "macos")]
        if let Some(mut helper) = self.helper.take() {
            let _ = helper.kill();
            let _ = helper.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owners_words_start_a_long_job() {
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        for (text, every, check_in) in [
            ("Build a shop. Send me updates every 30 minutes", minutes(30), None),
            ("Build it and update me every hour", minutes(60), None),
            ("ok, send me an update every half an hour please", minutes(30), None),
            ("Make the app, I will check in an hour", None, minutes(60)),
            ("Do the report. I'll be back in 2 hours, send updates every 15 min", minutes(15), minutes(120)),
            ("Keep working until it's done", None, None),
            ("Fix all tests while I'm away", None, None),
        ] {
            assert_eq!(Work::from_text(text), Some(Work { every, check_in }), "{text}");
        }
        for text in [
            "Write a script that saves a backup every hour",
            "What is a VPN?",
            "Create a folder called test",
            "Can you check in 5 minutes if the server is up?",
            "Continue",
        ] {
            assert_eq!(Work::from_text(text), None, "{text}");
        }
    }

    #[test]
    fn updates_come_on_time_and_never_pile_up() {
        let gap = Duration::from_millis(30);
        let mut clock = Clock::start(Work { every: Some(gap), check_in: Some(gap) });
        assert!(!clock.due());
        std::thread::sleep(gap * 4);
        assert!(clock.due());
        assert!(!clock.due());
    }
}
