//! What an app left behind: noted before it goes, searched for afterwards.

use super::guard::World;
use super::{App, Find, Notes};

/// What is known of an app while it is still there.
#[derive(Clone, Default, Debug)]
pub struct Traces {}

/// To be called before the uninstaller runs.
pub fn note(app: &App, world: &World) -> Traces {
    todo!("{app:?} {world:?}")
}

/// What is left of it. Everything passed `World::may_offer` or `World::may_offer_key`.
pub fn search(traces: &Traces, world: &World) -> (Vec<Find>, Notes) {
    todo!("{traces:?} {world:?}")
}
