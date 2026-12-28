//! Invented chats as packages/core/src/services/chatRecordingService.ts of google-gemini/gemini-cli v0.74.1
//! (b562fd5bb5) writes them.
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::{taken_back_id, ContentBlock, NormalizedSession};
use serde_json::{json, Value};

const TIME: &str = "2026-12-01T12:00:00.000Z";

fn header(id: &str, kind: &str) -> Value {
    json!({"sessionId": id, "projectHash": "abc", "startTime": TIME, "lastUpdated": TIME, "kind": kind})
}
fn user(id: &str, text: &str) -> Value {
    json!({"id": id, "timestamp": TIME, "type": "user", "content": [{"text": text}]})
}
/// recordMessage saves the text of a reply as a string, with the tokens of its request.
fn reply(id: &str, text: &str) -> Value {
    json!({"id": id, "timestamp": TIME, "type": "gemini", "content": text, "thoughts": [],
           "tokens": {"input": 10, "output": 1, "cached": 0, "thoughts": 0, "tool": 0, "total": 11}, "model": "gemini-3-pro"})
}
/// updateMessagesFromHistory saves a message that only the history for the model has, with its parts.
fn from_history(id: &str, kind: &str, parts: Value) -> Value {
    json!({"id": id, "timestamp": TIME, "type": kind, "content": parts})
}
fn note(id: &str) -> Value {
    json!({"id": id, "timestamp": TIME, "type": "info", "content": "Request cancelled."})
}

fn read_at(path: &str, lines: &[Value]) -> Vec<NormalizedSession> {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("gemini-cli").unwrap(), home.path()).unwrap()
}
/// The words of the conversation, and of what was taken back in it.
fn read(lines: &[Value]) -> (Vec<String>, Vec<String>) {
    let mut all = vec![header("s", "main")];
    all.extend_from_slice(lines);
    let sessions = read_at("tmp/abc/chats/session-2026-12-01T12-00-s.jsonl", &all);
    let of = |id: &str| {
        sessions.iter().filter(|s| s.session.native_id.as_deref() == Some(id)).flat_map(texts).collect::<Vec<_>>()
    };
    let read = (of("s"), of(&taken_back_id("s")));
    assert_eq!(read.0.len() + read.1.len(), sessions.iter().flat_map(texts).count());
    read
}
fn texts(s: &NormalizedSession) -> Vec<String> {
    s.messages.iter().flat_map(|m| &m.blocks).filter_map(|b| match b {
        ContentBlock::Text { text } => Some(text.clone()),
        _ => None,
    }).collect()
}

#[test]
fn a_rewind_takes_the_turns_out_of_the_conversation() {
    let lines = [
        header("s", "main"), user("u1", "Paint it"), reply("a1", "Which colour?"),
        user("u2", "Blue\nplease"), reply("a2", "It is blue."), json!({"$rewindTo": "u2"}),
        user("u3", "Green"), reply("a3", "It is green."),
    ];
    let sessions = read_at("tmp/abc/chats/session-2026-12-01T12-00-s.jsonl", &lines);
    let [now, back] = &sessions.iter().map(|s| (s.session.native_parent_id.is_some(), s)).collect::<Vec<_>>()[..] else {
        panic!("{sessions:?}")
    };
    let (now, back) = if now.0 { (back.1, now.1) } else { (now.1, back.1) };
    assert_eq!(texts(now), ["Paint it", "Which colour?", "Green", "It is green."]);
    assert_eq!(texts(back), ["Blue\nplease", "It is blue."]);
    assert_eq!(back.session.native_parent_id.as_deref(), Some("s"));
    assert_eq!(back.session.parent_id.as_ref(), Some(&now.session.id));
    assert_eq!(back.session.title.as_deref(), Some("Taken back: Blue"));
    assert_eq!(now.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), [2, 3, 7, 8], "a message keeps its place");
    assert_eq!((now.session.usage.input_tokens, back.session.usage.input_tokens), (Some(20), Some(10)));
}

#[test]
fn a_cancelled_prompt_is_taken_back_also_beside_a_note() {
    let start = [user("u1", "Paint it"), reply("a1", "Blue."), user("u2", "Wait"), note("n1")];
    // The first sync after a reply also has its text again, as parts.
    let patch = json!({"$patch": {"updates": [{"id": "a1", "content": [{"text": "Blue."}]}], "removeIds": ["u2", "n1"]}});
    let read = read(&[&start[..], &[patch, user("u3", "Go on")]].concat());
    assert_eq!(read, (vec!["Paint it".into(), "Blue.".into(), "Go on".into()], vec!["Wait".into()]));
}

/// tryCompressChat starts again with a summary and copies of the last turns. The user keeps the whole chat on
/// the screen, so nothing was taken back, and no turn is there twice.
#[test]
fn a_compressed_chat_keeps_its_turns_once() {
    let result = json!([{"functionResponse": {"id": "t1", "name": "read_file", "response": {"output": "sky"}}}]);
    let mut called = reply("a2", "");
    called["toolCalls"] = json!([{"id": "t1", "name": "read_file", "args": {"file_path": "a"}, "status": "success",
        "timestamp": TIME, "result": result}]);
    let lines = [
        user("u1", "One"), reply("a1", "First"), user("u2", "Two"), called,
        from_history("r2", "user", result.clone()), reply("a3", "Second"), note("n1"),
        from_history("c1", "user", json!([{"text": "<state_snapshot>One</state_snapshot>"}])),
        from_history("c2", "gemini", json!([{"text": "Got it. Thanks for the additional context!"}])),
        from_history("c3", "user", json!([{"text": "Two"}])),
        from_history("c4", "gemini", json!([{"functionCall": {"id": "t1", "name": "read_file", "args": {"file_path": "a"}}}])),
        from_history("c5", "user", result.clone()),
        from_history("c6", "gemini", json!([{"text": "Second"}])),
        json!({"$patch": {"removeIds": ["u1", "a1", "u2", "a2", "r2", "a3", "n1"]}}),
        user("u4", "Three"), reply("a4", "Third"),
    ];
    let whole = ["One", "First", "Two", "Second", "<state_snapshot>One</state_snapshot>",
        "Got it. Thanks for the additional context!", "Three", "Third"];
    assert_eq!(read(&lines), (whole.map(str::to_owned).to_vec(), vec![]));
    // A rewind to a copied turn takes back the turn itself.
    let (now, back) = read(&[&lines[..], &[json!({"$rewindTo": "c3"})]].concat());
    assert_eq!(now, ["One", "First", "<state_snapshot>One</state_snapshot>", "Got it. Thanks for the additional context!"]);
    assert_eq!(back, ["Two", "Second", "Three", "Third"]);
}

fn compressed(copies: &[Value], removed: &[&str]) -> Vec<Value> {
    let mut lines = vec![
        from_history("c1", "user", json!([{"text": "<state_snapshot>"}])),
        from_history("c2", "gemini", json!([{"text": "Got it. Thanks for the additional context!"}])),
    ];
    lines.extend_from_slice(copies);
    lines.push(json!({"$patch": {"removeIds": removed}}));
    lines
}

/// geminiChat.ts saves a reply without HTML comments and invisible characters. The history, which is copied, has them.
#[test]
fn a_reply_with_a_comment_or_an_emoji_is_there_once() {
    let raw = "Use \u{200b}this:\n<!-- <!-- a --> page -->\n<b>\u{1f469}\u{200d}\u{1f4bb}</b> ";
    let saved = "Use this:\n page -->\n<b>\u{1f469}\u{1f4bb}</b>";
    let start = [user("u1", "One"), reply("a1", "First"), user("u2", "Two"), reply("a2", saved)];
    let copies = [from_history("c3", "user", json!([{"text": "Two"}])), from_history("c4", "gemini", json!([{"text": raw}]))];
    let lines = [&start[..], &compressed(&copies, &["u1", "a1", "u2", "a2"])].concat();
    let whole = ["One", "First", "Two", saved, "<state_snapshot>", "Got it. Thanks for the additional context!"];
    assert_eq!(read(&lines), (whole.map(str::to_owned).to_vec(), vec![]));
    // The next sync writes the reply over the saved one. That is no summary, so a cancel in it still counts.
    let sync = json!({"$patch": {"updates": [{"id": "a2", "content": [{"text": raw}]}], "removeIds": ["u3"]}});
    let read = read(&[&start[..], &[user("u3", "Wait"), sync]].concat());
    assert_eq!(read, (["One", "First", "Two", saved].map(str::to_owned).to_vec(), vec!["Wait".into()]));
}

/// coalesceConsecutiveRoles makes one copy of what the editor shows and the prompt, stripThoughts leaves out a turn
/// that has only thoughts, and a history that ends with one gets a note in its place.
#[test]
fn turns_of_one_side_in_a_row_are_there_once() {
    let answer = json!([{"functionResponse": {"id": "t1", "name": "ls", "response": {"output": "sky"}}}]);
    let mut called = reply("a2", "");
    called["toolCalls"] = json!([{"id": "t1", "name": "ls", "args": {}, "status": "success", "timestamp": TIME, "result": answer}]);
    let lines = [
        &[user("u1", "One"), reply("a1", "First"), user("e2", "The editor shows a.rs"), user("u2", "Two"), called,
          from_history("r2", "user", answer.clone()), reply("a3", "")][..],
        &compressed(&[
            from_history("c3", "user", json!([{"text": "The editor shows a.rs"}, {"text": "Two"}])),
            from_history("c4", "gemini", json!([{"functionCall": {"id": "t1", "name": "ls", "args": {}}}])),
            from_history("c5", "user", answer.clone()),
            from_history("c6", "gemini", json!([{"text": "[The previous response was interrupted before it completed.]"}])),
        ], &["u1", "a1", "e2", "u2", "a2", "r2", "a3"]),
    ].concat();
    let start = ["One", "First"].map(str::to_owned);
    let turn = ["The editor shows a.rs", "Two"].map(str::to_owned);
    let summary = ["<state_snapshot>", "Got it. Thanks for the additional context!"].map(str::to_owned);
    assert_eq!(read(&lines), ([&start[..], &turn, &summary].concat(), vec![]));
    let back = read(&[&lines[..], &[json!({"$rewindTo": "c3"})]].concat());
    assert_eq!(back, ([&start[..], &summary].concat(), turn.to_vec()));
}

/// When a request fails after the answer of a tool, closeUnansweredToolResponseTurn saves a note before the next
/// prompt. The compression can keep the chat from that prompt on, or from an earlier one.
#[test]
fn a_prompt_after_an_interrupted_reply_is_there_once() {
    let note = "[The previous response was interrupted before it completed.]";
    let answer = json!([{"functionResponse": {"id": "t1", "name": "ls", "response": {"output": "sky"}}}]);
    let mut called = reply("a2", "");
    called["toolCalls"] = json!([{"id": "t1", "name": "ls", "args": {}, "status": "success", "timestamp": TIME, "result": answer}]);
    let start = [
        user("u1", "One"), reply("a1", "First"), user("u2", "Two"), called, from_history("r2", "user", answer.clone()),
        from_history("n2", "gemini", json!([{"text": note}])), user("u3", "Three"), reply("a3", "Third"),
    ];
    let copies = [
        from_history("c3", "user", json!([{"text": "Two"}])),
        from_history("c4", "gemini", json!([{"functionCall": {"id": "t1", "name": "ls", "args": {}}}])),
        from_history("c5", "user", answer), from_history("c6", "gemini", json!([{"text": note}])),
        from_history("c7", "user", json!([{"text": "Three"}])), from_history("c8", "gemini", json!([{"text": "Third"}])),
    ];
    let before = ["One", "First", "Two", note];
    let summary = ["<state_snapshot>", "Got it. Thanks for the additional context!"];
    for kept in [&copies[4..], &copies[..]] {
        let lines = [&start[..], &compressed(kept, &["u1", "a1", "u2", "a2", "r2", "n2", "u3", "a3"])].concat();
        let whole = [&before[..], &["Three", "Third"], &summary].concat();
        assert_eq!(read(&lines), (whole.iter().map(|w| w.to_string()).collect(), vec![]), "{} copies", kept.len());
    }
    // A rewind to the copy of the prompt takes back the prompt, and not the answer before it.
    let lines = [&start[..], &compressed(&copies[4..], &["u1", "a1", "u2", "a2", "r2", "n2", "u3", "a3"]), &[json!({"$rewindTo": "c7"})]].concat();
    let left = [&before[..], &summary].concat();
    assert_eq!(read(&lines), (left.iter().map(|w| w.to_string()).collect(), vec!["Three".into(), "Third".into()]));
}

/// Words that were said again are no copies: only what came with the summary is.
#[test]
fn only_what_came_with_the_summary_is_a_copy() {
    let same = |a: &str, b: &str| [from_history(a, "user", json!([{"text": "Two"}])), from_history(b, "gemini", json!([{"text": "Second"}]))];
    let lines = [
        &[user("u1", "One"), reply("a1", "First"), user("u2", "Two"), reply("a2", "Second")][..],
        &compressed(&same("c3", "c4"), &["u1", "a1", "u2", "a2"]),
        &[user("u5", "Two"), reply("a5", "Second"), json!({"$patch": {"removeIds": ["c3", "c4"]}})],
    ].concat();
    let whole = ["One", "First", "Two", "Second", "<state_snapshot>", "Got it. Thanks for the additional context!", "Two", "Second"];
    assert_eq!(read(&lines), (whole.map(str::to_owned).to_vec(), vec![]));
    // Another tool was called, so the turns are not the same.
    let call = |id: &str| json!([{"functionCall": {"id": id, "name": "ls", "args": {}}}]);
    let lines = [
        &[user("u1", "One"), reply("a1", "First"), user("u2", "Two"), from_history("a2", "gemini", call("t1"))][..],
        &compressed(&[from_history("c3", "user", json!([{"text": "Two"}])), from_history("c4", "gemini", call("t2"))], &["u1", "a1", "u2", "a2"]),
    ].concat();
    assert_eq!(read(&lines).0.iter().filter(|w| *w == "Two").count(), 2);
}

/// local-executor.ts gives the compressed history the ids of the first messages.
#[test]
fn a_compressed_subagent_chat_keeps_its_words() {
    let lines = [
        user("u1", "One"), reply("a1", "First"), user("u2", "Two"), reply("a2", "Second"),
        json!({"$patch": {"updates": [{"id": "u1", "content": [{"text": "<state_snapshot>"}]},
            {"id": "a1", "content": [{"text": "Got it. Thanks for the additional context!"}]}], "removeIds": ["u2", "a2"]}}),
        user("u3", "Three"),
    ];
    assert_eq!(read(&lines), (["One", "First", "Two", "Second", "Three"].map(str::to_owned).to_vec(), vec![]));
}

/// toolOutputMaskingService.ts leaves a note for the model where a long result was.
#[test]
fn a_result_stays_whole_when_the_model_no_longer_gets_it() {
    let part = |output: &str| json!([{"functionResponse": {"id": "t1", "name": "ls", "response": {"output": output}}}]);
    let mut called = reply("a1", "");
    called["toolCalls"] = json!([{"id": "t1", "name": "ls", "args": {}, "status": "success", "timestamp": TIME, "result": part("sky")}]);
    let sessions = read_at("tmp/abc/chats/session-1.jsonl", &[
        header("s", "main"), user("u1", "Look"), called, from_history("r1", "user", part("sky")),
        json!({"$patch": {"updates": [{"id": "r1", "content": part("<tool_output_masked>")},
            {"id": "a1", "toolCalls": [{"id": "t1", "result": part("<tool_output_masked>")}]}]}}),
    ]);
    assert_eq!(sessions.len(), 1);
    let said = serde_json::to_string(&sessions[0].messages).unwrap();
    assert!(said.contains("sky") && !said.contains("masked"), "{said}");
}

/// A resumed chat leaves out prompts that look like commands (isIgnoredUserContent). Nobody took them back.
#[test]
fn a_prompt_that_is_skipped_on_resume_stays() {
    let lines = [user("u1", "One"), reply("a1", "First"), user("u2", "/work/app is the folder"),
        json!({"$patch": {"removeIds": ["u2"]}})];
    assert_eq!(read(&lines), (["One", "First", "/work/app is the folder"].map(str::to_owned).to_vec(), vec![]));
}

#[test]
fn a_subagent_chat_names_the_session_that_started_it() {
    let parent = "12345678-1234-4123-8123-123456789abc";
    let child = "87654321-1234-4123-8123-123456789abc";
    let sessions = read_at(&format!("tmp/abc/chats/{parent}/{child}.jsonl"), &[
        header(child, "subagent"), user("u1", "Find blue"), reply("a1", "Found."),
    ]);
    let [one] = &sessions[..] else { panic!("{sessions:?}") };
    assert_eq!(one.session.native_id.as_deref(), Some(child));
    assert_eq!(one.session.native_parent_id.as_deref(), Some(parent));
    assert_eq!(texts(one), ["Find blue", "Found."]);
}
