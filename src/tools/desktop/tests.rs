use std::{
    path::PathBuf,
    sync::{Mutex, atomic::AtomicBool},
};

use super::*;
use crate::{
    desktop::{App, Frame, Owner, Rect, TAKEN_OVER},
    permissions::AuditLog,
    tools::dispatch,
};

/// A made-up desktop that records what was done to it.
#[derive(Default)]
struct Fake {
    windows: Mutex<Vec<Window>>,
    controls: Mutex<Vec<Control>>,
    done: Mutex<Vec<Input>>,
    owner: Arc<Owner>,
    /// Keep "typing" until the guard ends it.
    slow: bool,
}

const NOTES: &str = "c:\\x\\notes.exe";

fn window(id: isize, path: &str, name: &str, title: &str) -> Window {
    Window {
        id,
        pid: 4,
        path: path.into(),
        name: name.into(),
        class: "Any".into(),
        title: title.into(),
        rect: Rect { left: 0, top: 0, right: 100, bottom: 100 },
        ..Default::default()
    }
}

fn control(id: i32, kind: &'static str, name: &str) -> Control {
    Control { id: vec![id], kind, name: name.into(), ..Default::default() }
}

impl Fake {
    fn new() -> Self {
        Self {
            windows: Mutex::new(vec![
                window(11, NOTES, "Notes", "secret plan - Notes"),
                window(12, "c:\\x\\chrome.exe", "Google Chrome", "News"),
                window(13, "c:\\x\\bitwarden.exe", "Bitwarden", "My vault"),
                window(14, "c:\\x\\paint.exe", "Paint", "drawing"),
                window(15, "c:\\x\\chrome.exe", "Google Chrome", "Kuldur"),
            ]),
            controls: Mutex::new(vec![control(1, "text field", "Body"), control(2, "button", "Save")]),
            ..Default::default()
        }
    }
}

impl Screen for Fake {
    fn windows(&self) -> Result<Vec<Window>, String> {
        Ok(self.windows.lock().unwrap().clone())
    }
    fn read(&self, _: isize) -> Result<Page, String> {
        Ok(Page { controls: self.controls.lock().unwrap().clone(), cut: false })
    }
    fn capture(&self, _: Area) -> Result<Frame, String> {
        Err("no picture".into())
    }
    fn find_app(&self, name: &str) -> Result<App, String> {
        Ok(App { name: name.into(), id: name.into(), target: format!("c:\\x\\{}.exe", name.to_lowercase()) })
    }
    fn open(&self, app: &App, _: &Guard) -> Result<(), String> {
        self.windows.lock().unwrap().push(window(99, &app.target, &app.name, "new"));
        Ok(())
    }
    fn act(&self, _: &Window, input: &Input, guard: &Arc<Guard>) -> Result<(), String> {
        if self.slow {
            loop {
                guard.check()?;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        guard.check()?;
        self.done.lock().unwrap().push(input.clone());
        if let Input::Type(_, text) = input {
            self.controls.lock().unwrap()[0].value = text.clone();
        }
        Ok(())
    }
    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        Ok(self.owner.clone())
    }
}

struct Bench {
    screen: Arc<Fake>,
    sandbox: Sandbox,
    state: TurnState,
    asked: Vec<(String, bool)>,
    answer: bool,
    events: Vec<Event>,
    folder: tempfile::TempDir,
}

fn bench(level: Level) -> Bench {
    let folder = tempfile::tempdir().unwrap();
    let ws = folder.path().join("workspace");
    std::fs::create_dir(&ws).unwrap();
    let audit = AuditLog::new(folder.path().join("logs"));
    let mut sandbox = Sandbox::new(ws.clone(), vec![ws], vec![], true, None, Some(audit)).unwrap();
    sandbox.permissions.desktop = level;
    sandbox.permissions.protected = vec![PathBuf::from("D:\\Agent\\config")];
    Bench {
        screen: Arc::new(Fake::new()),
        sandbox,
        state: TurnState::default(),
        asked: vec![],
        answer: true,
        events: vec![],
        folder,
    }
}

impl Bench {
    async fn call(&mut self, name: &str, args: Value) -> String {
        let answer = self.answer;
        let asked = &mut self.asked;
        let events = &mut self.events;
        let mut confirm = |what: &str, _: &str, human: bool| {
            asked.push((what.to_string(), human));
            answer
        };
        let mut emit = |event| events.push(event);
        run_on(self.screen.clone(), name, &args, &self.sandbox, Some(&mut emit), Some(&mut confirm), &mut self.state)
            .await
            .result
    }
    async fn look(&mut self, window: &str) -> String {
        self.call("desktop_look", json!({"window":window})).await
    }
    async fn act(&mut self, args: Value) -> String {
        self.call("desktop_act", args).await
    }
    fn done(&self) -> usize {
        self.screen.done.lock().unwrap().len()
    }
}

#[tokio::test]
async fn off_is_the_default_and_refuses_everything() {
    let mut b = bench(Level::Off);
    b.sandbox.permissions.auto_approve = true;
    assert!(b.look("Notes").await.contains("turned off"));
    assert!(b.act(json!({"action":"click", "at":"1,1", "window":"Notes"})).await.contains("turned off"));
    assert!(b.asked.is_empty() && !b.state.tainted && b.done() == 0);
    // Through the real dispatcher too, before the desktop is even looked at.
    let out = dispatch("desktop_look", &json!({}), &b.sandbox, None, None, 5, &mut b.state).await;
    assert!(out.contains("turned off"), "{out}");
    let out = dispatch("nope", &json!({}), &b.sandbox, None, None, 5, &mut b.state).await;
    assert!(!out.contains("desktop_"), "{out}");
}

#[tokio::test]
async fn the_owner_is_asked_once_per_program_and_job() {
    let mut b = bench(Level::Ask);
    b.sandbox.permissions.auto_approve = true; // must not answer
    assert!(b.look("Notes").await.contains("1 text field \"Body\""));
    assert!(b.act(json!({"action":"type", "control":1, "text":"hello"})).await.contains("now 1 text field \"Body\" = \"hello\""));
    assert!(b.act(json!({"action":"click", "control":2})).await.contains("nothing visible changed"));
    assert_eq!(b.asked, [("See and use Notes".to_string(), true)]);
    b.look("Paint").await;
    assert_eq!(b.asked.len(), 2);
    assert!(b.asked[1].0.contains("Paint"));
    // The next message is a new job.
    b.state = TurnState::default();
    b.look("Notes").await;
    assert_eq!(b.asked.len(), 3);
}

#[tokio::test]
async fn nobody_to_ask_or_a_no_means_no() {
    let mut b = bench(Level::Ask);
    b.sandbox.permissions.auto_approve = true;
    let args = json!({"window":"Notes"});
    let out = run_on(b.screen.clone(), "desktop_look", &args, &b.sandbox, None, None, &mut b.state).await;
    assert_eq!(out.decision, "no-confirmation-channel");
    b.answer = false;
    assert!(b.look("Notes").await.contains("user declined"));
    assert!(b.look("Notes").await.contains("already declined"));
    assert_eq!(b.asked.len(), 1);
    assert_eq!(b.done(), 0);
}

#[tokio::test]
async fn listing_hides_titles_until_a_program_is_approved() {
    let mut b = bench(Level::Ask);
    let list = b.look("").await;
    assert!(list.contains("w1 Notes") && !list.contains("secret plan"), "{list}");
    assert!(list.contains("Bitwarden (off limits)") && !list.contains("vault"), "{list}");
    assert!(list.contains("(read only)"));
    assert!(b.asked.is_empty());
    b.look("w1").await;
    let list = b.look("").await;
    assert!(list.contains("secret plan") && !list.contains("drawing"), "{list}");
}

#[tokio::test]
async fn off_limits_programs_are_refused_without_asking() {
    for level in [Level::Ask, Level::Allow] {
        let mut b = bench(level);
        assert!(b.look("Bitwarden").await.contains("off limits"));
        assert!(b.act(json!({"action":"click", "window":"Bitwarden", "at":"5,5"})).await.contains("off limits"));
        assert!(b.act(json!({"action":"click", "window":"Chrome", "at":"5,5"})).await.contains("only be read"));
        assert!(b.look("w9").await.contains("not open"));
        assert!(b.look("Kuldur").await.starts_with("ERROR"));
        assert!(b.act(json!({"action":"open", "text":"PowerShell"})).await.contains("run_command"));
        assert!(b.act(json!({"action":"press", "window":"Notes", "text":"win+r"})).await.contains("Windows key"));
        assert!(b.asked.is_empty(), "{:?}", b.asked);
        assert_eq!(b.done(), 0);
    }
}

#[tokio::test]
async fn password_windows_and_kuldurs_own_files_are_left_alone() {
    let mut b = bench(Level::Allow);
    b.look("Notes").await;
    let out = b.act(json!({"action":"type", "control":1, "text":"D:/Agent/config/config.yaml"})).await;
    assert!(out.contains("cannot change your own settings"), "{out}");
    let mut field = control(3, "text field", "PIN");
    field.password = true;
    field.value = "1234".into();
    assert!(!field.line().contains("1234"));
    b.screen.controls.lock().unwrap().push(field);
    assert!(b.look("Notes").await.contains("3 text field \"PIN\" (password, off limits)"));
    assert!(b.act(json!({"action":"click", "control":3})).await.contains("password field"));
    assert!(b.act(json!({"action":"click", "control":2})).await.contains("asks for a password"));
    b.screen.controls.lock().unwrap()[2] = control(4, "text", "Address: D:\\Agent\\config");
    assert!(b.act(json!({"action":"click", "control":2})).await.contains("Kuldur's own settings"));
    assert_eq!(b.done(), 0);
}

#[tokio::test]
async fn what_is_on_the_screen_taints_the_job() {
    let mut b = bench(Level::Ask);
    assert!(!b.state.tainted);
    b.look("Notes").await;
    assert!(b.state.tainted && !b.state.desktop.outside);
    let write = b.sandbox.file_verdict(&b.sandbox.workspace.join("a.txt"), crate::permissions::FileOp::Write, Some(&b.state));
    assert!(write.human);
    for tool in TOOLS {
        assert!(crate::tools::UNTRUSTED_TOOLS.contains(tool));
    }
}

#[tokio::test]
async fn allow_still_asks_when_something_else_may_be_steering() {
    let mut b = bench(Level::Allow);
    b.look("Notes").await;
    b.act(json!({"action":"click", "control":2})).await;
    assert!(b.asked.is_empty());
    // Text read in one program must not drive another one unasked.
    b.look("Paint").await;
    assert_eq!(b.asked.len(), 1);
    let mut b = bench(Level::Allow);
    b.state.tainted = true; // a web page was read first
    b.look("Notes").await;
    b.act(json!({"action":"click", "control":2})).await;
    assert_eq!(b.asked.len(), 1);
    assert!(b.asked[0].1);
}

#[tokio::test]
async fn stop_ends_an_action_at_once() {
    let mut b = bench(Level::Allow);
    b.screen = Arc::new(Fake { slow: true, ..Fake::new() });
    let stop = Arc::new(AtomicBool::new(false));
    let press = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        press.store(true, Ordering::SeqCst);
    });
    let started = std::time::Instant::now();
    let work = b.act(json!({"action":"type", "window":"Notes", "text":"hello"}));
    let out = crate::tools::terminal::stoppable(Some(&stop), work).await;
    assert_eq!(out, format!("ERROR: {STOPPED}"));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(b.done(), 0);
}

#[tokio::test]
async fn the_owners_hand_pauses_kuldur() {
    // In the middle of an action.
    let mut b = bench(Level::Allow);
    b.screen = Arc::new(Fake { slow: true, ..Fake::new() });
    let owner = b.screen.owner.clone();
    let hand = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        owner.touched();
    });
    let out = b.act(json!({"action":"type", "window":"Notes", "text":"hello"})).await;
    hand.await.unwrap();
    assert!(out.contains(TAKEN_OVER), "{out}");
    assert_eq!(b.done(), 0);
    // And before one: Kuldur waits until the owner has been away for a while.
    let mut b = bench(Level::Allow);
    b.screen.owner.touched();
    let started = std::time::Instant::now();
    assert!(b.act(json!({"action":"click", "window":"Notes", "at":"5,5"})).await.starts_with("Done"));
    assert!(started.elapsed() >= QUIET - Duration::from_millis(50));
    let states: Vec<_> = b.events.iter().filter_map(|e| if let Event::Desktop { state, .. } = e { Some(state.as_str()) } else { None }).collect();
    assert_eq!(states, ["paused", "using"]);
}

#[tokio::test]
async fn opening_a_program_covers_its_new_window() {
    let mut b = bench(Level::Ask);
    assert!(b.act(json!({"action":"open", "text":"Calc"})).await.contains("opened: w"));
    b.look("calc").await;
    assert_eq!(b.asked, [("See and use Calc".to_string(), true)]);
}

#[tokio::test]
async fn the_audit_log_has_no_typed_text_and_no_screen_contents() {
    let mut b = bench(Level::Ask);
    b.look("Notes").await;
    let calls = [
        json!({"action":"type", "window":"secret plan", "text":"TYPED-TEXT", "control":1}),
        json!({"action":"press", "window":"Notes", "text":"q"}),
        json!({"action":"press", "window":"Notes", "text":"ctrl+s"}),
        json!({"action":"click", "control":2, "other":["SNEAKY"]}),
    ];
    for args in calls {
        // The dispatcher only reaches the real desktop, so record like it does.
        let mut confirm = |_: &str, _: &str, _: bool| true;
        let out = run_on(b.screen.clone(), "desktop_act", &args, &b.sandbox, None, Some(&mut confirm), &mut b.state).await;
        assert!(out.result.starts_with("Done"), "{}", out.result);
        crate::tools::audited(&b.sandbox, "desktop_act", &args, out.decision, &out.reason, std::time::Instant::now(), out.result);
    }
    let folder = b.folder.path().join("logs");
    let log: String = std::fs::read_dir(folder).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert_eq!(log.lines().count(), 4);
    assert!(log.contains("\"reason\":\"Notes\"") && log.contains("ctrl+s") && log.contains("\"action\":\"type\""), "{log}");
    for hidden in ["TYPED-TEXT", "secret plan", "SNEAKY", "\"q\"", "Body"] {
        assert!(!log.contains(hidden), "{hidden} in {log}");
    }
}

#[tokio::test]
async fn bad_calls_explain_themselves() {
    assert_eq!([scroll_steps("down"), scroll_steps("up 10"), scroll_steps("-3"), scroll_steps("")], [5, -10, -3, 5]);
    let mut b = bench(Level::Allow);
    for (args, why) in [
        (json!({}), "say which window"),
        (json!({"action":"dance", "window":"Notes"}), "unknown action"),
        (json!({"action":"click", "control":77}), "no control 77"),
        (json!({"action":"click", "window":"Notes"}), "give a control number"),
        (json!({"action":"click", "window":"Notes", "at":"middle"}), "such as 500,120"),
        (json!({"action":"drag", "window":"Notes", "at":"1,1"}), "give to as"),
        (json!({"action":"click", "window":"Notes", "at":"1400,20"}), "0 to 1000"),
        (json!({"action":"type", "window":"Notes", "text":"a\u{1b}b"}), "control characters"),
        (json!({"action":"type", "window":"Notes"}), "characters in text"),
    ] {
        let out = b.act(args).await;
        assert!(out.starts_with("ERROR") && out.contains(why), "{out}");
    }
    assert_eq!(b.done(), 0);
}

#[cfg(windows)]
mod live;
