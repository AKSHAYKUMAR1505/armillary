//! Every record of a Qwen Code chat names the one before it. A rewind goes on from an earlier record, and what
//! came after that one stays in the file (rewindRecording in packages/core/src/services/chatRecordingService.ts).
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Which records are not on the way from the last one back to the first. This is how Qwen Code itself finds the
/// conversation when it loads a chat (prepareTranscriptRecords in packages/core/src/utils/transcript-records.ts).
pub(crate) fn taken_back(rows: &[Value]) -> Vec<bool> {
    let mut first = HashMap::new();
    for (i, row) in rows.iter().enumerate().filter(|(_, row)| in_conversation(row)) {
        if let Some(id) = row["uuid"].as_str() {
            first.entry(id).or_insert(i);
        }
    }
    let parent = |id: &str| first.get(id).and_then(|i| rows[*i]["parentUuid"].as_str());
    let mut now = HashSet::new();
    let mut next = rows.iter().rfind(|row| in_conversation(row)).and_then(|row| row["uuid"].as_str());
    let mut whole = next.is_some();
    while let Some(id) = next {
        let known = first.get(id).is_some_and(|i| rows[*i].get("parentUuid").is_some());
        if !known || !now.insert(id) {
            // A record is missing or names none before it, or they go round. What was before is not known to
            // be taken back.
            whole = false;
            break;
        }
        next = parent(id);
    }
    // Whether each other record hangs from the conversation. Every one is visited once.
    let mut from_it = HashMap::new();
    let mut hangs = |id| {
        let mut way: Vec<&str> = vec![];
        let mut at = Some(id);
        let found = loop {
            match at {
                Some(id) if now.contains(id) => break true,
                Some(id) => {
                    if let Some(known) = from_it.get(id) {
                        break *known;
                    }
                    from_it.insert(id, false);
                    way.push(id);
                    at = parent(id);
                }
                None => break false,
            }
        };
        way.into_iter().for_each(|id| {
            from_it.insert(id, found);
        });
        found
    };
    rows.iter()
        .map(|row| {
            row["uuid"].as_str().is_some_and(|id| {
                let elsewhere = first.contains_key(id) && !now.contains(id) && row["isSidechain"] != true;
                elsewhere && (whole || hangs(id))
            })
        })
        .collect()
}

/// isTranscriptConversationRecord: notes that Qwen Code hangs beside the conversation do not lead it on.
fn in_conversation(row: &Value) -> bool {
    row["type"] != "system"
        || !matches!(
            row["subtype"].as_str(),
            Some(
                "session_artifact_event" | "session_artifact_snapshot" | "session_sources_snapshot"
                    | "generated_ui_state" | "managed_session_header_v1" | "managed_session_event_v1"
                    | "managed_session_commit_v1" | "managed_session_snapshot_base_v1"
            )
        )
}
