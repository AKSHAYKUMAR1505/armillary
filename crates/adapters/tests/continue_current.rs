//! Invented sessions as continuedev/continue v2.1.0-vscode (b238c1f11f) saves them: core/util/history.ts,
//! gui/src/redux/thunks/streamResponseAfterToolCall.ts and extensions/cli/src/services/ChatHistoryService.ts.
use orrery_adapters::builtins::get_builtin_adapter;
use orrery_adapters::engine::AdapterEngine;
use orrery_adapters::model::{ContentBlock, Message};
use serde_json::{json, Value};

const ID: &str = "12345678-1234-4123-8123-123456789abc";

/// An answer that calls one tool, with what the tool gave.
fn call(id: &str, status: &str, output: Value) -> Value {
    let call = json!({"id":id,"type":"function","function":{"name":"read_file","arguments":"{\"filepath\":\"blue.txt\"}"}});
    let mut state = json!({"toolCallId":id,"toolCall":call,"status":status,"parsedArgs":{"filepath":"blue.txt"}});
    if !output.is_null() {
        state["output"] = output;
    }
    json!({"message":{"role":"assistant","content":"","toolCalls":[call]},"contextItems":[],"toolCallStates":[state]})
}
fn item(content: &str) -> Value {
    json!({"name":"blue.txt","description":"blue.txt","content":content})
}
fn read(history: Vec<Value>) -> Vec<Message> {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let session = json!({"sessionId":ID,"title":"Read blue","workspaceDirectory":"/work","history":history});
    std::fs::write(dir.join(format!("{ID}.json")), serde_json::to_string_pretty(&session).unwrap()).unwrap();
    let batches = AdapterEngine::fixture_batches(&get_builtin_adapter("continue").unwrap(), temp.path()).unwrap();
    batches.into_iter().flat_map(|b| b.sessions).flat_map(|s| s.messages).collect()
}
fn results(messages: &[Message]) -> Vec<(String, Value, Option<bool>)> {
    messages.iter().flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::ToolResult { call_id, output, is_error } => Some((call_id.clone(), output.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_terminal_version_keeps_the_output_next_to_the_call() {
    let result = |text: &str| json!([{"content":text,"name":"Tool Result","description":"Tool execution result"}]);
    let read = read(vec![
        json!({"message":{"role":"user","content":"Read blue"},"contextItems":[]}),
        call("call_a", "done", result("Cerulean")),
        call("call_b", "errored", result("No such file")),
        call("call_c", "calling", Value::Null),
    ]);
    assert_eq!(read.len(), 4);
    assert_eq!(results(&read), [
        ("call_a".to_string(), json!("Cerulean"), Some(false)),
        ("call_b".to_string(), json!("No such file"), Some(true)),
    ]);
}

#[test]
fn the_editor_repeats_the_output_in_a_message_and_it_is_told_once() {
    let output = json!([item("Cerulean"), item("Azure")]);
    let message = |id: &str, text: &str| json!({"message":{"role":"tool","content":text,"toolCallId":id,"id":"m"},"contextItems":[]});
    let read = read(vec![
        call("call_a", "done", output.clone()),
        message("call_a", "Cerulean\n\nAzure"),
        // Stopped before the message was written, or it was written empty.
        call("call_b", "canceled", output.clone()),
        message("call_c", ""),
        call("call_c", "done", output),
    ]);
    let told: Vec<_> = read.iter().flat_map(|m| &m.blocks)
        .filter_map(|b| match b { ContentBlock::Text { text } => Some(text.as_str()), _ => None })
        .collect();
    assert_eq!(told, ["Cerulean\n\nAzure"]);
    assert_eq!(results(&read), [
        ("call_b".to_string(), json!("Cerulean\n\nAzure"), None),
        ("call_c".to_string(), json!("Cerulean\n\nAzure"), Some(false)),
    ]);
}

#[test]
fn an_output_that_is_text_or_empty_goes_on_working() {
    let read = read(vec![call("call_a", "done", json!("Cerulean")), call("call_b", "done", json!([]))]);
    assert_eq!(results(&read), [("call_a".to_string(), json!("Cerulean"), Some(false))]);
}
