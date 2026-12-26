//! Keyboard shortcuts as text and as keys. S10. Stub: no shortcut can be read or chosen.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    /// `MOD_*` of `RegisterHotKey`.
    pub mods: u32,
    pub vk: u16,
}

/// Reads what `save` has written.
pub fn load(_s: &str) -> Option<Chord> {
    None
}

/// Text for the settings.
pub fn save(_c: Chord) -> String {
    String::new()
}

/// Text for the user, such as `Ctrl+Win+Space`.
pub fn show(_c: Chord) -> String {
    String::new()
}

/// The reason when a shortcut cannot be used.
pub fn allowed(_c: Chord) -> Result<(), &'static str> {
    Err("Shortcuts cannot be changed yet")
}
