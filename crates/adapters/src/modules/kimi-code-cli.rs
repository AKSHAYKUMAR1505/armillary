// Kimi Code CLI history module.
//
// Verification sources:
// - https://moonshotai.github.io/kimi-code/en/configuration/data-locations.html
// - https://moonshotai.github.io/kimi-code/en/guides/sessions.html
// - https://github.com/MoonshotAI/kimi-code
//
// What the published versions write (source of 0.2.0 to 2.11.1, and the sample sessions of 2.4.1 to 2.10.2 in
// packages/testkit/corpus):
// - state.json. From 0.24 with `id`, `version` 2, `cwd` and times in milliseconds. The older engine, the only one up
//   to 0.23 and still there up to 0.41, has times as text, `workDir` or no folder at all, and no `id`: the session is
//   the name of its folder. Both engines used the same files, so a session can have an `id` and times as text.
//   `updatedAt` is the time of the last change of anything in it, also while the session runs.
// - agents/main/wire.jsonl, a log that only grows. What the user wrote is `context.append_message`. A reply is a row
//   of `context.append_loop_event` since the first versions: step.begin, content.part, tool.call, tool.result,
//   step.end. `turn.prompt` and `turn.steer` only repeat a message.
// `tool.begin`, `agentStates` and `usage` inside a message are in no published version. They are still read, because
// Armillary did so up to 0.1.8.

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::ReadBoundary;
use crate::credentials::is_credential_file;
use crate::engine::SourceContext;
use crate::model::{
    normalized_message_id, normalized_session_id, normalized_usage_id, stable_id, Checkpoint, ContentBlock,
    ImportBatch, ImportMode, Message, NormalizedSession, ReadStatus, Session,
    SourceProvenance, Usage, UsageObservation, UsageSemantics,
};
use super::{completion_from_native, shared::{extract_files_from_value, parse_timestamp_val}};
use crate::readers::jsonl::{parse_jsonl, ReaderError};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use walkdir::WalkDir;

/// One batch per `state.json`: each session carries its own file's provenance, and the archive
/// accepts a batch only when every session in it shares the batch's provenance.
pub fn process(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
) -> Result<Vec<ImportBatch>, Box<dyn std::error::Error>> {
    let mut batches = Vec::new();
    let mut forks = BTreeSet::new();

    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if entry.file_type().is_dir() || is_credential_file(path) {
            continue;
        }

        // Exclude credentials and tokens
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if file_name == "server.token" || file_name == "oauth.json" || file_name.ends_with(".token") {
            continue;
        }

        for comp in path.components() {
            if comp.as_os_str() == "credentials" {
                continue;
            }
        }

        // Beside the sessions' own files, notify/ in a session has a state.json about its messages to the user.
        let folder = path.parent().and_then(Path::file_name);
        if file_name == "state.json" && folder.is_none_or(|name| name != "notify") {
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");

            let source_bytes = match boundary.read(path) {
                Ok(b) => b,
                Err(_) => continue,
            };

            // The messages are in agents/main/wire.jsonl, a log that only grows, so its length is the
            // extent of the source: a shorter one is another file, and takes nothing from what was
            // accepted. The digest covers state.json too.
            let wire_path = path.with_file_name("agents/main/wire.jsonl");
            let wire_name = wire_path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            // The checkpoint belongs to state.json, and so does a failure: the next good read clears it.
            let wire = match boundary.read(&wire_path) {
                Ok(bytes) => Some(bytes),
                Err(ReaderError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    boundary.forget_refusal(&wire_path);
                    batches.push(super::shared::failed_part_batch(adapter, source, context, &relative, &wire_name, &e));
                    continue;
                }
            };
            let mut digest = crate::boundary::digest(&source_bytes.bytes);
            if let Some(wire) = &wire {
                super::shared::fold_digest(&mut digest, &crate::boundary::digest(&wire.bytes));
            }

            // Kimi Code saves state.json as a new file at every change of a title or a time. The log stays the
            // same file, and it has the messages, so it says whether this is still the source that was read before.
            let file_identity = if context.store.canonical_root.starts_with("fixture://") {
                format!("synthetic:{relative}")
            } else {
                wire.as_ref().unwrap_or(&source_bytes).file_identity.clone()
            };

            let provenance = SourceProvenance {
                store: context.store.clone(),
                source_id: source.id.clone().unwrap_or_else(|| "kimi-sessions".into()),
                adapter_id: adapter.id.clone(),
                adapter_version: adapter.adapter_version.clone(),
                source_path: relative.clone(),
                file_identity,
                generation: context.generation,
                checkpoint: Checkpoint {
                    revision: context.revision,
                    offset: wire.as_ref().map_or(0, |w| w.bytes.len() as u64),
                    records: 0,
                    digest,
                },
            };

            let state_doc = match crate::readers::json::parse_json(&source_bytes.bytes) {
                Ok(state_doc) => state_doc,
                Err(e) => {
                    let e = ReaderError::DamagedLine(e.to_string());
                    batches.push(super::shared::failed_file_batch(adapter, source, context, &relative, &e));
                    continue;
                }
            };
            let wire_content = match wire.map(|b| parse_jsonl(&b.bytes[..])).transpose() {
                Ok(records) => records,
                Err(e) => {
                    batches.push(super::shared::failed_part_batch(adapter, source, context, &relative, &wire_name, &e));
                    continue;
                }
            };

            let own = state_doc.get("id").and_then(Value::as_str).filter(|id| !id.is_empty());
            let folder = folder.and_then(|name| name.to_str());
            // The older engine copies state.json into a fork as it is, also the id of the session it came from.
            let forked = state_doc.get("forkedFrom").is_some_and(|from| !from.is_null());
            // Without an id in it, only the log beside it says that the file is about a session.
            let id = if forked { folder.or(own) } else { own.or(folder.filter(|_| wire_content.is_some())) };
            let Some(id) = id else {
                continue;
            };
            if forked {
                forks.insert(relative);
            }
            let session = parse_kimi_session(adapter, &provenance, id, &state_doc, wire_content.as_deref().unwrap_or(&[]));
            batches.push(ImportBatch {
                source: provenance,
                mode: ImportMode::Snapshot,
                read_status: ReadStatus::Complete,
                sessions: vec![session],
                diagnostics: vec![],
                live_updates: vec![],
            });
        }
    }

    if !batches.is_empty() {
        // Up to 0.1.8 a fork could be stored under the id of the session it came from. It gives that id up when it
        // is imported, so it comes before that session.
        batches.sort_by_cached_key(|b| (!forks.contains(&b.source.source_path), b.source.source_path.clone()));
        return Ok(batches);
    }

    let batch_provenance = SourceProvenance {
        store: context.store.clone(),
        source_id: source.id.clone().unwrap_or_else(|| "kimi-sessions".into()),
        adapter_id: adapter.id.clone(),
        adapter_version: adapter.adapter_version.clone(),
        source_path: "sessions".into(),
        file_identity: format!("synthetic:sessions"),
        generation: context.generation,
        checkpoint: Checkpoint {
            revision: context.revision,
            offset: 0,
            records: 0,
            // A valid empty digest: with no readable state.json (none yet, or one over the size
            // limit) the batch is an empty snapshot, not an invalid checkpoint that the archive
            // rejects and that would hide the skip notice after it (R-6, r2 fix round 2).
            digest: "0".repeat(64),
        },
    };

    Ok(vec![ImportBatch {
        source: batch_provenance,
        mode: ImportMode::Snapshot,
        read_status: ReadStatus::Complete,
        sessions: vec![],
        diagnostics: vec![],
        live_updates: vec![],
    }])
}

/// The log only grows, and so must the list of messages: a session is read while it runs, and again when there is
/// more of it. So each record that has something to show is a message of its own, in the order of the file, and no
/// later record changes, moves or removes it. A step that was cut off, a call without a result yet, a compaction and
/// an undo need nothing more.
fn parse_kimi_session(
    adapter: &AdapterDef,
    provenance: &SourceProvenance,
    raw_id: &str,
    state: &Value,
    wire: &[Value],
) -> NormalizedSession {
    let session_id = normalized_session_id(
        &provenance.store.id,
        Some(raw_id),
        &provenance.source_path,
    );
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    let mut project_root = text(state, "cwd").or_else(|| text(state, "workDir"));
    let title = text(state, "title").or_else(|| text(state, "customTitle"));
    let started_at = state.get("createdAt").and_then(parse_timestamp_val);
    let updated_at = state.get("updatedAt").and_then(parse_timestamp_val);
    // To archive a session is the only way to say that it is over. That a turn ended is not.
    let archived = state.get("archived").and_then(Value::as_bool) == Some(true);
    let status = if archived { "completed" } else { "unknown" };
    let ended_at = state.get("archivedAt").filter(|_| archived).and_then(parse_timestamp_val);

    let named_model = state
        .pointer("/agentStates/main/model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // The model that answered, and the name that the settings have for it.
    let (mut model, mut model_alias) = (None, None);

    let mut messages: Vec<Message> = Vec::new();
    let mut observations: Vec<UsageObservation> = Vec::new();
    let mut count_tokens = |semantics, input_tokens: Option<u64>, output_tokens: Option<u64>, at| {
        if input_tokens.is_some() || output_tokens.is_some() {
            let event_id = normalized_usage_id(
                &session_id,
                None,
                &provenance.key(),
                provenance.generation,
                (observations.len() + 1) as u32,
            );
            observations.push(UsageObservation { event_id, semantics, input_tokens, output_tokens, at });
        }
    };

    // The `tool.begin` calls since the last message, in the order they began.
    let mut tool_calls: Vec<ContentBlock> = Vec::new();

    for (index, event) in wire.iter().enumerate() {
        let at = event.get("time").and_then(Value::as_i64);
        // An archived call needs an id, also one that came without it.
        let call_id = |value: &Value, key: &str| {
            text(value, key).unwrap_or_else(|| stable_id("tool", &[&format!("{}:record:{index}", provenance.key())]))
        };
        let (role, blocks) = match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "tool.begin" => {
                let args = event.get("args").cloned().unwrap_or(Value::Null);
                let file = args.get("file").or_else(|| args.get("path")).and_then(Value::as_str);
                tool_calls.push(ContentBlock::ToolCall {
                    call_id: call_id(event, "call_id"),
                    native_id: None,
                    name: event.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
                    files: file.map(str::to_owned).into_iter().collect(),
                    input: args,
                });
                continue;
            }
            "context.append_message" => {
                let Some(message) = event.get("message") else { continue };
                model = model.or_else(|| text(message, "model"));
                if let Some(u) = message.get("usage") {
                    let count = |key| u.get(key).and_then(Value::as_u64);
                    count_tokens(UsageSemantics::Cumulative, count("input_tokens"), count("output_tokens"), updated_at);
                }
                let role = message.get("role").and_then(Value::as_str).unwrap_or("user");
                if role == "tool" {
                    let output = tool_output(message.get("content"));
                    let is_error = message.get("isError").and_then(Value::as_bool);
                    (role, vec![ContentBlock::ToolResult { call_id: call_id(message, "toolCallId"), output, is_error }])
                } else {
                    // Attach pending tool calls to assistant message if any
                    let mut blocks = if role == "assistant" { std::mem::take(&mut tool_calls) } else { vec![] };
                    match message.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => blocks.push(ContentBlock::Text { text: s.clone() }),
                        Some(Value::Array(parts)) => blocks.extend(parts.iter().filter_map(part_block)),
                        _ => {}
                    }
                    // A history taken over from the older Kimi CLI has whole replies.
                    for call in message.get("toolCalls").and_then(Value::as_array).into_iter().flatten() {
                        let function = call.get("function").unwrap_or(call);
                        let input = function.get("arguments").cloned().unwrap_or(Value::Null);
                        let input = input.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(input);
                        blocks.push(tool_call(call_id(call, "id"), function, input));
                    }
                    (if role == "user" && !is_from_user(message) { "system" } else { role }, blocks)
                }
            }
            "context.append_loop_event" => {
                let Some(event) = event.get("event") else { continue };
                match event.get("type").and_then(Value::as_str).unwrap_or("") {
                    "content.part" => {
                        let block = event.get("part").and_then(part_block);
                        let empty = matches!(&block, Some(ContentBlock::Text { text }) if text.is_empty());
                        ("assistant", block.filter(|_| !empty).into_iter().collect())
                    }
                    "tool.call" => {
                        // Arguments that are no JSON are kept as the model wrote them.
                        let input = event.get("args").filter(|args| !args.is_null()).or_else(|| event.get("argsRaw"));
                        let input = input.cloned().unwrap_or(Value::Null);
                        ("assistant", vec![tool_call(call_id(event, "toolCallId"), event, input)])
                    }
                    "tool.result" => {
                        let result = event.get("result").unwrap_or(&Value::Null);
                        let output = tool_output(result.get("output"));
                        let is_error = result.get("isError").and_then(Value::as_bool);
                        ("tool", vec![ContentBlock::ToolResult { call_id: call_id(event, "toolCallId"), output, is_error }])
                    }
                    "step.end" => {
                        model = text(event, "model").or(model);
                        continue;
                    }
                    _ => continue,
                }
            }
            // The messages before it are still in the log.
            "context.apply_compaction" => {
                ("system", text(event, "summary").map(|text| ContentBlock::Text { text }).into_iter().collect())
            }
            "usage.record" => {
                model_alias = text(event, "model").or(model_alias);
                if let Some(u) = event.get("usage") {
                    let count = |key| u.get(key).and_then(Value::as_u64);
                    let input = ["inputOther", "inputCacheRead", "inputCacheCreation"].into_iter().filter_map(count);
                    let input = input.reduce(u64::saturating_add);
                    count_tokens(UsageSemantics::Delta, input, count("output"), at);
                }
                continue;
            }
            // The first versions had the folder only here.
            "config.update" => {
                project_root = project_root.or_else(|| text(event, "cwd"));
                model_alias = text(event, "modelAlias").or(model_alias);
                continue;
            }
            // Tolerate plan.*, subagent.*, turn.begin, turn.end, etc.
            _ => continue,
        };
        if blocks.is_empty() {
            continue;
        }
        let seq = (messages.len() + 1) as u32;
        messages.push(Message {
            id: normalized_message_id(&session_id, None, &provenance.key(), provenance.generation, seq),
            session_id: session_id.clone(),
            native_id: None,
            seq,
            role: role.to_string(),
            at: at.or(if seq == 1 { started_at } else { None }),
            blocks,
        });
    }

    let turns = messages
        .iter()
        .filter(|m| {
            m.role == "user"
                && m.blocks
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. }))
        })
        .count() as u32;

    let usage = Usage::from_observations(observations).unwrap_or_default();

    NormalizedSession {
        session: Session {
            id: session_id,
            agent_id: adapter.id.clone(),
            installation_id: None,
            native_id: Some(raw_id.to_string()),
            provenance: provenance.clone(),
            project_root,
            title,
            started_at,
            ended_at,
            model: named_model.or(model).or(model_alias),
            status: status.into(),
            completion: completion_from_native(status, ended_at, "session archived in Kimi Code"),
            turns,
            usage,
            parent_id: None,
            native_parent_id: None,
        },
        messages,
    }
}

/// Kimi Code gives the model notes of its own in the name of the user, and says so in `origin`. What it does not say
/// is the user's.
fn is_from_user(message: &Value) -> bool {
    let origin = |key: &str| message.get("origin").and_then(|o| o.get(key)).and_then(Value::as_str).unwrap_or("");
    match origin("kind") {
        "injection" | "compaction_summary" | "system_trigger" | "task" | "background_task" | "cron_job" | "cron_missed"
        | "hook_result" | "retry" => false,
        "skill_activation" => origin("trigger") != "model-tool",
        "shell_command" => origin("phase") != "output",
        _ => true,
    }
}

fn tool_call(call_id: String, call: &Value, input: Value) -> ContentBlock {
    ContentBlock::ToolCall {
        call_id,
        native_id: None,
        name: call.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
        files: extract_files_from_value(&input),
        input,
    }
}

/// Text, or a picture, sound or film without its data. Thinking (`think`) is not part of the reply.
fn part_block(part: &Value) -> Option<ContentBlock> {
    if let Some(text) = part.get("text").and_then(Value::as_str) {
        return Some(ContentBlock::Text { text: text.to_string() });
    }
    let (label, url) = [("image", "imageUrl"), ("audio", "audioUrl"), ("video", "videoUrl")]
        .into_iter()
        .find_map(|(label, key)| Some((label, part.get(key)?.get("url")?.as_str()?)))?;
    // data:<type>;base64,... or blobref:<type>;<name of the file>
    let mime_type = url.strip_prefix("data:").or_else(|| url.strip_prefix("blobref:")).and_then(|rest| rest.split_once(';'));
    Some(ContentBlock::Attachment {
        reference: if url.starts_with("data:") { format!("inline {label}") } else { url.to_string() },
        mime_type: mime_type.map(|(kind, _)| kind.to_string()),
        label: Some(label.into()),
    })
}

/// What a tool gave back: text, or a list of the same parts as in a message.
fn tool_output(output: Option<&Value>) -> Value {
    let Some(Value::Array(parts)) = output else { return output.cloned().unwrap_or(Value::Null) };
    let parts = parts.iter().filter_map(part_block).map(|block| match block {
        ContentBlock::Attachment { reference, .. } => format!("[{reference}]"),
        ContentBlock::Text { text } => text,
        _ => String::new(),
    });
    Value::String(parts.collect::<Vec<_>>().join("\n"))
}
