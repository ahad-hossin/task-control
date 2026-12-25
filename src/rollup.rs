//! Pure aggregation and reconstruction. T2.

use std::collections::HashMap;

use crate::model::{Entry, Row};

/// Complete entry list per row. `carry` is true for S1 input.
pub fn reconstruct(_rows: &[Row], _carry: bool) -> Vec<Vec<Entry>> {
    todo!()
}

pub fn rollup(_rows: &[Row], _bucket_t: i64, _carry: bool) -> Row {
    todo!()
}

/// Entries to write for this second. `last` maps app ID to its last emitted entry and is updated.
pub fn sparse(_last: &mut HashMap<u32, Entry>, _cur: &[Entry], _full: bool) -> Vec<Entry> {
    todo!()
}
