// T3 Code history module
// Sources:
// - https://github.com/pingdotgg/t3code (MIT)
// - apps/server/src/config.ts (deriveServerPaths: dbPath = <baseDir>/userdata/statev2.sqlite)
// - apps/server/src/persistence/Migrations/055_OrchestrationV2.ts (table schemas)
// - apps/server/src/persistence/Migrations/OrchestrationV2/Foundation.ts (driver/provider_instance_id columns)
// - packages/contracts/src/orchestrationV2.ts (payload types)
// - packages/contracts/src/providerInstance.ts (ProviderDriverKind, defaultInstanceIdForDriver)
//
// T3 Code runs Claude Code, Codex, Cursor, OpenCode, Copilot, Antigravity, Devin and other
// agents in threads. Most of those agents write their own history files, which Armillary
// already imports through their own adapters. This module imports only threads whose provider
// driver Armillary does not read from the agent's own files, so no conversation is imported
// twice. The skipped drivers are listed in SKIPPED_DRIVERS below, with the Armillary adapter
// that already covers each one.
//
// A thread can name several providers (the user switched agent mid-thread). The messages are
// stored at thread level and cannot be attributed to one provider thread with certainty, so a
// thread that used any skipped driver is left out whole rather than risk duplicating part of
// a conversation Armillary already has.
//
// How a thread names its provider (file and line in the T3 Code source):
// - packages/contracts/src/orchestrationV2.ts line 1467: OrchestrationV2ProviderThread.driver
//   is the ProviderDriverKind. Line 249: OrchestrationV2ProviderRef.driver carries it too.
// - apps/server/src/persistence/Migrations/OrchestrationV2/Foundation.ts: adds the driver
//   column to orchestration_v2_projection_provider_threads, backfilled from
//   json_extract(payload_json, '$.driver') with the legacy provider column as fallback.
// - packages/contracts/src/providerInstance.ts: ProviderDriverKind is a branded slug;
//   defaultInstanceIdForDriver returns ProviderInstanceId.make(driver), so for default
//   instances the instance id equals the driver kind.
//
// The provider's native thread id is OrchestrationV2ProviderThread.nativeThreadRef.nativeId
// (orchestrationV2.ts line 248-255), also mirrored in nativeMetadata.deliveredInstructions
// .nativeThreadId. It is not imported: Armillary keys sessions by the T3 Code thread id.

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::mapping::parse_timestamp;
use crate::model::{
    normalized_message_id, normalized_session_id, ContentBlock, Message, NormalizedSession,
    Session, SourceProvenance, Usage,
};
use crate::modules::{extract_files_from_value, table_columns, table_exists};
use crate::readers::jsonl::ReaderError;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashSet;

/// Provider drivers whose own history files Armillary already imports through another adapter.
/// A T3 Code thread that used any of these is skipped whole: the agent wrote its own transcript
/// and Armillary reads it there. The second element of each pair is the Armillary adapter id
/// that already covers the driver, kept here as the explicit reason for the skip.
///
/// Sources for the driver kinds:
/// - packages/contracts/src/providerInstance.ts (ProviderDriverKind brand)
/// - apps/server/src/provider/model-manifest.json (compatibility[].driver)
/// - packages/provider-*/src/server/driver.ts (DRIVER_KIND per package)
/// - packages/provider-acp-registry/src/server/driver.ts (DRIVER_KIND = "acpRegistry")
///
/// ACP registry agents (driver "acpRegistry") are identified by their agentId in the provider
/// instance settings (userdata/settings.json), not in the database. The driver column stores
/// "acpRegistry" for all of them, so the agentId cannot be read from the database. ACP registry
/// threads are therefore imported: this covers Devin and other ACP agents Armillary does not
/// read. The gap: a Factory Droid or Kimi Code thread reached through the ACP registry would
/// also be imported even though Armillary reads those agents from their own files. That is a
/// known gap, listed in demo/dataset/README.md.
const SKIPPED_DRIVERS: &[(&str, &str)] = &[
    ("claudeAgent", "claude-code"),
    ("codex", "codex-cli"),
    ("cursor", "cursor-cli"),
    ("opencode", "opencode"),
    ("copilot", "github-copilot-cli"),
    ("githubCopilot", "github-copilot-cli"),
    ("antigravity", "antigravity-cli"),
];

pub fn read_from_snapshot(
    adapter: &AdapterDef,
    _source: &HistorySourceDef,
    provenance: &SourceProvenance,
    conn: &Connection,
) -> Result<Vec<NormalizedSession>, ReaderError> {
    // The V2 projection tables are the source of truth. If they are missing, this database
    // is from a T3 Code version too old (V1) or too new (renamed tables) to read safely.
    if !table_exists(conn, "orchestration_v2_projection_threads") {
        return Ok(Vec::new());
    }
    if !table_exists(conn, "orchestration_v2_projection_turn_items") {
        return Ok(Vec::new());
    }

    let thread_cols = table_columns(conn, "orchestration_v2_projection_threads");
    if !thread_cols.contains("thread_id") {
        return Ok(Vec::new());
    }

    // Projects give the workspace root for each thread.
    let projects = read_projects(conn);

    // Provider threads name the driver for each thread. A thread with any skipped driver
    // is left out whole (see the module doc comment).
    let thread_drivers = read_thread_drivers(conn);

    // Runs carry the model selection and the run status for each thread.
    let thread_runs = read_thread_runs(conn);

    let deleted_col = if thread_cols.contains("deleted_at") {
        "deleted_at"
    } else {
        "NULL"
    };
    let title_col = if thread_cols.contains("title") {
        "title"
    } else {
        "NULL"
    };
    let project_col = if thread_cols.contains("project_id") {
        "project_id"
    } else {
        "NULL"
    };
    let created_col = if thread_cols.contains("created_at") {
        "created_at"
    } else {
        "NULL"
    };
    let updated_col = if thread_cols.contains("updated_at") {
        "updated_at"
    } else {
        "NULL"
    };
    let archived_col = if thread_cols.contains("archived_at") {
        "archived_at"
    } else {
        "NULL"
    };
    let payload_col = if thread_cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT thread_id, {}, {}, {}, {}, {}, {} FROM orchestration_v2_projection_threads WHERE {} IS NULL",
        title_col, project_col, created_col, updated_col, archived_col, payload_col, deleted_col
    );

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1).ok().flatten(),
                row.get::<_, Option<String>>(2).ok().flatten(),
                row.get::<_, Option<String>>(3).ok().flatten(),
                row.get::<_, Option<String>>(4).ok().flatten(),
                row.get::<_, Option<String>>(5).ok().flatten(),
                row.get::<_, Option<String>>(6).ok().flatten(),
            ))
        })
        .map_err(|e| ReaderError::Parse(e.to_string()))?;

    let mut sessions = Vec::new();

    for row_res in rows {
        let (thread_id, title, project_id, created_raw, updated_raw, archived_raw, payload_json) =
            match row_res {
                Ok(v) => v,
                Err(_) => continue,
            };

        // Skip threads that used a provider Armillary already imports from the agent's own files.
        if let Some(drivers) = thread_drivers.get(&thread_id) {
            if drivers.iter().any(|d| is_skipped_driver(d)) {
                continue;
            }
        }

        let session_id = normalized_session_id(
            &provenance.store.id,
            Some(&thread_id),
            &provenance.source_path,
        );

        let started_at = created_raw.as_deref().and_then(parse_time);
        let ended_at = updated_raw.as_deref().and_then(parse_time);

        let project_root = project_id
            .as_deref()
            .and_then(|pid| projects.get(pid).cloned());

        // The model comes from the thread payload or the latest run.
        let model = payload_json
            .as_deref()
            .and_then(extract_model_from_payload)
            .or_else(|| thread_runs.get(&thread_id).and_then(|r| r.model.clone()));

        // Status: archived threads are completed; otherwise look at the latest run.
        let status = if archived_raw.is_some() {
            "completed".to_string()
        } else {
            thread_runs
                .get(&thread_id)
                .map(|r| r.status.clone())
                .unwrap_or_else(|| "unknown".to_string())
        };

        let messages = read_thread_turn_items(conn, &thread_id, &session_id, provenance, started_at);

        if messages.is_empty() {
            continue;
        }

        let turns = messages
            .iter()
            .filter(|m| {
                m.role == "user"
                    && m.blocks.iter().any(|b| {
                        matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. })
                    })
            })
            .count() as u32;

        sessions.push(NormalizedSession {
            session: Session {
                id: session_id,
                agent_id: adapter.id.clone(),
                installation_id: None,
                native_id: Some(thread_id),
                provenance: provenance.clone(),
                project_root,
                title,
                started_at,
                ended_at: None,
                model,
                status: status.clone(),
                completion: super::completion_from_native(&status, ended_at, "native thread status"),
                turns,
                usage: Usage::default(),
                parent_id: None,
                native_parent_id: None,
            },
            messages,
        });
    }

    Ok(sessions)
}

/// Whether a driver kind is one Armillary already imports from the agent's own history files.
fn is_skipped_driver(driver: &str) -> bool {
    SKIPPED_DRIVERS.iter().any(|(d, _)| *d == driver)
}

/// The workspace root of each project, keyed by project id.
fn read_projects(conn: &Connection) -> std::collections::HashMap<String, String> {
    let mut projects = std::collections::HashMap::new();
    if !table_exists(conn, "projection_projects") {
        return projects;
    }
    let cols = table_columns(conn, "projection_projects");
    if !cols.contains("project_id") || !cols.contains("workspace_root") {
        return projects;
    }
    let deleted = if cols.contains("deleted_at") {
        "WHERE deleted_at IS NULL"
    } else {
        ""
    };
    let sql = format!("SELECT project_id, workspace_root FROM projection_projects {}", deleted);
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for row in rows.flatten() {
                projects.insert(row.0, row.1);
            }
        }
    }
    projects
}

/// The set of driver kinds used by each thread, from the provider threads table.
/// The driver column was added by the Foundation migration; older databases carry it only
/// in payload_json or in the legacy provider column. Read all three.
fn read_thread_drivers(conn: &Connection) -> std::collections::HashMap<String, HashSet<String>> {
    let mut map: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    if !table_exists(conn, "orchestration_v2_projection_provider_threads") {
        return map;
    }
    let cols = table_columns(conn, "orchestration_v2_projection_provider_threads");
    if !cols.contains("thread_id") {
        return map;
    }

    let driver_col = if cols.contains("driver") {
        "driver"
    } else {
        "NULL"
    };
    let provider_col = if cols.contains("provider") {
        "provider"
    } else {
        "NULL"
    };
    let payload_col = if cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT thread_id, {}, {}, {} FROM orchestration_v2_projection_provider_threads WHERE thread_id IS NOT NULL",
        driver_col, provider_col, payload_col
    );

    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1).ok().flatten(),
                r.get::<_, Option<String>>(2).ok().flatten(),
                r.get::<_, Option<String>>(3).ok().flatten(),
            ))
        }) {
            for row in rows.flatten() {
                let (thread_id, driver, provider, payload_json) = row;
                let entry = map.entry(thread_id).or_default();
                if let Some(d) = driver {
                    if !d.is_empty() {
                        entry.insert(d);
                    }
                }
                if let Some(p) = provider {
                    if !p.is_empty() {
                        entry.insert(p);
                    }
                }
                if let Some(pj) = payload_json {
                    if let Ok(val) = serde_json::from_str::<Value>(&pj) {
                        if let Some(d) = val.get("driver").and_then(|v| v.as_str()) {
                            if !d.is_empty() {
                                entry.insert(d.to_string());
                            }
                        }
                        // The nativeThreadRef also carries a driver.
                        if let Some(d) = val
                            .pointer("/nativeThreadRef/driver")
                            .and_then(|v| v.as_str())
                        {
                            if !d.is_empty() {
                                entry.insert(d.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

struct RunInfo {
    status: String,
    model: Option<String>,
}

/// The latest run's status and model for each thread.
fn read_thread_runs(conn: &Connection) -> std::collections::HashMap<String, RunInfo> {
    let mut map = std::collections::HashMap::new();
    if !table_exists(conn, "orchestration_v2_projection_runs") {
        return map;
    }
    let cols = table_columns(conn, "orchestration_v2_projection_runs");
    if !cols.contains("thread_id") {
        return map;
    }

    let status_col = if cols.contains("status") {
        "status"
    } else {
        "NULL"
    };
    let payload_col = if cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL"
    };
    let requested_col = if cols.contains("requested_at") {
        "requested_at"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT thread_id, {}, {}, {} FROM orchestration_v2_projection_runs ORDER BY {} DESC",
        status_col, payload_col, requested_col, requested_col
    );

    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1).ok().flatten(),
                r.get::<_, Option<String>>(2).ok().flatten(),
            ))
        }) {
            for row in rows.flatten() {
                let (thread_id, status, payload_json) = row;
                // Keep the first (latest) run per thread.
                if map.contains_key(&thread_id) {
                    continue;
                }
                let model = payload_json.as_deref().and_then(extract_model_from_payload);
                map.insert(
                    thread_id,
                    RunInfo {
                        status: status.unwrap_or_else(|| "unknown".to_string()),
                        model,
                    },
                );
            }
        }
    }
    map
}

/// The model id from a payload_json (modelSelection or model field).
fn extract_model_from_payload(payload_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(payload_json).ok()?;
    extract_model_from_value(&val)
}

fn extract_model_from_value(val: &Value) -> Option<String> {
    // ModelSelection can be a plain string or an object with a model id.
    if let Some(m) = val.get("modelSelection") {
        if let Some(s) = m.as_str() {
            return Some(s.to_string());
        }
        if let Some(obj) = m.as_object() {
            for key in ["model", "id", "modelId", "value"] {
                if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                    return Some(s.to_string());
                }
            }
        }
    }
    // Fall back to a top-level model field.
    if let Some(s) = val.get("model").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    None
}

/// Read the conversation of a thread from the turn items table, in ordinal order.
/// User messages, assistant messages and tool calls become Messages; reasoning items,
/// system notices, approvals, checkpoints and plans are not imported.
fn read_thread_turn_items(
    conn: &Connection,
    thread_id: &str,
    session_id: &str,
    provenance: &SourceProvenance,
    thread_started_at: Option<i64>,
) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();

    let cols = table_columns(conn, "orchestration_v2_projection_turn_items");
    if !cols.contains("thread_id") || !cols.contains("payload_json") {
        return messages;
    }

    let type_col = if cols.contains("type") {
        "type"
    } else {
        "NULL"
    };
    let ordinal_col = if cols.contains("ordinal") {
        "ordinal"
    } else {
        "NULL"
    };
    let updated_col = if cols.contains("updated_at") {
        "updated_at"
    } else {
        "NULL"
    };
    let status_col = if cols.contains("status") {
        "status"
    } else {
        "NULL"
    };

    let payload_col = if cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT turn_item_id, {}, {}, {}, {}, {} FROM orchestration_v2_projection_turn_items WHERE thread_id = ?1 ORDER BY {}, turn_item_id ASC",
        type_col, ordinal_col, updated_col, status_col, payload_col, ordinal_col
    );

    let Ok(mut stmt) = conn.prepare(&sql) else {
        return messages;
    };
    let Ok(rows) = stmt.query_map([thread_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1).ok().flatten(),
            r.get::<_, Option<i64>>(2).ok().flatten(),
            r.get::<_, Option<String>>(3).ok().flatten(),
            r.get::<_, Option<String>>(4).ok().flatten(),
            r.get::<_, String>(5)?,
        ))
    }) else {
        return messages;
    };

    // Group turn items into messages. A user_message or assistant_message item starts a new
    // Message; tool call items that follow are appended as blocks to the current Message.
    // Tool result items are matched to their call by call_id within the same Message.
    let mut current_blocks: Vec<ContentBlock> = Vec::new();
    let mut current_role: Option<String> = None;
    let mut current_native_id: Option<String> = None;
    let mut current_at: Option<i64> = None;
    // Pending tool calls awaiting their result, keyed by call_id.
    let mut pending_calls: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    macro_rules! flush_message {
        () => {
            if let Some(role) = current_role.take() {
                if !current_blocks.is_empty() {
                    let seq = (messages.len() + 1) as u32;
                    let native_id = current_native_id.take();
                    let m_id = normalized_message_id(
                        session_id,
                        native_id.as_deref(),
                        &provenance.key(),
                        provenance.generation,
                        seq,
                    );
                    messages.push(Message {
                        id: m_id,
                        session_id: session_id.to_string(),
                        native_id,
                        seq,
                        role,
                        at: current_at.take().or(thread_started_at),
                        blocks: std::mem::take(&mut current_blocks),
                    });
                } else {
                    current_blocks.clear();
                    current_native_id = None;
                    current_at = None;
                }
                pending_calls.clear();
            }
        };
    }

    for row in rows.flatten() {
        let (item_id, item_type, _ordinal, updated_raw, _status, payload_json) = row;
        let item_type = item_type.unwrap_or_default();
        let at = updated_raw.as_deref().and_then(parse_time);
        let Ok(val) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };

        match item_type.as_str() {
            "user_message" => {
                flush_message!();
                current_role = Some("user".to_string());
                current_native_id = val
                    .get("messageId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| Some(item_id.clone()));
                current_at = at;
                if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        current_blocks.push(ContentBlock::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            "assistant_message" => {
                flush_message!();
                current_role = Some("assistant".to_string());
                current_native_id = val
                    .get("messageId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| Some(item_id.clone()));
                current_at = at;
                if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        current_blocks.push(ContentBlock::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            "command_execution" => {
                if current_role.is_none() {
                    current_role = Some("assistant".to_string());
                    current_native_id = Some(item_id.clone());
                    current_at = at;
                }
                let input_str = val.get("input").and_then(|v| v.as_str()).unwrap_or("");
                let description = val.get("description").and_then(|v| v.as_str());
                let mut input_map = serde_json::Map::new();
                input_map.insert("command".into(), Value::String(input_str.to_string()));
                if let Some(d) = description {
                    input_map.insert("description".into(), Value::String(d.to_string()));
                }
                let input = Value::Object(input_map);
                let mut files = Vec::new();
                extract_files_from_value(&input, &mut files);

                let call_id = item_id.clone();
                pending_calls.insert(call_id.clone(), current_blocks.len());
                current_blocks.push(ContentBlock::ToolCall {
                    call_id: call_id.clone(),
                    native_id: Some(call_id),
                    name: "command_execution".to_string(),
                    input,
                    files,
                });

                // The result may already be on the same item.
                let output = val.get("output").cloned().unwrap_or(Value::Null);
                if !output.is_null() {
                    let exit_code = val.get("exitCode").and_then(|v| v.as_i64());
                    let is_error = val
                        .get("outputIndicatesFailure")
                        .and_then(|v| v.as_bool())
                        .or_else(|| exit_code.map(|c| c != 0));
                    current_blocks.push(ContentBlock::ToolResult {
                        call_id: item_id.clone(),
                        output,
                        is_error,
                    });
                    pending_calls.remove(&item_id);
                }
            }
            "file_change" => {
                if current_role.is_none() {
                    current_role = Some("assistant".to_string());
                    current_native_id = Some(item_id.clone());
                    current_at = at;
                }
                let file_name = val
                    .get("fileName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let operation = val.get("operation").and_then(|v| v.as_str());
                let mut input_map = serde_json::Map::new();
                input_map.insert("fileName".into(), Value::String(file_name.clone()));
                if let Some(op) = operation {
                    input_map.insert("operation".into(), Value::String(op.to_string()));
                }
                if let Some(additions) = val.get("additions").and_then(|v| v.as_i64()) {
                    input_map.insert("additions".into(), Value::from(additions));
                }
                if let Some(deletions) = val.get("deletions").and_then(|v| v.as_i64()) {
                    input_map.insert("deletions".into(), Value::from(deletions));
                }
                let input = Value::Object(input_map);

                current_blocks.push(ContentBlock::ToolCall {
                    call_id: item_id.clone(),
                    native_id: Some(item_id.clone()),
                    name: "file_change".to_string(),
                    input,
                    files: vec![file_name],
                });
            }
            "file_search" => {
                if current_role.is_none() {
                    current_role = Some("assistant".to_string());
                    current_native_id = Some(item_id.clone());
                    current_at = at;
                }
                let pattern = val.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                let mut input_map = serde_json::Map::new();
                input_map.insert("pattern".into(), Value::String(pattern.to_string()));
                let input = Value::Object(input_map);
                let mut files = Vec::new();
                extract_files_from_value(&input, &mut files);

                current_blocks.push(ContentBlock::ToolCall {
                    call_id: item_id.clone(),
                    native_id: Some(item_id.clone()),
                    name: "file_search".to_string(),
                    input,
                    files,
                });

                if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
                    current_blocks.push(ContentBlock::ToolResult {
                        call_id: item_id.clone(),
                        output: Value::Array(results.clone()),
                        is_error: Some(false),
                    });
                }
            }
            "web_search" => {
                if current_role.is_none() {
                    current_role = Some("assistant".to_string());
                    current_native_id = Some(item_id.clone());
                    current_at = at;
                }
                let patterns = val
                    .get("patterns")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut input_map = serde_json::Map::new();
                input_map.insert("patterns".into(), Value::Array(patterns));
                let input = Value::Object(input_map);

                current_blocks.push(ContentBlock::ToolCall {
                    call_id: item_id.clone(),
                    native_id: Some(item_id.clone()),
                    name: "web_search".to_string(),
                    input,
                    files: Vec::new(),
                });

                if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
                    current_blocks.push(ContentBlock::ToolResult {
                        call_id: item_id.clone(),
                        output: Value::Array(results.clone()),
                        is_error: Some(false),
                    });
                }
            }
            // Reasoning, system notices, approvals, checkpoints, plans, errors, compaction,
            // handoffs, forks, subagents and request cards are not imported.
            _ => {}
        }
    }

    flush_message!();

    messages
}

/// A time as T3 Code stores it: ISO 8601 with a time zone.
fn parse_time(s: &str) -> Option<i64> {
    parse_timestamp(&Value::String(s.to_string()), None)
}
