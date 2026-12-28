//! Invented rollouts following openai/codex rust-v0.180.0, rollout/src/{recorder,compression}.rs.
use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::{ContentBlock, ImportBatch, ReadStatus};
use std::{fs, path::Path};

const NAME: &str = "rollout-2026-12-01T12-00-00-12345678-1234-4123-8123-123456789abc.jsonl";
const LOG: &str = r#"{"timestamp":"2026-12-01T12:00:00.000Z","type":"session_meta","payload":{"session_id":"12345678-1234-4123-8123-123456789abc","id":"12345678-1234-4123-8123-123456789abc","timestamp":"2026-12-01T12:00:00.000Z","cwd":"/blue","originator":"codex_cli_rs","cli_version":"0.180.0","source":"cli","model_provider":"openai"}}
{"timestamp":"2026-12-01T12:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"Read blue","images":null,"local_images":[],"text_elements":[]}}
{"timestamp":"2026-12-01T12:00:02.000Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cat blue\"}","call_id":"call_a"}}
{"timestamp":"2026-12-01T12:00:03.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_a","output":"sky"}}
{"timestamp":"2026-12-01T12:00:04.000Z","type":"event_msg","payload":{"type":"agent_message","message":"Sky"}}
{"timestamp":"2026-12-01T12:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":120,"cached_input_tokens":0,"output_tokens":9,"reasoning_output_tokens":0,"total_tokens":129}}}}
"#;

fn compressed_log() -> Vec<u8> {
    use std::io::Write;
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    encoder.set_pledged_src_size(Some(LOG.len() as u64)).unwrap();
    encoder.write_all(LOG.as_bytes()).unwrap();
    encoder.finish().unwrap()
}

fn read(root: &Path) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter("codex-cli").unwrap(), root).unwrap()
}

#[test]
fn current_codex_rollouts_in_both_folders() {
    for folder in ["sessions/2026/12/01", "archived_sessions"] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(folder);
        fs::create_dir_all(&dir).unwrap();
        let compressed = dir.join(format!("{NAME}.zst"));
        fs::write(&compressed, compressed_log()).unwrap();
        let batches = read(temp.path());
        assert_eq!(batches.len(), 1, "{folder}");
        let n = &batches[0].sessions[0];
        assert_eq!(n.messages.len(), 4);
        assert_eq!(n.session.usage.input_tokens, Some(120));
        assert!(matches!(&n.messages[2].blocks[0], ContentBlock::ToolResult { output, .. } if output == "sky"));
        // The plain file wins during materialization even if the compressed sibling is stale.
        fs::write(dir.join(NAME), LOG.replace("Sky", "Ocean")).unwrap();
        let batches = read(temp.path());
        assert_eq!(batches.len(), 1);
        assert!(matches!(&batches[0].sessions[0].messages[3].blocks[0], ContentBlock::Text { text } if text == "Ocean"));
    }
}

#[test]
fn current_codex_corrupt_or_oversized_stream_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("archived_sessions");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{NAME}.zst"));
    let mut truncated = compressed_log();
    truncated.pop();
    fs::write(&path, truncated).unwrap();
    let batches = read(temp.path());
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].read_status, ReadStatus::Failed);
    use std::io::Read;
    let big = std::io::repeat(b' ').take(orrery_adapters::boundary::MAX_SOURCE_BYTES + 1);
    fs::write(path, zstd::encode_all(big, 3).unwrap()).unwrap();
    let batches = read(temp.path());
    assert_eq!(batches[0].diagnostics[0].code, "limit");
}
