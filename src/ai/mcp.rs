//! `--mcp`: translates between MCP on stdin and stdout and our pipe. T6.

use crate::ai::pipe::Absent;
use crate::ai::wire::{Ask, Status};

/// Of the running program, or why there is none.
pub type Answer = Result<(Status, String), Absent>;

pub fn run() -> i32 {
    todo!("T6")
}

/// The answer line to one line of input, if it gets one.
pub fn handle(_line: &str, _ask: &dyn Fn(Ask) -> Answer) -> Option<String> {
    todo!("T6")
}
