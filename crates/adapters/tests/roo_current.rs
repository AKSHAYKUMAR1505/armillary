//! An invented task as RooCodeInc/Roo-Code v3.54.0 writes it: src/core/task/Task.ts (addToApiConversationHistory gives
//! each message its own `ts`; the list for the screen has more entries than that) and
//! src/core/task-persistence/taskMetadata.ts (`ts` of the task is the time of its last message).
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::get_builtin_adapter;
use orrery_adapters::model::NormalizedSession;
use serde_json::{json, Value};

/// 2026-12-24T15:00:00Z
const START: i64 = 1_798_124_400_000;

fn read(api: Value) -> NormalizedSession {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("tasks/t1");
    std::fs::create_dir_all(&dir).unwrap();
    let ui = json!([
        {"ts": START, "type": "say", "say": "text", "text": "Read the file"},
        {"ts": START + 100, "type": "say", "say": "api_req_started", "text": "{}"},
        {"ts": START + 4000, "type": "say", "say": "reasoning", "text": "hm"},
        {"ts": START + 5000, "type": "ask", "ask": "tool", "text": "{\"tool\":\"readFile\"}"},
        {"ts": START + 60_100, "type": "say", "say": "api_req_started", "text": "{}"},
        {"ts": START + 90_000, "type": "say", "say": "completion_result", "text": "It is blue."},
    ]);
    let item = json!({"id": "t1", "number": 1, "ts": START + 90_000, "task": "Read the file", "tokensIn": 30, "tokensOut": 3,
        "totalCost": 0, "size": 1, "workspace": "/work", "mode": "code"});
    for (name, value) in [("ui_messages.json", ui), ("api_conversation_history.json", api), ("history_item.json", item)] {
        std::fs::write(dir.join(name), value.to_string()).unwrap();
    }
    AdapterEngine::process_fixture_dir(&get_builtin_adapter("roo-code").unwrap(), home.path()).unwrap().remove(0)
}
fn conversation() -> Value {
    json!([
        {"role": "user", "content": [{"type": "text", "text": "Read the file"}], "ts": START + 50},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "read_file", "input": {"path": "a"}}], "ts": START + 5000},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": "blue"}], "ts": START + 60_000},
        {"role": "assistant", "content": [{"type": "text", "text": "It is blue."}], "ts": START + 90_000},
    ])
}

#[test]
fn a_task_has_the_times_roo_code_wrote() {
    let task = read(conversation());
    let times: Vec<_> = task.messages.iter().map(|m| m.at.unwrap() - START).collect();
    assert_eq!(times, [50, 5000, 60_000, 90_000]);
    assert_eq!((task.session.started_at, task.session.ended_at), (Some(START), Some(START + 90_000)));
}

/// Older versions wrote no time next to a message.
#[test]
fn messages_without_times_of_their_own_keep_those_of_the_screen_list() {
    let mut old = conversation();
    for message in old.as_array_mut().unwrap() {
        message.as_object_mut().unwrap().remove("ts");
    }
    let task = read(old);
    let times: Vec<_> = task.messages.iter().map(|m| m.at.unwrap() - START).collect();
    assert_eq!(times, [0, 100, 4000, 5000]);
    assert_eq!(task.session.started_at, Some(START));
}
