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

#[test]
fn paginated_fork_reads_only_its_frozen_prefix() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("sessions/2026/12/01");
    let archive = temp.path().join("archived_sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let parent = "12345678-1234-4123-8123-123456789abc";
    let fork = "12345678-1234-4123-8123-123456789def";
    let time = "2026-12-01T12:00:00.000Z";
    let header = |id: &str, ordinal: u64| json!({"timestamp":time,"ordinal":ordinal,"type":"session_meta",
        "payload":{"id":id,"session_id":id,"timestamp":time,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.180.0","source":"cli","model_provider":"openai","history_mode":"paginated"}});
    let said = |id: &str, ordinal: u64, text: &str| json!({"timestamp":time,"ordinal":ordinal,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":id,"turn_id":"t","item":{"type":"UserMessage",
        "id":format!("m{ordinal}"),"content":[{"type":"text","text":text,"text_elements":[]}]}}});
    let prefix = format!("{}\n{}\n", header(parent, 0), said(parent, 1, "Shared"));
    let later = format!("{prefix}{}\n", said(parent, 2, "Only parent"));
    let compressed = archive.join(format!("{NAME}.zst"));
    fs::write(&compressed, zstd::encode_all(later.as_bytes(), 3).unwrap()).unwrap();
    let mut child = header(fork, 2);
    child["payload"]["forked_from_id"] = json!(parent);
    child["payload"]["history_base"] = json!({"thread_id":parent,"end_ordinal_exclusive":2,"end_byte_offset":prefix.len()});
    let path = dir.join(NAME.replace(parent, fork));
    fs::write(&path, format!("{child}\n{}\n", said(fork, 3, "Only fork"))).unwrap();
    let batches = read(temp.path());
    let n = batches.iter().flat_map(|b| &b.sessions).find(|s| s.session.native_id.as_deref() == Some(fork)).unwrap();
    assert_eq!(n.session.native_parent_id.as_deref(), Some(parent));
    assert_eq!(n.messages.len(), 2);
    assert!(matches!(&n.messages[0].blocks[0], ContentBlock::Text { text } if text == "Shared"));
    assert!(matches!(&n.messages[1].blocks[0], ContentBlock::Text { text } if text == "Only fork"));
    // An offset beyond the parent's readable prefix means no copy can be
    // used; the child is read alone with its own messages, not dropped.
    child["payload"]["history_base"]["end_byte_offset"] = json!(later.len());
    fs::write(path, format!("{child}\n{}\n", said(fork, 3, "Only fork"))).unwrap();
    let batches = read(temp.path());
    let n = batches.iter().flat_map(|b| &b.sessions)
        .find(|s| s.session.native_id.as_deref() == Some(fork))
        .expect("child must be read alone when no parent copy is usable");
    assert_eq!(n.messages.len(), 1);
    assert!(matches!(&n.messages[0].blocks[0], ContentBlock::Text { text } if text == "Only fork"));
}

#[test]
fn paginated_commands_and_usage_do_not_double_response_items() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("sessions/2026/12/01");
    fs::create_dir_all(&dir).unwrap();
    let id = "12345678-1234-4123-8123-123456789abc";
    let header = LOG.lines().next().unwrap().replace("\"payload\":{", "\"ordinal\":0,\"payload\":{\"history_mode\":\"paginated\",");
    let command = serde_json::json!({"timestamp":"2026-12-01T12:00:04.000Z","ordinal":1,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":id,"turn_id":"t","item":{"type":"CommandExecution",
        "id":"call_a","command":["cat","blue"],"cwd":"/work","parsed_cmd":[],"source":"agent",
        "status":"completed","aggregated_output":"sky","exit_code":0}}});
    let counts = serde_json::json!({"input_tokens":18,"cached_input_tokens":0,"output_tokens":6,
        "reasoning_output_tokens":0,"total_tokens":24});
    let usage = serde_json::json!({"timestamp":"2026-12-01T12:00:05.000Z","ordinal":2,"type":"token_usage_record",
        "payload":{"thread_id":id,"turn_id":"t","session_id":id,"root_turn_id":"t","response_id":"resp_a",
        "usage":counts,"turn_token_usage":counts,"thread_token_usage":counts}});
    for extra in [String::new(), LOG.lines().skip(2).take(2).map(|r| format!("{r}\n")).collect()] {
        fs::write(dir.join(NAME), format!("{header}\n{command}\n{usage}\n{extra}")).unwrap();
        let batches = read(temp.path());
        let n = &batches[0].sessions[0];
        assert_eq!(n.session.usage.input_tokens, Some(18));
        assert_eq!(n.session.usage.output_tokens, Some(6));
        let blocks: Vec<_> = n.messages.iter().flat_map(|m| &m.blocks).collect();
        assert_eq!(blocks.len(), 2);
        assert!(matches!(blocks[0], ContentBlock::ToolCall { call_id, .. } if call_id == "call_a"));
        assert!(matches!(blocks[1], ContentBlock::ToolResult { output, .. } if output == "sky"));
    }
}

/// SWE review fixture: a byte-identical parent copy in both trees must not
/// orphan the fork child. The child is read with the sessions copy preferred.
#[test]
fn copied_parent_in_both_trees_still_reads_the_fork() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let sessions = temp.path().join("sessions/2026/12/01");
    let archive = temp.path().join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let parent = "12345678-1234-4123-8123-123456789abc";
    let fork = "12345678-1234-4123-8123-123456789def";
    let time = "2026-12-01T12:00:00.000Z";
    let header = |id: &str, ordinal: u64| json!({"timestamp":time,"ordinal":ordinal,"type":"session_meta",
        "payload":{"id":id,"session_id":id,"timestamp":time,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.180.0","source":"cli","model_provider":"openai","history_mode":"paginated"}});
    let said = |id: &str, ordinal: u64, text: &str| json!({"timestamp":time,"ordinal":ordinal,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":id,"turn_id":"t","item":{"type":"UserMessage",
        "id":format!("m{ordinal}"),"content":[{"type":"text","text":text,"text_elements":[]}]}}});
    let prefix = format!("{}\n{}\n", header(parent, 0), said(parent, 1, "Shared"));
    // Parent exists as plain in sessions/ and as compressed copy in archived_sessions/.
    fs::write(sessions.join(NAME), &prefix).unwrap();
    fs::write(archive.join(format!("{NAME}.zst")), zstd::encode_all(prefix.as_bytes(), 3).unwrap()).unwrap();
    let mut child = header(fork, 2);
    child["payload"]["forked_from_id"] = json!(parent);
    child["payload"]["history_base"] = json!({"thread_id":parent,"end_ordinal_exclusive":2,"end_byte_offset":prefix.len()});
    let child_path = sessions.join(NAME.replace(parent, fork));
    fs::write(&child_path, format!("{child}\n{}\n", said(fork, 3, "Only fork"))).unwrap();
    let batches = read(temp.path());
    let n = batches.iter().flat_map(|b| &b.sessions)
        .find(|s| s.session.native_id.as_deref() == Some(fork))
        .expect("fork child must be read, not dropped as ambiguous");
    assert_eq!(n.messages.len(), 2);
    assert!(matches!(&n.messages[0].blocks[0], ContentBlock::Text { text } if text == "Shared"));
    assert!(matches!(&n.messages[1].blocks[0], ContentBlock::Text { text } if text == "Only fork"));
}

/// When the preferred sessions copy is corrupt, the archived copy is used.
#[test]
fn corrupt_sessions_copy_falls_back_to_archived_copy() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let sessions = temp.path().join("sessions/2026/12/01");
    let archive = temp.path().join("archived_sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let parent = "12345678-1234-4123-8123-123456789abc";
    let fork = "12345678-1234-4123-8123-123456789def";
    let time = "2026-12-01T12:00:00.000Z";
    let header = |id: &str, ordinal: u64| json!({"timestamp":time,"ordinal":ordinal,"type":"session_meta",
        "payload":{"id":id,"session_id":id,"timestamp":time,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.180.0","source":"cli","model_provider":"openai","history_mode":"paginated"}});
    let said = |id: &str, ordinal: u64, text: &str| json!({"timestamp":time,"ordinal":ordinal,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":id,"turn_id":"t","item":{"type":"UserMessage",
        "id":format!("m{ordinal}"),"content":[{"type":"text","text":text,"text_elements":[]}]}}});
    let prefix = format!("{}\n{}\n", header(parent, 0), said(parent, 1, "Shared"));
    // Corrupt plain copy in sessions/, good compressed copy in archived_sessions/.
    fs::write(sessions.join(NAME), b"not json at all\n").unwrap();
    fs::write(archive.join(format!("{NAME}.zst")), zstd::encode_all(prefix.as_bytes(), 3).unwrap()).unwrap();
    let mut child = header(fork, 2);
    child["payload"]["forked_from_id"] = json!(parent);
    child["payload"]["history_base"] = json!({"thread_id":parent,"end_ordinal_exclusive":2,"end_byte_offset":prefix.len()});
    fs::write(sessions.join(NAME.replace(parent, fork)), format!("{child}\n{}\n", said(fork, 3, "Only fork"))).unwrap();
    let batches = read(temp.path());
    let n = batches.iter().flat_map(|b| &b.sessions)
        .find(|s| s.session.native_id.as_deref() == Some(fork))
        .expect("fork child must be read via the archived parent copy");
    assert_eq!(n.messages.len(), 2);
    assert!(matches!(&n.messages[0].blocks[0], ContentBlock::Text { text } if text == "Shared"));
}

/// When no parent copy is usable, the child is read alone with its own messages.
#[test]
fn missing_parent_reads_child_alone_without_losing_its_messages() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let sessions = temp.path().join("sessions/2026/12/01");
    fs::create_dir_all(&sessions).unwrap();
    let parent = "12345678-1234-4123-8123-123456789abc";
    let fork = "12345678-1234-4123-8123-123456789def";
    let time = "2026-12-01T12:00:00.000Z";
    let child = json!({"timestamp":time,"ordinal":2,"type":"session_meta",
        "payload":{"id":fork,"session_id":fork,"timestamp":time,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.180.0","source":"cli","model_provider":"openai","history_mode":"paginated",
        "forked_from_id":parent,
        "history_base":{"thread_id":parent,"end_ordinal_exclusive":2,"end_byte_offset":100}}});
    let said = json!({"timestamp":time,"ordinal":3,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":fork,"turn_id":"t","item":{"type":"UserMessage",
        "id":"m3","content":[{"type":"text","text":"Only fork","text_elements":[]}]}}});
    fs::write(sessions.join(NAME.replace(parent, fork)), format!("{child}\n{said}\n")).unwrap();
    let batches = read(temp.path());
    let n = batches.iter().flat_map(|b| &b.sessions)
        .find(|s| s.session.native_id.as_deref() == Some(fork))
        .expect("child must be read alone when the parent is missing");
    assert_eq!(n.messages.len(), 1);
    assert!(matches!(&n.messages[0].blocks[0], ContentBlock::Text { text } if text == "Only fork"));
}

/// SWE review Must 1: a readable parent exists but the child's frozen boundary
/// does not fit it (beyond the end, or not at a line break). The child's own
/// rows still come in as a complete batch, but the shortened reading is named
/// with one diagnostic, as with an absent parent.
#[test]
fn codex_fork_boundary_that_does_not_fit_is_reported() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let sessions = temp.path().join("sessions/2026/12/01");
    fs::create_dir_all(&sessions).unwrap();
    let parent = "12345678-1234-4123-8123-123456789abc";
    let fork = "12345678-1234-4123-8123-123456789def";
    let time = "2026-12-01T12:00:00.000Z";
    let header = |id: &str, ordinal: u64| json!({"timestamp":time,"ordinal":ordinal,"type":"session_meta",
        "payload":{"id":id,"session_id":id,"timestamp":time,"cwd":"/work","originator":"codex_cli_rs",
        "cli_version":"0.180.0","source":"cli","model_provider":"openai","history_mode":"paginated"}});
    let said = |id: &str, ordinal: u64, text: &str| json!({"timestamp":time,"ordinal":ordinal,"type":"event_msg",
        "payload":{"type":"item_completed","thread_id":id,"turn_id":"t","item":{"type":"UserMessage",
        "id":format!("m{ordinal}"),"content":[{"type":"text","text":text,"text_elements":[]}]}}});
    let prefix = format!("{}\n{}\n", header(parent, 0), said(parent, 1, "Shared"));
    let parent_path = sessions.join(NAME);
    fs::write(&parent_path, &prefix).unwrap();
    let mut child = header(fork, 2);
    child["payload"]["forked_from_id"] = json!(parent);
    let child_path = sessions.join(NAME.replace(parent, fork));
    let mut child_file = |offset: usize| {
        child["payload"]["history_base"] =
            json!({"thread_id":parent,"end_ordinal_exclusive":2,"end_byte_offset":offset});
        format!("{child}\n{}\n", said(fork, 3, "Only fork"))
    };
    fn fork_batch<'a>(batches: &'a [ImportBatch], fork: &str) -> &'a ImportBatch {
        batches
            .iter()
            .find(|b| b.sessions.iter().any(|s| s.session.native_id.as_deref() == Some(fork)))
            .expect("child batch")
    }

    // One byte past the parent end: the boundary does not fit.
    fs::write(&child_path, child_file(prefix.len() + 1)).unwrap();
    let batches = read(temp.path());
    let batch = fork_batch(&batches, fork);
    assert_eq!(batch.read_status, ReadStatus::Complete);
    assert_eq!(batch.sessions[0].messages.len(), 1, "the child's own rows still come in");
    assert!(matches!(&batch.sessions[0].messages[0].blocks[0], ContentBlock::Text { text } if text == "Only fork"));
    assert!(
        batch.diagnostics.iter().any(|d| d.code == "fork_boundary"),
        "a readable parent whose boundary does not fit must be said: {:?}",
        batch.diagnostics
    );

    // Not at a line break: the offset lands inside the last record.
    fs::write(&child_path, child_file(prefix.len() - 1)).unwrap();
    let batches = read(temp.path());
    let batch = fork_batch(&batches, fork);
    assert_eq!(batch.read_status, ReadStatus::Complete);
    assert!(
        batch.diagnostics.iter().any(|d| d.code == "fork_boundary"),
        "a boundary that is not at a line break must be said: {:?}",
        batch.diagnostics
    );

    // An absent parent: read alone too, and named too.
    fs::remove_file(&parent_path).unwrap();
    fs::write(&child_path, child_file(prefix.len())).unwrap();
    let batches = read(temp.path());
    let batch = fork_batch(&batches, fork);
    assert_eq!(batch.read_status, ReadStatus::Complete);
    assert_eq!(batch.sessions[0].messages.len(), 1);
    assert!(
        batch.diagnostics.iter().any(|d| d.code == "fork_boundary"),
        "a reading without its absent parent must be said: {:?}",
        batch.diagnostics
    );
}

/// What OpenAI runs itself, and the shell of older models, are response items of their own (`ResponseItem` in
/// protocol/src/models.rs). The searches of 0.120 had no id. The newer history also has a turn item for a search.
#[test]
fn searches_made_pictures_and_old_shell_calls_are_read() {
    let header = LOG.lines().next().unwrap();
    let rows = r#"{"timestamp":"2026-12-01T12:00:02.000Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"t","turn_id":"u","item":{"type":"WebSearch","id":"ws_1","query":"blue sky","action":{"type":"search","query":"blue sky"}}}}
{"timestamp":"2026-12-01T12:00:03.000Z","type":"response_item","payload":{"type":"web_search_call","status":"completed","action":{"type":"search","query":"blue sky"}}}
{"timestamp":"2026-12-01T12:00:04.000Z","type":"response_item","payload":{"type":"web_search_call","id":"ws_1","status":"completed","action":{"type":"open_page","url":"https://example.com/"}}}
{"timestamp":"2026-12-01T12:00:05.000Z","type":"response_item","payload":{"type":"image_generation_call","id":"ig_1","status":"completed","revised_prompt":"A blue sky","result":"aGVsbG8="}}
{"timestamp":"2026-12-01T12:00:06.000Z","type":"response_item","payload":{"type":"local_shell_call","call_id":"call_s","status":"completed","action":{"type":"exec","command":["pwd"],"timeout_ms":null,"working_directory":null,"env":null,"user":null}}}
{"timestamp":"2026-12-01T12:00:07.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_s","output":"/blue"}}
"#;
    let call = |id: Option<&str>, name: &str, input: serde_json::Value| (id.map(str::to_owned), name.to_owned(), input);
    use serde_json::json;
    let expected = [
        call(None, "web_search_call", json!({"type": "search", "query": "blue sky"})),
        call(Some("ws_1"), "web_search_call", json!({"type": "open_page", "url": "https://example.com/"})),
        call(Some("ig_1"), "image_generation_call", json!("A blue sky")),
        call(Some("call_s"), "local_shell_call", json!({"type": "exec", "command": ["pwd"], "timeout_ms": null, "working_directory": null, "env": null, "user": null})),
    ];
    for (agent, home) in [("codex-cli", "."), ("open-interpreter", ".openinterpreter")] {
        for folder in ["sessions/2026/12/01", "archived_sessions"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(home).join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(NAME), format!("{header}\n{rows}")).unwrap();
            let sessions = AdapterEngine::process_fixture_dir(&get_builtin_adapter(agent).unwrap(), temp.path()).unwrap();
            let calls: Vec<_> = sessions[0].messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
                ContentBlock::ToolCall { native_id, name, input, .. } => Some((native_id.clone(), name.clone(), input.clone())),
                _ => None,
            }).collect();
            assert_eq!(calls, expected, "{agent} {folder}");
            assert_eq!(sessions[0].messages.len(), 5, "the calls and the answer of the shell");
        }
    }
}
