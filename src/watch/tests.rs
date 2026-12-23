use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

use async_trait::async_trait;

use super::{
    cut::tests::{silence, voice},
    see::{Look, Pace, Sketch, picture},
    *,
};
use crate::desktop::{App, Area, Control, Frame, Guard, Input, Owner, Page, Rect, Window};

// ---------------------------------------------------------------- stand-ins

#[derive(Default)]
struct FakeScreen {
    windows: Mutex<Vec<Window>>,
    pages: Mutex<HashMap<isize, Page>>,
    color: Mutex<u8>,
    reads: AtomicUsize,
    captured: Mutex<Vec<Area>>,
    unknown_passwords: AtomicBool,
}

fn window(id: isize, file: &str, title: &str) -> Window {
    Window {
        id,
        pid: 4,
        path: format!("c:\\x\\{file}.exe"),
        name: file.into(),
        title: title.into(),
        rect: Rect { left: 0, top: 0, right: 200, bottom: 100 },
        ..Default::default()
    }
}
fn text(id: i32, text: &str) -> Control {
    Control { id: vec![id], kind: "text", name: text.into(), rect: Rect { left: 0, top: 0, right: 9, bottom: 9 }, ..Default::default() }
}

impl FakeScreen {
    fn with(windows: Vec<Window>) -> Arc<Self> {
        Arc::new(Self { windows: Mutex::new(windows), color: Mutex::new(90), ..Default::default() })
    }
    fn says(&self, id: isize, controls: Vec<Control>) {
        self.pages.lock().unwrap().insert(id, Page { controls, cut: false });
        *self.color.lock().unwrap() ^= 0x10;
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl Screen for FakeScreen {
    fn windows(&self) -> Result<Vec<Window>, String> {
        Ok(self.windows.lock().unwrap().iter().filter(|w| !w.title.is_empty()).cloned().collect())
    }
    fn all_windows(&self) -> Result<Vec<Window>, String> {
        Ok(self.windows.lock().unwrap().clone())
    }
    fn read(&self, id: isize) -> Result<Page, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.pages.lock().unwrap().get(&id).cloned().unwrap_or_default())
    }
    fn capture(&self, area: Area) -> Result<Frame, String> {
        self.captured.lock().unwrap().push(area);
        let color = *self.color.lock().unwrap();
        Ok(Frame { rect: Rect { left: 0, top: 0, right: 200, bottom: 100 }, width: 200, height: 100, rgb: vec![color; 200 * 100 * 3] })
    }
    fn passwords(&self, id: isize) -> Result<Vec<Rect>, String> {
        if self.unknown_passwords.load(Ordering::SeqCst) {
            return Err("unknown".into());
        }
        let pages = self.pages.lock().unwrap();
        Ok(pages.get(&id).into_iter().flat_map(|p| &p.controls).filter(|c| c.password).map(|c| c.rect).collect())
    }
    fn find_app(&self, _: &str) -> Result<App, String> {
        unreachable!("Live never opens programs")
    }
    fn open(&self, _: &App, _: &Guard) -> Result<(), String> {
        unreachable!("Live never opens programs")
    }
    fn act(&self, _: &Window, _: &Input, _: &Arc<Guard>) -> Result<(), String> {
        unreachable!("Live never uses programs")
    }
    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        unreachable!()
    }
}

/// Plays one recording per source, then silence, at real speed.
#[derive(Default)]
struct FakeEars {
    computer: Vec<i16>,
    microphone: Vec<i16>,
    playing: bool,
    running: Arc<AtomicUsize>,
}

impl Ears for FakeEars {
    fn listen(&self, source: Source, stop: &AtomicBool, sink: &mut dyn FnMut(&[i16], bool)) -> Result<(), String> {
        self.running.fetch_add(1, Ordering::SeqCst);
        let sound = if source == Source::Computer { &self.computer } else { &self.microphone };
        let mut sound = sound.chunks(1600);
        while !stop.load(Ordering::SeqCst) {
            sink(sound.next().unwrap_or(&[0; 1600]), self.playing);
            std::thread::sleep(Duration::from_millis(10));
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeSpeech(&'static str);
#[async_trait]
impl Speech for FakeSpeech {
    async fn text(&self, _: &[i16]) -> Result<String, String> {
        Ok(self.0.into())
    }
}

#[derive(Default)]
struct FakeEyes {
    asked: AtomicUsize,
    slow: bool,
}
#[async_trait]
impl Eyes for FakeEyes {
    async fn look(&self, _: String) -> Result<Look, String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        Ok(Look { text: "A cat on a sofa.".into(), swapped: true })
    }
}

fn parts(ears: FakeEars, words: &'static str, screen: Arc<FakeScreen>) -> Parts {
    Parts { ears: Arc::new(ears), speech: Arc::new(FakeSpeech(words)), screen, eyes: Arc::new(FakeEyes::default()), busy: Arc::new(Semaphore::new(1)) }
}
fn quiet() -> Parts {
    parts(FakeEars::default(), "", FakeScreen::with(vec![window(1, "notepad", "Notes")]))
}
fn hear(computer: bool, microphone: bool, hands_free: bool) -> Options {
    Options { computer, microphone, hands_free, ..Default::default() }
}
fn see(target: Target) -> Options {
    Options { watch: Some(target), ..Default::default() }
}
fn speech() -> Vec<i16> {
    [silence(300), voice(1200, 0.2), silence(700)].concat()
}
async fn next(feed: &mut broadcast::Receiver<Message>, kind: &str) -> Message {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let message = feed.recv().await.unwrap();
            if message.body["type"] == kind {
                return message;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind}"))
}

// ---------------------------------------------------------------- start rules

#[tokio::test(flavor = "multi_thread")]
async fn off_until_started_and_ends_with_its_window() {
    let tmp = tempfile::tempdir().unwrap();
    let audit = AuditLog::new(PathBuf::from(tmp.path()));
    let hub = Hub::default();
    assert_eq!(hub.subscribe().0["on"], false);
    assert!(hub.notes("anything").is_none());
    let ears = FakeEars { computer: speech(), ..Default::default() };
    let running = ears.running.clone();
    let (_, mut feed) = hub.subscribe();
    hub.set(7, hear(true, false, true), parts(ears, "The secret word is banana.", FakeScreen::with(vec![])), Some(&audit)).unwrap();
    let status = hub.subscribe().0;
    assert_eq!((&status["on"], &status["options"]["computer"], &status["options"]["microphone"]), (&json!(true), &json!(true), &json!(false)));
    assert_eq!(status["options"]["hands_free"], false, "hands-free needs the microphone");
    next(&mut feed, "caption").await;
    assert!(hub.notes("").unwrap().contains("computer sound: The secret word is banana."));
    // Another window can neither take it over nor end it by closing.
    assert!(hub.set(8, hear(true, true, false), quiet(), Some(&audit)).unwrap_err().contains("another Kuldur window"));
    hub.left(8, Some(&audit));
    assert_eq!(hub.subscribe().0["on"], true);
    hub.left(7, Some(&audit));
    assert_eq!(hub.subscribe().0["on"], false);
    assert!(hub.notes("banana").is_none(), "nothing is remembered afterwards");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(running.load(Ordering::SeqCst), 0, "the recording really ends");
    // The audit knows that and what kind, never what was heard.
    let log: String = std::fs::read_dir(tmp.path()).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert!(log.contains("live_start") && log.contains("live_stop") && log.contains("computer sound"), "{log}");
    assert!(!log.contains("banana"));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_new_is_switched_on_while_the_model_works() {
    let hub = Hub::default();
    let busy = quiet();
    let turn = busy.busy.clone().try_acquire_owned().unwrap();
    assert!(hub.set(1, hear(false, true, false), busy.clone(), None).unwrap_err().contains("working"));
    drop(turn);
    hub.set(1, hear(true, true, false), busy.clone(), None).unwrap();
    let _turn = busy.busy.clone().try_acquire_owned().unwrap();
    assert!(hub.set(1, hear(true, true, true), busy.clone(), None).is_err());
    assert!(hub.set(1, Options { watch: Some(Target::Window(1)), ..hear(true, true, false) }, busy.clone(), None).is_err());
    // Less is always fine.
    hub.set(1, hear(false, true, false), busy.clone(), None).unwrap();
    assert_eq!(hub.subscribe().0["options"]["computer"], false);
    hub.set(1, Options::default(), busy, None).unwrap();
    assert_eq!(hub.subscribe().0["on"], false);
}

#[test]
fn the_model_has_no_tool_for_it() {
    for tool in crate::tools::tool_schemas().iter().chain(&crate::tools::desktop::schemas()) {
        let name = tool.pointer("/function/name").and_then(Value::as_str).unwrap();
        assert!(!["live", "listen", "microphone", "record", "watch_screen"].iter().any(|w| name.contains(w)), "{name}");
    }
}

// ---------------------------------------------------------------- hands-free

#[tokio::test(flavor = "multi_thread")]
async fn a_spoken_sentence_becomes_a_message_for_its_own_window_only() {
    let hub = Hub::default();
    let (_, mut feed) = hub.subscribe();
    let ears = FakeEars { microphone: speech(), ..Default::default() };
    hub.set(3, hear(false, true, true), parts(ears, "What time is it?", FakeScreen::with(vec![])), None).unwrap();
    let said = next(&mut feed, "say").await;
    assert_eq!((said.only, &said.body["text"]), (Some(3), &json!("What time is it?")));
    assert!(hub.notes("").is_none(), "the owner's own message is not repeated as something heard");
}

#[tokio::test(flavor = "multi_thread")]
async fn sound_from_the_computer_or_during_a_job_is_never_a_message() {
    for (playing, working) in [(true, false), (false, true)] {
        let hub = Hub::default();
        let (_, mut feed) = hub.subscribe();
        let ears = FakeEars { microphone: speech(), playing, ..Default::default() };
        let parts = parts(ears, "Yes, allow it.", FakeScreen::with(vec![]));
        let busy = parts.busy.clone();
        hub.set(3, hear(false, true, true), parts, None).unwrap();
        // A job that waits for an approval holds this permit.
        let _turn = working.then(|| busy.try_acquire_owned().unwrap());
        let unsent = next(&mut feed, "unsent").await;
        assert_eq!(unsent.body["text"], "Yes, allow it.");
        // It is only something heard in the room, which taints a message that carries it.
        assert!(hub.notes("").unwrap().contains("microphone: Yes, allow it."));
        while let Ok(message) = feed.try_recv() {
            assert_ne!(message.body["type"], "say");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn kuldurs_own_voice_is_not_heard() {
    let hub = Hub::default();
    let (_, mut feed) = hub.subscribe();
    let later = [silence(2000), speech()].concat();
    let ears = FakeEars { computer: later.clone(), microphone: later, ..Default::default() };
    hub.set(3, hear(true, true, true), parts(ears, "Here is my answer.", FakeScreen::with(vec![])), None).unwrap();
    hub.speaking(4, true); // not the owner's window: ignored
    hub.speaking(3, true);
    let unsent = next(&mut feed, "unsent").await;
    assert_eq!(unsent.body["text"], "Here is my answer.");
    assert!(!hub.notes("").unwrap().contains("computer sound"));
}

// ---------------------------------------------------------------- seeing

fn watcher(screen: &Arc<FakeScreen>, target: Target) -> Watcher {
    Watcher::new(screen.clone(), target).unwrap().0
}

#[test]
fn reads_only_when_the_picture_changed_and_reports_what_is_new() {
    let screen = FakeScreen::with(vec![window(1, "notepad", "Notes")]);
    let long = "The meeting starts at nine and ends at ten.";
    screen.says(1, vec![text(1, long)]);
    let mut watcher = watcher(&screen, Target::Window(1));
    let mut now = Instant::now();
    let mut tick = |watcher: &mut Watcher| {
        now += Duration::from_secs(1);
        watcher.tick(now).unwrap()
    };
    assert_eq!(tick(&mut watcher).note.unwrap(), format!("notepad: {long}"));
    for _ in 0..10 {
        assert_eq!(tick(&mut watcher), see::Seen::default());
    }
    assert_eq!(screen.reads(), 1, "an unchanged picture is not read again");
    screen.says(1, vec![text(1, &format!("{long} Bring the report.")), text(2, "Saved"), text(3, "12:01")]);
    assert_eq!(tick(&mut watcher).note.unwrap(), "notepad: ...Bring the report. | Saved");
    assert_eq!(screen.reads(), 2);
}

#[test]
fn a_video_is_read_less_and_less_often_and_asks_for_a_look() {
    let screen = FakeScreen::with(vec![window(1, "player", "Clip")]);
    let mut watcher = watcher(&screen, Target::Window(1));
    let start = Instant::now();
    let mut looks = 0;
    for second in 0..60 {
        screen.says(1, vec![text(1, "Clip")]);
        looks += usize::from(watcher.tick(start + Duration::from_secs(second)).unwrap().want_look);
    }
    assert!(screen.reads() <= 8, "{} reads in a minute", screen.reads());
    assert!(looks > 0);
}

#[test]
fn sketches_notice_small_changes() {
    let mut frame = Frame { rect: Rect::default(), width: 1920, height: 1080, rgb: vec![255; 1920 * 1080 * 3] };
    let before = Sketch::of(&frame);
    assert_eq!(before.change(&Sketch::of(&frame)), 0.0);
    // One small letter.
    for y in 500..510 {
        for x in 700..702 {
            let at = (y * 1920 + x) * 3;
            frame.rgb[at..at + 3].fill(0);
        }
    }
    let after = Sketch::of(&frame);
    assert!(before.change(&after) > 0.0 && before.change(&after) < 0.01);
    frame.rgb.fill(0);
    assert_eq!(before.change(&Sketch::of(&frame)), 1.0);
}

#[test]
fn windows_off_limits_are_never_pictured_or_read() {
    let screen = FakeScreen::with(vec![window(1, "keepassxc", "Vault"), window(2, "powershell", "Shell"), window(3, "chrome", "News - Google Chrome")]);
    for id in [1, 2] {
        assert!(Watcher::new(screen.clone(), Target::Window(id)).err().unwrap().contains("may not look"));
        assert!(picture(screen.as_ref(), Target::Window(id)).is_err());
    }
    assert!(Watcher::new(screen.clone(), Target::Window(99)).is_err());
    assert!(screen.captured.lock().unwrap().is_empty() && screen.reads() == 0);
    // A browser may be watched, but not once it shows Kuldur or the window is another program's.
    let mut watcher = watcher(&screen, Target::Window(3));
    assert!(watcher.tick(Instant::now()).unwrap().now.is_some());
    let captured = screen.captured.lock().unwrap().len();
    screen.windows.lock().unwrap()[2].title = "Kuldur - Google Chrome".into();
    assert!(watcher.tick(Instant::now()).unwrap().hidden.is_some());
    screen.windows.lock().unwrap()[2] = window(3, "notepad", "Reused number");
    assert!(watcher.tick(Instant::now()).unwrap().gone);
    assert_eq!(screen.captured.lock().unwrap().len(), captured);
}

#[test]
fn the_whole_screen_skips_and_blacks_out_what_is_off_limits() {
    // A pop-up without a title, as password managers have.
    let mut vault = window(1, "keepassxc", "");
    vault.rect = Rect { left: 0, top: 0, right: 100, bottom: 100 };
    let screen = FakeScreen::with(vec![vault, window(2, "notepad", "Notes")]);
    screen.says(1, vec![text(1, "master key")]);
    let mut field = text(2, "Password");
    field.password = true;
    field.rect = Rect { left: 150, top: 0, right: 200, bottom: 100 };
    field.value = "never here".into();
    screen.says(2, vec![text(1, "Hello world"), field]);
    let mut watcher = watcher(&screen, Target::Screen(0));
    let (_, now) = watcher.tick(Instant::now()).unwrap().now.unwrap();
    assert_eq!(now, "Hello world | Password (password field)");
    let shades = |picture: String| {
        use base64::Engine;
        let jpeg = base64::engine::general_purpose::STANDARD.decode(picture).unwrap();
        let image = image::load_from_memory(&jpeg).unwrap().to_luma8();
        [50, 125, 175].map(|x| image.get_pixel(x, 50).0[0] > 40)
    };
    assert_eq!(shades(picture(screen.as_ref(), Target::Screen(0)).unwrap()), [false, true, false]);
    // When password fields cannot be checked, the window counts as private.
    screen.unknown_passwords.store(true, Ordering::SeqCst);
    assert_eq!(shades(picture(screen.as_ref(), Target::Screen(0)).unwrap()), [false, false, false]);
    assert!(picture(screen.as_ref(), Target::Window(2)).is_err());
}

#[test]
fn looks_are_few_and_chat_goes_first() {
    let mut pace = Pace::default();
    let start = Instant::now();
    let at = |s: u64| start + Duration::from_secs(s);
    assert!(pace.may_look(at(0), false));
    assert!(!pace.may_look(at(1), true));
    assert!(!pace.may_look(at(5), false), "a follow-up question may come");
    assert!(pace.may_look(at(12), false));
    pace.looked(at(12), &Ok(Look { text: String::new(), swapped: false }));
    assert!(!pace.may_look(at(25), false) && pace.may_look(at(33), false));
    pace.looked(at(33), &Ok(Look { text: String::new(), swapped: true }));
    assert!(!pace.may_look(at(100), false) && pace.may_look(at(154), false));
    pace.looked(at(154), &Err("no vision model".into()));
    assert!(!pace.may_look(at(400), false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_becomes_a_note_and_a_chat_message_ends_it() {
    let screen = FakeScreen::with(vec![window(1, "player", "Clip")]);
    let options = Options { look: true, ..see(Target::Window(1)) };
    let hub = Hub::default();
    let (_, mut feed) = hub.subscribe();
    hub.set(1, options.clone(), parts(FakeEars::default(), "", screen.clone()), None).unwrap();
    while next(&mut feed, "seen").await.body["source"] != "picture" {}
    assert!(hub.notes("").unwrap().contains("screen picture: A cat on a sofa."));
    hub.stop(None);

    let eyes = Arc::new(FakeEyes { slow: true, ..Default::default() });
    let parts = Parts { eyes: eyes.clone(), ..parts(FakeEars::default(), "", screen) };
    let busy = parts.busy.clone();
    hub.set(1, options, parts, None).unwrap();
    while eyes.asked.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let shared = hub.session.lock().unwrap().as_ref().unwrap().shared.clone();
    assert!(!shared.want_look.load(Ordering::SeqCst));
    let _turn = busy.try_acquire_owned().unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(shared.want_look.load(Ordering::SeqCst), "given up at once, to be tried again later");
    assert_eq!(eyes.asked.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------- the real thing

/// Plays a clip and listens to it for a few seconds. Give the clip (16 kHz WAV)
/// and one word per `;` that must be heard:
/// KULDUR_LIVE_CLIP=clip.wav KULDUR_LIVE_WORDS="giraffe;pancakes" cargo test --lib live_sound -- --ignored --nocapture
/// Prints only the expected words and times, never what else was playing.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "plays sound and records the computer's sound for a few seconds"]
async fn live_sound() {
    let clip = std::env::var("KULDUR_LIVE_CLIP").unwrap();
    let words = std::env::var("KULDUR_LIVE_WORDS").unwrap().to_lowercase();
    let whisper = crate::voice::Whisper::locate(std::path::Path::new(crate::ROOT)).expect("whisper");
    struct Real(tokio::sync::Mutex<crate::voice::Warm>);
    #[async_trait]
    impl Speech for Real {
        async fn text(&self, samples: &[i16]) -> Result<String, String> {
            let started = Instant::now();
            let text = self.0.lock().await.transcribe(samples).await.map_err(|e| e.to_string());
            let loudest = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            println!("{:.1} s of sound (loudest {loudest}) written down in {} ms: {}", samples.len() as f64 / 16000.0, started.elapsed().as_millis(), text.as_ref().map_or_else(|e| e.clone(), |t| format!("{} letters", t.len())));
            text
        }
    }
    let speech = Arc::new(Real(tokio::sync::Mutex::new(crate::voice::Warm::new(whisper, "auto"))));
    let hub = Hub::default();
    let (_, mut feed) = hub.subscribe();
    hub.set(1, hear(true, false, false), Parts { ears: ears(), speech, ..quiet() }, None).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut player = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", "(New-Object System.Media.SoundPlayer $env:KULDUR_LIVE_CLIP).PlaySync()"])
        .env("KULDUR_LIVE_CLIP", clip)
        .spawn()
        .unwrap();
    println!("problems: {}", hub.subscribe().0["problems"]);
    let mut missing: Vec<&str> = words.split(';').collect();
    while !missing.is_empty() {
        let caption = next(&mut feed, "caption").await.body;
        let text = caption["text"].as_str().unwrap().to_lowercase();
        let found: Vec<&str> = missing.iter().copied().filter(|w| text.contains(w)).collect();
        println!("heard {found:?}, {} ms after it was said", caption["delay_ms"]);
        missing.retain(|w| !found.contains(w));
    }
    hub.stop(None);
    let _ = player.wait();
}

/// Follow a real window for about 25 seconds. Use a test window of your own with
/// changing text and a password field:
/// KULDUR_LIVE_WINDOW="Live test window" cargo test --lib live_window -- --ignored --nocapture
#[cfg(windows)]
#[test]
#[ignore = "needs a test window on the screen"]
fn live_window() {
    let title = std::env::var("KULDUR_LIVE_WINDOW").unwrap();
    let screen = crate::desktop::screen();
    let window = screen.windows().unwrap().into_iter().find(|w| w.title == title).expect("the test window");
    let target = Target::Window(window.id);
    let (mut watcher, _) = Watcher::new(screen.clone(), target).unwrap();
    let (mut idle, mut read, mut notes) = (Vec::new(), Vec::new(), 0);
    for _ in 0..25 {
        let started = Instant::now();
        let seen = watcher.tick(started).unwrap();
        let took = started.elapsed().as_millis();
        if seen.now.is_some() { &mut read } else { &mut idle }.push(took);
        if let Some(note) = seen.note {
            notes += 1;
            println!("{note}  (look at the picture: {})", seen.want_look);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    println!("unchanged: {idle:?} ms\nchanged and read: {read:?} ms");
    assert!(notes >= 2);

    let fields = screen.passwords(window.id).unwrap();
    assert!(!fields.is_empty(), "the test window has a password field");
    let started = Instant::now();
    let jpeg = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, picture(screen.as_ref(), target).unwrap()).unwrap();
    println!("picture for the vision model: {} KB in {} ms", jpeg.len() / 1024, started.elapsed().as_millis());
    let image = image::load_from_memory(&jpeg).unwrap().to_rgb8();
    let scale = f64::from(image.width()) / f64::from(window.rect.right - window.rect.left);
    let middle = |a: i32, b: i32, from: i32| (f64::from((a + b) / 2 - from) * scale) as u32;
    let pixel = image.get_pixel(middle(fields[0].left, fields[0].right, window.rect.left), middle(fields[0].top, fields[0].bottom, window.rect.top));
    assert!(pixel.0.iter().all(|v| *v < 30), "the password field is black, not {pixel:?}");
}
