//! Page errors of browser panes, for "Send page errors to the agent". A preview of an app an agent is
//! building often fails in the browser (an uncaught exception, a React error) while the agent's terminal
//! looks fine. The native browser view (`browser_view`, Windows) listens to two DevTools events,
//! `Runtime.exceptionThrown` and `Runtime.consoleAPICalled` (errors and failed asserts only), and keeps the
//! last few messages per pane here. The frontend takes them on demand and types them into the agent.
//!
//! Light by design: event-driven (nothing polls), at most 20 messages of at most 1,500 characters per pane,
//! repeats folded into one line with a count, the store dropped when the pane closes. A navigation (a reload
//! included) empties the pane's list: the errors always belong to the page on screen.

use std::collections::{HashMap, VecDeque};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;

const MAX_ERRORS: usize = 20;
const MAX_CHARS: usize = 1500;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    text: String,
    count: u32,
}

static ERRORS: Lazy<Mutex<HashMap<String, VecDeque<Entry>>>> = Lazy::new(Default::default);

/// Page text is untrusted and ends up typed into a terminal: every control character except a newline
/// (CR, ESC, Ctrl+C, ...) becomes a space, so nothing in it can act as a key.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\n' || !c.is_control() { c } else { ' ' }).collect()
}

fn clip(s: &str) -> String {
    let s = clean(s);
    let s = s.trim();
    match s.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn location(url: Option<&str>, line: Option<u64>) -> String {
    match (url.filter(|u| !u.is_empty()), line) {
        (Some(u), Some(l)) => format!(" ({u}:{})", l + 1),
        (Some(u), None) => format!(" ({u})"),
        _ => String::new(),
    }
}

/// One line for a DevTools event, or None when it is not an error (pure).
pub fn describe(event: &str, params: &str) -> Option<String> {
    let v: Value = serde_json::from_str(params).ok()?;
    match event {
        "Runtime.exceptionThrown" => {
            let d = v.get("exceptionDetails")?;
            let text = d
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| d.get("text").and_then(Value::as_str))
                .unwrap_or("Uncaught exception");
            let at = location(d.get("url").and_then(Value::as_str), d.get("lineNumber").and_then(Value::as_u64));
            Some(clip(&format!("{text}{at}")))
        }
        "Runtime.consoleAPICalled" => {
            let kind = v.get("type").and_then(Value::as_str)?;
            if kind != "error" && kind != "assert" {
                return None;
            }
            let parts: Vec<String> = v
                .get("args")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            x.get("value")
                                .map(|val| match val {
                                    Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                })
                                .or_else(|| x.get("description").and_then(Value::as_str).map(str::to_string))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let frame = v.pointer("/stackTrace/callFrames/0");
            let at = location(
                frame.and_then(|f| f.get("url")).and_then(Value::as_str),
                frame.and_then(|f| f.get("lineNumber")).and_then(Value::as_u64),
            );
            let text = if parts.is_empty() { "console.error".to_string() } else { parts.join(" ") };
            Some(clip(&format!("{text}{at}")))
        }
        _ => None,
    }
}

/// Keep an error line for a pane: a repeat of the last one only bumps its count.
pub fn push(pane: &str, text: String) {
    let mut all = ERRORS.lock();
    let list = all.entry(pane.to_string()).or_default();
    if let Some(last) = list.back_mut() {
        if last.text == text {
            last.count = last.count.saturating_add(1);
            return;
        }
    }
    if list.len() == MAX_ERRORS {
        list.pop_front();
    }
    list.push_back(Entry { text, count: 1 });
}

pub fn record(pane: &str, event: &str, params: &str) {
    if let Some(text) = describe(event, params) {
        push(pane, text);
    }
}

pub fn forget(pane: &str) {
    ERRORS.lock().remove(pane);
}

/// The pane's errors, oldest first ("(×3)" for repeats); `clear` empties the list.
pub fn take(pane: &str, clear: bool) -> Vec<String> {
    let mut all = ERRORS.lock();
    let out = all
        .get(pane)
        .map(|l| l.iter().map(|e| if e.count > 1 { format!("{} (×{})", e.text, e.count) } else { e.text.clone() }).collect())
        .unwrap_or_default();
    if clear {
        all.remove(pane);
    }
    out
}

#[tauri::command]
pub fn browser_page_errors(pane_id: String, clear: bool) -> Vec<String> {
    take(&pane_id, clear)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_exceptions_and_console_errors_only() {
        let ex = r#"{"exceptionDetails":{"text":"Uncaught","url":"http://localhost:3101/src/App.tsx","lineNumber":11,"exception":{"description":"TypeError: x is undefined\n    at App"}}}"#;
        assert_eq!(describe("Runtime.exceptionThrown", ex).unwrap(), "TypeError: x is undefined\n    at App (http://localhost:3101/src/App.tsx:12)");
        let err = r#"{"type":"error","args":[{"type":"string","value":"Warning: Each child"},{"type":"number","value":3}],"stackTrace":{"callFrames":[{"url":"http://x/a.js","lineNumber":0}]}}"#;
        assert_eq!(describe("Runtime.consoleAPICalled", err).unwrap(), "Warning: Each child 3 (http://x/a.js:1)");
        assert!(describe("Runtime.consoleAPICalled", r#"{"type":"log","args":[]}"#).is_none());
        assert!(describe("Runtime.consoleAPICalled", "not json").is_none());
        let evil = r#"{"type":"error","args":[{"type":"string","value":"a\rrm -rf /\u001b[A\u0003b"}]}"#;
        let line = describe("Runtime.consoleAPICalled", evil).unwrap();
        assert!(!line.chars().any(|c| c.is_control()), "no keys in page text: {line:?}");
        assert_eq!(describe("Runtime.exceptionThrown", &format!(r#"{{"exceptionDetails":{{"text":"{}"}}}}"#, "a".repeat(3000))).unwrap().chars().count(), MAX_CHARS + 1);
    }

    #[test]
    fn keeps_the_last_errors_and_folds_repeats() {
        let p = "pane-test-errors";
        forget(p);
        push(p, "a".into());
        push(p, "a".into());
        push(p, "b".into());
        assert_eq!(take(p, false), vec!["a (×2)", "b"]);
        for i in 0..30 {
            push(p, format!("e{i}"));
        }
        let all = take(p, true);
        assert_eq!(all.len(), MAX_ERRORS);
        assert_eq!(all.last().unwrap(), "e29");
        assert!(take(p, false).is_empty(), "cleared");
    }
}
