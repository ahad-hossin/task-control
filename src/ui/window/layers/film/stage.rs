//! The painted wallpaper, and the window on it as a camera sees it.

use super::*;

type Rgb = [f32; 3];

fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part)
}

fn step(from: f32, to: f32, x: f32) -> f32 {
    let x = ((x - from) / (to - from)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Runs `row` for every row of `out`, `wide` values each, on all processors.
fn rows<T: Send>(out: &mut [T], wide: usize, row: impl Fn(usize, &mut [T]) + Sync) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let high = (out.len() / wide).div_ceil(threads);
    std::thread::scope(|s| {
        for (part, out) in out.chunks_mut(high * wide).enumerate() {
            let row = &row;
            s.spawn(move || {
                for (y, out) in out.chunks_mut(wide).enumerate() {
                    row(part * high + y, out);
                }
            });
        }
    });
}

/// Waves behind each other like the graphs of some calm days, each with light on its ridge.
/// `x` and `y` in heights of the picture, `px` the size of a pixel.
fn wallpaper(x: f32, y: f32, px: f32) -> Rgb {
    const WAVES: [(f32, f32, f32, f32, Rgb, Rgb); 5] = [
        (
            0.20,
            0.11,
            2.1,
            0.4,
            [36.0, 52.0, 128.0],
            [12.0, 24.0, 66.0],
        ),
        (
            0.41,
            0.10,
            2.7,
            2.3,
            [30.0, 108.0, 156.0],
            [9.0, 38.0, 74.0],
        ),
        (
            0.58,
            0.09,
            2.3,
            4.4,
            [32.0, 150.0, 158.0],
            [6.0, 52.0, 72.0],
        ),
        (
            0.76,
            0.08,
            3.1,
            1.2,
            [50.0, 178.0, 168.0],
            [4.0, 48.0, 62.0],
        ),
        (
            0.95,
            0.06,
            2.6,
            3.3,
            [30.0, 112.0, 124.0],
            [3.0, 26.0, 38.0],
        ),
    ];
    let mut c = mix([13.0, 20.0, 46.0], [22.0, 44.0, 92.0], y);
    for (at, high, often, shift, light, dark) in WAVES {
        let wave = (x * often + shift).sin() + 0.45 * (x * often * 1.9 + shift * 2.1).sin();
        let depth = y - at - high * wave;
        // The wave throws a shadow on the one behind it.
        if depth < 0.0 {
            c = mix(c, [2.0, 8.0, 18.0], 0.42 * (depth * 14.0).exp());
        }
        let glow = 0.55 + 0.45 * (x * 1.7 + shift).sin();
        let mut own = mix(dark, light, (-depth.max(0.0) * 6.5).exp() * glow);
        own = mix(
            own,
            [190.0, 246.0, 240.0],
            0.5 * glow * (-depth.max(0.0) * 260.0).exp(),
        );
        c = mix(c, own, (depth / px + 0.5).clamp(0.0, 1.0));
    }
    c
}

/// What the camera looks at: `z` pixels of the picture for each DIP of the window, and the point of
/// the window that is in the middle.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shot {
    pub z: f32,
    pub x: f32,
    pub y: f32,
}

/// The window as it was drawn.
pub struct Pane<'a> {
    pub px: &'a [u8],
    /// Pixels in a row.
    pub wide: usize,
    pub scale: f32,
    /// In DIPs.
    pub size: (f32, f32),
    /// Pixels of the picture it is lower than its place.
    pub low: f32,
    pub alpha: f32,
}

/// Premultiplied, blue first.
pub struct Sprite {
    pub px: Vec<u8>,
    pub wide: usize,
}

pub struct Stage {
    pub size: (usize, usize),
    /// The shot in which the glass of the window is right.
    pub base: Shot,
    wall: Vec<Rgb>,
    wide: usize,
    /// Blue first.
    pub px: Vec<u8>,
}

/// How much larger than the picture the wallpaper is.
const SPARE: f32 = 1.3;

fn at(of: &[Rgb], wide: usize, x: f32, y: f32) -> Rgb {
    let high = of.len() / wide;
    let x = (x - 0.5).clamp(0.0, wide as f32 - 1.001);
    let y = (y - 0.5).clamp(0.0, high as f32 - 1.001);
    let i = y as usize * wide + x as usize;
    let (fx, fy) = (x.fract(), y.fract());
    let row = |i: usize| mix(of[i], of[i + 1], fx);
    mix(row(i), row(i + wide), fy)
}

impl Stage {
    pub fn new(size: (usize, usize), base: Shot) -> Stage {
        let (w, h) = (size.0 as f32 * SPARE, size.1 as f32 * SPARE);
        let (wide, high) = (w as usize, h as usize);
        let mut wall = vec![Rgb::default(); wide * high];
        rows(&mut wall, wide, |y, out| {
            for (x, c) in out.iter_mut().enumerate() {
                *c = wallpaper(x as f32 / h, y as f32 / h, 1.0 / h);
            }
        });
        Stage {
            size,
            base,
            wall,
            wide,
            px: vec![0; size.0 * size.1 * 3],
        }
    }

    /// Where on the wallpaper a point of the picture is. It is far behind the window, so it moves
    /// less.
    fn behind(&self, shot: Shot, x: f32, y: f32) -> (f32, f32) {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let near = 1.0 + 0.10 * (shot.z / self.base.z).ln().max(-0.5);
        let aside =
            |to: f32, from: f32, most: f32| ((to - from) * self.base.z * 0.1).clamp(-most, most);
        (
            w * SPARE / 2.0 + (x - w / 2.0) / near + aside(shot.x, self.base.x, w * 0.12),
            h * SPARE / 2.0 + (y - h / 2.0) / near + aside(shot.y, self.base.y, h * 0.12),
        )
    }

    /// What is behind the window, as its glass lets it through, for `Gfx::lay_over`.
    pub fn glass(&self, (w, h): (usize, usize), scale: f32, dark: bool) -> Vec<u8> {
        const SMALL: usize = 8;
        let (wide, high) = (self.wide / SMALL, self.wall.len() / self.wide / SMALL);
        let mut soft: Vec<Rgb> = (0..wide * high)
            .map(|i| self.wall[(i / wide * self.wide + i % wide) * SMALL])
            .collect();
        for _ in 0..3 {
            for (go, len, lines, next) in [(1, wide, high, wide), (wide, high, wide, 1)] {
                let from = soft.clone();
                for i in 0..len * lines {
                    let (at, line) = (i % len, i / len * next);
                    let mut sum = Rgb::default();
                    for k in at as i32 - 7..=at as i32 + 7 {
                        let c = from[line + k.clamp(0, len as i32 - 1) as usize * go];
                        (0..3).for_each(|i| sum[i] += c[i] / 15.0);
                    }
                    soft[line + at * go] = sum;
                }
            }
        }
        let mut out = vec![255; w * h * 4];
        rows(&mut out, w * 4, |y, out| {
            for (x, p) in out.chunks_exact_mut(4).enumerate() {
                let part = self.base.z / scale;
                let px = (x as f32 - self.base.x * scale) * part + self.size.0 as f32 / 2.0;
                let py = (y as f32 - self.base.y * scale) * part + self.size.1 as f32 / 2.0;
                let (px, py) = self.behind(self.base, px, py);
                let c = at(&soft, wide, px / SMALL as f32, py / SMALL as f32);
                let c = [c[2], c[1], c[0]].map(|v| v as u8);
                p[..3].copy_from_slice(&theme::through_glass(c, false, dark));
            }
        });
        out
    }

    /// Paints wallpaper and window. `under`: how dark the lower edge gets, for the caption.
    pub fn paint(&mut self, shot: Shot, pane: Option<&Pane>, under: f32) {
        let mut px = take(&mut self.px);
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let unit = h / 1080.0;
        rows(&mut px, self.size.0 * 3, |row, out| {
            let y = row as f32 + 0.5;
            let shade = under * step(790.0, 985.0, y / unit);
            for (i, p) in out.chunks_exact_mut(3).enumerate() {
                let x = i as f32 + 0.5;
                let (bx, by) = self.behind(shot, x, y);
                let mut c = at(&self.wall, self.wide, bx, by);
                if let Some(pane) = pane {
                    let wx = shot.x + (x - w / 2.0) / shot.z;
                    let wy = shot.y + (y - h / 2.0 - pane.low) / shot.z;
                    c = over(c, pane, shot.z, wx, wy);
                }
                c = mix(c, [3.0, 12.0, 20.0], shade);
                // Fine steps between colors are broken up.
                let grain = ((i * 7 + row * 13) % 16) as f32 / 16.0;
                for (k, v) in p.iter_mut().zip([c[2], c[1], c[0]]) {
                    *k = (v + grain).clamp(0.0, 255.0) as u8;
                }
            }
        });
        self.px = px;
    }

    /// Lays `s` over what was painted, its upper left corner at `x` and `y`.
    pub fn lay(&mut self, s: &Sprite, (x, y): (f32, f32), alpha: f32) {
        let high = s.px.len() / 4 / s.wide;
        let (left, top) = (x.floor() as i32, y.floor() as i32);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let of = |x: i32, y: i32, c: usize| {
            let inside = x >= 0 && y >= 0 && (x as usize) < s.wide && (y as usize) < high;
            match inside {
                true => f32::from(s.px[(y as usize * s.wide + x as usize) * 4 + c]),
                false => 0.0,
            }
        };
        for sy in 0..=high as i32 {
            for sx in 0..=s.wide as i32 {
                let (px, py) = (left + sx, top + sy);
                let (w, h) = (self.size.0 as i32, self.size.1 as i32);
                if !(0..w).contains(&px) || !(0..h).contains(&py) {
                    continue;
                }
                let v: [f32; 4] = std::array::from_fn(|c| {
                    let line = |y| of(sx, y, c) * (1.0 - fx) + of(sx - 1, y, c) * fx;
                    (line(sy) * (1.0 - fy) + line(sy - 1) * fy) * alpha
                });
                if v[3] <= 0.0 {
                    continue;
                }
                let p = &mut self.px[(py * w + px) as usize * 3..][..3];
                for c in 0..3 {
                    p[c] = (f32::from(p[c]) * (1.0 - v[3] / 255.0) + v[c]).min(255.0) as u8;
                }
            }
        }
    }

    /// The ring that grows where something was clicked. `part` goes from 0 to 1.
    pub fn ring(&mut self, (x, y): (f32, f32), part: f32) {
        let unit = self.size.1 as f32 / 1080.0;
        let reach = 62.0 * unit;
        let span = |v: f32, most: usize| {
            (v - reach).max(0.0) as usize..(v + reach).clamp(0.0, most as f32) as usize
        };
        for py in span(y, self.size.1) {
            for px in span(x, self.size.0) {
                let far = (px as f32 + 0.5 - x).hypot(py as f32 + 0.5 - y);
                let off = (far - (12.0 + 44.0 * part) * unit).abs();
                let a = (1.0 - off / (3.2 * unit)).clamp(0.0, 1.0) * (1.0 - part);
                let p = &mut self.px[(py * self.size.0 + px) * 3..][..3];
                for (k, v) in p.iter_mut().zip([232.0, 236.0, 120.0]) {
                    *k = (f32::from(*k) * (1.0 - a) + v * a) as u8;
                }
            }
        }
    }

    /// The pointer with its tip at `x` and `y`. `press` from 0 to 1, `ring` how far the ring of a
    /// click has gone.
    pub fn pointer(&mut self, (x, y): (f32, f32), press: f32, alpha: f32) {
        const SHAPE: [(f32, f32); 7] = [
            (0.0, 0.0),
            (0.0, 16.6),
            (3.9, 13.1),
            (6.5, 19.1),
            (9.2, 17.9),
            (6.7, 12.1),
            (11.9, 11.9),
        ];
        let unit = self.size.1 as f32 / 1080.0;
        let size = 2.15 * unit * (1.0 - 0.12 * press);
        let reach = 60.0 * unit;
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let span = |v: f32, most: f32| {
            (v - reach).max(0.0) as usize..(v + reach).clamp(0.0, most) as usize
        };
        for py in span(y, h) {
            for px in span(x, w) {
                let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
                let far = |dx: f32, dy: f32| polygon(&SHAPE, dx / size, dy / size) * size;
                let d = far(dx, dy);
                let shadow =
                    0.38 * (1.0 - step(-6.0 * unit, 11.0 * unit, far(dx, dy - 5.0 * unit)));
                let p = &mut self.px[(py * self.size.0 + px) * 3..][..3];
                let mut lay = |c: Rgb, a: f32| {
                    for (k, v) in p.iter_mut().zip([c[2], c[1], c[0]]) {
                        *k = (f32::from(*k) * (1.0 - a) + v * a) as u8;
                    }
                };
                lay([0.0; 3], shadow * alpha);
                lay(
                    [22.0, 26.0, 34.0],
                    (0.5 - (d - 1.7 * unit)).clamp(0.0, 1.0) * alpha,
                );
                lay([252.0; 3], (0.5 - d).clamp(0.0, 1.0) * alpha);
            }
        }
    }
}

/// How far a point is outside of `shape`, or inside if negative.
fn polygon(shape: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let (mut near, mut inside) = (f32::MAX, false);
    for (i, a) in shape.iter().enumerate() {
        let b = shape[(i + 1) % shape.len()];
        let (ex, ey, px, py) = (b.0 - a.0, b.1 - a.1, x - a.0, y - a.1);
        let along = ((px * ex + py * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        near = near.min((px - ex * along).hypot(py - ey * along));
        inside ^= (a.1 > y) != (b.1 > y) && px < ex * py / ey;
    }
    if inside {
        -near
    } else {
        near
    }
}

/// The window with its shadow over `c`, at the point `x`, `y` in its DIPs.
fn over(mut c: Rgb, pane: &Pane, z: f32, x: f32, y: f32) -> Rgb {
    const ROUND: f32 = 9.0;
    let (w, h) = pane.size;
    let edge = |x: f32, y: f32, round: f32| {
        let (dx, dy) = (
            (x - w / 2.0).abs() - w / 2.0 + round,
            (y - h / 2.0).abs() - h / 2.0 + round,
        );
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - round
    };
    let d = edge(x, y, ROUND) * z;
    if d > -1.0 {
        let wide = 1.0 - step(-34.0, 52.0, edge(x, y - 16.0, 30.0));
        let tight = 1.0 - step(-5.0, 8.0, edge(x, y - 2.0, ROUND));
        c = mix(
            c,
            [0.0, 4.0, 10.0],
            (0.62 * wide).max(0.34 * tight) * pane.alpha,
        );
    }
    let cover = (0.5 - d).clamp(0.0, 1.0) * pane.alpha;
    if cover <= 0.0 {
        return c;
    }
    // The mean of all its pixels that fall on this one of the picture.
    let taps = (pane.scale / z).ceil().clamp(1.0, 4.0) as i32;
    let high = pane.px.len() / 4 / pane.wide;
    let mut sum = Rgb::default();
    for ty in 0..taps {
        for tx in 0..taps {
            let part = |t: i32| ((t as f32 + 0.5) / taps as f32 - 0.5) / z;
            let sx = ((x + part(tx)) * pane.scale - 0.5).clamp(0.0, pane.wide as f32 - 1.001);
            let sy = ((y + part(ty)) * pane.scale - 0.5).clamp(0.0, high as f32 - 1.001);
            let i = (sy as usize * pane.wide + sx as usize) * 4;
            let (fx, fy) = (sx.fract(), sy.fract());
            for (k, s) in sum.iter_mut().enumerate() {
                let of = |i: usize| f32::from(pane.px[i + 2 - k]);
                let line = |i: usize| of(i) * (1.0 - fx) + of(i + 4) * fx;
                *s += line(i) * (1.0 - fy) + line(i + pane.wide * 4) * fy;
            }
        }
    }
    let mut own = sum.map(|v| v / (taps * taps) as f32);
    own = mix(own, [220.0, 244.0, 246.0], 0.26 * (d + 1.6).clamp(0.0, 1.0));
    mix(c, own, cover)
}

/// Text in white, as high as its line.
pub fn words(text: &str, size: f32, weight: u16, color: Color) -> Sprite {
    let zoom = size / 40.0;
    let dpi = 96.0 * zoom;
    let mut g = Gfx::offscreen_clear(16, 16, dpi).expect("gfx");
    let f = font(40, weight);
    let wide = (g.text_width(text, f).ceil() + 4.0) * zoom;
    let mut g = Gfx::offscreen_clear(wide as u32, (56.0 * zoom) as u32, dpi).expect("gfx");
    g.begin(Color(0));
    g.text(
        text,
        rect(2.0, 0.0, wide / zoom, 56.0),
        f,
        color,
        Align::Left,
    );
    assert!(!g.end());
    Sprite {
        px: g.drawn().to_vec(),
        wide: wide as usize,
    }
}

/// The icon of the program, as in its title bar.
pub fn logo(px: u32, t: &Theme) -> Sprite {
    let mut g = Gfx::offscreen_clear(px, px, 96.0 * px as f32 / 18.0).expect("gfx");
    g.begin(Color(0));
    g.rrect(rect(0.0, 0.0, 18.0, 18.0), 5.0, Some(t.accent), None);
    g.icon("pulse", rect(2.0, 2.0, 14.0, 14.0), t.on_accent);
    assert!(!g.end());
    Sprite {
        px: g.drawn().to_vec(),
        wide: px as usize,
    }
}
