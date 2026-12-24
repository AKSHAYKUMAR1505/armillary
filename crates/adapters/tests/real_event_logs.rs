//! The event logs Codex and GitHub Copilot CLI write, line by line as their own sources define them.
//!
//! Evidence, both read 2026-12-24 on main:
//! - openai/codex, codex-rs/rollout/src/policy.rs (`persisted_rollout_item`): the default history keeps the
//!   events `user_message` and `agent_message` (`payload.message`), and the response items `function_call`,
//!   `custom_tool_call` and their outputs. Only a thread with the paginated history has `item_completed`.
//!   protocol/src/items.rs names its items `UserMessage` and `AgentMessage`, with "Text" parts in the latter.
//! - github/copilot-sdk, nodejs/src/generated/session-events.ts: each event has its fields in `data`.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};
use serde_json::json;

fn read(agent: &str, path: &str, log: &str) -> NormalizedSession {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, log).unwrap();
    let adapter = get_builtin_adapter(agent).unwrap();
    let mut sessions = AdapterEngine::process_fixture_dir(&adapter, home.path()).unwrap();
    assert_eq!(sessions.len(), 1);
    sessions.remove(0)
}

fn texts(session: &NormalizedSession) -> Vec<(String, String)> {
    let mut found = vec![];
    for message in &session.messages {
        for block in &message.blocks {
            if let ContentBlock::Text { text } = block {
                found.push((message.role.clone(), text.clone()));
            }
        }
    }
    found
}

fn said() -> Vec<(String, String)> {
    vec![
        ("user".into(), "fix the login".into()),
        ("assistant".into(), "The login is fixed.".into()),
    ]
}

const ROLLOUT: &str = "sessions/2026/12/24/rollout-2026-12-24T09-00-00-0193.jsonl";

#[test]
fn codex_default_history_has_its_messages_tools_and_model() {
    let session = read(
        "codex-cli",
        ROLLOUT,
        r#"{"timestamp":"2026-12-24T15:00:00.000Z","type":"session_meta","payload":{"session_id":"0193","id":"0193","timestamp":"2026-12-24T15:00:00.000Z","cwd":"/work/app","originator":"codex_cli_rs","cli_version":"0.162.1","source":"cli","model_provider":"openai"}}
{"timestamp":"2026-12-24T15:00:01.000Z","type":"turn_context","payload":{"cwd":"/work/app","model":"gpt-5.2-codex"}}
{"timestamp":"2026-12-24T15:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix the login"}]}}
{"timestamp":"2026-12-24T15:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"fix the login","images":null}}
{"timestamp":"2026-12-24T15:00:03.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"ls\"]}","call_id":"call_1"}}
{"timestamp":"2026-12-24T15:00:04.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"src"}}
{"timestamp":"2026-12-24T15:00:04.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","input":"*** Begin Patch","call_id":"call_2"}}
{"timestamp":"2026-12-24T15:00:04.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_2","output":"Done!"}}
{"timestamp":"2026-12-24T15:00:05.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"The login is fixed."}]}}
{"timestamp":"2026-12-24T15:00:05.000Z","type":"event_msg","payload":{"type":"agent_message","message":"The login is fixed."}}
{"timestamp":"2026-12-24T15:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":20}}}}
"#,
    );
    assert_eq!(texts(&session), said(), "each message once, though the log has it as an event and as a response item");
    assert_eq!(session.session.model.as_deref(), Some("gpt-5.2-codex"), "the header has no model, the turn has");
    let blocks: Vec<_> = session.messages.iter().flat_map(|m| &m.blocks).collect();
    let calls: Vec<_> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolCall { name, input, .. } => Some((name.as_str(), input.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, vec![("shell", json!(r#"{"command":["ls"]}"#)), ("apply_patch", json!("*** Begin Patch"))]);
    let results: Vec<_> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results, vec![json!("src"), json!("Done!")]);
    assert_eq!(session.messages[0].at, Some(1798124401000), "2026-12-24T15:00:01Z");
}

#[test]
fn codex_paginated_history_has_its_messages() {
    let session = read(
        "codex-cli",
        ROLLOUT,
        r#"{"timestamp":"2026-12-24T15:00:00.000Z","type":"session_meta","payload":{"id":"0193","timestamp":"2026-12-24T15:00:00.000Z","cwd":"/work/app"}}
{"timestamp":"2026-12-24T15:00:01.000Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"0193","turn_id":"t","item":{"type":"UserMessage","id":"i1","content":[{"type":"text","text":"fix the login","text_elements":[]},{"type":"local_image","path":"/work/app/shot.png"}]}}}
{"timestamp":"2026-12-24T15:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"0193","turn_id":"t","item":{"type":"AgentMessage","id":"i2","content":[{"type":"Text","text":"The login is fixed."}]}}}
"#,
    );
    assert_eq!(texts(&session), said());
}

#[test]
fn copilot_events_keep_their_fields_in_data() {
    let session = read(
        "github-copilot-cli",
        "session-state/s1/events.jsonl",
        r#"{"type":"session.start","data":{"sessionId":"s1","version":1,"producer":"copilot-agent","copilotVersion":"1.0.0","startTime":"2026-12-24T15:00:00.000Z","selectedModel":"gpt-5","context":{"cwd":"/work/app"}},"id":"e1","timestamp":"2026-12-24T15:00:00.000Z","parentId":null}
{"type":"user.message","data":{"content":"fix the login"},"id":"e2","timestamp":"2026-12-24T15:00:01.000Z","parentId":"e1"}
{"type":"tool.execution_start","data":{"toolCallId":"t1","toolName":"view","arguments":{"path":"/work/app/login.rs"}},"id":"e3","timestamp":"2026-12-24T15:00:02.000Z","parentId":"e2"}
{"type":"tool.execution_complete","data":{"toolCallId":"t1","success":true,"result":{"content":"fn login() {}"}},"id":"e4","timestamp":"2026-12-24T15:00:03.000Z","parentId":"e3"}
{"type":"assistant.message","data":{"messageId":"m1","content":"The login is fixed."},"id":"e5","timestamp":"2026-12-24T15:00:04.000Z","parentId":"e4"}
"#,
    );
    assert_eq!(session.session.native_id.as_deref(), Some("s1"));
    assert_eq!(session.session.project_root.as_deref(), Some("/work/app"));
    assert_eq!(session.session.model.as_deref(), Some("gpt-5"));
    assert_eq!(texts(&session), said());
    let blocks: Vec<_> = session.messages.iter().flat_map(|m| &m.blocks).collect();
    assert!(blocks.iter().any(|b| matches!(b, ContentBlock::ToolCall { name, files, .. }
        if name == "view" && files == &["/work/app/login.rs".to_string()])));
    assert!(blocks.iter().any(|b| matches!(b, ContentBlock::ToolResult { output, .. } if output == "fn login() {}")));
}

/// QwenLM/qwen-code, packages/core/src/services/chatRecordingService.ts (`ChatRecord`, main, read 2026-12-24):
/// `message` is a Content object of the Gemini API, with `parts`; a tool's result is a record of its own.
#[test]
fn qwen_messages_are_in_parts() {
    let session = read(
        "qwen-code",
        "tmp/abc/chats/s1.jsonl",
        r#"{"uuid":"u1","parentUuid":null,"sessionId":"s1","timestamp":"2026-12-24T15:00:01.000Z","type":"user","cwd":"/work/app","version":"0.9.0","message":{"role":"user","parts":[{"text":"fix the login"}]}}
{"uuid":"u2","parentUuid":"u1","sessionId":"s1","timestamp":"2026-12-24T15:00:02.000Z","type":"assistant","cwd":"/work/app","version":"0.9.0","model":"qwen3-coder","message":{"role":"model","parts":[{"text":"hm","thought":true},{"functionCall":{"id":"t1","name":"read_file","args":{"absolute_path":"/work/app/a.rs"}}}]},"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":20}}
{"uuid":"u3","parentUuid":"u2","sessionId":"s1","timestamp":"2026-12-24T15:00:03.000Z","type":"tool_result","cwd":"/work/app","version":"0.9.0","message":{"role":"user","parts":[{"functionResponse":{"id":"t1","name":"read_file","response":{"output":"fn login() {}"}}}]}}
{"uuid":"u4","parentUuid":"u3","sessionId":"s1","timestamp":"2026-12-24T15:00:04.000Z","type":"system","subtype":"ui_telemetry","cwd":"/work/app","version":"0.9.0","systemPayload":{}}
{"uuid":"u5","parentUuid":"u4","sessionId":"s1","timestamp":"2026-12-24T15:00:05.000Z","type":"assistant","cwd":"/work/app","version":"0.9.0","model":"qwen3-coder","message":{"role":"model","parts":[{"text":"The login is fixed."}]}}
"#,
    );
    assert_eq!(texts(&session), said());
    assert_eq!(session.session.model.as_deref(), Some("qwen3-coder"));
    let roles: Vec<_> = session.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
    assert!(matches!(&session.messages[1].blocks[..], [ContentBlock::ToolCall { call_id, name, files, .. }]
        if call_id == "t1" && name == "read_file" && files == &["/work/app/a.rs".to_string()]));
    assert!(matches!(&session.messages[2].blocks[..], [ContentBlock::ToolResult { call_id, output, .. }]
        if call_id == "t1" && output == &json!({"output": "fn login() {}"})));
}
