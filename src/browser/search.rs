//! Web search: results from one engine, another one when it refuses, and the
//! top pages read side by side in hidden tabs.

use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{Session, clip, encode_query, step, tabs, wrap_untrusted};
use crate::events::EmitFn;

/// An engine that refused is left alone this long.
const REST: Duration = Duration::from_secs(600);
/// Characters for the results and the pages read with them.
const ROOM: usize = 5_300;
const PAGE_TIME: Duration = Duration::from_secs(9);

#[derive(Clone)]
pub(super) struct Engine {
    pub name: &'static str,
    /// The address a query is added to.
    pub address: String,
}

static ENGINES: LazyLock<Mutex<Vec<Engine>>> = LazyLock::new(|| {
    Mutex::new(
        [
            ("DuckDuckGo", "https://html.duckduckgo.com/html/?q="),
            ("Bing", "https://www.bing.com/search?q="),
            ("Mojeek", "https://www.mojeek.com/search?q="),
        ]
        .map(|(name, address)| Engine { name, address: address.into() })
        .into(),
    )
});
static BLOCKED: Mutex<Vec<(&'static str, Instant)>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(super) fn use_engines(engines: Vec<Engine>) {
    *ENGINES.lock().unwrap() = engines;
}

pub(super) fn forget_blocks() {
    if let Ok(mut blocked) = BLOCKED.lock() {
        blocked.clear();
    }
}

fn resting(name: &str) -> bool {
    BLOCKED.lock().is_ok_and(|b| b.iter().any(|(n, at)| *n == name && at.elapsed() < REST))
}

fn engines() -> Vec<Engine> {
    ENGINES.lock().map(|e| e.clone()).unwrap_or_default()
}

/// Whether this address is a results page Kuldur knows how to read.
pub(super) fn is_results_page(url: &str) -> bool {
    engines().iter().any(|e| url.starts_with(e.address.trim_end_matches("q=")))
}

pub(super) struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub(super) fn hits(page: &Value) -> Vec<Hit> {
    let rows = page.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
    rows.iter()
        .map(|row| {
            let get = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("").to_string();
            Hit { title: get("title"), url: get("url"), snippet: get("snippet") }
        })
        .filter(|hit| super::check_url(&hit.url).is_ok())
        .collect()
}

/// The part of a text that says most about the query: (start, part), in characters.
pub(super) fn useful_part(text: &str, query: &str, room: usize) -> (usize, String) {
    let total = text.chars().count();
    if total <= room {
        return (0, text.to_string());
    }
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2)
        .map(str::to_string)
        .collect();
    // Lines with their start and how many different words of the query they hold.
    let mut lines = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        let low = line.to_lowercase();
        let found: Vec<bool> = words.iter().map(|w| low.contains(w.as_str())).collect();
        lines.push((at, line.chars().count(), found));
        at += line.chars().count() + 1;
    }
    let mut best = (0, f64::MIN);
    for (index, (start, _, _)) in lines.iter().enumerate() {
        let mut score = 0.0;
        let mut seen = vec![0u32; words.len()];
        for (_, _, found) in lines[index..].iter().take_while(|(s, len, _)| s + len <= start + room) {
            for (count, hit) in seen.iter_mut().zip(found) {
                *count += u32::from(*hit);
            }
        }
        for count in seen {
            // A second mention says less than the first one of another word.
            score += (1.0 + f64::from(count)).ln() * if count > 0 { 1.5 } else { 1.0 };
        }
        // The beginning of an article usually sums it up.
        if *start == 0 {
            score += 1.0;
        }
        if score > best.1 + 0.25 {
            best = (*start, score);
        }
    }
    (best.0, text.chars().skip(best.0).take(room).collect())
}

struct Page {
    title: String,
    url: String,
    text: String,
}

impl Session {
    /// Search, and read the top pages at the same time.
    pub(super) async fn search(&mut self, query: &str, read: usize, emit: &mut Option<&mut EmitFn<'_>>) -> Result<String, String> {
        let all = engines();
        let mut order: Vec<Engine> = all.iter().filter(|e| !resting(e.name)).cloned().collect();
        if order.is_empty() {
            order = all;
        }
        let mut refused: Vec<String> = Vec::new();
        let mut wall = None;
        let mut found = None;
        for engine in order {
            let address = format!("{}{}", engine.address, encode_query(query));
            let problem = match self.results(&address).await {
                Ok((hits, _)) if !hits.is_empty() => {
                    found = Some((engine, hits));
                    break;
                }
                Ok((_, true)) => {
                    if let Ok(mut blocked) = BLOCKED.lock() {
                        blocked.push((engine.name, Instant::now()));
                    }
                    wall.get_or_insert(address);
                    "asked for a bot check"
                }
                Ok(_) => "gave no results",
                Err(error) => {
                    step(emit, "search", engine.name, &error);
                    "did not load"
                }
            };
            step(emit, "search", &format!("{} {problem}; trying another search engine", engine.name), "");
            refused.push(format!("{} {problem}", engine.name));
        }
        let Some((engine, hits)) = found else {
            let what = refused.join(", ");
            let Some(address) = wall else {
                return Err(format!("no search results ({what}). Try other words, or open a page you know with browser_open"));
            };
            // Leave the check on the screen, where the owner can answer it.
            let tab = self.session_id()?;
            let _ = self.go(&tab, &address, Duration::from_secs(10)).await;
            return Err(format!("search is not possible now ({what}). {}", super::page::ASK_OWNER));
        };

        let wanted: Vec<&Hit> = hits.iter().filter(|h| !h.url.to_ascii_lowercase().ends_with(".pdf")).take(read).collect();
        let pages = join_all(wanted.iter().map(|hit| self.read_aside(&hit.url))).await;

        let mut out = String::new();
        if !refused.is_empty() {
            out.push_str(&format!("{}, so these results are from {}.\n", refused.join(", "), engine.name));
        }
        out.push_str(&format!("Results for \"{}\" (open one with browser_open n=N):\n", clip(query, 120)));
        for (index, hit) in hits.iter().take(if read == 0 { 8 } else { 6 }).enumerate() {
            let taken = wanted.iter().any(|w| w.url == hit.url);
            out.push_str(&format!("[{}] {}\n    {}\n", index + 1, hit.title, clip(&hit.url, 120)));
            if !taken && !hit.snippet.is_empty() {
                out.push_str(&format!("    {}\n", clip(&hit.snippet, if read == 0 { 160 } else { 110 })));
            }
        }
        let good = pages.iter().filter(|p| p.is_ok()).count().max(1);
        let room = ROOM.saturating_sub(out.chars().count() + 230 * wanted.len()) / good;
        for (hit, page) in wanted.iter().zip(&pages) {
            let n = hits.iter().position(|h| h.url == hit.url).unwrap_or(0) + 1;
            match page {
                Ok(page) => {
                    let (from, part) = useful_part(&page.text, query, room);
                    let (to, total) = (from + part.chars().count(), page.text.chars().count());
                    out.push_str(&format!("\n--- Page [{n}] {} (characters {from}-{to} of {total})\n{part}\n", clip(&page.title, 80)));
                    if to < total {
                        out.push_str(&format!("[More: browser_open n={n} from={to}]\n"));
                    }
                    step(emit, "read", &page.url, &part);
                }
                Err(error) => {
                    out.push_str(&format!("\n--- Page [{n}] could not be read: {}\n", clip(error, 150)));
                    step(emit, "read", &hit.url, error);
                }
            }
        }
        self.number_addresses(hits.into_iter().map(|h| h.url).collect());
        Ok(wrap_untrusted(&format!("a web search with {}", engine.name), &out))
    }

    /// Open a results page: its results, and whether it shows a bot check instead.
    async fn results(&mut self, address: &str) -> Result<(Vec<Hit>, bool), String> {
        let tab = self.session_id()?;
        self.go(&tab, address, Duration::from_secs(10)).await?;
        let mut page = Value::Null;
        // Some engines fill the list in after the page has loaded.
        for _ in 0..5 {
            page = self.kit(&self.main_frame(&tab).await?, "read({results:true})").await?;
            if !hits(&page).is_empty() || page.get("challenge").and_then(Value::as_bool) == Some(true) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok((hits(&page), page.get("challenge").and_then(Value::as_bool) == Some(true)))
    }

    /// Read a page in a hidden tab, next to the one on the screen.
    async fn read_aside(&self, url: &str) -> Result<Page, String> {
        let tab = tabs::create(&self.cdp, &self.watch, &self.setup, true).await?;
        let work = async {
            self.go(&tab.session, url, PAGE_TIME).await?;
            let frame = self.main_frame(&tab.session).await?;
            let page = self.kit(&frame, "read({})").await?;
            let get = |key: &str| page.get(key).and_then(Value::as_str).unwrap_or("").to_string();
            if page.get("challenge").and_then(Value::as_bool) == Some(true) {
                return Err("it asks for a bot check".to_string());
            }
            if get("text").trim().is_empty() {
                return Err("it has no text".to_string());
            }
            Ok(Page { title: get("title"), url: get("url"), text: get("text") })
        };
        let page = tokio::time::timeout(PAGE_TIME + Duration::from_secs(2), work)
            .await
            .unwrap_or_else(|_| Err("it did not load in time".into()));
        let _ = self.cdp.call("Target.closeTarget", json!({"targetId": tab.target}), None).await;
        page
    }
}

#[cfg(test)]
mod tests {
    use super::useful_part;

    #[test]
    fn the_useful_part_is_where_the_query_is_answered() {
        let filler = "Nothing of interest is said in this line at all.\n".repeat(60);
        let text = format!("Intro line.\n{filler}Ownership moves when a value is assigned.\nBorrowing keeps ownership.\n{filler}");
        let (from, part) = useful_part(&text, "rust ownership borrowing", 400);
        assert!(from > 1_000 && part.contains("Ownership moves") && part.contains("Borrowing"), "{from}: {part}");
        assert_eq!(part.chars().count(), 400);
        let (from, part) = useful_part(&text, "something else entirely missing", 400);
        assert!(from == 0 && part.starts_with("Intro"));
        assert_eq!(useful_part("short", "x", 400), (0, "short".into()));
    }
}
