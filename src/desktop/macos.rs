//! macOS: the Accessibility API to read programs, CGEvent to use them, the window
//! server to list and picture them. Everything runs on one worker thread.
//! Whatever can be decided without asking macOS is in `macos_rules.rs`.
//!
//! macOS gives none of this to a program until the owner switches it on under
//! Accessibility and Screen Recording. [`missing`] says what is lacking; Kuldur
//! only checks and never asks macOS to show its own prompt.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CStr, c_void},
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFMachPort, CFNumber, CFRange, CFRetained, CFRunLoop, CFString, CFType, CGPoint, CGRect,
    CGSize, ConcreteType, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGDisplayBounds, CGError, CGEvent, CGEventField, CGEventFlags,
    CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy,
    CGEventType, CGGetActiveDisplayList, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGMainDisplayID, CGMouseButton,
    CGPreflightScreenCaptureAccess, CGRectMakeWithDictionaryRepresentation, CGScrollEventUnit, CGWindowImageOption,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowIsOnscreen,
    kCGWindowLayer, kCGWindowName, kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::{NSBundle, NSFileManager, NSString};

use super::{
    Access, App, Area, Click, Combo, Control, Frame, Guard, Input, Owner, Page, Place, Rect, Screen, TAKEN_OVER, Window, access,
    macos_rules as rules, pick,
};

/// Marks Kuldur's own input, so everything else counts as the owner's.
const TAG: i64 = 0x4B55_4C44;

const READ_TIME: Duration = Duration::from_secs(4);
/// How long one question to a program may take, in seconds.
const ANSWER_TIME: f32 = 1.0;
const MAX_CONTROLS: usize = 600;
const MAX_VISITS: usize = 5000;
const VALUE_CHARS: usize = 200;
const DOCUMENT_CHARS: usize = 3000;

const SILENT: &str = "that program is not responding";
const CLOSED: &str = "that window is closed";

pub struct Native;

#[cfg_attr(target_vendor = "apple", link(name = "Carbon", kind = "framework"))]
unsafe extern "C" {
    /// True while any program takes a password from the keyboard.
    safe fn IsSecureEventInputEnabled() -> u8;
}

/// What the owner still has to allow, in words.
pub fn missing() -> Option<String> {
    let program = std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    let trusted = unsafe { AXIsProcessTrusted() };
    rules::missing(trusted, CGPreflightScreenCaptureAccess(), rules::app_of(&program))
}

/// Without both permissions window titles are hidden, so Kuldur's own window
/// could not be told from others. So nothing works until both are there.
fn allowed() -> Result<(), String> {
    missing().map_or(Ok(()), Err)
}

// ---------------------------------------------------------------- worker

struct Worker {
    /// Controls read so far, per window, with the number they were given.
    elements: HashMap<isize, HashMap<CFRetained<AXUIElement>, i32>>,
    next: i32,
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Run something on the worker thread and wait for it.
fn on_worker<T: Send + 'static>(work: impl FnOnce(&mut Worker) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    static WORKER: LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = LazyLock::new(|| Mutex::new(None));
    allowed()?;
    let (reply, answer) = mpsc::channel();
    let mut job: Job = Box::new(move |worker| {
        let _ = reply.send(autoreleasepool(|_| work(worker)));
    });
    let mut slot = WORKER.lock().map_err(|_| "the desktop worker failed")?;
    for _ in 0..2 {
        if let Some(sender) = slot.as_ref() {
            match sender.send(job) {
                Ok(()) => {
                    drop(slot);
                    return answer.recv().map_err(|_| "reading the desktop failed; try again".to_string())?;
                }
                // The thread ended after a fault: start a new one.
                Err(mpsc::SendError(back)) => job = back,
            }
        }
        let (sender, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("desktop".into())
            .spawn(move || {
                // Set on the whole system's element, this holds for every program.
                unsafe { AXUIElement::new_system_wide().set_messaging_timeout(ANSWER_TIME) };
                let mut worker = Worker { elements: HashMap::new(), next: 0 };
                while let Ok(job) = jobs.recv() {
                    job(&mut worker);
                }
            })
            .map_err(|e| e.to_string())?;
        *slot = Some(sender);
    }
    Err("the desktop worker could not start".into())
}

// ---------------------------------------------------------------- programs

/// What a process is. Fields stay empty when macOS does not say, and an empty
/// path or bundle id counts as off limits.
#[derive(Clone, Default)]
struct Program {
    path: String,
    name: String,
    bundle: String,
    other_user: bool,
}

fn program_of(pid: i32) -> Program {
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let path = String::from_utf8_lossy(&buffer[..usize::try_from(length).unwrap_or(0)]).to_lowercase();
    // SAFETY: plain numbers, for which all zeros is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    let other_user = got != size || info.pbi_uid != unsafe { libc::geteuid() };
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
    let text = |text: Option<objc2::rc::Retained<NSString>>| text.map_or(String::new(), |t| t.to_string());
    Program {
        path,
        name: text(app.as_ref().and_then(|a| a.localizedName())),
        bundle: text(app.as_ref().and_then(|a| a.bundleIdentifier())).to_lowercase(),
        other_user,
    }
}

// ---------------------------------------------------------------- windows

/// One window as the window server lists it.
struct Listed {
    id: u32,
    pid: i32,
    layer: i64,
    title: String,
    rect: Rect,
    on_screen: bool,
}

fn place(rect: CGRect) -> Rect {
    rules::rect_of(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height)
}

/// Windows front to back.
fn listed(which: CGWindowListOption) -> Result<Vec<Listed>, String> {
    let list = CGWindowListCopyWindowInfo(which, kCGNullWindowID).ok_or("macOS did not list the open windows")?;
    // SAFETY: documented as an array of dictionaries with text keys.
    let list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> = unsafe { CFRetained::cast_unchecked(list) };
    let one = |entry: CFRetained<CFDictionary<CFString, CFType>>| {
        let number = |key: &CFString| entry.get(key).and_then(|v| v.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64));
        // SAFETY: constants of the framework.
        let (id, owner, layer, alpha, name, bounds, shown) = unsafe {
            (kCGWindowNumber, kCGWindowOwnerPID, kCGWindowLayer, kCGWindowAlpha, kCGWindowName, kCGWindowBounds, kCGWindowIsOnscreen)
        };
        if number(alpha) == Some(0.0) {
            return None;
        }
        let mut rect = CGRect::default();
        let bounds = entry.get(bounds)?;
        if !unsafe { CGRectMakeWithDictionaryRepresentation(bounds.downcast_ref::<CFDictionary>(), &mut rect) } {
            return None;
        }
        Some(Listed {
            id: number(id)? as u32,
            pid: number(owner)? as i32,
            layer: number(layer)? as i64,
            title: entry.get(name).and_then(|v| text_of(&v)).unwrap_or_default(),
            rect: place(rect),
            on_screen: entry.get(shown).is_some_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::as_bool)),
        })
    };
    Ok(list.iter().filter_map(one).collect())
}

fn on_screen() -> Result<Vec<Listed>, String> {
    listed(CGWindowListOption::OptionOnScreenOnly)
}

fn describe(window: &Listed, program: Program) -> Window {
    Window {
        id: window.id as isize,
        pid: window.pid as u32,
        path: program.path,
        name: program.name,
        original: program.bundle,
        class: rules::kind_of_layer(window.layer).into(),
        title: window.title.clone(),
        rect: window.rect,
        minimized: false,
        front: false,
        elevated: program.other_user,
    }
}

/// Everything on the screen, front to back, without the see-through windows of
/// macOS itself.
fn visible() -> Result<Vec<Window>, String> {
    let monitors = monitors();
    let mut programs: HashMap<i32, Program> = HashMap::new();
    let windows = on_screen()?;
    let all = windows.iter().filter(|w| !w.rect.is_empty()).map(|window| {
        let program = programs.entry(window.pid).or_insert_with(|| program_of(window.pid)).clone();
        describe(window, program)
    });
    Ok(all.filter(|w| !rules::is_see_through(w, &monitors)).collect())
}

/// The window list knows no minimized state, so the programs with windows that
/// are off the screen are asked. Windows on another Space are left out.
fn minimized(until: Instant) -> Result<Vec<Window>, String> {
    let away: Vec<Listed> = listed(CGWindowListOption::OptionAll)?
        .into_iter()
        .filter(|w| !w.on_screen && w.layer == 0 && !w.title.is_empty())
        .collect();
    let mut found = Vec::new();
    let mut asked = Vec::new();
    for window in &away {
        if asked.contains(&window.pid) || Instant::now() > until {
            continue;
        }
        asked.push(window.pid);
        let program = program_of(window.pid);
        // Programs that are off limits are not even asked.
        if matches!(access(&describe(window, program.clone())), Access::Refused(_)) {
            continue;
        }
        for element in windows_of(window.pid).unwrap_or_default() {
            if flag(&element, "AXMinimized") == Some(true)
                && let Some(id) = window_id(&element)
                && let Some(entry) = away.iter().find(|w| w.id == id && w.pid == window.pid)
            {
                found.push(Window { minimized: true, ..describe(entry, program.clone()) });
            }
        }
    }
    Ok(found)
}

fn open_windows() -> Result<Vec<Window>, String> {
    let mut windows = visible()?;
    windows.retain(|w| match w.class.as_str() {
        rules::NORMAL => !w.title.is_empty(),
        rules::DIALOG => true,
        _ => false,
    });
    let active = active_pid().or_else(|| windows.first().map(|w| w.pid as i32));
    if let Some(front) = windows.iter_mut().find(|w| Some(w.pid as i32) == active) {
        front.front = true;
    }
    windows.extend(minimized(Instant::now() + Duration::from_secs(2))?);
    Ok(windows)
}

// ---------------------------------------------------------------- Accessibility

/// The answer to one attribute.
enum Answer {
    Value(CFRetained<CFType>),
    /// The control has no such thing.
    Nothing,
    /// The program did not say.
    Unknown,
}

impl Answer {
    fn value(&self) -> Option<&CFType> {
        if let Self::Value(value) = self { Some(value) } else { None }
    }
    fn text(&self) -> Option<String> {
        self.value().and_then(text_of)
    }
}

fn text_of(value: &CFType) -> Option<String> {
    value.downcast_ref::<CFString>().map(ToString::to_string)
}

fn number_of(value: &CFType) -> Option<f64> {
    let truth = || value.downcast_ref::<CFBoolean>().map(|b| f64::from(u8::from(b.as_bool())));
    value.downcast_ref::<CFNumber>().and_then(CFNumber::as_f64).or_else(truth)
}

fn is_absent(error: AXError) -> bool {
    error == AXError::NoValue || error == AXError::AttributeUnsupported
}

/// Read a point, size or error out of the box the Accessibility API puts it in.
fn unbox<T: Default>(value: &CFType, kind: AXValueType) -> Option<T> {
    let boxed = value.downcast_ref::<AXValue>()?;
    let mut out = T::default();
    // SAFETY: the callers pair each kind with the type it stands for, and macOS
    // checks that the box holds that kind.
    unsafe { boxed.value(kind, NonNull::from(&mut out).cast()) }.then_some(out)
}

fn rect_from(position: &Answer, size: &Answer) -> Rect {
    let point = position.value().and_then(|v| unbox::<CGPoint>(v, AXValueType::CGPoint));
    let size = size.value().and_then(|v| unbox::<CGSize>(v, AXValueType::CGSize));
    match (point, size) {
        (Some(origin), Some(size)) => place(CGRect { origin, size }),
        _ => Rect::default(),
    }
}

fn ask(element: &AXUIElement, attribute: &str) -> Result<Answer, AXError> {
    let mut value: *const CFType = std::ptr::null();
    let error = unsafe { element.copy_attribute_value(&CFString::from_str(attribute), NonNull::from(&mut value)) };
    if error == AXError::Success {
        // SAFETY: a copy function hands over one reference.
        let value = NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) });
        return Ok(value.map_or(Answer::Nothing, Answer::Value));
    }
    if is_absent(error) { Ok(Answer::Nothing) } else { Err(error) }
}

/// Several attributes in one question, in the order of `names`.
fn ask_all(element: &AXUIElement, names: &CFArray) -> Result<Vec<Answer>, AXError> {
    let mut values: *const CFArray = std::ptr::null();
    let options = AXCopyMultipleAttributeOptions(0);
    let error = unsafe { element.copy_multiple_attribute_values(names, options, NonNull::from(&mut values)) };
    let Some(values) = NonNull::new(values.cast_mut()).filter(|_| error == AXError::Success) else {
        return Err(if error == AXError::Success { AXError::Failure } else { error });
    };
    // SAFETY: a copy function hands over one reference, to an array of objects.
    let values: CFRetained<CFArray<CFType>> = unsafe { CFRetained::cast_unchecked(CFRetained::from_raw(values)) };
    let answers: Vec<Answer> = values
        .iter()
        .map(|value| match unbox::<i32>(&value, AXValueType::AXError) {
            Some(error) if is_absent(AXError(error)) => Answer::Nothing,
            Some(_) => Answer::Unknown,
            None => Answer::Value(value),
        })
        .collect();
    if answers.len() == names.len() { Ok(answers) } else { Err(AXError::Failure) }
}

fn element_from<T: ConcreteType>(answer: &Answer) -> Option<CFRetained<T>> {
    let Answer::Value(value) = answer else { return None };
    value.clone().downcast::<T>().ok()
}

fn elements_from(answer: &Answer) -> Vec<CFRetained<AXUIElement>> {
    let Some(list) = element_from::<CFArray>(answer) else { return Vec::new() };
    // SAFETY: arrays from the Accessibility API hold objects; each is checked below.
    let list: CFRetained<CFArray<CFType>> = unsafe { CFRetained::cast_unchecked(list) };
    list.iter().filter_map(|e| e.downcast::<AXUIElement>().ok()).collect()
}

fn flag(element: &AXUIElement, attribute: &str) -> Option<bool> {
    ask(element, attribute).ok()?.value().and_then(number_of).map(|v| v != 0.0)
}

fn set(element: &AXUIElement, attribute: &str, on: bool) -> bool {
    unsafe { element.set_attribute_value(&CFString::from_str(attribute), CFBoolean::new(on)) == AXError::Success }
}

fn application(pid: i32) -> CFRetained<AXUIElement> {
    unsafe { AXUIElement::new_application(pid) }
}

fn windows_of(pid: i32) -> Result<Vec<CFRetained<AXUIElement>>, String> {
    ask(&application(pid), "AXWindows").map(|answer| elements_from(&answer)).map_err(|_| SILENT.to_string())
}

fn pid_of(element: &AXUIElement) -> Option<i32> {
    let mut pid = 0;
    (unsafe { element.pid(NonNull::from(&mut pid)) } == AXError::Success).then_some(pid)
}

/// The program the keyboard belongs to, asked fresh. (NSWorkspace knows it too,
/// but only updates in programs with an event loop on the main thread.)
fn active_pid() -> Option<i32> {
    let system = unsafe { AXUIElement::new_system_wide() };
    pid_of(&*element_from::<AXUIElement>(&ask(&system, "AXFocusedApplication").ok()?)?)
}

/// The window server's number of an Accessibility window. macOS has no public way
/// to get it; this function has been there unchanged for many versions. It is
/// looked up while running, so Kuldur still starts should it ever go.
fn window_id(element: &AXUIElement) -> Option<u32> {
    type Lookup = unsafe extern "C" fn(*const AXUIElement, *mut u32) -> i32;
    static LOOKUP: LazyLock<Option<Lookup>> = LazyLock::new(|| {
        const NAME: &CStr = c"_AXUIElementGetWindow";
        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, NAME.as_ptr()) };
        // SAFETY: this is the signature of that function.
        (!found.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Lookup>(found) })
    });
    let mut id = 0;
    let error = unsafe { (*LOOKUP)?(element, &mut id) };
    (error == 0 && id != 0).then_some(id)
}

/// The Accessibility side of a window.
fn window_element(window: isize, pid: i32) -> Result<CFRetained<AXUIElement>, String> {
    let all = windows_of(pid)?;
    all.into_iter()
        .find(|e| window_id(e).is_some_and(|id| id as isize == window))
        .ok_or_else(|| "that program does not describe this window".into())
}

fn find_listed(window: isize) -> Result<Listed, String> {
    listed(CGWindowListOption::OptionAll)?.into_iter().find(|w| w.id as isize == window).ok_or_else(|| CLOSED.into())
}

// ---------------------------------------------------------------- reading

/// Asked of every control. Never its value: that waits until it is known not to
/// be a password field.
const ATTRIBUTES: [&str; 13] = [
    "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXPlaceholderValue", "AXTitleUIElement", "AXPosition", "AXSize",
    "AXEnabled", "AXFocused", "AXSelected", "AXExpanded", "AXChildren",
];

fn attribute_names() -> CFRetained<CFArray> {
    let names: Vec<CFRetained<CFString>> = ATTRIBUTES.iter().map(|name| CFString::from_str(name)).collect();
    // SAFETY: an array of text is an array of objects.
    unsafe { CFRetained::cast_unchecked(CFArray::from_retained_objects(&names)) }
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(limit) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text,
    }
}

/// The start of a long text, without fetching all of it.
fn beginning(element: &AXUIElement) -> Option<String> {
    let length = number_of(ask(element, "AXNumberOfCharacters").ok()?.value()?)?;
    if length <= DOCUMENT_CHARS as f64 {
        return None;
    }
    let mut range = CFRange { location: 0, length: DOCUMENT_CHARS as isize };
    let mut text: *const CFType = std::ptr::null();
    unsafe {
        let range = AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast())?;
        let name = CFString::from_static_str("AXStringForRange");
        let error = element.copy_parameterized_attribute_value(&name, &range, NonNull::from(&mut text));
        let text = CFRetained::from_raw(NonNull::new(text.cast_mut()).filter(|_| error == AXError::Success)?);
        text_of(&text).map(|t| format!("{t} ..."))
    }
}

struct Seen {
    control: Control,
    role: String,
    children: Vec<CFRetained<AXUIElement>>,
}

fn look_at(element: &AXUIElement, names: &CFArray) -> Result<Seen, AXError> {
    let answers = ask_all(element, names)?;
    let [role, subrole, title, description, placeholder, label, position, size, enabled, focused, selected, expanded, children] =
        answers.as_slice()
    else {
        return Err(AXError::Failure);
    };
    let is = |answer: &Answer| answer.value().and_then(number_of).map(|v| v != 0.0);
    let said = |answer: &Answer| (!matches!(answer, Answer::Unknown)).then(|| answer.text().unwrap_or_default());
    let (role, subrole) = (said(role), said(subrole));
    let password = rules::is_password(role.as_deref(), subrole.as_deref());
    let (role, subrole) = (role.unwrap_or_default(), subrole.unwrap_or_default());
    let kind = rules::kind_of(&role, &subrole);
    let mut name = [title, description].into_iter().filter_map(Answer::text).find(|t| !t.trim().is_empty()).unwrap_or_default();
    // A label beside the control. Only read when it is plain text.
    if name.is_empty()
        && let Some(label) = element_from::<AXUIElement>(label)
        && ask(&label, "AXRole").is_ok_and(|r| r.text().as_deref() == Some("AXStaticText"))
    {
        name = ask(&label, "AXValue").ok().and_then(|v| v.text()).unwrap_or_default();
    }
    if name.is_empty() {
        name = placeholder.text().unwrap_or_default();
    }
    let mut states = Vec::new();
    if is(enabled) == Some(false) {
        states.push("disabled");
    }
    let mut value = String::new();
    if !password && !matches!(kind, "" | "picture" | "link" | "menu item" | "row" | "tree item" | "dialog") {
        let limit = if kind == "document" { DOCUMENT_CHARS } else { VALUE_CHARS };
        let long = if kind == "document" { beginning(element) } else { None };
        let answer = if long.is_none() { ask(element, "AXValue").ok() } else { None };
        if let Some(text) = long.or_else(|| answer.as_ref().and_then(Answer::text)) {
            value = clip(&text, limit);
        } else if let Some(number) = answer.as_ref().and_then(Answer::value).and_then(number_of) {
            let (text, state) = rules::number_meaning(&role, kind, number);
            value = text;
            states.extend(state);
        }
        // What a text says is its name, as on Windows.
        if kind == "text" && !value.is_empty() {
            name = std::mem::take(&mut value);
        }
    }
    if is(selected) == Some(true) && !states.contains(&"selected") {
        states.push("selected");
    }
    match is(expanded) {
        Some(true) => states.push("open"),
        Some(false) => states.push("closed"),
        None => {}
    }
    if is(focused) == Some(true) {
        states.push("focused");
    }
    let limit = if kind == "text" { VALUE_CHARS } else { 120 };
    Ok(Seen {
        control: Control { id: Vec::new(), kind, name: clip(&name, limit), value, states, password, rect: rect_from(position, size) },
        children: elements_from(children),
        role,
    })
}

struct Reader<'a> {
    names: CFRetained<CFArray>,
    until: Instant,
    visits: usize,
    page: Page,
    known: &'a mut HashMap<CFRetained<AXUIElement>, i32>,
    next: &'a mut i32,
    problem: Option<AXError>,
}

impl Reader<'_> {
    /// `within` is the part of the screen in which children can be seen.
    fn walk(&mut self, element: &CFRetained<AXUIElement>, above: &str, within: Rect, depth: usize) {
        if self.visits >= MAX_VISITS || self.page.controls.len() >= MAX_CONTROLS || Instant::now() > self.until {
            self.page.cut = true;
            return;
        }
        self.visits += 1;
        let Seen { mut control, role, mut children } = match look_at(element, &self.names) {
            Ok(seen) => seen,
            Err(error) => {
                // It went away meanwhile, or the program hangs: then ask no more.
                if error == AXError::CannotComplete {
                    self.until = Instant::now();
                }
                self.page.cut = true;
                self.problem.get_or_insert(error);
                return;
            }
        };
        if rules::is_skipped(&role) {
            return;
        }
        let shown = rules::overlap(control.rect, within);
        let away = shown.is_empty();
        // Rows scrolled out of view: say there is more instead of listing them all.
        if away && matches!(control.kind, "row" | "tree item") {
            self.page.cut = true;
            return;
        }
        let plain = matches!(control.kind, "text" | "picture" | "dialog" | "progress" | "row" | "tree item");
        let useful = match control.kind {
            "" => control.password,
            _ if plain => !control.name.is_empty() || !control.value.is_empty(),
            _ => true,
        };
        // A button and the label inside it are one thing to a reader.
        let repeats = matches!(control.kind, "text" | "picture") && control.name == above;
        let name = if control.name.is_empty() { above.to_string() } else { control.name.clone() };
        let password = control.password;
        if useful && !repeats && !away && depth > 0 {
            let next = &mut *self.next;
            let id = *self.known.entry(element.clone()).or_insert_with(|| {
                *next += 1;
                *next
            });
            control.id = vec![id];
            self.page.controls.push(control);
        }
        if depth > 60 || password {
            return;
        }
        // Long lists offer what is in view, which saves asking every row.
        let in_view = match role.as_str() {
            "AXTable" | "AXOutline" => "AXVisibleRows",
            "AXList" => "AXVisibleChildren",
            _ => "",
        };
        if !in_view.is_empty()
            && let Ok(answer) = ask(element, in_view)
        {
            let visible = elements_from(&answer);
            if !visible.is_empty() && visible.len() < children.len() {
                self.page.cut = true;
                children = visible;
            }
        }
        let within = if role == "AXScrollArea" && !away { shown } else { within };
        for child in children {
            self.walk(&child, &name, within, depth + 1);
            if self.page.cut && Instant::now() > self.until {
                return;
            }
        }
    }
}

impl Worker {
    fn read(&mut self, window: isize) -> Result<Page, String> {
        let open = listed(CGWindowListOption::OptionAll)?;
        let target = open.iter().find(|w| w.id as isize == window).ok_or(CLOSED)?;
        // Controls of closed windows are of no more use.
        self.elements.retain(|id, _| open.iter().any(|w| w.id as isize == *id));
        // Programs built on web technology describe themselves only when asked to.
        // Others do not know this and ignore it.
        if set(&application(target.pid), "AXManualAccessibility", true) && !self.elements.contains_key(&window) {
            std::thread::sleep(Duration::from_millis(300));
        }
        let element = window_element(window, target.pid)?;
        let mut reader = Reader {
            names: attribute_names(),
            until: Instant::now() + READ_TIME,
            visits: 0,
            page: Page::default(),
            known: self.elements.entry(window).or_default(),
            next: &mut self.next,
            problem: None,
        };
        reader.walk(&element, "", target.rect, 0);
        match reader.problem {
            Some(error) if reader.page.controls.is_empty() => Err(if error == AXError::CannotComplete {
                SILENT.into()
            } else {
                format!("that window could not be read (error {})", error.0)
            }),
            _ => Ok(reader.page),
        }
    }

    fn element(&self, window: isize, control: &Control) -> Option<CFRetained<AXUIElement>> {
        let [wanted] = control.id.as_slice() else { return None };
        self.elements.get(&window)?.iter().find(|(_, id)| *id == wanted).map(|(element, _)| element.clone())
    }
}

// ---------------------------------------------------------------- capturing

/// All monitors in points, the main one first.
fn monitors() -> Vec<Rect> {
    let mut ids = [0u32; 32];
    let mut count = 0;
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != CGError::Success {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut ids = ids[..(count as usize).min(ids.len())].to_vec();
    ids.sort_by_key(|id| *id != main);
    ids.into_iter().map(|id| place(CGDisplayBounds(id))).collect()
}

/// A picture of exactly these windows and nothing else, `rect` of the desktop.
/// ScreenCaptureKit would be the newer way, but takes single pictures only from
/// macOS 14 on; this works from 13 up and still does on later versions.
#[allow(deprecated)]
fn picture(rect: Rect, windows: &[u32]) -> Result<Frame, String> {
    if rect.is_empty() {
        return Err("there is nothing to picture".into());
    }
    let bounds = CGRect {
        origin: CGPoint { x: f64::from(rect.left), y: f64::from(rect.top) },
        size: CGSize { width: f64::from(rect.width()), height: f64::from(rect.height()) },
    };
    // The list holds the bare numbers in place of pointers, so no callbacks.
    let mut numbers: Vec<*const c_void> = windows.iter().map(|id| std::ptr::without_provenance(*id as usize)).collect();
    let options = CGWindowImageOption::BoundsIgnoreFraming | CGWindowImageOption::BestResolution;
    let image = unsafe {
        let list = CFArray::new(None, numbers.as_mut_ptr(), numbers.len() as isize, std::ptr::null()).ok_or("out of memory")?;
        objc2_core_graphics::CGWindowListCreateImageFromArray(bounds, &list, options)
    };
    let image = image.ok_or("macOS did not give a picture of that")?;
    frame_of(&image, rect)
}

/// Draw the image into memory of a known layout, whatever its own is.
fn frame_of(image: &CGImage, rect: Rect) -> Result<Frame, String> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    if width == 0 || height == 0 || width.saturating_mul(height) > 100_000_000 {
        return Err("there is nothing to picture".into());
    }
    let mut pixels = vec![0u8; width * height * 4];
    let layout = CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::NoneSkipLast.0;
    let colors = CGColorSpace::new_device_rgb().ok_or("macOS did not give a picture of that")?;
    {
        // SAFETY: `pixels` has the size told here and outlives the context.
        let context = unsafe { CGBitmapContextCreate(pixels.as_mut_ptr().cast(), width, height, 8, width * 4, Some(&colors), layout) }
            .ok_or("macOS did not give a picture of that")?;
        let whole = CGRect { origin: CGPoint::default(), size: CGSize { width: width as f64, height: height as f64 } };
        CGContext::draw_image(Some(&context), whole, Some(image));
    }
    let rgb = pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    Ok(Frame { rect, width: width as u32, height: height as u32, rgb })
}

fn picture_window(window: isize) -> Result<Frame, String> {
    let target = find_listed(window)?;
    if !target.on_screen {
        return Err("that window is minimized or on another Space; use action focus first".into());
    }
    picture(target.rect, &[target.id])
}

/// Only windows Kuldur may see are drawn. `capture` then also paints the places
/// of the others black, so the owner's rules do not hang on this list alone.
fn picture_monitor(number: usize) -> Result<Frame, String> {
    let rect = *monitors().get(number).ok_or("there is no such monitor")?;
    let shown: Vec<u32> = visible()?
        .iter()
        .filter(|w| !matches!(access(w), Access::Refused(_)) && !rules::overlap(w.rect, rect).is_empty())
        .map(|w| w.id as u32)
        .collect();
    if shown.is_empty() {
        let (width, height) = (rect.width() as u32, rect.height() as u32);
        return Ok(Frame { rect, width, height, rgb: vec![0; width as usize * height as usize * 3] });
    }
    picture(rect, &shown)
}

// ---------------------------------------------------------------- noticing the owner

thread_local! {
    static WATCHED: RefCell<Weak<Owner>> = const { RefCell::new(Weak::new()) };
}

fn owner_touched() {
    WATCHED.with(|w| {
        if let Some(owner) = w.borrow().upgrade() {
            owner.touched();
        }
    });
}

/// Which keys were pressed is never looked at, only that something was.
unsafe extern "C-unwind" fn on_input(
    _: CGEventTapProxy,
    _: CGEventType,
    event: NonNull<CGEvent>,
    _: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: macOS passes a live event.
    let from = |field| CGEvent::integer_value_field(Some(unsafe { event.as_ref() }), field);
    let ours = from(CGEventField::EventSourceUserData) == TAG
        || from(CGEventField::EventSourceUnixProcessID) == i64::from(std::process::id());
    if !ours {
        owner_touched();
    }
    event.as_ptr()
}

fn listen() -> Option<(CFRetained<CFMachPort>, CFRetained<CFRunLoop>)> {
    let kinds = [
        CGEventType::LeftMouseDown, CGEventType::RightMouseDown, CGEventType::OtherMouseDown, CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged, CGEventType::RightMouseDragged, CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel, CGEventType::KeyDown, CGEventType::FlagsChanged,
    ];
    let mask = kinds.iter().fold(0u64, |mask, kind| mask | 1 << kind.0);
    // SAFETY: the callback uses no user data and lives as long as the program.
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            mask,
            Some(on_input),
            std::ptr::null_mut(),
        )
    }?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    let run_loop = CFRunLoop::current()?;
    run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    CGEvent::tap_enable(&tap, true);
    CGEvent::tap_is_enabled(&tap).then_some((tap, run_loop))
}

fn watch() -> Result<Arc<Owner>, String> {
    let owner = Arc::new(Owner::default());
    let watched = Arc::downgrade(&owner);
    let ended = Arc::new(AtomicBool::new(false));
    let end = ended.clone();
    let (ready, started) = mpsc::channel();
    std::thread::Builder::new()
        .name("desktop-owner".into())
        .spawn(move || {
            WATCHED.with(|w| *w.borrow_mut() = watched);
            let Some((tap, _run_loop)) = listen() else {
                let _ = ready.send(false);
                return;
            };
            let _ = ready.send(true);
            while !end.load(Ordering::SeqCst) {
                CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.2, false);
                // macOS switches off listeners that answer late. What happened
                // meanwhile is unknown, so it counts as the owner.
                if !CGEvent::tap_is_enabled(&tap) {
                    owner_touched();
                    CGEvent::tap_enable(&tap, true);
                }
            }
            tap.invalidate();
        })
        .map_err(|e| e.to_string())?;
    if !started.recv().unwrap_or(false) {
        return Err("macOS does not let Kuldur notice when you use the mouse, so it will not use the desktop".into());
    }
    owner.on_end(move || ended.store(true, Ordering::SeqCst));
    Ok(owner)
}

// ---------------------------------------------------------------- acting

/// Command, Shift, Option and Control, left and right.
const MODIFIER_KEYS: [u16; 8] = [55, 54, 56, 60, 58, 61, 59, 62];

/// A source of its own, so keys the owner holds do not mix into Kuldur's events.
fn source() -> Result<CFRetained<CGEventSource>, String> {
    let source = CGEventSource::new(CGEventSourceStateID::Private).ok_or("macOS did not accept the input")?;
    CGEventSource::set_user_data(Some(&source), TAG);
    // Else macOS would ignore the owner for a moment after each event.
    CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
    Ok(source)
}

fn send(event: Option<CFRetained<CGEvent>>) -> Result<(), String> {
    let event = event.ok_or("macOS did not accept the input")?;
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    Ok(())
}

fn point_of((x, y): (i32, i32)) -> CGPoint {
    CGPoint { x: f64::from(x), y: f64::from(y) }
}

fn cursor() -> CGPoint {
    CGEvent::location(CGEvent::new(None).as_deref())
}

struct Hands<'a> {
    worker: &'a Worker,
    target: &'a Window,
    guard: &'a Guard,
    source: CFRetained<CGEventSource>,
}

impl Hands<'_> {
    fn pid(&self) -> i32 {
        self.target.pid as i32
    }

    /// The approved program, or why not. Asked anew each time.
    fn belongs(&self, found: &Window, what: &str) -> Result<(), String> {
        if let Access::Read(why) | Access::Refused(why) = access(found) {
            return Err(format!("{what} {}: {why}", found.label()));
        }
        if found.key() != self.target.key() || found.original != self.target.original {
            return Err(format!("{what} another program, {}, so Kuldur let go", found.label()));
        }
        Ok(())
    }

    fn process_belongs(&self, pid: i32, what: &str) -> Result<(), String> {
        let window = Listed { id: 0, pid, layer: 0, title: String::new(), rect: Rect::default(), on_screen: true };
        self.belongs(&describe(&window, program_of(pid)), what)
    }

    /// Whether the approved program has the keyboard now.
    fn is_front(&self) -> Result<(), String> {
        const LOST: &str = "that program is not in front, or macOS is asking the owner something; Kuldur let go";
        match active_pid() {
            Some(pid) if pid != self.pid() => {
                self.process_belongs(pid, "in front is")?;
                return Err(LOST.into());
            }
            Some(_) => {}
            // Some programs do not answer this. Then the front window must be its own.
            None => {
                let windows = on_screen()?;
                if windows.iter().find(|w| w.layer == 0).map(|w| w.pid) != Some(self.pid()) {
                    return Err(LOST.into());
                }
            }
        }
        if flag(&application(self.pid()), "AXFrontmost") != Some(true) {
            return Err(LOST.into());
        }
        self.process_belongs(self.pid(), "in front is")
    }

    /// Runs right before every single input.
    fn ready(&self) -> Result<(), String> {
        self.guard.check()?;
        // A key the owner holds down would turn typed letters into shortcuts.
        if MODIFIER_KEYS.iter().any(|key| CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, *key)) {
            return Err(TAKEN_OVER.into());
        }
        // Also hides the owner's own keys from Kuldur, so it could not make way.
        if IsSecureEventInputEnabled() != 0 {
            return Err("a program is taking a password from the keyboard right now, which only the owner may type".into());
        }
        self.is_front()?;
        // The owner may have come back while macOS was asked.
        self.guard.check()
    }

    /// Like `ready`, for keys: also never into a password field. `text` needs a
    /// field; a shortcut may go to a program in which nothing has the cursor.
    fn ready_to_type(&self, text: bool) -> Result<(), String> {
        const UNCLEAR: &str = "cannot tell where the typing would go; click the field first";
        let focused = ask(&application(self.pid()), "AXFocusedUIElement").map_err(|_| UNCLEAR)?;
        match element_from::<AXUIElement>(&focused) {
            Some(field) => {
                let subrole = ask(&field, "AXSubrole").map_err(|_| UNCLEAR)?;
                if rules::is_password(Some(""), Some(&subrole.text().unwrap_or_default())) {
                    return Err("the cursor is in a password field, which only the owner may fill in".into());
                }
            }
            None if text => return Err(UNCLEAR.into()),
            None => {}
        }
        self.ready()
    }

    /// Whether the window, or a dialog that belongs to it, is the program's front one.
    fn window_in_front(&self) -> Result<bool, String> {
        let windows = on_screen()?;
        let kinds = [rules::NORMAL, rules::DIALOG];
        let Some(front) = windows.iter().find(|w| w.pid == self.pid() && kinds.contains(&rules::kind_of_layer(w.layer))) else {
            return Ok(false);
        };
        if front.id as isize == self.target.id {
            return Ok(true);
        }
        if !windows.iter().any(|w| w.id as isize == self.target.id) {
            return Ok(false);
        }
        // Sheets are not among the program's windows; dialogs say that they are one.
        Ok(match window_element(front.id as isize, self.pid()) {
            Ok(other) => {
                flag(&other, "AXModal") == Some(true)
                    || ask(&other, "AXSubrole").is_ok_and(|s| matches!(s.text().as_deref(), Some("AXDialog" | "AXSystemDialog")))
            }
            Err(_) => true,
        })
    }

    fn focus(&self) -> Result<(), String> {
        self.guard.check()?;
        let now = find_listed(self.target.id)?;
        if now.pid != self.pid() {
            return Err(CLOSED.into());
        }
        self.belongs(&describe(&now, program_of(now.pid)), "that is")?;
        for _ in 0..4 {
            if self.is_front().is_ok() && self.window_in_front()? {
                return Ok(());
            }
            self.guard.check()?;
            let window = window_element(self.target.id, self.pid())?;
            if flag(&window, "AXMinimized") == Some(true) {
                set(&window, "AXMinimized", false);
                std::thread::sleep(Duration::from_millis(500));
            }
            set(&window, "AXMain", true);
            unsafe { window.perform_action(&CFString::from_static_str("AXRaise")) };
            set(&application(self.pid()), "AXFrontmost", true);
            std::thread::sleep(Duration::from_millis(200));
        }
        self.guard.check()?;
        if self.is_front().is_ok() && self.window_in_front()? {
            return Ok(());
        }
        Err("macOS did not let Kuldur bring that window to the front; ask the owner to click it".into())
    }

    /// Where a place is on the screen now.
    fn point(&self, place: &Place) -> Result<(i32, i32), String> {
        let window = find_listed(self.target.id)?.rect;
        let control = match place {
            Place::Point(x, y) => {
                return if window.is_empty() { Err("that window has no size".into()) } else { Ok(window.at(*x, *y)) };
            }
            Place::Control(control) => control,
        };
        const GONE: &str = "that control is gone or has changed; look at the window again";
        let element = self.worker.element(self.target.id, control).ok_or(GONE)?;
        let names = attribute_names();
        let mut now = look_at(&element, &names).map_err(|_| GONE)?.control;
        if now.password || control.password {
            return Err("that is a password field, which only the owner may use".into());
        }
        if now.name != control.name || now.kind != control.kind {
            return Err(GONE.into());
        }
        if now.states.contains(&"disabled") {
            return Err("that control is disabled".into());
        }
        // Does nothing when it is in view already or the program does not know it.
        unsafe { element.perform_action(&CFString::from_static_str("AXScrollToVisible")) };
        std::thread::sleep(Duration::from_millis(50));
        now = look_at(&element, &names).map_err(|_| GONE)?.control;
        let shown = rules::overlap(now.rect, window);
        if shown.is_empty() {
            return Err("that control is not visible; scroll to it first".into());
        }
        Ok(shown.at(500, 500))
    }

    /// The approved program must be what lies under the pointer.
    fn clear(&self, (x, y): (i32, i32)) -> Result<(), String> {
        const COVERED: &str = "that place is covered by";
        let windows = visible()?;
        let top = windows.iter().find(|w| w.rect.contains(x, y)).ok_or("that place is not on the screen")?;
        self.belongs(top, COVERED)?;
        // The list does not know see-through parts, so also ask what a click hits.
        let mut hit: *const AXUIElement = std::ptr::null();
        let system = unsafe { AXUIElement::new_system_wide() };
        let error = unsafe { system.copy_element_at_position(x as f32, y as f32, NonNull::from(&mut hit)) };
        let hit = NonNull::new(hit.cast_mut()).filter(|_| error == AXError::Success);
        // SAFETY: a copy function hands over one reference.
        let pid = hit.map(|e| unsafe { CFRetained::from_raw(e) }).and_then(|e| pid_of(&e));
        self.process_belongs(pid.ok_or("cannot tell what is at that place, so Kuldur let go")?, COVERED)
    }

    fn mouse(&self, kind: CGEventType, button: CGMouseButton, at: (i32, i32), clicks: i64) -> Result<(), String> {
        let event = CGEvent::new_mouse_event(Some(&self.source), kind, point_of(at), button);
        if let Some(event) = &event {
            CGEvent::set_flags(Some(event), CGEventFlags(0));
            CGEvent::set_integer_value_field(Some(event), CGEventField::MouseEventClickState, clicks);
        }
        send(event)
    }

    fn move_to(&self, at: (i32, i32), dragging: bool) -> Result<(), String> {
        self.clear(at)?;
        self.ready()?;
        let kind = if dragging { CGEventType::LeftMouseDragged } else { CGEventType::MouseMoved };
        self.mouse(kind, CGMouseButton::Left, at, i64::from(dragging))?;
        std::thread::sleep(Duration::from_millis(30));
        let now = cursor();
        if (now.x - f64::from(at.0)).abs() > 2.0 || (now.y - f64::from(at.1)).abs() > 2.0 {
            return Err(TAKEN_OVER.into());
        }
        Ok(())
    }

    fn click(&self, place: &Place, how: Click) -> Result<(), String> {
        let at = self.point(place)?;
        self.move_to(at, false)?;
        let (button, down, up) = match how {
            Click::Right => (CGMouseButton::Right, CGEventType::RightMouseDown, CGEventType::RightMouseUp),
            _ => (CGMouseButton::Left, CGEventType::LeftMouseDown, CGEventType::LeftMouseUp),
        };
        for count in 1..=if how == Click::Double { 2 } else { 1 } {
            self.clear(at)?;
            self.ready()?;
            // Down and up go together, so a button never stays pressed.
            let pressed = self.mouse(down, button, at, count);
            std::thread::sleep(Duration::from_millis(10));
            pressed.and(self.mouse(up, button, at, count))?;
        }
        Ok(())
    }

    /// One key, down and up. `text` is what it types, if not what is on the key.
    fn key(&self, code: u16, held: CGEventFlags, text: &[u16]) -> Result<(), String> {
        let all = CGEventFlags::MaskCommand | CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskShift;
        let event = |down| {
            let event = CGEvent::new_keyboard_event(Some(&self.source), code, down)?;
            // Arrows and the like carry marks of their own, which stay.
            let own = CGEvent::flags(Some(&event)) & !all;
            CGEvent::set_flags(Some(&event), own | held);
            if !text.is_empty() {
                // SAFETY: pointer and length belong together.
                unsafe { CGEvent::keyboard_set_unicode_string(Some(&event), text.len() as _, text.as_ptr()) };
            }
            Some(event)
        };
        let (down, up) = (event(true), event(false));
        if up.is_none() {
            return Err("macOS did not accept the input".into());
        }
        send(down)?;
        send(up)
    }

    fn type_text(&self, text: &str) -> Result<(), String> {
        let total = text.chars().count();
        for (done, c) in text.chars().enumerate() {
            let part = |why: String| if done == 0 { why } else { format!("{why} ({done} of {total} characters were typed)") };
            self.ready_to_type(true).map_err(part)?;
            match c {
                '\n' => self.key(36, CGEventFlags(0), &[]),
                '\t' => self.key(48, CGEventFlags(0), &[]),
                c => self.key(0, CGEventFlags(0), c.encode_utf16(&mut [0; 2])),
            }
            .map_err(part)?;
            std::thread::sleep(Duration::from_millis(6));
        }
        Ok(())
    }

    /// The character a key types on the owner's keyboard layout.
    fn typed(&self, code: u16) -> Option<char> {
        let event = CGEvent::new_keyboard_event(Some(&self.source), code, true)?;
        CGEvent::set_flags(Some(&event), CGEventFlags(0));
        let (mut text, mut length) = ([0u16; 4], 0);
        // SAFETY: the length told is that of the buffer.
        unsafe { CGEvent::keyboard_get_unicode_string(Some(&event), text.len() as _, &mut length, text.as_mut_ptr()) };
        char::decode_utf16(text[..(length as usize).min(text.len())].iter().copied()).next()?.ok()
    }

    fn press(&self, combo: Combo) -> Result<(), String> {
        let code = rules::key_code(combo.key, |code| self.typed(code)).ok_or("that key is not on a Mac keyboard")?;
        let rules::Held { command, control, option, shift } = rules::held(combo);
        let held = [
            (command, CGEventFlags::MaskCommand),
            (control, CGEventFlags::MaskControl),
            (option, CGEventFlags::MaskAlternate),
            (shift, CGEventFlags::MaskShift),
        ];
        let held = held.into_iter().filter(|(on, _)| *on).fold(CGEventFlags(0), |all, (_, flag)| all | flag);
        self.ready_to_type(false)?;
        self.key(code, held, &[])
    }

    fn scroll(&self, place: Option<&Place>, steps: i32) -> Result<(), String> {
        let at = self.point(place.unwrap_or(&Place::Point(500, 500)))?;
        self.move_to(at, false)?;
        for _ in 0..steps.unsigned_abs().min(50) {
            self.clear(at)?;
            self.ready()?;
            // Three lines a step, as a mouse wheel. Positive is up here.
            let event = CGEvent::new_scroll_wheel_event2(Some(&self.source), CGScrollEventUnit::Line, 1, -3 * steps.signum(), 0, 0);
            if let Some(event) = &event {
                CGEvent::set_flags(Some(event), CGEventFlags(0));
            }
            send(event)?;
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn drag(&self, from: &Place, to: &Place) -> Result<(), String> {
        let (start, end) = (self.point(from)?, self.point(to)?);
        self.clear(end)?;
        self.move_to(start, false)?;
        self.clear(start)?;
        self.ready()?;
        self.mouse(CGEventType::LeftMouseDown, CGMouseButton::Left, start, 1)?;
        let mut last = start;
        let result = (1..=12).try_for_each(|step| {
            let along = |a: i32, b: i32| a + (b - a) * step / 12;
            let next = (along(start.0, end.0), along(start.1, end.1));
            self.move_to(next, true)?;
            last = next;
            Ok(())
        });
        // Always let go of the button, also after Stop.
        let released = self.mouse(CGEventType::LeftMouseUp, CGMouseButton::Left, last, 1);
        result.and(released)
    }

    fn run(&self, input: &Input) -> Result<(), String> {
        self.focus()?;
        match input {
            Input::Focus => Ok(()),
            Input::Click(place, how) => self.click(place, *how),
            Input::Type(place, text) => {
                if let Some(place) = place {
                    self.click(place, Click::Left)?;
                    std::thread::sleep(Duration::from_millis(100));
                }
                self.type_text(text)
            }
            Input::Press(combo) => self.press(*combo),
            Input::Scroll(place, steps) => self.scroll(place.as_ref(), *steps),
            Input::Drag(from, to) => self.drag(from, to),
        }
    }
}

// ---------------------------------------------------------------- installed programs

/// Everything named .app in the Applications folders and one folder below.
fn installed() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = vec!["/Applications".into(), "/System/Applications".into()];
    folders.extend(std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications")));
    let inside = |folder: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).collect()
    };
    let is_app = |path: &PathBuf| path.extension().is_some_and(|end| end == "app");
    let (mut apps, below): (Vec<_>, Vec<_>) = folders.iter().flat_map(|f| inside(f)).partition(is_app);
    apps.extend(below.iter().filter(|p| p.is_dir()).flat_map(|f| inside(f)).filter(is_app));
    apps
}

fn find(name: &str) -> Result<App, String> {
    let files = NSFileManager::defaultManager();
    let wanted = name.trim().to_lowercase();
    // `target` is the bundle's folder until the one meant is known.
    let apps: Vec<App> = installed()
        .into_iter()
        .filter_map(|path| {
            let own = path.file_stem()?.to_str()?.to_string();
            let path = path.to_str()?.to_string();
            // The name in the owner's language, unless the other one was given.
            let shown = files.displayNameAtPath(&NSString::from_str(&path)).to_string();
            let shown = shown.strip_suffix(".app").unwrap_or(&shown).to_string();
            let name = if own.to_lowercase() == wanted || shown.is_empty() { own } else { shown };
            Some(App { name, id: String::new(), target: path })
        })
        .collect();
    let app = pick(apps, name)?;
    const UNCLEAR: &str = "that program does not say what it is, so Kuldur will not open it";
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(&app.target)).ok_or(UNCLEAR)?;
    let id = bundle.bundleIdentifier().ok_or(UNCLEAR)?.to_string();
    let target = bundle.executablePath().ok_or(UNCLEAR)?.to_string().to_lowercase();
    Ok(App { name: app.name, id, target })
}

impl Screen for Native {
    fn windows(&self) -> Result<Vec<Window>, String> {
        on_worker(|_| open_windows())
    }

    fn all_windows(&self) -> Result<Vec<Window>, String> {
        on_worker(|_| visible())
    }

    fn read(&self, window: isize) -> Result<Page, String> {
        on_worker(move |worker| worker.read(window))
    }

    fn capture(&self, area: Area) -> Result<Frame, String> {
        on_worker(move |_| match area {
            Area::Window(id) => picture_window(id),
            Area::Monitor(number) => picture_monitor(number),
        })
    }

    fn find_app(&self, name: &str) -> Result<App, String> {
        let name = name.to_string();
        on_worker(move |_| find(&name))
    }

    fn open(&self, app: &App, guard: &Guard) -> Result<(), String> {
        allowed()?;
        guard.check()?;
        let done = std::process::Command::new("/usr/bin/open").args(["-b", &app.id]).output().map_err(|e| e.to_string())?;
        if done.status.success() { Ok(()) } else { Err(format!("macOS could not open {}", app.name)) }
    }

    fn act(&self, window: &Window, input: &Input, guard: &Arc<Guard>) -> Result<(), String> {
        let (window, input, guard) = (window.clone(), input.clone(), guard.clone());
        on_worker(move |worker| Hands { worker, target: &window, guard: &guard, source: source()? }.run(&input))
    }

    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        allowed()?;
        watch()
    }
}
