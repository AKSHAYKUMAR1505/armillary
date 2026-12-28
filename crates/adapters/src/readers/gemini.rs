//! Gemini CLI only appends to a chat, also when messages are taken out of it, and replays the file to load it
//! (createJsonlRecordAccumulator in packages/core/src/services/chatRecordingService.ts).
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// What chatCompressionService.ts puts after the summary and before the messages that it keeps.
const SUMMARY_TAKEN: &str = "Got it. Thanks for the additional context!";

/// A message that Gemini CLI still works with. A changed one has several records.
struct Turn {
    id: String,
    records: Vec<usize>,
    /// By the user or the model, or none for a note of the program, which is never part of a turn.
    by: Option<bool>,
    words: String,
}

/// Names the parent of a subagent's chat, and tells which records were taken back.
pub(crate) fn project(rows: &mut [Value], path: &str) -> Vec<bool> {
    name_parent(rows, path);
    let mut gone = vec![false; rows.len()];
    let mut live: Vec<Turn> = Vec::new();
    let mut places = HashMap::new();
    for i in 0..rows.len() {
        if let Some(id) = rows[i]["$rewindTo"].as_str() {
            if let Some(&at) = places.get(id) {
                live.drain(at..).flat_map(|t| t.records).for_each(|r| gone[r] = true);
                places = places_of(&live);
            }
        } else if rows[i]["$patch"].is_object() {
            let patch = rows[i]["$patch"].take();
            if apply(&patch, rows, &mut live, &places, &mut gone) {
                places = places_of(&live);
            }
        } else if let Some(id) = rows[i]["id"].as_str() {
            let by = match rows[i]["type"].as_str() {
                Some("user") => Some(true),
                Some("gemini") => Some(false),
                _ => None,
            };
            let words = words(&rows[i]["content"]);
            if let Some(&at) = places.get(id) {
                live[at].records.push(i);
                live[at].words = words;
            } else {
                places.insert(id.to_owned(), live.len());
                live.push(Turn { id: id.to_owned(), records: vec![i], by, words });
            }
        }
    }
    gone
}

/// A subagent's chat is in a folder named after the session that started it, and does not name it itself.
fn name_parent(rows: &mut [Value], path: &str) {
    let mut folders = path.rsplit('/').skip(1);
    if let (Some(parent), Some("chats")) = (folders.next(), folders.next()) {
        if let Some(header) = rows.iter_mut().find(|r| r["sessionId"].is_string()) {
            header["parentSessionId"] = parent.into();
        }
    }
}

fn places_of(live: &[Turn]) -> HashMap<String, usize> {
    live.iter().enumerate().map(|(i, t)| (t.id.clone(), i)).collect()
}

fn words(content: &Value) -> String {
    let part = |p: &Value| match p {
        Value::String(text) => text.clone(),
        p if p["thought"] == true => String::new(),
        p => p["text"].as_str().unwrap_or_default().to_owned(),
    };
    let text = match content {
        Value::Array(parts) => parts.iter().map(part).collect(),
        one => part(one),
    };
    text.trim().to_owned()
}

/// A patch says how the messages for the model differ from the file now. It takes back the last turns if nothing
/// comes after them. Otherwise the program made room: it left out old messages for a summary, or old results of
/// tools for a note. The user still sees those, so they stay as they were written. Gives whether messages left.
fn apply(
    patch: &Value,
    rows: &mut [Value],
    live: &mut Vec<Turn>,
    places: &HashMap<String, usize>,
    gone: &mut [bool],
) -> bool {
    let ids = |list: &Value| -> Vec<String> {
        list.as_array().into_iter().flatten().filter_map(|id| id.as_str().map(str::to_owned)).collect()
    };
    // A subagent writes its summary over the first messages, under their ids.
    let mut summarized = false;
    for update in std::iter::once(patch).chain(patch["updates"].as_array().into_iter().flatten()) {
        let turn = update["id"].as_str().and_then(|id| places.get(id)).map(|at| &mut live[*at]);
        if let (Some(turn), Some(content)) = (turn, update.get("content")) {
            let now = words(content);
            summarized |= !now.contains(&turn.words) && !turn.words.contains(&now);
            turn.words = now;
        }
    }
    let removed: HashSet<_> = ids(&patch["removeIds"]).into_iter().filter(|id| places.contains_key(id)).collect();
    let order = ids(&patch["orderIds"]);
    if removed.is_empty() && order.is_empty() {
        return false;
    }
    let out = |t: &Turn| removed.contains(&t.id);
    // A prompt that looks like a command is only skipped when a chat is resumed (isIgnoredUserContent).
    let skipped = |t: &Turn| {
        t.by == Some(true) && ["/", "?", "<session_context>", "<hook_context>"].iter().any(|s| t.words.starts_with(s))
    };
    if let Some(first) = live.iter().position(|t| t.by.is_some() && out(t) && !skipped(t)) {
        if !summarized && live[first..].iter().all(|t| t.by.is_none() || out(t)) {
            live[first..].iter().filter(|t| out(t)).flat_map(|t| &t.records).for_each(|r| gone[*r] = true);
        } else {
            drop_copies(rows, live, &removed);
        }
    }
    live.retain(|t| !removed.contains(&t.id));
    let order: HashMap<_, _> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i + 1)).collect();
    live.sort_by_key(|t| order.get(t.id.as_str()).copied().unwrap_or(0));
    true
}

/// After a summary the last messages are written once more under new ids. The first record of each is the one to
/// keep, and it goes by the new id from here on.
fn drop_copies(rows: &mut [Value], live: &mut [Turn], removed: &HashSet<String>) {
    let (old, new): (Vec<_>, Vec<_>) =
        (0..live.len()).filter(|i| live[*i].by.is_some()).partition(|i| removed.contains(&live[*i].id));
    let Some(taken) = new.iter().rposition(|i| live[*i].words == SUMMARY_TAKEN) else { return };
    let copies = &new[taken + 1..];
    let Some(old) = old.len().checked_sub(copies.len()).map(|start| &old[start..]) else { return };
    let same = |(a, b): (&usize, &usize)| {
        a < b && live[*a].by == live[*b].by && live[*a].words == live[*b].words
    };
    if !old.iter().zip(copies).all(same) {
        return;
    }
    for (old, copy) in old.iter().zip(copies) {
        let first = std::mem::take(&mut live[*old].records);
        for record in std::mem::replace(&mut live[*copy].records, first) {
            rows[record] = Value::Null;
        }
    }
}
