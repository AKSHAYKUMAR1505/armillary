//! Invented rollouts following openinterpreter/openinterpreter rust-v0.0.71 (cc09c2e276): codex-rs/rollout/src/
//! {recorder,compression,policy}.rs and SessionMeta in codex-rs/protocol/src/protocol.rs.
use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::{ContentBlock, ImportBatch, ReadStatus};
use serde_json::{json, Value};
use std::{fs, path::Path};

const ID: &str = "12345678-1234-4123-8123-123456789abc";
const OTHER: &str = "12345678-1234-4123-8123-123456789def";
const TIME: &str = "2026-12-01T12:00:00.000Z";

fn line(kind: &str, payload: Value) -> Value {
    json!({"timestamp":TIME,"type":kind,"payload":payload})
}
fn header(id: &str, session: &str) -> Value {
    line("session_meta", json!({"session_id":session,"id":id,"timestamp":TIME,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.0.71","source":"cli","model_provider":"openai","base_instructions":null,"history_mode":"legacy"}))
}
fn said(kind: &str, text: &str) -> Value {
    line("event_msg", json!({"type":kind,"message":text}))
}
fn used(input: u64) -> Value {
    let count = |n: u64| json!({"input_tokens":n,"cached_input_tokens":0,"output_tokens":n / 10,"reasoning_output_tokens":0,"total_tokens":n + n / 10});
    line("event_msg", json!({"type":"token_count","info":{"total_token_usage":count(input),"last_token_usage":count(100),"model_context_window":null},"rate_limits":null}))
}
fn log(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}
fn chat(answer: &str) -> String {
    log(&[
        header(ID, ID),
        line("turn_context", json!({"cwd":"/work","model":"blue-1"})),
        said("user_message", "Read blue"),
        line("response_item", json!({"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cat blue\"}","call_id":"call_a"})),
        line("response_item", json!({"type":"function_call_output","call_id":"call_a","output":"Cerulean"})),
        used(100),
        line("response_item", json!({"type":"custom_tool_call","call_id":"call_b","name":"apply_patch","input":"*** Begin Patch"})),
        line("response_item", json!({"type":"custom_tool_call_output","call_id":"call_b","output":"Done"})),
        used(200),
        // The same count comes again whenever the rate limits change.
        used(200),
        said("agent_message", answer),
    ])
}
fn name(id: &str) -> String {
    format!("rollout-2026-12-01T12-00-00-{id}.jsonl")
}
fn read(root: &Path) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter("open-interpreter").unwrap(), root).unwrap()
}

#[test]
fn plain_and_compressed_rollouts_in_both_folders() {
    for folder in ["sessions/2026/12/01", "archived_sessions"] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(".openinterpreter").join(folder);
        fs::create_dir_all(&dir).unwrap();
        let cold = dir.join(format!("{}.zst", name(ID)));
        fs::write(&cold, zstd::encode_all(chat("Sky").as_bytes(), 3).unwrap()).unwrap();
        let check = |answer: &str| {
            let batches = read(temp.path());
            assert_eq!(batches.len(), 1, "{folder}");
            let n = &batches[0].sessions[0];
            assert_eq!(n.session.native_id.as_deref(), Some(ID));
            assert_eq!(n.session.model.as_deref(), Some("blue-1"));
            assert_eq!((n.session.usage.input_tokens, n.session.usage.output_tokens), (Some(200), Some(20)));
            assert!(n.messages.iter().all(|m| m.at.is_some()));
            let blocks: Vec<_> = n.messages.iter().flat_map(|m| &m.blocks).collect();
            assert_eq!(blocks.len(), 6);
            for (at, id, result) in [(1, "call_a", "Cerulean"), (3, "call_b", "Done")] {
                assert!(matches!(blocks[at], ContentBlock::ToolCall { call_id, .. } if call_id == id));
                assert!(matches!(blocks[at + 1], ContentBlock::ToolResult { call_id, output, .. } if call_id == id && output == result));
            }
            assert!(matches!(blocks[5], ContentBlock::Text { text } if text == answer));
        };
        check("Sky");
        // While a thread is opened again both files are there, and the plain one counts.
        fs::write(dir.join(name(ID)), chat("Ocean")).unwrap();
        check("Ocean");
    }
}

#[test]
fn a_fork_and_a_worker_are_threads_of_their_own() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join(".openinterpreter/sessions/2026/12/01");
    fs::create_dir_all(&dir).unwrap();
    // A fork copies the thread with its header, and its session_id is its own.
    let mut fork = header(OTHER, OTHER);
    fork["payload"]["forked_from_id"] = json!(ID);
    fs::write(dir.join(name(OTHER)), log(&[fork, header(ID, ID), said("user_message", "Shared"), said("user_message", "Only here")])).unwrap();
    // The threads that a session starts have its session_id.
    let worker = "12345678-1234-4123-8123-123456789fff";
    let mut started = header(worker, ID);
    started["payload"]["parent_thread_id"] = json!(ID);
    fs::write(dir.join(name(worker)), log(&[started, said("user_message", "Work")])).unwrap();
    let batches = read(temp.path());
    assert!(batches.iter().all(|b| b.read_status == ReadStatus::Complete), "{:?}", batches[0].diagnostics);
    let found: Vec<_> = batches.iter().flat_map(|b| &b.sessions)
        .map(|n| (n.session.native_id.as_deref().unwrap(), n.session.native_parent_id.as_deref(), n.messages.len()))
        .collect();
    assert_eq!(found, [(OTHER, Some(ID), 2), (worker, None, 1)]);
}
