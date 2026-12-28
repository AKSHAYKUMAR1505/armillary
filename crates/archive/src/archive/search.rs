//! The search. Finding and scoring hits is fast in the index alone, reading their rows is not: the rows are spread
//! over the whole archive. So only the hits of the page that is asked for are read.
use super::{Archive, SearchFilter, SearchResult, HIT_END, HIT_START};
use crate::{HitKind, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

/// Up to this many hits are ranked, best first. Above it that alone would take a noticeable time, and words that are
/// nearly everywhere have next to no rank, so the newest sessions come first.
const RANKED: u32 = 200_000;

/// The score of a hit needs the length of its text. All lengths are 25 MB for 1.4 million texts, spread over the whole
/// file, and the next letter needs the same ones. The usual 2 MB would read them again each time. Only what is read
/// takes memory, so a small archive stays small. The end of an import sets the usual size again.
const SEARCHING: &str = "PRAGMA cache_size=-65536";

/// The columns of a hit in the order that `hit` reads them.
const HIT: &str = "session_id,message_id,seq,block_index,kind,at";
const FILTER: &str = "(?2 IS NULL OR agent_id=?2) AND (?3 IS NULL OR project_root=?3) AND (?4 IS NULL OR at>=?4) AND (?5 IS NULL OR at<=?5)";

#[derive(Debug, Clone, Default)]
pub struct SearchHits {
    pub hits: Vec<SearchResult>,
    /// The hits are too many to rank: the newest session is first, and in a session the last hit. Their score is 0.
    pub newest_first: bool,
}

/// What the page shows of the session of a hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHead {
    pub agent_id: String,
    pub project_root: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<i64>,
}

impl Archive {
    pub fn search(&self, query: &str, f: &SearchFilter) -> Result<Vec<SearchResult>> {
        Ok(self.search_hits(query, f)?.hits)
    }

    pub fn search_hits(&self, query: &str, f: &SearchFilter) -> Result<SearchHits> {
        self.search_ranking(query, f, RANKED)
    }

    /// `search_hits` with another number of hits to rank, for tests.
    #[doc(hidden)]
    pub fn search_ranking(&self, query: &str, f: &SearchFilter, ranked: u32) -> Result<SearchHits> {
        let terms = query
            .split_whitespace()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");
        if terms.is_empty() {
            return Ok(SearchHits::default());
        }
        // 201 so a caller paging with limit 200 can ask for one extra row to learn has_more.
        let limit = f.limit.unwrap_or(20).clamp(1, 201) as usize;
        let offset = f.offset.unwrap_or(0) as usize;
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(SEARCHING)?;
        // Several statements, one state of the archive: another connection may be writing.
        let tx = conn.unchecked_transaction()?;
        let found: u32 = tx.query_row(
            "SELECT count(*) FROM (SELECT 1 FROM search_index WHERE search_index MATCH ?1 LIMIT ?2)",
            params![terms, i64::from(ranked) + 1],
            |r| r.get(0),
        )?;
        let newest_first = found > ranked;
        let mut hits = match found {
            0 => vec![],
            _ if newest_first => newest(&tx, &terms, f, offset + limit)?,
            _ => best(&tx, &terms, f, offset + limit)?,
        };
        hits.drain(..offset.min(hits.len()));
        Ok(SearchHits { hits, newest_first })
    }

    /// Reads the lengths of all texts, which the first ranking after a start would wait for: about a second for a
    /// million messages. In small steps, so that a search that comes meanwhile does not wait for the rest.
    pub fn read_lengths(&self) -> Result<()> {
        const STEP: i64 = 20_000;
        let last: Option<i64> =
            self.conn.lock().unwrap().query_row("SELECT max(id) FROM search_index_docsize", [], |r| r.get(0))?;
        for first in (0..=last.unwrap_or(0)).step_by(STEP as usize) {
            self.conn.lock().unwrap().query_row(
                "SELECT sum(length(sz)) FROM search_index_docsize WHERE id BETWEEN ?1 AND ?2",
                params![first, first + STEP - 1],
                |_| Ok(()),
            )?;
            // Without a pause this thread could take the lock again before the one that waits for it.
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(())
    }

    /// The columns of the sessions, without their records: these hold the usage of every message.
    pub fn session_heads<S: AsRef<str>>(&self, ids: &[S]) -> Result<HashMap<String, SessionHead>> {
        let conn = self.conn.lock().unwrap();
        let mut one = conn.prepare("SELECT agent_id,project_root,title,started_at FROM sessions WHERE id=?1")?;
        let mut out = HashMap::with_capacity(ids.len());
        for id in ids {
            let id = id.as_ref();
            let head = one.query_row([id], |r| {
                Ok(SessionHead { agent_id: r.get(0)?, project_root: r.get(1)?, title: r.get(2)?, started_at: r.get(3)? })
            });
            if let Some(head) = head.optional()? {
                out.insert(id.to_string(), head);
            }
        }
        Ok(out)
    }
}

/// The first and last row that a session has in the index. Other sessions can have rows between them.
struct Rows {
    session: String,
    first: i64,
    last: i64,
}

/// Goes through the sessions that can have a hit under the filter, newest first, until `each` has enough. A session
/// with messages on both sides of a date is among them, so the date of each hit is checked too.
fn sessions(conn: &Connection, f: &SearchFilter, mut each: impl FnMut(Rows) -> Result<bool>) -> Result<()> {
    let mut s = conn.prepare(
        "SELECT id,(SELECT min(rowid) FROM search_rows WHERE session_id=s.id) AS first,
                (SELECT max(rowid) FROM search_rows WHERE session_id=s.id) FROM sessions s
         WHERE (?1 IS NULL OR agent_id=?1) AND (?2 IS NULL OR project_root=?2) AND first IS NOT NULL
           AND (?3 IS NULL OR (SELECT at FROM messages WHERE session_id=s.id ORDER BY at DESC LIMIT 1)>=?3)
           AND (?4 IS NULL OR (SELECT at FROM messages WHERE session_id=s.id AND at IS NOT NULL ORDER BY at LIMIT 1)<=?4)
         ORDER BY started_at DESC,id",
    )?;
    let mut rows = s.query(params![f.agent, f.project, f.from, f.to])?;
    while let Some(r) = rows.next()? {
        if each(Rows { session: r.get(0)?, first: r.get(1)?, last: r.get(2)? })? {
            break;
        }
    }
    Ok(())
}

fn hit(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<SearchResult> {
    Ok(SearchResult {
        session_id: r.get(0)?,
        message_id: r.get(1)?,
        seq: r.get(2)?,
        block_index: r.get(3)?,
        kind: if r.get::<_, String>(4)? == "tool" { HitKind::Tool } else { HitKind::Message },
        at: r.get(5)?,
        snippet: r.get(6)?,
        score,
    })
}

fn snippet() -> String {
    format!("snippet(search_index,0,'{HIT_START}','{HIT_END}',' ... ',12)")
}

/// The first `wanted` hits by rank, then by session, message and block.
fn best(conn: &Connection, terms: &str, f: &SearchFilter, wanted: usize) -> Result<Vec<SearchResult>> {
    let filtered = f.agent.is_some() || f.project.is_some() || f.from.is_some() || f.to.is_some();
    // Where a hit can be at all, so that few rows are read for the filter.
    let mut areas = Vec::new();
    if filtered {
        sessions(conn, f, |rows| {
            areas.push(rows);
            Ok(false)
        })?;
    }
    areas.sort_unstable_by_key(|rows| rows.first);
    let mut scored: Vec<(f64, i64)> = Vec::new();
    {
        let mut s = conn.prepare(
            "SELECT rowid,bm25(search_index) FROM search_index WHERE search_index MATCH ?1 ORDER BY rowid",
        )?;
        let mut rows = s.query([terms])?;
        let (mut next, mut end) = (0, 0);
        while let Some(r) = rows.next()? {
            let row: i64 = r.get(0)?;
            while next < areas.len() && areas[next].first <= row {
                end = end.max(areas[next].last);
                next += 1;
            }
            if !filtered || row <= end {
                scored.push((r.get(1)?, row));
            }
        }
    }
    scored.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut session_of = conn.prepare("SELECT session_id FROM search_rows WHERE rowid=?1")?;
    let mut passes = conn.prepare(&format!("SELECT 1 FROM search_index WHERE rowid=?1 AND {FILTER}"))?;
    let mut read = conn.prepare(&format!(
        "SELECT {HIT},{} FROM search_index WHERE search_index MATCH ?1 AND rowid=?2",
        snippet()
    ))?;
    let mut hits = Vec::new();
    for equal in scored.chunk_by(|a, b| a.0 == b.0) {
        let score = -equal[0].0;
        let mut equal: Vec<(String, i64)> = equal
            .iter()
            .map(|(_, row)| {
                // The rows of one session are in the order of its messages and blocks, so only the session is missing.
                let session = if equal.len() > 1 { session_of.query_row([row], |r| r.get(0))? } else { String::new() };
                Ok((session, *row))
            })
            .collect::<rusqlite::Result<_>>()?;
        equal.sort_unstable();
        for (_, row) in equal {
            if hits.len() == wanted {
                return Ok(hits);
            }
            if !filtered || passes.exists(params![row, f.agent, f.project, f.from, f.to])? {
                hits.push(read.query_row(params![terms, row], |r| hit(r, score))?);
            }
        }
    }
    Ok(hits)
}

/// The first `wanted` hits, the newest session first and in it the last hit first.
fn newest(conn: &Connection, terms: &str, f: &SearchFilter, wanted: usize) -> Result<Vec<SearchResult>> {
    let mut read = conn.prepare(&format!(
        "SELECT {HIT},{} FROM search_index
         WHERE search_index MATCH ?1 AND rowid BETWEEN ?6 AND ?7 AND session_id=?8 AND {FILTER}
         ORDER BY rowid DESC LIMIT ?9",
        snippet()
    ))?;
    let mut hits: Vec<SearchResult> = Vec::new();
    sessions(conn, f, |rows| {
        let left = (wanted - hits.len()) as i64;
        let more = read.query_map(
            params![terms, f.agent, f.project, f.from, f.to, rows.first, rows.last, rows.session, left],
            |r| hit(r, 0.0),
        )?;
        for one in more {
            hits.push(one?);
        }
        Ok(hits.len() == wanted)
    })?;
    Ok(hits)
}
