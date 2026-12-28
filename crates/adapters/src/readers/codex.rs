//! A rollout has a plain and a cold representation. Only the plain one is
//! authoritative if both exist (codex-rs/rollout/src/compression.rs).
use crate::boundary::{ReadBoundary, MAX_SOURCE_BYTES};
use crate::readers::jsonl::{parse_jsonl, ReaderError};
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The agents that keep Codex rollouts. Open Interpreter is a fork with a home folder of its own.
pub fn keeps_rollouts(agent: &str) -> bool {
    matches!(agent, "codex-cli" | "open-interpreter")
}

pub(crate) fn shadowed(agent: &str, file: &Path) -> bool {
    keeps_rollouts(agent) && file.extension().is_some_and(|e| e == "zst")
        && file.with_extension("").is_file()
}

/// Called only on bytes already obtained through ReadBoundary. Bound both the
/// decoder's working window and the output, including concatenated frames.
pub(crate) fn decompress(bytes: &[u8]) -> Result<Vec<u8>, ReaderError> {
    let mut decoder = zstd::stream::read::Decoder::new(bytes)?;
    decoder.window_log_max(MAX_SOURCE_BYTES.ilog2())?;
    let mut plain = Vec::new();
    decoder.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut plain)?;
    if plain.len() as u64 > MAX_SOURCE_BYTES {
        return Err(ReaderError::Limit("decoded Codex rollout exceeds the source size limit".into()));
    }
    Ok(plain)
}

/// Codex paginated forks name a rollout, not a path. A revert adds a second
/// UUID after the thread ID. Resolve only names in this store's checked manifest.
fn rollout(path: &Path) -> Option<(&str, &str)> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(".zst").unwrap_or(name);
    let tail = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?.get(19..)?.strip_prefix('-')?;
    let (thread, id) = tail.split_once('_').unwrap_or((tail, tail));
    (thread.len() == 36 && id.len() == 36).then_some((thread, id))
}

/// Only a visible fork inherits messages. An attached worker's prefix is
/// model context. Never use later parent records, even on a subsequent scan.
/// When several copies of a parent rollout exist, try them in the order Codex
/// itself searches: sessions before archived_sessions, plain before compressed.
/// A copy that cannot be read or validate is skipped; if none can be used the
/// child is read alone so its own messages are never lost, and a later scan
/// picks the parent up when it becomes readable.
///
/// The returned flag says that a parent copy was readable but the child's
/// frozen boundary did not fit it (beyond the end, or not at a line break).
/// That is not an absent parent: the reading is shortened and the caller says
/// so with a diagnostic. An absent or unreadable parent stays silent.
pub(crate) fn with_history(
    bytes: Vec<u8>,
    files: &[PathBuf],
    boundary: &ReadBoundary,
) -> Result<(Vec<u8>, bool), ReaderError> {
    let header = bytes.split_inclusive(|b| *b == b'\n').next().unwrap_or_default();
    let mut current = serde_json::from_slice::<Value>(header).unwrap_or_default();
    let mut prefixes = Vec::new();
    let mut seen = HashSet::new();
    let mut size = bytes.len();
    let mut boundary_mismatch = false;
    let invalid = || ReaderError::Parse("invalid or missing Codex fork history".into());
    while let Some(base) = current.pointer("/payload/history_base").filter(|b| !b.is_null()) {
        if current["type"] != "session_meta" || current["payload"]["history_mode"] != "paginated" {
            break;
        }
        let id = base["thread_id"].as_str().ok_or_else(invalid)?;
        let end = base["end_ordinal_exclusive"].as_u64().ok_or_else(invalid)?;
        let offset = base["end_byte_offset"].as_u64().ok_or_else(invalid)?;
        let meta = &current["payload"];
        if meta["subagent_history_start_ordinal"].is_u64()
            || (meta["attached_thread"] == true
                && meta["forked_from_ordinal_exclusive"].as_u64().is_none_or(|fork| end <= fork))
        {
            break;
        }
        if !seen.insert(id.to_owned()) || current["ordinal"].as_u64() != Some(end) {
            return Err(invalid());
        }
        // Collect every copy of the parent rollout, best first: the sessions
        // tree before archived_sessions, a plain file before its .zst sibling.
        // Shadowed copies are still candidates here: the plain file may be
        // corrupt while its compressed sibling is readable.
        let mut candidates: Vec<(&PathBuf, &str)> = files
            .iter()
            .filter_map(|file| {
                let (thread, rollout) = rollout(file)?;
                (rollout == id).then_some((file, thread))
            })
            .collect();
        candidates.sort_by_key(|(file, _)| {
            let archived = file.to_string_lossy().contains("archived_sessions");
            let compressed = file.extension().is_some_and(|e| e == "zst");
            (archived, compressed)
        });
        let mut resolved = None;
        let mut mismatch_here = false;
        for (file, thread) in &candidates {
            let Ok(raw) = boundary.read(file) else { continue };
            let mut parent = raw.bytes;
            if file.extension().is_some_and(|e| e == "zst") {
                let Ok(plain) = decompress(&parent) else { continue };
                parent = plain;
            }
            if offset > parent.len() as u64 || offset == 0 || parent[offset as usize - 1] != b'\n' {
                // A readable parent whose frozen boundary does not fit it is
                // not the same as an absent parent. A zero offset is a
                // degenerate empty boundary and stays silent.
                mismatch_here |= offset > parent.len() as u64
                    || (offset > 0 && parent[offset as usize - 1] != b'\n');
                continue;
            }
            parent.truncate(offset as usize);
            parent.shrink_to_fit();
            if size + parent.len() > MAX_SOURCE_BYTES as usize {
                return Err(ReaderError::Limit(
                    "Codex fork history exceeds the source size limit".into(),
                ));
            }
            let Ok(records) = parse_jsonl(&parent[..]) else { continue };
            let Some(first) = records.first() else { continue };
            if first["type"] != "session_meta"
                || first["payload"]["id"] != *thread
                || first["payload"]["history_mode"] != "paginated"
                || end < records.len() as u64
                || records.iter().rev().enumerate().any(|(i, row)| {
                    row["ordinal"].as_u64() != end.checked_sub(i as u64 + 1)
                })
            {
                continue;
            }
            resolved = Some((parent, first.clone()));
            break;
        }
        let Some((parent, first)) = resolved else {
            // No copy of the parent can be used right now. Read the child
            // alone; a later scan retries and repairs when the parent appears.
            // When a readable copy existed but the boundary did not fit it,
            // say so: the reading is shortened, not clean.
            boundary_mismatch |= mismatch_here;
            break;
        };
        size += parent.len();
        current = first;
        prefixes.push(parent);
    }
    if prefixes.is_empty() {
        return Ok((bytes, boundary_mismatch));
    }
    // The child's metadata must still be the first header, as for copied forks.
    let mut joined = Vec::with_capacity(size);
    joined.extend_from_slice(header);
    for prefix in prefixes.iter().rev() {
        joined.extend_from_slice(prefix);
    }
    joined.extend_from_slice(&bytes[header.len()..]);
    Ok((joined, boundary_mismatch))
}

/// Paginated history also stores completed turn items. Prefer the original
/// response halves, which have the provider's name, input and unabridged result.
/// Fill only missing halves, without changing any record positions.
pub(crate) fn project(rows: &mut [Value]) {
    let mut calls = HashSet::new();
    let mut results = HashSet::new();
    for row in rows.iter().filter(|r| r["type"] == "response_item") {
        let payload = &row["payload"];
        let Some(id) = payload["call_id"].as_str() else { continue };
        match payload["type"].as_str() {
            Some("function_call" | "custom_tool_call") => { calls.insert(id.to_owned()); }
            Some("function_call_output" | "custom_tool_call_output") => { results.insert(id.to_owned()); }
            _ => {}
        }
    }
    let owner = rows.first().and_then(|r| r.pointer("/payload/id")).cloned();
    let owner_session = rows.first().and_then(|r| r.pointer("/payload/session_id")).cloned();
    for row in rows {
        if row["type"] == "token_usage_record" {
            let thread_match = owner.is_some() && owner.as_ref() == row.pointer("/payload/thread_id");
            let session_match = owner_session.is_some()
                && owner_session.as_ref() == row.pointer("/payload/session_id");
            if thread_match || session_match {
                if let Some(usage) = row.pointer("/payload/thread_token_usage").cloned() {
                    row["type"] = "event_msg".into();
                    row["payload"] = serde_json::json!({"type":"token_count","info":{"total_token_usage":usage}});
                }
                continue;
            }
        }
        if row["type"] != "event_msg" || row["payload"]["type"] != "item_completed" {
            continue;
        }
        let item = &row["payload"]["item"];
        let Some(id) = item["id"].as_str() else { continue };
        let (name, input, output) = match item["type"].as_str() {
            Some("CommandExecution") => ("command_execution", &item["command"], &item["aggregated_output"]),
            Some("FileChange") => ("apply_patch", &item["changes"], &item["stdout"]),
            Some("DynamicToolCall" | "McpToolCall") => {
                let output = item.get("error").filter(|e| !e.is_null())
                    .or_else(|| item.get("result")).or_else(|| item.get("content_items"));
                (item["tool"].as_str().unwrap_or("tool"), &item["arguments"], output.unwrap_or(&Value::Null))
            }
            _ => continue,
        };
        let result = !output.is_null() && !results.contains(id);
        let mut output = if result { output.clone() } else { Value::Null };
        let parts = if output.is_object() { output.get_mut("content") } else { Some(&mut output) };
        for part in parts.and_then(Value::as_array_mut).into_iter().flatten() {
            if matches!(part["type"].as_str(), Some("image" | "audio" | "input_image")) {
                if let Some(fields) = part.as_object_mut() {
                    fields.remove("data");
                    fields.remove("image_url");
                }
            }
        }
        if !calls.contains(id) {
            let projected = serde_json::json!({"type":"function_call","id":id,
                "command":input,"stdout":output,"name":name});
            row["payload"]["item"] = projected;
        } else if result {
            let payload = serde_json::json!({"type":"function_call_output","call_id":id,"output":output});
            row["type"] = "response_item".into();
            row["payload"] = payload;
        }
    }
}
