// OpenCode history module
// Sources:
// - https://opencode.ai
// - https://github.com/anomalyco/opencode
// - https://github.com/anomalyco/opencode/blob/main/packages/desktop/src/main/storage/database.ts
// - https://github.com/anomalyco/opencode/releases

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::mapping::parse_timestamp;
use crate::model::{
    normalized_message_id, normalized_session_id, ContentBlock, Message, NormalizedSession,
    Session, SourceProvenance, Usage, UsageObservation, UsageSemantics,
};
use crate::modules::{extract_files_from_value, table_columns, table_exists, table_has_rowid};
use crate::readers::jsonl::ReaderError;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// OpenCode 2 has tables of its own. The ones of version 1 stay in the database after the update. OpenCode does
/// not copy everything into the new ones: a summary loses its message, and an old tool result loses its text. So
/// a session that is in both keeps its messages of version 1, and the new tables add what came after them: new
/// messages, and those that version 2 changed after the update.
pub fn read_from_snapshot(
    adapter: &AdapterDef,
    source: &HistorySourceDef,
    provenance: &SourceProvenance,
    conn: &Connection,
) -> Result<Vec<NormalizedSession>, ReaderError> {
    if adapter.id == "kilo-code" {
        super::kilo_code::check_database(conn)?;
    }
    let mut sessions = Vec::new();
    if table_exists(conn, "session_v2") {
        sessions = read_tables(adapter, source, provenance, conn, "session_v2")?;
    }
    if let Some(table) = ["session", "sessions"].into_iter().find(|t| table_exists(conn, t)) {
        let changed = if sessions.is_empty() { HashSet::new() } else { changed_messages(conn)? };
        for old in read_tables(adapter, source, provenance, conn, table)? {
            match sessions.iter_mut().find(|new| new.session.id == old.session.id) {
                Some(new) => add_newer_messages(new, old, &changed),
                None => sessions.push(old),
            }
        }
    }
    Ok(sessions)
}

/// The ids of the messages that were written in version 2 later than everything the session has in the tables of
/// version 1. The update copies the old times, so these are the ones that changed or came after it.
fn changed_messages(conn: &Connection) -> Result<HashSet<String>, ReaderError> {
    let has = |table: &str, columns: &[&str]| {
        let found = table_columns(conn, table);
        columns.iter().all(|c| found.contains(*c))
    };
    if !has("session_message", &["id", "session_id", "time_updated"]) || !has("message", &["session_id", "time_updated"]) {
        return Ok(HashSet::new());
    }
    let mut old = "SELECT session_id, time_updated FROM message".to_string();
    if has("part", &["session_id", "time_updated"]) {
        old.push_str(" UNION ALL SELECT session_id, time_updated FROM part");
    }
    let failed = |e: rusqlite::Error| ReaderError::Parse(e.to_string());
    let mut rows = conn.prepare(&format!(
        "SELECT m.id FROM session_message m
         JOIN (SELECT session_id, max(time_updated) AS last FROM ({old}) GROUP BY session_id) o ON o.session_id = m.session_id
         WHERE m.time_updated > o.last"
    )).map_err(failed)?;
    let ids = rows.query_map([], |row| row.get(0)).map_err(failed)?;
    ids.collect::<Result<_, _>>().map_err(failed)
}

fn add_newer_messages(new: &mut NormalizedSession, old: NormalizedSession, changed: &HashSet<String>) {
    let places: HashMap<String, usize> = old.messages.iter().enumerate().map(|(i, m)| (m.id.clone(), i)).collect();
    for message in std::mem::replace(&mut new.messages, old.messages) {
        match places.get(&message.id) {
            None => new.messages.push(message),
            Some(place) if message.native_id.as_ref().is_some_and(|id| changed.contains(id)) => new.messages[*place] = message,
            Some(_) => {}
        }
    }
    for (index, message) in new.messages.iter_mut().enumerate() {
        message.seq = index as u32 + 1;
    }
    new.session.turns = count_turns(&new.messages);
}

/// The messages in which the user wrote something.
fn count_turns(messages: &[Message]) -> u32 {
    let wrote = |m: &&Message| {
        m.role == "user" && m.blocks.iter().any(|b| matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. }))
    };
    messages.iter().filter(wrote).count() as u32
}

fn read_tables(
    adapter: &AdapterDef,
    _source: &HistorySourceDef,
    provenance: &SourceProvenance,
    conn: &Connection,
    session_table: &str,
) -> Result<Vec<NormalizedSession>, ReaderError> {
    let session_cols = table_columns(conn, session_table);
    if !session_cols.contains("id") {
        return Ok(Vec::new());
    }

    let title_col = if session_cols.contains("title") {
        "title"
    } else if session_cols.contains("slug") {
        "slug"
    } else {
        "NULL"
    };

    let dir_col = if session_cols.contains("directory") {
        "directory"
    } else if session_cols.contains("worktree") {
        "worktree"
    } else if session_cols.contains("cwd") {
        "cwd"
    } else {
        "NULL"
    };

    let created_col = if session_cols.contains("time_created") {
        "time_created"
    } else if session_cols.contains("created_at") {
        "created_at"
    } else {
        "NULL"
    };

    let updated_col = if session_cols.contains("time_updated") {
        "time_updated"
    } else if session_cols.contains("updated_at") {
        "updated_at"
    } else {
        "NULL"
    };

    let model_col = if session_cols.contains("model") {
        "model"
    } else {
        "NULL"
    };

    let tokens_in_col = if session_cols.contains("tokens_input") {
        "tokens_input"
    } else if session_cols.contains("tokens_in") {
        "tokens_in"
    } else if session_cols.contains("prompt_tokens") {
        "prompt_tokens"
    } else {
        "NULL"
    };

    let tokens_out_col = if session_cols.contains("tokens_output") {
        "tokens_output"
    } else if session_cols.contains("tokens_out") {
        "tokens_out"
    } else if session_cols.contains("completion_tokens") {
        "completion_tokens"
    } else {
        "NULL"
    };

    let parent_col = if session_cols.contains("parent_id") {
        "parent_id"
    } else {
        "NULL"
    };

    // A fork names the session it came from in fork_session_id, which is separate from parent_id.
    let fork_col = if session_cols.contains("fork_session_id") {
        "fork_session_id"
    } else {
        "NULL"
    };

    let status_col = if session_cols.contains("status") {
        "status"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM {}",
        title_col,
        dir_col,
        created_col,
        updated_col,
        model_col,
        tokens_in_col,
        tokens_out_col,
        parent_col,
        fork_col,
        status_col,
        session_table
    );

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };

    let rows = stmt
        .query_map([], |row| {
            let raw_id: String = row.get(0)?;
            let title: Option<String> = row.get(1).ok();
            let directory: Option<String> = row.get(2).ok();
            let created_raw: Option<Value> = row.get_ref(3).ok().map(val_ref_to_json);
            let updated_raw: Option<Value> = row.get_ref(4).ok().map(val_ref_to_json);
            let model_raw: Option<String> = row.get(5).ok();
            let tokens_in: Option<u64> = row
                .get::<_, Option<i64>>(6)
                .ok()
                .flatten()
                .map(|v| v.max(0) as u64);
            let tokens_out: Option<u64> = row
                .get::<_, Option<i64>>(7)
                .ok()
                .flatten()
                .map(|v| v.max(0) as u64);
            let parent_id: Option<String> = row.get(8).ok();
            let fork_session_id: Option<String> = row.get(9).ok();
            let native_status: Option<String> = row.get(10).ok();

            Ok((
                raw_id,
                title,
                directory,
                created_raw,
                updated_raw,
                model_raw,
                tokens_in,
                tokens_out,
                parent_id,
                fork_session_id,
                native_status,
            ))
        })
        .map_err(|e| ReaderError::Parse(e.to_string()))?;

    let is_v2 = session_table == "session_v2" && table_exists(conn, "session_message");
    let message_table = if is_v2 {
        None
    } else if table_exists(conn, "message") {
        Some("message")
    } else if table_exists(conn, "messages") {
        Some("messages")
    } else if adapter.id != "kilo-code" && table_exists(conn, "session_message") {
        Some("session_message")
    } else {
        None
    };

    let part_table = if table_exists(conn, "part") {
        Some("part")
    } else if table_exists(conn, "parts") {
        Some("parts")
    } else {
        None
    };

    // Kilo 7 projects both message formats into a single session table. Released
    // clients leave rows with no durable sequence in session_message. Kilo ignores
    // those rows too (packages/core/src/session/history.ts).
    let kilo = adapter.id == "kilo-code" && table_columns(conn, "session_message").contains("seq");
    let mut sessions = Vec::new();

    for row_res in rows {
        let (
            raw_id,
            title,
            directory,
            created_raw,
            updated_raw,
            model_raw,
            tokens_in,
            tokens_out,
            parent_id,
            fork_session_id,
            native_status,
        ) = match row_res {
            Ok(data) => data,
            Err(_) => continue,
        };

        let session_id = normalized_session_id(
            &provenance.store.id,
            Some(&raw_id),
            &provenance.source_path,
        );
        let started_at = created_raw
            .and_then(|v| parse_timestamp(&v, None))
            .map(normalize_ms);
        let ended_at = updated_raw
            .and_then(|v| parse_timestamp(&v, None))
            .map(normalize_ms);

        let model = model_raw.and_then(|m| {
            if let Ok(parsed) = serde_json::from_str::<Value>(&m) {
                if let Some(id) = parsed.get("id").and_then(|v| v.as_str()) {
                    return Some(id.to_string());
                }
            }
            Some(m)
        });
        // A session has a model only after the person chose one. Like OpenCode, take that of the last answer.
        let model = model.or_else(|| {
            let last = "SELECT json_extract(data,'$.model.id') FROM session_message
                 WHERE session_id=?1 AND type='assistant' ORDER BY seq DESC LIMIT 1";
            is_v2.then(|| conn.query_row(last, [&raw_id], |r| r.get(0)).ok()).flatten()
        });

        let mut messages = Vec::new();
        if is_v2 {
            messages = read_v2_messages(conn, &raw_id, &session_id, provenance)
                .into_iter()
                .map(|(m, _)| m)
                .collect();
        }

        if let Some(msg_tbl) = message_table {
            let msg_cols = table_columns(conn, msg_tbl);
            let has_data = msg_cols.contains("data");
            let has_role = msg_cols.contains("role");
            let has_content = msg_cols.contains("content") || msg_cols.contains("text");
            let time_col = if msg_cols.contains("time_created") {
                "time_created"
            } else if msg_cols.contains("created_at") {
                "created_at"
            } else {
                "NULL"
            };

            // Equal created times keep the insertion order (rowid), which for the
            // migrated rows is the conversation order; their hash ids must not decide.
            let msg_tie = if table_has_rowid(conn, msg_tbl) { "rowid" } else { "id" };
            let msg_sql = format!(
                "SELECT id, {}, {}, {}, {} FROM {} WHERE session_id = ?1 ORDER BY {} ASC, {} ASC",
                if has_role { "role" } else { "NULL" },
                if has_content {
                    if msg_cols.contains("content") {
                        "content"
                    } else {
                        "text"
                    }
                } else {
                    "NULL"
                },
                if has_data { "data" } else { "NULL" },
                if time_col != "NULL" { time_col } else { "NULL" },
                msg_tbl,
                if time_col != "NULL" { time_col } else { "id" },
                msg_tie
            );

            if let Ok(mut msg_stmt) = conn.prepare(&msg_sql) {
                let msg_rows = msg_stmt.query_map([&raw_id], |m_row| {
                    let msg_id: String = m_row.get(0)?;
                    let direct_role: Option<String> = m_row.get(1).ok();
                    let direct_content: Option<String> = m_row.get(2).ok();
                    let data_str: Option<String> = m_row.get(3).ok();
                    let msg_ts: Option<i64> = m_row.get(4).ok();
                    Ok((msg_id, direct_role, direct_content, data_str, msg_ts))
                });

                if let Ok(m_iter) = msg_rows {
                    for m_res in m_iter {
                        let (msg_id, direct_role, direct_content, data_str, msg_ts) = match m_res {
                            Ok(vals) => vals,
                            Err(_) => continue,
                        };

                        let parsed_data = data_str
                            .as_deref()
                            .and_then(|d| serde_json::from_str::<Value>(d).ok());
                        let role = direct_role
                            .or_else(|| {
                                parsed_data
                                    .as_ref()
                                    .and_then(|p| p.get("role"))
                                    .and_then(|r| r.as_str())
                                    .map(|s| s.to_string())
                            })
                            .unwrap_or_else(|| "user".to_string());

                        let at = msg_ts.map(normalize_ms).or(started_at);
                        let mut blocks = Vec::new();

                        // Query parts if part table exists
                        if let Some(prt_tbl) = part_table {
                            let part_cols = table_columns(conn, prt_tbl);
                            let p_data_col =
                                if part_cols.contains("data") { "data" } else { "NULL" };
                            let p_time_col = if part_cols.contains("time_created") {
                                "time_created"
                            } else if part_cols.contains("created_at") {
                                "created_at"
                            } else {
                                "NULL"
                            };

                            // The parts of one message share one created time after a
                            // migration, so they keep their insertion order too.
                            let part_tie = if table_has_rowid(conn, prt_tbl) { "rowid" } else { "id" };
                            let part_sql = format!(
                                "SELECT id, {} FROM {} WHERE message_id = ?1 ORDER BY {} ASC, {} ASC",
                                p_data_col,
                                prt_tbl,
                                if p_time_col != "NULL" { p_time_col } else { "id" },
                                part_tie
                            );

                            if let Ok(mut p_stmt) = conn.prepare(&part_sql) {
                                if let Ok(p_rows) = p_stmt.query_map([&msg_id], |p_row| {
                                    let p_data: Option<String> = p_row.get(1).ok();
                                    Ok(p_data)
                                }) {
                                    for p_res in p_rows.flatten().flatten() {
                                        if let Ok(p_val) = serde_json::from_str::<Value>(&p_res) {
                                            let p_type = p_val
                                                .get("type")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            if p_type == "text" {
                                                if let Some(t) =
                                                    p_val.get("text").and_then(|v| v.as_str())
                                                {
                                                    blocks.push(ContentBlock::Text {
                                                        text: t.to_string(),
                                                    });
                                                }
                                            } else if p_type == "file" && adapter.id == "kilo-code" {
                                                let field = |key: &str| p_val.get(key).and_then(Value::as_str).map(str::to_owned);
                                                let url = field("url").filter(|u| !u.starts_with("data:"));
                                                blocks.push(ContentBlock::Attachment {
                                                    reference: field("filename").or(url).unwrap_or_else(|| "inline file".into()),
                                                    mime_type: field("mime"),
                                                    label: Some("file".into()),
                                                });
                                            } else if p_type == "tool" && p_val.get("tool").is_some() {
                                                blocks.extend(tool_blocks(&p_val, "callID", "tool"));
                                            } else if p_type == "tool" || p_type == "tool_call" {
                                                let call_obj =
                                                    p_val.get("call").unwrap_or(&p_val);
                                                let tool_name = call_obj
                                                    .get("name")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("unknown")
                                                    .to_string();

                                                let input_val = call_obj
                                                    .get("input")
                                                    .cloned()
                                                    .unwrap_or(Value::Null);

                                                let mut files = Vec::new();
                                                extract_files_from_value(&input_val, &mut files);

                                                let native_id = call_obj
                                                    .get("id")
                                                    .and_then(|v| v.as_str())
                                                    .map(|s| s.to_string());
                                                let call_id = native_id.clone().unwrap_or_else(
                                                    || {
                                                        armillary_model::stable_id(
                                                            "tool",
                                                            &[&format!(
                                                                "{}_{}",
                                                                msg_id,
                                                                blocks.len()
                                                            )],
                                                        )
                                                    },
                                                );

                                                blocks.push(ContentBlock::ToolCall {
                                                    call_id,
                                                    native_id,
                                                    name: tool_name,
                                                    input: input_val,
                                                    files,
                                                });
                                            } else if p_type == "tool_result" {
                                                let call_id = p_val
                                                    .get("tool_call_id")
                                                    .or_else(|| p_val.get("id"))
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("")
                                                    .to_string();
                                                let output = p_val
                                                    .get("content")
                                                    .or_else(|| p_val.get("output"))
                                                    .cloned()
                                                    .unwrap_or_else(|| p_val.clone());
                                                let is_error = p_val
                                                    .get("is_error")
                                                    .and_then(|v| v.as_bool());
                                                blocks.push(ContentBlock::ToolResult {
                                                    call_id,
                                                    output,
                                                    is_error,
                                                });
                                            } else if p_type == "code" {
                                                let code = p_val
                                                    .get("code")
                                                    .and_then(|v| v.as_str())
                                                    .unwrap_or("")
                                                    .to_string();
                                                let language = p_val
                                                    .get("language")
                                                    .and_then(|v| v.as_str())
                                                    .map(|s| s.to_string());
                                                blocks.push(ContentBlock::Code {
                                                    code,
                                                    language,
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if blocks.is_empty() {
                            if let Some(c) = direct_content {
                                blocks.push(ContentBlock::Text { text: c });
                            } else {
                                blocks.push(ContentBlock::Text {
                                    text: String::new(),
                                });
                            }
                        }

                        let msg_seq = (messages.len() + 1) as u32;
                        let m_id = normalized_message_id(
                            &session_id,
                            Some(&msg_id),
                            &provenance.key(),
                            provenance.generation,
                            msg_seq,
                        );

                        messages.push(Message {
                            id: m_id,
                            session_id: session_id.clone(),
                            native_id: Some(msg_id),
                            seq: msg_seq,
                            role,
                            at,
                            blocks,
                        });
                    }
                }
            }
        }

        if kilo {
            // The same message can be present in both projections. Prefer the
            // durable version on an ID match. Order the merged list with a
            // stable merge: durable rows keep their session_message.seq order;
            // version-1-only rows (no durable seq) are inserted by their own
            // created time before the first durable row that is newer. This
            // keeps an upgraded session's old half before its new half instead
            // of behind it.
            let v2 = read_v2_messages(conn, &raw_id, &session_id, provenance);
            let mut durable_seq: HashMap<String, u32> = HashMap::new();
            for (message, seq) in &v2 {
                durable_seq.insert(message.id.clone(), *seq);
            }

            // Separate rows into durable (have a session_message.seq) and
            // version-1-only (no durable counterpart).
            let mut durable_rows: Vec<(u32, Message)> = Vec::new();
            let mut v1_only_rows: Vec<Message> = Vec::new();
            let mut seen_durable: HashSet<String> = HashSet::new();

            // Version-1 rows: those with a durable counterpart go to durable_rows
            // (we will replace them with the durable version below); those without
            // go to v1_only_rows.
            for message in messages.iter() {
                if durable_seq.contains_key(&message.id) {
                    // Will be replaced by the durable version below.
                    continue;
                }
                v1_only_rows.push(message.clone());
            }
            // Durable rows from session_message, in seq order. This includes both
            // rows that have a V1 counterpart (replacing them) and durable-only rows.
            for (message, seq) in v2 {
                if seen_durable.insert(message.id.clone()) {
                    durable_rows.push((seq, message));
                }
            }
            durable_rows.sort_by_key(|(seq, _)| *seq);

            // Stable merge: insert each V1-only row before the first durable
            // row whose created time is strictly newer. Missing time on
            // either side: treated as i64::MAX (sorts last). Equal times inside
            // the version-1 half keep the order the query returned, which is the
            // insertion order (rowid): for migrated rows that is the conversation
            // order, and their hash ids must not decide. sort_by is stable, so
            // ties keep it. Across the halves an exactly equal time is still
            // decided by the native id, because rowid and seq are not comparable.
            fn native_id(m: &Message) -> &str {
                m.native_id.as_deref().unwrap_or(&m.id)
            }
            let mut v1_sorted: Vec<&Message> = v1_only_rows.iter().collect();
            v1_sorted.sort_by(|a, b| {
                let ta = a.at.unwrap_or(i64::MAX);
                let tb = b.at.unwrap_or(i64::MAX);
                ta.cmp(&tb)
            });
            let mut v1_iter = v1_sorted.iter().peekable();

            let mut merged: Vec<Message> = Vec::new();
            for (_, durable_msg) in &durable_rows {
                let durable_time = durable_msg.at.unwrap_or(i64::MAX);
                while let Some(v1_msg) = v1_iter.peek() {
                    let v1_time = v1_msg.at.unwrap_or(i64::MAX);
                    if v1_time < durable_time
                        || (v1_time == durable_time && native_id(v1_msg) < native_id(durable_msg))
                    {
                        merged.push((**v1_msg).clone());
                        v1_iter.next();
                    } else {
                        break;
                    }
                }
                merged.push(durable_msg.clone());
            }
            for v1_msg in v1_iter {
                merged.push((**v1_msg).clone());
            }

            messages = merged
                .into_iter()
                .enumerate()
                .map(|(i, mut m)| {
                    m.seq = i as u32 + 1;
                    m
                })
                .collect();
        }
        let turns = count_turns(&messages);

        let mut observations = Vec::new();
        if tokens_in.is_some() || tokens_out.is_some() {
            observations.push(UsageObservation {
                event_id: armillary_model::stable_id("usage-summary", &[&session_id]),
                semantics: UsageSemantics::Cumulative,
                input_tokens: tokens_in,
                output_tokens: tokens_out,
                at: ended_at.or(started_at),
            });
        }
        let usage = Usage::from_observations(observations).unwrap_or_default();

        let status = native_status.unwrap_or_else(|| "unknown".to_string());

        // A fork names its origin in fork_session_id. parent_id is for a child session.
        // When both are set, parent_id wins: it is the closer relation.
        let effective_parent = parent_id.or(fork_session_id);
        let normalized_parent = effective_parent.as_deref().map(|p| {
            normalized_session_id(&provenance.store.id, Some(p), &provenance.source_path)
        });

        sessions.push(NormalizedSession {
            session: Session {
                id: session_id,
                agent_id: adapter.id.clone(),
                installation_id: None,
                native_id: Some(raw_id),
                provenance: provenance.clone(),
                project_root: directory,
                title,
                started_at,
                ended_at: None,
                model,
                status: status.clone(),
                completion: super::completion_from_native(&status, None, "native session status"),
                turns,
                usage,
                parent_id: normalized_parent,
                native_parent_id: effective_parent,
            },
            messages,
        });
    }

    Ok(sessions)
}

/// A tool of an assistant message: the call, and its result once it is done. Both versions of OpenCode keep
/// the input and the result in `state`; the names of the other two fields differ.
fn tool_blocks(tool: &Value, id: &str, name: &str) -> Vec<ContentBlock> {
    let text = |key: &str| tool.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let state = tool.get("state").unwrap_or(&Value::Null);
    let input = state.get("input").cloned().unwrap_or(Value::Null);
    let mut files = Vec::new();
    extract_files_from_value(&input, &mut files);
    let call_id = text(id);
    if call_id.is_empty() {
        return vec![];
    }
    let mut blocks = vec![ContentBlock::ToolCall {
        call_id: call_id.clone(),
        native_id: Some(call_id.clone()),
        name: text(name),
        input,
        files,
    }];
    let output = match state.get("status").and_then(Value::as_str) {
        Some("completed") => state.get("output").cloned().or_else(|| state.get("content").map(plain)),
        Some("error") => state.pointer("/error/message").or_else(|| state.get("error")).cloned(),
        _ => None,
    };
    if let Some(output) = output {
        let is_error = Some(state.get("status").and_then(Value::as_str) == Some("error"));
        blocks.push(ContentBlock::ToolResult { call_id, output, is_error });
    }
    blocks
}

/// The content of a result as its text when it is only text. Files keep their place in the list.
fn plain(content: &Value) -> Value {
    let texts: Option<Vec<&str>> =
        content.as_array().and_then(|parts| parts.iter().map(|p| p.get("text").and_then(Value::as_str)).collect());
    texts.map_or_else(|| content.clone(), |texts| Value::String(texts.join("\n")))
}

/// The messages of an OpenCode 2 session (packages/schema/src/session-message.ts). What a person did not
/// see as a message (a changed model, a notice to the model, the end of a turn) is left out.
fn read_v2_messages(
    conn: &Connection,
    raw_id: &str,
    session_id: &str,
    provenance: &SourceProvenance,
) -> Vec<(Message, u32)> {
    // Newer databases have the content of an assistant message in a table of its own, older ones in `content`.
    let mut parts = if table_exists(conn, "session_part") {
        conn.prepare("SELECT data FROM session_part WHERE message_id = ?1 ORDER BY ordinal").ok()
    } else {
        None
    };
    let kilo = provenance.adapter_id == "kilo-code";
    let sql = if kilo {
        "SELECT id, type, data, time_created, seq FROM session_message WHERE session_id = ?1 AND seq IS NOT NULL ORDER BY seq"
    } else {
        "SELECT id, type, data, time_created, seq FROM session_message WHERE session_id = ?1 ORDER BY seq"
    };
    let Ok(mut rows) = conn.prepare(sql) else {
        return vec![];
    };
    let Ok(rows) = rows.query_map([raw_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3).ok(),
            r.get::<_, Option<i64>>(4).ok().flatten(),
        ))
    }) else {
        return vec![];
    };
    let mut messages: Vec<(Message, u32)> = Vec::new();
    for (id, kind, data, at, db_seq) in rows.flatten() {
        let Ok(data) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let text = |v: &Value| v.get("text").and_then(Value::as_str).map(str::to_owned);
        let mut blocks: Vec<ContentBlock> = Vec::new();
        match kind.as_str() {
            "user" => {
                blocks.extend(text(&data).filter(|t| !t.is_empty()).map(|text| ContentBlock::Text { text }));
                for file in data.get("files").and_then(Value::as_array).into_iter().flatten() {
                    let field = |key: &str| file.get(key).and_then(Value::as_str).map(str::to_owned);
                    // The file itself is never stored, also not when it is in the address.
                    let place = field("uri").filter(|u| !u.starts_with("data:"));
                    blocks.push(ContentBlock::Attachment {
                        reference: field("name").or(place).unwrap_or_else(|| "inline file".into()),
                        mime_type: field("mime"),
                        label: Some("file".into()),
                    });
                }
            }
            "assistant" => {
                let mut content: Vec<Value> =
                    data.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
                if let Some(Ok(found)) = parts.as_mut().map(|p| p.query_map([&id], |r| r.get::<_, String>(0))) {
                    content.extend(found.flatten().filter_map(|p| serde_json::from_str(&p).ok()));
                }
                for part in &content {
                    match part.get("type").and_then(Value::as_str) {
                        Some("text") => blocks.extend(text(part).map(|text| ContentBlock::Text { text })),
                        Some("tool") => blocks.extend(tool_blocks(part, "id", "name")),
                        _ => {}
                    }
                }
                // Why there is no answer, or only a part of one. That the person stopped it is not an error.
                let error = data.get("error").filter(|e| !kilo && e.get("type").and_then(Value::as_str) != Some("aborted"));
                blocks.extend(error.and_then(|e| {
                    let field = |key: &str| e.get(key).and_then(Value::as_str).map(str::to_owned);
                    Some(ContentBlock::Error { message: field("message")?, code: field("type") })
                }));
            }
            // A command the person ran with "!". Kilo names it callID and keeps the output as text, OpenCode
            // names it shellID and keeps the output with its size (Shell in session-message.ts).
            "shell" => {
                if let Some(call_id) = data.get("callID").or_else(|| data.get("shellID")).and_then(Value::as_str) {
                    blocks.push(ContentBlock::ToolCall {
                        call_id: call_id.into(),
                        native_id: Some(call_id.into()),
                        name: "shell".into(),
                        input: serde_json::json!({"command": data["command"]}),
                        files: Vec::new(),
                    });
                    if let Some(output) = data.pointer("/output/output").or_else(|| data.get("output")) {
                        blocks.push(ContentBlock::ToolResult {
                            call_id: call_id.into(),
                            output: output.clone(),
                            is_error: None,
                        });
                    }
                }
            }
            // The summary that takes the place of the earlier messages in the model's context.
            "compaction" if kilo || data.get("status").and_then(Value::as_str) == Some("completed") => {
                // Released Kilo stores the canonical summary as kilo_summary next to
                // the summary it shows; read it when the row has no summary of its own.
                let summary = data
                    .get("summary")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .or_else(|| data.get("kilo_summary").and_then(Value::as_str).filter(|t| !t.is_empty()));
                blocks.extend(summary.map(|text| ContentBlock::Text { text: text.into() }));
            }
            _ => {}
        }
        if blocks.is_empty() {
            continue;
        }
        let seq = messages.len() as u32 + 1;
        let durable_seq = db_seq.map(|s| s as u32).unwrap_or(seq);
        messages.push((
            Message {
                id: normalized_message_id(session_id, Some(&id), &provenance.key(), provenance.generation, seq),
                session_id: session_id.to_string(),
                native_id: Some(id),
                seq,
                role: if matches!(kind.as_str(), "compaction" | "shell") { "assistant".into() } else { kind },
                at: at.map(normalize_ms),
                blocks,
            },
            durable_seq,
        ));
    }
    messages
}

fn normalize_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 100_000_000_000 {
        ts * 1000
    } else {
        ts
    }
}

fn val_ref_to_json(vref: rusqlite::types::ValueRef) -> Value {
    match vref {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(i) => Value::Number(i.into()),
        rusqlite::types::ValueRef::Real(r) => {
            serde_json::Number::from_f64(r).map(Value::Number).unwrap_or(Value::Null)
        }
        rusqlite::types::ValueRef::Text(t) => {
            Value::String(String::from_utf8_lossy(t).to_string())
        }
        rusqlite::types::ValueRef::Blob(b) => {
            Value::String(format!("<blob len={}>", b.len()))
        }
    }
}
