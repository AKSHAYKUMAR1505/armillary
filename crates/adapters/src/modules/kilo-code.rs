// Kilo Code history module
// Verification sources:
// - Official website: https://kilo.ai
// - Repository: https://github.com/Kilo-Org/kilocode
// - Storage paths and persistence: https://github.com/Kilo-Org/kilocode/blob/main/src/utils/storage.ts
// - Extension ID: kilocode.kilo-code

use super::shared::{
    apply_task_ui_messages, build_session, fold_digest, make_batch, make_provenance,
    parse_timestamp_val, read_json_file, task_api_messages,
};
use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::boundary::ReadBoundary;
use crate::credentials::is_credential_file;
use crate::engine::SourceContext;
use crate::model::{ContentBlock, ImportBatch};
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

        let meta_path = path.join("task_metadata.json");
        let ui_path = path.join("ui_messages.json");
        let api_path = path.join("api_conversation_history.json");

        if meta_path.exists() || ui_path.exists() || api_path.exists() {
            if let Some(batch) = parse_kilo_task_dir(
                adapter,
                source,
                context,
                boundary,
                root,
                path,
                &meta_path,
                &ui_path,
                &api_path,
            ) {
                batches.push(batch);
            }
        }
    }

    // The archive compares copies of the same session. Directory order must not pick the winner.
    batches.sort_by(|a, b| {
        a.sessions[0].session.id.cmp(&b.sessions[0].session.id)
            .then_with(|| a.source.source_path.cmp(&b.source.source_path))
    });
    Ok(batches)
}

fn parse_kilo_task_dir(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    context: &SourceContext,
    boundary: &ReadBoundary,
    root: &Path,
    task_dir: &Path,
    meta_path: &Path,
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
    let mut primary_offset = 0;
    let mut primary_digest = String::new();
    let mut primary_file = None;

    if meta_path.exists() && !is_credential_file(meta_path) {
        {
            let (item, offset, digest) = read_json_file(boundary, meta_path)?;
            primary_offset = offset;
            primary_digest = digest;
            primary_file = Some(meta_path);

            if let Some(id) = item.get("taskId").and_then(|v| v.as_str()) {
                raw_id = id.to_string();
            }
            if let Some(t) = item.get("task").and_then(|v| v.as_str()) {
                title = Some(t.to_string());
            }
            if let Some(w) = item.get("workspace").and_then(|v| v.as_str()) {
                project_root = Some(w.to_string());
            }
            if let Some(ts) = item.get("timestamp").and_then(parse_timestamp_val) {
                started_at = Some(ts);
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
                messages = task_api_messages(arr, started_at);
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
        None,
        None,
        messages,
    );

    Some(make_batch(session))
}
