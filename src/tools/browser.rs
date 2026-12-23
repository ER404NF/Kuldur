//! What the model is told about the browser. The work is in `crate::browser`.
//! Every name starts with `browser_`, and every result holds page text, so all
//! of them are untrusted.

use serde_json::{Value, json};

use super::schema;

pub const TOOLS: &[&str] = &["browser_search", "browser_open", "browser_act", "browser_look", "browser_video"];

pub fn schemas() -> Vec<Value> {
    let string = || json!({"type":"string"});
    let integer = || json!({"type":"integer"});
    vec![
        schema(
            "browser_search",
            "Search the web: numbered results, and the useful part of the top pages (read = how many, 0-3).",
            json!({"query":string(), "read":integer()}),
            &["query"],
        ),
        schema(
            "browser_open",
            "Read a page: its text and numbered elements. Give url, or n of a link or result; neither reads the current page again. from continues a long page, find shows only places with a word, tab switches tabs.",
            json!({"url":string(), "n":integer(), "from":integer(), "find":string(), "tab":integer()}),
            &[],
        ),
        schema(
            "browser_act",
            "Use element n of the page; returns what changed. text: what to type, option to choose, key to press, or up/down to scroll. enter submits after typing.",
            json!({"action":{"type":"string", "enum":["click","type","choose","press","scroll","back","close_tab"]}, "n":integer(), "text":string(), "enter":{"type":"boolean"}}),
            &["action"],
        ),
        schema(
            "browser_look",
            "See the page with the vision model: layout, pictures, charts.",
            json!({"question":string()}),
            &[],
        ),
        schema(
            "browser_video",
            "The video on the page: its transcript, or watch (see and hear up to 90 seconds).",
            json!({"action":{"type":"string", "enum":["transcript","watch","play","pause","seek"]}, "seconds":{"type":"number"}, "from":integer()}),
            &["action"],
        ),
    ]
}
