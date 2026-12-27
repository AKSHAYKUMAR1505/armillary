//! Kimi Code sessions as the published versions write them. The files here are invented; their shape follows the
//! source of MoonshotAI/kimi-code (0.2.0 to 2.11.1) and the sample sessions in its packages/testkit/corpus.

use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::{ContentBlock, ImportBatch, NormalizedSession, ReadStatus, UsageSemantics};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn write_session(root: &Path, folder: &str, state: &Value, wire: &[Value]) {
    let dir = root.join("sessions/wd_app_0a1b2c3d4e5f").join(folder);
    fs::create_dir_all(dir.join("agents/main")).unwrap();
    fs::write(dir.join("state.json"), state.to_string()).unwrap();
    let lines: String = wire.iter().map(|line| format!("{line}\n")).collect();
    fs::write(dir.join("agents/main/wire.jsonl"), lines).unwrap();
}

fn read(root: &Path) -> Vec<ImportBatch> {
    AdapterEngine::fixture_batches(&get_builtin_adapter("kimi-code-cli").unwrap(), root).unwrap()
}

fn only(mut batches: Vec<ImportBatch>) -> NormalizedSession {
    assert_eq!(batches.len(), 1, "{batches:?}");
    assert_eq!(batches[0].read_status, ReadStatus::Complete);
    assert_eq!(batches[0].sessions.len(), 1, "the session is missing");
    batches[0].sessions.remove(0)
}

/// Role, time and what there is to see, one line for each message.
fn shown(session: &NormalizedSession) -> Vec<String> {
    let block = |b: &ContentBlock| match b {
        ContentBlock::Text { text } => text.clone(),
        ContentBlock::ToolCall { call_id, name, input, files, .. } => format!("{call_id} {name} {input} {files:?}"),
        ContentBlock::ToolResult { call_id, output, is_error } => format!("{call_id} {output} {is_error:?}"),
        ContentBlock::Attachment { reference, mime_type, label } => format!("{reference} {mime_type:?} {label:?}"),
        other => panic!("{other:?}"),
    };
    let line = |m: &orrery_adapters::model::Message| {
        format!("{} {:?}: {}", m.role, m.at, m.blocks.iter().map(block).collect::<Vec<_>>().join(" | "))
    };
    session.messages.iter().map(line).collect()
}

fn step(at: i64, event: Value) -> Value {
    json!({"type": "context.append_loop_event", "agentId": "main", "event": event, "time": at})
}

fn message(at: i64, origin: Value, text: &str) -> Value {
    json!({"type": "context.append_message", "agentId": "main", "time": at, "message": {
        "role": "user", "content": [{"type": "text", "text": text}], "toolCalls": [], "origin": origin}})
}

#[test]
fn a_session_of_the_current_version_is_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let id = "session_11111111-2222-4333-8444-555555555555";
    let state = json!({"id": id, "version": 2, "cwd": "/work/app", "archived": false,
        "agents": {"main": {"homedir": "/h/agents/main", "type": "main"}}, "custom": {}, "title": "Fix the parser",
        "titleKind": "generated", "createdAt": 1_798_000_000_000_i64, "updatedAt": 1_798_000_060_000_i64,
        "lastPrompt": "Fix the parser", "lastTurnReason": "completed", "isCustomTitle": false});
    let usage = |at: i64, scope: &str, other: u64, output: u64| json!({"type": "usage.record", "agentId": "main", "model": "coding",
        "usage": {"inputOther": other, "output": output, "inputCacheRead": 1000, "inputCacheCreation": 10}, "usageScope": scope, "time": at});
    let wire = [
        json!({"type": "metadata", "protocol_version": "1.5", "created_at": 1_798_000_000_000_i64, "min_protocol_version": "1.5"}),
        json!({"type": "profile.bind", "agentId": "main", "modelAlias": "coding", "systemPrompt": "You are Kimi", "time": 1}),
        json!({"type": "turn.prompt", "agentId": "main", "input": [{"type": "text", "text": "Fix the parser"}], "origin": {"kind": "user"}, "time": 2}),
        message(3, json!({"kind": "user"}), "Fix the parser"),
        message(4, json!({"kind": "injection", "variant": "date_change"}), "<system-reminder>a date</system-reminder>"),
        step(5, json!({"type": "step.begin", "uuid": "s1", "turnId": "0", "step": 1})),
        usage(6, "turn", 100, 20),
        step(7, json!({"type": "content.part", "uuid": "p0", "stepUuid": "s1", "part": {"type": "think", "think": "hmm"}})),
        step(8, json!({"type": "content.part", "uuid": "p1", "stepUuid": "s1", "part": {"type": "text", "text": "I read it first."}})),
        step(9, json!({"type": "tool.call", "uuid": "t1", "stepUuid": "s1", "toolCallId": "call_0", "callIndex": 0, "name": "Read", "args": {"path": "src/parser.rs"}})),
        step(10, json!({"type": "tool.call", "uuid": "t2", "stepUuid": "s1", "toolCallId": "call_1", "callIndex": 1, "name": "Bash", "argsRaw": "{\"command\":", "argumentsError": "not JSON"})),
        step(11, json!({"type": "tool.result", "parentUuid": "t1", "toolCallId": "call_0", "result": {"output": "fn parse() {}", "durationMs": 1}})),
        step(12, json!({"type": "tool.result", "parentUuid": "t2", "toolCallId": "call_1", "result": {"output": [{"type": "text", "text": "bad"}, {"type": "text", "text": "arguments"}], "isError": true}})),
        step(13, json!({"type": "step.end", "uuid": "s1", "turnId": "0", "step": 1, "finishReason": "tool_use", "model": "kimi-k3"})),
        json!({"type": "context.apply_compaction", "agentId": "main", "summary": "The parser was read.", "contextSummary": "long", "time": 14}),
        step(15, json!({"type": "step.begin", "uuid": "s2", "turnId": "0", "step": 2})),
        usage(16, "turn", 50, 7),
        step(17, json!({"type": "content.part", "uuid": "p2", "stepUuid": "s2", "part": {"type": "text", "text": "Done."}})),
        step(18, json!({"type": "step.end", "uuid": "s2", "turnId": "0", "step": 2, "finishReason": "end_turn"})),
        json!({"type": "turn.ended", "agentId": "main", "turnId": 0, "reason": "completed", "time": 19}),
    ];
    write_session(dir.path(), id, &state, &wire);
    // Two more files beside it: messages to the user, and the log of a subagent.
    let folder = dir.path().join("sessions/wd_app_0a1b2c3d4e5f").join(id);
    fs::create_dir_all(folder.join("notify")).unwrap();
    fs::write(folder.join("notify/state.json"), r#"{"id":"n1","version":1,"items":[]}"#).unwrap();
    fs::create_dir_all(folder.join("agents/agent-0")).unwrap();
    fs::write(folder.join("agents/agent-0/wire.jsonl"), "{}\n").unwrap();

    let session = only(read(dir.path()));
    assert_eq!(
        shown(&session),
        [
            "user Some(3): Fix the parser",
            "system Some(4): <system-reminder>a date</system-reminder>",
            "assistant Some(8): I read it first.",
            r#"assistant Some(9): call_0 Read {"path":"src/parser.rs"} ["src/parser.rs"]"#,
            r#"assistant Some(10): call_1 Bash "{\"command\":" []"#,
            r#"tool Some(11): call_0 "fn parse() {}" None"#,
            r#"tool Some(12): call_1 "bad\narguments" Some(true)"#,
            "system Some(14): The parser was read.",
            "assistant Some(17): Done.",
        ]
    );
    let s = &session.session;
    assert_eq!(s.native_id.as_deref(), Some(id));
    assert_eq!((s.project_root.as_deref(), s.title.as_deref()), (Some("/work/app"), Some("Fix the parser")));
    assert_eq!((s.started_at, s.ended_at), (Some(1_798_000_000_000), None), "updatedAt changes while it runs");
    assert_eq!((s.status.as_str(), s.completion.is_some(), s.turns), ("unknown", false, 1));
    assert_eq!(s.model.as_deref(), Some("kimi-k3"), "the model that answered, before its name in the settings");
    assert_eq!(s.usage.semantics, UsageSemantics::Delta);
    assert_eq!((s.usage.input_tokens, s.usage.output_tokens), (Some(2170), Some(27)));
}

/// A new session has no title yet, and one without a prompt no words.
#[test]
fn a_session_without_a_title_or_a_message_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let state = json!({"id": "session_new", "version": 2, "cwd": "/work/app", "createdAt": 5, "updatedAt": 5});
    write_session(dir.path(), "session_new", &state, &[json!({"type": "metadata", "protocol_version": "1.5", "created_at": 5})]);
    let session = only(read(dir.path()));
    assert_eq!((session.session.title, session.session.ended_at, session.messages.len()), (None, None, 0));
}

/// Up to 0.23, and with the older engine up to 0.41: times as text, and no id but the name of the folder.
#[test]
fn a_session_of_the_older_engine_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let id = "session_99999999-2222-4333-8444-555555555555";
    let state = json!({"createdAt": "2026-07-01T09:00:00.000Z", "updatedAt": "2026-07-01T09:05:00.000Z", "title": "Say hello",
        "isCustomTitle": false, "lastPrompt": "Say hello", "agents": {}, "custom": {}});
    let wire = [
        json!({"type": "metadata", "protocol_version": "1.4", "created_at": 1}),
        json!({"type": "config.update", "cwd": "/work/old", "modelAlias": "kimi-for-coding", "time": 2}),
        message(3, json!({"kind": "user"}), "Say hello"),
        step(4, json!({"type": "step.begin", "uuid": "s1", "turnId": "0", "step": 1})),
        step(5, json!({"type": "content.part", "uuid": "p1", "stepUuid": "s1", "part": {"type": "text", "text": "Hello."}})),
        step(6, json!({"type": "step.end", "uuid": "s1", "turnId": "0", "step": 1})),
        message(7, json!({"kind": "background_task", "taskId": "b1"}), "a task ended"),
    ];
    write_session(dir.path(), id, &state, &wire);
    let session = only(read(dir.path()));
    assert_eq!(shown(&session), ["user Some(3): Say hello", "assistant Some(5): Hello.", "system Some(7): a task ended"]);
    let s = &session.session;
    assert_eq!((s.native_id.as_deref(), s.project_root.as_deref()), (Some(id), Some("/work/old")));
    assert_eq!((s.model.as_deref(), s.title.as_deref()), (Some("kimi-for-coding"), Some("Say hello")));
    assert_eq!((s.started_at, s.ended_at), (Some(1_782_896_400_000), None));
}

/// `kimi migrate` writes the history of the earlier Kimi CLI: whole messages without a time, in protocol 1.0. The
/// next start of Kimi Code writes the same calls without `function`.
#[test]
fn a_history_taken_over_from_the_earlier_cli_is_read() {
    let state = json!({"createdAt": "2026-07-01T09:00:00.000Z", "updatedAt": "2026-07-01T09:05:00.000Z", "title": "Imported session"});
    let read_with = |call: Value| {
        let dir = tempfile::tempdir().unwrap();
        let line = |message: Value| json!({"type": "context.append_message", "message": message});
        let wire = [
            json!({"type": "metadata", "protocol_version": "1.0", "created_at": 1}),
            line(json!({"role": "user", "content": [{"type": "text", "text": "List it"}, {"type": "image_url", "imageUrl": {"url": "data:image/png;base64,AAAA"}}], "toolCalls": []})),
            line(json!({"role": "assistant", "content": [{"type": "text", "text": "Yes."}], "toolCalls": [call]})),
            line(json!({"role": "tool", "content": [{"type": "text", "text": "a.txt"}], "toolCalls": [], "toolCallId": "c1"})),
        ];
        write_session(dir.path(), "ses_old", &state, &wire);
        shown(&only(read(dir.path())))
    };
    let arguments = r#"{"path":"."}"#;
    let before = read_with(json!({"type": "function", "id": "c1", "function": {"name": "Glob", "arguments": arguments}}));
    assert_eq!(
        before,
        [
            r#"user Some(1782896400000): List it | inline image Some("image/png") Some("image")"#,
            r#"assistant None: Yes. | c1 Glob {"path":"."} ["."]"#,
            r#"tool None: c1 "a.txt" None"#,
        ]
    );
    assert_eq!(read_with(json!({"type": "function", "id": "c1", "name": "Glob", "arguments": arguments})), before);
}

/// Every prefix of the log is what a scan can find while the agent works. The messages it gives must be the first
/// ones of what the whole log gives, or the archive refuses the session from then on.
#[test]
fn more_of_the_log_only_adds_messages() {
    let dir = tempfile::tempdir().unwrap();
    let state = json!({"id": "s", "version": 2, "createdAt": 1, "updatedAt": 2});
    let call = |at: i64, n: u32| step(at, json!({"type": "tool.call", "uuid": format!("t{n}"), "stepUuid": "s1", "toolCallId": format!("c{n}"), "name": "Bash", "args": {}}));
    let wire = [
        message(1, json!({"kind": "user"}), "go"),
        step(2, json!({"type": "step.begin", "uuid": "s1", "turnId": "0", "step": 1})),
        step(3, json!({"type": "content.part", "uuid": "p1", "stepUuid": "s1", "part": {"type": "text", "text": "part"}})),
        call(4, 1),
        call(5, 2),
        // Written while the calls run.
        message(6, json!({"kind": "user"}), "and this"),
        step(7, json!({"type": "tool.result", "toolCallId": "c2", "result": {"output": "two"}})),
        // c1 never gets its result: the program was stopped, and the user goes on later.
        message(8, json!({"kind": "user"}), "again"),
        step(9, json!({"type": "step.begin", "uuid": "s2", "turnId": "1", "step": 1})),
        json!({"type": "context.undo", "count": 1, "time": 10}),
        step(11, json!({"type": "content.part", "uuid": "p2", "stepUuid": "s2", "part": {"type": "text", "text": "end"}})),
    ];
    write_session(dir.path(), "s", &state, &wire);
    let whole = only(read(dir.path())).messages;
    assert_eq!(whole.len(), 8);
    for n in 0..wire.len() {
        write_session(dir.path(), "s", &state, &wire[..n]);
        let part = only(read(dir.path())).messages;
        assert_eq!(part[..], whole[..part.len()], "after {n} lines");
    }
}

/// The user archives a session to say that it is over, and can bring it back.
#[test]
fn only_an_archived_session_is_over() {
    let read_with = |more: Value| {
        let dir = tempfile::tempdir().unwrap();
        let mut state = json!({"id": "s", "version": 2, "createdAt": 1, "updatedAt": 9, "lastTurnReason": "completed"});
        state.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        write_session(dir.path(), "s", &state, &[message(1, json!({"kind": "user"}), "go")]);
        let s = only(read(dir.path())).session;
        (s.status, s.ended_at, s.completion.map(|c| c.detail))
    };
    let running = ("unknown".to_string(), None, None);
    assert_eq!(read_with(json!({})), running);
    assert_eq!(read_with(json!({"archived": false, "archivedAt": 7})), running);
    let over = Some("session archived in Kimi Code".to_string());
    assert_eq!(read_with(json!({"archived": true, "archivedAt": 7})), ("completed".into(), Some(7), over.clone()));
    assert_eq!(read_with(json!({"archived": true})), ("completed".into(), None, over));
}

/// `{...parsed, createdAt, updatedAt, title, forkedFrom}` in the older engine: the id stays the one of the first session.
#[test]
fn a_fork_with_the_id_of_its_origin_goes_by_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = json!({"id": "session_a", "version": 2, "createdAt": 1, "updatedAt": 2});
    let wire = [message(1, json!({"kind": "user"}), "go")];
    write_session(dir.path(), "session_a", &state, &wire);
    state["forkedFrom"] = "session_a".into();
    write_session(dir.path(), "session_b", &state, &wire);
    let ids: Vec<_> = read(dir.path()).into_iter().map(|b| b.sessions[0].session.native_id.clone().unwrap()).collect();
    assert_eq!(ids, ["session_b", "session_a"], "the fork first, see drop_fork_under_another_id in the archive");
}
