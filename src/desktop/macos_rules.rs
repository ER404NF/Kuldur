//! macOS: everything that can be decided without asking macOS, so it is tested
//! on every system. `macos.rs` does the asking.

use super::{Access, App, BROWSER, Combo, EDITOR, FILES, OWN, PASSWORDS, Rect, SYSTEM, TERMINAL, Window, is_own_title, names_access};

// ---------------------------------------------------------------- off limits

const UNKNOWN: &str = "that program belongs to another user or to macOS itself, or cannot be identified, so it is off limits";
const SHELL: &str = "the menu bar, Dock, Spotlight and desktop are off limits; use action open to start a program";

// Bundle ids in lower case. Each also covers everything below it, such as
// "com.google.chrome" for "com.google.chrome.beta".
const TERMINALS: &[&str] = &[
    "com.apple.terminal", "com.googlecode.iterm2", "org.alacritty", "io.alacritty", "net.kovidgoyal.kitty",
    "com.github.wez.wezterm", "com.mitchellh.ghostty", "co.zeit.hyper", "org.tabby", "dev.warp", "com.raphaelamorim.rio",
    "com.termius", "com.termius-dmg", "org.xquartz",
    // Run scripts or press keys for Kuldur outside these checks.
    "com.apple.scripteditor2", "com.apple.scripteditor", "com.apple.automator", "com.apple.shortcuts", "com.latenightsw",
    "org.hammerspoon", "com.stairways.keyboardmaestro", "com.runningwithcrayons.alfred", "com.raycast", "at.obdev.launchbar",
    "com.hegenberg.bettertouchtool", "org.pqrs.karabiner-elements",
    // Whole other computers and phones behind one window.
    "com.apple.screensharing", "com.apple.remotedesktop", "com.apple.screencontinuity", "com.microsoft.rdc",
    "com.teamviewer", "com.philandro.anydesk", "com.carriez.rustdesk", "tv.parsec", "com.parallels", "com.vmware",
    "org.virtualbox", "com.utmapp", "com.realvnc", "com.citrix", "com.p5sys.jump", "com.nulana.remotixmac",
];
const SYSTEM_TOOLS: &[&str] = &[
    "com.apple.systempreferences", "com.apple.systemsettings", "com.apple.activitymonitor", "com.apple.console",
    "com.apple.diskutility", "com.apple.installer", "com.apple.migrateassistant", "com.apple.bootcampassistant",
    "com.apple.directoryutility", "com.apple.wirelessdiagnostics", "com.apple.systemprofiler", "com.apple.setupassistant",
    "com.apple.softwareupdate", "com.apple.coreservices.uiagent", "com.apple.usernotificationcenter",
    "com.apple.screencaptureui", "com.apple.screenshot", "com.apple.siri", "com.apple.universalaccess",
    "com.apple.assistivecontrol", "com.apple.erase-assistant", "com.apple.timemachine", "com.apple.backup",
    "at.obdev.littlesnitch", "com.objective-see", "com.malwarebytes", "com.obdev.littlesnitch",
];
const SHELL_PARTS: &[&str] = &[
    "com.apple.dock", "com.apple.spotlight", "com.apple.controlcenter", "com.apple.notificationcenterui",
    "com.apple.systemuiserver", "com.apple.windowmanager", "com.apple.wallpaper", "com.apple.textinputmenuagent",
    "com.apple.launchpad", "com.apple.apps.launcher", "com.apple.exposelaunchd",
];
const PASSWORD_TOOLS: &[&str] = &[
    "com.apple.keychainaccess", "com.apple.passwords", "com.apple.securityagent", "com.apple.loginwindow",
    "com.apple.localauthentication", "com.apple.authkitui", "com.apple.authkit", "com.apple.akd", "com.apple.ctkui",
    "com.apple.icloudusernotifications", "com.apple.passbook", "com.apple.certificateassistant", "com.1password",
    "com.agilebits", "com.bitwarden", "com.lastpass", "com.dashlane", "org.keepassxc", "com.keepassium",
    "com.callpod.keepermac", "com.keepersecurity", "com.nordsec.nordpass", "com.nordpass", "in.sinew.enpass", "com.siber",
    "me.proton.pass", "com.authy", "com.markmcguill.strongbox", "com.ledger", "io.exodus", "org.electrum",
    "com.yubico",
];
const BROWSERS: &[&str] = &[
    "com.apple.safari", "com.apple.safaritechnologypreview", "com.google.chrome", "org.chromium", "com.microsoft.edgemac",
    "org.mozilla", "com.brave.browser", "com.operasoftware", "com.vivaldi", "company.thebrowser", "app.zen-browser",
    "com.duckduckgo.macos.browser", "com.kagi.kagimacos", "ru.yandex.desktop.yandex-browser", "ai.perplexity.comet",
    "com.openai.atlas", "net.waterfox", "io.gitlab.librewolf-community", "org.torproject", "com.sigmaos",
];
const EDITORS: &[&str] = &[
    "com.microsoft.vscode", "com.microsoft.vscodeinsiders", "com.vscodium", "com.visualstudio.code.oss",
    "com.todesktop.230313mzl4w4u92", "com.exafunction.windsurf", "dev.zed", "com.jetbrains", "com.google.android.studio",
    "com.google.antigravity", "com.apple.dt", "com.panic.nova", "org.vim", "org.gnu.emacs", "com.barebones.bbedit",
    "com.anthropic", "com.openai.codex", "com.neovide", "com.rstudio", "org.rstudio",
];

/// Kinds of window by the height macOS stacks them at.
pub const DESKTOP: &str = "desktop";
pub const NORMAL: &str = "window";
pub const DIALOG: &str = "dialog";
const BAR: &str = "bar";
const POPUP: &str = "popup";
const COVER: &str = "cover";

/// The kind of a window from its layer (`CGWindowLevel`), which macOS itself keeps.
pub fn kind_of_layer(layer: i64) -> &'static str {
    match layer {
        // The wallpaper and the desktop icons, 20 and 40 above the lowest there is.
        ..=-2_147_483_600 => DESKTOP,
        8 => DIALOG,
        // Dock, menu bar and the icons in it.
        20..=25 => BAR,
        // Open menus and tooltips.
        26..=999 => POPUP,
        // Screen saver, lock screen, pointer.
        1000.. => COVER,
        _ => NORMAL,
    }
}

fn listed(id: &str, list: &[&str]) -> bool {
    list.iter().any(|entry| id.strip_prefix(entry).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')))
}

/// What Kuldur may do with a program, by its bundle id and every name it goes by.
fn program_access(id: &str, names: &[&str]) -> Access {
    let id = id.to_ascii_lowercase();
    if listed(&id, &["ai.kuldur"]) {
        return Access::Refused(OWN);
    }
    for (list, why) in [(PASSWORD_TOOLS, PASSWORDS), (TERMINALS, TERMINAL), (SYSTEM_TOOLS, SYSTEM), (SHELL_PARTS, SHELL)] {
        if listed(&id, list) {
            return Access::Refused(why);
        }
    }
    let mut all = names.to_vec();
    all.push(&id);
    let by_name = names_access(&all);
    if matches!(by_name, Access::Refused(_)) {
        by_name
    } else if listed(&id, BROWSERS) {
        Access::Read(BROWSER)
    } else if listed(&id, &["com.apple.finder"]) {
        Access::Read(FILES)
    } else if listed(&id, EDITORS) {
        Access::Read(EDITOR)
    } else {
        by_name
    }
}

/// `original` holds the bundle id and `class` the kind of window.
pub fn access(window: &Window) -> Access {
    // A program must say what it is; plain executables with a window do not.
    if window.elevated || window.original.is_empty() {
        return Access::Refused(UNKNOWN);
    }
    let access = program_access(&window.original, &[window.file(), &window.name]);
    if matches!(access, Access::Refused(_)) {
        return access;
    }
    if matches!(window.class.as_str(), DESKTOP | BAR | COVER) {
        return Access::Refused(SHELL);
    }
    if access == Access::Read(BROWSER) && is_own_title(window.title.trim()) {
        return Access::Refused(OWN);
    }
    access
}

pub fn app_access(app: &App) -> Result<(), &'static str> {
    if app.id.is_empty() {
        return Err(UNKNOWN);
    }
    let file = app.target.rsplit('/').next().unwrap_or("");
    match program_access(&app.id, &[file, &app.name]) {
        Access::Full => Ok(()),
        Access::Read(why) | Access::Refused(why) => Err(why),
    }
}

/// See-through windows of macOS itself that lie over a whole monitor all the
/// time (Dock, Notification Centre), and the pointer. They hide nothing from the
/// owner, so they must not black out a picture or count as covering a place.
/// Pictures contain only allowed windows anyway (`macos.rs`), and what a click
/// would really hit is asked separately.
pub fn is_see_through(window: &Window, monitors: &[Rect]) -> bool {
    let server = window.path.starts_with("/system/") && window.file() == "windowserver";
    if window.class == DESKTOP || !(server || listed(&window.original, SHELL_PARTS)) {
        return false;
    }
    let covers = |m: &Rect| {
        window.rect.left <= m.left && window.rect.top <= m.top && window.rect.right >= m.right && window.rect.bottom >= m.bottom
    };
    (server && window.class == COVER) || monitors.iter().any(covers)
}

// ---------------------------------------------------------------- places

/// A place macOS gives in points. Every monitor shares one coordinate system in
/// points, whatever its scaling, and windows, controls and input all use it.
/// Rounded outwards, so nothing private sticks out of what is painted black.
pub fn rect_of(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect { left: x.floor() as i32, top: y.floor() as i32, right: (x + width).ceil() as i32, bottom: (y + height).ceil() as i32 }
}

pub fn overlap(a: Rect, b: Rect) -> Rect {
    let both = Rect { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    if both.is_empty() { Rect::default() } else { both }
}

// ---------------------------------------------------------------- controls

/// Parts of a window that repeat others or are of no use to a reader.
pub fn is_skipped(role: &str) -> bool {
    matches!(role, "AXColumn" | "AXScrollBar" | "AXMenuBar" | "AXRuler" | "AXGrowArea" | "AXSplitter" | "AXFunctionRowTopLevelElement")
}

/// `None` means that the program did not say. For anything that may be a text
/// field, not knowing counts as a password field.
pub fn is_password(role: Option<&str>, subrole: Option<&str>) -> bool {
    match subrole {
        Some(subrole) => subrole == "AXSecureTextField" || role.is_none(),
        None => role.is_none_or(|role| role == "AXTextField"),
    }
}

/// The same words as on Windows for a role and subrole of the Accessibility API.
pub fn kind_of(role: &str, subrole: &str) -> &'static str {
    match (role, subrole) {
        (_, "AXTabButton") => "tab",
        (_, "AXOutlineRow") => "tree item",
        ("AXButton" | "AXDisclosureTriangle" | "AXColorWell", _) => "button",
        ("AXMenuButton", _) => "button with menu",
        ("AXTextField" | "AXDateField" | "AXTimeField", _) => "text field",
        ("AXTextArea", _) => "document",
        ("AXCheckBox", _) => "checkbox",
        ("AXRadioButton", _) => "option",
        ("AXPopUpButton" | "AXComboBox", _) => "dropdown",
        ("AXRow", _) => "row",
        ("AXMenuItem" | "AXMenuBarItem", _) => "menu item",
        ("AXLink", _) => "link",
        ("AXSlider", _) => "slider",
        ("AXIncrementor", _) => "number field",
        ("AXProgressIndicator" | "AXLevelIndicator" | "AXBusyIndicator", _) => "progress",
        ("AXImage", _) => "picture",
        ("AXStaticText" | "AXHeading", _) => "text",
        ("AXSheet", _) => "dialog",
        _ => "",
    }
}

/// What a number as the value of a control means: text to show, or a state.
pub fn number_meaning(role: &str, kind: &str, value: f64) -> (String, Option<&'static str>) {
    let on = value != 0.0;
    let state = match kind {
        "checkbox" if value == 2.0 => "partly on",
        "checkbox" => ["off", "on"][usize::from(on)],
        "option" | "tab" if on => "selected",
        "button" if role == "AXDisclosureTriangle" => ["closed", "open"][usize::from(on)],
        "slider" | "progress" | "number field" | "text field" | "text" => return (value.to_string(), None),
        _ => return (String::new(), None),
    };
    (String::new(), Some(state))
}

// ---------------------------------------------------------------- keys

const TAB: u16 = 0x09;

/// The modifier keys to hold. "ctrl+s" means Command+S here, as every Mac program
/// expects; only Control+Tab, which changes tabs, is really Control.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub command: bool,
    pub control: bool,
    pub option: bool,
    pub shift: bool,
}

pub fn held(combo: Combo) -> Held {
    let control = combo.ctrl && combo.key == TAB;
    Held { command: combo.ctrl && !control, control, option: combo.alt, shift: combo.shift }
}

/// Join Ctrl and Command, and refuse what would leave the program. `command` says
/// that Command was named.
pub fn settle(mut combo: Combo, command: bool) -> Result<Combo, String> {
    // Both together lock the screen, open the emoji window and the like.
    let both = combo.ctrl && command;
    combo.ctrl |= command;
    if both || leaves_program(combo, command) {
        return Err("that shortcut belongs to macOS, not to the program, so it is not allowed".into());
    }
    Ok(combo)
}

/// Whether macOS itself answers a shortcut, or hands it to another program.
fn leaves_program(combo: Combo, command: bool) -> bool {
    let Combo { ctrl, alt, shift, key } = combo;
    let letter = |list: &str| u8::try_from(key).is_ok_and(|k| list.as_bytes().contains(&k));
    let function = (0x70..=0x7B).contains(&key);
    match key {
        // Changing programs.
        TAB => command || alt,
        // Spotlight, input languages, Finder search; force quit.
        0x20 | 0x1B => ctrl || alt,
        // Show desktop and the old Dashboard; VoiceOver and display shortcuts.
        _ if function => ctrl || alt || key >= 0x7A,
        // Screenshots; log out; services that open Terminal or a browser.
        _ if ctrl && shift && letter("3456QAML") => true,
        // Hide the other programs, hide the Dock, screen zoom.
        _ if ctrl && alt => letter("HD8") || matches!(key, 0xBB | 0xBD),
        _ => false,
    }
}

/// Where the letters, digits and signs are on a US keyboard, by key code.
const US: &[(char, u16)] = &[
    ('a', 0), ('s', 1), ('d', 2), ('f', 3), ('h', 4), ('g', 5), ('z', 6), ('x', 7), ('c', 8), ('v', 9), ('b', 11),
    ('q', 12), ('w', 13), ('e', 14), ('r', 15), ('y', 16), ('t', 17), ('1', 18), ('2', 19), ('3', 20), ('4', 21),
    ('6', 22), ('5', 23), ('=', 24), ('9', 25), ('7', 26), ('-', 27), ('8', 28), ('0', 29), ('o', 31), ('u', 32),
    ('i', 34), ('p', 35), ('l', 37), ('j', 38), ('k', 40), (',', 43), ('n', 45), ('m', 46), ('.', 47),
];
const FUNCTION_KEYS: [u16; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];

/// The Mac key code for a Windows one. `typed` says which character a key code
/// types on the owner's keyboard layout, because shortcuts go by the character:
/// Z and Y change places on a German keyboard.
pub fn key_code(key: u16, typed: impl Fn(u16) -> Option<char>) -> Option<u16> {
    let signs: &[char] = match key {
        0x0D => return Some(36),
        TAB => return Some(48),
        0x20 => return Some(49),
        0x08 => return Some(51),
        0x1B => return Some(53),
        0x2D => return Some(114),
        0x24 => return Some(115),
        0x21 => return Some(116),
        0x2E => return Some(117),
        0x23 => return Some(119),
        0x22 => return Some(121),
        0x25 => return Some(123),
        0x27 => return Some(124),
        0x28 => return Some(125),
        0x26 => return Some(126),
        0x70..=0x7B => return Some(FUNCTION_KEYS[usize::from(key - 0x70)]),
        0xBB => &['=', '+'],
        0xBD => &['-'],
        0xBC => &[','],
        0xBE => &['.'],
        _ => &[char::from(u8::try_from(key).ok()?).to_ascii_lowercase()],
    };
    let here = signs.iter().find_map(|sign| (0..=50).find(|code| typed(*code) == Some(*sign)));
    // Layouts without Latin letters: macOS takes the US places for shortcuts too.
    here.or_else(|| US.iter().find(|(c, _)| *c == signs[0]).map(|(_, code)| *code))
}

// ---------------------------------------------------------------- permissions

/// What the owner still has to switch on, or `None` when all is there.
/// `program` is what they have to pick in the list.
pub fn missing(accessibility: bool, recording: bool, program: &str) -> Option<String> {
    let list = match (accessibility, recording) {
        (true, true) => return None,
        (false, true) => "Accessibility",
        (true, false) => "Screen & System Audio Recording",
        (false, false) => "Accessibility and also under Screen & System Audio Recording",
    };
    Some(format!(
        "macOS does not let Kuldur use the desktop yet. Only the owner can change that: open System Settings > Privacy & Security, and under {list} switch Kuldur on. If it is not in the list, press + and choose {program}. If it is already on, remove it with - and add it again, because an update of Kuldur makes the old entry invalid. Then quit Kuldur and open it again"
    ))
}

/// The app a program file lies in, or the file itself.
pub fn app_of(program: &str) -> &str {
    program.find(".app/Contents/MacOS/").map_or(program, |at| &program[..at + 4])
}
