// Roo Code history module
// Verification sources:
// - Official repository: https://github.com/RooCodeInc/Roo-Code
// - Storage utilities: https://raw.githubusercontent.com/RooCodeInc/Roo-Code/main/src/utils/storage.ts
// - Task persistence: https://raw.githubusercontent.com/RooCodeInc/Roo-Code/main/src/core/task-persistence/TaskHistoryStore.ts
// - Extension ID: RooVeterinaryInc.roo-cline

use super::shared::{
    apply_task_ui_messages, build_session, fold_digest, make_batch, make_provenance,
    parse_timestamp_val, read_json_file, task_api_messages,
};
use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::ReadBoundary;
use crate::credentials::is_credential_file;
use crate::engine::SourceContext;
use crate::model::{ContentBlock, ImportBatch};
use serde_json::Value;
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

    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if name.ends_with(".lock") {
                continue;
            }
        }

        let history_item_path = path.join("history_item.json");
        let ui_path = path.join("ui_messages.json");
        let api_path = path.join("api_conversation_history.json");

        if history_item_path.exists() || ui_path.exists() || api_path.exists() {
            if let Some(batch) = parse_roo_task_dir(
                adapter,
                source,
                context,
                boundary,
                root,
                path,
                &history_item_path,
                &ui_path,
                &api_path,
            ) {
                batches.push(batch);
            }
        }
    }

    super::shared::sort_transcripts(&mut batches);
    Ok(batches)
}

fn parse_roo_task_dir(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    task_dir: &Path,
    history_item_path: &Path,
    ui_path: &Path,
    api_path: &Path,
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
    let mut first_at = None;
    let mut own_times: Vec<Option<i64>> = Vec::new();
    let time_of = |item: &Value| item.get("ts").and_then(parse_timestamp_val);
    let mut tokens_in = None;
    let mut tokens_out = None;
    let mut primary_offset = 0;
    let mut primary_digest = String::new();
    let mut primary_file = None;

    if history_item_path.exists() && !is_credential_file(history_item_path) {
        {
            let (item, offset, digest) = read_json_file(boundary, history_item_path)?;
            primary_offset = offset;
            primary_digest = digest;
            primary_file = Some(history_item_path);

            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                raw_id = id.to_string();
            }
            if let Some(t) = item.get("task").and_then(|v| v.as_str()) {
                title = Some(t.to_string());
            }
            if let Some(w) = item.get("workspace").and_then(|v| v.as_str()) {
                project_root = Some(w.to_string());
            }
            if let Some(ts) = item.get("ts").and_then(parse_timestamp_val) {
                started_at = Some(ts);
            }
            if let Some(ti) = item.get("tokensIn").and_then(|v| v.as_u64()) {
                tokens_in = Some(ti);
            }
            if let Some(to) = item.get("tokensOut").and_then(|v| v.as_u64()) {
                tokens_out = Some(to);
            }
        }
    }

    let mut messages = Vec::new();

    if api_path.exists() && !is_credential_file(api_path) {
        {
            let (api_val, _, digest) = read_json_file(boundary, api_path)?;
            // Every file is rewritten whole, so only the digest takes this one in (see fold_digest).
            fold_digest(&mut primary_digest, &digest);
            if primary_file.is_none() {
                primary_file = Some(api_path);
            }
            if let Some(arr) = api_val.as_array() {
                // Roo Code writes the time of each message next to it (addToApiConversationHistory in
                // src/core/task/Task.ts). Older files have none, and take it from the other list below.
                messages = arr
                    .iter()
                    .flat_map(|item| task_api_messages(std::slice::from_ref(item), time_of(item)))
                    .collect();
                own_times = messages.iter().map(|m| m.at).collect();
                first_at = arr.iter().find_map(time_of);
            }
        }
    }

    if ui_path.exists() && !is_credential_file(ui_path) {
        {
            let (ui_val, _, digest) = read_json_file(boundary, ui_path)?;
            // Every file is rewritten whole, so only the digest takes this one in (see fold_digest).
            fold_digest(&mut primary_digest, &digest);
            if primary_file.is_none() {
                primary_file = Some(ui_path);
            }
            if let Some(arr) = ui_val.as_array() {
                apply_task_ui_messages(arr, &mut messages, &mut started_at, &mut ended_at);
                first_at = arr.iter().find_map(time_of).or(first_at);
            }
        }
    }
    for (message, own) in messages.iter_mut().zip(own_times) {
        message.at = own.or(message.at).or(started_at);
    }
    // The time in history_item.json is that of the last message (taskMetadata.ts), not of the start.
    started_at = first_at.or(started_at);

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
