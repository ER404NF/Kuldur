//! The real thing, on a small window of our own in a separate process. It moves
//! the mouse for some seconds, so it only runs when asked:
//!
//! `cargo test --lib real_window -- --ignored --nocapture --test-threads=1`
//!
//! Nothing here touches the owner's programs or saves pictures of them.

use std::process::{Child, Command};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

use super::*;

const ROLE: &str = "KULDUR_TESTBED";

// ------------------------------------------------ the window being tested

unsafe extern "system" fn on_message(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_COMMAND if wparam.0 & 0xffff == 2 => {
                let mut buffer = [0u16; 200];
                let field = GetDlgItem(Some(window), 1).unwrap();
                let count = GetWindowTextW(field, &mut buffer) as usize;
                let text = format!("Saved: {}", String::from_utf16_lossy(&buffer[..count]));
                let _ = SetWindowTextW(GetDlgItem(Some(window), 4).unwrap(), &HSTRING::from(text));
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

/// Not a test: the body of the test window's own process.
#[test]
#[ignore]
fn testbed() {
    let Ok(role) = std::env::var(ROLE) else { return };
    unsafe {
        let module = GetModuleHandleW(None).unwrap();
        let class = WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: module.into(), lpszClassName: w!("Testbed"), hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as _), ..Default::default() };
        RegisterClassW(&class);
        let title = HSTRING::from(format!("Testbed {role}"));
        let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Testbed"), &title, WS_OVERLAPPEDWINDOW | WS_VISIBLE, 120, 120, 460, 300, None, None, Some(module.into()), None).unwrap();
        let add = |class: PCWSTR, text: PCWSTR, style: i32, y: i32, id: isize| {
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style as u32);
            CreateWindowExW(WINDOW_EX_STYLE(0), class, text, style, 20, y, 380, 30, Some(window), Some(HMENU(id as _)), Some(module.into()), None).unwrap();
        };
        let password = if role == "password" { ES_PASSWORD } else { 0 };
        add(w!("EDIT"), w!(""), WS_BORDER.0 as i32 | password | ES_AUTOHSCROLL, 20, 1);
        add(w!("BUTTON"), w!("Save"), BS_PUSHBUTTON, 60, 2);
        add(w!("BUTTON"), w!("Remember"), BS_AUTOCHECKBOX, 100, 3);
        add(w!("STATIC"), w!("Nothing saved"), 0, 140, 4);
        // Never outlive a test that crashed.
        SetTimer(Some(window), 777, 90_000, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_TIMER && message.hwnd == window && message.wParam.0 == 777 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

struct Testbed(Child, #[allow(dead_code)] tempfile::TempDir);

impl Testbed {
    /// A copy under another name, because Kuldur refuses its own program.
    fn start(role: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("testbed.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let child = Command::new(&program)
            .args(["--exact", "tools::desktop::tests::live::testbed", "--ignored", "--nocapture"])
            .env(ROLE, role)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Self(child, folder)
    }
}

impl Drop for Testbed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Live {
    bench: Bench,
}

impl Live {
    async fn on(testbed: &Testbed, role: &str) -> Self {
        let _ = testbed;
        let live = Self { bench: bench(Level::Ask) };
        for _ in 0..100 {
            let open = desktop::screen().windows().unwrap();
            if open.iter().any(|w| w.title == format!("Testbed {role}")) {
                // The controls come a moment after the window.
                tokio::time::sleep(Duration::from_millis(500)).await;
                return live;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the test window did not open");
    }
    async fn call(&mut self, name: &str, args: Value) -> String {
        let asked = &mut self.bench.asked;
        let mut confirm = |what: &str, _: &str, human: bool| {
            asked.push((what.to_string(), human));
            true
        };
        let state = &mut self.bench.state;
        run_on(desktop::screen(), name, &args, &self.bench.sandbox, None, Some(&mut confirm), state).await.result
    }
    async fn act(&mut self, args: Value) -> String {
        let shown = args.to_string();
        let out = self.call("desktop_act", args).await;
        println!("--- {shown}\n{out}");
        out
    }
}

fn number_of(page: &str, what: &str) -> i64 {
    let line = page.lines().find(|l| l.contains(what)).unwrap_or_else(|| panic!("no {what} in {page}"));
    line.split_whitespace().next().unwrap().parse().unwrap()
}

/// Input that does not carry Kuldur's mark, like the owner's.
fn nudge_mouse() {
    let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 3, dy: 0, dwFlags: MOUSEEVENTF_MOVE, ..Default::default() } } };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

#[tokio::test]
#[ignore = "moves the real mouse"]
async fn real_window_is_read_and_used() {
    let testbed = Testbed::start("main");
    let mut live = Live::on(&testbed, "main").await;
    let page = live.call("desktop_look", json!({"window":"testbed"})).await;
    println!("{page}");
    let (field, save, remember) = (number_of(&page, "text field"), number_of(&page, "\"Save\""), number_of(&page, "\"Remember\""));
    assert!(page.contains("Nothing saved"));

    let out = live.act(json!({"action":"type", "control":field, "text":"Grüße, 10% \"ok\" 😀"})).await;
    assert!(out.starts_with("Done") && out.contains("Grüße, 10% \"ok\" 😀"), "{out}");
    let out = live.act(json!({"action":"click", "control":save})).await;
    assert!(out.contains("Saved: Grüße, 10%"), "{out}");
    let out = live.act(json!({"action":"click", "control":remember})).await;
    assert!(out.contains("\"Remember\" [on"), "{out}");
    let out = live.act(json!({"action":"click", "control":field})).await;
    assert!(out.starts_with("Done"), "{out}");
    let out = live.act(json!({"action":"press", "window":"testbed", "text":"backspace"})).await;
    assert!(out.starts_with("Done") && !out.contains("😀"), "{out}");
    // By position: the checkbox again, from where it is in the window.
    let window = desktop::screen().windows().unwrap().into_iter().find(|w| w.title == "Testbed main").unwrap();
    let rect = desktop::screen().read(window.id).unwrap().controls.into_iter().find(|c| c.name == "Remember").unwrap().rect;
    let part = |at: i32, from: i32, size: i32| (at - from) * 1000 / size;
    let (x, y) = (part(rect.left + 15, window.rect.left, window.rect.width()), part((rect.top + rect.bottom) / 2, window.rect.top, window.rect.height()));
    let out = live.act(json!({"action":"click", "window":"testbed", "at":format!("{x},{y}")})).await;
    assert!(out.contains("\"Remember\" [off"), "{out}");
    let out = live.act(json!({"action":"scroll", "window":"testbed", "text":"down 2"})).await;
    assert!(out.starts_with("Done"), "{out}");
    let out = live.act(json!({"action":"drag", "window":"testbed", "at":"500,800", "to":"600,850"})).await;
    assert!(out.starts_with("Done"), "{out}");
    // One question for all of it.
    assert_eq!(live.bench.asked.len(), 1, "{:?}", live.bench.asked);

    // A picture of this one window, whatever lies on top of it.
    let frame = desktop::capture(desktop::screen().as_ref(), Area::Window(window.id)).unwrap();
    assert_eq!((frame.width as i32, frame.height as i32), (window.rect.width(), window.rect.height()));
    let first = frame.rgb[frame.rgb.len() / 2..][..3].to_vec();
    assert!(frame.rgb.chunks(3).any(|p| p != first), "the picture is blank");
    if let Some(folder) = std::env::var_os("KULDUR_TESTBED_PICTURE") {
        std::fs::write(folder, frame.jpeg(1400).unwrap()).unwrap();
    }
}

#[tokio::test]
#[ignore = "moves the real mouse"]
async fn real_window_action_ends_on_owner_input_and_on_stop() {
    let testbed = Testbed::start("main");
    let mut live = Live::on(&testbed, "main").await;
    let page = live.call("desktop_look", json!({"window":"testbed"})).await;
    let field = number_of(&page, "text field");
    // Bring it to the front and start watching, so the timing below is even.
    assert!(live.act(json!({"action":"click", "control":field})).await.starts_with("Done"));
    let long = "a".repeat(1500);
    let hand = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(2500));
        nudge_mouse();
    });
    let out = live.act(json!({"action":"type", "window":"testbed", "text":long})).await;
    hand.join().unwrap();
    assert!(out.contains(TAKEN_OVER) && out.contains("of 1500 characters were typed"), "{out}");

    let stop = Arc::new(AtomicBool::new(false));
    let press = stop.clone();
    // The owner's hand above also makes Kuldur wait for 3 quiet seconds.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5000));
        press.store(true, Ordering::SeqCst);
    });
    let work = live.act(json!({"action":"type", "window":"testbed", "text":long}));
    let out = crate::tools::terminal::stoppable(Some(&stop), work).await;
    assert_eq!(out, format!("ERROR: {STOPPED}"));
    let window = desktop::screen().windows().unwrap().into_iter().find(|w| w.title == "Testbed main").unwrap();
    let typed = || desktop::screen().read(window.id).unwrap().controls.into_iter().find(|c| c.kind == "text field").unwrap();
    let after_stop = typed();
    println!("typed {} characters before Stop", after_stop.value.len());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(typed(), after_stop, "typing went on after Stop");
}

#[tokio::test]
#[ignore = "moves the real mouse"]
async fn real_window_with_a_password_is_refused() {
    let testbed = Testbed::start("password");
    let mut live = Live::on(&testbed, "password").await;
    let page = live.call("desktop_look", json!({"window":"testbed"})).await;
    println!("{page}");
    let field = number_of(&page, "password, off limits");
    let out = live.act(json!({"action":"type", "control":field, "text":"x"})).await;
    assert!(out.contains("password field"), "{out}");
    let out = live.act(json!({"action":"type", "window":"testbed", "text":"x"})).await;
    assert!(out.contains("asks for a password"), "{out}");
    // The layer below refuses on its own too, with the cursor in that field.
    let screen = desktop::screen();
    let window = screen.windows().unwrap().into_iter().find(|w| w.title == "Testbed password").unwrap();
    let rect = screen.read(window.id).unwrap().controls.into_iter().find(|c| c.password).unwrap().rect;
    let part = |at: i32, from: i32, size: i32| (at - from) * 1000 / size;
    let place = Place::Point(part((rect.left + rect.right) / 2, window.rect.left, window.rect.width()), part((rect.top + rect.bottom) / 2, window.rect.top, window.rect.height()));
    let owner = screen.watch_owner().unwrap();
    let guard = Arc::new(Guard::new(owner));
    let why = screen.act(&window, &Input::Type(Some(place), "x".into()), &guard).unwrap_err();
    assert!(why.contains("password field"), "{why}");
}

/// Starts Character Map, looks at it and ends it, unless the owner has it open.
#[tokio::test]
#[ignore = "opens a program"]
async fn real_window_of_a_started_program() {
    let screen = desktop::screen();
    let open = || desktop::screen().windows().unwrap().into_iter().find(|w| w.file() == "charmap.exe");
    assert!(open().is_none(), "Character Map is already open");
    let entry = screen.find_app("Character Map").unwrap();
    let mut live = Live { bench: bench(Level::Ask) };
    let out = live.act(json!({"action":"open", "text":entry.name})).await;
    let window = open();
    let page = live.call("desktop_look", json!({"window":"character map"})).await;
    if let Some(window) = window {
        let _ = Command::new("taskkill").args(["/PID", &window.pid.to_string()]).output();
    }
    println!("{page}");
    assert!(out.contains("opened: w"), "{out}");
    assert!(page.contains("dropdown"), "{page}");
    assert_eq!(live.bench.asked.len(), 1, "{:?}", live.bench.asked);
}

/// Looks at the Start menu list only; opens nothing.
#[test]
#[ignore = "reads the Start menu"]
fn real_start_menu_is_found_and_filtered() {
    let screen = desktop::screen();
    let paint = screen.find_app("Paint").unwrap();
    println!("{paint:?} {:?}", desktop::app_access(&paint));
    assert!(desktop::app_access(&paint).is_ok());
    for name in ["Command Prompt", "Windows PowerShell", "Settings", "Task Manager", "Registry Editor"] {
        match screen.find_app(name) {
            Ok(app) => assert!(desktop::app_access(&app).is_err(), "{app:?}"),
            Err(why) => println!("{name}: {why}"),
        }
    }
}
