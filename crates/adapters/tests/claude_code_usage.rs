//! Claude Code writes one reply as several lines, one per content block. Every line has its own `uuid`
//! but the same `message.id`, and repeats the usage of the whole reply, so a reply counts once.
//!
//! Documented for the same messages in the Agent SDK ("all messages in that turn share the same ID, so
//! deduplicate by ID to avoid double-counting", https://code.claude.com/docs/en/agent-sdk/cost-tracking).
//! In published transcripts a later line of a reply can carry a higher `output_tokens`, never a lower
//! one, so the last line is the one to keep. The records below are invented.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::Usage;
use serde_json::json;
use tempfile::tempdir;

fn line(uuid: &str, message_id: Option<&str>, block: serde_json::Value, input: u64, output: u64) -> String {
    let mut message = json!({
        "role": "assistant", "model": "claude-sonnet-5-5", "content": [block],
        "usage": {"input_tokens": input, "output_tokens": output}
    });
    if let Some(id) = message_id {
        message["id"] = json!(id);
    }
    json!({
        "type": "assistant", "uuid": uuid, "sessionId": "usage-1",
        "timestamp": format!("2026-10-12T14:10:0{}.000Z", &uuid[1..]), "cwd": "/Users/developer/code/app",
        "message": message
    })
    .to_string()
}

fn text(t: &str) -> serde_json::Value {
    json!({"type": "text", "text": t})
}

fn read(id: &str) -> serde_json::Value {
    json!({"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": "/Users/developer/code/app/a.rs"}})
}

/// Imports the lines through the real built-in adapter: number of messages and the session's usage.
fn import(lines: &[String]) -> (usize, Usage) {
    let dir = tempdir().unwrap();
    let project = dir.path().join("projects/app");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("s.jsonl"), lines.join("\n") + "\n").unwrap();
    let adapter = get_builtin_adapter("claude-code").unwrap();
    let sessions = AdapterEngine::process_fixture_dir(&adapter, dir.path()).unwrap();
    assert_eq!(sessions.len(), 1);
    (sessions[0].messages.len(), sessions[0].session.usage.clone())
}

#[test]
fn a_reply_written_as_several_lines_counts_once() {
    let (messages, usage) = import(&[
        line("a1", Some("msg_1"), text("I will read two files."), 100, 10),
        line("a2", Some("msg_1"), read("t1"), 100, 10),
        line("a3", Some("msg_1"), read("t2"), 100, 10),
        line("a4", Some("msg_2"), text("Done."), 40, 7),
    ]);
    assert_eq!(messages, 4, "every line stays in the transcript");
    assert_eq!((usage.input_tokens, usage.output_tokens), (Some(140), Some(17)));
    assert_eq!(usage.observations.len(), 2);
}

#[test]
fn the_last_line_of_a_reply_has_the_count_to_keep() {
    let (_, usage) = import(&[
        line("a1", Some("msg_1"), text("Reading."), 100, 2),
        line("a2", Some("msg_1"), read("t1"), 100, 85),
    ]);
    assert_eq!((usage.input_tokens, usage.output_tokens), (Some(100), Some(85)));
}

#[test]
fn replies_without_a_message_id_are_counted_line_by_line() {
    let (_, usage) = import(&[
        line("a1", None, text("One."), 100, 10),
        line("a2", None, text("Two."), 100, 10),
    ]);
    assert_eq!((usage.input_tokens, usage.output_tokens), (Some(200), Some(20)));
}
