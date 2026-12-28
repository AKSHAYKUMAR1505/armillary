// Cline history module
// Verification sources:
// - Official repository: https://github.com/cline/cline
// - Extension storage layout: https://github.com/cline/cline/blob/main/apps/vscode/src/core/storage/disk.ts
// - Session artifacts: https://github.com/cline/cline/blob/main/sdk/packages/core/src/session/models/session-manifest.ts
// - CLI and desktop paths: https://github.com/cline/cline/blob/main/sdk/packages/shared/src/storage/paths.ts
// - Extension ID: saoudrizwan.claude-dev

use super::shared::{
    build_session, extract_files_from_value, extract_text_from_content, fold_digest, make_batch,
    make_provenance, open_sqlite_snapshot, parse_timestamp_val, read_json_file,
    apply_task_ui_messages, task_api_messages, tool_result_from_block,
};
use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::ReadBoundary;
use crate::credentials::is_credential_file;
use crate::engine::SourceContext;
use crate::model::{session_continues_task, ContentBlock, ImportBatch, ImportMode, Message, ReadStatus};
use chrono::DateTime;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use walkdir::WalkDir;

pub fn parse_batches(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
) -> Result<Vec<ImportBatch>, Box<dyn std::error::Error>> {
    let mut batches = Vec::new();

    // 1. Scan for session directories: sessions/<session-id>/
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() || is_credential_file(path) {
            continue;
        }

        let file_name = match path.file_name().and_then(|s| s.to_str()) {
            Some(n) => n,
            None => continue,
        };

        if file_name.ends_with(".json")
            && !file_name.ends_with(".messages.json")
            && !file_name.ends_with(".compaction.json")
            && file_name != "task_metadata.json"
            && file_name != "history_item.json"
            && file_name != "ui_messages.json"
            && file_name != "api_conversation_history.json"
        {
            if let Some(parent) = path.parent() {
                let stem = file_name.trim_end_matches(".json");
                let messages_path = parent.join(format!("{stem}.messages.json"));
                if messages_path.exists() && !is_credential_file(&messages_path) {
                    if let Some(batch) = parse_cli_session(
                        adapter,
                        source,
                        context,
                        boundary,
                        root,
                        path,
                        &messages_path,
                    ) {
                        batches.push(batch);
                    }
                }
            }
        }
    }

    let sessions = batches.len();

    // 2. Scan for VS Code extension tasks: tasks/<taskId>/
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let ui_path = path.join("ui_messages.json");
        let api_path = path.join("api_conversation_history.json");
        let meta_path = path.join("task_metadata.json");

        if ui_path.exists() || api_path.exists() {
            if let Some(batch) = parse_task_dir(
                adapter,
                source,
                context,
                boundary,
                root,
                path,
                &ui_path,
                &api_path,
                &meta_path,
            ) {
                batches.push(batch);
            }
        }
    }

    // Leave out a task only when a session has all of its words. One that Cline has only started writing can
    // miss some, and one that went another way after an edit says something else.
    let (sessions, tasks) = batches.split_at(sessions);
    let mut continued: HashMap<&str, Vec<&[Message]>> = HashMap::new();
    for n in sessions.iter().map(|b| &b.sessions[0]).filter(|n| n.session.transcript_priority() == 2) {
        continued.entry(&n.session.id).or_default().push(&n.messages);
    }
    let mut keep: Vec<bool> = vec![true; sessions.len()];
    keep.extend(tasks.iter().map(|b| &b.sessions[0]).map(|task| {
        !continued.get(task.session.id.as_str()).into_iter().flatten().any(|session| {
            task.messages.len() <= session.len() && session_continues_task(&task.messages, session)
        })
    }));
    let mut keep = keep.into_iter();
    batches.retain(|_| keep.next().unwrap_or(true));

    // Keep an empty manifest as a summary only when there is no transcript.
    let mut seen_ids: HashSet<_> = batches.iter().map(|b| &b.sessions[0])
        .filter(|n| !n.messages.is_empty()).map(|n| n.session.id.clone()).collect();
    batches.retain(|b| {
        let n = &b.sessions[0];
        !n.messages.is_empty() || !seen_ids.contains(&n.session.id)
    });
    seen_ids.extend(batches.iter().map(|b| b.sessions[0].session.id.clone()));

    // 3. Scan for SQLite sessions.db if present
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() || is_credential_file(path) {
            continue;
        }

        let name = match path.file_name().and_then(|s| s.to_str()) {
            Some(n) => n,
            None => continue,
        };

        if name == "sessions.db" {
            if let Ok(db_batches) =
                parse_sqlite_sessions(adapter, source, context, boundary, root, path)
            {
                for mut b in db_batches {
                    // Prefer transcripts over database summaries, even in the same batch.
                    b.sessions.retain(|s| seen_ids.insert(s.session.id.clone()));
                    if b.read_status != ReadStatus::Complete || !b.sessions.is_empty() || !b.diagnostics.is_empty() {
                        batches.push(b);
                    }
                }
            }
        }
    }

    super::shared::sort_transcripts(&mut batches);
    Ok(batches)
}

fn parse_cli_session(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    manifest_path: &Path,
    messages_path: &Path,
) -> Option<ImportBatch> {
    let (manifest_val, offset, mut digest) = read_json_file(boundary, manifest_path)?;
    let raw_id = manifest_val
        .get("session_id")
        .and_then(|v| v.as_str())
        .or_else(|| manifest_val.get("sessionId").and_then(|v| v.as_str()))
        .unwrap_or_else(|| {
            manifest_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
        });

    let project_root = manifest_val
        .get("cwd")
        .or_else(|| manifest_val.get("workspace_root"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut title = manifest_val
        .get("prompt")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let started_at = manifest_val.get("started_at").and_then(parse_timestamp_val);
    let mut ended_at = manifest_val.get("ended_at").and_then(parse_timestamp_val);
    let model = manifest_val
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut messages = Vec::new();
    let mut tokens_in: u64 = 0;
    let mut tokens_out: u64 = 0;
    let mut record_count = 1;

    {
        let (msg_val, _, msg_digest) = read_json_file(boundary, messages_path)?;
        fold_digest(&mut digest, &msg_digest);
        if let Some(msg_arr) = msg_val.get("messages").and_then(|v| v.as_array()) {
            record_count += msg_arr.len() as u64;
            for m in msg_arr {
                let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("user");
                let ts = m.get("ts").and_then(parse_timestamp_val);
                if ts.is_some() {
                    ended_at = ts;
                }

                let content = m.get("content").unwrap_or(&Value::Null);
                let text = extract_text_from_content(content);

                let mut blocks = Vec::new();
                if !text.is_empty() {
                    if title.is_none() && role == "user" {
                        title = Some(text.clone());
                    }
                    blocks.push(ContentBlock::Text { text });
                }

                if let Some(arr) = content.as_array() {
                    for b in arr {
                        let kind = b.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if kind == "tool_use" || kind == "tool-call" {
                            let name = b
                                .get("name")
                                .or_else(|| b.get("toolName"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let input_val = b.get("input").or_else(|| b.get("args")).cloned().unwrap_or(Value::Null);
                            let files = extract_files_from_value(&input_val);
                            let call_id = b
                                .get("id")
                                .or_else(|| b.get("tool_use_id"))
                                .or_else(|| b.get("call_id"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("call_1")
                                .to_string();

                            blocks.push(ContentBlock::ToolCall {
                                call_id: call_id.clone(),
                                native_id: Some(call_id),
                                name,
                                input: input_val,
                                files,
                            });
                        } else if kind == "tool_result" {
                            blocks.push(tool_result_from_block(b));
                        }
                    }
                }

                if !blocks.is_empty() {
                    let native_msg_id = m.get("id").and_then(|v| v.as_str()).map(str::to_string);
                    messages.push(Message {
                        id: String::new(),
                        session_id: String::new(),
                        native_id: native_msg_id,
                        seq: 0,
                        role: role.to_string(),
                        at: ts.or(started_at),
                        blocks,
                    });
                }

                if let Some(metrics) = m.get("metrics") {
                    if let Some(ti) = metrics.get("inputTokens").and_then(|v| v.as_u64()) {
                        tokens_in += ti;
                    }
                    if let Some(to) = metrics.get("outputTokens").and_then(|v| v.as_u64()) {
                        tokens_out += to;
                    }
                }
            }
        }
    }

    let rel_path = manifest_path
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");

    let provenance = make_provenance(
        context,
        adapter,
        source,
        &rel_path,
        offset,
        record_count,
        &digest,
    );

    let session = build_session(
        &adapter.id,
        provenance,
        Some(raw_id.to_string()),
        project_root,
        title,
        started_at,
        ended_at,
        model,
        "completed".to_string(),
        (tokens_in > 0).then_some(tokens_in),
        (tokens_out > 0).then_some(tokens_out),
        messages,
    );

    Some(make_batch(session))
}

fn parse_task_dir(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    task_dir: &Path,
    ui_path: &Path,
    api_path: &Path,
    meta_path: &Path,
) -> Option<ImportBatch> {
    let mut raw_id = task_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("task")
        .to_string();
    let mut title = None;
    let mut project_root = None;
    let mut started_at = None;
    let mut ended_at = None;
    let mut tokens_in = None;
    let mut tokens_out = None;
    // Every file is rewritten whole, so none of their lengths is an extent that only grows: the
    // offset is the metadata file's length (0 without one) and the digest covers every file read.
    let mut primary_offset = 0;
    let mut primary_digest = String::new();
    let mut primary_file = None;

    if meta_path.exists() && !is_credential_file(meta_path) {
        {
            let (meta_val, offset, digest) = read_json_file(boundary, meta_path)?;
            primary_offset = offset;
            fold_digest(&mut primary_digest, &digest);
            primary_file = Some(meta_path);
            if let Some(tid) = meta_val.get("taskId").and_then(|v| v.as_str()) {
                raw_id = tid.to_string();
            }
            if let Some(t) = meta_val.get("task").and_then(|v| v.as_str()) {
                title = Some(t.to_string());
            }
            if let Some(w) = meta_val.get("workspace").and_then(|v| v.as_str()) {
                project_root = Some(w.to_string());
            }
            if let Some(ts) = meta_val.get("timestamp").and_then(parse_timestamp_val) {
                started_at = Some(ts);
            }
            if let Some(ti) = meta_val.get("tokensIn").and_then(|v| v.as_u64()) {
                tokens_in = Some(ti);
            }
            if let Some(to) = meta_val.get("tokensOut").and_then(|v| v.as_u64()) {
                tokens_out = Some(to);
            }
        }
    }

    let mut messages = Vec::new();

    // Prefer api_conversation_history.json
    if api_path.exists() && !is_credential_file(api_path) {
        {
            let (api_val, _, digest) = read_json_file(boundary, api_path)?;
            fold_digest(&mut primary_digest, &digest);
            if primary_file.is_none() {
                primary_file = Some(api_path);
            }
            if let Some(arr) = api_val.as_array() {
                messages = task_api_messages(arr, started_at);
            }
        }
    }

    if ui_path.exists() && !is_credential_file(ui_path) {
        {
            let (ui_val, _, digest) = read_json_file(boundary, ui_path)?;
            fold_digest(&mut primary_digest, &digest);
            if primary_file.is_none() {
                primary_file = Some(ui_path);
            }
            if let Some(arr) = ui_val.as_array() {
                apply_task_ui_messages(arr, &mut messages, &mut started_at, &mut ended_at);
            }
        }
    }

    if messages.is_empty() {
        return None;
    }

    if title.is_none() {
        title = messages.first().and_then(|m| {
            m.blocks.iter().find_map(|b| {
                if let ContentBlock::Text { text } = b {
                    Some(text.clone())
                } else {
                    None
                }
            })
        });
    }

    let source_file = primary_file.unwrap_or(task_dir);
    let rel_path = source_file
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");

    let provenance = make_provenance(
        context,
        adapter,
        source,
        &rel_path,
        primary_offset,
        messages.len() as u64,
        &primary_digest,
    );

    let session = build_session(
        &adapter.id,
        provenance,
        Some(raw_id),
        project_root,
        title,
        started_at,
        ended_at,
        None,
        "completed".to_string(),
        tokens_in,
        tokens_out,
        messages,
    );

    Some(make_batch(session))
}

fn parse_sqlite_sessions(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    db_path: &Path,
) -> Result<Vec<ImportBatch>, Box<dyn std::error::Error>> {
    let safe_db = match open_sqlite_snapshot(boundary, db_path) {
        Ok(db) => db,
        // R2-RC-4: a database that cannot be snapshotted safely is a Failed batch with a
        // diagnostic, never a silent skip.
        Err(e) => {
            let rel = db_path.strip_prefix(root).unwrap_or(db_path).to_string_lossy().replace('\\', "/");
            return Ok(vec![super::shared::failed_file_batch(adapter, source, context, &rel, &e)]);
        }
    };

    let table_exists: bool = safe_db
        .conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='sessions'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|c| c > 0)
        .unwrap_or(false);

    if !table_exists {
        return Ok(Vec::new());
    }

    let mut stmt = safe_db
        .conn
        .prepare("SELECT session_id, cwd, prompt, started_at, ended_at, model FROM sessions")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;

    let rel_path = db_path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/");

    // All rows share the database checkpoint. A second batch at that checkpoint
    // would be a replay, which cannot add a session.
    let provenance = make_provenance(context, adapter, source, &rel_path, safe_db.offset, 1, &safe_db.digest);
    let mut sessions = Vec::new();
    let mut unreadable = 0;
    for row in rows {
        // The archive refuses a whole batch for one session without an id.
        let Some((raw_id, cwd, prompt, started_str, ended_str, model)) = row.ok().filter(|r| !r.0.is_empty()) else {
            unreadable += 1;
            continue;
        };
        let started_at = started_str
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok().map(|d| d.timestamp_millis()));
        let ended_at = ended_str
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok().map(|d| d.timestamp_millis()));

        let session = build_session(
            &adapter.id,
            provenance.clone(),
            Some(raw_id),
            cwd,
            prompt,
            started_at,
            ended_at,
            model,
            "completed".to_string(),
            None,
            None,
            Vec::new(),
        );

        sessions.push(session);
    }

    let diagnostics = if unreadable > 0 { vec![super::shared::left_out_diagnostic(&provenance, unreadable)] } else { vec![] };
    Ok(vec![ImportBatch {
        source: provenance,
        mode: ImportMode::Snapshot,
        read_status: ReadStatus::Complete,
        sessions,
        diagnostics,
        live_updates: vec![],
    }])
}
