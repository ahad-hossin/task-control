//! What the app has used since the history began. A card of the details panel.

use super::{Part, Seen};
use crate::recorder::Reply;
use crate::ui::gfx::Rect;
use crate::ui::screens::Cmd;

#[derive(Default)]
pub(super) struct Card;

impl super::Card for Card {
    fn tick(&mut self, _d: &Seen) -> bool {
        false
    }

    fn parts(&self, _d: &Seen) -> Vec<Part> {
        Vec::new()
    }

    fn action(&mut self, _a: u32, _at: Rect, _d: &Seen, _out: &mut Vec<Cmd>) -> bool {
        false
    }

    fn reply(&mut self, _id: u64, _r: &Reply) -> bool {
        false
    }
}
