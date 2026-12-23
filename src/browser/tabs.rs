//! Tabs: preparing them, and keeping up with what the browser reports by itself
//! (screen frames, navigations, pop-ups, embedded frames, dialogs).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{Cdp, check_url};

/// The page script, installed in every frame.
pub(super) const KIT: &str = include_str!("../scripts/kit.js");
/// The isolated world it runs in, out of reach of the page's own scripts.
pub(super) const WORLD: &str = "kuldur";
/// More tabs than this are closed as soon as a page opens them.
const MAX_TABS: usize = 8;

#[derive(Clone)]
pub(super) struct Tab {
    pub target: String,
    pub session: String,
}

/// What the browser reported, kept for the tools.
#[derive(Default)]
pub(super) struct Seen {
    /// Tabs that pages opened, waiting to be taken in.
    pub opened: Vec<Tab>,
    /// Pop-ups being attached right now.
    pub opening: usize,
    /// Tabs Kuldur itself is creating right now.
    pub creating: usize,
    /// Tabs (by target) that went away.
    pub closed: HashSet<String>,
    /// Hidden tabs that read search results; closed when their work was cut short.
    pub readers: HashSet<String>,
    /// Frames from other sites have a session of their own: child session to
    /// parent session and frame id.
    pub iframes: HashMap<String, (String, String)>,
    /// Main frame of each tab session.
    mains: HashMap<String, String>,
    /// Tab sessions whose main frame is loading something.
    loading: HashSet<String>,
    /// Frames that are loading, by session and frame id.
    busy: HashSet<(String, String)>,
    /// How many pages each tab session has shown.
    commits: HashMap<String, u64>,
    /// The last address each tab or frame session was kept from, and why.
    blocked: HashMap<String, (String, String)>,
    /// What alerts and questions of pages said.
    pub dialogs: Vec<String>,
    tabs: usize,
}

#[derive(Clone, Default)]
pub(super) struct Watch(Arc<Mutex<Seen>>);

impl Watch {
    pub fn with<T>(&self, work: impl FnOnce(&mut Seen) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn loading(&self, session: &str) -> bool {
        self.with(|s| s.loading.contains(session))
    }

    pub fn frame_busy(&self, session: &str, frame: &str) -> bool {
        self.with(|s| s.busy.contains(&(session.to_string(), frame.to_string())))
    }

    pub fn commits(&self, session: &str) -> u64 {
        self.with(|s| s.commits.get(session).copied().unwrap_or(0))
    }

    pub fn take_blocked(&self, session: &str) -> Option<(String, String)> {
        self.with(|s| s.blocked.remove(session))
    }

    pub fn count_tabs(&self, count: usize) {
        self.with(|s| s.tabs = count);
    }
}

/// What every tab gets when Kuldur attaches to it.
#[derive(Default)]
pub(super) struct TabSetup {
    pub user_agent: Option<String>,
}

/// Prepare a tab or an embedded frame: page events, the user agent, the page
/// script, and a check of every address a document is loaded from.
pub(super) async fn prepare(cdp: &Cdp, setup: &TabSetup, session: &str) {
    let call = |method: &'static str, params: Value| async move {
        let _ = cdp.call(method, params, Some(session)).await;
    };
    let agent = async {
        if let Some(agent) = &setup.user_agent {
            call("Emulation.setUserAgentOverride", json!({"userAgent": agent})).await;
        }
    };
    tokio::join!(
        call("Page.enable", json!({})),
        call("Fetch.enable", json!({"patterns": [{"urlPattern": "*", "resourceType": "Document"}]})),
        call("Page.addScriptToEvaluateOnNewDocument", json!({"source": KIT, "worldName": WORLD})),
        // Pages in a hidden tab still draw themselves as if someone looked.
        call("Emulation.setFocusEmulationEnabled", json!({"enabled": true})),
        call(
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": [{"type": "iframe"}, {"exclude": true}]})
        ),
        agent,
    );
}

pub(super) async fn attach(cdp: &Cdp, watch: &Watch, setup: &TabSetup, target: &str) -> Result<Tab, String> {
    let attached = cdp.call("Target.attachToTarget", json!({"targetId": target, "flatten": true}), None).await?;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or("browser gave no session id")?
        .to_string();
    watch.with(|s| s.mains.insert(session.clone(), target.to_string()));
    prepare(cdp, setup, &session).await;
    Ok(Tab { target: target.to_string(), session })
}

/// Create an empty tab, without showing it yet.
pub(super) async fn create(cdp: &Cdp, watch: &Watch, setup: &TabSetup, reader: bool) -> Result<Tab, String> {
    watch.with(|s| s.creating += 1);
    let created = cdp.call("Target.createTarget", json!({"url": "about:blank", "background": reader}), None).await;
    watch.with(|s| s.creating -= 1);
    let created = created?;
    let target = created.get("targetId").and_then(Value::as_str).ok_or("browser did not create a tab")?;
    if reader {
        watch.with(|s| s.readers.insert(target.to_string()));
    }
    attach(cdp, watch, setup, target).await
}

/// Show this tab in the Research view: stream its screen and stop the others.
pub(super) async fn show_live(cdp: &Arc<Cdp>, session: &str, others: &[String]) {
    for other in others.iter().filter(|s| s.as_str() != session) {
        let _ = cdp.call("Page.stopScreencast", json!({}), Some(other)).await;
    }
    let _ = cdp
        .call(
            "Page.startScreencast",
            json!({"format":"jpeg", "quality":62, "maxWidth":1280, "maxHeight":900, "everyNthFrame":1}),
            Some(session),
        )
        .await;
    crate::live::set_target(cdp.clone(), session.to_string());
}

/// Let only documents from public addresses load. This sees every redirect,
/// script navigation and embedded frame before the request leaves.
async fn check_document(cdp: Arc<Cdp>, watch: Watch, session: String, params: Value) {
    let id = params.get("requestId").cloned().unwrap_or(Value::Null);
    let url = params.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
    let _ = match check_url(url) {
        Ok(_) => cdp.call("Fetch.continueRequest", json!({"requestId": id}), Some(&session)).await,
        Err(why) => {
            watch.with(|s| s.blocked.insert(session.clone(), (super::clip(url, 200), why)));
            cdp.call("Fetch.failRequest", json!({"requestId": id, "errorReason": "BlockedByClient"}), Some(&session)).await
        }
    };
}

/// A new tab or an embedded frame. It waits until Kuldur has prepared it.
async fn arrived(cdp: Arc<Cdp>, watch: Watch, setup: Arc<TabSetup>, parent: Option<String>, params: Value) {
    let text = |path: &str| params.pointer(path).and_then(Value::as_str).unwrap_or("").to_string();
    let (session, target, kind) = (text("/sessionId"), text("/targetInfo/targetId"), text("/targetInfo/type"));
    let waiting = params.get("waitingForDebugger").and_then(Value::as_bool) == Some(true);
    let go = async |session: &str| {
        let _ = cdp.call("Runtime.runIfWaitingForDebugger", json!({}), Some(session)).await;
    };
    if let (Some(parent), "iframe") = (&parent, kind.as_str()) {
        watch.with(|s| s.iframes.insert(session.clone(), (parent.clone(), target)));
        prepare(&cdp, &setup, &session).await;
        go(&session).await;
        return;
    }
    let popup = kind == "page"
        && waiting
        && watch.with(|s| {
            let popup = s.creating == 0 || !text("/targetInfo/openerId").is_empty();
            if popup {
                s.opening += 1;
            }
            popup
        });
    if popup {
        if watch.with(|s| s.tabs + s.opened.len() >= MAX_TABS) {
            let _ = cdp.call("Target.closeTarget", json!({"targetId": target}), None).await;
        } else {
            watch.with(|s| s.mains.insert(session.clone(), target.clone()));
            prepare(&cdp, &setup, &session).await;
            go(&session).await;
            let shown: Vec<String> = crate::live::current_session().into_iter().collect();
            show_live(&cdp, &session, &shown).await;
            watch.with(|s| s.opened.push(Tab { target, session }));
        }
        watch.with(|s| s.opening -= 1);
        return;
    }
    // Kuldur's own new tab, or one that was open before: it is attached separately.
    go(&session).await;
    let _ = cdp.call("Target.detachFromTarget", json!({"sessionId": session}), None).await;
}

/// Handle what the browser reports by itself.
pub(super) fn spawn_event_loop(cdp: &Arc<Cdp>, mut events: UnboundedReceiver<Value>, setup: Arc<TabSetup>, watch: Watch) {
    let weak = Arc::downgrade(cdp);
    tokio::spawn(async move {
        let mut last_frame = Instant::now();
        while let Some(event) = events.recv().await {
            let Some(cdp) = weak.upgrade() else { break };
            let method = event.get("method").and_then(Value::as_str).unwrap_or("");
            let params = event.get("params").cloned().unwrap_or(Value::Null);
            let session = event.get("sessionId").and_then(Value::as_str).map(str::to_string);
            let frame = params.get("frameId").and_then(Value::as_str);
            match (method, session) {
                ("Page.screencastFrame", Some(tab)) => {
                    if crate::live::is_current(&tab)
                        && let Some(data) = params.get("data").and_then(Value::as_str)
                    {
                        crate::live::frame(data, params.get("metadata").unwrap_or(&Value::Null));
                    }
                    // Pace the stream to about 15 frames a second: Chrome waits for the ack.
                    let wait = Duration::from_millis(66).saturating_sub(last_frame.elapsed());
                    last_frame = Instant::now();
                    let ack = params.get("sessionId").cloned().unwrap_or(Value::Null);
                    tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        let _ = cdp.call("Page.screencastFrameAck", json!({"sessionId": ack}), Some(&tab)).await;
                    });
                }
                ("Fetch.requestPaused", Some(tab)) => {
                    tokio::spawn(check_document(cdp, watch.clone(), tab, params));
                }
                ("Page.frameStartedLoading", Some(tab)) => watch.with(|s| {
                    s.busy.insert((tab.clone(), frame.unwrap_or("").to_string()));
                    if s.mains.get(&tab).map(String::as_str) == frame {
                        s.loading.insert(tab);
                    }
                }),
                ("Page.frameDetached", Some(tab)) => watch.with(|s| {
                    s.busy.remove(&(tab, frame.unwrap_or("").to_string()));
                }),
                ("Page.frameStoppedLoading", Some(tab)) => watch.with(|s| {
                    s.busy.remove(&(tab.clone(), frame.unwrap_or("").to_string()));
                    if s.mains.get(&tab).map(String::as_str) == frame {
                        s.loading.remove(&tab);
                    }
                }),
                ("Page.frameNavigated", Some(tab)) => {
                    let main = params.pointer("/frame/parentId").is_none();
                    let known = watch.with(|s| {
                        let known = main && s.mains.contains_key(&tab);
                        if known {
                            *s.commits.entry(tab.clone()).or_default() += 1;
                        }
                        known
                    });
                    if known
                        && crate::live::is_current(&tab)
                        && let Some(url) = params.pointer("/frame/url").and_then(Value::as_str)
                    {
                        crate::live::set_url(url);
                    }
                }
                ("Page.navigatedWithinDocument", Some(tab)) => {
                    if watch.with(|s| s.mains.get(&tab).map(String::as_str) == frame)
                        && crate::live::is_current(&tab)
                        && let Some(url) = params.get("url").and_then(Value::as_str)
                    {
                        crate::live::set_url(url);
                    }
                }
                ("Page.javascriptDialogOpening", Some(tab)) => {
                    // An alert or question would freeze the page for everyone: dismiss it.
                    let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
                    let leave = kind == "beforeunload";
                    if !leave {
                        let says = super::clip(params.get("message").and_then(Value::as_str).unwrap_or(""), 300);
                        let answer = if kind == "alert" { "" } else { " (answered: Cancel)" };
                        watch.with(|s| {
                            s.dialogs.truncate(4);
                            s.dialogs.push(format!("{says}{answer}"));
                        });
                    }
                    tokio::spawn(async move {
                        let _ = cdp.call("Page.handleJavaScriptDialog", json!({"accept": leave}), Some(&tab)).await;
                    });
                }
                ("Target.attachedToTarget", parent) => {
                    // Attachments Kuldur asked for itself are not waiting and not auto-attached pages.
                    let own = params.get("waitingForDebugger").and_then(Value::as_bool) != Some(true)
                        && params.pointer("/targetInfo/type").and_then(Value::as_str) != Some("iframe");
                    if !own {
                        tokio::spawn(arrived(cdp, watch.clone(), setup.clone(), parent, params));
                    }
                }
                ("Target.detachedFromTarget", _) => {
                    if let Some(gone) = params.get("sessionId").and_then(Value::as_str) {
                        watch.with(|s| {
                            s.iframes.remove(gone);
                            s.mains.remove(gone);
                            s.busy.retain(|(session, _)| session != gone);
                            s.loading.remove(gone);
                            s.commits.remove(gone);
                            s.blocked.remove(gone);
                        });
                    }
                }
                ("Target.targetDestroyed", _) => {
                    if let Some(gone) = params.get("targetId").and_then(Value::as_str) {
                        watch.with(|s| {
                            s.readers.remove(gone);
                            s.closed.insert(gone.to_string());
                        });
                    }
                }
                _ => {}
            }
        }
    });
}
