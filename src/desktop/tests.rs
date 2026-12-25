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
    assert_eq!(parse_for("Ctrl+S", false).unwrap(), Combo { ctrl: true, key: 0x53, ..Default::default() });
    assert_eq!(parse_for("enter", false).unwrap().key, 0x0D);
    assert_eq!(parse_for("shift+F10", false).unwrap(), Combo { shift: true, key: 0x79, ..Default::default() });
    for keys in [
        "win", "win+r", "Windows+R", "super+x", "ctrl+win+d", "alt+tab", "shift+alt+tab", "alt+esc", "ctrl+esc",
        "ctrl+shift+esc", "ctrl+alt+del", "ctrl+alt+t", "printscreen", "f13", "", "ctrl+", "ctrl+k+s",
    ] {
        assert!(parse_for(keys, false).is_err(), "{keys}");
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

// ---------------------------------------------------------------- macOS rules, checked everywhere

fn mac(id: &str, file: &str, title: &str) -> Window {
    let class = macos_rules::NORMAL.into();
    Window { original: id.into(), class, ..window(&format!("/applications/x.app/contents/macos/{file}"), "", title) }
}

#[test]
fn mac_programs_are_told_apart_by_bundle_id_and_name() {
    for (id, file) in [("com.apple.textedit", "textedit"), ("com.apple.calculator", "calculator"), ("com.spotify.client", "spotify"), ("com.apple.dockside", "dockside")] {
        assert_eq!(access(&mac(id, file, "Some file")), Access::Full, "{id}");
    }
    for (id, file) in [
        ("com.apple.terminal", "terminal"), ("com.googlecode.iterm2", "iterm2"), ("dev.warp.warp-stable", "stable"),
        ("com.mitchellh.ghostty", "ghostty"), ("com.apple.systempreferences", "system settings"),
        ("com.apple.keychainaccess", "keychain access"), ("com.apple.passwords", "passwords"),
        ("com.1password.1password", "1password"), ("com.bitwarden.desktop", "bitwarden"),
        ("com.apple.securityagent", "securityagent"), ("com.apple.loginwindow", "loginwindow"),
        ("com.apple.localauthentication.uiagent", "coreauthui"), ("com.apple.usernotificationcenter", "usernotificationcenter"),
        ("com.apple.scripteditor2", "script editor"), ("com.apple.automator", "automator"), ("com.apple.shortcuts", "shortcuts"),
        ("com.apple.activitymonitor", "activity monitor"), ("com.apple.screensharing", "screen sharing"),
        ("com.microsoft.rdc.macos", "windows app"), ("com.teamviewer.teamviewer", "teamviewer"),
        ("com.apple.dock", "dock"), ("com.apple.spotlight", "spotlight"), ("com.apple.controlcenter", "controlcenter"),
        ("ai.kuldur.workbench", "kuldur"),
        // Known by one of its names only.
        ("org.example.x", "alacritty"), ("org.example.vault", "my password box"),
    ] {
        assert!(refused(&mac(id, file, "Title")), "{id}");
    }
    let mut renamed = mac("org.example.x", "notes", "Notes");
    renamed.name = "KeePassXC".into();
    assert!(refused(&renamed));
}

#[test]
fn mac_browsers_finder_and_editors_are_read_only() {
    for (id, file) in [
        ("com.apple.safari", "safari"), ("com.google.chrome", "google chrome"), ("com.google.chrome.beta", "google chrome beta"),
        ("company.thebrowser.browser", "arc"), ("org.mozilla.firefox", "firefox"), ("com.apple.finder", "finder"),
        ("com.microsoft.vscode", "electron"), ("com.apple.dt.xcode", "xcode"), ("com.jetbrains.intellij", "idea"),
    ] {
        assert!(matches!(access(&mac(id, file, "Page")), Access::Read(_)), "{id}");
    }
    for title in ["Kuldur", "Kuldur - Google Chrome", "Kuldur \u{2014} Mozilla Firefox"] {
        assert!(refused(&mac("com.google.chrome", "google chrome", title)), "{title}");
    }
}

#[test]
fn mac_programs_that_cannot_be_identified_are_refused() {
    assert!(refused(&mac("", "tool", "Title")));
    let mut other_user = mac("com.apple.textedit", "textedit", "Title");
    other_user.elevated = true;
    assert!(refused(&other_user));
    let mut own = mac("com.apple.textedit", "textedit", "Title");
    own.pid = std::process::id();
    assert!(refused(&own));
    // Menu bar icons, the desktop and covers of any program.
    for layer in [25, -2_147_483_603, 2000] {
        let mut part = mac("com.apple.textedit", "textedit", "Title");
        part.class = macos_rules::kind_of_layer(layer).into();
        assert!(refused(&part), "{layer}");
    }
    // Its menus and dialogs belong to it.
    for layer in [3, 8, 101] {
        let mut part = mac("com.apple.textedit", "textedit", "");
        part.class = macos_rules::kind_of_layer(layer).into();
        assert_eq!(access(&part), Access::Full, "{layer}");
    }
}

#[test]
fn only_usable_mac_programs_can_be_opened() {
    let app = |name: &str, id: &str, file: &str| App { name: name.into(), id: id.into(), target: format!("/applications/x.app/contents/macos/{file}") };
    assert!(app_access(&app("TextEdit", "com.apple.TextEdit", "textedit")).is_ok());
    for (name, id, file) in [
        ("Terminal", "com.apple.Terminal", "terminal"), ("Notes", "com.apple.Terminal", "notes"), ("Safari", "com.apple.Safari", "safari"),
        ("System Settings", "com.apple.systempreferences", "system settings"), ("Kuldur", "ai.kuldur.workbench", "kuldur"),
        ("Nameless", "", "nameless"),
    ] {
        assert!(app_access(&app(name, id, file)).is_err(), "{name}");
    }
}

#[test]
fn the_mac_wallpaper_does_not_black_out_everything() {
    let layer = |mut w: Window, layer: i64, rect: Rect| {
        w.class = macos_rules::kind_of_layer(layer).into();
        w.rect = rect;
        w
    };
    let monitor = Rect { left: 10, top: 0, right: 14, bottom: 2 };
    let wallpaper = layer(mac("com.apple.dock", "dock", "Desktop Picture"), -2_147_483_624, monitor);
    let icons = layer(mac("com.apple.finder", "finder", ""), -2_147_483_603, monitor);
    let notes = layer(mac("com.apple.textedit", "textedit", "Notes"), 0, Rect { left: 0, top: 0, right: 12, bottom: 99 });
    let vault = layer(mac("com.bitwarden.desktop", "bitwarden", ""), 0, Rect { left: 11, top: 1, right: 13, bottom: 2 });
    assert_eq!(shown(vec![icons.clone(), wallpaper.clone()]), [false; 8]);
    assert_eq!(shown(vec![notes.clone(), icons.clone(), wallpaper.clone()]), [true, true, false, false, true, true, false, false]);
    assert_eq!(shown(vec![vault.clone(), notes, icons.clone(), wallpaper.clone()]), [true, true, false, false, true, false, false, false]);

    // The Dock and Notification Centre lie over a whole monitor without showing.
    let see_through = |w: &Window| macos_rules::is_see_through(w, &[monitor]);
    let dock = layer(mac("com.apple.dock", "dock", "Dock"), 20, monitor);
    assert!(see_through(&dock) && see_through(&layer(mac("com.apple.notificationcenterui", "notificationcenter", ""), 23, monitor)));
    let mut pointer = layer(mac("", "x", "Cursor"), 2_147_483_630, vault.rect);
    pointer.path = "/system/library/privateframeworks/skylight.framework/versions/a/resources/windowserver".into();
    assert!(see_through(&pointer));
    // The bar alone, the desktop and other programs of the same size are not.
    assert!(!see_through(&layer(dock, 20, vault.rect)) && !see_through(&wallpaper) && !see_through(&icons));
    assert!(!see_through(&layer(vault, 20, monitor)));
}

#[test]
fn places_fit_pictures_with_more_pixels_than_points() {
    // Two pixels a point, on a monitor left of the main one.
    let rect = Rect { left: -4, top: 0, right: 0, bottom: 2 };
    let mut frame = Frame { rect, width: 8, height: 4, rgb: vec![255; 96] };
    frame.hide(&[Rect { left: -3, top: 1, right: -1, bottom: 9 }]);
    let rows: Vec<String> = frame.rgb.chunks(24).map(|row| row.chunks(3).map(|p| if p[0] == 0 { '#' } else { '.' }).collect()).collect();
    assert_eq!(rows, ["........", "........", "..####..", "..####.."]);
    // One and a half: every pixel touched is hidden, and only whole ones are kept.
    let rect = Rect { left: 0, top: 0, right: 4, bottom: 1 };
    let row = |frame: &Frame| frame.rgb.chunks(3).map(|p| p[0] == 0).collect::<Vec<_>>();
    let mut frame = Frame { rect, width: 6, height: 1, rgb: vec![255; 18] };
    frame.hide(&[Rect { left: 1, top: 0, right: 2, bottom: 1 }]);
    assert_eq!(row(&frame), [false, true, true, false, false, false]);
    let mut frame = Frame { rect, width: 6, height: 1, rgb: vec![255; 18] };
    frame.hide_outside(&[Rect { left: 1, top: 0, right: 3, bottom: 1 }]);
    assert_eq!(row(&frame), [true, true, false, false, true, true]);
}

#[test]
fn mac_places_are_rounded_outwards_and_clipped() {
    assert_eq!(macos_rules::rect_of(-10.5, 20.2, 5.0, 5.0), Rect { left: -11, top: 20, right: -5, bottom: 26 });
    let (a, b) = (Rect { left: -10, top: 0, right: 10, bottom: 10 }, Rect { left: 5, top: 5, right: 50, bottom: 50 });
    assert_eq!(macos_rules::overlap(a, b), Rect { left: 5, top: 5, right: 10, bottom: 10 });
    assert!(macos_rules::overlap(a, Rect { left: 10, top: 0, right: 20, bottom: 10 }).is_empty());
}

#[test]
fn mac_shortcuts_use_command_and_never_leave_the_program() {
    use macos_rules::{Held, held};
    let keys = |text: &str| parse_for(text, true);
    for text in ["ctrl+s", "cmd+s", "Command+S", "strg+s"] {
        assert_eq!(held(keys(text).unwrap()), Held { command: true, ..Default::default() }, "{text}");
    }
    assert_eq!(held(keys("ctrl+shift+tab").unwrap()), Held { control: true, shift: true, ..Default::default() });
    assert_eq!(held(keys("cmd+option+v").unwrap()), Held { command: true, option: true, ..Default::default() });
    for text in ["enter", "tab", "shift+tab", "f5", "alt+left", "cmd+q", "cmd+shift+z"] {
        assert!(keys(text).is_ok(), "{text}");
    }
    for text in [
        "cmd+tab", "cmd+shift+tab", "alt+tab", "cmd+space", "ctrl+space", "ctrl+alt+space", "cmd+alt+esc", "ctrl+cmd+q", "cmd+shift+q",
        "cmd+shift+3", "cmd+shift+4", "cmd+shift+5", "cmd+shift+a", "cmd+shift+m", "cmd+alt+h", "cmd+alt+d", "f11", "cmd+f5", "win+r", "cmd", "fn+f1",
    ] {
        assert!(keys(text).is_err(), "{text}");
    }
}

#[test]
fn mac_key_codes_follow_the_keyboard_layout() {
    let code = |text: &str, typed: &dyn Fn(u16) -> Option<char>| macos_rules::key_code(parse_for(text, true).unwrap().key, typed);
    let none = |_: u16| None;
    for (text, expected) in [
        ("enter", 36), ("tab", 48), ("backspace", 51), ("delete", 117), ("esc", 53), ("left", 123), ("right", 124), ("down", 125),
        ("up", 126), ("pageup", 116), ("pagedown", 121), ("home", 115), ("end", 119), ("f1", 122), ("f10", 109), ("cmd+a", 0),
        ("cmd+z", 6), ("cmd+0", 29), ("cmd+plus", 24), ("cmd+minus", 27), ("cmd+,", 43), ("cmd+.", 47), ("space", 49),
    ] {
        assert_eq!(code(text, &none), Some(expected), "{text}");
    }
    // Z and Y change places on a German keyboard.
    let german = |code: u16| match code {
        6 => Some('y'),
        16 => Some('z'),
        _ => None,
    };
    assert_eq!((code("cmd+z", &german), code("cmd+y", &german)), (Some(16), Some(6)));
    let parsable = (b'a'..=b'z').chain(b'0'..=b'9').all(|c| code(&char::from(c).to_string(), &none).is_some());
    assert!(parsable);
}

#[test]
fn mac_controls_get_the_same_words_and_unclear_fields_count_as_passwords() {
    use macos_rules::{is_password, is_skipped, kind_of, number_meaning};
    assert_eq!(kind_of("AXTextField", "AXSearchField"), "text field");
    assert_eq!(kind_of("AXRadioButton", "AXTabButton"), "tab");
    assert_eq!(kind_of("AXRow", "AXOutlineRow"), "tree item");
    assert_eq!(kind_of("AXGroup", ""), "");
    assert!(is_skipped("AXMenuBar") && !is_skipped("AXGroup"));
    assert!(is_password(Some("AXTextField"), Some("AXSecureTextField")));
    assert!(is_password(Some("AXTextField"), None) && is_password(None, None) && is_password(None, Some("")));
    assert!(!is_password(Some("AXTextField"), Some("")) && !is_password(Some("AXButton"), None));
    assert_eq!(number_meaning("AXCheckBox", "checkbox", 2.0).1, Some("partly on"));
    assert_eq!(number_meaning("AXCheckBox", "checkbox", 1.0).1, Some("on"));
    assert_eq!(number_meaning("AXRadioButton", "option", 0.0), (String::new(), None));
    assert_eq!(number_meaning("AXDisclosureTriangle", "button", 1.0).1, Some("open"));
    assert_eq!(number_meaning("AXSlider", "slider", 0.5).0, "0.5");
}

#[test]
fn missing_mac_permissions_are_named_with_what_to_pick() {
    use macos_rules::{app_of, missing};
    let app = app_of("/Applications/Kuldur.app/Contents/MacOS/kuldur");
    assert_eq!(app, "/Applications/Kuldur.app");
    assert_eq!(app_of("/Users/me/kuldur"), "/Users/me/kuldur");
    assert_eq!(missing(true, true, app), None);
    let text = missing(false, true, app).unwrap();
    assert!(text.contains("Accessibility") && !text.contains("Recording") && text.contains(app) && text.contains("open it again"));
    assert!(missing(true, false, app).unwrap().contains("Screen & System Audio Recording"));
    let both = missing(false, false, app).unwrap();
    assert!(both.contains("Accessibility") && both.contains("Recording"));
}

#[test]
fn a_program_is_picked_by_exact_name_or_the_only_one_that_fits() {
    let app = |name: &str| App { name: name.into(), ..Default::default() };
    let all = || vec![app("Notes"), app("Sticky Notes"), app("Paint")];
    assert_eq!(pick(all(), "notes").unwrap().name, "Notes");
    assert_eq!(pick(all(), "sticky").unwrap().name, "Sticky Notes");
    assert!(pick(all(), "t").unwrap_err().contains("which one") && pick(all(), "Word").is_err() && pick(all(), " ").is_err());
}

/// Only an explicit missing permission may keep a system from being used.
#[test]
fn only_macos_asks_for_permissions() {
    if !cfg!(target_os = "macos") {
        assert_eq!(missing_permission(), None);
    }
}

/// Changes nothing and prints no contents. Run it after granting both permissions.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "looks at the real screen; needs the owner's permissions"]
fn real_mac_screen_can_be_listed_and_pictured() {
    let screen = screen();
    let started = std::time::Instant::now();
    let (open, all) = (screen.windows().unwrap(), screen.all_windows().unwrap());
    println!("{} program windows, {} in all, {:?}", open.len(), all.len(), started.elapsed());
    let frame = capture(screen.as_ref(), Area::Monitor(0)).unwrap();
    let dark = frame.rgb.chunks(3).filter(|p| **p == [0, 0, 0]).count() * 100 / (frame.rgb.len() / 3);
    println!("{} x {} pixels for {} x {} points, {dark}% black", frame.width, frame.height, frame.rect.width(), frame.rect.height());
    for window in open.iter().filter(|w| !matches!(access(w), Access::Refused(_)) && !w.minimized) {
        let read = screen.read(window.id).map(|page| (page.controls.len(), page.cut));
        println!("{}: controls and whether cut {read:?}", window.label());
    }
    drop(screen.watch_owner().unwrap());
}
