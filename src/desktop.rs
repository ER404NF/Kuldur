//! Seeing and using the programs on the owner's desktop.
//!
//! This file holds what does not depend on the system: which programs are off
//! limits, which keys are refused, what a job remembers, and the [`Screen`]
//! interface. `desktop/windows.rs` and `desktop/macos.rs` do the real work, the
//! latter with its own rules in `desktop/macos_rules.rs`; other systems answer
//! that it is not available yet. The tools in `tools/desktop.rs` sit on top.
//!
//! Capturing ([`capture`], [`Frame`]) is kept general so live screen viewing can
//! reuse it. Callers must ask the owner first: nothing here asks.

use std::{
    collections::{BTreeSet, HashMap},
    io::Cursor,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(windows)]
#[path = "desktop/windows.rs"]
mod native;
#[cfg(target_os = "macos")]
#[path = "desktop/macos.rs"]
mod native;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "desktop/other.rs"]
mod native;
#[cfg(any(target_os = "macos", test))]
#[path = "desktop/macos_rules.rs"]
mod macos_rules;

/// Whether this system can be seen and used at all.
pub const AVAILABLE: bool = cfg!(any(windows, target_os = "macos"));
pub const UNAVAILABLE: &str = "using the desktop is only available on Windows and macOS for now, not on this system yet";

/// The real desktop.
pub fn screen() -> Arc<dyn Screen> {
    Arc::new(native::Native)
}

/// What the owner must still allow in the system's own settings before the desktop
/// can be used. `None` when nothing is missing. Only macOS asks for this.
pub fn missing_permission() -> Option<String> {
    #[cfg(target_os = "macos")]
    return native::missing();
    #[cfg(not(target_os = "macos"))]
    None
}

/// A place on the whole desktop, over all monitors: in real pixels on Windows and
/// in points on macOS, where a pixel can be half a point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    /// The pixel at a position given in thousandths of the width and height, so
    /// positions do not depend on scaling or on the size of a picture.
    pub fn at(&self, x: i32, y: i32) -> (i32, i32) {
        let along = |start: i32, size: i32, part: i32| {
            start + (i64::from(size - 1) * i64::from(part.clamp(0, 1000)) / 1000) as i32
        };
        (along(self.left, self.width(), x), along(self.top, self.height(), y))
    }
}

/// One open window and the program it belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Window {
    pub id: isize,
    pub pid: u32,
    /// Full path of the program, in lower case. Empty when it cannot be known.
    pub path: String,
    /// The program's own name for people, such as "Notepad".
    pub name: String,
    /// The name the program was built with, which renaming its file does not change.
    /// On macOS its bundle id, in lower case.
    pub original: String,
    /// The window class; on macOS the kind of window (`macos_rules::kind_of_layer`).
    pub class: String,
    pub title: String,
    pub rect: Rect,
    pub minimized: bool,
    pub front: bool,
    /// Runs with administrator rights, or on macOS as another user, although Kuldur does not.
    pub elevated: bool,
}

impl Window {
    /// File name of the program, such as "notepad.exe".
    pub fn file(&self) -> &str {
        self.path.rsplit(['\\', '/']).next().unwrap_or("")
    }
    /// What an approval is tied to.
    pub fn key(&self) -> &str {
        &self.path
    }
    /// How the program is shown to the owner.
    pub fn label(&self) -> String {
        match (self.name.trim(), self.file()) {
            ("", file) => file.to_string(),
            (name, file) if stem(file).eq_ignore_ascii_case(name) => name.to_string(),
            (name, file) => format!("{name} ({file})"),
        }
    }
}

/// A program that can be opened, from the Start menu or the Applications folders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub id: String,
    /// Program behind the entry, in lower case. Empty for store apps.
    pub target: String,
}

/// One control of a window as the program describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Control {
    /// Identity while the window lives, from UI Automation or `macos.rs`.
    pub id: Vec<i32>,
    pub kind: &'static str,
    pub name: String,
    pub value: String,
    pub states: Vec<&'static str>,
    pub password: bool,
    pub rect: Rect,
}

impl Control {
    pub fn line(&self) -> String {
        let mut line = self.kind.to_string();
        if !self.name.is_empty() {
            line.push_str(&format!(" \"{}\"", self.name));
        }
        if self.password {
            line.push_str(" (password, off limits)");
        } else if !self.value.is_empty() && self.value != self.name {
            line.push_str(&format!(" = \"{}\"", self.value));
        }
        if !self.states.is_empty() {
            line.push_str(&format!(" [{}]", self.states.join(", ")));
        }
        line
    }
}

/// What a window shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub controls: Vec<Control>,
    /// The window has more than could be read in the time allowed.
    pub cut: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Window(isize),
    /// A monitor by number, 0 is the main one.
    Monitor(usize),
}

/// A picture of a window or monitor, three bytes (red, green, blue) per pixel.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Frame {
    /// Pixels per unit of `rect`, across and down. Not 1 on Retina screens.
    fn scale(&self) -> (f64, f64) {
        let along = |pixels: u32, size: i32| if pixels == 0 || size <= 0 { 1.0 } else { f64::from(pixels) / f64::from(size) };
        (along(self.width, self.rect.width()), along(self.height, self.rect.height()))
    }

    /// The columns and rows of the picture a place takes up: every pixel it
    /// touches when `outwards`, else only the ones wholly inside.
    fn pixels(&self, place: &Rect, outwards: bool) -> (Range<usize>, Range<usize>) {
        let (across, down) = self.scale();
        let span = |from: i32, to: i32, scale: f64, max: u32| {
            let (from, to) = (f64::from(from) * scale, f64::from(to) * scale);
            let (from, to) = if outwards { (from.floor(), to.ceil()) } else { (from.ceil(), to.floor()) };
            let (from, to) = (from.clamp(0.0, f64::from(max)) as usize, to.clamp(0.0, f64::from(max)) as usize);
            from..to.max(from)
        };
        (
            span(place.left.saturating_sub(self.rect.left), place.right.saturating_sub(self.rect.left), across, self.width),
            span(place.top.saturating_sub(self.rect.top), place.bottom.saturating_sub(self.rect.top), down, self.height),
        )
    }

    /// Paint places black. `hidden` is in desktop coordinates.
    pub fn hide(&mut self, hidden: &[Rect]) {
        for rect in hidden {
            let (columns, rows) = self.pixels(rect, true);
            for y in rows {
                let row = y * self.width as usize;
                self.rgb[(row + columns.start) * 3..(row + columns.end) * 3].fill(0);
            }
        }
    }

    /// Paint everything black that lies in none of the `windows`: the desktop itself.
    fn hide_outside(&mut self, windows: &[Rect]) {
        let width = self.width as usize;
        let places: Vec<_> = windows.iter().map(|w| self.pixels(w, false)).collect();
        for (y, line) in self.rgb.chunks_exact_mut(width.max(1) * 3).enumerate() {
            let mut inside = vec![false; width];
            for (columns, _) in places.iter().filter(|(_, rows)| rows.contains(&y)) {
                inside[columns.clone()].fill(true);
            }
            line.as_chunks_mut::<3>().0.iter_mut().zip(inside).filter(|(_, inside)| !inside).for_each(|(pixel, _)| pixel.fill(0));
        }
    }

    /// The picture as JPEG, made smaller when a side is longer than `max_side`.
    pub fn jpeg(&self, max_side: u32) -> Result<Vec<u8>, String> {
        let image = image::RgbImage::from_raw(self.width, self.height, self.rgb.clone()).ok_or("the picture is damaged")?;
        let mut image = image::DynamicImage::ImageRgb8(image);
        if self.width.max(self.height) > max_side {
            image = image.resize(max_side, max_side, image::imageops::FilterType::Triangle);
        }
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Jpeg).map_err(|e| e.to_string())?;
        Ok(out.into_inner())
    }
}

/// Where to click: a control read before, or a position in the window in thousandths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Control(Control),
    Point(i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Double,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Focus,
    Click(Place, Click),
    Type(Option<Place>, String),
    Press(Combo),
    /// Wheel steps, positive is down.
    Scroll(Option<Place>, i32),
    Drag(Place, Place),
}

/// Why an action ended early.
pub const STOPPED: &str = "stopped by the user";
pub const TAKEN_OVER: &str = "the owner is using the mouse or keyboard, so Kuldur let go part way. Look at the window again before you go on";

/// Notices the owner's own mouse and keyboard use while a job works on the
/// desktop. Dropping it ends the watch.
pub struct Owner {
    count: AtomicU64,
    last: Mutex<Option<Instant>>,
    end: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Owner({})", self.count.load(Ordering::SeqCst))
    }
}

impl Default for Owner {
    fn default() -> Self {
        Self { count: AtomicU64::new(0), last: Mutex::new(None), end: Mutex::new(None) }
    }
}

impl Owner {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn on_end(&self, end: impl FnOnce() + Send + 'static) {
        if let Ok(mut slot) = self.end.lock() {
            *slot = Some(Box::new(end));
        }
    }
    /// The owner moved the mouse or pressed a key.
    pub fn touched(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some(Instant::now());
        }
        self.count.fetch_add(1, Ordering::SeqCst);
    }
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::SeqCst)
    }
    /// Whether the owner has left the mouse and keyboard alone for `quiet`.
    pub fn away_for(&self, quiet: Duration) -> bool {
        self.last.lock().is_ok_and(|last| last.is_none_or(|at| at.elapsed() >= quiet))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Ok(mut end) = self.end.lock()
            && let Some(end) = end.take()
        {
            end();
        }
    }
}

/// Ends an action at once when the owner presses Stop or touches the mouse or
/// keyboard. Checked before every single input.
#[derive(Debug)]
pub struct Guard {
    pub stop: AtomicBool,
    pub owner: Arc<Owner>,
    seen: u64,
}

impl Guard {
    pub fn new(owner: Arc<Owner>) -> Self {
        Self { stop: AtomicBool::new(false), seen: owner.count(), owner }
    }
    pub fn check(&self) -> Result<(), String> {
        if self.stop.load(Ordering::SeqCst) {
            return Err(STOPPED.into());
        }
        if self.owner.count() != self.seen {
            return Err(TAKEN_OVER.into());
        }
        Ok(())
    }
}

/// The desktop of one system. All calls block, so run them off the async threads.
pub trait Screen: Send + Sync {
    /// Visible program windows, front to back.
    fn windows(&self) -> Result<Vec<Window>, String>;
    /// Everything on the screen, also pop-ups and bars without a title. For
    /// deciding what a picture may not show.
    fn all_windows(&self) -> Result<Vec<Window>, String> {
        self.windows()
    }
    fn read(&self, window: isize) -> Result<Page, String>;
    fn capture(&self, area: Area) -> Result<Frame, String>;
    /// Where a window has password fields. Fails when that cannot be known.
    fn passwords(&self, window: isize) -> Result<Vec<Rect>, String> {
        let page = self.read(window)?;
        if page.cut {
            return Err("that window has more than could be checked".into());
        }
        Ok(page.controls.into_iter().filter(|c| c.password).map(|c| c.rect).collect())
    }
    fn find_app(&self, name: &str) -> Result<App, String>;
    fn open(&self, app: &App, guard: &Guard) -> Result<(), String>;
    /// Must check, right before every input, the guard, that the window in front
    /// belongs to `window`'s program, and that no password field has the focus.
    fn act(&self, window: &Window, input: &Input, guard: &Arc<Guard>) -> Result<(), String>;
    fn watch_owner(&self) -> Result<Arc<Owner>, String>;
}

/// A picture of an area with everything Kuldur may not see painted black.
pub fn capture(screen: &dyn Screen, area: Area) -> Result<Frame, String> {
    if let Area::Window(_) = area {
        // Only the window itself is drawn, not what lies on top of it.
        return screen.capture(area);
    }
    // Before and after, in case one is opened or moved in between.
    let before = screen.all_windows()?;
    let mut frame = screen.capture(area)?;
    for windows in [before, screen.all_windows()?] {
        // The desktop is a window behind all others and as large as all monitors,
        // so only the parts of it that nothing covers are painted.
        let (desktop, windows): (Vec<_>, Vec<_>) = windows.into_iter().filter(|w| !w.minimized).partition(is_background);
        if !desktop.is_empty() {
            frame.hide_outside(&windows.iter().map(|w| w.rect).collect::<Vec<_>>());
        }
        let refused = windows.iter().filter(|w| matches!(access(w), Access::Refused(_)));
        frame.hide(&refused.map(|w| w.rect).collect::<Vec<_>>());
    }
    Ok(frame)
}

/// The desktop with its icons. On Windows only its own counts, not a program using
/// the name. On macOS the system itself says what lies at the height of the desktop.
fn is_background(window: &Window) -> bool {
    #[cfg(any(target_os = "macos", test))]
    if is_mac(&window.path) {
        return window.class == macos_rules::DESKTOP;
    }
    matches!(window.class.as_str(), "Progman" | "WorkerW") && stem(window.file()).eq_ignore_ascii_case("explorer")
}

// ---------------------------------------------------------------- off limits

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Full,
    /// May be read, never used.
    Read(&'static str),
    Refused(&'static str),
}

const TERMINAL: &str = "terminals are off limits here; use run_command";
const SYSTEM: &str = "system and security settings are off limits; only the owner may use them";
const PASSWORDS: &str = "password managers and sign-in windows are off limits";
const OWN: &str = "that is Kuldur's own window; only the owner may use it";
const ADMIN: &str = "that program runs with administrator rights or cannot be identified, so it is off limits";
const BROWSER: &str = "browsers can only be read here; use the browser_ tools to browse";
const FILES: &str = "file windows can only be read here; use the file tools";
const EDITOR: &str = "code editors have a terminal, so they can only be read here; use the file tools and run_command";

const TERMINALS: &[&str] = &[
    "cmd", "powershell", "powershell_ise", "pwsh", "conhost", "openconsole", "windowsterminal", "wt", "wsl", "wslhost",
    "bash", "git-bash", "git-cmd", "mintty", "msys2", "ubuntu", "debian", "putty", "kitty", "alacritty", "wezterm",
    "wezterm-gui", "tabby", "hyper", "conemu", "conemu64", "cmder", "mobaxterm", "securecrt", "termius", "warp",
    "rio", "ghostty", "windbg", "windbgx", "wscript", "cscript", "mshta", "ftp", "telnet", "ssh",
    // Whole other computers behind one window.
    "mstsc", "msrdc", "vmconnect", "vmware", "vmware-vmx", "vmplayer", "virtualbox", "virtualboxvm", "vboxmanage",
    "anydesk", "teamviewer", "parsec", "parsecd", "rustdesk", "tv_w32", "windowssandbox", "windowssandboxclient",
    "windowssandboxremotesession",
    // Would press keys for Kuldur outside these checks.
    "autohotkey", "autohotkey32", "autohotkey64", "autohotkeyu64", "osk",
];
const SYSTEM_TOOLS: &[&str] = &[
    "systemsettings", "systemsettingsadminflows", "control", "mmc", "regedit", "regedt32", "taskmgr", "msconfig",
    "gpedit", "secpol", "services", "perfmon", "resmon", "eventvwr", "rundll32", "dllhost", "sechealthui",
    "securityhealthsystray", "securityhealthhost", "useraccountcontrolsettings", "firewall", "wf", "cleanmgr",
    "dfrgui", "diskmgmt", "devmgmt", "msinfo32", "optionalfeatures", "msiexec", "netplwiz", "certmgr", "certutil",
    "recoverydrive", "sysdm", "systempropertiesadvanced", "systempropertiesprotection", "systempropertiesremote",
    "startmenuexperiencehost", "searchhost", "searchapp", "searchui", "shellexperiencehost", "shellhost",
    "textinputhost", "winlogon", "lockapp", "sihost", "taskhostw", "powertoys", "powertoys.powerlauncher",
    "procexp", "procexp64", "processhacker", "systeminformer", "autoruns", "autoruns64", "avp", "avpui", "mbam",
    "malwarebytes", "avastui", "avgui", "bdagent", "egui", "nortonsecurity", "mcuicnt",
];
const PASSWORD_TOOLS: &[&str] = &[
    "consent", "logonui", "credentialuibroker", "credwiz", "vaultcmd", "1password", "bitwarden", "keepass",
    "keepassxc", "lastpass", "dashlane", "keeperpasswordmanager", "nordpass", "enpass", "roboform", "robotaskbaricon",
    "protonpass", "proton pass", "authy", "authy desktop", "passwordsafe", "pwsafe", "stickypassword", "buttercup",
    "ledger live", "exodus", "electrum", "microsoft.aad.brokerplugin", "authhost", "webauthn",
];
const BROWSERS: &[&str] = &[
    "chrome", "msedge", "msedgewebview2", "firefox", "brave", "opera", "opera_gx", "launcher", "vivaldi", "arc",
    "chromium", "iexplore", "librewolf", "waterfox", "zen", "thorium", "tor", "palemoon", "seamonkey", "floorp",
    "duckduckgo", "yandex", "browser", "whale", "maxthon", "comet", "dia", "fury", "ungoogled-chromium",
];
const EDITORS: &[&str] = &[
    "code", "code - insiders", "vscodium", "codium", "cursor", "windsurf", "zed", "devenv", "idea64", "pycharm64",
    "clion64", "rustrover64", "webstorm64", "goland64", "phpstorm64", "rider64", "rubymine64", "datagrip64",
    "studio64", "fleet", "eclipse", "antigravity", "claude", "trae", "kiro", "positron", "rstudio", "nvim-qt", "gvim",
];

fn stem(file: &str) -> &str {
    file.rsplit_once('.').filter(|(_, end)| matches!(end.to_ascii_lowercase().as_str(), "exe" | "com" | "msc" | "mui" | "dll")).map_or(file, |(stem, _)| stem)
}

/// What Kuldur may do with a program, by every name it goes by.
fn names_access(names: &[&str]) -> Access {
    let names: Vec<String> = names
        .iter()
        .map(|n| stem(stem(n.trim())).trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())
        .collect();
    let any = |list: &[&str]| names.iter().any(|n| list.contains(&n.as_str()));
    let part = |parts: &[&str]| names.iter().any(|n| parts.iter().any(|p| n.contains(p)));
    if names.iter().any(|n| n == "kuldur") {
        Access::Refused(OWN)
    } else if any(PASSWORD_TOOLS) || part(&["password", "passkey", "authenticator", "credential", "keepass"]) {
        Access::Refused(PASSWORDS)
    } else if any(TERMINALS) || part(&["powershell", "command prompt", "command processor", "terminal", "git bash", "git cmd", "remote desktop", "windows sandbox", "autohotkey", "console window host"]) {
        Access::Refused(TERMINAL)
    } else if any(SYSTEM_TOOLS) || part(&["registry editor", "task manager", "control panel", "windows security", "antivirus", "group policy", "firewall", "windows tools", "administrative tools"]) || names.iter().any(|n| n == "settings" || n == "run") {
        Access::Refused(SYSTEM)
    } else if any(BROWSERS) {
        Access::Read(BROWSER)
    } else if names.iter().any(|n| n == "explorer" || n == "file explorer" || n == "windows explorer") {
        Access::Read(FILES)
    } else if any(EDITORS) || part(&["visual studio", "jetbrains"]) {
        Access::Read(EDITOR)
    } else {
        Access::Full
    }
}

/// Whether a program's path is one of macOS, so that its rules apply. Going by the
/// path lets the tests check them on every system.
#[cfg(any(target_os = "macos", test))]
fn is_mac(path: &str) -> bool {
    path.starts_with('/')
}

/// Kuldur's workbench runs in a browser window; its approvals are for the owner.
fn is_own_title(title: &str) -> bool {
    title == "Kuldur" || title.starts_with("Kuldur - ") || title.starts_with("Kuldur \u{2014} ")
}

/// What Kuldur may do with a window. Anything it cannot identify is refused.
pub fn access(window: &Window) -> Access {
    let class = window.class.as_str();
    let title = window.title.trim();
    if window.pid == std::process::id() {
        return Access::Refused(OWN);
    }
    if window.path.is_empty() {
        return Access::Refused(ADMIN);
    }
    #[cfg(any(target_os = "macos", test))]
    if is_mac(&window.path) {
        return macos_rules::access(window);
    }
    if window.elevated {
        return Access::Refused(ADMIN);
    }
    if matches!(class, "ConsoleWindowClass" | "PseudoConsoleWindow" | "CASCADIA_HOSTING_WINDOW_CLASS" | "mintty" | "PuTTY" | "VirtualConsoleClass" | "TscShellContainerClass") {
        return Access::Refused(TERMINAL);
    }
    if matches!(class, "Credential Dialog Xaml Host" | "NativeHWNDHost" | "$$$Secure UAP Background Window") {
        return Access::Refused(PASSWORDS);
    }
    if matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "XamlExplorerHostIslandWindow" | "TopLevelWindowForOverflowXamlIsland") {
        return Access::Refused("the taskbar, Start menu and desktop are off limits; use action open to start a program");
    }
    let by_name = names_access(&[window.file(), &window.name, &window.original]);
    let browser = by_name == Access::Read(BROWSER) || class == "MozillaWindowClass";
    if browser && is_own_title(title) {
        return Access::Refused(OWN);
    }
    match by_name {
        Access::Full if browser => Access::Read(BROWSER),
        // The Run box and Control Panel belong to Explorer.
        Access::Read(FILES) if class != "CabinetWClass" && class != "ExploreWClass" => Access::Refused(SYSTEM),
        other => other,
    }
}

/// Whether a program may be opened: only those Kuldur may also use.
pub fn app_access(app: &App) -> Result<(), &'static str> {
    #[cfg(any(target_os = "macos", test))]
    if is_mac(&app.target) {
        return macos_rules::app_access(app);
    }
    let file = app.target.rsplit(['\\', '/']).next().unwrap_or("");
    let id = app.id.to_ascii_lowercase();
    if ["terminal", "windows.immersivecontrolpanel", "sechealthui", "canonicalgroup", "remotedesktop", "windowssubsystem"].iter().any(|p| id.contains(p)) {
        return Err(SYSTEM);
    }
    // Shortcuts to scripts, installers, folders or web addresses are not programs.
    if !app.target.is_empty() && !app.target.ends_with(".exe") {
        return Err("that Start menu entry does not open a program directly; ask the owner to open it");
    }
    match names_access(&[file, &app.name]) {
        Access::Full => Ok(()),
        Access::Read(why) | Access::Refused(why) => Err(why),
    }
}

/// The entry meant by `name`: the exact name, else the only one that contains it.
#[cfg(any(windows, target_os = "macos", test))]
fn pick(apps: Vec<App>, name: &str) -> Result<App, String> {
    let wanted = name.trim().to_lowercase();
    if wanted.is_empty() {
        return Err("give the program's name in text".into());
    }
    if let Some(app) = apps.iter().find(|a| a.name.to_lowercase() == wanted) {
        return Ok(app.clone());
    }
    let near: Vec<App> = apps.into_iter().filter(|a| a.name.to_lowercase().contains(&wanted)).collect();
    match near.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(format!("there is no program called \"{name}\" on this computer")),
        many => Err(format!("which one: {}?", many.iter().take(8).map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

// ---------------------------------------------------------------- keys

/// One key with the keys held down with it. `key` is a Windows virtual key code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: u16,
}

/// Read keys such as "ctrl+s", and refuse the ones the system itself answers:
/// they would leave the approved program.
pub fn parse_keys(text: &str) -> Result<Combo, String> {
    parse_for(text, cfg!(target_os = "macos"))
}

/// On a Mac "ctrl" and "cmd" both mean Command; see `macos_rules::held`.
fn parse_for(text: &str, mac: bool) -> Result<Combo, String> {
    let mut combo = Combo::default();
    let lower = text.trim().to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('+').map(str::trim).collect();
    let key = parts.pop().filter(|k| !k.is_empty()).ok_or("give keys in text, such as enter or ctrl+s")?;
    #[cfg(any(target_os = "macos", test))]
    let mut command = false;
    for part in parts {
        match part {
            #[cfg(any(target_os = "macos", test))]
            "cmd" | "command" | "meta" | "super" if mac => command = true,
            "option" | "opt" if mac => combo.alt = true,
            "ctrl" | "control" | "strg" => combo.ctrl = true,
            "alt" => combo.alt = true,
            "shift" => combo.shift = true,
            "win" | "windows" | "super" | "meta" | "cmd" => return Err("shortcuts with the Windows key are not allowed".into()),
            _ => return Err(format!("unknown key '{part}'; press one combination at a time, such as ctrl+s")),
        }
    }
    let bytes = key.as_bytes();
    combo.key = match key {
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "page up" | "pgup" => 0x21,
        "pagedown" | "page down" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "space" => 0x20,
        "plus" | "=" => 0xBB,
        "minus" | "-" => 0xBD,
        "comma" | "," => 0xBC,
        "period" | "." => 0xBE,
        "win" | "windows" | "super" | "meta" | "cmd" => return Err("the Windows key is not allowed".into()),
        _ if bytes.len() == 1 && bytes[0].is_ascii_alphanumeric() => u16::from(bytes[0].to_ascii_uppercase()),
        _ => match key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
            Some(n @ 1..=12) => 0x6F + n,
            _ => return Err(format!("unknown key '{key}'")),
        },
    };
    #[cfg(any(target_os = "macos", test))]
    if mac {
        return macos_rules::settle(combo, command);
    }
    let switches = (combo.alt && matches!(combo.key, 0x09 | 0x1B)) || (combo.ctrl && combo.key == 0x1B);
    if switches || (combo.ctrl && combo.alt) {
        return Err("that shortcut belongs to Windows, not to the program, so it is not allowed".into());
    }
    Ok(combo)
}

// ---------------------------------------------------------------- one job

/// What one job (one message from the owner) knows about the desktop. A new
/// message starts with an empty one, which also ends every approval.
#[derive(Debug, Clone, Default)]
pub struct Job {
    /// Programs the owner approved, by [`Window::key`].
    pub approved: BTreeSet<String>,
    /// Programs whose contents were read.
    pub seen: BTreeSet<String>,
    /// Text from the web or a file was read during this job.
    pub outside: bool,
    /// The desktop itself has tainted this job.
    pub tainted: bool,
    pub owner: Option<Arc<Owner>>,
    windows: Vec<isize>,
    controls: Vec<(isize, Control)>,
    index: HashMap<(isize, Vec<i32>), usize>,
}

impl Job {
    /// Whether anything other than the program itself may be steering the model.
    pub fn influenced(&self, key: &str) -> bool {
        self.outside || self.seen.iter().any(|seen| seen != key)
    }

    /// The number of a window, the same for the whole job.
    pub fn window_number(&mut self, id: isize) -> usize {
        match self.windows.iter().position(|w| *w == id) {
            Some(at) => at + 1,
            None => {
                self.windows.push(id);
                self.windows.len()
            }
        }
    }
    pub fn window(&self, number: usize) -> Option<isize> {
        self.windows.get(number.checked_sub(1)?).copied()
    }

    /// Give every control a number. A control keeps its number for the whole job,
    /// so an old number never points at something else.
    pub fn number(&mut self, window: isize, controls: &[Control]) -> Vec<usize> {
        controls
            .iter()
            .map(|control| {
                let at = *self.index.entry((window, control.id.clone())).or_insert_with(|| {
                    self.controls.push((window, control.clone()));
                    self.controls.len() - 1
                });
                self.controls[at].1 = control.clone();
                at + 1
            })
            .collect()
    }
    pub fn control(&self, number: usize) -> Option<&(isize, Control)> {
        self.controls.get(number.checked_sub(1)?)
    }
}

// Compiled here too, so the answer other systems give is checked on Windows.
#[cfg(all(test, windows))]
#[path = "desktop/other.rs"]
mod other;
#[cfg(test)]
mod tests;
