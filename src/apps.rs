//! Path to app: ID, name, publisher, type, icon pixels. T8.

use std::collections::HashSet;

use crate::db::AppRow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppKind {
    App,
    Background,
    Windows,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct AppMeta {
    pub path: String,
    pub name: String,
    pub publisher: String,
}

/// App IDs by path, compared without case. Lives behind a mutex in `recorder::Shared`.
#[derive(Default)]
pub struct Registry {}

impl Registry {
    /// Fills the registry from `Db::load_apps` at start.
    pub fn load(&mut self, _apps: Vec<AppRow>) {
        todo!()
    }

    /// Existing ID for the path, or the next free one.
    pub fn intern(&mut self, _path: &str) -> u32 {
        todo!()
    }

    /// IDs and paths created by `intern` since the last call. The sampler sends each as `WriterMsg::NewApp`.
    pub fn take_new(&mut self) -> Vec<(u32, String)> {
        todo!()
    }

    pub fn meta(&self, _id: u32) -> Option<&AppMeta> {
        todo!()
    }

    /// Stores the name and publisher the writer thread resolved.
    pub fn set_info(&mut self, _id: u32, _name: &str, _publisher: &str) {
        todo!()
    }

    /// Every ID and path, for re-inserting after a database recovery.
    pub fn all(&self) -> Vec<(u32, String)> {
        todo!()
    }
}

/// Name, publisher, file size and modified time (Unix seconds) from the file's version information.
pub fn resolve_info(_path: &str) -> (String, String, u64, i64) {
    todo!()
}

/// Premultiplied BGRA pixels, `px * px * 4` bytes.
pub fn icon_bgra(_path: &str, _px: u32) -> Option<Vec<u8>> {
    todo!()
}

/// Process IDs that own a visible, unowned, titled top-level window.
pub fn windows_pids() -> HashSet<u32> {
    todo!()
}

pub fn kind(_path: &str, _has_window: bool) -> AppKind {
    todo!()
}
