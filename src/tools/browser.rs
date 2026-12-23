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
            "Search the web. Returns numbered results and the useful part of the top pages (read: how many, 0-3, default 2).",
            json!({"query":string(), "read":integer()}),
            &["query"],
        ),
        schema(
            "browser_open",
            "Open a url, or link or result number n: returns the main text and numbered elements. With neither, reads the current page again. from=N continues a long page, find=word shows only the places with it, tab=N switches tabs.",
            json!({"url":string(), "n":integer(), "from":integer(), "find":string(), "tab":integer()}),
            &[],
        ),
        schema(
            "browser_act",
            "Use element n of the current page; returns what changed. text: what to type, the option to choose, the key to press, or up/down to scroll. enter=true submits after typing.",
            json!({"action":{"type":"string", "enum":["click","type","choose","press","scroll","back","close_tab"]}, "n":integer(), "text":string(), "enter":{"type":"boolean"}}),
            &["action"],
        ),
        schema(
            "browser_look",
            "See the current page with the vision model: layout, pictures, charts.",
            json!({"question":string()}),
            &[],
        ),
        schema(
            "browser_video",
            "The video on the current page: transcript (captions), watch (see and hear the next seconds, up to 90), play, pause, seek (to seconds) or info.",
            json!({"action":{"type":"string", "enum":["transcript","watch","play","pause","seek","info"]}, "seconds":{"type":"number"}, "from":integer()}),
            &["action"],
        ),
    ]
}
