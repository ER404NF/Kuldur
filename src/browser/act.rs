//! Using a page: click, type, choose, press keys, scroll, go back. Every action
//! ends with what changed on the page.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{
    Session, check_url, clip,
    page::{ASK_OWNER, Frame, Mark, Read, element_lines},
    wrap_untrusted,
};

/// How long an action may keep a page busy before Kuldur reads it as it is.
const NAVIGATION: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    Click(u64),
    Type { n: u64, text: String, enter: bool },
    Choose { n: u64, option: String },
    Press { key: Key, n: Option<u64> },
    Scroll { down: bool, n: Option<u64> },
    Back,
    CloseTab,
}

/// A key the model may press: its name, key code and the text it types.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Key(&'static str, i64, &'static str);

const KEYS: &[Key] = &[
    Key("Enter", 13, "\r"),
    Key("Escape", 27, ""),
    Key("Tab", 9, ""),
    Key(" ", 32, " "),
    Key("Backspace", 8, ""),
    Key("Delete", 46, ""),
    Key("ArrowUp", 38, ""),
    Key("ArrowDown", 40, ""),
    Key("ArrowLeft", 37, ""),
    Key("ArrowRight", 39, ""),
    Key("PageUp", 33, ""),
    Key("PageDown", 34, ""),
    Key("Home", 36, ""),
    Key("End", 35, ""),
];

impl Key {
    fn named(name: &str) -> Option<Key> {
        let name = name.trim().to_ascii_lowercase().replace([' ', '_', '-'], "");
        let name = match name.as_str() {
            "return" => "enter",
            "esc" => "escape",
            "space" | "spacebar" => " ",
            "up" | "down" | "left" | "right" => return Key::named(&format!("arrow{name}")),
            other => other,
        };
        KEYS.iter().find(|key| key.0.eq_ignore_ascii_case(name)).copied()
    }

    /// Enter sends forms and Space presses buttons.
    fn submits(self) -> bool {
        matches!(self.0, "Enter" | " ")
    }

    fn label(self) -> &'static str {
        if self.0 == " " { "Space" } else { self.0 }
    }
}

/// A whole number, also when the model wrote it as text or as 3.0.
pub(super) fn number(args: &Value, key: &str) -> Option<u64> {
    let value = args.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64))
        .or_else(|| value.as_str().and_then(|s| s.trim().trim_matches(['[', ']']).parse().ok()))
}

impl Act {
    pub fn parse(args: &Value) -> Result<Act, String> {
        let said = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let action = said("action").trim().to_ascii_lowercase();
        let n = number(args, "n");
        let need = || n.ok_or(format!("{action} needs n, the number of an element from the last read"));
        let text = said("text");
        let enter = args.get("enter").is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"));
        match action.as_str() {
            "click" => Ok(Act::Click(need()?)),
            "type" => Ok(Act::Type { n: need()?, text, enter }),
            "choose" | "select" => Ok(Act::Choose { n: need()?, option: text }),
            "press" => Key::named(&text)
                .map(|key| Act::Press { key, n })
                .ok_or("press needs text: Enter, Escape, Tab, Space, Backspace, an arrow key, PageUp, PageDown, Home or End".into()),
            "scroll" => Ok(Act::Scroll { down: !text.trim().eq_ignore_ascii_case("up"), n }),
            "back" => Ok(Act::Back),
            "close_tab" => Ok(Act::CloseTab),
            _ => Err("action must be click, type, choose, press, scroll, back or close_tab".into()),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Act::Click(_) => "click",
            Act::Type { .. } => "type",
            Act::Choose { .. } => "choose",
            Act::Press { .. } => "press",
            Act::Scroll { .. } => "scroll",
            Act::Back => "back",
            Act::CloseTab => "close tab",
        }
    }

    /// Actions that change nothing but the view.
    fn only_moves(&self) -> bool {
        matches!(self, Act::Scroll { .. } | Act::Back | Act::CloseTab)
    }
}

/// What the owner is asked before an action, and what must still be true after.
pub(super) struct Plan {
    /// Why this may not be done at all.
    pub deny: Option<String>,
    /// Whether only the owner can allow it.
    pub human: bool,
    pub what: String,
    target: Option<(Frame, Value)>,
}

fn field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The parts of an element that the approval was about.
fn same_element(a: &Value, b: &Value) -> bool {
    ["kind", "label", "href", "action", "sensitive", "download"].iter().all(|key| a.get(key) == b.get(key))
}

impl Session {
    fn element(&self, n: u64) -> Result<Frame, String> {
        match self.marks.get(&n) {
            Some(Mark::Element(frame)) => Ok(frame.clone()),
            Some(Mark::Address(_)) => Err(format!("{n} is a search result; open it with browser_open n={n}")),
            None => Err(format!("there is no element {n} on the last page read; call browser_open without url to read the page again")),
        }
    }

    async fn describe(&self, frame: &Frame, n: u64) -> Result<Value, String> {
        match self.kit(frame, &format!("look({n})")).await {
            Ok(info) if !info.is_null() => Ok(info),
            _ => Err(format!("element {n} is no longer on the page; call browser_open without url to read the page again")),
        }
    }

    /// The address a numbered link or search result opens.
    pub(super) async fn address_of(&self, n: u64) -> Result<String, String> {
        if let Some(Mark::Address(url)) = self.marks.get(&n) {
            return Ok(url.clone());
        }
        let info = self.describe(&self.element(n)?, n).await?;
        match field(&info, "href") {
            url if url.is_empty() => Err(format!("{n} is a {}, not a link; use browser_act action=click", field(&info, "kind"))),
            url => Ok(url),
        }
    }

    /// Look at the target of an action before anyone is asked about it.
    pub(super) async fn plan(&self, act: &Act) -> Result<Plan, String> {
        let mut plan = Plan { deny: None, human: false, what: String::new(), target: None };
        if !act.only_moves() && self.is_challenge().await {
            plan.deny = Some(format!("this page is a bot check. {ASK_OWNER}"));
        }
        let n = match act {
            Act::Click(n) | Act::Type { n, .. } | Act::Choose { n, .. } => Some(*n),
            Act::Press { n, .. } | Act::Scroll { n, .. } => *n,
            Act::Back | Act::CloseTab => None,
        };
        let mut info = Value::Null;
        if let Some(n) = n {
            let frame = self.element(n)?;
            info = self.describe(&frame, n).await?;
            plan.target = Some((frame, info.clone()));
        }
        let (kind, label) = (field(&info, "kind"), field(&info, "label"));
        let sensitive = info.get("sensitive").and_then(Value::as_bool) == Some(true);
        if sensitive && !act.only_moves() {
            plan.deny = Some("password and payment fields are never filled by Kuldur; the owner must do that on the Research tab".into());
        }
        match act {
            Act::Click(_) => {
                let href = field(&info, "href");
                if info.get("download").and_then(Value::as_bool) == Some(true) {
                    plan.deny = Some("downloads are not allowed".into());
                } else if kind == "file upload" {
                    plan.deny = Some("Kuldur does not upload files; the owner must do that on the Research tab".into());
                }
                for address in [&href, &field(&info, "action")] {
                    if !address.is_empty()
                        && let Err(why) = check_url(address)
                    {
                        plan.deny = Some(format!("that {kind} is blocked: {why}"));
                    }
                }
                if kind == "link" {
                    plan.what = format!("follow link \"{label}\" to {}", clip(&href, 150));
                } else {
                    plan.human = true;
                    plan.what = format!("click a {kind} \"{label}\" (could submit or change something)");
                }
            }
            Act::Type { text, enter, .. } => {
                if kind != "field" {
                    return Err(format!("\"{label}\" is a {kind}, not a field to type in"));
                }
                plan.human = *enter;
                plan.what = format!("type \"{}\" into \"{label}\"", clip(text, 200));
                if *enter {
                    plan.what.push_str(" and press Enter (submits a form)");
                }
            }
            Act::Choose { option, .. } => {
                if kind != "drop-down" {
                    return Err(format!("\"{label}\" is a {kind}, not a drop-down; click it instead"));
                }
                plan.what = format!("choose \"{}\" in \"{label}\"", clip(option, 100));
            }
            Act::Press { key, .. } => {
                plan.human = key.submits();
                plan.what = format!("press {}{}", key.label(), if key.submits() { " (could submit or change something)" } else { "" });
            }
            Act::Scroll { down, .. } => plan.what = format!("scroll {}", if *down { "down" } else { "up" }),
            Act::Back => plan.what = "go back to the page before".into(),
            Act::CloseTab => plan.what = "close the current tab".into(),
        }
        Ok(plan)
    }

    /// Do what was allowed. The element must still be the one that was allowed.
    pub(super) async fn act(&mut self, act: &Act, plan: &Plan) -> Result<String, String> {
        let tab = self.session_id()?;
        match act {
            Act::CloseTab => return self.close_tab().await,
            Act::Back => return self.back(&tab).await,
            Act::Scroll { down, n } => return self.scroll(&tab, *down, plan.target.as_ref().zip(*n)).await,
            _ => {}
        }
        let frames = self.all_frames(&tab).await?;
        for frame in &frames {
            let _ = self.kit(frame, "mark()").await;
        }
        if let Some((frame, info)) = &plan.target {
            let n = match act {
                Act::Click(n) | Act::Type { n, .. } | Act::Choose { n, .. } | Act::Press { n: Some(n), .. } => *n,
                _ => 0,
            };
            if !same_element(info, &self.describe(frame, n).await?) {
                return Err(format!("element {n} changed while the action was being approved; read the page again"));
            }
        }
        self.watch.with(|s| s.dialogs.clear());
        self.watch.take_blocked(&tab);
        let commits = self.watch.commits(&tab);
        let done = match (act, &plan.target) {
            (Act::Click(n), Some((frame, _))) => {
                let covered = self.click(&tab, frame, *n).await?;
                format!("Done: {}.{covered}", plan.what)
            }
            (Act::Type { n, text, enter }, Some((frame, _))) => self.type_text(&tab, frame, *n, text, *enter).await?,
            (Act::Choose { n, option }, Some((frame, info))) => {
                if let Ok(Some((x, y))) = self.point(frame, *n).await {
                    crate::live::cursor(x, y, "choose");
                }
                let reply = self.kit(frame, &format!("choose({n}, {})", json!(option))).await?;
                match reply.get("chosen").and_then(Value::as_str) {
                    Some(chosen) => format!("Chose \"{chosen}\" in \"{}\".", field(info, "label")),
                    None => {
                        let options = field(&reply, "options");
                        let hint = if options.is_empty() { String::new() } else { format!(". Options: {options}") };
                        return Err(format!("{}{hint}", field(&reply, "error")));
                    }
                }
            }
            (Act::Press { key, n }, target) => {
                let mut session = tab.clone();
                if let (Some((frame, _)), Some(n)) = (target, n) {
                    let state = self.kit(frame, &format!("focus({n}, false)")).await?;
                    if state.as_str() == Some("secret") {
                        return Err("password and payment fields are left to the owner".into());
                    }
                    session = frame.session.clone();
                }
                self.press_key(&session, *key).await?;
                format!("Pressed {}.", key.label())
            }
            _ => return Err("nothing to act on".into()),
        };
        self.outcome(&tab, &frames, commits, &done).await
    }

    // ----------------------------------------------------------- the actions

    /// The middle of an element on the screen, after bringing it into view.
    async fn point(&self, frame: &Frame, n: u64) -> Result<Option<(f64, f64)>, String> {
        let spot = self.kit(frame, &format!("locate({n})")).await?;
        let (Some(x), Some(y)) = (spot.get("x").and_then(Value::as_f64), spot.get("y").and_then(Value::as_f64)) else {
            return Err(format!("element {n} is no longer on the page; read the page again"));
        };
        let point = self.to_screen(frame, x, y).await?;
        Ok(field(&spot, "covered").is_empty().then_some(point))
    }

    /// Click like a person would, shown with Kuldur's cursor. When something
    /// lies over the element, press it by script and say so.
    async fn click(&self, tab: &str, frame: &Frame, n: u64) -> Result<&'static str, String> {
        let Some((x, y)) = self.point(frame, n).await? else {
            self.kit(frame, &format!("press({n})")).await?;
            return Ok(" Something lies over this element (a pop-up or banner), so it was pressed without the mouse.");
        };
        crate::live::cursor(x, y, "click");
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mouse = async |kind: &str, button: &str, buttons: i64, count: i64| {
            let event = json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": count});
            self.cdp.call("Input.dispatchMouseEvent", event, Some(tab)).await
        };
        mouse("mouseMoved", "none", 0, 0).await?;
        mouse("mousePressed", "left", 1, 1).await?;
        mouse("mouseReleased", "left", 0, 1).await?;
        Ok("")
    }

    async fn type_text(&self, tab: &str, frame: &Frame, n: u64, text: &str, enter: bool) -> Result<String, String> {
        self.click(tab, frame, n).await?;
        let mut state = Value::Null;
        for _ in 0..4 {
            state = self.kit(frame, &format!("focus({n}, true)")).await?;
            if state.as_str() != Some("lost") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        match state.as_str() {
            Some("ok") => {}
            Some("secret") => return Err("password and payment fields are never filled by Kuldur".into()),
            Some("locked") => return Err("this field cannot be changed (disabled or read-only)".into()),
            _ => return Err("the page does not let this field take text; read the page again".into()),
        }
        // Text goes where the focus is: never into a password field.
        if self.kit(frame, "secretFocus()").await?.as_bool() != Some(false) {
            return Err("password and payment fields are never filled by Kuldur".into());
        }
        if text.is_empty() {
            self.press_key(&frame.session, Key("Backspace", 8, "")).await?;
        } else {
            self.cdp.call("Input.insertText", json!({"text": text}), Some(&frame.session)).await?;
        }
        let holds = self.kit(frame, &format!("value({n})")).await.ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        if enter {
            self.press_key(&frame.session, KEYS[0]).await?;
        }
        Ok(format!("Typed. The field now holds \"{holds}\".{}", if enter { " Pressed Enter." } else { "" }))
    }

    async fn press_key(&self, session: &str, key: Key) -> Result<(), String> {
        let Key(name, code, text) = key;
        for kind in [if text.is_empty() { "rawKeyDown" } else { "keyDown" }, "keyUp"] {
            let mut event = json!({
                "type": kind, "key": name, "code": if name == " " { "Space" } else { name },
                "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code,
            });
            if kind == "keyDown" {
                event["text"] = json!(text);
            }
            self.cdp.call("Input.dispatchKeyEvent", event, Some(session)).await?;
        }
        Ok(())
    }

    async fn scroll(&mut self, tab: &str, down: bool, over: Option<(&(Frame, Value), u64)>) -> Result<String, String> {
        let size = self.eval("({w: innerWidth, h: innerHeight})").await?;
        let get = |key: &str, other: f64| size.get(key).and_then(Value::as_f64).unwrap_or(other);
        let (w, h) = (get("w", 1280.0), get("h", 800.0));
        let mut at = (w / 2.0, h / 2.0);
        if let Some(((frame, _), n)) = over
            && let Some(point) = self.point(frame, n).await?
        {
            at = point;
        }
        crate::live::cursor(at.0, at.1, if down { "scroll down" } else { "scroll up" });
        let delta = h * if down { 0.85 } else { -0.85 };
        let wheel = json!({"type": "mouseWheel", "x": at.0, "y": at.1, "deltaX": 0, "deltaY": delta});
        self.cdp.call("Input.dispatchMouseEvent", wheel, Some(tab)).await?;
        let main = self.main_frame(tab).await?;
        // Pages that load more as you scroll need a moment.
        let _ = self.kit(&main, "settle(300, 2500)").await;
        self.read(Read { screen: true, ..Read::default() }).await
    }

    async fn back(&mut self, tab: &str) -> Result<String, String> {
        let history = self.cdp.call("Page.getNavigationHistory", json!({}), Some(tab)).await?;
        let index = history.get("currentIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let entry = index.checked_sub(1).and_then(|i| history.get("entries")?.get(i).cloned());
        let Some(entry) = entry.filter(|e| field(e, "url") != "about:blank") else {
            return Err("there is no page before this one".into());
        };
        check_url(&field(&entry, "url")).map_err(|why| format!("cannot go back: {why}"))?;
        let commits = self.watch.commits(tab);
        self.cdp.call("Page.navigateToHistoryEntry", json!({"entryId": entry.get("id")}), Some(tab)).await?;
        self.wait_for_page(tab, commits, Duration::from_millis(1_000)).await;
        self.ready(tab, NAVIGATION).await;
        self.landed(tab).await?;
        self.read(Read::default()).await
    }

    async fn close_tab(&mut self) -> Result<String, String> {
        if self.tabs.len() <= 1 {
            return Err("the last tab cannot be closed".into());
        }
        let tab = self.tabs.remove(self.current);
        let _ = self.cdp.call("Target.closeTarget", json!({"targetId": tab.target}), None).await;
        self.show_tab(self.current.saturating_sub(1)).await;
        self.read(Read::default()).await
    }

    // ---------------------------------------------------------- the outcome

    /// Wait for a page that is on its way. True when a new one is shown.
    async fn wait_for_page(&self, tab: &str, commits: u64, grace: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.watch.commits(tab) != commits {
                return true;
            }
            let limit = if self.watch.loading(tab) { NAVIGATION } else { grace };
            if start.elapsed() >= limit {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// What an action led to: a new tab, a new page, or changes on this one.
    async fn outcome(&mut self, tab: &str, frames: &[Frame], commits: u64, done: &str) -> Result<String, String> {
        let _ = self.kit(&frames[0], "settle(120, 2000)").await;
        let mut moved = self.wait_for_page(tab, commits, Duration::ZERO).await;
        let start = Instant::now();
        while self.watch.with(|s| s.opening > 0) && start.elapsed() < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if self.adopt_opened() {
            let new = self.session_id()?;
            self.ready(&new, NAVIGATION).await;
            if let Err(error) = self.landed(&new).await {
                let gone = self.tabs.remove(self.current);
                let _ = self.cdp.call("Target.closeTarget", json!({"targetId": gone.target}), None).await;
                let before = self.tabs.iter().position(|t| t.session == tab).unwrap_or(0);
                self.show_tab(before).await;
                return Err(format!("{done} It opened a new tab, which was closed: {error}"));
            }
            return self.with_note(done, "It opened a new tab, now the current one.", Read::default()).await;
        }
        let mut parts = Vec::new();
        let start = Instant::now();
        while !moved {
            parts.clear();
            for frame in frames {
                // A frame that is gone or was replaced counts as a change when nothing else does.
                let options = json!({"epoch": self.epoch, "next": self.next, "budget": 1_500});
                if let Ok(found) = self.kit(frame, &format!("changes({options})")).await {
                    let items = self.take_marks(frame, &found);
                    parts.push((found, items));
                }
            }
            moved = self.watch.commits(tab) != commits || self.watch.loading(tab) && self.wait_for_page(tab, commits, Duration::ZERO).await;
            let quiet = parts.iter().all(|(found, items)| {
                items.is_empty() && field(found, "added").is_empty() && field(found, "gone").is_empty() && found.get("moved") != Some(&json!(true))
            });
            // Nothing yet: many pages ask their server first.
            if !quiet || start.elapsed() > Duration::from_millis(1_200) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        if moved {
            self.ready(tab, NAVIGATION).await;
            self.landed(tab).await.map_err(|e| format!("{done} But {e}"))?;
            return self.with_note(done, "A new page opened.", Read::default()).await;
        }
        if let Some((address, why)) = self.watch.take_blocked(tab) {
            return Err(format!("{done} It led to a blocked address, {address} ({why})"));
        }
        let main = parts.first().map(|(found, _)| found.clone()).unwrap_or(Value::Null);
        let added: Vec<String> = parts.iter().map(|(found, _)| field(found, "added")).filter(|t| !t.is_empty()).collect();
        let gone: Vec<String> = parts.iter().map(|(found, _)| field(found, "gone")).filter(|t| !t.is_empty()).collect();
        let (added, gone) = (added.join("\n"), gone.join("\n"));
        if main.get("moved") == Some(&json!(true)) {
            // The page changed its own address: a new view of an app, or a jump on this page.
            if added.chars().count() > 300 {
                self.ready(tab, Duration::from_secs(5)).await;
                return self.with_note(done, "The page shows something new.", Read::default()).await;
            }
            return self.with_note(done, "", Read { screen: true, ..Read::default() }).await;
        }
        let items: Vec<Value> = parts.into_iter().flat_map(|(_, items)| items).collect();
        let mut out = format!("{done}\n{}", self.dialogs());
        if added.is_empty() && gone.is_empty() && items.is_empty() {
            out.push_str("Nothing else changed on the page.\n");
        }
        if !added.is_empty() {
            out.push_str(&format!("\nNew text on the page:\n{}\n", clip(&added, 2_600)));
        }
        if !gone.is_empty() {
            out.push_str(&format!("\nGone from the page:\n{}\n", clip(&gone, 400)));
        }
        if !items.is_empty() {
            out.push_str(&format!("\nNew or changed elements:\n{}", element_lines(&items)));
        }
        Ok(wrap_untrusted(&field(&main, "url"), &out))
    }

    fn dialogs(&self) -> String {
        let said = self.watch.with(|s| std::mem::take(&mut s.dialogs));
        said.iter().map(|text| format!("The page showed a message: \"{text}\"\n")).collect()
    }

    async fn with_note(&mut self, done: &str, note: &str, read: Read) -> Result<String, String> {
        let said = self.dialogs();
        self.note = format!("{done} {note}\n{said}");
        let page = self.read(read).await;
        self.note.clear();
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_read_leniently_but_never_guessed() {
        assert_eq!(Act::parse(&json!({"action":"click", "n":"[4]"})), Ok(Act::Click(4)));
        assert_eq!(Act::parse(&json!({"action":"click", "n":4.0})), Ok(Act::Click(4)));
        assert!(Act::parse(&json!({"action":"click"})).unwrap_err().contains("needs n"));
        assert!(Act::parse(&json!({"action":"press", "text":"F12"})).is_err());
        assert!(Act::parse(&json!({"n":1})).is_err());
        let Ok(Act::Press { key, .. }) = Act::parse(&json!({"action":"press", "text":"down"})) else { panic!() };
        assert_eq!((key.0, key.submits()), ("ArrowDown", false));
        for name in ["Enter", "return", "Space", " space "] {
            assert!(Key::named(name).unwrap().submits(), "{name}");
        }
    }
}
