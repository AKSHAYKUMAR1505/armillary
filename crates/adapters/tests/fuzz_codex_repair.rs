//! Random fuzz: copied, compressed, archived parents and fork chains.
//! The fork child must never be dropped, whatever copies of the parent exist.

use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::ContentBlock;
use std::fs;
use tempfile::tempdir;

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

fn uuid(rng: &mut Rng) -> String {
    let hex: String = (0..32).map(|_| format!("{:x}", rng.range(16))).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn word(rng: &mut Rng) -> String {
    WORDS[rng.range(WORDS.len() as u64) as usize].to_string()
}

fn header(id: &str, ordinal: u64, parent: Option<&str>, history_base: Option<(String, u64, usize)>) -> String {
    let mut payload = serde_json::json!({
        "id": id, "session_id": id, "timestamp": "2026-12-01T12:00:00.000Z",
        "cwd": "/work", "originator": "codex_cli_rs", "cli_version": "0.180.0",
        "source": "cli", "model_provider": "openai", "history_mode": "paginated"
    });
    if let Some(p) = parent {
        payload["forked_from_id"] = serde_json::json!(p);
    }
    if let Some((tid, end, off)) = history_base {
        payload["history_base"] = serde_json::json!({
            "thread_id": tid, "end_ordinal_exclusive": end, "end_byte_offset": off
        });
    }
    serde_json::json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal,
        "type": "session_meta", "payload": payload
    }).to_string()
}

fn said(id: &str, ordinal: u64, text: &str) -> String {
    serde_json::json!({
        "timestamp": "2026-12-01T12:00:00.000Z", "ordinal": ordinal, "type": "event_msg",
        "payload": {"type": "item_completed", "thread_id": id, "turn_id": "t",
            "item": {"type": "UserMessage", "id": format!("m{ordinal}"),
                "content": [{"type": "text", "text": text, "text_elements": []}]}}
    }).to_string()
}

fn rollout_name(id: &str) -> String {
    format!("rollout-2026-12-01T12-00-00-{}.jsonl", id)
}

fn run_one_seed(seed: u64) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let tmp = tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let sessions = root.join("sessions/2026/12/01");
    let archive = root.join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archive).unwrap();

    let agent = get_builtin_adapter("codex-cli").unwrap();

    // Build a chain of 1-4 forks. Each fork's parent may have 0-4 copies
    // scattered across sessions/ and archived_sessions/, plain or compressed,
    // some corrupt.
    let chain_len = 1 + rng.range(4) as usize;
    let mut ids: Vec<String> = Vec::new();
    let mut expected_texts: Vec<String> = Vec::new();

    // The root session (not a fork).
    let root_id = uuid(&mut rng);
    ids.push(root_id.clone());
    let root_text = word(&mut rng);
    expected_texts.push(root_text.clone());
    let root_content = format!("{}\n{}\n", header(&root_id, 0, None, None), said(&root_id, 1, &root_text));

    // Scatter copies of the root.
    let num_copies = rng.range(5) as usize; // 0-4 copies
    for copy_idx in 0..num_copies {
        let in_archive = rng.bool();
        let compressed = rng.bool();
        let corrupt = rng.range(4) == 0; // 25% corrupt
        let dir = if in_archive { &archive } else { &sessions };
        let name = if compressed {
            format!("{}.zst", rollout_name(&root_id))
        } else {
            rollout_name(&root_id)
        };
        let path = dir.join(&name);
        if corrupt {
            fs::write(&path, b"corrupted not json\n").unwrap();
        } else if compressed {
            fs::write(&path, zstd::encode_all(root_content.as_bytes(), 3).unwrap()).unwrap();
        } else {
            fs::write(&path, &root_content).unwrap();
        }
        let _ = copy_idx;
    }
    // Always ensure at least one good copy exists somewhere for the root,
    // unless the seed says otherwise (to test the child-alone path).
    let root_has_good_copy = num_copies > 0 && rng.range(5) > 0;
    if root_has_good_copy && num_copies == 0 {
        fs::write(sessions.join(rollout_name(&root_id)), &root_content).unwrap();
    }

    // Build the fork chain.
    let mut prev_id = root_id.clone();
    let mut prev_prefix_len = root_content.len();
    let mut prev_ordinal = 1u64;
    for level in 0..chain_len {
        let fork_id = uuid(&mut rng);
        let fork_text = word(&mut rng);
        let fork_ordinal = prev_ordinal + 1;
        let child_header = header(&fork_id, fork_ordinal, Some(&prev_id),
            Some((prev_id.clone(), prev_ordinal + 1, prev_prefix_len)));
        let child_content = format!("{}\n{}\n", child_header, said(&fork_id, fork_ordinal + 1, &fork_text));
        fs::write(sessions.join(rollout_name(&fork_id)), &child_content).unwrap();
        expected_texts.push(fork_text);
        ids.push(fork_id.clone());

        // The fork itself may become a parent for the next level. Scatter copies.
        prev_id = fork_id;
        prev_prefix_len = child_content.len();
        prev_ordinal = fork_ordinal + 1;

        // Scatter copies of this fork for the next level to find.
        if level < chain_len - 1 {
            let num_copies = rng.range(4) as usize;
            for _ in 0..num_copies {
                let in_archive = rng.bool();
                let compressed = rng.bool();
                let corrupt = rng.range(4) == 0;
                let dir = if in_archive { &archive } else { &sessions };
                let name = if compressed {
                    format!("{}.zst", rollout_name(&prev_id))
                } else {
                    rollout_name(&prev_id)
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
    }

    // Read everything.
    let batches = AdapterEngine::fixture_batches(&agent, &root).unwrap();

    // Every fork in the chain must be read (not dropped).
    for id in &ids[1..] {
        let found = batches.iter().flat_map(|b| &b.sessions)
            .any(|s| s.session.native_id.as_deref() == Some(id.as_str()));
        if !found {
            return Err(format!("seed={}: fork {} was dropped", seed, id));
        }
    }

    // The deepest fork must have its own message.
    let deepest = ids.last().unwrap();
    let session = batches.iter().flat_map(|b| &b.sessions)
        .find(|s| s.session.native_id.as_deref() == Some(deepest.as_str()))
        .ok_or_else(|| format!("seed={}: deepest fork {} not found", seed, deepest))?;
    let texts: Vec<&str> = session.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| {
        match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        }
    }).collect();
    let last_expected = expected_texts.last().unwrap();
    if !texts.contains(&last_expected.as_str()) {
        return Err(format!("seed={}: deepest fork missing its own text '{}'", seed, last_expected));
    }

    Ok(())
}

#[test]
fn fuzz_codex_fork_chains_with_copied_parents() {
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
