//! Android vector drawable parser. T11.

/// One path segment, in absolute viewport coordinates.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Seg {
    Move(f32, f32),
    Line(f32, f32),
    /// Two control points, then the end point.
    Cubic(f32, f32, f32, f32, f32, f32),
    /// Control point, then the end point.
    Quad(f32, f32, f32, f32),
    Arc {
        rx: f32,
        ry: f32,
        rotation: f32,
        large: bool,
        sweep: bool,
        x: f32,
        y: f32,
    },
    Close,
}

#[derive(Clone, PartialEq, Debug)]
pub struct IconPath {
    pub segs: Vec<Seg>,
    /// Stroke width in viewport units.
    pub stroke: Option<f32>,
    pub fill: bool,
    pub even_odd: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Icon {
    /// Width and height of the coordinate space, 24 in every file in use.
    pub viewport: f32,
    pub paths: Vec<IconPath>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IconError {
    Unsupported { what: String },
    Malformed { what: String },
}

fn malformed(what: impl Into<String>) -> IconError {
    IconError::Malformed { what: what.into() }
}

fn unsupported(what: impl Into<String>) -> IconError {
    IconError::Unsupported { what: what.into() }
}

/// Colors in the file are ignored: the caller draws with the theme color.
// lang: no
pub fn parse(xml: &str) -> Result<Icon, IconError> {
    let mut viewport = None;
    let mut paths = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        if let Some(after) = rest.strip_prefix("!--") {
            let end = after.find("-->").ok_or_else(|| malformed("comment"))?;
            rest = &after[end + 3..];
            continue;
        }
        let end = rest.find('>').ok_or_else(|| malformed("unclosed tag"))?;
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        if tag.starts_with('?') || tag.starts_with('/') {
            continue;
        }
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        match name {
            "vector" => {
                let w = number_attr(tag, "viewportWidth")?.ok_or_else(|| malformed("viewport"))?;
                let h = number_attr(tag, "viewportHeight")?.ok_or_else(|| malformed("viewport"))?;
                if w != h || w <= 0.0 {
                    return Err(unsupported("viewport that is not square"));
                }
                viewport = Some(w);
            }
            "path" => {
                let data = attr(tag, "pathData").ok_or_else(|| malformed("path without data"))?;
                let width = number_attr(tag, "strokeWidth")?.unwrap_or(0.0);
                paths.push(IconPath {
                    segs: path_data(data)?,
                    // Android's default width is 0, which draws nothing.
                    stroke: (attr(tag, "strokeColor").is_some() && width > 0.0).then_some(width),
                    fill: attr(tag, "fillColor").is_some(),
                    even_odd: attr(tag, "fillType") == Some("evenOdd"),
                });
            }
            // Groups, clip paths, gradients and anything else would be drawn wrong, so refuse.
            other => return Err(unsupported(format!("<{other}>"))),
        }
    }
    Ok(Icon {
        viewport: viewport.ok_or_else(|| malformed("no <vector>"))?,
        paths,
    })
}

/// Value of `android:<name>="..."` inside one tag.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("android:{name}=\"");
    let from = tag.find(&key)? + key.len();
    let len = tag[from..].find('"')?;
    Some(&tag[from..from + len])
}

// lang: no
fn number_attr(tag: &str, name: &str) -> Result<Option<f32>, IconError> {
    match attr(tag, name) {
        None => Ok(None),
        Some(v) => v
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| malformed(format!("{name}=\"{v}\""))),
    }
}

struct Scanner<'a> {
    s: &'a [u8],
    i: usize,
}

impl Scanner<'_> {
    fn skip_separators(&mut self) {
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_whitespace() || self.s[self.i] == b',')
        {
            self.i += 1;
        }
    }

    /// True when a number comes next, so the last command repeats.
    fn more_numbers(&mut self) -> bool {
        self.skip_separators();
        matches!(self.s.get(self.i), Some(b'0'..=b'9' | b'-' | b'+' | b'.'))
    }

    // lang: no
    fn number(&mut self) -> Result<f32, IconError> {
        self.skip_separators();
        let start = self.i;
        let s = self.s;
        let digits = |i: &mut usize| {
            while *i < s.len() && s[*i].is_ascii_digit() {
                *i += 1;
            }
        };
        if matches!(s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        digits(&mut self.i);
        // A second dot starts the next number, as in `1.5.5`.
        if s.get(self.i) == Some(&b'.') {
            self.i += 1;
            digits(&mut self.i);
        }
        if matches!(s.get(self.i), Some(b'e' | b'E')) {
            let mut j = self.i + 1;
            if matches!(s.get(j), Some(b'-' | b'+')) {
                j += 1;
            }
            if matches!(s.get(j), Some(b'0'..=b'9')) {
                self.i = j;
                digits(&mut self.i);
            }
        }
        std::str::from_utf8(&s[start..self.i])
            .ok()
            .and_then(|t| t.parse::<f32>().ok())
            .filter(|n| n.is_finite())
            .ok_or_else(|| malformed(format!("number at byte {start} of path data")))
    }

    /// Arc flags are one digit and may be written without a separator, as in `01`.
    // lang: no
    fn flag(&mut self) -> Result<bool, IconError> {
        self.skip_separators();
        let flag = match self.s.get(self.i) {
            Some(b'0') => false,
            Some(b'1') => true,
            _ => {
                return Err(malformed(format!(
                    "arc flag at byte {} of path data",
                    self.i
                )))
            }
        };
        self.i += 1;
        Ok(flag)
    }
}

// lang: no
fn path_data(data: &str) -> Result<Vec<Seg>, IconError> {
    let mut p = Scanner {
        s: data.as_bytes(),
        i: 0,
    };
    let mut segs = Vec::new();
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let (mut start_x, mut start_y) = (0.0f32, 0.0f32);
    // Last control point, for the reflected one of S and T.
    let mut cubic_ctrl = None;
    let mut quad_ctrl = None;
    loop {
        p.skip_separators();
        let Some(&letter) = p.s.get(p.i) else { break };
        p.i += 1;
        if !letter.is_ascii_alphabetic() {
            return Err(malformed(format!("'{}' in path data", char::from(letter))));
        }
        let relative = letter.is_ascii_lowercase();
        let mut cmd = letter.to_ascii_uppercase();
        if !b"MLHVCSQTAZ".contains(&cmd) {
            return Err(unsupported(format!("path command {}", char::from(letter))));
        }
        if segs.is_empty() && cmd != b'M' {
            return Err(malformed("path data does not start with M"));
        }
        if cmd == b'Z' {
            segs.push(Seg::Close);
            (x, y) = (start_x, start_y);
            (cubic_ctrl, quad_ctrl) = (None, None);
            continue;
        }
        loop {
            let (ox, oy) = if relative { (x, y) } else { (0.0, 0.0) };
            let (mut next_cubic, mut next_quad) = (None, None);
            match cmd {
                b'M' | b'L' => {
                    x = ox + p.number()?;
                    y = oy + p.number()?;
                    if cmd == b'M' {
                        segs.push(Seg::Move(x, y));
                        (start_x, start_y) = (x, y);
                        // More pairs after a move are lines.
                        cmd = b'L';
                    } else {
                        segs.push(Seg::Line(x, y));
                    }
                }
                b'H' => {
                    x = ox + p.number()?;
                    segs.push(Seg::Line(x, y));
                }
                b'V' => {
                    y = oy + p.number()?;
                    segs.push(Seg::Line(x, y));
                }
                b'C' | b'S' => {
                    let (x1, y1) = if cmd == b'C' {
                        (ox + p.number()?, oy + p.number()?)
                    } else {
                        let (cx, cy) = cubic_ctrl.unwrap_or((x, y));
                        (2.0 * x - cx, 2.0 * y - cy)
                    };
                    let (x2, y2) = (ox + p.number()?, oy + p.number()?);
                    x = ox + p.number()?;
                    y = oy + p.number()?;
                    segs.push(Seg::Cubic(x1, y1, x2, y2, x, y));
                    next_cubic = Some((x2, y2));
                }
                b'Q' | b'T' => {
                    let (x1, y1) = if cmd == b'Q' {
                        (ox + p.number()?, oy + p.number()?)
                    } else {
                        let (cx, cy) = quad_ctrl.unwrap_or((x, y));
                        (2.0 * x - cx, 2.0 * y - cy)
                    };
                    x = ox + p.number()?;
                    y = oy + p.number()?;
                    segs.push(Seg::Quad(x1, y1, x, y));
                    next_quad = Some((x1, y1));
                }
                _ => {
                    let (rx, ry, rotation) = (p.number()?, p.number()?, p.number()?);
                    let (large, sweep) = (p.flag()?, p.flag()?);
                    x = ox + p.number()?;
                    y = oy + p.number()?;
                    segs.push(Seg::Arc {
                        rx,
                        ry,
                        rotation,
                        large,
                        sweep,
                        x,
                        y,
                    });
                }
            }
            (cubic_ctrl, quad_ctrl) = (next_cubic, next_quad);
            if !p.more_numbers() {
                break;
            }
        }
    }
    if segs.is_empty() {
        return Err(malformed("empty path data"));
    }
    Ok(segs)
}

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../assets/icons/", $name, ".xml")))),*]
    };
}

/// Icon name and file text, from `assets/icons/<name>.xml`.
///
/// The names are those of the icon set. What the newer ones are for:
///
/// | For | Name |
/// |---|---|
/// | Apps, System, Events in the bar | `widget`, `server_square`, `bell` |
/// | kill, suspend, resume, restart | `close_square`, `pause`, `play`, `restart` |
/// | disable, block network, priority | `forbidden_circle`, `wi_fi_off`, `speedometer_middle` |
/// | more, chevron right, check | `menu_dots`, `alt_arrow_right`, `check` |
/// | folder, file, user | `folder`, `file`, `user` |
/// | microphone, camera, location, network | `microphone`, `camera`, `map_point`, `global` |
/// | shield, warning, lock | `shield`, `danger_triangle`, `lock` |
/// | power on and off, electricity, money | `power`, `bolt`, `dollar_minimalistic` |
/// | temperature, sleep | `temperature`, `moon_sleep` |
/// | wrench (there is none) | `toolbox` |
/// | puzzle piece (there is none) | `blocks` |
/// | refresh, keyboard, database | `refresh`, `keyboard`, `database` |
/// | coffee | `tea_cup` |
pub const ICONS: &[(&str, &str)] = icons![
    "alt_arrow_down",
    "alt_arrow_left",
    "alt_arrow_right",
    "bell",
    "blocks",
    "bolt",
    "calendar",
    "camera",
    "check",
    "close",
    "close_circle",
    "close_square",
    "cpu",
    "danger_triangle",
    "database",
    "dollar_minimalistic",
    "double_alt_arrow_right",
    "file",
    "folder",
    "forbidden_circle",
    "global",
    "history",
    "info_circle",
    "keyboard",
    "lock",
    "magnifier",
    "map_point",
    "maximize",
    "menu_dots",
    "microphone",
    "minimize",
    "monitor",
    "moon",
    "moon_sleep",
    "pause",
    "pin",
    "play",
    "plug_circle",
    "power",
    "pulse",
    "quit_full_screen_square",
    "refresh",
    "restart",
    "server_minimalistic",
    "server_square",
    "settings",
    "shield",
    "sort_vertical",
    "speedometer_middle",
    "ssd_round",
    "sun",
    "tea_cup",
    "temperature",
    "toolbox",
    "user",
    "wi_fi_off",
    "widget",
    "widget_2",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn one_path(attrs: &str) -> Result<Icon, IconError> {
        parse(&format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- a <comment> -->\n\
             <vector android:viewportWidth=\"24\" android:viewportHeight=\"24\">\n\
             <path {attrs}/>\n</vector>"
        ))
    }

    fn segs(data: &str) -> Vec<Seg> {
        let icon = one_path(&format!(
            "android:pathData=\"{data}\" android:strokeColor=\"#FF000000\" android:strokeWidth=\"1.5\""
        ));
        icon.unwrap().paths.remove(0).segs
    }

    #[test]
    fn every_shipped_icon_parses() {
        assert_eq!(ICONS.len(), 58);
        for (name, xml) in ICONS {
            let icon = parse(xml).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(icon.viewport, 24.0, "{name}");
            assert!(!icon.paths.is_empty(), "{name}");
            // What the files hold today: outlines only, 1.5 wide.
            for p in &icon.paths {
                assert_eq!(
                    (p.stroke, p.fill, p.even_odd),
                    (Some(1.5), false, false),
                    "{name}"
                );
                assert!(matches!(p.segs[0], Seg::Move(..)), "{name}");
            }
        }
        let mut names: Vec<_> = ICONS.iter().map(|i| i.0).collect();
        names.dedup();
        assert!(names.is_sorted() && names.len() == ICONS.len());
    }

    #[test]
    fn absolute_commands() {
        assert_eq!(
            segs("M4.6 12H2.75"),
            [Seg::Move(4.6, 12.0), Seg::Line(2.75, 12.0)]
        );
        assert_eq!(
            segs("M1 2V5C1,2,3,4,5,6Q7 8 9 10Z"),
            [
                Seg::Move(1.0, 2.0),
                Seg::Line(1.0, 5.0),
                Seg::Cubic(1.0, 2.0, 3.0, 4.0, 5.0, 6.0),
                Seg::Quad(7.0, 8.0, 9.0, 10.0),
                Seg::Close
            ]
        );
    }

    #[test]
    fn relative_commands_and_implicit_repeats() {
        assert_eq!(
            segs("m1 1l2 0 0 2z"),
            [
                Seg::Move(1.0, 1.0),
                Seg::Line(3.0, 1.0),
                Seg::Line(3.0, 3.0),
                Seg::Close
            ]
        );
        // Pairs after a move are lines; after Z the point is back at the start.
        assert_eq!(
            segs("M1 1 2 2zl1 0h-1v2"),
            [
                Seg::Move(1.0, 1.0),
                Seg::Line(2.0, 2.0),
                Seg::Close,
                Seg::Line(2.0, 1.0),
                Seg::Line(1.0, 1.0),
                Seg::Line(1.0, 3.0)
            ]
        );
        // Numbers packed together: `-` and a second `.` both start a new one.
        assert_eq!(
            segs("M.5.5-1-1L1e1 2"),
            [
                Seg::Move(0.5, 0.5),
                Seg::Line(-1.0, -1.0),
                Seg::Line(10.0, 2.0)
            ]
        );
    }

    #[test]
    fn smooth_curves_reflect_the_last_control_point() {
        assert_eq!(
            segs("M0 0C0 1 2 3 4 4S7 8 9 9s1 1 2 2"),
            [
                Seg::Move(0.0, 0.0),
                Seg::Cubic(0.0, 1.0, 2.0, 3.0, 4.0, 4.0),
                Seg::Cubic(6.0, 5.0, 7.0, 8.0, 9.0, 9.0),
                Seg::Cubic(11.0, 10.0, 10.0, 10.0, 11.0, 11.0)
            ]
        );
        assert_eq!(
            segs("M0 0Q1 2 4 4T8 8t2 0"),
            [
                Seg::Move(0.0, 0.0),
                Seg::Quad(1.0, 2.0, 4.0, 4.0),
                Seg::Quad(7.0, 6.0, 8.0, 8.0),
                Seg::Quad(9.0, 10.0, 10.0, 8.0)
            ]
        );
        // Without a curve before it, the control point is the current point.
        assert_eq!(
            segs("M1 1S2 2 3 3"),
            [
                Seg::Move(1.0, 1.0),
                Seg::Cubic(1.0, 1.0, 2.0, 2.0, 3.0, 3.0)
            ]
        );
    }

    #[test]
    fn arcs_are_passed_through() {
        assert_eq!(
            segs("M1 1A2 3 45 0 1 5 6a1 1 0 104 0"),
            [
                Seg::Move(1.0, 1.0),
                Seg::Arc {
                    rx: 2.0,
                    ry: 3.0,
                    rotation: 45.0,
                    large: false,
                    sweep: true,
                    x: 5.0,
                    y: 6.0
                },
                Seg::Arc {
                    rx: 1.0,
                    ry: 1.0,
                    rotation: 0.0,
                    large: true,
                    sweep: false,
                    x: 9.0,
                    y: 6.0
                }
            ]
        );
    }

    #[test]
    fn fill_and_stroke_attributes() {
        let fill = one_path("android:pathData=\"M0 0L1 1Z\" android:fillColor=\"#FF000000\"")
            .unwrap()
            .paths
            .remove(0);
        assert_eq!((fill.fill, fill.stroke, fill.even_odd), (true, None, false));
        let both = one_path(
            "android:pathData=\"M0 0L1 1Z\" android:fillColor=\"#FF000000\" android:fillType=\"evenOdd\" \
             android:strokeColor=\"#FF000000\" android:strokeWidth=\"2\"",
        )
        .unwrap()
        .paths
        .remove(0);
        assert_eq!(
            (both.fill, both.stroke, both.even_odd),
            (true, Some(2.0), true)
        );
        // A stroke color without a width draws nothing on Android.
        let no_width = one_path("android:pathData=\"M0 0L1 1\" android:strokeColor=\"#FF000000\"");
        assert_eq!(no_width.unwrap().paths[0].stroke, None);
    }

    #[test]
    fn unsupported_content_is_refused() {
        let wrap = |inner: &str| {
            parse(&format!(
                "<vector android:viewportWidth=\"24\" android:viewportHeight=\"24\">{inner}</vector>"
            ))
        };
        for inner in [
            "<group><path android:pathData=\"M0 0\"/></group>",
            "<clip-path android:pathData=\"M0 0\"/>",
            "<path android:pathData=\"M0 0\"><aapt:attr name=\"android:fillColor\"><gradient/></aapt:attr></path>",
            "<path android:pathData=\"M0 0B1 1\"/>",
        ] {
            assert!(
                matches!(wrap(inner), Err(IconError::Unsupported { .. })),
                "{inner}"
            );
        }
        assert!(matches!(
            parse("<vector android:viewportWidth=\"24\" android:viewportHeight=\"12\"></vector>"),
            Err(IconError::Unsupported { .. })
        ));
    }

    #[test]
    fn malformed_content_is_refused() {
        let wrap = |inner: &str| {
            parse(&format!(
                "<vector android:viewportWidth=\"24\" android:viewportHeight=\"24\">{inner}</vector>"
            ))
        };
        for inner in [
            "<path android:pathData=\"\"/>",
            "<path android:pathData=\"L1 1\"/>",
            "<path android:pathData=\"M1\"/>",
            "<path android:pathData=\"M1 1L2\"/>",
            "<path android:pathData=\"M1 1 2 2 #\"/>",
            "<path android:pathData=\"M0 0A1 1 0 2 0 1 1\"/>",
            "<path android:strokeWidth=\"1\"/>",
            "<path android:pathData=\"M0 0\" android:strokeWidth=\"wide\"/>",
        ] {
            assert!(
                matches!(wrap(inner), Err(IconError::Malformed { .. })),
                "{inner}"
            );
        }
        assert!(matches!(
            parse("<path android:pathData=\"M0 0\"/>"),
            Err(IconError::Malformed { .. })
        ));
        assert!(matches!(parse(""), Err(IconError::Malformed { .. })));
        assert!(matches!(
            parse("<vector android:viewportWidth=\"24\""),
            Err(IconError::Malformed { .. })
        ));
    }
}
