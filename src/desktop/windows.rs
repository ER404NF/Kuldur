//! Windows: UI Automation to read programs, SendInput to use them, GDI to
//! picture them. Everything runs on one worker thread that sees real pixels on
//! every monitor, whatever the scaling.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, PROPERTYKEY, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
                DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
                ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull},
        Storage::{
            FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
            Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize, SAFEARRAY,
            },
            LibraryLoader::GetModuleHandleW,
            Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData},
            SystemInformation::GetTickCount,
            Threading::{
                AttachThreadInput, GetCurrentThread, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetThreadPriority,
                THREAD_PRIORITY_HIGHEST,
            },
        },
        UI::{
            Accessibility::*,
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::*,
            Shell::{
                BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
                SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, BSTR, GUID, HSTRING, Interface, PCWSTR, PWSTR, w},
};

use super::{Access, App, Area, Click, Combo, Control, Frame, Guard, Input, Owner, Page, Place, Rect, Screen, Window, access};

/// Marks Kuldur's own input, so everything else counts as the owner's.
const TAG: usize = 0x4B55_4C44;
/// When Kuldur last sent input, in system ticks.
static LAST_OURS: AtomicU32 = AtomicU32::new(0);

const READ_TIME: Duration = Duration::from_secs(4);
const MAX_CONTROLS: usize = 600;
const MAX_VISITS: usize = 5000;
const VALUE_CHARS: usize = 200;
const DOCUMENT_CHARS: usize = 3000;

pub struct Native;

// ---------------------------------------------------------------- worker

struct Worker {
    automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    everything: IUIAutomationCondition,
    /// Controls read last, per window, to act on them later.
    elements: HashMap<isize, HashMap<Vec<i32>, IUIAutomationElement>>,
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

fn text_error(error: windows::core::Error) -> String {
    format!("Windows refused: {}", error.message())
}

impl Worker {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            // A program that hangs must not hang Kuldur.
            if let Ok(limits) = automation.cast::<IUIAutomation2>() {
                limits.SetConnectionTimeout(2000)?;
                limits.SetTransactionTimeout(3000)?;
            }
            let cache = automation.CreateCacheRequest()?;
            for property in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsPasswordPropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_ValueValuePropertyId,
                UIA_ToggleToggleStatePropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
                UIA_ExpandCollapseExpandCollapseStatePropertyId,
                UIA_RangeValueValuePropertyId,
            ] {
                cache.AddProperty(property)?;
            }
            let everything = automation.ControlViewCondition()?;
            Ok(Self { automation, cache, everything, elements: HashMap::new() })
        }
    }
}

/// Run something on the worker thread and wait for it.
fn on_worker<T: Send + 'static>(work: impl FnOnce(&mut Worker) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    static WORKER: LazyLock<Mutex<Option<mpsc::Sender<Job>>>> = LazyLock::new(|| Mutex::new(None));
    let (reply, answer) = mpsc::channel();
    let mut job: Job = Box::new(move |worker| {
        let _ = reply.send(work(worker));
    });
    {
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
                    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
                    let Ok(mut worker) = Worker::new() else { return };
                    while let Ok(job) = jobs.recv() {
                        job(&mut worker);
                    }
                })
                .map_err(|e| e.to_string())?;
            *slot = Some(sender);
        }
    }
    Err("the desktop worker could not start".into())
}

/// The shell wants its own kind of thread.
fn on_shell_thread<T: Send + 'static>(work: impl FnOnce() -> windows::core::Result<T> + Send + 'static) -> Result<T, String> {
    std::thread::spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = work();
        CoUninitialize();
        result
    })
    .join()
    .map_err(|_| "the Windows shell failed".to_string())?
    .map_err(text_error)
}

// ---------------------------------------------------------------- windows

fn hwnd(id: isize) -> HWND {
    HWND(id as *mut c_void)
}

fn handle_id(window: HWND) -> isize {
    window.0 as isize
}

fn wide_text(read: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut buffer = [0u16; 512];
    let count = read(&mut buffer).max(0) as usize;
    String::from_utf16_lossy(&buffer[..count.min(buffer.len())])
}

fn class_of(window: HWND) -> String {
    wide_text(|b| unsafe { GetClassNameW(window, b) })
}

fn rect_of(rect: RECT) -> Rect {
    Rect { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom }
}

fn window_rect(window: HWND) -> Rect {
    let mut rect = RECT::default();
    let _ = unsafe { GetWindowRect(window, &mut rect) };
    rect_of(rect)
}

fn pid_of(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The program's path in lower case and whether it runs with administrator
/// rights. `None` when Windows does not say, which counts as off limits.
fn program_of(pid: u32) -> Option<(String, bool)> {
    unsafe {
        let process = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length).ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]).to_lowercase();
        let mut token = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_QUERY, &mut token).ok()?;
        let token = Handle(token);
        let mut kind = TOKEN_ELEVATION_TYPE::default();
        let mut size = 0;
        GetTokenInformation(
            token.0,
            TokenElevationType,
            Some((&raw mut kind).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut size,
        )
        .ok()?;
        Some((path, kind == TokenElevationTypeFull))
    }
}

/// The program's description and original file name, from its version details.
fn version_names(path: &str) -> (String, String) {
    static KNOWN: LazyLock<Mutex<HashMap<String, (String, String)>>> = LazyLock::new(Default::default);
    if let Ok(known) = KNOWN.lock()
        && let Some(names) = known.get(path)
    {
        return names.clone();
    }
    let read = || unsafe {
        let file = HSTRING::from(path);
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |what: &str| {
            let (mut at, mut length) = (std::ptr::null_mut(), 0u32);
            VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(what), &mut at, &mut length)
                .as_bool()
                .then_some((at.cast::<u16>(), length as usize))
                .filter(|(at, length)| !at.is_null() && *length > 0)
        };
        let (languages, bytes) = query("\\VarFileInfo\\Translation")?;
        if bytes < 4 {
            return None;
        }
        let (language, page) = (*languages, *languages.add(1));
        let text = |name: &str| {
            query(&format!("\\StringFileInfo\\{language:04x}{page:04x}\\{name}")).map_or(String::new(), |(at, length)| {
                String::from_utf16_lossy(std::slice::from_raw_parts(at, length)).trim_end_matches('\0').trim().to_string()
            })
        };
        Some((text("FileDescription"), text("OriginalFilename")))
    };
    let names = read().unwrap_or_default();
    if let Ok(mut known) = KNOWN.lock() {
        known.insert(path.to_string(), names.clone());
    }
    names
}

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
    BOOL(1)
}

/// Store apps draw inside a frame that belongs to Windows; the program is the
/// one that owns the window inside it.
fn owning_pid(window: HWND, class: &str) -> Option<u32> {
    let pid = pid_of(window);
    if class != "ApplicationFrameWindow" {
        return Some(pid);
    }
    let mut children: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumChildWindows(Some(window), Some(collect), LPARAM(&raw mut children as isize)) };
    children.into_iter().map(pid_of).find(|child| *child != pid && *child != 0)
}

fn describe(window: HWND) -> Window {
    let class = class_of(window);
    let owner = owning_pid(window, &class);
    let (path, elevated) = owner.and_then(program_of).unwrap_or_default();
    let (name, original) = if path.is_empty() { Default::default() } else { version_names(&path) };
    Window {
        id: handle_id(window),
        pid: owner.unwrap_or_default(),
        path,
        name,
        original,
        class,
        title: wide_text(|b| unsafe { GetWindowTextW(window, b) }),
        rect: window_rect(window),
        minimized: unsafe { IsIconic(window) }.as_bool(),
        front: unsafe { GetForegroundWindow() } == window,
        elevated,
    }
}

fn shown(window: HWND) -> bool {
    if !unsafe { IsWindowVisible(window) }.as_bool() {
        return false;
    }
    let mut cloaked = 0u32;
    let _ = unsafe { DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4) };
    cloaked == 0
}

fn top_windows() -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut all as isize)) };
    all.retain(|w| shown(*w));
    all
}

fn root_owner(window: HWND) -> HWND {
    unsafe { GetAncestor(window, GA_ROOTOWNER) }
}

/// Whether `other` is `window` itself or a dialog or menu of it.
fn part_of(window: HWND, other: HWND) -> bool {
    other == window || root_owner(other) == window || (pid_of(other) == pid_of(window) && class_of(other) == "#32768")
}

// ---------------------------------------------------------------- reading

fn kind_of(id: UIA_CONTROLTYPE_ID) -> &'static str {
    #[allow(non_upper_case_globals)]
    match id {
        UIA_ButtonControlTypeId => "button",
        UIA_SplitButtonControlTypeId => "button with menu",
        UIA_EditControlTypeId => "text field",
        UIA_DocumentControlTypeId => "document",
        UIA_CheckBoxControlTypeId => "checkbox",
        UIA_RadioButtonControlTypeId => "option",
        UIA_ComboBoxControlTypeId => "dropdown",
        UIA_ListItemControlTypeId => "list item",
        UIA_DataItemControlTypeId => "row",
        UIA_TreeItemControlTypeId => "tree item",
        UIA_MenuItemControlTypeId => "menu item",
        UIA_TabItemControlTypeId => "tab",
        UIA_HyperlinkControlTypeId => "link",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "number field",
        UIA_HeaderItemControlTypeId => "column header",
        UIA_ProgressBarControlTypeId => "progress",
        UIA_ImageControlTypeId => "picture",
        UIA_TextControlTypeId => "text",
        UIA_StatusBarControlTypeId => "status bar",
        UIA_WindowControlTypeId => "dialog",
        UIA_CustomControlTypeId => "item",
        _ => "",
    }
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(limit) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text,
    }
}

fn runtime_id(element: &IUIAutomationElement) -> Vec<i32> {
    unsafe {
        let Ok(array) = element.GetRuntimeId() else { return Vec::new() };
        if array.is_null() {
            return Vec::new();
        }
        let array: *const SAFEARRAY = array;
        let mut data = std::ptr::null_mut();
        let mut id = Vec::new();
        if let Ok(last) = SafeArrayGetUBound(array, 1)
            && last >= 0
            && SafeArrayAccessData(array, &mut data).is_ok()
        {
            id = std::slice::from_raw_parts(data.cast::<i32>(), last as usize + 1).to_vec();
            let _ = SafeArrayUnaccessData(array);
        }
        let _ = SafeArrayDestroy(array);
        id
    }
}

fn number_property(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<i32> {
    let value = unsafe { element.GetCachedPropertyValueEx(property, true) }.ok()?;
    i32::try_from(&value).ok().or_else(|| bool::try_from(&value).ok().map(i32::from))
}

fn control_of(element: &IUIAutomationElement) -> Control {
    unsafe {
        let kind = element.CachedControlType().map(kind_of).unwrap_or("");
        // Not knowing counts as a password field.
        let password = element.CachedIsPassword().map_or(true, |p| p.as_bool());
        let name = element.CachedName().unwrap_or_default().to_string();
        let limit = if kind == "document" { DOCUMENT_CHARS } else { VALUE_CHARS };
        let mut value = String::new();
        if !password {
            value = element
                .GetCachedPropertyValueEx(UIA_ValueValuePropertyId, true)
                .ok()
                .and_then(|v| BSTR::try_from(&v).ok())
                .map(|v| clip(&v.to_string(), limit))
                .unwrap_or_default();
            if value.is_empty()
                && matches!(kind, "document" | "text field")
                && let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                && let Ok(range) = pattern.DocumentRange()
                && let Ok(text) = range.GetText(limit as i32)
            {
                value = clip(&text.to_string(), limit);
            }
            if value.is_empty()
                && matches!(kind, "slider" | "progress" | "number field")
                && let Ok(v) = element.GetCachedPropertyValueEx(UIA_RangeValueValuePropertyId, true)
                && let Ok(v) = f64::try_from(&v)
            {
                value = v.to_string();
            }
        }
        let mut states = Vec::new();
        if element.CachedIsEnabled().is_ok_and(|e| !e.as_bool()) {
            states.push("disabled");
        }
        match number_property(element, UIA_ToggleToggleStatePropertyId) {
            Some(1) => states.push("on"),
            Some(0) => states.push("off"),
            Some(_) => states.push("partly on"),
            None => {}
        }
        if number_property(element, UIA_SelectionItemIsSelectedPropertyId).is_some_and(|v| v != 0) {
            states.push("selected");
        }
        match number_property(element, UIA_ExpandCollapseExpandCollapseStatePropertyId) {
            Some(0) => states.push("closed"),
            Some(1 | 2) => states.push("open"),
            _ => {}
        }
        if element.CachedHasKeyboardFocus().is_ok_and(|f| f.as_bool()) {
            states.push("focused");
        }
        Control {
            id: runtime_id(element),
            kind,
            name: clip(&name, 120),
            value,
            states,
            password,
            rect: element.CachedBoundingRectangle().map(rect_of).unwrap_or_default(),
        }
    }
}

struct Reader<'a> {
    worker: &'a Worker,
    until: Instant,
    visits: usize,
    page: Page,
    elements: HashMap<Vec<i32>, IUIAutomationElement>,
    problem: Option<String>,
}

impl Reader<'_> {
    fn walk(&mut self, element: &IUIAutomationElement, above: &str, depth: usize) {
        if self.visits >= MAX_VISITS || self.page.controls.len() >= MAX_CONTROLS || Instant::now() > self.until {
            self.page.cut = true;
            return;
        }
        self.visits += 1;
        let mut control = control_of(element);
        let away = unsafe { element.CachedIsOffscreen() }.is_ok_and(|o| o.as_bool()) || control.rect.is_empty();
        // Rows scrolled out of view: say there is more instead of listing them all.
        if away && matches!(control.kind, "list item" | "row" | "tree item") {
            self.page.cut = true;
            return;
        }
        let plain = matches!(control.kind, "text" | "picture" | "status bar" | "dialog" | "item" | "progress");
        let useful = match control.kind {
            "" => control.password,
            _ if plain => !control.name.is_empty() || !control.value.is_empty(),
            _ => true,
        };
        // A button and the label inside it are one thing to a reader.
        let repeats = matches!(control.kind, "text" | "picture" | "item") && control.name == above;
        let name = if control.name.is_empty() { above.to_string() } else { control.name.clone() };
        if useful && !repeats && !away && depth > 0 {
            if control.id.is_empty() {
                control.id = vec![-1, self.page.controls.len() as i32];
            }
            self.elements.insert(control.id.clone(), element.clone());
            self.page.controls.push(control);
        }
        if depth > 60 {
            return;
        }
        unsafe {
            let children = match element.FindAllBuildCache(TreeScope_Children, &self.worker.everything, &self.worker.cache) {
                Ok(children) => children,
                Err(error) => {
                    self.problem.get_or_insert_with(|| text_error(error));
                    return;
                }
            };
            for at in 0..children.Length().unwrap_or(0) {
                if let Ok(child) = children.GetElement(at) {
                    self.walk(&child, &name, depth + 1);
                }
                if self.page.cut && Instant::now() > self.until {
                    return;
                }
            }
        }
    }
}

impl Worker {
    fn read(&mut self, window: isize) -> Result<Page, String> {
        let target = hwnd(window);
        if !unsafe { IsWindow(Some(target)) }.as_bool() {
            return Err("that window is closed".into());
        }
        if unsafe { IsHungAppWindow(target) }.as_bool() {
            return Err("that program is not responding".into());
        }
        // Menus and dialogs are windows of their own; the newest is in front.
        let mut roots: Vec<HWND> = top_windows().into_iter().filter(|w| *w != target && part_of(target, *w)).collect();
        roots.push(target);
        let mut reader = Reader {
            worker: self,
            until: Instant::now() + READ_TIME,
            visits: 0,
            page: Page::default(),
            elements: HashMap::new(),
            problem: None,
        };
        for root in roots {
            match unsafe { reader.worker.automation.ElementFromHandleBuildCache(root, &reader.worker.cache) } {
                Ok(element) => reader.walk(&element, "", 0),
                Err(error) => reader.problem = Some(text_error(error)),
            }
        }
        let Reader { page, elements, problem, .. } = reader;
        if page.controls.is_empty()
            && let Some(problem) = problem
        {
            return Err(problem);
        }
        // Element references of closed windows are of no more use.
        self.elements.retain(|id, _| unsafe { IsWindow(Some(hwnd(*id))) }.as_bool());
        self.elements.insert(window, elements);
        Ok(page)
    }
}

impl Worker {
    fn passwords(&self, window: isize) -> Result<Vec<Rect>, String> {
        unsafe {
            if IsHungAppWindow(hwnd(window)).as_bool() {
                return Err("that program is not responding".into());
            }
            let condition = self.automation.CreatePropertyCondition(UIA_IsPasswordPropertyId, &true.into()).map_err(text_error)?;
            let mut places = Vec::new();
            for root in top_windows().into_iter().filter(|w| part_of(hwnd(window), *w)) {
                let element = self.automation.ElementFromHandle(root).map_err(text_error)?;
                let fields = element.FindAllBuildCache(TreeScope_Subtree, &condition, &self.cache).map_err(text_error)?;
                for at in 0..fields.Length().map_err(text_error)? {
                    places.push(rect_of(fields.GetElement(at).and_then(|f| f.CachedBoundingRectangle()).map_err(text_error)?));
                }
            }
            Ok(places)
        }
    }
}

// ---------------------------------------------------------------- capturing

struct Canvas {
    dc: HDC,
    bitmap: HGDIOBJ,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 100_000_000 {
            return Err("there is nothing to picture".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => {
                    let old = SelectObject(dc, bitmap.into());
                    Ok(Self { dc, bitmap: bitmap.into(), old, bits: bits.cast(), width, height })
                }
                Err(error) => {
                    let _ = DeleteDC(dc);
                    Err(text_error(error))
                }
            }
        }
    }

    fn frame(&self, rect: Rect) -> Frame {
        let bytes = unsafe { std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize) };
        let rgb = bytes.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
        Frame { rect, width: self.width as u32, height: self.height as u32, rgb }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn picture_window(window: HWND) -> Result<Frame, String> {
    if !unsafe { IsWindow(Some(window)) }.as_bool() {
        return Err("that window is closed".into());
    }
    if unsafe { IsIconic(window) }.as_bool() {
        return Err("that window is minimized; use action focus first".into());
    }
    if unsafe { IsHungAppWindow(window) }.as_bool() {
        return Err("that program is not responding".into());
    }
    // Measure and draw in the window's own scale, or old programs come out cropped.
    let before = unsafe { SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window)) };
    let result = (|| {
        let rect = window_rect(window);
        let canvas = Canvas::new(rect.width(), rect.height())?;
        // 2 = also draw what the graphics card composes.
        if !unsafe { PrintWindow(window, canvas.dc, PRINT_WINDOW_FLAGS(2)) }.as_bool() {
            return Err("that window cannot be pictured".to_string());
        }
        Ok(canvas.frame(rect))
    })();
    unsafe { SetThreadDpiAwarenessContext(before) };
    let mut frame = result?;
    // Report the real place on the desktop.
    frame.rect = window_rect(window);
    Ok(frame)
}

/// All monitors, the main one first.
fn monitors() -> Vec<Rect> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(monitor) };
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut handles as isize)) };
    let mut all: Vec<(bool, Rect)> = handles
        .into_iter()
        .filter_map(|monitor| {
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            unsafe { GetMonitorInfoW(monitor, &mut info) }
                .as_bool()
                .then(|| (info.dwFlags & MONITORINFOF_PRIMARY != 0, rect_of(info.rcMonitor)))
        })
        .collect();
    all.sort_by_key(|(main, _)| !main);
    all.into_iter().map(|(_, rect)| rect).collect()
}

fn picture_monitor(number: usize) -> Result<Frame, String> {
    let rect = *monitors().get(number).ok_or("there is no such monitor")?;
    let canvas = Canvas::new(rect.width(), rect.height())?;
    unsafe {
        let screen = GetDC(None);
        let copied = BitBlt(canvas.dc, 0, 0, rect.width(), rect.height(), Some(screen), rect.left, rect.top, SRCCOPY);
        ReleaseDC(None, screen);
        copied.map_err(text_error)?;
    }
    Ok(canvas.frame(rect))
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

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && unsafe { (*(data.0 as *const KBDLLHOOKSTRUCT)).dwExtraInfo } != TAG {
        owner_touched();
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

unsafe extern "system" fn on_mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code >= 0 && unsafe { (*(data.0 as *const MSLLHOOKSTRUCT)).dwExtraInfo } != TAG {
        owner_touched();
    }
    unsafe { CallNextHookEx(None, code, message, data) }
}

/// Which keys were pressed is never looked at, only that something was.
fn watch() -> Result<Arc<Owner>, String> {
    let owner = Arc::new(Owner::default());
    let watched = Arc::downgrade(&owner);
    let (ready, started) = mpsc::channel();
    std::thread::Builder::new()
        .name("desktop-owner".into())
        .spawn(move || unsafe {
            // Input waits for this thread, so it must answer quickly.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            WATCHED.with(|w| *w.borrow_mut() = watched);
            let module = GetModuleHandleW(None).ok().map(Into::into);
            let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0);
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), module, 0);
            if keys.is_ok() && mouse.is_ok() {
                let mut message = MSG::default();
                // Makes the message queue exist before anyone posts to it.
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                let timer = SetTimer(None, 0, 50, None);
                let _ = ready.send(Ok(GetCurrentThreadId()));
                let mut last = last_input();
                while GetMessageW(&mut message, None, 0, 0).as_bool() {
                    // Windows drops hooks that answer late without telling anyone.
                    // Its own record of the last input still shows the owner.
                    let now = last_input();
                    if now != last && (now.wrapping_sub(LAST_OURS.load(Ordering::SeqCst)) as i32) > 100 {
                        owner_touched();
                    }
                    last = now;
                }
                let _ = KillTimer(None, timer);
            } else {
                let _ = ready.send(Err("Windows does not let Kuldur notice when you use the mouse, so it will not use the desktop"));
            }
            for hook in [keys, mouse].into_iter().flatten() {
                let _ = UnhookWindowsHookEx(hook);
            }
        })
        .map_err(|e| e.to_string())?;
    let thread = started.recv().map_err(|_| "could not watch for the owner")??;
    owner.on_end(move || {
        let _ = unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    });
    Ok(owner)
}

fn last_input() -> u32 {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let _ = unsafe { GetLastInputInfo(&mut info) };
    info.dwTime
}

// ---------------------------------------------------------------- acting

fn send(inputs: &[INPUT]) -> Result<(), String> {
    let now = || LAST_OURS.store(unsafe { GetTickCount() }, Ordering::SeqCst);
    now();
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    now();
    if sent as usize == inputs.len() { Ok(()) } else { Err("Windows did not accept the input".into()) }
}

fn key(code: u16, unicode: u16, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if unicode != 0 {
        flags |= KEYEVENTF_UNICODE;
    }
    // Arrows, Home, End and so on, not their number pad twins.
    if (0x21..=0x2E).contains(&code) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    let scan = if unicode != 0 { unicode } else { unsafe { MapVirtualKeyW(u32::from(code), MAPVK_VK_TO_VSC) as u16 } };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(code), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: TAG } },
    }
}

fn mouse(x: i32, y: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: x, dy: y, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: TAG } },
    }
}

/// Down or up of the left or right button, also when the owner swapped them.
fn button(right: bool, up: bool) -> INPUT {
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let flags = match (right != swapped, up) {
        (false, false) => MOUSEEVENTF_LEFTDOWN,
        (false, true) => MOUSEEVENTF_LEFTUP,
        (true, false) => MOUSEEVENTF_RIGHTDOWN,
        (true, true) => MOUSEEVENTF_RIGHTUP,
    };
    mouse(0, 0, 0, flags)
}

/// The window part that has the keyboard, in whichever program is in front.
fn focused_field() -> isize {
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetGUIThreadInfo(0, &mut info) };
    handle_id(info.hwndFocus)
}

fn cursor() -> (i32, i32) {
    let mut point = POINT::default();
    let _ = unsafe { GetCursorPos(&mut point) };
    (point.x, point.y)
}

struct Hands<'a> {
    worker: &'a Worker,
    target: &'a Window,
    guard: &'a Guard,
    programs: HashMap<isize, Window>,
}

impl Hands<'_> {
    fn program(&mut self, window: HWND) -> Window {
        self.programs.entry(handle_id(window)).or_insert_with(|| describe(window)).clone()
    }

    /// The approved program, or why not.
    fn belongs(&mut self, window: HWND, what: &str) -> Result<(), String> {
        let found = self.program(window);
        if let Access::Read(why) | Access::Refused(why) = access(&found) {
            return Err(format!("{what} {}: {why}", found.label()));
        }
        if found.key() != self.target.key() {
            return Err(format!("{what} another program, {}, so Kuldur let go", found.label()));
        }
        Ok(())
    }

    /// Runs right before every single input.
    fn ready(&mut self) -> Result<(), String> {
        self.guard.check()?;
        // A key the owner holds down would turn typed letters into shortcuts.
        for held in [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN] {
            if unsafe { GetAsyncKeyState(i32::from(held.0)) } < 0 {
                return Err(super::TAKEN_OVER.into());
            }
        }
        let front = unsafe { GetForegroundWindow() };
        if front.is_invalid() {
            return Err("no window is in front, or Windows is asking the owner something; Kuldur let go".into());
        }
        self.belongs(front, "in front is")
    }

    /// Like `ready`, for keys: also never into a password field.
    fn ready_to_type(&mut self) -> Result<(), String> {
        self.ready()?;
        let password = unsafe { self.worker.automation.GetFocusedElement().and_then(|e| e.CurrentIsPassword()) };
        match password {
            Ok(password) if password.as_bool() => Err("the cursor is in a password field, which only the owner may fill in".into()),
            Ok(_) => Ok(()),
            Err(_) => Err("cannot tell where the typing would go; click the field first".into()),
        }
    }

    fn focus(&mut self) -> Result<(), String> {
        let target = hwnd(self.target.id);
        self.guard.check()?;
        if !unsafe { IsWindow(Some(target)) }.as_bool() {
            return Err("that window is closed".into());
        }
        if unsafe { IsHungAppWindow(target) }.as_bool() {
            return Err("that program is not responding".into());
        }
        self.belongs(target, "that is")?;
        unsafe {
            if IsIconic(target).as_bool() {
                let _ = ShowWindow(target, SW_RESTORE);
                std::thread::sleep(Duration::from_millis(300));
            }
            for attempt in 0..3 {
                let front = GetForegroundWindow();
                if !front.is_invalid() && part_of(target, front) {
                    return self.belongs(front, "in front is");
                }
                if attempt == 0 {
                    let _ = SetForegroundWindow(target);
                } else {
                    // Windows only lets the program in front hand over the front place.
                    let ours = GetCurrentThreadId();
                    let theirs = GetWindowThreadProcessId(front, None);
                    let joined = theirs != 0 && !IsHungAppWindow(front).as_bool() && AttachThreadInput(ours, theirs, true).as_bool();
                    let _ = BringWindowToTop(target);
                    let _ = SetForegroundWindow(target);
                    if joined {
                        let _ = AttachThreadInput(ours, theirs, false);
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
                self.guard.check()?;
            }
            let front = GetForegroundWindow();
            if !front.is_invalid() && part_of(target, front) { Ok(()) } else { Err("Windows did not let Kuldur bring that window to the front; ask the owner to click it".into()) }
        }
    }

    /// Where a place is on the screen now.
    fn point(&mut self, place: &Place) -> Result<(i32, i32), String> {
        let control = match place {
            Place::Point(x, y) => {
                let rect = window_rect(hwnd(self.target.id));
                return if rect.is_empty() { Err("that window has no size".into()) } else { Ok(rect.at(*x, *y)) };
            }
            Place::Control(control) => control,
        };
        const GONE: &str = "that control is gone or has changed; look at the window again";
        let worker = self.worker;
        let element = worker.elements.get(&self.target.id).and_then(|e| e.get(&control.id)).ok_or(GONE)?;
        unsafe {
            let fresh = element.BuildUpdatedCache(&worker.cache).map_err(|_| GONE)?;
            let now = control_of(&fresh);
            if now.password || control.password {
                return Err("that is a password field, which only the owner may use".into());
            }
            if now.name != control.name || now.kind != control.kind {
                return Err(GONE.into());
            }
            if now.states.contains(&"disabled") {
                return Err("that control is disabled".into());
            }
            let mut rect = now.rect;
            if (fresh.CachedIsOffscreen().is_ok_and(|o| o.as_bool()) || rect.is_empty())
                && let Ok(scroll) = element.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
            {
                let _ = scroll.ScrollIntoView();
                std::thread::sleep(Duration::from_millis(150));
                rect = element.CurrentBoundingRectangle().map(rect_of).unwrap_or_default();
            }
            if rect.is_empty() {
                return Err("that control is not visible; scroll to it first".into());
            }
            let mut spot = POINT::default();
            if element.GetClickablePoint(&mut spot).is_ok_and(|ok| ok.as_bool()) && rect.contains(spot.x, spot.y) {
                return Ok((spot.x, spot.y));
            }
            Ok(rect.at(500, 500))
        }
    }

    /// The approved program must be what lies under the pointer.
    fn clear(&mut self, (x, y): (i32, i32)) -> Result<(), String> {
        let under = unsafe { WindowFromPoint(POINT { x, y }) };
        if under.is_invalid() {
            return Err("that place is not on the screen".into());
        }
        self.belongs(unsafe { GetAncestor(under, GA_ROOT) }, "that place is covered by")
    }

    fn move_to(&mut self, (x, y): (i32, i32)) -> Result<(), String> {
        self.ready()?;
        self.clear((x, y))?;
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        };
        // The middle of the pixel on the 0-65535 scale Windows wants.
        let scale = |at: i32, size: i32| ((i64::from(at) * 65536 + 32768) / i64::from(size)) as i32;
        send(&[mouse(scale(x - left, width), scale(y - top, height), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])?;
        std::thread::sleep(Duration::from_millis(20));
        let (now_x, now_y) = cursor();
        if (now_x - x).abs() > 2 || (now_y - y).abs() > 2 {
            return Err(super::TAKEN_OVER.into());
        }
        Ok(())
    }

    fn click(&mut self, place: &Place, how: Click) -> Result<(), String> {
        let point = self.point(place)?;
        self.move_to(point)?;
        let right = how == Click::Right;
        for _ in 0..if how == Click::Double { 2 } else { 1 } {
            self.ready()?;
            self.clear(point)?;
            // Down and up go together, so a button never stays pressed.
            send(&[button(right, false), button(right, true)])?;
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        let total = text.chars().count();
        // Asking the program about its field is slow, so between characters only
        // ask again when the cursor may have moved. The window is checked always.
        let mut field = None;
        for (done, c) in text.chars().enumerate() {
            let part = |why: String| if done == 0 { why } else { format!("{why} ({done} of {total} characters were typed)") };
            let now = focused_field();
            if field != Some(now) || done % 16 == 0 {
                self.ready_to_type().map_err(part)?;
            } else {
                self.ready().map_err(part)?;
            }
            // Enter and Tab can move on to another field.
            field = (!matches!(c, '\n' | '\t')).then_some(now);
            let inputs: Vec<INPUT> = match c {
                '\n' => vec![key(VK_RETURN.0, 0, false), key(VK_RETURN.0, 0, true)],
                '\t' => vec![key(VK_TAB.0, 0, false), key(VK_TAB.0, 0, true)],
                c => c.encode_utf16(&mut [0; 2]).iter().flat_map(|u| [key(0, *u, false), key(0, *u, true)]).collect(),
            };
            send(&inputs).map_err(part)?;
            std::thread::sleep(Duration::from_millis(4));
        }
        Ok(())
    }

    fn press(&mut self, combo: Combo) -> Result<(), String> {
        self.ready_to_type()?;
        let held: Vec<u16> = [(combo.ctrl, VK_CONTROL), (combo.alt, VK_MENU), (combo.shift, VK_SHIFT)]
            .into_iter()
            .filter_map(|(on, code)| on.then_some(code.0))
            .collect();
        let mut inputs: Vec<INPUT> = held.iter().map(|k| key(*k, 0, false)).collect();
        inputs.extend([key(combo.key, 0, false), key(combo.key, 0, true)]);
        inputs.extend(held.iter().rev().map(|k| key(*k, 0, true)));
        send(&inputs)
    }

    fn drag(&mut self, from: &Place, to: &Place) -> Result<(), String> {
        let (start, end) = (self.point(from)?, self.point(to)?);
        self.clear(end)?;
        self.move_to(start)?;
        self.ready()?;
        self.clear(start)?;
        send(&[button(false, false)])?;
        let result = (1..=12).try_for_each(|step| {
            let along = |a: i32, b: i32| a + (b - a) * step / 12;
            self.move_to((along(start.0, end.0), along(start.1, end.1)))
        });
        // Always let go of the button, also after Stop.
        let released = send(&[button(false, true)]);
        result.and(released)
    }

    fn run(&mut self, input: &Input) -> Result<(), String> {
        self.focus()?;
        match input {
            Input::Focus => Ok(()),
            Input::Click(place, how) => self.click(place, *how),
            Input::Type(place, text) => {
                if let Some(place) = place {
                    self.click(place, Click::Left)?;
                    std::thread::sleep(Duration::from_millis(80));
                }
                self.type_text(text)
            }
            Input::Press(combo) => self.press(*combo),
            Input::Scroll(place, steps) => {
                let point = self.point(place.as_ref().unwrap_or(&Place::Point(500, 500)))?;
                self.move_to(point)?;
                for _ in 0..steps.unsigned_abs().min(50) {
                    self.ready()?;
                    self.clear(point)?;
                    send(&[mouse(0, 0, -120 * steps.signum(), MOUSEEVENTF_WHEEL)])?;
                    std::thread::sleep(Duration::from_millis(15));
                }
                Ok(())
            }
            Input::Drag(from, to) => self.drag(from, to),
        }
    }
}

// ---------------------------------------------------------------- Start menu

const LINK_TARGET: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

fn take(text: windows::core::Result<PWSTR>) -> String {
    let Ok(text) = text else { return String::new() };
    unsafe {
        let out = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        out
    }
}

fn apps() -> windows::core::Result<Vec<App>> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut apps = Vec::new();
        loop {
            let mut next = [None];
            let mut got = 0;
            if items.Next(&mut next, Some(&mut got)).is_err() || got == 0 {
                return Ok(apps);
            }
            let [Some(item)] = next else { return Ok(apps) };
            let name = |how: SIGDN| take(item.GetDisplayName(how));
            apps.push(App {
                name: name(SIGDN_NORMALDISPLAY),
                id: name(SIGDN_PARENTRELATIVEPARSING),
                target: item.cast::<IShellItem2>().map_or(String::new(), |i| take(i.GetString(&LINK_TARGET))).to_lowercase(),
            });
        }
    }
}

/// The entry meant by `name`: the exact name, else the only one that contains it.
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
        [] => Err(format!("there is no program called \"{name}\" in the Start menu")),
        many => Err(format!("which one: {}?", many.iter().take(8).map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

impl Screen for Native {
    fn windows(&self) -> Result<Vec<Window>, String> {
        on_worker(|_| {
            Ok(top_windows()
                .into_iter()
                .filter(|w| unsafe { GetWindowTextLengthW(*w) } > 0 || class_of(*w) == "#32770")
                .map(describe)
                .filter(|w| w.minimized || !w.rect.is_empty())
                .collect())
        })
    }

    fn all_windows(&self) -> Result<Vec<Window>, String> {
        on_worker(|_| Ok(top_windows().into_iter().filter(|w| !window_rect(*w).is_empty()).map(describe).collect()))
    }

    fn read(&self, window: isize) -> Result<Page, String> {
        on_worker(move |worker| worker.read(window))
    }

    fn capture(&self, area: Area) -> Result<Frame, String> {
        on_worker(move |_| match area {
            Area::Window(id) => picture_window(hwnd(id)),
            Area::Monitor(number) => picture_monitor(number),
        })
    }

    fn passwords(&self, window: isize) -> Result<Vec<Rect>, String> {
        on_worker(move |worker| worker.passwords(window))
    }

    fn find_app(&self, name: &str) -> Result<App, String> {
        pick(on_shell_thread(apps)?, name)
    }

    fn open(&self, app: &App, guard: &Guard) -> Result<(), String> {
        guard.check()?;
        let id = HSTRING::from(format!("shell:AppsFolder\\{}", app.id));
        let code = on_shell_thread(move || Ok(unsafe { ShellExecuteW(None, w!("open"), &id, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0 as usize))?;
        if code > 32 { Ok(()) } else { Err(format!("Windows could not open {} (error {code})", app.name)) }
    }

    fn act(&self, window: &Window, input: &Input, guard: &Arc<Guard>) -> Result<(), String> {
        let (window, input, guard) = (window.clone(), input.clone(), guard.clone());
        on_worker(move |worker| Hands { worker, target: &window, guard: &guard, programs: HashMap::new() }.run(&input))
    }

    fn watch_owner(&self) -> Result<Arc<Owner>, String> {
        watch()
    }
}
