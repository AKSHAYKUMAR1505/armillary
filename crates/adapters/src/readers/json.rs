use crate::{boundary::ReadBoundary, readers::jsonl::ReaderError};
use serde_json::Value;
use std::path::Path;
pub fn read_json(boundary: &ReadBoundary, path: &Path) -> Result<Value, ReaderError> {
    let bytes = boundary.read(path)?;
    parse_json(&bytes.bytes).map_err(|e| ReaderError::Parse(e.to_string()))
}

pub(crate) fn parse_json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(super::without_utf8_bom(bytes))
}
