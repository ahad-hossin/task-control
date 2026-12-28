//! The canvas of the browser in place of Direct2D. The list of what is drawn, what of it is new, and
//! every size are the app's own code from `src/ui/gfx.rs`; only `draw_op`, the pictures and the
//! measuring of text ask the page.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::mem::{replace, take};

use windows::core::Result;
use windows::Win32::Foundation::{HWND, RECT};

use crate::ui::icons::{self, Seg, ICONS};
use crate::ui::theme::{self, Color};

#[link(wasm_import_module = "canvas")]
extern "C" {
    /// What follows is drawn there: 0 is the window, others are pictures of that size.
    fn target(id: u32, w: u32, h: u32);
    /// Until `part_end`, only these pixels change. They are cleared first.
    fn part(x: f32, y: f32, w: f32, h: f32, back: u32);
    fn part_end();
    /// Each thing: its transform (scale, x, y), its clip in pixels, and how opaque it is.
    fn item(zoom: f32, x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, alpha: f32);
    fn round(x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32, width: f32);
    fn shaded(x: f32, y: f32, w: f32, h: f32, radius: f32, a: u32, b: u32, c: u32, d: u32);
    fn line(x0: f32, y0: f32, x1: f32, y1: f32, color: u32, width: f32, dotted: u32);
    /// `stops` holds position and color by turns, one stop for a plain color. Filled at width 0.
    fn path(p: *const f32, n: usize, stops: *const u32, m: usize, y0: f32, y1: f32, width: f32);
    /// Icon number, SVG path data on first use, with line width, fill and even-odd for each path.
    fn has_icon(index: usize) -> u32;
    fn new_icon(index: usize, d: *const u8, len: usize, width: f32, fill: u32, even: u32);
    fn icon(index: usize, x: f32, y: f32, scale: f32, color: u32);
    fn text(s: *const u16, n: usize, x: f32, y: f32, w: f32, h: f32, size: f32, weight: u32, color: u32, align: u32);
    fn text_width(s: *const u16, n: usize, size: f32, weight: u32) -> f32;
    /// Height of wrapped text, which is drawn unless `color` is 0.
    fn lines(s: *const u16, n: usize, x: f32, y: f32, w: f32, size: f32, weight: u32, line: f32, base: f32, color: u32) -> f32;
    /// Makes the picture `id` of premultiplied pixels, blue first, or forgets it.
    fn picture(id: u32, p: *const u8, w: u32, h: u32);
    fn forget(id: u32);
    /// The pixels of the target `id`, in the same way.
    fn read(id: u32, p: *mut u8, w: u32, h: u32);
    /// A piece of a picture. `smooth` when it is not to be seen as squares.
    fn bitmap(id: u32, sx: f32, sy: f32, sw: f32, sh: f32, x: f32, y: f32, w: f32, h: f32, smooth: u32);
    /// A rounded box filled with a picture that lies at (0, 0) of the window, `size` DIPs a pixel.
    fn glass(id: u32, x: f32, y: f32, w: f32, h: f32, radius: f32, size: f32);
}

/// A picture the page keeps, until the last who uses it lets go.
#[derive(Clone, PartialEq)]
struct Picture(std::rc::Rc<Held>);
#[derive(PartialEq)]
struct Held(u32, u32);

impl Picture {
    fn new(bgra: &[u8], w: u32, h: u32) -> Picture {
        assert_eq!(bgra.len(), w as usize * h as usize * 4);
        let id = fresh();
        // SAFETY: the page copies the pixels, whose number was looked at above.
        unsafe { picture(id, bgra.as_ptr(), w, h) };
        Picture(std::rc::Rc::new(Held(id, w)))
    }
    fn id(&self) -> u32 {
        self.0 .0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: plain call.
        unsafe { forget(self.0) };
    }
}

/// Numbers for pictures and targets. 0 is the window.
fn fresh() -> u32 {
    thread_local!(static LAST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    LAST.set(LAST.get() + 1);
    LAST.get()
}

/// Text longer than this is cut before layout, so a huge string cannot stall a paint.
const MAX_TEXT_CHARS: usize = 512;
/// The same for `Gfx::paragraph`.
const MAX_PARAGRAPH_CHARS: usize = 4096;
/// Largest bitmap side `Gfx::bitmap` accepts.
const MAX_BITMAP_PX: u32 = 1024;
/// Most bitmaps kept, more than are in view at once.
const MAX_BITMAPS: usize = 128;
/// The blurred picture behind glass is this many times smaller than the window, each way.
const COARSE: u32 = 8;
/// Parts of the window closer together than this many pixels of nothing new are drawn as one.
const SLACK: i64 = 6000;
/// Most parts of the window in one frame.
const MAX_PARTS: usize = 12;
/// How many things may have come or gone between two that stayed.
const REACH: usize = 32;
/// Most widths and heights of text kept, 16 bytes each.
const MAX_WIDTHS: usize = 4096;
/// Coordinates are clamped to this, far outside any window.
const MAX_COORD: f32 = 1.0e6;

/// Rectangle in DIPs.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// Finite, with a positive size.
    fn drawable(self) -> bool {
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite())
            && self.w > 0.0
            && self.h > 0.0
    }

    /// With `d` more on each side.
    fn grown(self, d: f32) -> Rect {
        Rect {
            x: self.x - d,
            y: self.y - d,
            w: (self.w + 2.0 * d).max(0.0),
            h: (self.h + 2.0 * d).max(0.0),
        }
    }
}

/// Text size in px (12, 13 or 14) and weight (400, 500 or 700).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Font {
    pub size: u8,
    pub weight: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// The color of a line or area.
#[derive(Clone, PartialEq)]
enum Ink {
    Flat(Color),
    /// Stops from 0 at the first number to 1 at the second.
    Fade(Box<[(f32, Color)]>, f32, f32),
}

/// One thing to draw, as the caller of `Gfx` said it.
#[derive(Clone, PartialEq)]
enum Op {
    Glass(Rect, f32, Picture),
    /// Its picture, and the pixels of its corner with the reach, and of the reach.
    Shadow(Rect, Picture, f32, f32),
    Shaded(Rect, f32, (Color, Color), (Color, Color)),
    Text(Box<[u16]>, Rect, Font, Color, Align),
    Paragraph(Box<[u16]>, (f32, f32), f32, Font, Color),
    /// With the width of its line, or filled.
    Round(Rect, f32, Color, Option<f32>),
    Line((f32, f32), (f32, f32), Color, f32, bool),
    /// With the width of its line, or closed and filled.
    Path(Box<[(f32, f32)]>, Ink, Option<f32>),
    /// Index in `ICONS`, its left upper corner and size.
    Icon(usize, (f32, f32), f32, Color),
    Bitmap(Picture, Rect),
}

/// An `Op` and all that says how it looks. Two that are equal look the same.
#[derive(Clone, PartialEq)]
struct Item {
    /// The pixels it may touch.
    bounds: RECT,
    /// How large, and how far from its place: see `Gfx::way`.
    way: (f32, f32, f32),
    alpha: f32,
    /// In DIPs of the window: left, top, right, bottom.
    clip: [f32; 4],
    /// Pixels it covers so that nothing under it is seen, when these are many.
    covers: Option<RECT>,
    op: Op,
}

/// See `Gfx` of the app: the caller says the whole window each time, and only what looks different is
/// drawn.
pub struct Gfx {
    items: Vec<Item>,
    back: Color,
    old: Vec<Item>,
    same: usize,
    whole: bool,
    top: Option<usize>,
    glass: [Option<Picture>; 2],
    shadows: HashMap<(u32, u32, u32), Picture>,
    bitmaps: HashMap<u32, (Picture, u32)>,
    widths: HashMap<u64, f32>,
    /// What is drawn in.
    to: u32,
    size: (u32, u32),
    dpi: f32,
    shift: (f32, f32),
    alpha: f32,
    zoom: (f32, (f32, f32)),
    frosted: Option<usize>,
    drawing: bool,
    clips: Vec<[f32; 4]>,
}

impl Drop for Gfx {
    fn drop(&mut self) {
        if self.to != 0 {
            // SAFETY: plain call.
            unsafe { forget(self.to) };
        }
    }
}

fn sane_dpi(dpi: f32) -> f32 {
    if dpi.is_finite() && dpi >= 24.0 {
        dpi.min(960.0)
    } else {
        96.0
    }
}

fn finite(p: (f32, f32)) -> bool {
    p.0.is_finite() && p.1.is_finite()
}

fn clamp_coord(v: f32) -> f32 {
    v.clamp(-MAX_COORD, MAX_COORD)
}

impl Gfx {
    pub fn new(_: HWND, dpi: f32) -> Result<Gfx> {
        Ok(Gfx::build(0, (1, 1), dpi))
    }

    pub fn layered(_: HWND, _: HWND, dpi: f32) -> Result<Gfx> {
        Ok(Gfx::build(0, (1, 1), dpi))
    }

    /// Draws into a picture instead of the window. `w` and `h` are in pixels.
    pub fn offscreen_clear(w: u32, h: u32, dpi: f32) -> Result<Gfx> {
        Ok(Gfx::build(fresh(), (w, h), dpi))
    }

    fn build(to: u32, size: (u32, u32), dpi: f32) -> Gfx {
        Gfx {
            items: Vec::new(),
            back: Color(0),
            old: Vec::new(),
            same: 0,
            whole: true,
            top: None,
            glass: [None, None],
            shadows: HashMap::new(),
            bitmaps: HashMap::new(),
            widths: HashMap::new(),
            to,
            size,
            dpi: sane_dpi(dpi),
            shift: (0.0, 0.0),
            alpha: 1.0,
            zoom: (1.0, (0.0, 0.0)),
            frosted: None,
            drawing: false,
            clips: Vec::new(),
        }
    }

    /// What was drawn, 4 bytes a pixel, premultiplied, blue first. Call after `end`.
    pub fn drawn(&self) -> Vec<u8> {
        self.pixels(self.to, self.size)
    }

    fn pixels(&self, of: u32, (w, h): (u32, u32)) -> Vec<u8> {
        let mut out = vec![0; w as usize * h as usize * 4];
        // SAFETY: `out` has room for that many pixels.
        unsafe { read(of, out.as_mut_ptr(), w, h) };
        out
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        let size = (width_px.max(1), height_px.max(1));
        if size != self.size {
            self.size = size;
            self.forget();
            self.glass = [None, None];
        }
    }

    pub fn set_dpi(&mut self, dpi: f32) {
        self.dpi = sane_dpi(dpi);
        self.forget();
        self.glass = [None, None];
        self.shadows.clear();
        self.bitmaps.clear();
    }

    pub fn tick(&mut self) {}
    pub fn rest(&mut self) {}

    /// The next frame is drawn as a whole, for a window that may have lost what it showed.
    pub fn forget(&mut self) {
        self.whole = true;
        self.top = None;
    }

    /// Pixels per DIP: 1 at 100%, 1.5 at 150%. Always finite and above zero.
    pub fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Draws what follows `shift` DIPs away from where it says and `alpha` opaque, for what is on
    /// its way there. `((0.0, 0.0), 1.0)` is the normal state.
    pub fn moved(&mut self, shift: (f32, f32), alpha: f32) {
        self.zoom = (1.0, (0.0, 0.0));
        self.place(shift, alpha);
    }

    /// The same for what grows to its size from `point`, which stays where it is.
    pub fn grown(&mut self, point: (f32, f32), zoom: f32, alpha: f32) {
        self.zoom = (zoom.max(0.01), point);
        self.place((0.0, 0.0), alpha);
    }

    /// Runs `draw` with what it draws `shift` further away and `alpha` as opaque as it would be, on
    /// top of `moved`: for what moves inside something that can move itself.
    pub fn aside(&mut self, shift: (f32, f32), alpha: f32, draw: impl FnOnce(&mut Gfx)) {
        let (at, was) = (self.shift, self.alpha);
        self.place(
            (at.0 + shift.0, at.1 + shift.1),
            was * alpha.clamp(0.0, 1.0),
        );
        draw(self);
        self.place(at, was);
    }

    fn place(&mut self, shift: (f32, f32), alpha: f32) {
        self.shift = shift;
        self.alpha = alpha.clamp(0.0, 1.0);
    }

    /// Keeps a blurred copy of what `draw` draws, for `glass` at that depth. Draws nothing on
    /// screen. Not between `begin` and `end`.
    pub fn snapshot(&mut self, depth: usize, dark: bool, draw: impl FnOnce(&mut Gfx)) {
        self.glass[depth] = None;
        if !self.drawing {
            // Without it the surfaces in front are solid.
            self.glass[depth] = Some(self.blurred(dark, draw));
        }
    }

    fn blurred(&mut self, dark: bool, draw: impl FnOnce(&mut Gfx)) -> Picture {
        let (w, h) = (self.size.0.div_ceil(COARSE), self.size.1.div_ceil(COARSE));
        // What the window shows stays as it is.
        let (shown, back, top) = (take(&mut self.items), self.back, self.top);
        self.drawing = true;
        draw(self);
        self.drawing = false;
        self.clips.clear();
        let items = replace(&mut self.items, shown);
        let ground = replace(&mut self.back, back);
        self.top = top;
        let all = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        let id = fresh();
        // SAFETY: plain calls.
        unsafe { target(id, w, h) };
        self.draw_part(&items, ground, &all, COARSE as i32);
        let mut out = self.pixels(id, (w, h));
        // SAFETY: as above.
        unsafe { forget(id) };
        // Three boxes of this radius are close to a Gaussian blur of 20 DIPs.
        let sigma = 20.0 * self.scale() / COARSE as f32;
        let radius = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round() as usize;
        blur(&mut out, w as usize, h as usize, radius.max(1));
        for p in out.chunks_exact_mut(4) {
            let [b, g, r] = theme::through_glass([p[0], p[1], p[2]], false, dark);
            p.copy_from_slice(&[b, g, r, 0xFF]);
        }
        Picture::new(&out, w, h)
    }

    pub fn has_glass(&self, depth: usize) -> bool {
        self.glass[depth].is_some()
    }

    /// Frees the pictures made by `snapshot`, from `depth` on.
    pub fn drop_glass(&mut self, depth: usize) {
        self.glass[depth..].fill(None);
    }

    /// Which picture lies behind what is drawn next; `None` around everything that is not in
    /// front.
    pub fn frost(&mut self, depth: Option<usize>) {
        self.frosted = depth;
    }

    /// Fills `r` with the blurred picture behind it. False, with nothing drawn, when there is
    /// none: then the surface has to be solid.
    pub fn glass(&mut self, r: Rect, radius: f32) -> bool {
        let picture = self.frosted.and_then(|depth| self.glass[depth].clone());
        let Some(picture) = picture.filter(|_| self.drawing && r.drawable()) else {
            return false;
        };
        self.add(Op::Glass(r, radius, picture), r);
        true
    }

    /// Darkens the whole window, wherever what is in front has got to.
    pub fn dim(&mut self) {
        let size = |px: u32| px as f32 / self.scale();
        let all = Rect {
            w: size(self.size.0),
            h: size(self.size.1),
            ..Rect::default()
        };
        let zoom = replace(&mut self.zoom, (1.0, (0.0, 0.0)));
        self.rrect(all, 0.0, Some(Color(0x5A00_0000)), None);
        self.zoom = zoom;
    }

    /// The shadow around `r`: a wide soft one and a tight one close to the edge, a little lower
    /// than `r`. What lies under `r` itself is not to be seen and may be left out.
    pub fn shadow(&mut self, r: Rect, radius: f32, reach: f32, strength: f32) {
        if !self.drawing || !r.drawable() || !radius.is_finite() {
            return;
        }
        let low = (reach * 0.18).round().max(3.0);
        let scale = self.scale();
        let reach = (reach * scale).floor();
        let corner = (radius * scale).round().clamp(0.0, 64.0 * scale);
        let side = 2 * (reach + corner) as u32 + 2;
        let key = (corner as u32, reach as u32, (strength * 100.0) as u32);
        if !self.shadows.contains_key(&key) {
            let pixels = shadow_pixels(side, reach, corner, strength);
            let made = Picture::new(&pixels, side, side);
            self.shadows.insert(key, made);
        }
        let r = Rect { y: r.y + low, ..r };
        let op = Op::Shadow(r, self.shadows[&key].clone(), reach + corner, reach);
        self.add(op, r.grown(reach / scale + 1.0));
    }

    /// A rounded rectangle filled from `fill.0` at the top to `fill.1` at the bottom, with an edge
    /// one DIP wide inside of it, colored the same way.
    pub fn shaded(&mut self, r: Rect, radius: f32, fill: (Color, Color), edge: (Color, Color)) {
        if r.drawable() && radius.is_finite() {
            self.add(Op::Shaded(r, radius, fill, edge), r);
        }
    }

    pub fn begin(&mut self, background: Color) {
        self.moved((0.0, 0.0), 1.0);
        self.frosted = None;
        self.top = None;
        if self.drawing {
            self.items.clear();
        } else {
            self.old = take(&mut self.items);
            self.same = 0;
        }
        self.drawing = true;
        self.whole |= self.back != background;
        self.back = background;
    }

    /// The whole target in pixels.
    fn bounds(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.size.0.min(i32::MAX as u32) as i32,
            bottom: self.size.1.min(i32::MAX as u32) as i32,
        }
    }

    fn clip(&self) -> [f32; 4] {
        let all = [-MAX_COORD, -MAX_COORD, MAX_COORD, MAX_COORD];
        self.clips.last().copied().unwrap_or(all)
    }

    /// `r` as it is moved and grown now, inside the clip, in DIPs of the window.
    fn placed(&self, r: Rect) -> [f32; 4] {
        let ((zoom, dx, dy), clip) = (self.way(), self.clip());
        [
            (r.x * zoom + dx).max(clip[0]),
            (r.y * zoom + dy).max(clip[1]),
            ((r.x + r.w) * zoom + dx).min(clip[2]),
            ((r.y + r.h) * zoom + dy).min(clip[3]),
        ]
    }

    /// Writes down `op`, which touches nothing outside `r`.
    fn add(&mut self, op: Op, r: Rect) {
        if !self.drawing || self.alpha <= 0.0 {
            return;
        }
        let (all, scale) = (self.bounds(), self.scale());
        let r = self.placed(r).map(|v| v * scale);
        // Halves of pixels, and one more for what is rounded.
        let bounds = RECT {
            left: ((r[0] - 1.0).floor() as i32).max(0),
            top: ((r[1] - 1.0).floor() as i32).max(0),
            right: ((r[2] + 1.0).ceil() as i32).min(all.right),
            bottom: ((r[3] + 1.0).ceil() as i32).min(all.bottom),
        };
        let inside = r[0] < r[2] && r[1] < r[3];
        if !inside || area(&bounds) == 0 {
            return;
        }
        let solid = |c: Color| c.0 >> 24 == 0xFF;
        let covers = match &op {
            Op::Glass(r, radius, _) => Some((*r, *radius)),
            Op::Round(r, radius, c, None) if solid(*c) => Some((*r, *radius)),
            Op::Shaded(r, radius, c, _) if solid(c.0) && solid(c.1) => Some((*r, *radius)),
            _ => None,
        };
        let covers = covers.filter(|_| self.alpha == 1.0).map(|(r, radius)| {
            // What lies inside its corners, in whole pixels.
            let r = self.placed(r.grown(-0.3 * radius)).map(|v| v * scale);
            RECT {
                left: (r[0] + 1.0).ceil() as i32,
                top: (r[1] + 1.0).ceil() as i32,
                right: (r[2] - 1.0).floor() as i32,
                bottom: (r[3] - 1.0).floor() as i32,
            }
        });
        self.items.push(Item {
            bounds,
            way: self.way(),
            alpha: self.alpha,
            clip: self.clip(),
            covers: covers.filter(|r| area(r) > 10_000),
            op,
        });
    }

    /// Says whether what follows is the top layer, which `begin_over` can take off again.
    pub fn keep(&mut self, top: bool) {
        self.top = top.then_some(self.items.len());
    }

    /// Starts a frame that has all of the last one but its top layer. False, with nothing started,
    /// when that had none.
    pub fn begin_over(&mut self) -> bool {
        let Some(top) = self.top.filter(|_| !self.drawing) else {
            return false;
        };
        self.moved((0.0, 0.0), 1.0);
        self.frosted = None;
        self.old = self.items.split_off(top);
        self.same = top;
        self.drawing = true;
        true
    }

    /// Draws what has changed. Nothing here can fail for good.
    pub fn end(&mut self) -> bool {
        if !take(&mut self.drawing) {
            return false;
        }
        self.clips.clear();
        let old = take(&mut self.old);
        let parts = match self.whole {
            true => vec![self.bounds()],
            false => merged(changed(&old, &self.items[self.same..]), self.bounds()),
        };
        drop(old);
        if !parts.is_empty() {
            // SAFETY: plain call.
            unsafe { target(self.to, self.size.0, self.size.1) };
            let items = take(&mut self.items);
            for part in &parts {
                self.draw_part(&items, self.back, part, 1);
            }
            self.items = items;
        }
        self.whole = false;
        false
    }

    /// Draws the pixels `r` of the picture. With `coarse` above 1 everything, also `r`, is that many
    /// times smaller.
    fn draw_part(&mut self, items: &[Item], back: Color, r: &RECT, coarse: i32) {
        let scale = self.scale() / coarse as f32;
        let place = [r.left, r.top, r.right - r.left, r.bottom - r.top].map(|v| v as f32);
        // SAFETY: plain calls; what is pointed to outlives them.
        unsafe { part(place[0], place[1], place[2], place[3], back.0) };
        let seen = RECT {
            left: r.left * coarse,
            top: r.top * coarse,
            right: r.right * coarse,
            bottom: r.bottom * coarse,
        };
        let covers = items.iter().enumerate().filter(|_| coarse == 1);
        let covers = covers.filter_map(|(i, item)| Some((i, item.covers?)));
        let covers: Vec<(usize, RECT)> = covers.filter(|c| meet(&c.1, &seen).is_some()).collect();
        for (i, of) in items.iter().enumerate() {
            let Some(part) = meet(&of.bounds, &seen) else {
                continue;
            };
            let hidden = |c: &(usize, RECT)| c.0 > i && meet(&c.1, &part) == Some(part);
            if covers.iter().any(hidden) {
                continue;
            }
            let (zoom, x, y) = of.way;
            // Clips lie on whole pixels, as Direct2D has them without smooth edges.
            let [l, t, r, b] = of.clip.map(|v| (v * scale).round());
            // SAFETY: as above.
            unsafe {
                item(zoom * scale, x * scale, y * scale, l, t, r, b, of.alpha);
                self.draw_op(of);
            }
        }
        // SAFETY: as above.
        unsafe { part_end() };
    }

    /// Draws `of`, moved and clipped already.
    ///
    /// # Safety
    /// Between `part` and `part_end`. Everything pointed to is a local or lives in `of`.
    unsafe fn draw_op(&self, of: &Item) {
        let scale = self.scale();
        match &of.op {
            Op::Glass(r, radius, picture) => {
                glass(picture.id(), r.x, r.y, r.w, r.h, *radius, COARSE as f32 / scale);
            }
            Op::Shadow(r, picture, part, reach) => {
                // Nine parts: the corners as they are, what lies between them stretched.
                let side = picture.0 .1 as f32;
                let from = [0.0, *part, side - part, side];
                let (out, part) = (reach / scale, part / scale);
                let snap = |v: f32| (v * scale).round() / scale;
                let ends = |a: f32, len: f32| {
                    let (a, b) = (snap(a) - out, snap(a + len) + out);
                    let part = part.min((b - a) / 2.0);
                    [a, a + part, b - part, b]
                };
                let (xs, ys) = (ends(r.x, r.w), ends(r.y, r.h));
                for (i, j) in (0..9).map(|n| (n % 3, n / 3)).filter(|n| *n != (1, 1)) {
                    let (x, y, w, h) = (xs[i], ys[j], xs[i + 1] - xs[i], ys[j + 1] - ys[j]);
                    let (sw, sh) = (from[i + 1] - from[i], from[j + 1] - from[j]);
                    if w > 0.0 && h > 0.0 {
                        bitmap(picture.id(), from[i], from[j], sw, sh, x, y, w, h, 0);
                    }
                }
            }
            Op::Shaded(r, radius, fill, edge) => {
                let [a, b, c, d] = [fill.0, fill.1, edge.0, edge.1].map(|c| c.0);
                shaded(r.x, r.y, r.w, r.h, *radius, a, b, c, d);
            }
            Op::Text(s, r, font, color, align) => {
                let (size, weight) = (f32::from(font.size), u32::from(font.weight));
                let align = *align as u32;
                text(s.as_ptr(), s.len(), r.x, r.y, r.w, r.h, size, weight, color.0, align);
            }
            Op::Paragraph(s, at, w, font, color) => {
                self.lines(s, *at, *w, *font, color.0);
            }
            Op::Round(r, radius, color, width) => {
                round(r.x, r.y, r.w, r.h, *radius, color.0, width.unwrap_or(0.0));
            }
            Op::Line(a, b, color, width, dotted) => {
                line(a.0, a.1, b.0, b.1, color.0, *width, u32::from(*dotted));
            }
            Op::Path(pts, ink, width) => {
                let pts = pts.iter().filter(|p| finite(**p));
                let pts: Vec<f32> = pts.flat_map(|p| [clamp_coord(p.0), clamp_coord(p.1)]).collect();
                let (stops, y0, y1) = match ink {
                    Ink::Flat(c) => (vec![0, c.0], 0.0, 1.0),
                    Ink::Fade(stops, y0, y1) => {
                        let bad = stops.is_empty() || stops.iter().any(|s| !s.0.is_finite());
                        if bad || !y0.is_finite() || !y1.is_finite() || y0 >= y1 {
                            return;
                        }
                        let of = |s: &(f32, Color)| [s.0.clamp(0.0, 1.0).to_bits(), s.1 .0];
                        let ends = (clamp_coord(*y0), clamp_coord(*y1));
                        (stops.iter().flat_map(of).collect::<Vec<_>>(), ends.0, ends.1)
                    }
                };
                if pts.len() >= 4 {
                    let (p, s) = (pts.as_ptr(), stops.as_ptr());
                    path(p, pts.len() / 2, s, stops.len() / 2, y0, y1, width.unwrap_or(0.0));
                }
            }
            Op::Icon(index, (x, y), size, color) => {
                if has_icon(*index) == 0 {
                    let Ok(icon) = icons::parse(ICONS[*index].1) else {
                        return;
                    };
                    for p in &icon.paths {
                        let d = svg(&p.segs);
                        let (fill, even) = (u32::from(p.fill), u32::from(p.even_odd));
                        new_icon(*index, d.as_ptr(), d.len(), p.stroke.unwrap_or(0.0), fill, even);
                    }
                }
                // Every icon in use has a space of 24.
                icon(*index, *x, *y, size / 24.0, color.0);
            }
            Op::Bitmap(picture, r) => {
                let side = picture.0 .1 as f32;
                bitmap(picture.id(), 0.0, 0.0, side, side, r.x, r.y, r.w, r.h, 1);
            }
        }
    }

    /// Limits drawing to `r` until the matching `pop_clip`. An unusable `r` hides everything.
    pub fn push_clip(&mut self, r: Rect) {
        if self.drawing {
            let r = if r.drawable() { r } else { Rect::default() };
            self.clips.push(self.placed(r));
        }
    }

    /// Does nothing without a matching `push_clip`. `end` pops what is left.
    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    /// One line, centered vertically in `r`, clipped to it, ending in an ellipsis when too long.
    /// Characters outside Roboto come from Windows fonts.
    pub fn text(&mut self, s: &str, r: Rect, font: Font, color: Color, align: Align) {
        if self.drawing && !s.is_empty() && r.drawable() {
            self.add(Op::Text(utf16(s).into(), r, font, color, align), r);
        }
    }

    /// `text` at the right of `r`. Returns the width of what is seen of it.
    pub fn text_right(&mut self, s: &str, r: Rect, font: Font, color: Color) -> f32 {
        if !self.drawing || s.is_empty() || !r.drawable() {
            return 0.0;
        }
        self.text(s, r, font, color, Align::Right);
        self.text_width(s, font).min(r.w)
    }

    /// Width in DIPs of `s` on one line, untrimmed. 0 when it cannot be measured.
    pub fn text_width(&mut self, s: &str, font: Font) -> f32 {
        self.measured((s, font, 0), |_| {
            let s = utf16(s);
            let (size, weight) = (f32::from(font.size), u32::from(font.weight));
            // SAFETY: the text outlives the call.
            Some(unsafe { text_width(s.as_ptr(), s.len(), size, weight) })
        })
    }

    /// What `measure` says about `of`, or said last time.
    fn measured(&mut self, of: impl Hash, measure: impl FnOnce(&mut Gfx) -> Option<f32>) -> f32 {
        let mut key = DefaultHasher::new();
        of.hash(&mut key);
        let key = key.finish();
        if let Some(size) = self.widths.get(&key) {
            return *size;
        }
        let size = measure(self).filter(|v| v.is_finite());
        let size = size.map_or(0.0, |v| v.max(0.0));
        if self.widths.len() >= MAX_WIDTHS {
            self.widths.clear();
        }
        self.widths.insert(key, size);
        size
    }

    /// Text of any length, wrapped at `w`, with `\n` as a new line. Returns its height; with `None`
    /// as the color it is only measured. Words longer than a line, such as paths, are broken.
    pub fn paragraph(
        &mut self,
        s: &str,
        (x, y): (f32, f32),
        w: f32,
        font: Font,
        color: Option<Color>,
    ) -> f32 {
        if s.is_empty() || !finite((x, y)) || !w.is_finite() || w < 1.0 {
            return 0.0;
        }
        let text: String = s.chars().take(MAX_PARAGRAPH_CHARS).collect();
        let lines = text.lines().map(utf16_line);
        let text: Vec<u16> = lines.collect::<Vec<_>>().join(&u16::from(b'\n'));
        let height = self.measured((&text, font, w.to_bits()), |g| {
            Some(g.lines(&text, (0.0, 0.0), w, font, 0))
        });
        if let Some(color) = color {
            let r = Rect { x, y, w, h: height };
            let op = Op::Paragraph(text.into(), (x, y), w, font, color);
            self.add(op, r.grown(f32::from(font.size)));
        }
        height
    }

    fn lines(&self, s: &[u16], (x, y): (f32, f32), w: f32, font: Font, color: u32) -> f32 {
        // As the descriptions in the panels.
        let line = (f32::from(font.size) * 1.4).round();
        let base = (line * 0.75).round();
        let (size, weight) = (f32::from(font.size), u32::from(font.weight));
        // SAFETY: the text outlives the call.
        unsafe { lines(s.as_ptr(), s.len(), x, y, w, size, weight, line, base, color) }
    }

    /// Rounded rectangle. `stroke` is color and width.
    pub fn rrect(
        &mut self,
        r: Rect,
        radius: f32,
        fill: Option<Color>,
        stroke: Option<(Color, f32)>,
    ) {
        if !self.drawing || !r.drawable() {
            return;
        }
        let radius = if radius.is_finite() {
            radius.clamp(0.0, r.w.min(r.h) / 2.0)
        } else {
            0.0
        };
        if let Some(color) = fill {
            self.add(Op::Round(r, radius, color, None), r);
        }
        if let Some((color, width)) = stroke.filter(|s| s.1.is_finite() && s.1 > 0.0) {
            self.add(Op::Round(r, radius, color, Some(width)), r.grown(width));
        }
    }

    pub fn line(
        &mut self,
        from: (f32, f32),
        to: (f32, f32),
        color: Color,
        width: f32,
        dotted: bool,
    ) {
        if !self.drawing || !finite(from) || !finite(to) || !width.is_finite() || width <= 0.0 {
            return;
        }
        let at = |p: (f32, f32)| (clamp_coord(p.0), clamp_coord(p.1));
        let (from, to) = (at(from), at(to));
        let r = around(&[from, to]).grown(width);
        self.add(Op::Line(from, to, color, width, dotted), r);
    }

    /// Open line through `pts` with round joins and ends. Non-finite points are skipped.
    pub fn polyline(&mut self, pts: &[(f32, f32)], color: Color, width: f32) {
        if width.is_finite() && width > 0.0 {
            self.shape(pts, Ink::Flat(color), Some(width));
        }
    }

    fn shape(&mut self, pts: &[(f32, f32)], ink: Ink, width: Option<f32>) {
        let r = around(pts).grown(width.unwrap_or(0.5));
        if self.drawing && r.drawable() {
            self.add(Op::Path(pts.into(), ink, width), r);
        }
    }

    /// Draws the icon named in `icons::ICONS` into the square at `r`.
    pub fn icon(&mut self, name: &str, r: Rect, color: Color) {
        if !self.drawing || !r.drawable() {
            return;
        }
        let Some(index) = ICONS.iter().position(|(n, _)| *n == name) else {
            return;
        };
        let size = r.w.min(r.h).min(MAX_COORD);
        let at = (r.x + (r.w - size) / 2.0, r.y + (r.h - size) / 2.0);
        self.push_clip(r);
        self.add(Op::Icon(index, at, size, color), r);
        self.pop_clip();
    }

    /// Draws premultiplied BGRA pixels, `px * px * 4` bytes, cached under `key`.
    ///
    /// The pixels are read only when `key` is new or its size changed.
    pub fn bitmap(&mut self, key: u32, bgra: &[u8], px: u32, r: Rect) {
        if !self.drawing || !r.drawable() || px == 0 || px > MAX_BITMAP_PX {
            return;
        }
        if self.bitmaps.get(&key).map(|(_, side)| *side) != Some(px) {
            if bgra.len() != (px as usize) * (px as usize) * 4 {
                return;
            }
            let bitmap = Picture::new(bgra, px, px);
            if self.bitmaps.len() >= MAX_BITMAPS {
                self.bitmaps.clear(); // those in use are made again at their next draw
            }
            self.bitmaps.insert(key, (bitmap, px));
        }
        let picture = self.bitmaps[&key].0.clone();
        self.add(Op::Bitmap(picture, r), r);
    }

    /// Fills the closed outline `pts` with a vertical gradient.
    ///
    /// `top` is at the highest point of the outline and `bottom` at the lowest.
    pub fn gradient_fill(&mut self, pts: &[(f32, f32)], top: Color, bottom: Color) {
        let ys = || pts.iter().filter(|p| finite(**p)).map(|p| clamp_coord(p.1));
        let y0 = ys().fold(f32::INFINITY, f32::min);
        let y1 = ys().fold(f32::NEG_INFINITY, f32::max);
        self.gradient_fill_between(pts, &[(0.0, top), (1.0, bottom)], y0, y1);
    }

    /// Fills the closed outline `pts` with a vertical gradient that does not depend on the
    /// outline: each stop is a position from 0 at `y0` to 1 at `y1`, and its color.
    /// Stops go in rising order of position. Above `y0` and below `y1` the end colors hold.
    pub fn gradient_fill_between(
        &mut self,
        pts: &[(f32, f32)],
        stops: &[(f32, Color)],
        y0: f32,
        y1: f32,
    ) {
        self.shape(pts, Ink::Fade(stops.into(), y0, y1), None);
    }

    /// `polyline` with the gradient of `gradient_fill_between` as its color.
    pub fn gradient_line(
        &mut self,
        pts: &[(f32, f32)],
        stops: &[(f32, Color)],
        y0: f32,
        y1: f32,
        width: f32,
    ) {
        if width.is_finite() && width > 0.0 {
            self.shape(pts, Ink::Fade(stops.into(), y0, y1), Some(width));
        }
    }

    /// Where what is moving goes: how large, and how far from its place.
    fn way(&self) -> (f32, f32, f32) {
        let (zoom, point) = self.zoom;
        let to = |p: f32, shift: f32| p * (1.0 - zoom) + shift;
        (zoom, to(point.0, self.shift.0), to(point.1, self.shift.1))
    }
}

/// The path as the page reads it.
fn svg(segs: &[Seg]) -> String {
    use std::fmt::Write;
    let mut d = String::new();
    for seg in segs {
        let _ = match *seg {
            Seg::Move(x, y) => write!(d, "M{x} {y}"),
            Seg::Line(x, y) => write!(d, "L{x} {y}"),
            Seg::Cubic(a, b, c, e, x, y) => write!(d, "C{a} {b} {c} {e} {x} {y}"),
            Seg::Quad(a, b, x, y) => write!(d, "Q{a} {b} {x} {y}"),
            Seg::Arc {
                rx,
                ry,
                rotation,
                large,
                sweep,
                x,
                y,
            } => {
                let (large, sweep) = (u8::from(large), u8::from(sweep));
                write!(d, "A{rx} {ry} {rotation} {large} {sweep} {x} {y}")
            }
            Seg::Close => write!(d, "Z"),
        };
    }
    d
}

/// Pixels in `r`, none when it is turned inside out.
fn area(r: &RECT) -> i64 {
    i64::from((r.right - r.left).max(0)) * i64::from((r.bottom - r.top).max(0))
}

/// The part two rectangles share.
fn meet(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (area(&r) > 0).then_some(r)
}

/// The smallest rectangle around two.
fn join(a: &RECT, b: &RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

/// The smallest rectangle around the finite ones of `pts`. Not `drawable` without any.
fn around(pts: &[(f32, f32)]) -> Rect {
    let all = pts.iter().filter(|p| finite(**p));
    let start = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    let [x0, y0, x1, y1] = all.fold(start, |e, p| {
        let (x, y) = (clamp_coord(p.0), clamp_coord(p.1));
        [e[0].min(x), e[1].min(y), e[2].max(x), e[3].max(y)]
    });
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Where a picture made of `new` differs from one made of `old`: the places of all that is only in
/// one of them. What is in both is so in the same order.
fn changed(old: &[Item], new: &[Item]) -> Vec<RECT> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        let same = |a: usize, b: usize| match (old.get(i + a), new.get(j + b)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        // The nearest place from which both go on the same way.
        let near = (0..=REACH).flat_map(|n| (0..=n).map(move |a| (a, n - a)));
        let (a, b) = near.into_iter().find(|n| same(n.0, n.1)).unwrap_or((1, 1));
        out.extend(old[i..i + a].iter().map(|item| item.bounds));
        out.extend(new[j..j + b].iter().map(|item| item.bounds));
        (i, j) = (
            i + a.max(usize::from(a + b == 0)),
            j + b.max(usize::from(a + b == 0)),
        );
    }
    let rest = old[i..].iter().chain(&new[j..]);
    out.extend(rest.map(|item| item.bounds));
    out
}

/// Fewer rectangles that hold all of `parts`, and little else.
fn merged(parts: Vec<RECT>, all: RECT) -> Vec<RECT> {
    let waste = |a: &RECT, b: &RECT| area(&join(a, b)) - area(a) - area(b);
    let mut out: Vec<RECT> = Vec::new();
    for mut part in parts {
        while let Some(i) = out.iter().position(|r| waste(r, &part) < SLACK) {
            part = join(&part, &out.swap_remove(i));
        }
        out.push(part);
        if out.len() > MAX_PARTS {
            let pairs = (0..out.len()).flat_map(|b| (0..b).map(move |a| (a, b)));
            let best = pairs.min_by_key(|(a, b)| waste(&out[*a], &out[*b]));
            if let Some((a, b)) = best {
                let last = out.swap_remove(b);
                out[a] = join(&out[a], &last);
            }
        }
    }
    if out.iter().map(area).sum::<i64>() > area(&all) * 3 / 4 {
        return vec![all];
    }
    out
}

/// Three box blurs over the colors of 4-byte pixels, which is close to a Gaussian one. Beyond the
/// edge the last pixel goes on.
fn blur(pixels: &mut [u8], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || pixels.len() < w * h * 4 {
        return;
    }
    let mut line = vec![[0u32; 3]; w.max(h) + 2 * radius + 1];
    let wide = 2 * radius as u32 + 1;
    for _ in 0..3 {
        // Rows, then columns: how many, how long, how far apart they and their pixels are.
        for (lines, len, next, step) in [(h, w, w * 4, 4), (w, h, 4, w * 4)] {
            for start in (0..lines).map(|l| l * next) {
                for (i, to) in line[..len + 2 * radius + 1].iter_mut().enumerate() {
                    let at = start + i.saturating_sub(radius).min(len - 1) * step;
                    *to = [pixels[at], pixels[at + 1], pixels[at + 2]].map(u32::from);
                }
                let mut sum = [0u32; 3];
                for p in &line[..2 * radius + 1] {
                    (0..3).for_each(|c| sum[c] += p[c]);
                }
                for i in 0..len {
                    let at = start + i * step;
                    for c in 0..3 {
                        pixels[at + c] = ((sum[c] + wide / 2) / wide) as u8;
                        sum[c] = sum[c] + line[i + 2 * radius + 1][c] - line[i][c];
                    }
                }
            }
        }
    }
}

/// The shadow of a square with rounded corners, `reach` pixels around it, black with its strength
/// as the alpha. Ported from the glass of Smooth, MIT: Copyright (c) 2026 Smooth contributors, see
/// assets/motion/LICENSE.txt.
fn shadow_pixels(n: u32, reach: f32, corner: f32, strength: f32) -> Vec<u8> {
    let half = n as f32 / 2.0;
    let edge = half - reach;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (px, py) = ((x as f32 + 0.5 - half).abs(), (y as f32 + 0.5 - half).abs());
            let (qx, qy) = (px - edge + corner, py - edge + corner);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
            // A wide soft fall-off plus a tight contact shadow.
            let soft = (1.0 - (d / reach + 0.12).clamp(0.0, 1.0)).powi(3) * 0.62;
            let tight = (1.0 - (d / (reach * 0.22)).clamp(0.0, 1.0)).powi(2) * 0.30;
            let a = ((soft + tight) * strength).clamp(0.0, 1.0);
            out.extend_from_slice(&[0, 0, 0, (a * 255.0).round() as u8]);
        }
    }
    out
}

/// UTF-16 for one line of text: cut to `MAX_TEXT_CHARS`, control characters as spaces.
fn utf16(s: &str) -> Vec<u16> {
    let cut = s.char_indices().nth(MAX_TEXT_CHARS);
    utf16_line(cut.map_or(s, |(end, _)| &s[..end]))
}

fn utf16_line(s: &str) -> Vec<u16> {
    let plain = |c: char| if c.is_control() { ' ' } else { c };
    let mut out = Vec::with_capacity(s.len());
    let mut buf = [0u16; 2];
    for c in s.chars().map(plain) {
        out.extend_from_slice(c.encode_utf16(&mut buf));
    }
    out
}
