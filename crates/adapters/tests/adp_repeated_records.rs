//! A history can hold one message more than once: a line written twice, or a reply that is saved again each
//! time it changes. The transcript has it once.

use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{ContentBlock, NormalizedSession};
use serde_json::{json, Value};

fn read(agent: &str, path: &str, lines: &[Value]) -> Result<NormalizedSession, String> {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let adapter = get_builtin_adapter(agent).unwrap();
    let mut sessions = AdapterEngine::process_fixture_dir(&adapter, home.path()).map_err(|e| e.to_string())?;
    let session = sessions.remove(0);
    let mut ids: Vec<_> = session.messages.iter().map(|m| &m.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), session.messages.len(), "the archive refuses a session that has one id twice");
    Ok(session)
}

fn tokens(session: &NormalizedSession) -> (Option<u64>, Option<u64>) {
    (session.session.usage.input_tokens, session.session.usage.output_tokens)
}

/// google-gemini/gemini-cli, packages/core/src/services/chatRecordingService.ts (main, read 2026-12-24):
/// a changed message is appended whole under its id, and the last one is used when the chat is loaded.
#[test]
fn gemini_reply_that_is_saved_again_is_one_message() {
    let header = json!({"sessionId": "g1", "projectHash": "abc", "startTime": "2026-12-24T15:00:00.000Z", "kind": "main"});
    let reply = json!({"id": "m2", "timestamp": "2026-12-24T15:00:02.000Z", "type": "gemini", "content": "Reading.",
                       "model": "gemini-3-pro"});
    let mut counted = reply.clone();
    counted["tokens"] = json!({"input": 100, "output": 20});
    let mut called = counted.clone();
    called["toolCalls"] = json!([{"id": "t1", "name": "read_file", "args": {"file_path": "a.rs"}, "result": []}]);
    let session = read("gemini-cli", "tmp/abc/chats/session-1.jsonl", &[
        header,
        json!({"id": "m1", "timestamp": "2026-12-24T15:00:01.000Z", "type": "user", "content": [{"text": "fix the login"}]}),
        reply,
        counted,
        json!({"id": "m3", "timestamp": "2026-12-24T15:00:04.000Z", "type": "user", "content": [{"text": "thanks"}]}),
        called,
    ])
    .unwrap();
    let ids: Vec<_> = session.messages.iter().map(|m| m.native_id.as_deref().unwrap()).collect();
    assert_eq!(ids, ["m1", "m2", "m3"], "in the place where each message began");
    assert_eq!(session.messages[1].blocks.len(), 3, "the last version has the text, the call and its result");
    assert_eq!(tokens(&session), (Some(100), Some(20)));
    assert_eq!(session.session.model.as_deref(), Some("gemini-3-pro"));
}

/// A part of a Gemini message is text, a file, or the other half of a tool call that `toolCalls` has too.
#[test]
fn gemini_parts_that_are_not_text_do_not_refuse_the_session() {
    let session = read("gemini-cli", "tmp/abc/chats/session-1.jsonl", &[
        json!({"sessionId": "g1", "projectHash": "abc", "startTime": "2026-12-24T15:00:00.000Z", "kind": "main"}),
        json!({"id": "m1", "timestamp": "2026-12-24T15:00:01.000Z", "type": "user", "content": [
            {"text": "what is this"},
            {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}},
            {"functionResponse": {"id": "t1", "name": "read_file", "response": {"output": "x"}}}
        ]}),
    ])
    .unwrap();
    let blocks = &session.messages[0].blocks;
    assert_eq!(blocks.len(), 2);
    assert!(matches!(&blocks[1], ContentBlock::Attachment { reference, mime_type, .. }
        if reference == "inline image" && mime_type.as_deref() == Some("image/png")), "never the data itself");
}

fn claude_like(uuid: &str, reply: &str, text: &str) -> Value {
    json!({"type": "assistant", "uuid": uuid, "sessionId": "s1", "timestamp": "2026-12-24T15:00:02.000Z", "cwd": "/work/app",
           "message": {"id": reply, "role": "assistant", "model": "m", "content": [{"type": "text", "text": text}],
                       "usage": {"input_tokens": 100, "output_tokens": 20}}})
}
const CLAUDE_LIKE: [(&str, &str); 3] = [
    ("claude-code", "projects/app/s.jsonl"),
    ("iflow-cli", ".iflow/projects/app/session-s1.jsonl"),
    ("qoder-cli", "projects/app/s1.jsonl"),
];

#[test]
fn a_line_that_is_written_twice_is_one_message() {
    for (agent, path) in CLAUDE_LIKE {
        let line = claude_like("u1", "r1", "Done.");
        let session = read(agent, path, &[line.clone(), line]).unwrap_or_else(|e| panic!("{agent}: {e}"));
        assert_eq!(session.messages.len(), 1, "{agent}");
        assert_eq!(tokens(&session), (Some(100), Some(20)), "{agent}");
    }
}

#[test]
fn a_reply_in_several_lines_counts_its_tokens_once() {
    for (agent, path) in CLAUDE_LIKE {
        let session = read(agent, path, &[claude_like("u1", "r1", "One."), claude_like("u2", "r1", "Two.")]).unwrap();
        assert_eq!(session.messages.len(), 2, "{agent}");
        assert_eq!(tokens(&session), (Some(100), Some(20)), "{agent}");
    }
}
