pub(crate) mod codex;
pub(crate) mod gemini;
pub mod json;
pub mod jsonl;
pub mod markdown;
pub(crate) mod qwen;
pub mod sqlite;

/// Strip one UTF-8 signature for parsing only. Checkpoints still cover the original bytes.
pub fn without_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}
