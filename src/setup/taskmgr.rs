//! Stand-in for Windows Task Manager. S3 fills this in; until then nothing is redirected.

use std::sync::Arc;

use crate::recorder::Shared;

/// The running copy is ready.
pub fn started(_shared: &Arc<Shared>) {}

/// Before every orderly end.
pub fn ended() {}
