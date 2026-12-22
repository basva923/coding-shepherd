//! Steps of a trace as a page gets them: without their long texts.
//!
//! Nearly all of a trace is what tools were given and what they printed, and
//! a page shows none of that until someone opens the step. So a page is sent
//! the start of a long text, with `cut: true` on the event, and asks for the
//! event itself (`GET …/events?after=<seq - 1>&limit=1`) when the step is
//! opened. What is stored, searched and read by Shepherd is always whole.

use serde_json::{Map, Value};
use shepherd_protocol::{Event, kind};
use std::borrow::Cow;

/// A step with less text than this is sent as it is.
const LARGE: usize = 4096;
/// What is left of a long text: enough for the line that sums the step up.
const KEPT: usize = 1024;

/// The id of a command the user ran (`!command`) starts with this. What it
/// printed is on screen without being opened, so it is never cut.
pub const SHELL: &str = "sh";

fn start(text: &str) -> &str {
    &text[..text.floor_char_boundary(KEPT)]
}

/// About how much text there is in a value, counted no further than `LARGE`.
fn size(value: &Value) -> usize {
    let sum = |sizes: &mut dyn Iterator<Item = usize>| {
        let mut total = 0;
        for size in sizes {
            total += size + 4;
            if total > LARGE {
                break;
            }
        }
        total
    };
    match value {
        Value::String(text) => text.len(),
        Value::Array(list) => sum(&mut list.iter().map(size)),
        Value::Object(map) => sum(&mut map.iter().map(|(key, value)| key.len() + size(value))),
        _ => 8,
    }
}

/// The arguments a step can be summed up by: short ones, and how long texts
/// start. Long lists and objects are left out.
fn arguments(args: &Value) -> Value {
    let Value::Object(args) = args else {
        return args.as_str().map_or(Value::Null, |text| start(text).into());
    };
    let mut kept = Map::new();
    let mut room = LARGE;
    for (key, value) in args {
        let value = match value {
            Value::String(text) => start(text).into(),
            other if size(other) <= KEPT => other.clone(),
            _ => continue,
        };
        // However many there are.
        let Some(left) = room.checked_sub(key.len() + size(&value)) else { break };
        room = left;
        kept.insert(key.clone(), value);
    }
    Value::Object(kept)
}

/// An event as a page gets it.
pub fn brief(event: &Event) -> Cow<'_, Event> {
    let texts: &[&str] = match event.kind.as_str() {
        kind::TOOL_START => &["args"],
        kind::TOOL_END => &["output", "error"],
        _ => return Cow::Borrowed(event),
    };
    let Value::Object(data) = &event.data else { return Cow::Borrowed(event) };
    let users = data.get("id").and_then(Value::as_str).and_then(|id| id.strip_prefix(SHELL)).is_some_and(|rest| rest.starts_with('_'));
    if users || texts.iter().filter_map(|key| data.get(*key)).map(size).sum::<usize>() <= LARGE {
        return Cow::Borrowed(event);
    }
    // Built anew rather than cloned and cut: the point is not to copy the text.
    let mut kept = Map::new();
    for (key, value) in data {
        let value = match value {
            Value::String(text) if texts.contains(&key.as_str()) => start(text).into(),
            value if key == "args" => arguments(value),
            value => value.clone(),
        };
        kept.insert(key.clone(), value);
    }
    kept.insert("cut".into(), true.into());
    Cow::Owned(Event { seq: event.seq, ts: event.ts, kind: event.kind.clone(), data: Value::Object(kept) })
}

pub fn brief_all(events: &[Event]) -> Vec<Cow<'_, Event>> {
    events.iter().map(brief).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, data: Value) -> Event {
        Event { seq: 7, ts: 1, kind: kind.into(), data }
    }

    #[test]
    fn a_long_output_is_cut_and_says_so() {
        let output = "é".repeat(LARGE);
        let whole = event(kind::TOOL_END, json!({"id": "call_1", "ok": true, "output": output, "exit_code": 0, "images": [{"id": "a"}]}));
        let sent = brief(&whole);
        assert_eq!((sent.seq, sent.data["cut"].as_bool(), sent.data["exit_code"].as_i64()), (7, Some(true), Some(0)));
        // Cut between two characters, never inside one.
        assert_eq!(sent.data["output"].as_str().unwrap(), "é".repeat(KEPT / 2));
        assert_eq!(sent.data["images"], whole.data["images"]);
    }

    #[test]
    fn what_is_short_or_shown_at_once_is_sent_as_it_is() {
        let long = "x".repeat(LARGE * 10);
        for whole in [
            event(kind::TOOL_END, json!({"id": "call_1", "ok": true, "output": "x".repeat(LARGE)})),
            event(kind::TOOL_START, json!({"id": "call_1", "name": "bash", "args": {"command": "ls"}})),
            // The user's own command, and what is read without being opened.
            event(kind::TOOL_END, json!({"id": "sh_1abc", "ok": true, "output": long})),
            event(kind::ASSISTANT, json!({"id": "m", "text": long})),
            event(kind::TOOL_END, json!("not an object")),
        ] {
            assert!(matches!(brief(&whole), Cow::Borrowed(_)), "{}", whole.data.to_string().len());
        }
    }

    #[test]
    fn long_arguments_keep_what_sums_the_step_up() {
        let whole = event(
            kind::TOOL_START,
            json!({"id": "c", "name": "edit", "args": {"path": "src/a.rs", "new_str": "y".repeat(100_000), "edits": vec!["z".repeat(100); 100], "line": 4}}),
        );
        let sent = brief(&whole);
        assert_eq!(sent.data["args"]["path"], "src/a.rs");
        assert_eq!(sent.data["args"]["line"], 4);
        assert_eq!(sent.data["args"]["new_str"].as_str().unwrap().len(), KEPT);
        assert!(sent.data["args"].get("edits").is_none());
        // Thousands of small ones are bounded as well.
        let many: Map<String, Value> = (0..5000).map(|i| (format!("key{i}"), "v".into())).collect();
        let sent = brief(&event(kind::TOOL_START, json!({"id": "c", "name": "t", "args": many}))).into_owned();
        assert!(sent.data.to_string().len() < LARGE * 3);
        // Arguments that are one long text.
        let sent = brief(&event(kind::TOOL_START, json!({"id": "c", "name": "t", "args": "p".repeat(LARGE * 2)}))).into_owned();
        assert_eq!(sent.data["args"].as_str().unwrap().len(), KEPT);
    }
}
