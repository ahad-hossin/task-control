//! Keyboard shortcuts as text and as keys.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyNameTextW, MapVirtualKeyW, MAPVK_VK_TO_VSC, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};

use crate::lang;

const MODS: [(u32, &str); 4] = [
    (MOD_CONTROL.0, n!("Ctrl")),
    (MOD_ALT.0, n!("Alt")),
    (MOD_SHIFT.0, n!("Shift")),
    (MOD_WIN.0, n!("Win")),
];
const ALL: u32 = MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    /// `MOD_*` of `RegisterHotKey`.
    pub mods: u32,
    pub vk: u16,
}

/// Reads what `save` has written.
pub fn load(s: &str) -> Option<Chord> {
    let (mods, vk) = s.split_once(':')?;
    let (mods, vk) = (mods.parse().ok()?, vk.parse().ok()?);
    let known = mods & !ALL == 0 && (1..=254).contains(&vk);
    known.then_some(Chord { mods, vk })
}

/// Text for the settings.
pub fn save(c: Chord) -> String {
    format!("{}:{}", c.mods, c.vk)
}

/// Text for the user, such as `Ctrl+Win+Space`.
pub fn show(c: Chord) -> String {
    let mut text: String = MODS
        .iter()
        .filter(|m| c.mods & m.0 != 0)
        .map(|m| format!("{}+", lang::get(m.1)))
        .collect();
    text.push_str(&key_name(c.vk));
    text
}

fn key_name(vk: u16) -> String {
    const NAMED: [(u16, &str); 15] = [
        (0x08, n!("Backspace")),
        (0x09, n!("Tab")),
        (0x0D, n!("Enter")),
        (0x13, n!("Pause")),
        (0x20, n!("Space")),
        (0x21, n!("Page Up")),
        (0x22, n!("Page Down")),
        (0x23, n!("End")),
        (0x24, n!("Home")),
        (0x25, n!("Left")),
        (0x26, n!("Up")),
        (0x27, n!("Right")),
        (0x28, n!("Down")),
        (0x2D, n!("Insert")),
        (0x2E, n!("Delete")),
    ];
    if let Some(n) = NAMED.iter().find(|n| n.0 == vk) {
        return lang::get(n.1).into();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).into(),
        0x60..=0x69 => tf!("Num {digit}", digit = vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => {
            // Punctuation keys are named by the keyboard layout in use.
            let mut name = [0u16; 32];
            // SAFETY: plain calls; the buffer says its own length.
            let len = unsafe {
                let scan = MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC);
                GetKeyNameTextW((scan << 16) as i32, &mut name)
            };
            match len {
                1.. => String::from_utf16_lossy(&name[..len as usize]),
                _ => tf!("Key {number}", number = vk),
            }
        }
    }
}

/// The reason when a shortcut cannot be used.
pub fn allowed(c: Chord) -> Result<(), &'static str> {
    const F1: u16 = 0x70;
    const F4: u16 = 0x73;
    const F11: u16 = 0x7A;
    const F12: u16 = 0x7B;
    let held = (c.mods & ALL).count_ones();
    // Shift, Ctrl, Alt and the Windows keys, also in their left and right forms.
    if matches!(c.vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
        return Err(t!("Add a key to Ctrl, Alt, Shift or Win."));
    }
    if c.vk == F12 {
        return Err(t!("Windows keeps F12 for debuggers."));
    }
    if c.vk == F4 && c.mods & ALL == MOD_ALT.0 {
        return Err(t!("Alt+F4 closes windows."));
    }
    let function = (F1..=F11).contains(&c.vk) && c.mods & (ALL & !MOD_SHIFT.0) != 0;
    if held < 2 && !function {
        return Err(t!(
            "Use two of Ctrl, Alt, Shift and Win, or one of Ctrl, Alt and Win with F1 to F11."
        ));
    }
    let alt_gr = MOD_CONTROL.0 | MOD_ALT.0;
    if c.mods & alt_gr == alt_gr && c.mods & MOD_WIN.0 == 0 && (0x41..=0x5A).contains(&c.vk) {
        return Err(t!(
            "Some keyboards type characters with Ctrl+Alt and a letter. Choose another."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: u32 = MOD_CONTROL.0;
    const A: u32 = MOD_ALT.0;
    const S: u32 = MOD_SHIFT.0;
    const W: u32 = MOD_WIN.0;

    #[test]
    fn text_round_trip() {
        for (mods, vk, text) in [
            (C | W, 0x20, "Ctrl+Win+Space"),
            (C | A | S | W, 0x41, "Ctrl+Alt+Shift+Win+A"),
            (W, 0x7A, "Win+F11"),
        ] {
            let c = Chord { mods, vk };
            assert_eq!(load(&save(c)), Some(c));
            assert_eq!(show(c), text);
        }
        for bad in ["", "A", "2:", ":65", "16:65", "2:0", "2:300", "2:65:1"] {
            assert_eq!(load(bad), None, "{bad}");
        }
    }

    #[test]
    fn which_shortcuts_are_allowed() {
        for (mods, vk, ok) in [
            (C | W, 0x41, true),
            (C | S, 0x41, true),
            (A | W, 0x20, true),
            (C, 0x70, true),
            (W, 0x7A, true),
            (C | A, 0x73, true),
            (C, 0x41, false),
            (S, 0x70, false),
            (0, 0x70, false),
            (C | S, 0x7B, false),
            (A, 0x73, false),
            (C | A, 0x51, false),
            (C | W, 0x11, false),
        ] {
            let c = Chord { mods, vk };
            assert_eq!(allowed(c).is_ok(), ok, "{}", show(c));
        }
    }
}
