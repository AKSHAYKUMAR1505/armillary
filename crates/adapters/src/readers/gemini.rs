//! Gemini CLI only appends to a chat, also when messages are taken out of it, and replays the file to load it
//! (createJsonlRecordAccumulator in packages/core/src/services/chatRecordingService.ts).
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// What chatCompressionService.ts puts after the summary and before the messages that it keeps.
const SUMMARY_TAKEN: &str = "Got it. Thanks for the additional context!";
/// What it can write in a copy for a reply that had only thoughts (historyHardening.ts), and for a picture.
const NO_REPLY: &str = "[The previous response was interrupted before it completed.]";
const NO_PICTURE: &str = "[Binary content omitted from previous turn to conserve memory]";

/// A message that Gemini CLI still works with. A changed one has several records.
struct Turn {
    id: String,
    records: Vec<usize>,
    /// The record that had this id first.
    since: usize,
    /// By the user or the model, or none for a note of the program, which is never part of a turn.
    by: Option<bool>,
    said: Said,
}
#[derive(Default)]
struct Said {
    words: String,
    /// The ids of the tools that were called or that answered.
    calls: Vec<String>,
    /// Whether it says nothing, or has only thoughts. The copies leave such a turn out.
    nothing: bool,
}

/// Names the parent of a subagent's chat, and tells which records were taken back.
pub(crate) fn project(rows: &mut Vec<Value>, path: &str) -> Vec<bool> {
    name_parent(rows, path);
    let mut gone = vec![false; rows.len()];
    let mut live: Vec<Turn> = Vec::new();
    let mut places = HashMap::new();
    // Turns that left the conversation (a checkpoint did not restate them, or a rewind took them
    // back), remembered with their rows. A message that returns takes its row back instead of
    // receiving another one beside the old, so it stands in one place only.
    let mut absent: HashMap<String, Turn> = HashMap::new();
    let mut last_patch = 0;
    let mut checkpointed = false;
    let mut i = 0;
    while i < rows.len() {
        if let Some(id) = rows[i]["$rewindTo"].as_str() {
            if let Some(&at) = places.get(id) {
                for turn in live.drain(at..) {
                    turn.records.iter().for_each(|r| gone[*r] = true);
                    absent.insert(turn.id.clone(), turn);
                }
                places = places_of(&live);
            }
        } else if rows[i]["$patch"].is_object() {
            let patch = rows[i]["$patch"].take();
            if apply(&patch, rows, &mut live, &places, last_patch, &mut gone) {
                places = places_of(&live);
            }
            last_patch = i;
        } else if rows[i]["$set"]["messages"].is_array() {
            // A legacy full-history checkpoint (chatRecordingTypes.ts marks $set.messages deprecated).
            // The writer clears the message list and rebuilds it from the checkpoint
            // (chatRecordingService.ts, "Checkpoint: clear and rebuild"), so a turn it does not
            // restate leaves the conversation; we keep it apart as taken back, like a rewind.
            let messages = rows[i]["$set"].as_object_mut().and_then(|set| set.remove("messages"));
            let Some(Value::Array(messages)) = messages else {
                i += 1;
                continue;
            };
            checkpointed = true;
            let msgs: Vec<Value> = messages.into_iter().filter(|m| m["id"].is_string()).collect();
            // JavaScript Map semantics: a repeated id keeps its first position and its last value.
            let mut checkpoint: Vec<(String, Said, Option<bool>, Value)> = Vec::with_capacity(msgs.len());
            let mut checkpoint_places: HashMap<String, usize> = HashMap::new();
            for m in &msgs {
                let id = m["id"].as_str().unwrap_or_default().to_owned();
                let by = match m["type"].as_str() {
                    Some("user") => Some(true),
                    Some("gemini") => Some(false),
                    _ => None,
                };
                let entry = (id.clone(), said(&m["content"], &m["toolCalls"]), by, m.clone());
                if let Some(&at) = checkpoint_places.get(&id) {
                    checkpoint[at] = entry;
                } else {
                    checkpoint_places.insert(id, checkpoint.len());
                    checkpoint.push(entry);
                }
            }
            // What the checkpoint does not restate leaves the conversation; its id and rows stay
            // remembered, so a later entry or record that names it again takes them back instead of
            // standing beside them.
            let restated: HashSet<&str> = checkpoint.iter().map(|(id, _, _, _)| id.as_str()).collect();
            let mut kept = HashMap::with_capacity(live.len());
            for turn in live.drain(..) {
                if restated.contains(turn.id.as_str()) {
                    kept.insert(turn.id.clone(), turn);
                } else {
                    turn.records.iter().for_each(|r| gone[*r] = true);
                    absent.insert(turn.id.clone(), turn);
                }
            }
            // The writer rebuilds its message map in the checkpoint's order, and what follows (a
            // rewind above all) goes by that order, so live takes it too. An entry is the whole
            // stored message, the way the writer's loader keeps it (chatRecordingService.ts stores
            // the checkpoint object itself): it replaces the rows the id has with every field, also
            // the ones a comparison of words would not look at, and a key the entry does not have
            // clears the old value. A returning id takes its rows back out of taken back. Only an
            // id with no row left gets a new one, so the number of rows follows the number of real
            // messages, not the size of the checkpoints.
            let mut ordered: Vec<Turn> = Vec::with_capacity(checkpoint.len());
            let mut fresh: Vec<Value> = Vec::new();
            let mut fresh_at: Vec<usize> = Vec::new();
            for (id, ck_said, by, m) in checkpoint {
                match kept.remove(&id).or_else(|| absent.remove(&id)) {
                    Some(mut turn) if !turn.records.is_empty() => {
                        let first = turn.records[0];
                        gone[first] = false;
                        rows[first] = m;
                        for &r in &turn.records[1..] {
                            gone[r] = false;
                            let entry = rows[first].clone();
                            rows[r] = entry;
                        }
                        turn.said = ck_said;
                        turn.by = by;
                        ordered.push(turn);
                    }
                    Some(mut turn) => {
                        // Compression moved its rows to the copies; the entry gets a row of its own.
                        turn.said = ck_said;
                        turn.by = by;
                        turn.since = 0;
                        fresh_at.push(ordered.len());
                        ordered.push(turn);
                        fresh.push(m);
                    }
                    None => {
                        fresh_at.push(ordered.len());
                        ordered.push(Turn { id, records: vec![], since: 0, by, said: ck_said });
                        fresh.push(m);
                    }
                }
            }
            live = ordered;
            // Only an id with no row left gets a row of its own, spliced where the checkpoint
            // stands. Restated and returning ids keep the rows they already had, so the number of
            // rows follows the number of real messages, not the size of the checkpoints.
            if !fresh.is_empty() {
                let at = i + 1;
                gone.splice(at..at, vec![false; fresh.len()]);
                rows.splice(at..at, fresh);
                for (n, &turn) in fresh_at.iter().enumerate() {
                    live[turn].records = vec![at + n];
                    live[turn].since = at + n;
                }
                i += fresh_at.len();
            }
            places = places_of(&live);
        } else if let Some(id) = rows[i]["id"].as_str().map(str::to_owned) {
            let by = match rows[i]["type"].as_str() {
                Some("user") => Some(true),
                Some("gemini") => Some(false),
                _ => None,
            };
            let said = said(&rows[i]["content"], &rows[i]["toolCalls"]);
            if let Some(&at) = places.get(id.as_str()) {
                live[at].records.push(i);
                live[at].said = said;
            } else if let Some(mut turn) = absent.remove(id.as_str()) {
                // The message returns after an absence. The writer's loader takes it as a new
                // insertion at the end, so this row is its row now; the rows it had are superseded
                // and must not stand beside it as taken back.
                for r in turn.records.drain(..) {
                    rows[r] = Value::Null;
                }
                turn.records = vec![i];
                turn.since = i;
                turn.by = by;
                turn.said = said;
                places.insert(id.clone(), live.len());
                live.push(turn);
            } else {
                places.insert(id.clone(), live.len());
                live.push(Turn { id, records: vec![i], since: i, by, said });
            }
        }
        i += 1;
    }
    // The writer rebuilds its message map in each checkpoint's order, and normalization keeps a
    // repeated message where it began (engine.rs, "A message that is in the file again stays where
    // it began"). So the rows of the live turns are placed in the order the last checkpoint (and
    // what follows it) gives them, ahead of the rows that were taken back, which keep their own
    // order. Non-message rows (header, $set, $patch, $rewindTo) keep their relative order too.
    // Record numbers move with their rows; the archive compares readings by generation and
    // revision, not by these numbers. Files without a legacy checkpoint keep their original rows.
    if checkpointed {
        let mut row_key: HashMap<usize, (usize, usize)> = HashMap::new();
        for (t, turn) in live.iter().enumerate() {
            for (r, &record) in turn.records.iter().enumerate() {
                row_key.insert(record, (t, r));
            }
        }
        let mut other: Vec<usize> = Vec::new();
        let mut front: Vec<usize> = Vec::new();
        let mut back: Vec<usize> = Vec::new();
        for j in 0..rows.len() {
            if gone[j] {
                back.push(j);
            } else if row_key.contains_key(&j) {
                front.push(j);
            } else {
                other.push(j);
            }
        }
        front.sort_by_key(|&j| row_key[&j]);
        let mut order = Vec::with_capacity(rows.len());
        order.extend(other);
        order.extend(front);
        order.extend(back);
        let mut new_rows: Vec<Value> = Vec::with_capacity(rows.len());
        let mut new_gone: Vec<bool> = Vec::with_capacity(gone.len());
        let mut new_place: HashMap<usize, usize> = HashMap::with_capacity(rows.len());
        for (new, &old) in order.iter().enumerate() {
            new_place.insert(old, new);
            new_rows.push(rows[old].take());
            new_gone.push(gone[old]);
        }
        *rows = new_rows;
        gone = new_gone;
        for turn in &mut live {
            for r in &mut turn.records {
                *r = new_place[r];
            }
            turn.since = new_place.get(&turn.since).copied().unwrap_or(turn.since);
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

fn said(content: &Value, tools: &Value) -> Said {
    let one = std::slice::from_ref(content);
    let parts = content.as_array().map_or(one, Vec::as_slice);
    let mut said = Said { nothing: true, ..Said::default() };
    for part in parts.iter().filter(|p| p["thought"] != true) {
        let words = part.as_str().or_else(|| part["text"].as_str()).unwrap_or_default();
        if words != NO_PICTURE && words != NO_REPLY {
            said.words.push_str(words);
        }
        said.nothing &= part.is_null() || words == NO_REPLY || (words.is_empty() && (part.is_string() || part["text"].is_string()));
        let call = ["functionCall", "functionResponse"].iter().find_map(|kind| part[kind]["id"].as_str());
        said.calls.extend(call.map(str::to_owned));
    }
    if let Some(tools) = tools.as_array().filter(|t| !t.is_empty()) {
        said.calls = tools.iter().filter_map(|t| t["id"].as_str().map(str::to_owned)).collect();
        said.nothing = false;
    }
    said.words = said.words.trim().to_owned();
    said
}

/// The words to compare. Gemini CLI saves a reply without invisible characters and HTML comments, but copies it
/// with them (geminiChat.ts). Joined turns can have other spaces between them.
fn bare(by: Option<bool>, words: &str) -> String {
    let mut words = words.to_owned();
    if by == Some(false) {
        words.retain(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}'));
        // What is left around a comment can be one too. A reply has no hundred of them inside each other.
        for _ in 0..100 {
            let mut rest = words.as_str();
            let mut kept = String::with_capacity(rest.len());
            while let Some((before, after)) = rest.split_once("<!--").and_then(|(b, a)| Some((b, a.split_once("-->")?.1))) {
                kept.push_str(before);
                rest = after;
            }
            if rest.len() == words.len() {
                break;
            }
            kept.push_str(rest);
            words = kept;
        }
    }
    words.retain(|c| !c.is_whitespace());
    words
}

/// A patch says how the messages for the model differ from the file now. It takes back the last turns if nothing
/// comes after them. Otherwise the program made room: it left out old messages for a summary, or old results of
/// tools for a note. The user still sees those, so they stay as they were written. Gives whether messages left.
fn apply(
    patch: &Value,
    rows: &mut [Value],
    live: &mut Vec<Turn>,
    places: &HashMap<String, usize>,
    last_patch: usize,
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
            let mut now = said(content, &Value::Null);
            let (a, b) = (bare(turn.by, &turn.said.words), bare(turn.by, &now.words));
            summarized |= !a.contains(&b) && !b.contains(&a);
            if now.calls.is_empty() && !turn.said.calls.is_empty() {
                now.calls = std::mem::take(&mut turn.said.calls);
                now.nothing = false;
            }
            turn.said = now;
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
        t.by == Some(true) && ["/", "?", "<session_context>", "<hook_context>"].iter().any(|s| t.said.words.starts_with(s))
    };
    if let Some(first) = live.iter().position(|t| t.by.is_some() && out(t) && !skipped(t)) {
        if !summarized && live[first..].iter().all(|t| t.by.is_none() || out(t)) {
            live[first..].iter().filter(|t| out(t)).flat_map(|t| &t.records).for_each(|r| gone[*r] = true);
        } else {
            drop_copies(rows, live, &removed, last_patch);
        }
    }
    live.retain(|t| !removed.contains(&t.id));
    let order: HashMap<_, _> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i + 1)).collect();
    live.sort_by_key(|t| order.get(t.id.as_str()).copied().unwrap_or(0));
    true
}

/// After a summary the last messages are written once more under new ids, all since the last patch. The first
/// record of each is the one to keep, and it goes by the new id from here on. Nothing is left out unless the copies
/// are the end of the chat, turn by turn.
fn drop_copies(rows: &mut [Value], live: &mut [Turn], removed: &HashSet<String>, last_patch: usize) {
    let new = |t: &Turn| t.since > last_patch && !removed.contains(&t.id);
    let Some(taken) = live.iter().position(|t| new(t) && t.said.words == SUMMARY_TAKEN) else { return };
    let mut old = joined(live, (0..taken).filter(|i| removed.contains(&live[*i].id)));
    let copies = joined(live, (taken + 1..live.len()).filter(|i| new(&live[*i])));
    let Some(start) = old.len().checked_sub(copies.len()) else { return };
    let mut old = old.split_off(start);
    let same = |a: &Joined, b: &Joined| (a.by, &a.words, &a.calls) == (b.by, &b.words, &b.calls);
    // The copies can begin with a prompt that is joined here with the answer of a tool before it, because the
    // note between the two counts as nothing.
    if let (Some(a), Some(b)) = (old.first_mut(), copies.first()) {
        let mut later = (1..a.turns.len()).filter(|n| !same(a, b) && live[a.turns[n - 1]].said.nothing);
        if let Some(rest) = later.find_map(|n| joined(live, a.turns[n..].iter().copied()).into_iter().next().filter(|g| same(g, b))) {
            *a = rest;
        }
    }
    if !old.iter().zip(&copies).all(|(a, b)| same(a, b)) {
        return;
    }
    for (old, copy) in old.iter().zip(&copies) {
        // One copy can stand for several turns. It goes by the first of them then.
        let one_each = old.turns.len() == copy.turns.len();
        let mut first: Vec<Vec<usize>> = vec![vec![]; copy.turns.len()];
        for (n, turn) in old.turns.iter().enumerate() {
            first[if one_each { n } else { 0 }].append(&mut live[*turn].records);
        }
        for (turn, first) in copy.turns.iter().zip(first) {
            for record in std::mem::replace(&mut live[*turn].records, first) {
                rows[record] = Value::Null;
            }
        }
    }
}

/// Turns of one side in a row.
struct Joined {
    by: Option<bool>,
    words: String,
    calls: Vec<String>,
    turns: Vec<usize>,
}
/// The turns as the copies have them: Gemini CLI makes one of those that follow each other from the same side, such
/// as what the editor shows and the prompt (coalesceConsecutiveRoles in geminiChat.ts).
fn joined(live: &[Turn], which: impl Iterator<Item = usize>) -> Vec<Joined> {
    let mut all: Vec<Joined> = Vec::new();
    for i in which.filter(|i| live[*i].by.is_some()) {
        let Turn { by, said, .. } = &live[i];
        match all.last_mut() {
            Some(last) if said.nothing || last.by == *by => {
                last.words += &bare(*by, &said.words);
                last.calls.extend_from_slice(&said.calls);
                last.turns.push(i);
            }
            _ => all.push(Joined { by: *by, words: bare(*by, &said.words), calls: said.calls.clone(), turns: vec![i] }),
        }
    }
    all
}
