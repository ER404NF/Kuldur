//! Loading a page and reading it: its frames, main text and numbered elements.

use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{Session, check_url, clip, search, tabs, wrap_untrusted};

/// Characters of one read, below the limit of a tool result.
const ROOM: usize = 5_550;
/// Embedded frames read per page, and the smallest one worth it (CSS pixels).
const MAX_FRAMES: usize = 8;
const MIN_FRAME: f64 = 12_000.0;
/// How long a read waits for embedded frames that are still loading.
const FRAME_TIME: Duration = Duration::from_millis(1_500);
/// Hosts of bot checks. Kuldur neither shows the model what is in them nor touches it.
const CHECKS: &[&str] = &["challenges.cloudflare.com", "hcaptcha.com", "recaptcha.net", "captcha-delivery.com", "arkoselabs.com", "funcaptcha.com"];
pub(super) const ASK_OWNER: &str = "Kuldur does not answer bot checks. Stop here and ask the user to press \"Take control\" on the Research tab, answer the check and hand back; then try again";

/// One frame of a page, with the isolated world the page script runs in.
#[derive(Clone, Debug)]
pub(super) struct Frame {
    pub session: String,
    pub id: String,
    pub world: i64,
}

/// What a number in the last result stands for.
#[derive(Clone)]
pub(super) enum Mark {
    Address(String),
    Element(Frame),
}

/// What to read.
#[derive(Default)]
pub(super) struct Read {
    /// Start at this character; none means the beginning, or the screen.
    pub from: Option<usize>,
    /// Only the parts and elements with this text.
    pub find: String,
    /// Start at what is on the screen now.
    pub screen: bool,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Where the time goes, for the timing test.
fn trace(what: &str, since: Instant) {
    if cfg!(test) {
        println!("  {what} after {} ms", since.elapsed().as_millis());
    }
}

fn is_check(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or("").split(['/', '?', ':']).next().unwrap_or("");
    CHECKS.iter().any(|c| host == *c || host.ends_with(&format!(".{c}")))
        || (url.contains("/recaptcha/") && (host.ends_with("google.com") || host.ends_with("gstatic.com")))
}

/// Element lines as the model sees them.
pub(super) fn element_lines(items: &[Value]) -> String {
    items
        .iter()
        .map(|item| {
            let (state, away) = (text(item, "state"), text(item, "away"));
            format!(
                "[{}] {} \"{}\"{}{}\n",
                item.get("n").and_then(Value::as_u64).unwrap_or(0),
                text(item, "kind"),
                text(item, "label"),
                if state.is_empty() { String::new() } else { format!(" ({state})") },
                if away.is_empty() { String::new() } else { format!(" -> {away}") },
            )
        })
        .collect()
}

/// The places in a text where some words stand, with what is around them.
fn excerpts(text: &str, find: &str, room: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let low: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let word: Vec<char> = find.to_lowercase().chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while !word.is_empty() && at + word.len() <= low.len() {
        if low[at..at + word.len()] != word[..] {
            at += 1;
            continue;
        }
        let (start, end) = (at.saturating_sub(200), (at + word.len() + 300).min(chars.len()));
        let part = format!("(at {start}) …{}…\n", chars[start..end].iter().collect::<String>().replace('\n', " "));
        if out.chars().count() + part.chars().count() > room {
            out.push_str("(more places not shown)\n");
            break;
        }
        out.push_str(&part);
        at = end;
    }
    out
}

impl Session {
    // ------------------------------------------------------------- frames

    async fn world(&self, session: &str, frame: &str) -> Result<Frame, String> {
        let made = self
            .cdp
            .call("Page.createIsolatedWorld", json!({"frameId": frame, "worldName": tabs::WORLD}), Some(session))
            .await?;
        let world = made.get("executionContextId").and_then(Value::as_i64).ok_or("the page is not ready")?;
        Ok(Frame { session: session.into(), id: frame.into(), world })
    }

    pub(super) async fn main_frame(&self, tab: &str) -> Result<Frame, String> {
        let tree = self.cdp.call("Page.getFrameTree", json!({}), Some(tab)).await?;
        let id = tree.pointer("/frameTree/frame/id").and_then(Value::as_str).ok_or("the page is not ready")?;
        self.world(tab, id).await
    }

    /// The embedded frames worth reading, once they have loaded.
    async fn loaded_frames(&self, tab: &str) -> Vec<Frame> {
        let start = Instant::now();
        loop {
            let (frames, loading) = self.inner_frames(tab).await;
            if !loading || start.elapsed() > FRAME_TIME {
                return frames;
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    /// Embedded frames that are visible, from allowed addresses and no bot
    /// checks, and whether any of them is still loading.
    async fn inner_frames(&self, tab: &str) -> (Vec<Frame>, bool) {
        fn flatten(node: &Value, session: &str, top: bool, out: &mut Vec<(String, String, String)>) {
            let get = |path: &str| node.pointer(path).and_then(Value::as_str).unwrap_or("").to_string();
            if !top {
                out.push((session.to_string(), get("/frame/id"), get("/frame/url")));
            }
            for child in node.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
                flatten(child, session, false, out);
            }
        }
        // This tab, and the frames from other sites below it, which have sessions of their own.
        let mut sessions = vec![tab.to_string()];
        self.watch.with(|seen| {
            let mut index = 0;
            while index < sessions.len() && sessions.len() < 24 {
                let parent = sessions[index].clone();
                sessions.extend(seen.iframes.iter().filter(|(_, (p, _))| *p == parent).map(|(s, _)| s.clone()));
                index += 1;
            }
        });
        let mut found = Vec::new();
        let trees = join_all(sessions.iter().map(|s| self.cdp.call("Page.getFrameTree", json!({}), Some(s)))).await;
        for (session, tree) in sessions.iter().zip(trees) {
            if let Some(root) = tree.ok().as_ref().and_then(|t| t.get("frameTree")) {
                flatten(root, session, session == tab, &mut found);
            }
        }
        found.retain(|(_, _, url)| {
            let inside = url.is_empty() || ["about:", "blob:", "data:"].iter().any(|s| url.starts_with(s));
            (inside || check_url(url).is_ok()) && !is_check(url)
        });
        found.truncate(40);
        let boxes = join_all(found.iter().map(|(session, id, _)| self.frame_box(session, id))).await;
        let shown = found
            .iter()
            .zip(boxes)
            .filter(|(_, b)| b.as_ref().is_ok_and(|(_, _, w, h)| w * h >= MIN_FRAME))
            .take(MAX_FRAMES)
            .map(|(frame, _)| frame)
            .collect::<Vec<_>>();
        // A frame that just got a session of its own has no address yet.
        let loading = shown.iter().any(|(session, id, url)| url.is_empty() || self.watch.frame_busy(session, id));
        let worlds = join_all(shown.iter().map(|(session, id, _)| self.world(session, id))).await;
        (worlds.into_iter().flatten().collect(), loading)
    }

    /// Where an embedded frame lies in the session that holds its element: x, y, width, height.
    async fn frame_box(&self, session: &str, frame: &str) -> Result<(f64, f64, f64, f64), String> {
        let holder = self.holder(session, frame).unwrap_or_else(|| session.to_string());
        let owner = self.cdp.call("DOM.getFrameOwner", json!({"frameId": frame}), Some(&holder)).await?;
        let node = owner.get("backendNodeId").cloned().unwrap_or(Value::Null);
        let model = self.cdp.call("DOM.getBoxModel", json!({"backendNodeId": node}), Some(&holder)).await?;
        let quad: Vec<f64> = model
            .pointer("/model/content")
            .and_then(Value::as_array)
            .map(|q| q.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        let [x, y, _, _, right, bottom, ..] = quad[..] else {
            return Err("the frame is not on the page".into());
        };
        Ok((x, y, right - x, bottom - y))
    }

    /// The parent session, when this frame is the top of a session of its own.
    fn holder(&self, session: &str, frame: &str) -> Option<String> {
        self.watch.with(|s| s.iframes.get(session).filter(|(_, id)| id == frame).map(|(parent, _)| parent.clone()))
    }

    /// From coordinates in a frame to coordinates on the screen of its tab.
    pub(super) async fn to_screen(&self, frame: &Frame, x: f64, y: f64) -> Result<(f64, f64), String> {
        let (mut x, mut y) = (x, y);
        let (mut session, mut id) = (frame.session.clone(), Some(frame.id.clone()));
        for _ in 0..10 {
            if let Some(id) = &id
                && let Ok((dx, dy, _, _)) = self.frame_box(&session, id).await
            {
                x += dx;
                y += dy;
            }
            // Positions are relative to the top frame of the session; go on from there.
            let parent = self.watch.with(|s| s.iframes.get(&session).cloned());
            let Some((parent, top)) = parent else { break };
            if id.as_deref() == Some(top.as_str()) {
                session = parent;
                id = None;
            } else {
                id = Some(top);
            }
        }
        Ok((x, y))
    }

    /// Call the page script in a frame.
    pub(super) async fn kit(&self, frame: &Frame, call: &str) -> Result<Value, String> {
        let run = |expression: String| async move {
            let params = json!({"expression": expression, "contextId": frame.world, "returnByValue": true, "awaitPromise": true});
            let reply = self.cdp.call("Runtime.evaluate", params, Some(&frame.session)).await?;
            match reply.get("exceptionDetails") {
                None => Ok(reply.pointer("/result/value").cloned().unwrap_or(Value::Null)),
                Some(problem) => Err(format!(
                    "page script failed: {}",
                    clip(problem.pointer("/exception/description").and_then(Value::as_str).unwrap_or("error"), 200)
                )),
            }
        };
        let expression = format!("globalThis.kuldur ? kuldur.{call} : 'no kit'");
        let value = run(expression.clone()).await?;
        if value.as_str() != Some("no kit") {
            return Ok(value);
        }
        // This document was open before Kuldur attached to the tab.
        run(tabs::KIT.to_string()).await?;
        run(expression).await
    }

    // ------------------------------------------------------------ loading

    /// Wait until the page in a tab can be read, also across redirects by script.
    pub(super) async fn ready(&self, tab: &str, limit: Duration) {
        let start = Instant::now();
        while start.elapsed() < limit {
            let left = (limit - start.elapsed()).as_millis();
            let wait = async {
                let frame = self.main_frame(tab).await?;
                self.kit(&frame, &format!("ready({left})")).await
            };
            // The script is cut off when the page moves on: then wait for the next page.
            match tokio::time::timeout(limit - start.elapsed().min(limit) + Duration::from_millis(500), wait).await {
                Ok(Ok(_)) | Err(_) => return,
                Ok(Err(_)) => tokio::time::sleep(Duration::from_millis(40)).await,
            }
        }
    }

    /// Open an address in a tab and wait until it can be read.
    pub(super) async fn go(&self, tab: &str, url: &str, limit: Duration) -> Result<(), String> {
        let start = Instant::now();
        self.watch.take_blocked(tab);
        let reply = tokio::time::timeout(limit, self.cdp.call("Page.navigate", json!({"url": url}), Some(tab)))
            .await
            .map_err(|_| format!("the page did not answer within {} seconds", limit.as_secs()))??;
        if let Some(error) = reply.get("errorText").and_then(Value::as_str) {
            if let Some((address, why)) = self.watch.take_blocked(tab) {
                return Err(format!("the page redirected to a blocked address, {address} ({why})"));
            }
            if error == "net::ERR_ABORTED" {
                return Err("this address is a download or gives no page; downloads are not allowed".into());
            }
            return Err(format!("page failed to load: {error}"));
        }
        trace("answer", start);
        self.ready(tab, limit.saturating_sub(start.elapsed()).max(Duration::from_secs(2))).await;
        trace("ready", start);
        self.landed(tab).await
    }

    /// Refuse a page that ended on a forbidden address, and leave it.
    pub(super) async fn landed(&self, tab: &str) -> Result<(), String> {
        let blocked = self.watch.take_blocked(tab);
        let tree = self.cdp.call("Page.getFrameTree", json!({}), Some(tab)).await?;
        let url = tree.pointer("/frameTree/frame/url").and_then(Value::as_str).unwrap_or("");
        let why = match check_url(url) {
            Ok(_) => return Ok(()),
            Err(_) if url.is_empty() || url == "about:blank" => return Ok(()),
            Err(why) => why,
        };
        let _ = self.cdp.call("Page.navigate", json!({"url": "about:blank"}), Some(tab)).await;
        Err(match blocked {
            Some((address, why)) => format!("the page led to a blocked address, {address} ({why})"),
            None if url.starts_with("chrome-error:") => "the page failed to load".into(),
            None => format!("the page led to a blocked address ({why})"),
        })
    }

    // ------------------------------------------------------------ reading

    /// Numbers stay the same while a page is open, and start again on a new page.
    pub(super) fn turn_page(&mut self, main: &Frame) {
        let page = format!("{} {} {}", main.session, main.world, self.watch.commits(&main.session));
        if self.page != page {
            self.page = page;
            self.epoch += 1;
            self.next = 1;
            self.marks.clear();
        }
    }

    /// Number search results; the next read starts new numbers.
    pub(super) fn number_addresses(&mut self, addresses: Vec<String>) {
        self.page.clear();
        self.marks = (1u64..).zip(addresses).map(|(n, url)| (n, Mark::Address(url))).collect();
    }

    /// Remember which frame the numbered elements are in.
    pub(super) fn take_marks(&mut self, frame: &Frame, page: &Value) -> Vec<Value> {
        self.next = page.get("next").and_then(Value::as_u64).unwrap_or(self.next).max(self.next);
        let items = page.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
        for item in &items {
            if let Some(n) = item.get("n").and_then(Value::as_u64) {
                self.marks.insert(n, Mark::Element(frame.clone()));
            }
        }
        items
    }

    /// The page as the model sees it: its main text (a part at a time) and its
    /// numbered elements.
    pub(super) async fn read(&mut self, what: Read) -> Result<String, String> {
        let tab = self.session_id()?;
        let main = self.main_frame(&tab).await?;
        self.turn_page(&main);
        let going_on = what.from.is_some_and(|n| n > 0);
        let options = |session: &Session, budget: usize, frame: bool| {
            json!({
                "epoch": session.epoch, "next": session.next, "find": what.find, "screen": what.screen,
                "budget": budget, "frame": frame,
            })
        };
        let mut request = options(self, if going_on { 0 } else { 1_300 }, false);
        let results = {
            let url = self.location().await.unwrap_or_default();
            search::is_results_page(&url) && what.find.is_empty() && !going_on
        };
        request["results"] = json!(results);
        let started = Instant::now();
        let page = self.kit(&main, &format!("read({request})")).await?;
        trace("read", started);
        let (url, title) = (text(&page, "url"), clip(&text(&page, "title"), 150));
        if !url.is_empty() && url != "about:blank" {
            check_url(&url).map_err(|why| format!("this page cannot be read: {why}"))?;
        }

        let mut head = format!("{}Title: {title}\nAddress: {}\n", self.note, clip(&url, 300));
        if self.tabs.len() > 1 {
            head.push_str(&format!("Tabs: {}\n", self.tab_list().await));
        }
        if page.get("challenge").and_then(Value::as_bool) == Some(true) {
            head.push_str(&format!("This page shows a bot check. {ASK_OWNER}.\n"));
        }
        if text(&page, "type") == "application/pdf" {
            head.push_str("This is a PDF, which the browser cannot read out. Ask the user for the file, or find a web page with the same content.\n");
        }
        if page.get("video").and_then(Value::as_bool) == Some(true) {
            head.push_str("This page has a video: use browser_video.\n");
        }

        let hits = search::hits(&page);
        if !hits.is_empty() {
            let mut out = format!("{head}\nSearch results (open one with browser_open n=N):\n");
            for (index, hit) in hits.iter().enumerate() {
                out.push_str(&format!("[{}] {}\n    {}\n    {}\n", index + 1, hit.title, clip(&hit.url, 120), hit.snippet));
            }
            self.number_addresses(hits.into_iter().map(|h| h.url).collect());
            return Ok(wrap_untrusted(&url, &out));
        }

        let mut body = text(&page, "text");
        let mut items = self.take_marks(&main, &page);
        let mut more = page.get("more").and_then(Value::as_u64).unwrap_or(0);
        for frame in self.loaded_frames(&tab).await {
            let room = 2_600usize.saturating_sub(element_lines(&items).chars().count()).min(900);
            let request = options(self, if going_on { 0 } else { room }, true);
            let Ok(inner) = self.kit(&frame, &format!("read({request})")).await else { continue };
            items.extend(self.take_marks(&frame, &inner));
            more += inner.get("more").and_then(Value::as_u64).unwrap_or(0);
            let said = text(&inner, "text");
            if !said.is_empty() {
                body.push_str(&format!("\n\n[Embedded frame: {}]\n{said}", clip(&text(&inner, "url"), 100)));
            }
        }

        if !what.find.is_empty() {
            let mut out = head;
            let lines = element_lines(&items);
            let places = excerpts(&body, &what.find, ROOM.saturating_sub(out.chars().count() + lines.chars().count() + 200));
            if places.is_empty() && lines.is_empty() {
                out.push_str(&format!("\n\"{}\" is not on this page.\n", clip(&what.find, 100)));
            }
            if !places.is_empty() {
                out.push_str(&format!("\nPlaces with \"{}\" (read on with from=N):\n{places}", clip(&what.find, 100)));
            }
            if !lines.is_empty() {
                out.push_str(&format!("\nElements with it:\n{lines}"));
            }
            return Ok(wrap_untrusted(&url, &out));
        }

        let popup = text(&page, "popup");
        if !popup.is_empty() && !going_on {
            head.push_str(&format!("\nA pop-up is open on the page:\n{popup}\n"));
        }
        let mut lines = String::new();
        if !items.is_empty() {
            lines = format!("\nElements (use them by number with browser_act):\n{}", element_lines(&items));
            if more > 0 {
                lines.push_str("(more: browser_open find=word)\n");
            }
        }
        let total = body.chars().count();
        let at = page.get("at").and_then(Value::as_u64).filter(|_| what.screen).unwrap_or(0) as usize;
        let from = what.from.unwrap_or(at).min(total);
        let room = ROOM.saturating_sub(head.chars().count() + lines.chars().count() + 100);
        let part: String = body.chars().skip(from).take(room).collect();
        let to = from + part.chars().count();
        let mut out = head;
        if total == 0 {
            out.push_str("\nThe page has no text. browser_look may show what is on it.\n");
        } else {
            out.push_str(&format!("\nText (characters {from}-{to} of {total}):\n{part}\n"));
        }
        if to < total {
            out.push_str(&format!("[More: browser_open from={to}]\n"));
        }
        out.push_str(&lines);
        Ok(wrap_untrusted(&url, &out))
    }

    async fn tab_list(&self) -> String {
        let titles = join_all(self.tabs.iter().map(|tab| {
            let params = json!({"expression": "document.title || location.href", "returnByValue": true});
            self.cdp.call("Runtime.evaluate", params, Some(&tab.session))
        }))
        .await;
        titles
            .iter()
            .enumerate()
            .map(|(index, reply)| {
                let title = reply.as_ref().ok().and_then(|r| r.pointer("/result/value").and_then(Value::as_str)).unwrap_or("");
                format!("{index} \"{}\"{}", clip(title, 40), if index == self.current { " (this one)" } else { "" })
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Whether the current page asks to prove that a person is there.
    pub(super) async fn is_challenge(&self) -> bool {
        let check = async {
            let frame = self.main_frame(&self.session_id()?).await?;
            self.kit(&frame, "challenge()").await
        };
        check.await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// The frames whose changes an action is measured by.
    pub(super) async fn all_frames(&self, tab: &str) -> Result<Vec<Frame>, String> {
        let mut frames = vec![self.main_frame(tab).await?];
        frames.extend(self.inner_frames(tab).await.0);
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_check_hosts_are_recognised() {
        assert!(is_check("https://challenges.cloudflare.com/turnstile/x"));
        assert!(is_check("https://www.google.com/recaptcha/api2/anchor"));
        assert!(is_check("https://newassets.hcaptcha.com/captcha"));
        assert!(!is_check("https://example.com/recaptcha-guide"));
    }

    #[test]
    fn excerpts_show_every_place_within_the_room() {
        let text = format!("{}Price: 20 euro{}PRICE again", "a ".repeat(400), " b".repeat(400));
        let found = excerpts(&text, "price", 2_000);
        assert_eq!(found.lines().count(), 2, "{found}");
        assert!(found.contains("(at 600)"));
        assert!(excerpts(&text, "price", 600).contains("more places"));
        assert!(excerpts(&text, "absent", 600).is_empty());
    }
}
