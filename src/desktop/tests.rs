use super::*;

fn window(path: &str, class: &str, title: &str) -> Window {
    Window { id: 1, pid: 4, path: path.into(), class: class.into(), title: title.into(), ..Default::default() }
}

fn refused(w: &Window) -> bool {
    matches!(access(w), Access::Refused(_))
}

#[test]
fn ordinary_programs_may_be_used() {
    for path in ["c:\\windows\\notepad.exe", "c:\\apps\\excel.exe", "c:\\apps\\spotify.exe", "c:\\apps\\settings-sync-notes.exe"] {
        assert_eq!(access(&window(path, "Any", "Some file")), Access::Full, "{path}");
    }
}

#[test]
fn off_limits_programs_are_refused_by_file_name_and_kind_of_window() {
    for file in [
        "cmd", "powershell", "pwsh", "windowsterminal", "wsl", "mintty", "mstsc", "autohotkey64", "systemsettings", "regedit",
        "taskmgr", "mmc", "control", "rundll32", "sechealthui", "consent", "credentialuibroker", "logonui", "1password",
        "bitwarden", "keepassxc", "kuldur", "searchhost",
    ] {
        assert!(refused(&window(&format!("c:\\x\\{file}.exe"), "Any", "Title")), "{file}");
    }
    // A console window belongs to whatever program runs in it.
    for class in ["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS", "Shell_TrayWnd", "Progman", "Credential Dialog Xaml Host"] {
        assert!(refused(&window("c:\\x\\harmless.exe", class, "Title")), "{class}");
    }
}

#[test]
fn renaming_a_program_does_not_help() {
    let mut shell = window("c:\\x\\notes.exe", "Any", "Notes");
    shell.original = "PowerShell.EXE.MUI".into();
    assert!(refused(&shell));
    let mut vault = window("c:\\x\\notes.exe", "Any", "Notes");
    vault.name = "Super Password Manager".into();
    assert!(refused(&vault));
}

#[test]
fn unknown_and_administrator_programs_are_refused() {
    assert!(refused(&window("", "Any", "Title")));
    let mut admin = window("c:\\x\\editor.exe", "Any", "Title");
    admin.elevated = true;
    assert!(refused(&admin));
    let mut own = window("c:\\x\\editor.exe", "Any", "Title");
    own.pid = std::process::id();
    assert!(refused(&own));
}

#[test]
fn browsers_files_and_editors_are_read_only_and_kuldur_itself_is_hidden() {
    let browser = |title: &str| access(&window("c:\\x\\chrome.exe", "Chrome_WidgetWin_1", title));
    assert!(matches!(browser("News - Google Chrome"), Access::Read(_)));
    assert!(matches!(browser("Kuldur"), Access::Refused(_)));
    assert!(matches!(browser("Kuldur - Google Chrome"), Access::Refused(_)));
    assert!(matches!(access(&window("c:\\x\\unknown.exe", "MozillaWindowClass", "Page")), Access::Read(_)));
    assert!(matches!(access(&window("c:\\windows\\explorer.exe", "CabinetWClass", "Documents")), Access::Read(_)));
    // The Run box.
    assert!(refused(&window("c:\\windows\\explorer.exe", "#32770", "Run")));
    assert!(matches!(access(&window("c:\\x\\code.exe", "Chrome_WidgetWin_1", "main.rs")), Access::Read(_)));
}

#[test]
fn only_usable_programs_can_be_opened() {
    let app = |name: &str, target: &str| App { name: name.into(), id: name.into(), target: target.into() };
    assert!(app_access(&app("Notepad", "")).is_ok());
    assert!(app_access(&app("Paint", "c:\\windows\\mspaint.exe")).is_ok());
    for (name, target) in [
        ("Terminal", ""),
        ("Settings", ""),
        ("Command Prompt", "c:\\windows\\system32\\cmd.exe"),
        ("My notes", "c:\\windows\\system32\\cmd.exe"),
        ("Windows PowerShell", ""),
        ("Google Chrome", "c:\\x\\chrome.exe"),
        ("Helper", "c:\\x\\helper.bat"),
        ("Bitwarden", ""),
    ] {
        assert!(app_access(&app(name, target)).is_err(), "{name} {target}");
    }
}

#[test]
fn keys_that_leave_the_program_are_refused() {
    assert_eq!(parse_keys("Ctrl+S").unwrap(), Combo { ctrl: true, key: 0x53, ..Default::default() });
    assert_eq!(parse_keys("enter").unwrap().key, 0x0D);
    assert_eq!(parse_keys("shift+F10").unwrap(), Combo { shift: true, key: 0x79, ..Default::default() });
    for keys in [
        "win", "win+r", "Windows+R", "super+x", "ctrl+win+d", "alt+tab", "shift+alt+tab", "alt+esc", "ctrl+esc",
        "ctrl+shift+esc", "ctrl+alt+del", "ctrl+alt+t", "printscreen", "f13", "", "ctrl+", "ctrl+k+s",
    ] {
        assert!(parse_keys(keys).is_err(), "{keys}");
    }
}

#[test]
fn positions_do_not_depend_on_scaling_or_monitor() {
    let left_monitor = Rect { left: -1920, top: 100, right: -920, bottom: 600 };
    assert_eq!(left_monitor.at(0, 0), (-1920, 100));
    assert_eq!(left_monitor.at(1000, 1000), (-921, 599));
    assert_eq!(left_monitor.at(9000, -5), (-921, 100));
}

#[test]
fn control_numbers_never_change_meaning() {
    let control = |id: i32, name: &str| Control { id: vec![id], kind: "button", name: name.into(), ..Default::default() };
    let mut job = Job::default();
    assert_eq!(job.number(1, &[control(1, "A"), control(2, "B")]), [1, 2]);
    assert_eq!(job.number(1, &[control(3, "New"), control(2, "B")]), [3, 2]);
    // The same control id in another window is another control.
    assert_eq!(job.number(2, &[control(1, "Other")]), [4]);
    assert_eq!(job.control(1).unwrap().1.name, "A");
    assert!(job.control(0).is_none() && job.control(9).is_none());
}

struct Painted(Vec<Window>);
impl Screen for Painted {
    fn windows(&self) -> Result<Vec<Window>, String> {
        Ok(self.0.clone())
    }
    fn read(&self, _: isize) -> Result<Page, String> {
        unreachable!()
    }
    fn capture(&self, _: Area) -> Result<Frame, String> {
        Ok(Frame { rect: Rect { left: 10, top: 0, right: 14, bottom: 2 }, width: 4, height: 2, rgb: vec![255; 24] })
    }
    fn find_app(&self, _: &str) -> Result<App, String> {
        unreachable!()
    }
    fn open(&self, _: &App, _: &Guard) -> Result<(), String> {
        unreachable!()
    }
    fn act(&self, _: &Window, _: &Input, _: &Arc<Guard>) -> Result<(), String> {
        unreachable!()
    }
    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        unreachable!()
    }
}

#[test]
fn screen_pictures_leave_out_programs_that_are_off_limits() {
    let mut vault = window("c:\\x\\bitwarden.exe", "Any", "Vault");
    vault.rect = Rect { left: 12, top: 1, right: 99, bottom: 99 };
    let mut notes = window("c:\\x\\notepad.exe", "Any", "Notes");
    notes.rect = Rect { left: 0, top: 0, right: 99, bottom: 99 };
    let frame = capture(&Painted(vec![vault, notes]), Area::Monitor(0)).unwrap();
    let shown: Vec<bool> = frame.rgb.chunks(3).map(|p| p[0] != 0).collect();
    assert_eq!(shown, [true, true, true, true, true, true, false, false]);
    assert!(!frame.jpeg(100).unwrap().is_empty());
}

fn shown(windows: Vec<Window>) -> Vec<bool> {
    capture(&Painted(windows), Area::Monitor(0)).unwrap().rgb.chunks(3).map(|p| p[0] != 0).collect()
}

/// The desktop is a refused window behind all others: only what nothing covers is black.
#[test]
fn the_desktop_behind_the_windows_does_not_black_out_everything() {
    let mut desktop = window("c:\\windows\\explorer.exe", "Progman", "Program Manager");
    desktop.rect = Rect { left: -1920, top: 0, right: 1920, bottom: 1080 };
    let mut notes = window("c:\\x\\notepad.exe", "Any", "Notes");
    notes.rect = Rect { left: 0, top: 0, right: 12, bottom: 99 };
    let mut vault = window("c:\\x\\bitwarden.exe", "Any", "");
    vault.rect = Rect { left: 11, top: 1, right: 13, bottom: 2 };
    assert_eq!(shown(vec![desktop.clone()]), [false; 8]);
    assert_eq!(shown(vec![notes.clone(), desktop.clone()]), [true, true, false, false, true, true, false, false]);
    assert_eq!(shown(vec![vault, notes, desktop.clone()]), [true, true, false, false, true, false, false, false]);
    // Another program cannot pass for the desktop.
    desktop.path = "c:\\x\\bitwarden.exe".into();
    assert_eq!(shown(vec![desktop]), [false; 8]);
}

/// Prints and saves nothing of what is on the screen, only how much is black.
#[cfg(windows)]
#[test]
#[ignore = "looks at the real screen"]
fn real_screen_is_not_all_black() {
    let screen = screen();
    let all = screen.all_windows().unwrap();
    let bar = all.iter().find(|w| w.class == "Shell_TrayWnd").expect("the taskbar has no title but is listed");
    assert!(screen.windows().unwrap().iter().all(|w| w.id != bar.id));
    let started = std::time::Instant::now();
    let frame = capture(screen.as_ref(), Area::Monitor(0)).unwrap();
    let took = started.elapsed();
    let black = |x: i32, y: i32| {
        let at = ((y - frame.rect.top) as usize * frame.width as usize + (x - frame.rect.left) as usize) * 3;
        frame.rgb[at..at + 3] == [0, 0, 0]
    };
    assert!((bar.rect.left..bar.rect.right).step_by(7).all(|x| black(x, bar.rect.top + 5)), "the taskbar is black");
    let dark = frame.rgb.chunks(3).filter(|p| **p == [0, 0, 0]).count() * 100 / (frame.rgb.len() / 3);
    println!("{} windows, {dark}% black, {took:?}", all.len());
    assert!(dark < 100, "nothing is left to see");
}

#[cfg(windows)]
#[test]
fn other_systems_say_it_is_not_available() {
    let screen: &dyn Screen = &other::Native;
    let guard = Arc::new(Guard::new(Arc::default()));
    let answers = [
        screen.windows().err(),
        screen.read(1).err(),
        screen.capture(Area::Monitor(0)).err(),
        screen.find_app("x").err(),
        screen.open(&App::default(), &guard).err(),
        screen.act(&Window::default(), &Input::Focus, &guard).err(),
        screen.watch_owner().err(),
    ];
    assert!(answers.iter().all(|a| a.as_deref() == Some(UNAVAILABLE)));
}

#[test]
fn guard_ends_on_stop_and_on_the_owners_hand() {
    let owner = Arc::new(Owner::default());
    assert!(owner.away_for(Duration::from_secs(3)));
    let guard = Guard::new(owner.clone());
    assert!(guard.check().is_ok());
    owner.touched();
    assert_eq!(guard.check().unwrap_err(), TAKEN_OVER);
    assert!(!owner.away_for(Duration::from_secs(3)));
    let guard = Guard::new(owner);
    guard.stop.store(true, Ordering::SeqCst);
    assert_eq!(guard.check().unwrap_err(), STOPPED);
}
