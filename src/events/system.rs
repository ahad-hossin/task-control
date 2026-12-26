//! Startup items, services, drivers and the hosts file. E3.
//!
//! Stub: nothing is detected.

use std::sync::Arc;

use super::watch::Sources;
use crate::recorder::Shared;

/// One for each of the places that are watched.
pub fn sources(_shared: &Arc<Shared>) -> Sources {
    Sources::new()
}
