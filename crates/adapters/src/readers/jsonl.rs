use crate::boundary::{ReadBoundary, MAX_SOURCE_RECORDS};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
};
use thiserror::Error;
#[derive(Debug, Error)]
pub enum ReaderError {
    #[error("Credential file access blocked: {0}")]
    CredentialBlocked(String),
    #[error("Source boundary rejected: {0}")]
    Boundary(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Parse error: {0}")]
    Parse(String),
    /// A line of a JSONL file that is not a record.
    #[error("Parse error: {0}")]
    DamagedLine(String),
    #[error("Resource limit: {0}")]
    Limit(String),
    #[error("Retry source read: {0}")]
    Changed(String),
}
pub fn read_jsonl(boundary: &ReadBoundary, path: &Path) -> Result<Vec<Value>, ReaderError> {
    let bytes = boundary.read(path)?;
    parse_jsonl(&bytes.bytes[..])
}
/// A failed line read or malformed record invalidates the whole snapshot. The one exception is a last
/// line that stops in the middle of a record: the agent was killed while it wrote it, or is still
/// writing it. The records before it are kept, and the line is read again once the file has grown.
pub fn parse_jsonl(reader: impl Read) -> Result<Vec<Value>, ReaderError> {
    let mut records = vec![];
    let mut reader = BufReader::new(reader);
    let mut bytes = vec![];
    for line_number in 0.. {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if !records.is_empty() && is_cut_off(&bytes) {
            break;
        }
        let line = if line_number == 0 { super::without_utf8_bom(&bytes) } else { &bytes };
        let line = std::str::from_utf8(line)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if records.len() >= MAX_SOURCE_RECORDS {
            return Err(ReaderError::Limit("too many JSONL records".into()));
        }
        records.push(
            serde_json::from_str(trimmed)
                .map_err(|e| ReaderError::DamagedLine(format!("line {}: {e}", line_number + 1)))?,
        );
    }
    Ok(records)
}
/// A line without its line break that ends before its JSON value does. It may end inside a letter, but
/// bytes that can never be UTF-8 are damage and not a cut.
fn is_cut_off(line: &[u8]) -> bool {
    line.last() != Some(&b'\n')
        && !line.trim_ascii().is_empty()
        && std::str::from_utf8(line).err().is_none_or(|e| e.error_len().is_none())
        && serde_json::from_slice::<Value>(line).is_err_and(|e| e.is_eof())
}
