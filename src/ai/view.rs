//! What the AI can read, as JSON. All of `Shared` it can reach is in here. T4.

use std::sync::Arc;

use crate::ai::wire::Status;
use crate::ai::{FlagState, NewFlag};
use crate::events::Group;
use crate::recorder::Shared;

pub struct View {
    #[allow(dead_code)] // T4 reads it
    shared: Arc<Shared>,
}

impl View {
    pub fn new(shared: Arc<Shared>) -> View {
        View { shared }
    }

    pub fn overview(&self) -> String {
        todo!("T4")
    }

    pub fn apps(
        &self,
        _search: &str,
        _running: bool,
        _unsigned: bool,
        _new_days: u16,
        _after: u64,
        _limit: u8,
    ) -> String {
        todo!("T4")
    }

    pub fn app(&self, _id: u32, _days: u8) -> String {
        todo!("T4")
    }

    pub fn startup(&self, _after: u64) -> String {
        todo!("T4")
    }

    pub fn services(&self, _drivers: bool, _running: bool, _search: &str, _after: u64) -> String {
        todo!("T4")
    }

    pub fn events(
        &self,
        _group: Option<Group>,
        _app: Option<u32>,
        _from: i64,
        _to: i64,
        _after: u64,
    ) -> String {
        todo!("T4")
    }

    pub fn connections(&self, _app: Option<u32>, _after: u64) -> String {
        todo!("T4")
    }

    /// The flags of this client only.
    pub fn flags(&self, _client: i64, _state: Option<FlagState>, _after: u64) -> String {
        todo!("T4")
    }

    /// The only function that writes.
    pub fn flag(&self, _client: i64, _flag: &NewFlag) -> (Status, String) {
        todo!("T4")
    }
}
