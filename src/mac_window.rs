//! Kuldur's own window on macOS: the workbench in the system's web view, with
//! Kuldur's name, menu and Dock icon. No browser is involved.
//!
//! Closing the window only hides it, so a long job goes on; the Dock icon brings
//! it back and Quit ends Kuldur.

use std::{
    cell::{Cell, OnceCell},
    net::{SocketAddr, TcpStream},
    process::Command,
    time::Duration,
};

use block2::DynBlock;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSMenu, NSMenuItem, NSModalResponseOK, NSOpenPanel,
    NSRequestUserAttentionType, NSTextField, NSWindow, NSWindowDelegate, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSBundle, NSError, NSNotification, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest, ns_string,
};
use objc2_web_kit::{
    WKFrameInfo, WKMediaCaptureType, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKOpenPanelParameters, WKPermissionDecision, WKScriptMessage, WKScriptMessageHandler,
    WKSecurityOrigin, WKUIDelegate, WKUserContentController, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};

struct Parts {
    /// `http://127.0.0.1:8765`, the only address this window shows.
    origin: String,
    window: OnceCell<Retained<NSWindow>>,
    view: OnceCell<Retained<WKWebView>>,
    gave_up: Cell<bool>,
    quit: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Parts]
    struct Shell;

    unsafe impl NSObjectProtocol for Shell {}

    unsafe impl NSApplicationDelegate for Shell {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_launch(&self, _notification: &NSNotification) {
            self.open();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show();
            false
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_after_last_window(&self, _app: &NSApplication) -> bool {
            false
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_quit(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            let working = crate::server::job_running();
            if working && !self.ask("Quit Kuldur?", "It is still working on a job. Quitting stops it.", "Quit") {
                return NSApplicationTerminateReply::TerminateCancel;
            }
            NSApplicationTerminateReply::TerminateNow
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_quit(&self, _notification: &NSNotification) {
            (self.ivars().quit)();
        }
    }

    unsafe impl NSWindowDelegate for Shell {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, window: &NSWindow) -> bool {
            window.orderOut(None);
            false
        }
    }

    unsafe impl WKNavigationDelegate for Shell {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            _view: &WKWebView,
            action: &WKNavigationAction,
            decision: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let inner = unsafe { action.targetFrame() }.is_some_and(|frame| !unsafe { frame.isMainFrame() });
            if inner || self.is_own(&address(action)) {
                decision.call((WKNavigationActionPolicy::Allow,));
            } else {
                open_outside(action);
                decision.call((WKNavigationActionPolicy::Cancel,));
            }
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn loaded(&self, _view: &WKWebView, _navigation: Option<&WKNavigation>) {
            println!("Kuldur window: ready");
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed(&self, _view: &WKWebView, _navigation: Option<&WKNavigation>, error: &NSError) {
            eprintln!("Kuldur window: {}", error.localizedDescription());
            // The browser is better than an empty window.
            if !self.ivars().gave_up.replace(true) {
                if let Some(window) = self.ivars().window.get() {
                    window.orderOut(None);
                }
                let _ = Command::new("open").arg(&self.ivars().origin).spawn();
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn crashed(&self, _view: &WKWebView) {
            self.load();
        }
    }

    unsafe impl WKUIDelegate for Shell {
        // Links that ask for a new window belong in the owner's browser.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(
            &self,
            _view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            open_outside(action);
            None
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, _view: &WKWebView, message: &NSString, _frame: &WKFrameInfo, done: &DynBlock<dyn Fn()>) {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(message);
            alert.runModal();
            done.call(());
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, _view: &WKWebView, message: &NSString, _frame: &WKFrameInfo, done: &DynBlock<dyn Fn(Bool)>) {
            let yes = self.ask("Kuldur", &message.to_string(), "OK");
            done.call((Bool::new(yes),));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(
            &self,
            _view: &WKWebView,
            question: &NSString,
            suggestion: Option<&NSString>,
            _frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let mtm = self.mtm();
            let field = NSTextField::textFieldWithString(suggestion.unwrap_or(ns_string!("")), mtm);
            field.setFrameSize(NSSize::new(280.0, 24.0));
            let alert = NSAlert::new(mtm);
            alert.setMessageText(question);
            alert.addButtonWithTitle(ns_string!("OK"));
            alert.addButtonWithTitle(ns_string!("Cancel"));
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            if alert.runModal() == NSAlertFirstButtonReturn {
                let text = field.stringValue();
                done.call((Retained::as_ptr(&text).cast_mut(),));
            } else {
                done.call((std::ptr::null_mut(),));
            }
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn choose_files(
            &self,
            _view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setAllowsMultipleSelection(unsafe { parameters.allowsMultipleSelection() });
            panel.setCanChooseDirectories(false);
            if panel.runModal() == NSModalResponseOK {
                let files = panel.URLs();
                done.call((Retained::as_ptr(&files).cast_mut(),));
            } else {
                done.call((std::ptr::null_mut(),));
            }
        }

        // Only Kuldur's own page is shown here, and macOS still asks the owner.
        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        fn microphone(
            &self,
            _view: &WKWebView,
            _origin: &WKSecurityOrigin,
            frame: &WKFrameInfo,
            kind: WKMediaCaptureType,
            decision: &DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            // macOS ends a program that uses the microphone without a stated
            // reason. An update from inside the app leaves the old Info.plist.
            let stated = NSBundle::mainBundle()
                .objectForInfoDictionaryKey(ns_string!("NSMicrophoneUsageDescription"))
                .is_some();
            let fine = stated && kind == WKMediaCaptureType::Microphone && unsafe { frame.isMainFrame() };
            decision.call((if fine { WKPermissionDecision::Grant } else { WKPermissionDecision::Deny },));
        }
    }

    unsafe impl WKScriptMessageHandler for Shell {
        // The web view has no notifications of its own: "title\nbody".
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn notice(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            let Ok(text) = unsafe { message.body() }.downcast::<NSString>() else { return };
            let text = text.to_string();
            let (title, body) = text.split_once('\n').unwrap_or(("Kuldur", &text));
            NSApplication::sharedApplication(self.mtm())
                .requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
            tell("display notification (item 2 of argv) with title (item 1 of argv)", title, body);
        }
    }
);

impl Shell {
    fn new(mtm: MainThreadMarker, origin: String, quit: Box<dyn Fn()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Parts {
            origin,
            window: OnceCell::new(),
            view: OnceCell::new(),
            gave_up: Cell::new(false),
            quit,
        });
        // SAFETY: the signature of NSObject's init.
        unsafe { msg_send![super(this), init] }
    }

    fn open(&self) {
        let mtm = self.mtm();
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1320.0, 860.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: plain construction on the main thread; the window is kept in
        // the ivars, so it must not release itself when closed.
        let (window, view) = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            let configuration = WKWebViewConfiguration::new(mtm);
            configuration
                .userContentController()
                .addScriptMessageHandler_name(ProtocolObject::from_ref(self), ns_string!("notice"));
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &configuration);
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(self)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(self)));
            (window, view)
        };
        window.setTitle(ns_string!("Kuldur"));
        window.setContentMinSize(NSSize::new(640.0, 480.0));
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.setContentView(Some(&view));
        window.center();
        window.setFrameAutosaveName(ns_string!("Kuldur"));
        let _ = self.ivars().window.set(window);
        let _ = self.ivars().view.set(view);
        self.load();
        self.show();
    }

    fn load(&self) {
        let address = NSURL::URLWithString(&NSString::from_str(&self.ivars().origin));
        if let (Some(view), Some(address)) = (self.ivars().view.get(), address) {
            unsafe { view.loadRequest(&NSURLRequest::requestWithURL(&address)) };
        }
    }

    fn show(&self) {
        if self.ivars().gave_up.get() {
            let _ = Command::new("open").arg(&self.ivars().origin).spawn();
        } else if let Some(window) = self.ivars().window.get() {
            window.makeKeyAndOrderFront(None);
            #[allow(deprecated)] // The replacement needs macOS 14.
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        }
    }

    fn is_own(&self, address: &str) -> bool {
        address == "about:blank"
            || address
                .strip_prefix(&self.ivars().origin)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
    }

    fn ask(&self, title: &str, text: &str, yes: &str) -> bool {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        alert.addButtonWithTitle(&NSString::from_str(yes));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        alert.runModal() == NSAlertFirstButtonReturn
    }
}

fn address(action: &WKNavigationAction) -> String {
    let url = unsafe { action.request() }.URL();
    url.and_then(|url| url.absoluteString()).map(|text| text.to_string()).unwrap_or_default()
}

/// Web links only: a page must not be able to open files or start programs.
fn open_outside(action: &WKNavigationAction) {
    let address = address(action);
    if (address.starts_with("https://") || address.starts_with("http://"))
        && let Some(url) = NSURL::URLWithString(&NSString::from_str(&address))
    {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Shows something through the system. The texts are arguments, never script.
fn tell(script: &str, title: &str, body: &str) {
    let _ = Command::new("/usr/bin/osascript")
        .args(["-e", "on run argv", "-e", script, "-e", "end run", "--", title, body])
        .spawn();
}

/// Without a menu, copy, paste and quit have no shortcuts.
fn menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let add = |title: &str, items: &[(&str, Option<Sel>, &str)]| {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for (name, action, key) in items {
            let item = if name.is_empty() {
                NSMenuItem::separatorItem(mtm)
            } else {
                // SAFETY: the selectors below exist and take the sender.
                unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(name),
                        *action,
                        &NSString::from_str(key),
                    )
                }
            };
            menu.addItem(&item);
        }
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    };
    let line = ("", None, "");
    add(
        "Kuldur",
        &[
            ("About Kuldur", Some(sel!(orderFrontStandardAboutPanel:)), ""),
            line,
            ("Hide Kuldur", Some(sel!(hide:)), "h"),
            ("Show All", Some(sel!(unhideAllApplications:)), ""),
            line,
            ("Quit Kuldur", Some(sel!(terminate:)), "q"),
        ],
    );
    add(
        "Edit",
        &[
            ("Undo", Some(sel!(undo:)), "z"),
            // A capital letter means Shift.
            ("Redo", Some(sel!(redo:)), "Z"),
            line,
            ("Cut", Some(sel!(cut:)), "x"),
            ("Copy", Some(sel!(copy:)), "c"),
            ("Paste", Some(sel!(paste:)), "v"),
            ("Select All", Some(sel!(selectAll:)), "a"),
        ],
    );
    add("View", &[("Reload", Some(sel!(reload:)), "r")]);
    add(
        "Window",
        &[
            ("Minimize", Some(sel!(performMiniaturize:)), "m"),
            ("Zoom", Some(sel!(performZoom:)), ""),
            ("Close", Some(sel!(performClose:)), "w"),
        ],
    );
    bar
}

/// Runs `serve` beside the window until the owner quits. Call on the main thread.
pub fn run<F>(
    runtime: tokio::runtime::Runtime,
    address: SocketAddr,
    serve: impl FnOnce() -> F + Send + 'static,
) -> anyhow::Result<()>
where
    F: Future<Output = anyhow::Result<()>>,
{
    let mtm = MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("the window needs the main thread"))?;
    let handle = runtime.handle().clone();
    std::thread::spawn(move || {
        let ended = runtime.block_on(async move { serve().await });
        if let Err(error) = ended {
            eprintln!("error: {error:#}");
            tell("display alert (item 1 of argv) message (item 2 of argv)", "Kuldur could not start", &format!("{error:#}"));
        }
        std::process::exit(1);
    });
    for _ in 0..100 {
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&menu(mtm)));
    let quit = Box::new(move || {
        handle.block_on(crate::browser::shutdown());
    });
    // The application does not keep its delegate; `shell` lives until run ends.
    let shell = Shell::new(mtm, format!("http://{address}"), quit);
    app.setDelegate(Some(ProtocolObject::from_ref(&*shell)));
    app.run();
    Ok(())
}
