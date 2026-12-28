//! Must fixes for legacy $set.messages checkpoints: the checkpoint's order is the archived order,
//! and many long checkpoints do not explode the row count.
//!
//! Must 1 (review arm105-swe.md): a checkpoint that changes message order must be archived in the
//! checkpoint order, the way Gemini CLI's loader does (messagesMap.clear() then rebuild in array
//! order, chatRecordingService.ts). The old reader spliced the checkpoint messages after the $set
//! row, and normalization keeps a repeated message where it began, so the old append order won.
//!
//! Must 2 (review arm105-swe.md): a 53 MB file of 200 checkpoints of 2,000 messages each was
//! refused whole ("too many records") because every checkpoint message was spliced in as a row.
//! The fix splices only turns named for the first time; a restated turn keeps its rows. Corrected
//! on night 28: a restated turn keeps its rows whole, because a checkpoint entry can hold a masked
//! copy of the message and must not overwrite the words the file already holds.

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

// Must 1: a checkpoint that changes the order is archived in the checkpoint's order, the way
// Gemini CLI's loader rebuilds its message map in array order (chatRecordingService.ts,
// "Checkpoint: clear and rebuild"). The old reader archived the append order instead.
#[test]
fn changed_checkpoint_order_is_the_writers_order() {
    let sid = "ordA";
    // Appended order u1,a1,u2,a2; the checkpoint restates them as u2,a2,u1,a1.
    let lines = vec![
        header(sid),
        user("u1", 1, "ord_u1"),
        reply("a1", 2, "ord_a1", 10, 1),
        user("u2", 3, "ord_u2"),
        reply("a2", 4, "ord_a2", 20, 2),
        json!({"$set": {"messages": [
            user("u2", 3, "ord_u2"),
            reply("a2", 4, "ord_a2", 20, 2),
            user("u1", 1, "ord_u1"),
            reply("a1", 2, "ord_a1", 10, 1),
        ]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "nothing left the conversation: {held:?}");
    assert_eq!(
        words_of(&held, sid),
        vec!["ord_u2", "ord_a2", "ord_u1", "ord_a1"],
        "the checkpoint's order is the archived order, not the append order"
    );
    for w in ["ord_u1", "ord_a1", "ord_u2", "ord_a2"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
}

// Must 1, with a message appended after the checkpoint: the checkpoint order holds for what it
// restates, and the appended message follows.
#[test]
fn changed_checkpoint_order_then_append() {
    let sid = "ordB";
    let lines = vec![
        header(sid),
        user("u1", 1, "ordB_u1"),
        reply("a1", 2, "ordB_a1", 10, 1),
        user("u2", 3, "ordB_u2"),
        reply("a2", 4, "ordB_a2", 20, 2),
        json!({"$set": {"messages": [
            user("u2", 3, "ordB_u2"),
            reply("a2", 4, "ordB_a2", 20, 2),
            user("u1", 1, "ordB_u1"),
            reply("a1", 2, "ordB_a1", 10, 1),
        ]}}),
        user("u3", 5, "ordB_u3"),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        words_of(&held, sid),
        vec!["ordB_u2", "ordB_a2", "ordB_u1", "ordB_a1", "ordB_u3"]
    );
}

// Must 1, with a rewind after the checkpoint: the rewind goes by the checkpoint's order, the way
// the writer's rewindTo goes by its rebuilt message map.
#[test]
fn changed_checkpoint_order_then_rewind() {
    let sid = "ordC";
    let lines = vec![
        header(sid),
        user("u1", 1, "ordC_u1"),
        reply("a1", 2, "ordC_a1", 10, 1),
        user("u2", 3, "ordC_u2"),
        reply("a2", 4, "ordC_a2", 20, 2),
        json!({"$set": {"messages": [
            user("u2", 3, "ordC_u2"),
            reply("a2", 4, "ordC_a2", 20, 2),
            user("u1", 1, "ordC_u1"),
            reply("a1", 2, "ordC_a1", 10, 1),
        ]}}),
        // The writer's map is now [u2,a2,u1,a1]; a rewind to a2 takes back a2, u1 and a1.
        json!({"$rewindTo": "a2"}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["ordC_u2"]);
    let back = format!("{sid}#taken-back");
    assert_eq!(words_of(&held, &back), vec!["ordC_u1", "ordC_a1", "ordC_a2"]);
}

// Files without a legacy checkpoint keep their original record numbers, including when the writer
// interleaves metadata-only $set records after every message.
#[test]
fn metadata_only_set_records_keep_ordinary_message_sequence_numbers() {
    let sid = "seqA";
    let lines = vec![
        header(sid),
        user("m1", 1, "seq_m1"),
        json!({"$set": {"lastUpdated": iso(1)}}),
        reply("m2", 2, "seq_m2", 10, 1),
        json!({"$set": {"lastUpdated": iso(2)}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    assert_eq!(sessions.len(), 1);
    let messages = archive.session_messages(&sessions[0].id).unwrap();
    assert_eq!(messages.iter().map(|m| m.seq).collect::<Vec<_>>(), vec![2, 4]);
    assert_eq!(words_of(&read_held(&archive), sid), vec!["seq_m1", "seq_m2"]);
}

// Must 2: a valid long checkpointed chat is read, not refused. The review's proof input was
// 53,413,735 bytes with 200 checkpoints of 2,000 small writer-shaped messages each. The old reader
// spliced every checkpoint message into rows (about 400,000) and normalization refused the batch
// at MAX_SOURCE_RECORDS (250,000). The fix splices only turns named for the first time.
#[test]
fn two_hundred_checkpoints_of_two_thousand_messages() {
    const TARGET_BYTES: usize = 53_413_735;
    let sid = "bigA";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("tmp/work/chats/session-{sid}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    let messages: Vec<Value> = (0..2_000)
        .map(|n| {
            json!({
                "id": format!("m{n}"),
                "timestamp": iso(n),
                "type": if n % 2 == 0 { "user" } else { "gemini" },
                "content": [{"text": format!("big_{n}")}]
            })
        })
        .collect();
    let checkpoint = format!(
        "{}\n",
        json!({"$set": {"messages": messages, "lastUpdated": iso(0)}})
    );
    let body = checkpoint.repeat(200);
    let plain_header = format!("{}\n", header(sid));
    // JSON adds ,"padding":"" around the padding string. Padding the header keeps all 200
    // checkpoint entries identical and puts the input at the review's exact byte count.
    let padding = TARGET_BYTES
        .checked_sub(body.len() + plain_header.len() + 13)
        .expect("the checkpoint body must fit below the target size");
    let mut padded_header = header(sid);
    padded_header["padding"] = Value::String("x".repeat(padding));
    let file = format!("{}\n{}", padded_header, body);
    assert_eq!(file.len(), TARGET_BYTES);
    assert!(file.len() as u64 <= 64 * 1024 * 1024);
    fs::write(&path, &file).unwrap();

    let archive = gemini_archive();
    let start = Instant::now();
    let outcomes = import_all(&archive, dir.path(), 1);
    let elapsed = start.elapsed();

    assert!(
        outcomes.iter().all(|o| o.applied),
        "the batch must not be refused: {outcomes:?}"
    );
    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "one conversation: {held:?}");
    let words = words_of(&held, sid);
    assert_eq!(words.len(), 2_000, "all 2,000 messages archived once, got {}", words.len());
    assert_eq!(words[0], "big_0");
    assert_eq!(words[1_999], "big_1999");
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
        "53 MB proof: bytes={TARGET_BYTES}, elapsed={elapsed:?}, process_high_water_kib={high_water_kib:?}"
    );
    assert!(elapsed.as_secs() < 60, "read took too long: {elapsed:?}");
}

// Must 2, smaller scale, checking exact word counts and no doubling across many checkpoints that
// restate the same messages.
#[test]
fn many_checkpoints_restate_without_doubling() {
    let sid = "bigB";
    let lines = vec![
        header(sid),
        user("m1", 1, "bigB_m1"),
        reply("m2", 2, "bigB_m2", 10, 1),
    ];
    let mut all = lines.clone();
    // 50 checkpoints, each restating m1 and m2 with the same words.
    for _ in 0..50 {
        all.push(json!({"$set": {"messages": [
            user("m1", 1, "bigB_m1"),
            reply("m2", 2, "bigB_m2", 10, 1),
        ]}}));
    }
    all.push(user("m3", 3, "bigB_m3"));
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &all);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["bigB_m1", "bigB_m2", "bigB_m3"]);
    for w in ["bigB_m1", "bigB_m2", "bigB_m3"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once, not doubled");
    }
}

// A repeated id inside one checkpoint keeps its first position and its last entry, matching
// JavaScript Map insertion-order semantics in the writer's loader. The ids are new here: an id
// that already has rows keeps them whatever the entry says, so the dedup shows only in what a new
// id gets as its row.
#[test]
fn repeated_checkpoint_id_keeps_first_position_and_last_entry() {
    let sid = "dupA";
    let lines = vec![
        header(sid),
        json!({"$set": {"messages": [
            reply("a1", 2, "dup_a1_first", 10, 1),
            user("u1", 1, "dup_u1_first"),
            reply("a1", 2, "dup_a1_last", 10, 1),
            user("u1", 1, "dup_u1_last"),
        ]}}),
    ];
    let dir = tempfile::tempdir().unwrap();
    chat(dir.path(), sid, &lines);
    let archive = gemini_archive();
    assert!(import_all(&archive, dir.path(), 1).iter().all(|o| o.applied));

    let held = read_held(&archive);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(words_of(&held, sid), vec!["dup_a1_last", "dup_u1_last"]);
    for w in ["dup_a1_last", "dup_u1_last"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 1, "{w} once");
    }
    for w in ["dup_a1_first", "dup_u1_first"] {
        assert_eq!(archive.search(w, &SearchFilter::default()).unwrap().len(), 0, "{w} nowhere");
    }
}

// --- Independent loader for the fuzz comparison ---
//
// Order and membership follow what Gemini CLI's loader does (chatRecordingService.ts,
// createJsonlRecordAccumulator): a message map keyed by id plus an order list. A message record
// appends or updates; a $set.messages checkpoint clears the map and rebuilds it in array order; a
// $rewindTo drops the named message and everything after it. The WORDS come from the first writing
// of the message: a checkpoint entry never overwrites the rows a message already has, because the
// writer can mask a long output with a short stand-in in the entry. Written independently from the
// reader under test.

#[derive(Default)]
struct IndependentLoader {
    /// The writer's loader: id -> (words, role) of its last writing, and the live ids in order.
    /// The fuzz builds checkpoint entries from these objects.
    map: HashMap<String, (String, String)>,
    /// ids in load order
    order: Vec<String>,
    /// The rows the reader keeps for each id, in row order: the writings that stand as the
    /// message's rows. A checkpoint entry never changes these for an id that has rows.
    kept: HashMap<String, Vec<(String, String)>>,
}

impl IndependentLoader {
    fn apply_record(&mut self, record: &Value) {
        if let Some(msgs) = record["$set"]["messages"].as_array() {
            // Checkpoint: clear and rebuild in array order, a repeated id keeping its first
            // position and its last entry.
            self.map.clear();
            self.order.clear();
            let mut entries: Vec<(String, (String, String))> = Vec::new();
            let mut at: HashMap<String, usize> = HashMap::new();
            for m in msgs {
                let Some(id) = m["id"].as_str() else { continue };
                let role = m["type"].as_str().unwrap_or_default().to_owned();
                let words = extract_words(m);
                if let Some(&i) = at.get(id) {
                    entries[i].1 = (words, role);
                } else {
                    at.insert(id.to_owned(), entries.len());
                    entries.push((id.to_owned(), (words, role)));
                }
            }
            for (id, entry) in entries {
                self.order.push(id.clone());
                self.map.insert(id.clone(), entry.clone());
                // Words by the first writing: an id that already has rows keeps them.
                self.kept.entry(id).or_insert_with(|| vec![entry]);
            }
        } else if let Some(id) = record["$rewindTo"].as_str() {
            if let Some(pos) = self.order.iter().position(|x| x == id) {
                let removed: Vec<String> = self.order.drain(pos..).collect();
                for rid in removed {
                    self.map.remove(&rid);
                }
            }
        } else if let Some(id) = record["id"].as_str() {
            let role = record["type"].as_str().unwrap_or_default().to_owned();
            let words = extract_words(record);
            if self.map.contains_key(id) {
                // A direct record for a live message appends a row.
                self.kept.entry(id.to_owned()).or_default().push((words.clone(), role.clone()));
            } else {
                // A returning or new message: this record is its row.
                self.kept.insert(id.to_owned(), vec![(words.clone(), role.clone())]);
                self.order.push(id.to_owned());
            }
            self.map.insert(id.to_owned(), (words, role));
        }
    }

    /// The conversation as the archive shows it: ids in the loader's order, with the words of the
    /// standing rows (the last row's words; a checkpoint entry never rewrites them).
    fn conversation(&self) -> Vec<(String, String)> {
        self.order
            .iter()
            .filter_map(|id| self.kept.get(id).and_then(|rows| rows.last()).map(|(w, r)| (id.clone(), format!("{r}:{w}"))))
            .collect()
    }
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

// A simple deterministic PRNG (xorshift64) so the fuzz needs no external crate.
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

// 4,000 random histories, each compared against the independent loader for order AND words.
// Shapes: appends, full-restate checkpoints (some reordered, some with changed words), rewinds,
// and $set records with other keys only.
#[test]
fn fuzz_checkpoint_order_and_words() {
    const SEEDS: u64 = 2_000;
    const STEPS: u64 = 40;
    let mut failures = 0;

    for seed in 0..SEEDS {
        for variant in 0..2u64 {
            let mut rng = Rng::new(seed * 2 + variant + 1);
            let sid = format!("fz{seed}_{variant}");
            let mut lines: Vec<Value> = vec![header(&sid)];
            let mut loader = IndependentLoader::default();
            let mut next_id = 0u64;
            // Ids currently in the loader's map, for picking rewind targets and checkpoint members.
            let mut live_ids: Vec<String> = Vec::new();

            for _step in 0..STEPS {
                let choice = rng.below(10);
                match choice {
                    0..=3 => {
                        // Append a message.
                        let id = format!("m{next_id}");
                        next_id += 1;
                        let is_user = rng.below(2) == 0;
                        let text = format!("w{seed}_{variant}_{id}");
                        let msg = if is_user {
                            user(&id, next_id as i64, &text)
                        } else {
                            reply(&id, next_id as i64, &text, 10, 1)
                        };
                        lines.push(msg.clone());
                        loader.apply_record(&msg);
                        if !live_ids.contains(&id) {
                            live_ids.push(id);
                        }
                    }
                    4..=6 => {
                        // Checkpoint: restate a random subset of live ids, possibly reordered,
                        // possibly with one message's words changed.
                        if live_ids.is_empty() {
                            continue;
                        }
                        let mut members: Vec<String> = live_ids.clone();
                        // Shuffle.
                        for i in (1..members.len()).rev() {
                            let j = rng.below((i + 1) as u64) as usize;
                            members.swap(i, j);
                        }
                        // Drop a random tail sometimes (cancelled prompt shape).
                        if rng.below(3) == 0 && members.len() > 1 {
                            let keep = 1 + rng.below((members.len() - 1) as u64) as usize;
                            members.truncate(keep);
                        }
                        let change_words = rng.below(2) == 0;
                        let changed_id = if change_words && !members.is_empty() {
                            Some(members[rng.below(members.len() as u64) as usize].clone())
                        } else {
                            None
                        };
                        let msgs: Vec<Value> = members
                            .iter()
                            .map(|id| {
                                let (orig_text, role) = loader.map.get(id).cloned().unwrap_or_default();
                                let text = if changed_id.as_deref() == Some(id.as_str()) {
                                    format!("{orig_text}_changed")
                                } else {
                                    orig_text
                                };
                                if role == "user" {
                                    user(id, 1, &text)
                                } else {
                                    reply(id, 1, &text, 10, 1)
                                }
                            })
                            .collect();
                        let ck = json!({"$set": {"messages": msgs, "lastUpdated": iso(1)}});
                        lines.push(ck.clone());
                        loader.apply_record(&ck);
                        live_ids = loader.order.clone();
                    }
                    7 => {
                        // Rewind to a random live id.
                        if live_ids.is_empty() {
                            continue;
                        }
                        let target = live_ids[rng.below(live_ids.len() as u64) as usize].clone();
                        let rw = json!({"$rewindTo": target});
                        lines.push(rw.clone());
                        loader.apply_record(&rw);
                        live_ids = loader.order.clone();
                    }
                    _ => {
                        // $set with other keys only: metadata, not a checkpoint.
                        let meta = json!({"$set": {"lastUpdated": iso(2)}});
                        lines.push(meta.clone());
                        loader.apply_record(&meta);
                    }
                }
            }

            // Run the same history through the real reader and archive.
            let dir = tempfile::tempdir().unwrap();
            chat(dir.path(), &sid, &lines);
            let archive = gemini_archive();
            let outcomes = import_all(&archive, dir.path(), 1);
            if !outcomes.iter().all(|o| o.applied) {
                eprintln!("seed {seed} variant {variant}: import not applied: {outcomes:?}");
                failures += 1;
                continue;
            }
            let held = read_held(&archive);
            let archived = words_of(&held, &sid);

            // Compare the loader's final conversation with the archive in order and words.
            let expected_words: Vec<String> = loader
                .conversation()
                .iter()
                .map(|(_, rw)| rw.splitn(2, ':').nth(1).unwrap_or_default().to_owned())
                .collect();

            if archived != expected_words {
                eprintln!(
                    "seed {seed} variant {variant}: order/words mismatch\n  archived: {archived:?}\n  expected: {expected_words:?}"
                );
                failures += 1;
            }
            // Every expected word appears exactly once archive-wide.
            for w in &expected_words {
                let count = archive.search(w, &SearchFilter::default()).unwrap().len();
                if count != 1 {
                    eprintln!("seed {seed} variant {variant}: word {w:?} found {count} times");
                    failures += 1;
                }
            }
            // A word only a later checkpoint entry carried (the writer's changed copy) is nowhere.
            for id in &loader.order {
                let standing = loader.kept[id].last().map(|(w, _)| w.clone()).unwrap_or_default();
                let latest = &loader.map[id].0;
                if latest != &standing && !latest.is_empty() {
                    let count = archive.search(latest, &SearchFilter::default()).unwrap().len();
                    if count != 0 {
                        eprintln!("seed {seed} variant {variant}: changed word {latest:?} found {count} times");
                        failures += 1;
                    }
                }
            }
        }
    }
    assert_eq!(failures, 0, "{failures} fuzz failures out of {} histories", SEEDS * 2);
}
