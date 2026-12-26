//! Browser extensions. E4.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use super::watch::Sources;
use crate::recorder::Shared;

/// The extension folders of every browser profile.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    Sources::new()
}
