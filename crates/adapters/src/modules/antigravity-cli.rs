// Antigravity CLI history module.
//
// Verification sources:
// - https://antigravity.google/docs/cli/overview
// - https://antigravity.google/docs/cli/reference/
// - https://github.com/google-antigravity/antigravity-cli

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::ReadBoundary;
use crate::credentials::is_credential_file;
use crate::engine::SourceContext;
use crate::model::{
    normalized_message_id, normalized_session_id, normalized_usage_id, stable_id, Checkpoint,
    ContentBlock, Evidence, ImportBatch, ImportMode, Message, NormalizedSession, ReadStatus,
    Session, SourceProvenance, Usage, UsageObservation, UsageSemantics,
};
use crate::readers::sqlite::read_sqlite;
use chrono::DateTime;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use walkdir::WalkDir;

/// What history.jsonl says about one conversation. It has a line for every prompt.
#[derive(Clone, Default, Debug)]
struct HistoryEntry {
    workspace: Option<String>,
    title: Option<String>,
    at: Option<i64>,
}

/// One batch per conversation, so one that grows, or cannot be read, changes nothing for the others.
pub fn process(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
) -> Result<Vec<ImportBatch>, Box<dyn std::error::Error>> {
    // 1. history.jsonl: the first prompt of a conversation has its start and gives it its title
    let mut history: HashMap<String, HistoryEntry> = HashMap::new();
    if let Ok(history_bytes) = boundary.read(&root.join("history.jsonl")) {
        for line in String::from_utf8_lossy(crate::readers::without_utf8_bom(&history_bytes.bytes)).lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let Some(id) = v.get("conversationId").and_then(Value::as_str) else {
                continue;
            };
            let text = |key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
            let at = text("timestamp")
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|t| t.timestamp_millis());
            let entry = history.entry(id.to_string()).or_default();
            entry.workspace = entry.workspace.take().or_else(|| text("workspace"));
            entry.title = entry.title.take().or_else(|| text("display"));
            entry.at = entry.at.or(at);
        }
    }

    // 2. Transcripts: brain/<uuid>/.system_generated/logs/transcript.jsonl
    let mut batches = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if entry.file_type().is_dir() || is_credential_file(path) {
            continue;
        }
        // A conversation can have both files; they are the same conversation.
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name != "transcript.jsonl"
            && !(name == "transcript_full.jsonl" && !path.with_file_name("transcript.jsonl").exists())
        {
            continue;
        }
        let Some(uuid) = path.ancestors().nth(3).and_then(Path::file_name).and_then(|s| s.to_str()) else {
            continue;
        };
        let relative = path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let Ok(source_bytes) = boundary.read(path) else {
            continue;
        };
        let transcript = match crate::readers::jsonl::parse_jsonl(&source_bytes.bytes[..]) {
            Ok(records) => records,
            Err(e) => {
                batches.push(super::shared::failed_file_batch(adapter, source, context, &relative, &e));
                continue;
            }
        };
        let about = history.get(uuid).cloned().unwrap_or_default();

        // The SQLite database of the conversation, if there is one: conversations/<uuid>.db
        let mut model: Option<String> = None;
        let mut tokens_in: Option<u64> = None;
        let mut tokens_out: Option<u64> = None;
        let db_path = root.join("conversations").join(format!("{uuid}.db"));
        if db_path.exists() {
            if let Ok(rows) = read_sqlite(boundary, &db_path, "SELECT model FROM trajectory_meta LIMIT 1") {
                model = rows.first().and_then(|r| r.get("model")).and_then(Value::as_str).map(str::to_owned);
            }
            if let Ok(rows) =
                read_sqlite(boundary, &db_path, "SELECT prompt_tokens, output_tokens FROM gen_metadata LIMIT 1")
            {
                tokens_in = rows.first().and_then(|r| r.get("prompt_tokens")).and_then(Value::as_u64);
                tokens_out = rows.first().and_then(|r| r.get("output_tokens")).and_then(Value::as_u64);
            }
        }

        // What the other files say about the conversation is in the digest too, so a change there is a
        // new revision. The extent is the transcript's: a log that only grows.
        let mut digest = crate::boundary::digest(&source_bytes.bytes);
        let others = format!("{about:?}{model:?}{tokens_in:?}{tokens_out:?}");
        super::shared::fold_digest(&mut digest, &crate::boundary::digest(others.as_bytes()));
        let provenance = SourceProvenance {
            store: context.store.clone(),
            source_id: source.id.clone().unwrap_or_else(|| "antigravity-conversations".into()),
            adapter_id: adapter.id.clone(),
            adapter_version: adapter.adapter_version.clone(),
            file_identity: if context.store.canonical_root.starts_with("fixture://") {
                format!("synthetic:{relative}")
            } else {
                source_bytes.file_identity.clone()
            },
            source_path: relative,
            generation: context.generation,
            checkpoint: Checkpoint {
                revision: context.revision,
                offset: source_bytes.bytes.len() as u64,
                records: 0,
                digest,
            },
        };
        let session = parse_antigravity_session(
            adapter,
            &provenance,
            uuid,
            about.workspace,
            about.title,
            about.at,
            &transcript,
            model,
            tokens_in,
            tokens_out,
        );
        batches.push(ImportBatch {
            source: provenance,
            mode: ImportMode::Snapshot,
            read_status: ReadStatus::Complete,
            sessions: session.into_iter().collect(),
            diagnostics: vec![],
            live_updates: vec![],
        });
    }
    batches.sort_by(|a, b| a.source.source_path.cmp(&b.source.source_path));
    Ok(batches)
}

fn parse_antigravity_session(
    adapter: &AdapterDef,
    provenance: &SourceProvenance,
    uuid: &str,
    project_root: Option<String>,
    title: Option<String>,
    history_time: Option<i64>,
    transcript: &[Value],
    db_model: Option<String>,
    db_tokens_in: Option<u64>,
    db_tokens_out: Option<u64>,
) -> Option<NormalizedSession> {
    let session_id = normalized_session_id(
        &provenance.store.id,
        Some(uuid),
        &provenance.source_path,
    );

    let mut messages: Vec<Message> = Vec::new();
    let mut started_at: Option<i64> = history_time;
    let mut ended_at: Option<i64> = None;

    for step in transcript {
        let step_type = step.get("type").and_then(Value::as_str).unwrap_or("");
        let at = step.get("created_at").and_then(Value::as_str).and_then(|s| {
            DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.timestamp_millis())
        });

        if started_at.is_none() && at.is_some() {
            started_at = at;
        }
        if at.is_some() {
            ended_at = at;
        }

        match step_type {
            "USER_INPUT" => {
                let raw_content = step.get("content").and_then(Value::as_str).unwrap_or("");
                // Strip XML wrapper e.g. <USER_REQUEST>...</USER_REQUEST>
                let cleaned = raw_content
                    .replace("<USER_REQUEST>", "")
                    .replace("</USER_REQUEST>", "")
                    .trim()
                    .to_string();

                if !cleaned.is_empty() {
                    let seq = (messages.len() + 1) as u32;
                    let msg_id = normalized_message_id(
                        &session_id,
                        None,
                        &provenance.key(),
                        provenance.generation,
                        seq,
                    );
                    messages.push(Message {
                        id: msg_id,
                        session_id: session_id.clone(),
                        native_id: None,
                        seq,
                        role: "user".into(),
                        at,
                        blocks: vec![ContentBlock::Text { text: cleaned }],
                    });
                }
            }
            "PLANNER_RESPONSE" => {
                let mut blocks = Vec::new();

                // 1. Text content (with thinking fallback)
                let text_opt = step
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| step.get("thinking").and_then(Value::as_str))
                    .map(|s| s.trim());

                if let Some(text) = text_opt {
                    if !text.is_empty() {
                        blocks.push(ContentBlock::Text {
                            text: text.to_string(),
                        });
                    }
                }

                // 2. Tool calls
                if let Some(tools) = step.get("tool_calls").and_then(Value::as_array) {
                    for (t_idx, tool_val) in tools.iter().enumerate() {
                        let name = tool_val.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                        let args = tool_val.get("args").cloned().unwrap_or(Value::Null);

                        let mut files = Vec::new();
                        if let Some(p) = args
                            .get("AbsolutePath")
                            .or_else(|| args.get("TargetFile"))
                            .or_else(|| args.get("path"))
                            .or_else(|| args.get("file"))
                            .and_then(Value::as_str)
                        {
                            files.push(p.to_string());
                        }

                        let call_id = stable_id("tool", &[&format!("{}:block:{}", provenance.key(), t_idx)]);
                        blocks.push(ContentBlock::ToolCall {
                            call_id,
                            native_id: None,
                            name,
                            input: args,
                            files,
                        });
                    }
                }

                if !blocks.is_empty() {
                    let seq = (messages.len() + 1) as u32;
                    let msg_id = normalized_message_id(
                        &session_id,
                        None,
                        &provenance.key(),
                        provenance.generation,
                        seq,
                    );
                    messages.push(Message {
                        id: msg_id,
                        session_id: session_id.clone(),
                        native_id: None,
                        seq,
                        role: "assistant".into(),
                        at,
                        blocks,
                    });
                }
            }
            _ => {}
        }
    }

    if messages.is_empty() {
        return None;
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

    let observations = if db_tokens_in.is_some() || db_tokens_out.is_some() {
        vec![UsageObservation {
            event_id: normalized_usage_id(
                &session_id,
                None,
                &provenance.key(),
                provenance.generation,
                1,
            ),
            semantics: UsageSemantics::Cumulative,
            input_tokens: db_tokens_in,
            output_tokens: db_tokens_out,
            at: ended_at,
        }]
    } else {
        vec![]
    };
    let usage = Usage::from_observations(observations).unwrap_or_default();

    let completion = ended_at.map(|at| Evidence {
        kind: "native_completion".into(),
        detail: "transcript completion".into(),
        native_event_id: None,
        at: Some(at),
    });

    Some(NormalizedSession {
        session: Session {
            id: session_id,
            agent_id: adapter.id.clone(),
            installation_id: None,
            native_id: Some(uuid.to_string()),
            provenance: provenance.clone(),
            project_root,
            title,
            started_at,
            ended_at,
            model: db_model,
            status: "done".into(),
            completion,
            turns,
            usage,
            parent_id: None,
            native_parent_id: None,
        },
        messages,
    })
}
