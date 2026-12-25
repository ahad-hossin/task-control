//! Packed list byte format (plan section 2). T1.

use crate::model::Entry;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackError {
    /// Unknown format version byte.
    Version(u8),
    Truncated,
}

pub fn encode(_entries: &[Entry], _full: bool) -> Vec<u8> {
    todo!()
}

/// Returns the full-list flag and the entries.
pub fn decode(_bytes: &[u8]) -> Result<(bool, Vec<Entry>), PackError> {
    todo!()
}

/// Appends `v` as unsigned LEB128.
pub fn put_varint(_out: &mut Vec<u8>, _v: u64) {
    todo!()
}

/// Reads one unsigned LEB128 value at `*pos` and advances `*pos` past it.
pub fn get_varint(_bytes: &[u8], _pos: &mut usize) -> Result<u64, PackError> {
    todo!()
}
