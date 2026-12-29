//! Invented chats as packages/core/src/services/chatRecordingService.ts of QwenLM/qwen-code v0.32.0 (7d4842bec5)
//! writes them.
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{taken_back_id, ContentBlock, NormalizedSession};
use serde_json::{json, Value};

/// createBaseRecord: `after` is the record before this one in the conversation.
fn record(id: &str, after: Option<&str>, kind: &str) -> Value {
    json!({"uuid": id, "parentUuid": after, "sessionId": "s", "timestamp": "2026-12-01T12:00:00.000Z", "type": kind,
           "cwd": "/work", "version": "0.32.0", "gitBranch": "main"})
}
fn user(id: &str, after: Option<&str>, text: &str) -> Value {
    let mut r = record(id, after, "user");
    r["message"] = json!({"role": "user", "parts": [{"text": text}]});
    r
}
fn reply(id: &str, after: &str, text: &str) -> Value {
    let mut r = record(id, Some(after), "assistant");
    r["model"] = json!("qwen3-coder");
    r["message"] = json!({"role": "model", "parts": [{"text": text}]});
    r["usageMetadata"] = json!({"promptTokenCount": 10, "candidatesTokenCount": 1, "totalTokenCount": 11});
    r
}
fn system(id: &str, after: Option<&str>, subtype: &str) -> Value {
    let mut r = record(id, after, "system");
    r["subtype"] = json!(subtype);
    r["systemPayload"] = json!({});
    r
}
fn read(lines: &[Value]) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("tmp/work/chats");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("s.jsonl"), lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("qwen-code").unwrap(), home.path()).unwrap()
}
/// The words of the conversation, and of what was taken back in it.
fn words(lines: &[Value]) -> (Vec<String>, Vec<String>) {
    let sessions = read(lines);
    let of = |id: &str| -> Vec<String> {
        sessions.iter().filter(|s| s.session.native_id.as_deref() == Some(id)).flat_map(|s| &s.messages)
            .flat_map(|m| &m.blocks)
            .filter_map(|b| match b { ContentBlock::Text { text } => Some(text.clone()), _ => None })
            .collect()
    };
    (of("s"), of(&taken_back_id("s")))
}
fn told(now: &[&str], back: &[&str]) -> (Vec<String>, Vec<String>) {
    let own = |words: &[&str]| words.iter().map(|w| w.to_string()).collect();
    (own(now), own(back))
}

#[test]
fn a_rewind_takes_the_turns_out_of_the_conversation() {
    let sessions = read(&[
        user("u1", None, "Paint it"), reply("a1", "u1", "Which colour?"),
        user("u2", Some("a1"), "Blue"), reply("a2", "u2", "It is blue."),
        system("r", Some("a1"), "rewind"), system("m", Some("r"), "session_model"),
        user("u3", Some("m"), "Green"), reply("a3", "u3", "It is green."),
    ]);
    assert_eq!(sessions.len(), 2);
    let back = sessions.iter().find(|s| s.session.native_parent_id.is_some()).unwrap();
    let now = sessions.iter().find(|s| s.session.native_parent_id.is_none()).unwrap();
    assert_eq!(now.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 2, 7, 8]);
    assert_eq!(back.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), [3, 4]);
    assert_eq!(back.session.native_id, Some(taken_back_id("s")));
    assert_eq!(back.session.parent_id.as_ref(), Some(&now.session.id));
    assert_eq!(back.session.title.as_deref(), Some("Taken back: Blue"));
    assert_eq!((now.session.usage.input_tokens, back.session.usage.input_tokens), (Some(20), Some(10)));
}

#[test]
fn a_rewind_to_the_start_and_another_one_take_back_all_they_left() {
    let start = [user("u1", None, "One"), reply("a1", "u1", "First"), system("r1", None, "rewind")];
    assert_eq!(words(&start), told(&[], &["One", "First"]));
    let on = [user("u2", Some("r1"), "Two"), reply("a2", "u2", "Second"), system("r2", Some("r1"), "rewind"), user("u3", Some("r2"), "Three")];
    assert_eq!(words(&[&start[..], &on].concat()), told(&["Three"], &["One", "First", "Two", "Second"]));
}

#[test]
fn a_compressed_chat_and_records_beside_it_stay_whole() {
    // A summary is for the model only, and the title is written again beside the conversation.
    let lines = [
        user("u1", None, "One"), system("t", Some("u1"), "custom_title"), reply("a1", "u1", "First"),
        system("c", Some("a1"), "chat_compression"), user("u2", Some("c"), "Two"),
        system("x", Some("a1"), "session_artifact_event"),
    ];
    assert_eq!(words(&lines), told(&["One", "First", "Two"], &[]));
    assert_eq!(read(&lines).len(), 1);
}

#[test]
fn records_that_do_not_lead_to_the_start_take_nothing_back() {
    // An early version named no record before a record.
    let mut early = [user("u1", None, "One"), reply("a1", "u1", "First"), user("u2", None, "Two")];
    for r in &mut early {
        r.as_object_mut().unwrap().remove("parentUuid");
    }
    assert_eq!(words(&early), told(&["One", "First", "Two"], &[]));
    // A record is missing. What was left after it is still known.
    let gap = [user("u1", None, "One"), user("u2", Some("lost"), "Two"), reply("a2", "u2", "Second"), system("r", Some("u2"), "rewind")];
    assert_eq!(words(&gap), told(&["One", "Two"], &["Second"]));
    // They name each other.
    let round = [user("u1", Some("a1"), "One"), reply("a1", "u1", "First"), user("u0", None, "Zero"), system("e", Some("a1"), "rewind")];
    assert_eq!(words(&round), told(&["One", "First", "Zero"], &[]));
}

/// archiveSessions in packages/core/src/services/sessionService.ts of v0.34.0 moves the file of a chat.
#[test]
fn an_archived_chat_is_read() {
    let home = tempfile::tempdir().unwrap();
    for (dir, id) in [("projects/work/chats", "s"), ("projects/work/chats/archive", "t")] {
        let dir = home.path().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut line = user("u1", None, "Blue");
        line["sessionId"] = json!(id);
        std::fs::write(dir.join(format!("4d0e6b1c-1111-4222-8333-44445555666{id}.jsonl")), format!("{line}\n")).unwrap();
    }
    // The list of what was archived when, beside the chats (session-archive-metadata.ts), is not a chat.
    let list = json!({"v": 1, "op": "archive", "sessionId": "t", "archivedAt": "2026-12-02T12:00:00.000Z"});
    std::fs::write(home.path().join("projects/work/chats/archive/archive-meta.jsonl"), format!("{list}\n")).unwrap();
    let sessions = AdapterEngine::process_fixture_dir(&get_builtin_adapter("qwen-code").unwrap(), home.path()).unwrap();
    let mut ids: Vec<_> = sessions.iter().map(|s| s.session.native_id.as_deref().unwrap()).collect();
    ids.sort();
    assert_eq!(ids, ["s", "t"]);
}
