//! Use of camera, microphone and location. E2.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use super::watch::Sources;
use crate::recorder::Shared;

/// The keys where Windows notes the use.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    Sources::new()
}
