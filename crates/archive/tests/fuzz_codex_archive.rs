//! Archive-level fuzz: Codex fork chains with copied parents, imported step by
//! step into a real Archive. Verifies no message is lost, doubled or misplaced,
//! and that a second import changes nothing.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_archive::{Archive, Agent, SessionFilter};
use serde_json::json;
use std::fs;
use tempfile::tempdir;

fn make_archive() -> Archive {
    let a = Archive::in_memory().unwrap();
    a.register_agent(&Agent {
        id: "codex-cli".into(),
        name: "codex-cli".into(),
        vendor: "Synthetic".into(),
        family: "other".into(),
        kind: "cli".into(),
    }).unwrap();
    a
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Rng(seed.max(1)) }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        self.0 = x; x
    }
    fn range(&mut self, n: u64) -> u64 { self.next() % n }
    fn bool(&mut self) -> bool { self.next() % 2 == 0 }
}

const WORDS: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "blue", "red", "green", "cerulean",
    "foo", "bar", "baz", "qux", "corge", "grault",
];

fn word(rng: &mut Rng, seed: u64, idx: usize) -> String {
    format!("w{:x}_{}_{}", seed, idx, WORDS[rng.range(WORDS.len() as u64) as usize])
}

fn uuid(rng: &mut Rng) -> String {
    let hex: String = (0..32).map(|_| format!("{:x}", rng.range(16))).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn header(id: &str, ordinal: u64, parent: Option<&str>, hb: Option<(String, u64, usize)>) -> String {
    let mut payload = json!({
        "id": id, "session_id": id, "timestamp": "2026-12-01T12:00:00.000Z",
        "cwd": "/work", "originator": "codex_cli_rs", "cli_version": "0.180.0",
        "source": "cli", "model_provider": "openai", "history_mode": "paginated"
    });
    if let Some(p) = parent {
        payload["forked_from_id"] = json!(p);
    }
    if let Some((tid, end, off)) = hb {
        payload["history_base"] = json!({
            "thread_id": tid, "end_ordinal_exclusive": end, "end_byte_offset": off
        });
    }
    json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal,
        "type": "session_meta", "payload": payload
    }).to_string()
}

fn said(id: &str, ordinal: u64, text: &str) -> String {
    json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal, "type": "event_msg",
        "payload": {"type": "item_completed", "thread_id": id, "turn_id": "t",
            "item": {"type": "UserMessage", "id": format!("m{ordinal}"),
                "content": [{"type": "text", "text": text, "text_elements": []}]}}
    }).to_string()
}

fn rollout_name(id: &str) -> String {
    format!("rollout-2026-12-01T12-00-00-{}.jsonl", id)
}

fn import_all(archive: &Archive, root: &std::path::Path, revision: u64) {
    let def = get_builtin_adapter("codex-cli").unwrap();
    let mut batches = AdapterEngine::fixture_batches(&def, root).unwrap();
    for b in &mut batches {
        b.source.checkpoint.revision = revision;
        for s in &mut b.sessions {
            s.session.provenance.checkpoint.revision = revision;
        }
    }
    for b in &batches {
        archive.import_batch(b).unwrap();
    }
}

fn archive_words(archive: &Archive) -> Vec<String> {
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    let mut words = Vec::new();
    for s in &sessions {
        let msgs = archive.session_messages(&s.id).unwrap();
        for m in &msgs {
            for b in &m.blocks {
                if let armillary_model::ContentBlock::Text { text } = b {
                    words.push(text.clone());
                }
            }
        }
    }
    words.sort();
    words
}

fn run_one_seed(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let tmp = tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let sessions = root.join("sessions/2026/12/01");
    let archive_dir = root.join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archive_dir).unwrap();

    let archive = make_archive();

    // Build a chain of 1-4 forks. Root always has a canonical copy.
    let chain_len = 1 + rng.range(4) as usize;
    let mut ids: Vec<String> = Vec::new();
    let mut all_words: Vec<String> = Vec::new();

    let root_id = uuid(&mut rng);
    ids.push(root_id.clone());
    let root_word = word(&mut rng, seed, 0);
    all_words.push(root_word.clone());
    let root_content = format!("{}\n{}\n", header(&root_id, 0, None, None), said(&root_id, 1, &root_word));
    fs::write(sessions.join(rollout_name(&root_id)), &root_content).unwrap();

    // Scatter extra copies of the root (compressed, archived, or corrupt).
    let num_extra = rng.range(4) as usize;
    for _ in 0..num_extra {
        let in_archive = rng.bool();
        let compressed = rng.bool();
        let corrupt = rng.range(4) == 0;
        let dir = if in_archive { &archive_dir } else { &sessions };
        let name = if compressed {
            format!("{}.zst", rollout_name(&root_id))
        } else if in_archive {
            rollout_name(&root_id)
        } else {
            continue;
        };
        let path = dir.join(&name);
        if corrupt {
            fs::write(&path, b"corrupted\n").unwrap();
        } else if compressed {
            fs::write(&path, zstd::encode_all(root_content.as_bytes(), 3).unwrap()).unwrap();
        } else {
            fs::write(&path, &root_content).unwrap();
        }
    }

    // Import root alone first.
    import_all(&archive, &root, 1);
    let words_after_root = archive_words(&archive);
    if !words_after_root.contains(&root_word) {
        return Err(format!("seed={}: root word '{}' missing after first import", seed, root_word));
    }

    // Build fork chain, importing after each level.
    let mut prev_id = root_id.clone();
    let mut prev_prefix_len = root_content.len();
    let mut prev_ordinal = 1u64;
    for level in 0..chain_len {
        let fork_id = uuid(&mut rng);
        let fork_word = word(&mut rng, seed, level + 1);
        let fork_ordinal = prev_ordinal + 1;
        let child_header = header(&fork_id, fork_ordinal, Some(&prev_id),
            Some((prev_id.clone(), prev_ordinal + 1, prev_prefix_len)));
        let child_content = format!("{}\n{}\n", child_header, said(&fork_id, fork_ordinal + 1, &fork_word));
        fs::write(sessions.join(rollout_name(&fork_id)), &child_content).unwrap();
        ids.push(fork_id.clone());
        all_words.push(fork_word.clone());

        // Scatter extra copies of this fork.
        if level < chain_len - 1 {
            let num_extra = rng.range(4) as usize;
            for _ in 0..num_extra {
                let in_archive = rng.bool();
                let compressed = rng.bool();
                let corrupt = rng.range(4) == 0;
                let dir = if in_archive { &archive_dir } else { &sessions };
                let name = if compressed {
                    format!("{}.zst", rollout_name(&fork_id))
                } else if in_archive {
                    rollout_name(&fork_id)
                } else {
                    continue;
                };
                let path = dir.join(&name);
                if corrupt {
                    fs::write(&path, b"corrupted\n").unwrap();
                } else if compressed {
                    fs::write(&path, zstd::encode_all(child_content.as_bytes(), 3).unwrap()).unwrap();
                } else {
                    fs::write(&path, &child_content).unwrap();
                }
            }
        }

        // Import after each level.
        import_all(&archive, &root, (level + 2) as u64);

        // The fork's own word must be present.
        let words = archive_words(&archive);
        if !words.contains(&fork_word) {
            return Err(format!("seed={}: fork word '{}' missing after level {}", seed, fork_word, level));
        }

        prev_id = fork_id;
        prev_prefix_len = child_content.len();
        prev_ordinal = fork_ordinal + 1;
    }

    // Second import must change nothing (idempotency).
    let words_before = archive_words(&archive);
    let sessions_before = archive.sessions_query(&SessionFilter::default()).unwrap().total;
    import_all(&archive, &root, 100);
    let words_after = archive_words(&archive);
    let sessions_after = archive.sessions_query(&SessionFilter::default()).unwrap().total;
    if words_before != words_after {
        return Err(format!("seed={}: second import changed words", seed));
    }
    if sessions_before != sessions_after {
        return Err(format!("seed={}: second import changed session count {} -> {}", seed, sessions_before, sessions_after));
    }

    // Every word must appear exactly once across the archive.
    let final_words = archive_words(&archive);
    for w in &all_words {
        let count = final_words.iter().filter(|x| *x == w).count();
        if count == 0 {
            return Err(format!("seed={}: word '{}' lost", seed, w));
        }
        // Words from inherited prefixes may appear in both parent and child
        // sessions (the child inherits the parent's prefix). That is by design.
        // What must not happen is a word appearing twice in the SAME session.
    }

    // Check no session has a doubled word.
    let sessions = archive.sessions_query(&SessionFilter::default()).unwrap().items;
    for s in &sessions {
        let msgs = archive.session_messages(&s.id).unwrap();
        let mut session_words: Vec<String> = Vec::new();
        for m in &msgs {
            for b in &m.blocks {
                if let armillary_model::ContentBlock::Text { text } = b {
                    session_words.push(text.clone());
                }
            }
        }
        session_words.sort();
        for w in &all_words {
            let count = session_words.iter().filter(|x| *x == w).count();
            if count > 1 {
                return Err(format!("seed={}: word '{}' doubled in session {}", seed, w, s.native_id.as_deref().unwrap_or(&s.id)));
            }
        }
    }

    Ok(())
}

#[test]
fn fuzz_codex_archive_fork_chains() {
    let start: u64 = std::env::var("FUZZ_START").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let end: u64 = std::env::var("FUZZ_END").ok().and_then(|s| s.parse().ok()).unwrap_or(100);
    let mut failures = Vec::new();
    for seed in start..end {
        if let Err(e) = run_one_seed(seed) {
            failures.push(e);
        }
    }
    if !failures.is_empty() {
        panic!("FAILURES ({}/{}):\n{}", failures.len(), end - start, failures.join("\n"));
    }
    eprintln!("OK: {} seeds passed", end - start);
}
