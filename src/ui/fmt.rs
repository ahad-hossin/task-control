//! Number and time text. T11.

/// 0.01% units to text: 1234 gives `12.3%`.
pub fn pct(_v: u64) -> String {
    todo!()
}

pub fn bytes(_v: u64) -> String {
    todo!()
}

/// Bytes per second.
pub fn rate(_v: u64) -> String {
    todo!()
}

/// Axis label for Unix time `t` in local time; `span` is the visible range in seconds.
pub fn axis_time(_t: i64, _span: i64) -> String {
    todo!()
}

/// `YYYY-MM-DD HH:MM` in local time to Unix seconds.
pub fn parse_local(_s: &str) -> Option<i64> {
    todo!()
}
