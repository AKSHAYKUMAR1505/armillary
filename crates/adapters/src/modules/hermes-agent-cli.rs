// Hermes Agent CLI history module
// Sources:
// - https://hermes-agent.nousresearch.com
// - https://hermes-agent.nousresearch.com/docs/user-guide/cli
// - https://github.com/NousResearch/hermes-agent
// - https://github.com/NousResearch/hermes-agent/blob/main/hermes_state_sessions.py
// - https://github.com/NousResearch/hermes-agent/blob/main/hermes_state_dbfile.py

use crate::adapter_spec::{AdapterDef, HistorySourceDef};
use crate::model::{
    normalized_message_id, normalized_session_id, taken_back_id, ContentBlock, Message,
    NormalizedSession, Session, SourceProvenance, Usage, UsageObservation, UsageSemantics,
};
use crate::modules::{extract_files_from_value, table_columns, table_exists};
use crate::readers::jsonl::ReaderError;
use armillary_model::CopiesShown;
use rusqlite::Connection;
use serde_json::Value;

pub fn read_from_snapshot(
    adapter: &AdapterDef,
    _source: &HistorySourceDef,
    provenance: &SourceProvenance,
    conn: &Connection,
    copies: &mut CopiesShown,
) -> Result<Vec<NormalizedSession>, ReaderError> {
    if !table_exists(conn, "sessions") {
        return Ok(Vec::new());
    }

    let sess_cols = table_columns(conn, "sessions");
    if !sess_cols.contains("id") {
        return Ok(Vec::new());
    }

    let start_col = if sess_cols.contains("started_at") {
        "started_at"
    } else {
        "NULL"
    };
    let end_col = if sess_cols.contains("ended_at") {
        "ended_at"
    } else {
        "NULL"
    };
    let model_col = if sess_cols.contains("model") {
        "model"
    } else {
        "NULL"
    };
    let cwd_col = if sess_cols.contains("cwd") {
        "cwd"
    } else {
        "NULL"
    };
    let title_col = if sess_cols.contains("title") {
        "title"
    } else {
        "NULL"
    };
    let in_tok_col = if sess_cols.contains("input_tokens") {
        "input_tokens"
    } else {
        "NULL"
    };
    let out_tok_col = if sess_cols.contains("output_tokens") {
        "output_tokens"
    } else {
        "NULL"
    };
    let status_col = if sess_cols.contains("status") {
        "status"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT id, {}, {}, {}, {}, {}, {}, {}, {} FROM sessions",
        start_col, end_col, model_col, cwd_col, title_col, in_tok_col, out_tok_col, status_col
    );

    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };

    let session_rows = stmt
        .query_map([], |row| {
            let raw_id: String = row.get(0)?;
            let started_at: Option<f64> = row.get(1).ok();
            let ended_at: Option<f64> = row.get(2).ok();
            let model: Option<String> = row.get(3).ok();
            let cwd: Option<String> = row.get(4).ok();
            let title: Option<String> = row.get(5).ok();
            let input_tokens: Option<i64> = row.get(6).ok();
            let output_tokens: Option<i64> = row.get(7).ok();
            let native_status: Option<String> = row.get(8).ok();

            Ok((
                raw_id,
                started_at,
                ended_at,
                model,
                cwd,
                title,
                input_tokens.map(|v| v.max(0) as u64),
                output_tokens.map(|v| v.max(0) as u64),
                native_status,
            ))
        })
        .map_err(|e| ReaderError::Parse(e.to_string()))?;

    let has_messages = table_exists(conn, "messages");
    let mut sessions = Vec::new();

    for sess_res in session_rows {
        let (
            raw_id,
            started_f64,
            ended_f64,
            model,
            cwd,
            title,
            tokens_in,
            tokens_out,
            native_status,
        ) = match sess_res {
            Ok(v) => v,
            Err(_) => continue,
        };

        let session_id = normalized_session_id(
            &provenance.store.id,
            Some(&raw_id),
            &provenance.source_path,
        );
        let started_at = started_f64.and_then(real_to_ms);
        let ended_at = ended_f64.and_then(real_to_ms);

        let mut conversation_messages: Vec<Message> = Vec::new();
        let mut taken_back_messages: Vec<Message> = Vec::new();

        if has_messages {
            let msg_cols = table_columns(conn, "messages");
            let has_role = msg_cols.contains("role");
            let has_content = msg_cols.contains("content");
            let has_tool_name = msg_cols.contains("tool_name");
            let has_tool_calls = msg_cols.contains("tool_calls");
            let has_tool_call_id = msg_cols.contains("tool_call_id");
            let has_ts = msg_cols.contains("timestamp");
            let has_active = msg_cols.contains("active");
            let has_compacted = msg_cols.contains("compacted");
            let has_message_uid = msg_cols.contains("message_uid");
            let has_display_order = msg_cols.contains("display_order");
            let has_tool_call_uids = msg_cols.contains("tool_call_uids");
            let has_tool_call_uid = msg_cols.contains("tool_call_uid");

            // Hermes reads conversation rows by id: its timestamps are not monotonic
            // (persistence/sqlite/conversation/_store/messages.py:1466-1473). All rows are read;
            // which are shown and which were taken back is decided below by Hermes' own display
            // rules, so that taken back turns can be kept in a session of their own.
            let msg_sql = format!(
                "SELECT id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM messages WHERE session_id = ?1 ORDER BY id ASC",
                if has_role { "role" } else { "NULL" },
                if has_content { "content" } else { "NULL" },
                if has_tool_name { "tool_name" } else { "NULL" },
                if has_tool_calls { "tool_calls" } else { "NULL" },
                if has_tool_call_id { "tool_call_id" } else { "NULL" },
                if has_ts { "timestamp" } else { "NULL" },
                if has_active { "active" } else { "NULL" },
                if has_compacted { "compacted" } else { "NULL" },
                if has_message_uid { "message_uid" } else { "NULL" },
                if has_display_order { "display_order" } else { "NULL" },
                if has_tool_call_uids { "tool_call_uids" } else { "NULL" },
                if has_tool_call_uid { "tool_call_uid" } else { "NULL" },
            );

            let mut rows: Vec<HermRow> = Vec::new();
            if let Ok(mut msg_stmt) = conn.prepare(&msg_sql) {
                if let Ok(m_rows) = msg_stmt.query_map([&raw_id], |m_row| {
                    Ok(HermRow {
                        id: m_row.get(0)?,
                        role: m_row.get(1).ok(),
                        content: m_row.get(2).ok(),
                        tool_name: m_row.get(3).ok(),
                        tool_calls_raw: m_row.get(4).ok(),
                        tool_call_id: m_row.get(5).ok(),
                        ts: m_row.get(6).ok(),
                        active: m_row.get(7).ok(),
                        compacted: m_row.get(8).ok(),
                        message_uid: m_row.get(9).ok(),
                        display_order: m_row.get(10).ok(),
                        tool_call_uids: m_row.get(11).ok(),
                        tool_call_uid: m_row.get(12).ok(),
                    })
                }) {
                    for m_res in m_rows.flatten() {
                        rows.push(m_res);
                    }
                }
            }

            // Without the active column there is no way to tell what was taken back or which rows
            // are copies of one logical message: every row reads in the conversation, as before.
            let (shown_rows, back_rows, hidden) = if has_active {
                display_partition(&rows, has_compacted)
            } else {
                (rows.iter().collect(), Vec::new(), Vec::new())
            };
            if !hidden.is_empty() {
                let hidden = hidden.into_iter().map(|(copy, shown)| (copy.to_string(), shown.to_string()));
                copies.insert(raw_id.clone(), hidden.collect());
            }

            for row in shown_rows {
                let seq = (conversation_messages.len() + 1) as u32;
                conversation_messages.push(build_message(row, &session_id, provenance, seq));
            }
            for row in back_rows {
                let seq = (taken_back_messages.len() + 1) as u32;
                taken_back_messages.push(build_message(row, &session_id, provenance, seq));
            }
        }

        let status = native_status.unwrap_or_else(|| "unknown".to_string());

        // The conversation session keeps the session-level tokens; they are cumulative for the
        // whole session and cannot be split per message.
        let conv_turns = conversation_messages
            .iter()
            .filter(|m| {
                m.role == "user"
                    && m.blocks.iter().any(|b| {
                        matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. })
                    })
            })
            .count() as u32;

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

        let conversation = NormalizedSession {
            session: Session {
                id: session_id.clone(),
                agent_id: adapter.id.clone(),
                installation_id: None,
                native_id: Some(raw_id.clone()),
                provenance: provenance.clone(),
                project_root: cwd.clone(),
                title: title.clone(),
                started_at,
                ended_at,
                model: model.clone(),
                status: status.clone(),
                completion: super::completion_from_native(&status, ended_at, "sessions.ended_at"),
                turns: conv_turns,
                usage,
                parent_id: None,
                native_parent_id: None,
            },
            messages: conversation_messages,
        };

        sessions.push(conversation);

        // The turns that were taken back go in a session of their own beside the conversation,
        // as the engine does for Qwen and Gemini (normalize_apart in crates/adapters/src/engine.rs).
        // Only what is really gone from Hermes' own display is taken back: a logical message
        // whose newest copy is removed (display_partition above). A compaction original whose
        // carrier has other words stays in the conversation at its own place; no stored words
        // are lost. The archive moves taken back rows there from the conversation on the next
        // import (set_taken_back_apart in crates/archive/src/archive.rs). Tokens stay with the
        // conversation: Hermes stores them cumulatively per session.
        if !taken_back_messages.is_empty() {
            let back_native_id = taken_back_id(&raw_id);
            let back_session_id = normalized_session_id(
                &provenance.store.id,
                Some(&back_native_id),
                &provenance.source_path,
            );

            // Renumber and re-identify the messages for the taken-back session. The native_id
            // (the row id) stays the same, so the archive can match them against what the
            // conversation already holds.
            let mut back_messages = taken_back_messages;
            for (i, m) in back_messages.iter_mut().enumerate() {
                m.seq = (i + 1) as u32;
                m.session_id = back_session_id.clone();
                m.id = normalized_message_id(
                    &back_session_id,
                    m.native_id.as_deref(),
                    &provenance.key(),
                    provenance.generation,
                    m.seq,
                );
            }

            let back_turns = back_messages
                .iter()
                .filter(|m| {
                    m.role == "user"
                        && m.blocks.iter().any(|b| {
                            matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. })
                        })
                })
                .count() as u32;

            // The title names the first user line, as the engine does ("Taken back: ..." after
            // its first user line, or "Taken back turns").
            let asked = back_messages
                .iter()
                .filter(|m| m.role == "user")
                .flat_map(|m| &m.blocks)
                .find_map(|b| match b {
                    ContentBlock::Text { text } => {
                        text.lines().map(str::trim).find(|line| !line.is_empty())
                    }
                    _ => None,
                });
            let back_title = Some(match asked {
                Some(line) if line.chars().count() > 60 => {
                    format!("Taken back: {}...", line.chars().take(57).collect::<String>().trim_end())
                }
                Some(line) => format!("Taken back: {line}"),
                None => "Taken back turns".into(),
            });

            sessions.push(NormalizedSession {
                session: Session {
                    id: back_session_id.clone(),
                    agent_id: adapter.id.clone(),
                    installation_id: None,
                    native_id: Some(back_native_id),
                    provenance: provenance.clone(),
                    project_root: cwd,
                    title: back_title,
                    started_at,
                    ended_at,
                    model,
                    status: status.clone(),
                    completion: super::completion_from_native(&status, ended_at, "sessions.ended_at"),
                    turns: back_turns,
                    usage: Usage::default(),
                    parent_id: Some(session_id.clone()),
                    native_parent_id: Some(raw_id.clone()),
                },
                messages: back_messages,
            });
        }
    }

    Ok(sessions)
}

/// One row of the messages table, with the columns the display rules and the tool-call pairing
/// need when the database has them.
struct HermRow {
    id: i64,
    role: Option<String>,
    content: Option<String>,
    tool_name: Option<String>,
    tool_calls_raw: Option<String>,
    tool_call_id: Option<String>,
    ts: Option<f64>,
    active: Option<i64>,
    compacted: Option<i64>,
    message_uid: Option<String>,
    display_order: Option<i64>,
    tool_call_uids: Option<String>,
    tool_call_uid: Option<String>,
}

/// What a row says: who, the words and the tool calls.
fn said(row: &HermRow) -> (Option<&str>, Option<&str>, Option<&str>) {
    (row.role.as_deref(), row.content.as_deref(), row.tool_calls_raw.as_deref())
}

/// What two rows with one message_uid must share to be copies of one message. Hermes shortens old
/// tool results and tool calls under their uid, so for those the ids of the calls decide. Every
/// other row must say the same, up to the space around it, because Hermes strips some copies: a
/// summary carrier has other words and is a message of its own.
#[derive(PartialEq, Eq, Hash)]
enum UidKey {
    Result(String),
    Calls(Option<String>, Vec<String>),
    Said(Option<String>, Option<String>, Option<String>),
}

fn uid_key(row: &HermRow) -> UidKey {
    if row.role.as_deref() == Some("tool") {
        if let Some(call) = row.tool_call_id.as_ref().filter(|c| !c.is_empty()) {
            return UidKey::Result(call.clone());
        }
    }
    let words = |content: Option<String>| content.map(|c| c.trim().to_string());
    match display_key(row) {
        DisplayKey::StableTool { content, call_ids, .. } => UidKey::Calls(words(content), call_ids),
        DisplayKey::Full { role, content, tool_calls, .. } => {
            UidKey::Said(role, words(content), tool_calls)
        }
    }
}

/// The display dedupe key inputs, as upstream `_display_dedupe_key` computes them
/// (persistence/sqlite/conversation/_store/messages.py:1052-1069). Rows with equal inputs are
/// copies of one logical message, across segments and across uid backfills. The stored
/// display_identity is the hash of these inputs; we compare the inputs directly. For an
/// assistant row whose tool calls all carry an id, upstream uses the stable tool key
/// (identity.py:97-109): the call ids instead of the arguments a prune rewrites. We compare the
/// words of such a row too, because a summary can be written into it.
#[derive(PartialEq, Eq, Hash)]
enum DisplayKey {
    Full {
        role: Option<String>,
        content: Option<String>,
        ts_bits: Option<u64>,
        tool_call_id: Option<String>,
        tool_calls: Option<String>,
        tool_name: Option<String>,
    },
    StableTool {
        content: Option<String>,
        ts_bits: Option<u64>,
        tool_call_id: Option<String>,
        call_ids: Vec<String>,
        tool_name: Option<String>,
    },
}

fn display_key(row: &HermRow) -> DisplayKey {
    if row.role.as_deref() == Some("assistant") {
        if let Some(raw_tc) = &row.tool_calls_raw {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw_tc) {
                let ids: Vec<Option<String>> = arr
                    .iter()
                    .map(|tc| tc.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()))
                    .collect();
                if !ids.is_empty() && ids.iter().all(|id| id.is_some()) {
                    return DisplayKey::StableTool {
                        content: row.content.clone(),
                        ts_bits: row.ts.map(|t| t.to_bits()),
                        tool_call_id: row.tool_call_id.clone(),
                        call_ids: ids.into_iter().map(|id| id.unwrap()).collect(),
                        tool_name: row.tool_name.clone(),
                    };
                }
            }
        }
    }
    DisplayKey::Full {
        role: row.role.clone(),
        content: row.content.clone(),
        ts_bits: row.ts.map(|t| t.to_bits()),
        tool_call_id: row.tool_call_id.clone(),
        tool_calls: row.tool_calls_raw.clone(),
        tool_name: row.tool_name.clone(),
    }
}

/// Hermes' own display rules for one session, as _dedupe_display_generations applies them
/// (persistence/sqlite/conversation/_store/messages.py:1144-1216): rows come in id order; the
/// display set is the active or compacted rows (messages_sql.py:53), and a removed row
/// (active = 0, compacted = 0) never shows, it only hides its logical message when it is the
/// newest copy. Copies of one logical message share a message_uid and what uid_key compares, or the
/// display key when their ids do not say otherwise. A copy with other words (a summary, or a text
/// Hermes rewrote) is a message of its own here and stays beside the original, so no stored words
/// are lost. Copies show once, the live row first, then the
/// newest, at the place of the first row of that message_uid the display still has; when Hermes
/// shortened one of them, the full one shows. A removed row gives its place away only when the
/// copy names it in display_order. Several live rows of one message all show, as in Hermes. Only a
/// message whose newest copy is removed is really gone from the display; those turns are taken
/// back. Returns the rows of the conversation and of the taken back turns, each in display order, and
/// for every copy that does not show the id of the row that shows for it.
fn display_partition(rows: &[HermRow], has_compacted: bool) -> (Vec<&HermRow>, Vec<&HermRow>, Vec<(i64, i64)>) {
    let removed = |r: &HermRow| {
        r.active.unwrap_or(1) == 0 && (!has_compacted || r.compacted.unwrap_or(0) == 0)
    };
    let in_display = |r: &HermRow| {
        r.active.unwrap_or(1) == 1 || (has_compacted && r.compacted.unwrap_or(0) == 1)
    };

    // Union-find over the rows: first the copies that share a message_uid and what uid_key compares.
    let n = rows.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], x: usize) -> usize {
        if parent[x] != x {
            parent[x] = find(parent, parent[x]);
        }
        parent[x]
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let (ra, rb) = (find(parent, a), find(parent, b));
        if ra != rb {
            parent[ra] = rb;
        }
    }

    let mut by_uid: std::collections::HashMap<(String, UidKey), usize> =
        std::collections::HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if let Some(uid) = row.message_uid.as_deref().filter(|u| !u.is_empty()) {
            let key = (uid.to_string(), uid_key(row));
            match by_uid.get(&key) {
                Some(&j) => union(&mut parent, i, j),
                None => {
                    by_uid.insert(key, i);
                }
            }
        }
    }

    // An archived row whose display_order points forward names the row that stands for it. Hermes
    // writes that link for an exact copy from before the ids (uid_carry.py). The target takes the
    // place of the first row that points to it.
    let mut places: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    let by_id: std::collections::HashMap<i64, usize> =
        rows.iter().enumerate().map(|(i, row)| (row.id, i)).collect();
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| !live(r) && in_display(r)) {
        let Some(target) = row.display_order.filter(|&order| order > row.id) else { continue };
        if let Some(&j) = by_id.get(&target).filter(|&&j| said(&rows[j]) == said(row)) {
            union(&mut parent, i, j);
            places.entry(target).or_insert(row.id);
        }
    }

    // Then the display key, for copies written before Hermes gave rows an id, or given one each
    // afterwards. Two different ids are two messages, also with equal words at one time, unless the
    // older one is removed: that is the copy the newer row replaced.
    let uid = |i: usize| rows[i].message_uid.as_deref().filter(|u| !u.is_empty());
    // Per root: the id, whether every row is removed, and the last row.
    let mut about: Vec<(Option<&str>, bool, usize)> =
        (0..n).map(|i| (uid(i), removed(&rows[i]), i)).collect();
    for i in 0..n {
        let root = find(&mut parent, i);
        about[root] = (uid(i).or(about[root].0), about[root].1 && removed(&rows[i]), i.max(about[root].2));
    }
    let mut by_display: std::collections::HashMap<DisplayKey, usize> =
        std::collections::HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        // Without a time, two equal texts can just as well be said twice.
        if row.ts.is_none() {
            continue;
        }
        if let Some(j) = by_display.insert(display_key(row), i) {
            let (old, new) = (find(&mut parent, j), find(&mut parent, i));
            let (a, b) = (about[old], about[new]);
            if a.0.is_none() || b.0.is_none() || (a.1 && a.2 < i) {
                union(&mut parent, old, new);
                about[new] = (b.0.or(a.0), a.1 && b.1, a.2.max(b.2));
            }
        }
    }

    let mut groups: Vec<Vec<&HermRow>> = Vec::new();
    let mut index: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        let root = find(&mut parent, i);
        let next = groups.len();
        let gi = *index.entry(root).or_insert(next);
        if gi == next {
            groups.push(vec![row]);
        } else {
            groups[gi].push(row);
        }
    }

    // Hermes shortens old tool results and the arguments of old calls. It writes the short form over
    // the live row and puts the full one in an archived copy behind it, or carries the short form
    // into a copy. So when the copies differ, the longest has what was really said. Another live
    // row is shown for itself.
    fn fullest<'a>(group: &[&'a HermRow], shown: &'a HermRow) -> &'a HermRow {
        let copies = || group.iter().copied().filter(|r| !live(r) || r.id == shown.id);
        if copies().all(|r| said(r) == said(shown)) {
            return shown;
        }
        let size = |r: &HermRow| {
            r.content.as_ref().map_or(0, String::len) + r.tool_calls_raw.as_ref().map_or(0, String::len)
        };
        copies().min_by_key(|r| (std::cmp::Reverse(size(r)), r.id)).unwrap_or(shown)
    }
    fn live(row: &HermRow) -> bool {
        row.active.unwrap_or(1) == 1
    }
    // The place of one row the display has: where it was written, or the place of the archived row
    // that points to it, or that of the first removed row with the same display key when the copy
    // names that row. Any other removed row keeps no place, so what a compaction carries over
    // stays behind the summary.
    let mut removed_first: std::collections::HashMap<DisplayKey, i64> =
        std::collections::HashMap::new();
    let mut own_place: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    // How many live rows each id has, whatever they say, and the first place of the id.
    let mut live_rows: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut uid_places: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if removed(row) {
            removed_first.entry(display_key(row)).or_insert(row.id);
            continue;
        }
        let named = row.display_order.filter(|_| uid(i).is_some());
        let place = named
            .filter(|_| removed_first.get(&display_key(row)).copied() == named)
            .or(places.get(&row.id).copied())
            .unwrap_or(row.id);
        own_place.insert(row.id, place);
        if let Some(uid) = uid(i) {
            *live_rows.entry(uid).or_default() += usize::from(live(row));
            let first = uid_places.entry(uid).or_insert(place);
            *first = place.min(*first);
        }
    }
    // With the display position and the id of the first copy, which decides between equal positions.
    let mut conversation: Vec<((i64, i64), &HermRow)> = Vec::new();
    let mut taken_back: Vec<((i64, i64), &HermRow)> = Vec::new();
    let mut hidden: Vec<(i64, i64)> = Vec::new();
    for group in &groups {
        let before = (conversation.len(), taken_back.len());
        // The rows of a group come in id order, so the last is the newest copy.
        // Copies with other words under one id stand together, at the first place of the id.
        let position = group
            .iter()
            .filter_map(|r| {
                let place = *own_place.get(&r.id)?;
                let uid = r.message_uid.as_deref().filter(|u| live_rows.get(u).is_some_and(|&c| c < 2));
                Some(uid.and_then(|u| uid_places.get(u)).map_or(place, |&first| first.min(place)))
            })
            .min()
            .unwrap_or(group[0].id);
        let position = (position, group[0].id);
        if removed(group.last().unwrap()) {
            // Really gone from the display. Keep the generation the display last showed: in the
            // display set first, then the live row, then the newest.
            let pick = group
                .iter()
                .max_by_key(|r| (in_display(r), live(r), r.id))
                .unwrap();
            taken_back.push((position, fullest(group, pick)));
        } else {
            let shown = group
                .iter()
                .filter(|r| !removed(r))
                .max_by_key(|r| (live(r), r.id))
                .unwrap();
            // Hermes shows every live row. Several live rows of one message each keep the place
            // where they were written, and the first of them stands for the archived copies.
            let lives: Vec<_> = group.iter().copied().filter(|r| live(r)).collect();
            let several = lives.len() > 1
                || lives.first().and_then(|r| r.message_uid.as_deref())
                    .is_some_and(|uid| live_rows.get(uid).is_some_and(|&count| count > 1));
            if !several {
                conversation.push((position, fullest(group, shown)));
            } else {
                for (i, row) in lives.into_iter().enumerate() {
                    let row_position = (own_place[&row.id], row.id);
                    conversation.push((row_position, if i == 0 { fullest(group, row) } else { row }));
                }
            }
        }
        let shown: Vec<i64> =
            conversation[before.0..].iter().chain(&taken_back[before.1..]).map(|(_, row)| row.id).collect();
        hidden.extend(group.iter().filter(|r| !shown.contains(&r.id)).map(|r| (r.id, shown[0])));
    }
    conversation.sort_by_key(|(position, _)| *position);
    taken_back.sort_by_key(|(position, _)| *position);
    (
        conversation.into_iter().map(|(_, r)| r).collect(),
        taken_back.into_iter().map(|(_, r)| r).collect(),
        hidden,
    )
}

/// The message one row becomes. A tool answer is its own message with the id of the call, shown
/// next to the call, not as loose text. When the row carries Hermes' per-occurrence
/// tool_call_uid, that is the correlation id: provider tool-call ids repeat (Hermes mints
/// deterministic ids for identical calls and models reuse ids), so the provider id alone cannot
/// pair each call with its result (session_rules/turns.py:1062-1067).
fn build_message(
    row: &HermRow,
    session_id: &str,
    provenance: &SourceProvenance,
    seq: u32,
) -> Message {
    let role = row.role.clone().unwrap_or_else(|| "user".to_string());
    let at = row.ts.and_then(real_to_ms);
    let mut blocks = Vec::new();

    let is_tool_result = role == "tool"
        && row.tool_call_id.as_deref().is_some_and(|c| !c.is_empty());

    if is_tool_result {
        let call_id = row
            .tool_call_uid
            .as_deref()
            .filter(|c| !c.is_empty())
            .or(row.tool_call_id.as_deref().filter(|c| !c.is_empty()))
            .unwrap_or_default()
            .to_string();
        let output = row.content.clone().map(Value::String).unwrap_or(Value::Null);
        blocks.push(ContentBlock::ToolResult {
            call_id,
            output,
            is_error: None,
        });
    } else if let Some(content) = &row.content {
        if !content.is_empty() {
            blocks.push(ContentBlock::Text {
                text: content.clone(),
            });
        }
    }

    if let Some(raw_tc) = &row.tool_calls_raw {
        if let Ok(parsed) = serde_json::from_str::<Value>(raw_tc) {
            let tc_list = match parsed {
                Value::Array(arr) => arr,
                Value::Object(_) => vec![parsed],
                _ => Vec::new(),
            };

            // Hermes' per-occurrence uids for this row's calls: {provider id: uid} or
            // {provider id: [uids]}, a list read positionally, one uid per occurrence of the
            // provider id, like ordered_tool_call_uids (session_rules/turns.py:1179-1190).
            let uid_map = row
                .tool_call_uids
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.as_object().cloned());
            let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

            for tc in tc_list {
                // The released writer stores the OpenAI shape
                // {"id","type":"function","function":{"name","arguments"}}
                // where arguments is a JSON text (chat_completion_helpers_tool_calls.py:87-99,
                // persistence/sqlite/conversation/_store/messages.py:212). Older rows use the
                // flat shape with name and args or input at the top level.
                let function = tc.get("function");
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .or_else(|| tc.get("name").and_then(|v| v.as_str()))
                    .or(row.tool_name.as_deref())
                    .unwrap_or("unknown")
                    .to_string();

                // Arguments that are not valid JSON stay as the text they are, not null.
                let input_val = function
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .map(|s| {
                        serde_json::from_str::<Value>(s)
                            .unwrap_or_else(|_| Value::String(s.to_string()))
                    })
                    .or_else(|| tc.get("args").cloned())
                    .or_else(|| tc.get("input").cloned())
                    .unwrap_or(Value::Null);

                let mut files = Vec::new();
                extract_files_from_value(&input_val, &mut files);

                let native_id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let occurrence_uid = native_id.as_deref().and_then(|provider_id| {
                    match uid_map.as_ref().and_then(|m| m.get(provider_id)) {
                        Some(Value::String(uid)) if !uid.is_empty() => Some(uid.clone()),
                        Some(Value::Array(list)) => {
                            let nth = seen.entry(provider_id.to_string()).or_insert(0);
                            let occurrence = *nth;
                            *nth += 1;
                            list.get(occurrence)
                                .and_then(|v| v.as_str())
                                .filter(|u| !u.is_empty())
                                .map(|u| u.to_string())
                        }
                        _ => None,
                    }
                });
                let call_id = occurrence_uid.or_else(|| native_id.clone()).unwrap_or_else(|| {
                    armillary_model::stable_id("tool", &[&format!("{}_{}", row.id, blocks.len())])
                });

                blocks.push(ContentBlock::ToolCall {
                    call_id,
                    native_id,
                    name,
                    input: input_val,
                    files,
                });
            }
        }
    }

    if blocks.is_empty() {
        blocks.push(ContentBlock::Text {
            text: String::new(),
        });
    }

    let native_msg_id = row.id.to_string();
    let m_id = normalized_message_id(
        session_id,
        Some(&native_msg_id),
        &provenance.key(),
        provenance.generation,
        seq,
    );

    Message {
        id: m_id,
        session_id: session_id.to_string(),
        native_id: Some(native_msg_id),
        seq,
        role,
        at,
        blocks,
    }
}

fn real_to_ms(seconds: f64) -> Option<i64> {
    if seconds <= 0.0 {
        None
    } else if seconds < 100_000_000_000.0 {
        Some((seconds * 1000.0).round() as i64)
    } else {
        Some(seconds.round() as i64)
    }
}
