//! The live browser view on the Research tab.
//!
//! The browser's screen streams here as JPEG frames (Chrome's screencast), and
//! the owner's mouse and keyboard go back the same way. Kuldur's own actions
//! show as a cursor of its own. Input from the owner hands control to them at
//! once: the agent is paused until they give it back. Nothing the owner types
//! here reaches the model.

use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::browser::Cdp;

static HUB: LazyLock<broadcast::Sender<Arc<str>>> = LazyLock::new(|| broadcast::channel(32).0);

#[derive(Default)]
struct State {
    cdp: Option<Arc<Cdp>>,
    session: Option<String>,
    url: String,
    frame: Option<Arc<str>>,
    cursor: Option<Arc<str>>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

fn send(message: Arc<str>) {
    let _ = HUB.send(message);
}

fn status_message(state: &State) -> Arc<str> {
    json!({
        "type": "status",
        "running": state.session.is_some(),
        "url": state.url,
        "takeover": crate::browser::takeover_active(),
        "kind": crate::browser::kind(),
    })
    .to_string()
    .into()
}

/// A new viewer: what to show at once, then the live feed.
pub fn subscribe() -> (Vec<Arc<str>>, broadcast::Receiver<Arc<str>>) {
    let receiver = HUB.subscribe();
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut first = vec![status_message(&state)];
    first.extend(state.frame.clone());
    first.extend(state.cursor.clone());
    (first, receiver)
}

/// The tab now shown in the Research view.
pub(crate) fn set_target(cdp: Arc<Cdp>, session: String) {
    let message = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.cdp = Some(cdp);
        state.session = Some(session);
        status_message(&state)
    };
    send(message);
}

pub(crate) fn current_session() -> Option<String> {
    STATE.lock().ok()?.session.clone()
}

pub(crate) fn is_current(session: &str) -> bool {
    STATE.lock().is_ok_and(|s| s.session.as_deref() == Some(session))
}

/// The browser closed.
pub(crate) fn clear() {
    let message = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        *state = State::default();
        status_message(&state)
    };
    send(message);
}

pub(crate) fn frame(data: &str, metadata: &Value) {
    let message: Arc<str> = json!({
        "type": "frame",
        "data": data,
        "width": metadata.get("deviceWidth").and_then(Value::as_f64).unwrap_or(1280.0),
        "height": metadata.get("deviceHeight").and_then(Value::as_f64).unwrap_or(860.0),
    })
    .to_string()
    .into();
    if let Ok(mut state) = STATE.lock() {
        state.frame = Some(message.clone());
    }
    send(message);
}

pub(crate) fn set_url(url: &str) {
    let message = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.url = url.to_string();
        status_message(&state)
    };
    send(message);
}

/// Takeover changed: tell every viewer.
pub fn status_changed() {
    let message = {
        let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        status_message(&state)
    };
    send(message);
}

/// Move Kuldur's cursor to a point of the page (CSS pixels) and say what it does there.
pub(crate) fn cursor(x: f64, y: f64, action: &str) {
    let message: Arc<str> = json!({"type": "cursor", "x": x, "y": y, "action": action}).to_string().into();
    if let Ok(mut state) = STATE.lock() {
        state.cursor = Some(message.clone());
    }
    send(message);
}

fn number(message: &Value, key: &str) -> f64 {
    message.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn modifiers(message: &Value) -> i64 {
    message.get("modifiers").and_then(Value::as_i64).unwrap_or(0) & 0b1111
}

/// The owner's input from the Research view. Anything but hovering takes control.
pub async fn input(message: &Value) -> Result<(), String> {
    let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
    let (cdp, session) = {
        let state = STATE.lock().map_err(|_| "browser state poisoned")?;
        match (&state.cdp, &state.session) {
            (Some(cdp), Some(session)) => (cdp.clone(), session.clone()),
            _ => return Err("the browser is not running".into()),
        }
    };
    let hover = kind == "mouse" && message.get("event").and_then(Value::as_str) == Some("mouseMoved");
    if !crate::browser::takeover_active() {
        if hover {
            return Ok(());
        }
        crate::browser::set_takeover(true);
    }
    let call = |method: &'static str, params: Value| {
        let (cdp, session) = (cdp.clone(), session.clone());
        async move { cdp.call(method, params, Some(&session)).await.map(|_| ()) }
    };
    match kind {
        "mouse" => {
            let event = match message.get("event").and_then(Value::as_str) {
                Some(e @ ("mousePressed" | "mouseReleased" | "mouseMoved")) => e,
                _ => return Err("unknown mouse event".into()),
            };
            let button = message
                .get("button")
                .and_then(Value::as_str)
                .filter(|b| matches!(*b, "left" | "middle" | "right"))
                .unwrap_or("none");
            call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": event, "x": number(message, "x"), "y": number(message, "y"),
                    "button": button, "buttons": message.get("buttons").and_then(Value::as_i64).unwrap_or(0),
                    "clickCount": message.get("clickCount").and_then(Value::as_i64).unwrap_or(0).clamp(0, 3),
                    "modifiers": modifiers(message),
                }),
            )
            .await
        }
        "wheel" => {
            call(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseWheel", "x": number(message, "x"), "y": number(message, "y"),
                    "deltaX": number(message, "dx"), "deltaY": number(message, "dy"), "modifiers": modifiers(message),
                }),
            )
            .await
        }
        "key" => {
            let down = message.get("down").and_then(Value::as_bool).unwrap_or(true);
            let text = message.get("text").and_then(Value::as_str).filter(|t| !t.is_empty() && t.chars().count() <= 4);
            let mut params = json!({
                "type": if !down { "keyUp" } else if text.is_some() { "keyDown" } else { "rawKeyDown" },
                "key": message.get("key").and_then(Value::as_str).unwrap_or(""),
                "code": message.get("code").and_then(Value::as_str).unwrap_or(""),
                "windowsVirtualKeyCode": message.get("keyCode").and_then(Value::as_i64).unwrap_or(0),
                "nativeVirtualKeyCode": message.get("keyCode").and_then(Value::as_i64).unwrap_or(0),
                "modifiers": modifiers(message),
            });
            if down && let Some(text) = text {
                params["text"] = json!(text);
                params["unmodifiedText"] = json!(text);
            }
            call("Input.dispatchKeyEvent", params).await
        }
        "text" => {
            let text = message.get("text").and_then(Value::as_str).unwrap_or("");
            call("Input.insertText", json!({"text": text.chars().take(10_000).collect::<String>()})).await
        }
        "navigate" => {
            let raw = message.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let url = if raw.contains("://") || raw.starts_with("about:") {
                raw.to_string()
            } else if raw.contains('.') && !raw.contains(' ') {
                format!("https://{raw}")
            } else {
                format!("https://duckduckgo.com/?q={}", crate::browser::encode_query(raw))
            };
            let url = crate::browser::check_url(&url)?;
            call("Page.navigate", json!({"url": url})).await
        }
        "back" => call("Runtime.evaluate", json!({"expression": "history.back()"})).await,
        "forward" => call("Runtime.evaluate", json!({"expression": "history.forward()"})).await,
        "reload" => call("Page.reload", json!({})).await,
        _ => Err("unknown input".into()),
    }
}
