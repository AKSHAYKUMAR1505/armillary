//! Must fixes for the legacy $set.messages history entries, round 2 (review arm111-swe.md).
//!
//! Must 1: a message that a checkpoint left out and that a later entry or record names again stood
//! twice, once in the conversation and once beside it as taken back, and alternating checkpoints
//! blew the row count up again. The reader now remembers every taken-back id with its rows: a
//! returning entry takes its rows back out of taken back, a returning record becomes its row and
//! the superseded rows are cleared, so a message stands in one place and the row count follows the
//! number of real messages.
//!
//! Must 2: a checkpoint entry is the whole stored message, the way the writer's loader keeps it
//! (chatRecordingService.ts stores the checkpoint object itself). The reader now replaces the rows
//! the id has with the entry whole, always, so tokens, model, time and a tool call the entry does
//! not have are replaced too, and no older row brings old fields back.

mod common;

use common::*;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_archive::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

fn iso(t: i64) -> String {
    format!("2026-12-01T00:{:02}:{:02}.000Z", (t / 60) % 60, t % 60)
}

/// The archived `at` of a message written with `iso(t)` (epoch millis of 2026-12-01T00:00:00Z).
fn millis(t: i64) -> i64 {
    1_796_083_200_000 + t * 1000
}

fn header(sid: &str) -> Value {
    json!({
        "sessionId": sid, "projectHash": "abc",
        "startTime": iso(0), "lastUpdated": iso(0), "kind": "main"
    })
}

fn user(id: &str, t: i64, text: &str) -> Value {
    json!({"id": id, "timestamp": iso(t), "type": "user", "content": [{"text": text}]})
}

fn reply(id: &str, t: i64, text: &str, tin: u64, tout: u64) -> Value {
    json!({
        "id": id, "timestamp": iso(t), "type": "gemini", "content": text, "thoughts": [],
        "tokens": {"input": tin, "output": tout, "cached": 0, "thoughts": 0, "tool": 0, "total": tin + tout},
        "model": "gemini-3-pro"
    })
}

fn write_lines(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let content: String = lines.iter().map(|l| format!("{l}\n")).collect();
    fs::write(path, content).unwrap();
}

fn gemini_archive() -> Archive {
    let a = Archive::in_memory().unwrap();
    a.register_agent(&agent("gemini-cli")).unwrap();
    a
}

fn import_all(archive: &Archive, root: &Path, rev: u64) -> Vec<ImportOutcome> {
    let def = get_builtin_adapter("gemini-cli").unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        revision(b, rev);
    }
    batches.iter().map(|b| archive.import_batch(b).unwrap()).collect()
}

fn chat(root: &Path, sid: &str, lines: &[Value]) {
    write_lines(&root.join(format!("tmp/work/chats/session-{sid}.jsonl")), lines);
}

type Held = (String, Option<String>, String, Vec<String>, u64, u64);

fn read_held(archive: &Archive) -> Vec<Held> {
    let mut out = vec![];
    for s in archive.sessions_query(&SessionFilter::default()).unwrap().items {
        let mut words = vec![];
        for m in archive.session_messages(&s.id).unwrap() {
            for b in m.blocks {
                if let ContentBlock::Text { text } = b {
                    words.push(text);
                }
            }
        }
        out.push((
            s.native_id.unwrap_or_default(),
            s.native_parent_id,
            s.title.unwrap_or_default(),
            words,
            s.usage.input_tokens.unwrap_or(0),
            s.usage.output_tokens.unwrap_or(0),
        ));
    }
    out.sort();
    out
}

fn words_of(held: &[Held], native: &str) -> Vec<String> {
    held.iter().find(|h| h.0 == native).map(|h| h.3.clone()).unwrap_or_default()
}

fn tokens_of(held: &[Held], native: &str) -> (u64, u64) {
    held.iter().find(|h| h.0 == native).map(|h| (h.4, h.5)).unwrap_or((0, 0))
}

// Must 1, the review's small input: header, u1, u2 saying res_same, a checkpoint with only u1, u2
// again, then checkpoints alternating between [u1] and [u1,u2]. The old reader archived res_same
// once in the conversation and once in the taken-back session; the loader has u1,u2 once at the end.
#[test]
fn resurrected_message_stands_in_one_place_only() {
    let sid = "resA";
    let mut lines = vec![
        header(sid),
        user("u1", 1, "res_keep"),
        user("u2", 2, "res_same"),
        json!({"$set": {"messages": [user("u1", 1, "res_keep")]}}),
        user("u2", 3, "res_same"),
    ];
    for k in 0..6 {
        let msgs = if k % 2 == 0 {
            vec![user("u1", 1, "res_keep")]
        } else {
            vec![user("u1", 1, "res_keep"), user("u2", 3, "res_same")]
        };
        lines.push(json!({"$set": {"messages": msgs, "lastUpdated": iso(4)}}));
    }
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "nothing is left beside the conversation: {held:?}");
    assert_eq!(words_of(&held, sid), vec!["res_keep", "res_same"]);
    assert_eq!(archive.search("res_same", &SearchFilter::default()).unwrap().len(), 1, "res_same once");
    assert_eq!(archive.search("res_keep", &SearchFilter::default()).unwrap().len(), 1, "res_keep once");
}

// Must 1 at scale, the review's input: 200 valid checkpoints alternating between two disjoint sets
// of 2,000 writer-shaped messages each, 41,969,135 bytes, below the 64 MiB source byte limit. The
// old reader added 2,000 rows per checkpoint (about 400,201 rows) and the batch was refused; the
// fixed reader keeps the rows of the real messages and revives the returning set.
#[test]
fn alternating_checkpoints_do_not_expand_returning_messages() {
    const TARGET_BYTES: usize = 41_969_135;
    let sid = "altA";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("tmp/work/chats/session-{sid}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    let set = |prefix: &str| -> Vec<Value> {
        (0..2_000)
            .map(|n| {
                json!({
                    "id": format!("{prefix}{n}"),
                    "timestamp": iso(n as i64),
                    "type": if n % 2 == 0 { "user" } else { "gemini" },
                    "content": [{"text": format!("{prefix}_{n}")}]
                })
            })
            .collect()
    };
    let a = set("a");
    let b = set("b");
    let line = |msgs: &Vec<Value>, pad: usize| -> String {
        let mut set = json!({"$set": {"messages": msgs, "lastUpdated": iso(0)}});
        if pad > 0 {
            set["$set"]["pad"] = Value::String("x".repeat(pad));
        }
        format!("{set}\n")
    };
    let pick = |k: usize| if k % 2 == 0 { &a } else { &b };
    let base: Vec<usize> = (0..200).map(|k| line(pick(k), 0).len()).collect();
    let header_len = format!("{}\n", header(sid)).len();
    let deficit = TARGET_BYTES - header_len - base.iter().sum::<usize>();
    // A pad key adds ,"pad":"" (9 bytes) plus its string to a line.
    let per = deficit / 200;
    assert!(per > 9, "deficit {deficit} too small to distribute over 200 lines");
    let mut pads: Vec<usize> = vec![per - 9; 200];
    let mut rest = deficit - 200 * per;
    for p in pads.iter_mut() {
        if rest == 0 {
            break;
        }
        *p += 1;
        rest -= 1;
    }
    let mut file = format!("{}\n", header(sid));
    for k in 0..200 {
        file.push_str(&line(pick(k), pads[k]));
    }
    assert_eq!(file.len(), TARGET_BYTES);
    assert!(file.len() as u64 <= 64 * 1024 * 1024);
    fs::write(&path, &file).unwrap();

    let archive = gemini_archive();
    let start = Instant::now();
    let outcomes = import_all(&archive, dir.path(), 1);
    let elapsed = start.elapsed();
    assert!(outcomes.iter().all(|o| o.applied), "the batch must not be refused: {outcomes:?}");

    let held = read_held(&archive);
    assert_eq!(held.len(), 2, "the conversation and the set that left it: {held:?}");
    let expected_b: Vec<String> = (0..2_000).map(|n| format!("b_{n}")).collect();
    let expected_a: Vec<String> = (0..2_000).map(|n| format!("a_{n}")).collect();
    assert_eq!(words_of(&held, sid), expected_b, "the last checkpoint's set is the conversation");
    let back = format!("{sid}#taken-back");
    assert_eq!(words_of(&held, &back), expected_a, "the set that left is kept apart, once");
    for w in ["a_0", "a_1999", "b_0", "b_1999"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
    let high_water_kib = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmHWM:")
                    .and_then(|v| v.trim().strip_suffix("kB"))
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        });
    eprintln!(
        "42 MB alternating proof: bytes={TARGET_BYTES}, elapsed={elapsed:?}, process_high_water_kib={high_water_kib:?}"
    );
    assert!(elapsed.as_secs() < 60, "read took too long: {elapsed:?}");
}

// Must 2, the review's first input: a reply saying meta_same with 10 input and 1 output token, then
// a checkpoint restating the same words with 99 input and 9 output tokens, another model and another
// time. The writer's loader keeps the checkpoint object; the old reader kept the earlier fields
// because the words did not change.
#[test]
fn checkpoint_same_words_still_replaces_record_metadata() {
    let sid = "metaA";
    let lines = vec![
        header(sid),
        reply("a1", 1, "meta_same", 10, 1),
        json!({"$set": {"messages": [
            json!({
                "id": "a1", "timestamp": iso(2), "type": "gemini", "content": "meta_same",
                "tokens": {"input": 99, "output": 9, "cached": 0, "thoughts": 0, "tool": 0, "total": 108},
                "model": "gemini-3-flash"
            })
        ]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["meta_same"]);
    assert_eq!(tokens_of(&held, sid), (99, 9), "the checkpoint's tokens replace the old count");
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    assert_eq!(sessions[0].model.as_deref(), Some("gemini-3-flash"), "the checkpoint's model wins");
    let messages = archive.session_messages(&sessions[0].id).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].at, Some(millis(2)), "the checkpoint's time wins");
    assert_eq!(archive.search("meta_same", &SearchFilter::default()).unwrap().len(), 1);
}

// Must 2, the review's second input: a reply with a read_file tool call, then a checkpoint entry for
// the same id with the same empty content and no toolCalls key. The writer's loader has no tool call
// in that message; the old reader left the old toolCalls array in place, so the archived message
// still contained the call and its result.
#[test]
fn checkpoint_without_toolcalls_removes_the_old_tool_call() {
    let sid = "toolA";
    let mut called = reply("a1", 1, "", 10, 1);
    called["toolCalls"] = json!([{
        "id": "t1", "name": "read_file", "args": {"file_path": "a.rs"},
        "status": "success", "timestamp": iso(1), "result": [{"output": "sky"}]
    }]);
    let lines = vec![
        header(sid),
        user("u1", 1, "tool_keep"),
        called,
        json!({"$set": {"messages": [
            user("u1", 1, "tool_keep"),
            json!({"id": "a1", "timestamp": iso(2), "type": "gemini", "content": ""})
        ]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(words_of(&held, sid), vec!["tool_keep"], "{held:?}");
    for s in archive.sessions_query(&SessionFilter::default()).unwrap().items {
        for m in archive.session_messages(&s.id).unwrap() {
            for b in m.blocks {
                match b {
                    ContentBlock::ToolCall { call_id, name, .. } => {
                        panic!("old tool call survived: {call_id} {name}")
                    }
                    ContentBlock::ToolResult { call_id, .. } => {
                        panic!("old tool result survived: {call_id}")
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(archive.search("sky", &SearchFilter::default()).unwrap().len(), 0, "the old result is gone");
}

// --- Independent loader for the fuzz comparison ---
//
// A small direct copy of what Gemini CLI's loader does (chatRecordingService.ts,
// createJsonlRecordAccumulator), now with whole message objects: a message map keyed by id plus an
// order list. A message record appends or replaces the whole object (position stays); a $set.messages
// checkpoint clears the map and rebuilds it in array order (a repeated id keeps its first position
// and its last value); a $rewindTo drops the named message and everything after it.

#[derive(Clone, Default, PartialEq)]
struct LMsg {
    role: String,
    words: String,
    calls: Vec<String>,
    t: i64,
    tin: u64,
    tout: u64,
    tokens: bool,
    model: String,
}

fn load_msg(m: &Value) -> LMsg {
    let role = m["type"].as_str().unwrap_or_default().to_owned();
    let words = extract_words(m);
    let calls = m["toolCalls"]
        .as_array()
        .map(|a| a.iter().filter_map(|c| c["id"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let ts = m["timestamp"].as_str().unwrap_or("2026-12-01T00:00:00.000Z");
    let t = ts[14..16].parse::<i64>().unwrap_or(0) * 60 + ts[17..19].parse::<i64>().unwrap_or(0);
    let tokens = m["tokens"].is_object();
    let tin = m["tokens"]["input"].as_u64().unwrap_or(0);
    let tout = m["tokens"]["output"].as_u64().unwrap_or(0);
    let model = m["model"].as_str().unwrap_or_default().to_owned();
    LMsg { role, words, calls, t, tin, tout, tokens, model }
}

fn extract_words(m: &Value) -> String {
    let content = &m["content"];
    let parts: Vec<&Value> = match content.as_array() {
        Some(arr) => arr.iter().collect(),
        None => vec![content],
    };
    let mut words = String::new();
    for part in parts {
        if part["thought"] == true {
            continue;
        }
        if let Some(s) = part.as_str() {
            words.push_str(s);
        } else if let Some(s) = part["text"].as_str() {
            words.push_str(s);
        }
    }
    words.trim().to_owned()
}

#[derive(Default)]
struct IndependentLoader {
    map: HashMap<String, LMsg>,
    order: Vec<String>,
}

impl IndependentLoader {
    fn apply_record(&mut self, record: &Value) {
        if let Some(msgs) = record["$set"]["messages"].as_array() {
            self.map.clear();
            self.order.clear();
            for m in msgs {
                let Some(id) = m["id"].as_str() else { continue };
                if !self.map.contains_key(id) {
                    self.order.push(id.to_owned());
                }
                self.map.insert(id.to_owned(), load_msg(m));
            }
        } else if let Some(id) = record["$rewindTo"].as_str() {
            if let Some(pos) = self.order.iter().position(|x| x == id) {
                let removed: Vec<String> = self.order.drain(pos..).collect();
                for rid in removed {
                    self.map.remove(&rid);
                }
            }
        } else if let Some(id) = record["id"].as_str() {
            if !self.map.contains_key(id) {
                self.order.push(id.to_owned());
            }
            self.map.insert(id.to_owned(), load_msg(record));
        }
    }

    /// Ids whose object would be archived as a message (the engine skips rows without blocks).
    fn archivable(&self) -> Vec<&String> {
        self.order
            .iter()
            .filter(|id| {
                let m = &self.map[*id];
                !m.words.is_empty() || !m.calls.is_empty()
            })
            .collect()
    }
}

fn build_msg(id: &str, m: &LMsg) -> Value {
    let mut v = json!({"id": id, "timestamp": iso(m.t), "type": m.role});
    if m.role == "user" {
        v["content"] = json!([{"text": m.words}]);
    } else {
        v["content"] = json!(m.words);
    }
    if m.tokens {
        v["tokens"] = json!({"input": m.tin, "output": m.tout});
    }
    if !m.model.is_empty() {
        v["model"] = json!(m.model);
    }
    if !m.calls.is_empty() {
        v["toolCalls"] = Value::Array(
            m.calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c, "name": "read_file", "args": {"file_path": format!("{c}.rs")},
                        "status": "success", "timestamp": iso(m.t), "result": [{"output": "sky"}]
                    })
                })
                .collect(),
        );
    }
    v
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// 4,000 random histories compared against the independent loader for whole messages: order, role,
// words, tool calls, time, tokens and model, with ids that leave and return many times and rewinds
// in between, and exactly one place for each id archive-wide.
#[test]
fn fuzz_whole_messages_returning_ids_and_rewinds() {
    const SEEDS: u64 = 2_000;
    const STEPS: u64 = 40;
    let mut failures = 0;

    for seed in 0..SEEDS {
        for variant in 0..2u64 {
            let mut rng = Rng::new(seed * 2 + variant + 1);
            let sid = format!("fz{seed}_{variant}");
            let mut lines: Vec<Value> = vec![header(&sid)];
            let mut loader = IndependentLoader::default();
            let mut used: Vec<String> = Vec::new();
            let mut next_id = 0u64;
            let mut step = 0i64;

            for _ in 0..STEPS {
                step += 1;
                let choice = rng.below(10);
                match choice {
                    0..=2 => {
                        // Append a message with a fresh id.
                        let id = format!("m{next_id}");
                        next_id += 1;
                        used.push(id.clone());
                        let msg = random_msg(&mut rng, &id, step, seed, variant);
                        lines.push(msg.clone());
                        loader.apply_record(&msg);
                    }
                    3 => {
                        // Append a message whose id returns after an absence, if there is one.
                        let absent: Vec<String> =
                            used.iter().filter(|id| !loader.map.contains_key(*id)).cloned().collect();
                        let id = if absent.is_empty() {
                            let id = format!("m{next_id}");
                            next_id += 1;
                            used.push(id.clone());
                            id
                        } else {
                            absent[rng.below(absent.len() as u64) as usize].clone()
                        };
                        let msg = random_msg(&mut rng, &id, step, seed, variant);
                        lines.push(msg.clone());
                        loader.apply_record(&msg);
                    }
                    4..=6 => {
                        // Checkpoint: restate a random subset of the live ids, shuffled, each entry
                        // the loader's object for the id, possibly mutated in any field.
                        if loader.order.is_empty() {
                            continue;
                        }
                        let mut members = loader.order.clone();
                        for i in (1..members.len()).rev() {
                            let j = rng.below((i + 1) as u64) as usize;
                            members.swap(i, j);
                        }
                        if rng.below(3) == 0 && members.len() > 1 {
                            let keep = 1 + rng.below((members.len() - 1) as u64) as usize;
                            members.truncate(keep);
                        }
                        let msgs: Vec<Value> = members
                            .iter()
                            .map(|id| {
                                let mut m = loader.map[id].clone();
                                mutate(&mut rng, id, &mut m, step, seed, variant);
                                build_msg(id, &m)
                            })
                            .collect();
                        let ck = json!({"$set": {"messages": msgs, "lastUpdated": iso(step)}});
                        lines.push(ck.clone());
                        loader.apply_record(&ck);
                    }
                    7 => {
                        // Rewind to a random live id.
                        if loader.order.is_empty() {
                            continue;
                        }
                        let target = loader.order[rng.below(loader.order.len() as u64) as usize].clone();
                        let rw = json!({"$rewindTo": target});
                        lines.push(rw.clone());
                        loader.apply_record(&rw);
                    }
                    _ => {
                        let meta = json!({"$set": {"lastUpdated": iso(step)}});
                        lines.push(meta.clone());
                        loader.apply_record(&meta);
                    }
                }
            }

            let dir = tempfile::tempdir().unwrap();
            chat(dir.path(), &sid, &lines);
            let archive = gemini_archive();
            let outcomes = import_all(&archive, dir.path(), 1);
            if !outcomes.iter().all(|o| o.applied) {
                eprintln!("seed {seed} variant {variant}: import not applied: {outcomes:?}");
                failures += 1;
                continue;
            }

            // The conversation, message by message, against the loader's whole objects.
            let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
            let conv = sessions.iter().find(|s| s.native_id.as_deref() == Some(sid.as_str()));
            let Some(conv) = conv else {
                eprintln!("seed {seed} variant {variant}: no conversation session");
                failures += 1;
                continue;
            };
            let messages = archive.session_messages(&conv.id).unwrap();
            let expected_ids = loader.archivable();
            let got: Vec<(String, String, Vec<String>, Vec<String>, Vec<String>, Option<i64>)> = messages
                .iter()
                .map(|m| {
                    let mut texts = vec![];
                    let mut calls = vec![];
                    let mut results = vec![];
                    for b in &m.blocks {
                        match b {
                            ContentBlock::Text { text } => texts.push(text.clone()),
                            ContentBlock::ToolCall { call_id, .. } => calls.push(call_id.clone()),
                            ContentBlock::ToolResult { call_id, .. } => results.push(call_id.clone()),
                            _ => {}
                        }
                    }
                    (
                        m.native_id.clone().unwrap_or_default(),
                        m.role.clone(),
                        texts,
                        calls,
                        results,
                        m.at,
                    )
                })
                .collect();
            let want: Vec<(String, String, Vec<String>, Vec<String>, Vec<String>, Option<i64>)> = expected_ids
                .iter()
                .map(|id| {
                    let m = &loader.map[*id];
                    let role = match m.role.as_str() {
                        "user" => "user".to_owned(),
                        "gemini" => "assistant".to_owned(),
                        other => other.to_owned(),
                    };
                    let texts = if m.words.is_empty() { vec![] } else { vec![m.words.clone()] };
                    (
                        id.to_string(),
                        role,
                        texts,
                        m.calls.clone(),
                        m.calls.clone(),
                        Some(millis(m.t)),
                    )
                })
                .collect();
            if got != want {
                eprintln!("seed {seed} variant {variant}: message mismatch\n  got: {got:?}\n  want: {want:?}");
                failures += 1;
                continue;
            }
            // Session tokens: the sum of the latest objects' counts, each id once.
            let (tin, tout) = expected_ids.iter().fold((0u64, 0u64), |(a, b), id| {
                let m = &loader.map[*id];
                if m.tokens {
                    (a + m.tin, b + m.tout)
                } else {
                    (a, b)
                }
            });
            if conv.usage.input_tokens.unwrap_or(0) != tin || conv.usage.output_tokens.unwrap_or(0) != tout {
                eprintln!(
                    "seed {seed} variant {variant}: tokens {:?} != ({tin}, {tout})",
                    (conv.usage.input_tokens, conv.usage.output_tokens)
                );
                failures += 1;
                continue;
            }
            // Session model: the first live gemini message with a model, in conversation order.
            let want_model = expected_ids.iter().find_map(|id| {
                let m = &loader.map[*id];
                (m.role == "gemini" && !m.model.is_empty()).then(|| m.model.clone())
            });
            if conv.model != want_model {
                eprintln!("seed {seed} variant {variant}: model {:?} != {want_model:?}", conv.model);
                failures += 1;
                continue;
            }
            // Exactly one place for each id and each word, archive-wide.
            let all: Vec<orrery_archive::Message> = sessions
                .iter()
                .flat_map(|s| archive.session_messages(&s.id).unwrap())
                .collect();
            for id in expected_ids {
                let n = all.iter().filter(|m| m.native_id.as_deref() == Some(id.as_str())).count();
                if n != 1 {
                    eprintln!("seed {seed} variant {variant}: id {id} in {n} places");
                    failures += 1;
                }
                let w = &loader.map[id].words;
                if !w.is_empty() {
                    let c = archive.search(w, &SearchFilter::default()).unwrap().len();
                    if c != 1 {
                        eprintln!("seed {seed} variant {variant}: word {w:?} found {c} times");
                        failures += 1;
                    }
                }
            }
        }
    }
    assert_eq!(failures, 0, "{failures} fuzz failures out of {} histories", SEEDS * 2);
}

fn random_msg(rng: &mut Rng, id: &str, step: i64, seed: u64, variant: u64) -> Value {
    let mut m = LMsg {
        role: if rng.below(2) == 0 { "user".into() } else { "gemini".into() },
        words: format!("w{seed}_{variant}_{id}_{step}"),
        calls: vec![],
        t: step,
        tin: 0,
        tout: 0,
        tokens: false,
        model: String::new(),
    };
    if m.role == "gemini" {
        if rng.below(2) == 0 {
            m.tokens = true;
            m.tin = 10 + rng.below(50);
            m.tout = 1 + rng.below(9);
        }
        if rng.below(2) == 0 {
            m.model = format!("gemini-{}", rng.below(3));
        }
        if rng.below(3) == 0 {
            m.calls = vec![format!("t{seed}_{variant}_{id}")];
        }
    }
    build_msg(id, &m)
}

fn mutate(rng: &mut Rng, _id: &str, m: &mut LMsg, step: i64, seed: u64, variant: u64) {
    if rng.below(10) < 3 {
        m.words = format!("{}_c{step}", m.words);
    }
    if rng.below(10) == 0 {
        // A blockless object: no words, no calls, no tokens, no model, so it never decides a
        // session field the comparison checks.
        m.words = String::new();
        m.calls = vec![];
        m.tokens = false;
        m.model = String::new();
    }
    if rng.below(10) < 3 {
        m.t = step;
    }
    if rng.below(10) < 3 {
        m.tokens = true;
        m.tin = 10 + rng.below(90);
        m.tout = 1 + rng.below(9);
    } else if rng.below(10) == 0 {
        m.tokens = false;
    }
    if rng.below(10) < 2 {
        m.model = format!("gemini-x{seed}_{variant}");
    } else if rng.below(10) == 0 {
        m.model = String::new();
    }
    match rng.below(10) {
        0 | 1 => m.calls = vec![format!("tc{seed}_{variant}_{step}")],
        2 => m.calls = vec![],
        _ => {}
    }
    // A blockless object carries no field the comparison checks: the engine archives no message
    // for it, and it must not decide the session model or tokens either.
    if m.words.is_empty() && m.calls.is_empty() {
        m.tokens = false;
        m.model = String::new();
    }
}
