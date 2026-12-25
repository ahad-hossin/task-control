//! Colors for light and dark, and accents. T11.

/// 0xAARRGGBB.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Color(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Light,
    Dark,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Accent {
    Teal,
    Purple,
    Blue,
    Green,
    Orange,
    Pink,
}

/// Resolved colors. T11 adds one field per color in `docs/ui-notes.md`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Theme {
    pub dark: bool,
    pub accent: Color,
    pub on_accent: Color,
}

pub fn resolve(_mode: Mode, _accent: Accent) -> Theme {
    todo!()
}

/// Reads `AppsUseLightTheme`.
pub fn system_is_dark() -> bool {
    todo!()
}
