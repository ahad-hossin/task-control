//! Task Control: recorder and monitor. Module list only; see the phase 1 plan for what each file owns.

// First: its macros are for all that follow.
#[macro_use]
pub mod lang;

pub mod ai;
pub mod alerts;
pub mod app;
pub mod apps;
pub mod block;
pub mod control;
pub mod db;
pub mod dump;
pub mod etw;
pub mod events;
pub mod facts;
pub mod frames;
pub mod freeze;
pub mod hitch;
pub mod launch;
pub mod links;
mod measure;
pub mod model;
mod open;
pub mod pack;
pub mod place;
pub mod recorder;
pub mod reg;
pub mod rollup;
pub mod sample;
pub mod sensors;
pub mod setup;
pub mod single;
pub mod steady;
pub mod stutter;
pub mod system;
pub mod totals;
pub mod ui;
pub mod uninstall;
pub mod update;

// `#[implement]` writes paths that start with `::windows_core`, a crate that is no dependency of
// this one. They lead here instead. Only `ui::uia` needs it: the macro of the `windows` crate that
// does without cannot make objects that stay on their thread.
extern crate self as windows_core;
#[doc(hidden)]
pub use windows::core::*;
