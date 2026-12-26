//! Crashes, hangs, start, shutdown and sleep, from the Windows logs. E5.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use super::watch::Sources;
use crate::recorder::Shared;

/// The Application and the System log.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    Sources::new()
}
