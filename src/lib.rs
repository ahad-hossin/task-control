//! Task Control: recorder and monitor. Module list only; see the phase 1 plan for what each file owns.
// Stubs are unused until their task lands. T21 removes this.
#![allow(dead_code)]

pub mod app;
pub mod apps;
pub mod db;
pub mod etw;
pub mod model;
pub mod pack;
pub mod recorder;
pub mod rollup;
pub mod sample;
pub mod single;
pub mod ui;

// `#[implement]` writes paths that start with `::windows_core`, a crate that is no dependency of
// this one. They lead here instead. Only `ui::uia` needs it: the macro of the `windows` crate that
// does without cannot make objects that stay on their thread.
extern crate self as windows_core;
#[doc(hidden)]
pub use windows::core::*;
