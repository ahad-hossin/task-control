//! Colors for light and dark, and accents. T11.

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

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

/// Resolved colors: one field per role in `docs/ui-notes.md`, plus text and focus.
///
/// An `on_*` color is the text and icon color for the fill of the same name.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Surfaces may let through what is behind them: see `on_glass`.
    pub glass: bool,
    pub accent: Color,
    pub on_accent: Color,
    /// Main text on every surface below that has no `on_*` color of its own.
    pub text: Color,
    /// Gray text: publishers, descriptions, axis labels.
    pub text_secondary: Color,
    /// Keyboard focus outline.
    pub focus: Color,
    /// Window background is a vertical gradient; both ends are equal in the dark theme.
    pub bg_top: Color,
    pub bg_bottom: Color,
    pub nav: Color,
    pub nav_pill: Color,
    pub tab_idle: Color,
    pub period_button: Color,
    pub menu_button: Color,
    pub value_pill: Color,
    pub search: Color,
    pub panel: Color,
    pub card: Color,
    pub tile: Color,
    pub action_button: Color,
    pub action_button_disabled: Color,
    /// Inverted: dark on the light theme, light on the dark theme.
    pub tooltip: Color,
    pub on_tooltip: Color,
    pub unread_row: Color,
    pub unsigned: Color,
    pub on_unsigned: Color,
    pub event_badge: Color,
    pub new_badge: Color,
    /// Text on both badges.
    pub on_badge: Color,
    pub return_live: Color,
    pub on_return_live: Color,
    pub clear_all: Color,
    pub on_clear_all: Color,
    /// Same as the accent: the switch also moves its knob, so color is not the only sign.
    pub switch_on: Color,
    pub switch_off: Color,
}

const fn rgb(v: u32) -> Color {
    Color(0xFF00_0000 | v)
}

impl Accent {
    pub const ALL: [Accent; 6] = [
        Accent::Teal,
        Accent::Purple,
        Accent::Blue,
        Accent::Green,
        Accent::Orange,
        Accent::Pink,
    ];

    /// Fill and the text on it. Light themes get a deep fill with white text,
    /// dark themes a lighter fill of the same hue with dark text.
    const fn colors(self, dark: bool) -> (Color, Color) {
        let (light, dark_fill, dark_text) = match self {
            Accent::Teal => (0x0B7A7C, 0x5ED3D5, 0x00302F),
            Accent::Purple => (0x7A45C9, 0xCDB4FF, 0x2B1260),
            Accent::Blue => (0x1F65C9, 0x9CC4FF, 0x0B2A55),
            Accent::Green => (0x2A7D34, 0x86D990, 0x0A3312),
            Accent::Orange => (0xB3500A, 0xFFB680, 0x4A2100),
            Accent::Pink => (0xC0246A, 0xFFA6C8, 0x55102F),
        };
        if dark {
            (rgb(dark_fill), rgb(dark_text))
        } else {
            (rgb(light), rgb(0xFFFFFF))
        }
    }
}

/// `Mode::System` follows the Windows app theme setting.
pub fn resolve(mode: Mode, accent: Accent) -> Theme {
    let dark = match mode {
        Mode::Light => false,
        Mode::Dark => true,
        Mode::System => system_is_dark(),
    };
    let (accent, on_accent) = accent.colors(dark);
    if dark {
        Theme {
            dark,
            glass: false,
            accent,
            on_accent,
            text: rgb(0xE4E1EC),
            text_secondary: rgb(0xA9A7B4),
            focus: accent,
            bg_top: rgb(0x121318),
            bg_bottom: rgb(0x121318),
            nav: rgb(0x1F1F29),
            nav_pill: rgb(0x35364A),
            tab_idle: rgb(0x1B1B25),
            period_button: rgb(0x2D2E40),
            menu_button: rgb(0x2D2C3E),
            value_pill: rgb(0x171721),
            search: rgb(0x1A1A24),
            panel: rgb(0x1B1B25),
            card: rgb(0x22222C),
            tile: rgb(0x2E303C),
            action_button: rgb(0x323347),
            action_button_disabled: rgb(0x33333D),
            tooltip: rgb(0xE2E0EB),
            on_tooltip: rgb(0x1B1B21),
            unread_row: rgb(0x2A251F),
            unsigned: rgb(0x4B3A0C),
            on_unsigned: rgb(0xF4CF89),
            event_badge: rgb(0x839CFF),
            new_badge: rgb(0x00C753),
            on_badge: rgb(0x10131A),
            return_live: rgb(0xFD8A77),
            on_return_live: rgb(0x3B0A04),
            clear_all: rgb(0x5C1D1A),
            on_clear_all: rgb(0xFFD7D3),
            switch_on: accent,
            switch_off: rgb(0x8E8E99),
        }
    } else {
        Theme {
            dark,
            glass: false,
            accent,
            on_accent,
            text: rgb(0x1B1B21),
            text_secondary: rgb(0x55545F),
            focus: accent,
            bg_top: rgb(0xF1EFFD),
            bg_bottom: rgb(0xFAF8FD),
            nav: rgb(0xEAE8F5),
            nav_pill: rgb(0xD2D2EE),
            tab_idle: rgb(0xE8E7F9),
            period_button: rgb(0xDFDDF2),
            menu_button: rgb(0xE2DDF1),
            value_pill: rgb(0xF3F2F8),
            search: rgb(0xE9E7F5),
            panel: rgb(0xFDFBFE),
            card: rgb(0xF2F0F5),
            tile: rgb(0xE1DEE9),
            action_button: rgb(0xE1E0F2),
            action_button_disabled: rgb(0xE9E8EE),
            tooltip: rgb(0x2F2F39),
            on_tooltip: rgb(0xF1EFFD),
            unread_row: rgb(0xF9E8CA),
            unsigned: rgb(0xF4CF89),
            on_unsigned: rgb(0x4A3200),
            event_badge: rgb(0x7F94FF),
            new_badge: rgb(0x00CD4C),
            on_badge: rgb(0x10131A),
            return_live: rgb(0xD93025),
            on_return_live: rgb(0xFFFFFF),
            clear_all: rgb(0xFFD7D3),
            on_clear_all: rgb(0x8C1D18),
            switch_on: accent,
            switch_off: rgb(0x767680),
        }
    }
}

/// Reads `AppsUseLightTheme`. Light when the value is missing.
pub fn system_is_dark() -> bool {
    personalize("AppsUseLightTheme") == Some(0)
}

/// Windows' "Transparency effects" is on.
pub fn system_is_transparent() -> bool {
    personalize("EnableTransparency") != Some(0)
}

/// Whether what lies behind may show through a surface in front.
pub fn may_frost() -> bool {
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: `power` outlives the call.
    let saver = unsafe { GetSystemPowerStatus(&mut power) }.is_ok() && power.SystemStatusFlag == 1;
    !saver && system_is_transparent()
}

/// How strong the colors behind glass are made, since blur washes them out, and the gray that they
/// get no brighter than (dark theme) or no darker than (light theme). The first is from Smooth.
/// The second is ours: with it glass can be clear and text still be read over a white window.
pub fn recipe(dark: bool) -> (f32, u8) {
    match dark {
        true => (1.55, 140),
        false => (1.35, 172),
    }
}

/// A blurred color, red first or blue first, as glass lets it through.
pub fn through_glass(c: [u8; 3], red_first: bool, dark: bool) -> [u8; 3] {
    let (more, limit) = recipe(dark);
    let [x, y, z] = c.map(f32::from);
    let (r, b) = if red_first { (x, z) } else { (z, x) };
    // The weights of Direct2D's saturation effect.
    let gray = 0.213 * r + 0.715 * y + 0.072 * b;
    [x, y, z].map(|v| {
        let v = (gray + (v - gray) * more).clamp(0.0, 255.0) as u8;
        if dark {
            v.min(limit)
        } else {
            v.max(limit)
        }
    })
}

/// A color and how much of 255 of it covers what is behind.
const fn veil(c: u32, cover: u32) -> Color {
    Color(c | cover << 24)
}

impl Theme {
    /// The same theme for surfaces that are glass. Gray text is a little stronger.
    pub fn on_glass(mut self) -> Theme {
        self.glass = true;
        self.text_secondary = rgb(if self.dark { 0xC1BFCC } else { 0x484753 });
        // Tooltips are glass too: `widgets::popup` draws all of them.
        self.tooltip = Color(0);
        self.on_tooltip = self.text;
        // Chips and buttons lift what is behind them, of whatever color that is.
        let ink = self.text.0 & 0x00FF_FFFF;
        for (fill, percent) in [
            (&mut self.value_pill, 5),
            (&mut self.card, 5),
            (&mut self.search, 6),
            (&mut self.tab_idle, 6),
            (&mut self.nav, 6),
            (&mut self.action_button_disabled, 6),
            (&mut self.period_button, 9),
            (&mut self.menu_button, 9),
            (&mut self.action_button, 9),
            (&mut self.tile, 10),
            (&mut self.nav_pill, 15),
        ] {
            *fill = veil(ink, percent * 255 / 100);
        }
        self
    }

    /// Over the desktop: the title bar and the rail, from top to bottom.
    pub fn ground_tint(&self) -> (Color, Color) {
        match self.dark {
            true => (veil(0x181923, 0x96), veil(0x101117, 0xA0)),
            false => (veil(0xF6F4FF, 0x5C), veil(0xF1EFFB, 0x7A)),
        }
    }

    /// Over the ground, under the page: denser, since that is where people read.
    pub fn sheet_tint(&self) -> Color {
        match self.dark {
            true => veil(0x121318, 0x78),
            false => veil(0xFAF8FD, 0x78),
        }
    }

    /// Over the blurred page: panel, menus, dialogs and tooltips, from top to bottom.
    pub fn front_tint(&self) -> (Color, Color) {
        match self.dark {
            true => (veil(0x262733, 0xB2), veil(0x1B1B25, 0xAE)),
            false => (veil(0xFFFFFF, 0x70), veil(0xFAF8FE, 0x88)),
        }
    }

    /// The edge of glass, where the light catches it: at the top and at the bottom.
    pub fn rim(&self) -> (Color, Color) {
        match self.dark {
            true => (veil(0xFFFFFF, 0x3D), veil(0xFFFFFF, 0x12)),
            false => (veil(0xFFFFFF, 0xF0), veil(0xFFFFFF, 0x48)),
        }
    }

    /// How dark the shadow under something in front is.
    pub fn shadow(&self) -> f32 {
        if self.dark {
            0.85
        } else {
            0.28
        }
    }
}

/// A number of the user's color settings, when it is there.
fn personalize(value: &str) -> Option<u32> {
    // Declared here because the `windows` crate's registry feature is not enabled.
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut core::ffi::c_void,
            size: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide(value);
    let mut light = 0u32;
    let mut size = 4u32;
    // SAFETY: both strings end in zero and outlive the call; `light` is 4 bytes, as `size` says.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            core::ptr::null_mut(),
            (&raw mut light).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(light)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit;

    /// WCAG 2 relative luminance of an opaque color.
    fn luminance(c: Color) -> f64 {
        let channel = |shift: u32| {
            let v = f64::from((c.0 >> shift) & 0xFF) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    /// WCAG 2 contrast ratio, 1 to 21.
    fn contrast(a: Color, b: Color) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `top` with its alpha over the opaque `under`.
    fn over(top: Color, under: Color) -> Color {
        let part = f64::from(top.0 >> 24) / 255.0;
        let one = |at: u32| {
            let (top, under) = (top.0 >> at & 0xFF, under.0 >> at & 0xFF);
            ((f64::from(top) * part + f64::from(under) * (1.0 - part)).round() as u32) << at
        };
        Color(0xFF00_0000 | one(16) | one(8) | one(0))
    }

    #[test]
    fn text_keeps_its_contrast_on_glass() {
        // Black, white and every strong color between them.
        let steps = [0u8, 64, 128, 192, 255];
        let all = steps.iter().flat_map(|r| {
            let pair = move |g: &u8| steps.map(|b| [*r, *g, b]);
            steps.iter().flat_map(pair).collect::<Vec<_>>()
        });
        for (mode, c) in [Mode::Light, Mode::Dark]
            .into_iter()
            .flat_map(|m| all.clone().map(move |c| (m, c)))
        {
            let t = resolve(mode, Accent::Teal).on_glass();
            let [r, g, b] = through_glass(c, true, t.dark);
            let behind = Color(u32::from_be_bytes([0xFF, r, g, b]));
            let (top, bottom) = t.ground_tint();
            let (from, to) = t.front_tint();
            let ground = [over(top, behind), over(bottom, behind)];
            let sheet = ground.map(|g| over(t.sheet_tint(), g));
            let front = [over(from, behind), over(to, behind)];
            for on in ground.into_iter().chain(sheet).chain(front) {
                // The last one is the fainter text of tooltips.
                let faint = over(kit::faded(t.text, 0.75), on);
                // Text of what is chosen or pressed lies on this.
                let pressed = over(kit::faded(t.text, 0.16), on);
                let all = [t.text, t.text_secondary, faint].map(|ink| (ink, on));
                // Gray text is also on cards and chips, of page and panel.
                let card = over(t.search, on);
                let gray = (t.text_secondary, card);
                let gray = (!ground.contains(&on)).then_some(gray);
                for (ink, on) in all.into_iter().chain([(t.text, pressed)]).chain(gray) {
                    let ratio = contrast(ink, on);
                    assert!(
                        ratio >= 4.5,
                        "{mode:?}, {c:?} behind: {ratio:.2} on {on:X?}"
                    );
                }
            }
        }
    }

    #[test]
    fn contrast_formula_matches_known_values() {
        assert!((contrast(rgb(0x000000), rgb(0xFFFFFF)) - 21.0).abs() < 1e-9);
        assert!((contrast(rgb(0x777777), rgb(0xFFFFFF)) - 4.478).abs() < 0.001);
        assert_eq!(contrast(rgb(0x123456), rgb(0x123456)), 1.0);
    }

    fn all_themes() -> impl Iterator<Item = (String, Theme)> {
        [Mode::Light, Mode::Dark].into_iter().flat_map(|mode| {
            Accent::ALL
                .into_iter()
                .map(move |accent| (format!("{mode:?} {accent:?}"), resolve(mode, accent)))
        })
    }

    #[test]
    fn text_meets_wcag_aa_in_every_theme_and_accent() {
        let mut failures = Vec::new();
        for (name, t) in all_themes() {
            let mut need = |what: &str, fg: Color, bg: Color, min: f64| {
                let ratio = contrast(fg, bg);
                if ratio < min {
                    failures.push(format!(
                        "{name}: {what} {:06X} on {:06X} is {ratio:.2}, needs {min}",
                        fg.0 & 0xFF_FFFF,
                        bg.0 & 0xFF_FFFF
                    ));
                }
            };
            let surfaces = [
                ("background top", t.bg_top),
                ("background bottom", t.bg_bottom),
                ("navigation", t.nav),
                ("navigation pill", t.nav_pill),
                ("idle tab", t.tab_idle),
                ("period button", t.period_button),
                ("menu button", t.menu_button),
                ("value pill", t.value_pill),
                ("search", t.search),
                ("panel", t.panel),
                ("card", t.card),
                ("tile", t.tile),
                ("action button", t.action_button),
                ("unread row", t.unread_row),
            ];
            for (surface, bg) in surfaces {
                need(&format!("text on {surface}"), t.text, bg, 4.5);
                need(
                    &format!("secondary text on {surface}"),
                    t.text_secondary,
                    bg,
                    4.5,
                );
            }
            need("text on accent", t.on_accent, t.accent, 4.5);
            need("unsigned label", t.on_unsigned, t.unsigned, 4.5);
            need("tooltip", t.on_tooltip, t.tooltip, 4.5);
            need("event badge", t.on_badge, t.event_badge, 4.5);
            need("new badge", t.on_badge, t.new_badge, 4.5);
            need("return to live", t.on_return_live, t.return_live, 4.5);
            need("clear all", t.on_clear_all, t.clear_all, 4.5);
            // Shapes, not text: WCAG asks 3:1 for the focus mark and control outlines.
            for (surface, bg) in surfaces {
                need(&format!("focus outline on {surface}"), t.focus, bg, 3.0);
            }
            need("switch, off", t.switch_off, t.bg_top, 3.0);
            need("switch, off, on panel", t.switch_off, t.panel, 3.0);
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn accents_are_ours() {
        let light = resolve(Mode::Light, Accent::Teal);
        assert_eq!(light.accent, rgb(0x0B7A7C));
        assert_eq!(light.on_accent, rgb(0xFFFFFF));
        assert!(!light.dark && resolve(Mode::Dark, Accent::Teal).dark);
        // The dark theme's accent is lighter than the light theme's, with dark text on it.
        for accent in Accent::ALL {
            let (l, d) = (resolve(Mode::Light, accent), resolve(Mode::Dark, accent));
            assert!(luminance(d.accent) > luminance(l.accent), "{accent:?}");
            assert!(luminance(d.on_accent) < 0.05, "{accent:?}");
        }
        // The reference product's accents and switch color are not used anywhere.
        for (name, t) in all_themes() {
            for theirs in [0x6668DF, 0x9CA0FF, 0x6469DE] {
                assert!(
                    ![t.accent, t.focus, t.switch_on].contains(&rgb(theirs)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn system_mode_resolves_without_panicking() {
        assert_eq!(resolve(Mode::System, Accent::Teal).dark, system_is_dark());
    }
}
