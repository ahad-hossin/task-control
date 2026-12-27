//! Direct2D and DirectWrite resources and draw helpers. T12.
//!
//! No draw helper panics or passes a non-finite number to Direct2D: a call with a bad
//! rectangle, point or size, or one made outside `begin` and `end`, draws nothing.

use std::collections::HashMap;

use windows::core::{w, IUnknown, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, HDC};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::ui::icons::{self, IconPath, Seg, ICONS};
use crate::ui::theme::Color;

/// The family name given to the embedded files. The files' own names are not used,
/// because the Medium file calls its family "Roboto Medium".
const FAMILY: PCWSTR = w!("Roboto");

/// Embedded font files and the weight each is registered under.
const FONTS: [(&[u8], PCWSTR); 3] = [
    (
        include_bytes!("../../assets/fonts/Roboto-400.ttf"),
        w!("400"),
    ),
    (
        include_bytes!("../../assets/fonts/Roboto-500.ttf"),
        w!("500"),
    ),
    (
        include_bytes!("../../assets/fonts/Roboto-700.ttf"),
        w!("700"),
    ),
];

/// Text longer than this is cut before layout, so a huge string cannot stall a paint.
const MAX_TEXT_CHARS: usize = 512;
/// The same for `Gfx::paragraph`.
const MAX_PARAGRAPH_CHARS: usize = 4096;
/// Largest bitmap side `Gfx::bitmap` accepts.
const MAX_BITMAP_PX: u32 = 1024;
/// Most bitmaps kept, more than are in view at once.
const MAX_BITMAPS: usize = 128;
/// Coordinates are clamped to this, far outside any window.
const MAX_COORD: f32 = 1.0e6;

/// A point for Direct2D. Its type lives in the `windows-numerics` crate, which is not a
/// direct dependency and so cannot be named here: the value is taken from a struct field.
macro_rules! v2 {
    ($x:expr, $y:expr) => {{
        let mut holder = D2D1_BEZIER_SEGMENT::default();
        holder.point1.x = $x;
        holder.point1.y = $y;
        holder.point1
    }};
}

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

    fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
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

struct IconGeo {
    geo: ID2D1PathGeometry,
    /// Stroke width in DIPs.
    stroke: Option<f32>,
    fill: bool,
}

/// Full-width rows of a frame as they were before the top layer was drawn: see `Gfx::keep`.
struct Kept {
    picture: ID2D1Bitmap,
    /// The rows, in pixels.
    rows: RECT,
    /// Where the top layer is on screen, in pixels.
    over: RECT,
}

/// Owns every graphics object. Dropping it frees them all.
///
/// Draws through a DC render target bound to the window's DC for each frame. A window
/// render target is not used because Direct2D keeps about twice the window's pixels
/// allocated after one is released (7 MB at the default size, measured).
///
/// Each frame starts by copying the bound pixels from the window and ends by copying them back,
/// 2 ms for a window of the default size, measured. So a frame that changes little binds little:
/// see `begin_over`.
///
/// Fields are released in the order written: target resources, the target, fonts, factories.
pub struct Gfx {
    kept: Option<Kept>,
    /// Keyed by index in `ICONS` and the bits of the size in DIPs.
    icons: HashMap<(usize, u32), Vec<IconGeo>>,
    /// Bitmap and its side in pixels.
    bitmaps: HashMap<u32, (ID2D1Bitmap, u32)>,
    /// Keyed by the stops: the bits of each position, and its color.
    gradients: HashMap<Vec<(u32, u32)>, ID2D1LinearGradientBrush>,
    formats: HashMap<Font, IDWriteTextFormat>,
    /// One brush for every solid color: its color is set before each use.
    brush: ID2D1SolidColorBrush,
    round: ID2D1StrokeStyle,
    dotted: ID2D1StrokeStyle,
    rt: ID2D1DCRenderTarget,
    fonts: IDWriteFontCollection1,
    loader: IDWriteInMemoryFontFileLoader,
    dwrite: IDWriteFactory5,
    d2d: ID2D1Factory,
    /// `None` when drawing into a test's memory DC, which stays bound.
    hwnd: Option<HWND>,
    /// Target size in pixels.
    size: (u32, u32),
    dpi: f32,
    /// The window's DC, held from `begin` to `end`. That of a test stays.
    hdc: Option<HDC>,
    /// Top left corner of what is bound, in DIPs of the window.
    origin: (f32, f32),
    /// Where what is moving is drawn, from its own place, and how opaque: see `moved`.
    shift: (f32, f32),
    alpha: f32,
    drawing: bool,
    /// Set when a frame could not start; reported by the next `end`.
    lost: bool,
    clips: u32,
    #[cfg(test)]
    dc: Option<testutil::MemDc>,
    /// Last, so it runs after everything above is released.
    _trim: TrimHeaps,
}

impl Drop for Gfx {
    fn drop(&mut self) {
        self.release_dc();
        self.formats.clear();
        // SAFETY: the loader was registered with this factory in `build`.
        // Unregistering lets go of the factory's reference to it; the loader then frees
        // its font file references when the `loader` field is released.
        unsafe {
            let _ = self.dwrite.UnregisterFontFileLoader(&self.loader);
        }
    }
}

/// Gives the free memory that the process heaps keep cached back to Windows.
///
/// Without it the memory used while the window was open stays committed after every
/// object is released (measured: 20 MB after 400 opens, against 8 MB with it).
struct TrimHeaps;

impl Drop for TrimHeaps {
    fn drop(&mut self) {
        // Declared here because the `windows` crate's memory feature is not enabled.
        #[link(name = "kernel32")]
        extern "system" {
            fn HeapSetInformation(heap: isize, class: u32, info: *const u32, len: usize) -> i32;
        }
        const HEAP_OPTIMIZE_RESOURCES: u32 = 3;
        // HEAP_OPTIMIZE_RESOURCES_INFORMATION: version 1, no flags.
        let info = [1u32, 0];
        // SAFETY: `info` is the 8-byte struct this class takes; a null heap means every heap.
        unsafe {
            HeapSetInformation(0, HEAP_OPTIMIZE_RESOURCES, info.as_ptr(), 8);
        }
    }
}

fn color_f(c: Color) -> D2D1_COLOR_F {
    let ch = |shift: u32| ((c.0 >> shift) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F {
        r: ch(16),
        g: ch(8),
        b: ch(0),
        a: ch(24),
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
    /// `dpi` is 96 at 100% scale. The target takes the window's client size.
    pub fn new(hwnd: HWND, dpi: f32) -> Result<Gfx> {
        let mut client = RECT::default();
        // SAFETY: `client` outlives the call.
        unsafe { GetClientRect(hwnd, &mut client)? };
        let size = (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        );
        Gfx::build(Some(hwnd), size, dpi)
    }

    fn build(hwnd: Option<HWND>, size: (u32, u32), dpi: f32) -> Result<Gfx> {
        let dpi = sane_dpi(dpi);
        // SAFETY: plain COM calls with pointers to locals that outlive each call.
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let rt = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            })?;
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            let style = |dash: D2D1_DASH_STYLE, dashes: Option<&[f32]>| {
                d2d.CreateStrokeStyle(
                    &D2D1_STROKE_STYLE_PROPERTIES {
                        startCap: D2D1_CAP_STYLE_ROUND,
                        endCap: D2D1_CAP_STYLE_ROUND,
                        dashCap: D2D1_CAP_STYLE_ROUND,
                        lineJoin: D2D1_LINE_JOIN_ROUND,
                        miterLimit: 10.0,
                        dashStyle: dash,
                        dashOffset: 0.0,
                    },
                    dashes,
                )
            };
            let round = style(D2D1_DASH_STYLE_SOLID, None)?;
            // Zero-length dashes with round caps are dots, 3 line widths apart.
            let dotted = style(D2D1_DASH_STYLE_CUSTOM, Some(&[0.0, 3.0]))?;

            // Isolated, so that its caches die with it. The shared factory keeps entries for
            // each loader ever registered: memory after close then swings by 4 MB (measured).
            let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let loader = dwrite.CreateInMemoryFontFileLoader()?;
            dwrite.RegisterFontFileLoader(&loader)?;
            let fonts = match load_fonts(&dwrite, &loader, &d2d.cast()?) {
                Ok(fonts) => fonts,
                Err(e) => {
                    let _ = dwrite.UnregisterFontFileLoader(&loader);
                    return Err(e);
                }
            };
            Ok(Gfx {
                kept: None,
                icons: HashMap::new(),
                bitmaps: HashMap::new(),
                gradients: HashMap::new(),
                formats: HashMap::new(),
                brush,
                round,
                dotted,
                rt,
                fonts,
                loader,
                dwrite,
                d2d,
                hwnd,
                size,
                dpi,
                hdc: None,
                origin: (0.0, 0.0),
                shift: (0.0, 0.0),
                alpha: 1.0,
                drawing: false,
                lost: false,
                clips: 0,
                #[cfg(test)]
                dc: None,
                _trim: TrimHeaps,
            })
        }
    }

    /// Takes effect at the next `begin`.
    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        let size = (width_px.max(1), height_px.max(1));
        if size != self.size {
            self.kept = None;
        }
        self.size = size;
    }

    /// Also clears the caches that depend on scale.
    pub fn set_dpi(&mut self, dpi: f32) {
        let dpi = sane_dpi(dpi);
        // SAFETY: plain COM call.
        unsafe { self.rt.SetDpi(dpi, dpi) };
        self.dpi = dpi;
        self.kept = None;
        self.icons.clear();
        self.bitmaps.clear();
    }

    /// Pixels per DIP: 1 at 100%, 1.5 at 150%. Always finite and above zero.
    pub fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    /// Draws what follows `shift` DIPs away from where it says and `alpha` opaque, for what is on
    /// its way there. `((0.0, 0.0), 1.0)` is the normal state.
    pub fn moved(&mut self, shift: (f32, f32), alpha: f32) {
        self.shift = shift;
        self.alpha = alpha.clamp(0.0, 1.0);
        if self.drawing {
            // SAFETY: plain COM call.
            unsafe { self.set_origin(0.0, 0.0) };
        }
    }

    /// `c` as it is drawn now.
    fn ink(&self, c: Color) -> D2D1_COLOR_F {
        let mut f = color_f(c);
        f.a *= self.alpha;
        f
    }

    pub fn begin(&mut self, background: Color) {
        (self.shift, self.alpha) = ((0.0, 0.0), 1.0);
        if !self.drawing && !self.bind(self.bounds()) {
            return;
        }
        // SAFETY: plain COM call; the color outlives it.
        unsafe { self.rt.Clear(Some(&color_f(background))) };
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

    /// Starts to draw in `part` of the window. False when that failed, which `end` reports.
    fn bind(&mut self, part: RECT) -> bool {
        // SAFETY: plain GDI and COM calls; the rectangle and matrix outlive them.
        // The DC taken here is released in `end` or on drop.
        unsafe {
            if let Some(hwnd) = self.hwnd {
                self.hdc = Some(GetDC(Some(hwnd))).filter(|hdc| !hdc.is_invalid());
            }
            let bound = self
                .hdc
                .is_some_and(|hdc| self.rt.BindDC(hdc, &part).is_ok());
            if !bound {
                self.release_dc();
                self.lost = true;
                return false;
            }
            self.rt.BeginDraw();
        }
        self.drawing = true;
        let scale = self.scale();
        self.origin = (part.left as f32 / scale, part.top as f32 / scale);
        // SAFETY: as above.
        unsafe { self.set_origin(0.0, 0.0) };
        true
    }

    /// The pixels that `r` touches.
    fn pixels(&self, r: Rect) -> RECT {
        let all = self.bounds();
        // A little less, so that an edge meant to lie between two pixels does.
        let low = |v: f32, most: i32| ((v * self.scale() + 0.01).floor() as i32).clamp(0, most);
        let high = |v: f32, most: i32| ((v * self.scale() - 0.01).ceil() as i32).clamp(0, most);
        RECT {
            left: low(r.x, all.right),
            top: low(r.y, all.bottom),
            right: high(r.x + r.w, all.right),
            bottom: high(r.y + r.h, all.bottom),
        }
    }

    /// The next place at or before `px` that is a whole number of DIPs as well. From a corner there
    /// everything falls on the same part of a pixel as in a frame of the whole window, and so
    /// looks the same.
    fn corner(&self, px: i32) -> i32 {
        let step = (1..=960).find(|px| (px * 96) as f32 % self.dpi == 0.0);
        px - px % step.unwrap_or(1)
    }

    /// Keeps the picture drawn so far in the rows of `over`, where the top layer goes next, so
    /// that `begin_over` can take that layer off again. `None` forgets it. Not inside a clip.
    ///
    /// Only rows that lie wholly in `screen` are kept: in others, more is still to be drawn.
    pub fn keep(&mut self, over: Option<Rect>, screen: Rect) {
        let last = self.kept.take();
        let Some(over) = over.filter(|_| self.drawing).map(|r| self.pixels(r)) else {
            return;
        };
        let rows = RECT {
            left: 0,
            top: self.corner(over.top),
            right: self.bounds().right,
            bottom: over.bottom,
        };
        let (from, to) = (
            screen.y * self.scale(),
            (screen.y + screen.h) * self.scale(),
        );
        let inside = rows.top as f32 > from - 0.01 && (rows.bottom as f32) < to + 0.01;
        if over.left >= over.right || rows.top >= rows.bottom || !inside {
            return;
        }
        let same = |k: &Kept| k.rows.bottom - k.rows.top == rows.bottom - rows.top;
        // SAFETY: plain COM calls with pointers to locals that outlive them.
        let picture = unsafe {
            let made = match last.filter(same) {
                Some(last) => Ok(last.picture),
                None => self.rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: rows.right as u32,
                        height: (rows.bottom - rows.top) as u32,
                    },
                    None,
                    0,
                    &D2D1_BITMAP_PROPERTIES {
                        pixelFormat: self.rt.GetPixelFormat(),
                        dpiX: 96.0,
                        dpiY: 96.0,
                    },
                ),
            };
            let from = D2D_RECT_U {
                left: 0,
                top: rows.top as u32,
                right: rows.right as u32,
                bottom: rows.bottom as u32,
            };
            made.and_then(|p| {
                p.CopyFromRenderTarget(None, &self.rt, Some(&from))
                    .map(|_| p)
            })
        };
        self.kept = picture.ok().map(|picture| Kept {
            picture,
            rows,
            over,
        });
    }

    /// Starts a frame that only draws the top layer again, now inside `over`: takes away the old
    /// one, and leaves the rest of the window as it is. Drawing outside of both has no effect.
    ///
    /// False, with nothing started, when the picture under it was not kept.
    pub fn begin_over(&mut self, over: Rect) -> bool {
        let over = self.pixels(over);
        let Some(kept) = self.kept.as_mut().filter(|_| !self.drawing) else {
            return false;
        };
        let rows = kept.rows;
        if over.left >= over.right || over.top < rows.top || over.bottom > rows.bottom {
            return false;
        }
        let old = std::mem::replace(&mut kept.over, over);
        let picture = kept.picture.clone();
        let part = RECT {
            left: self.corner(old.left.min(over.left)),
            top: self.corner(old.top.min(over.top)),
            right: old.right.max(over.right),
            bottom: old.bottom.max(over.bottom),
        };
        if !self.bind(part) {
            return true; // `end` reports it
        }
        let rect = |r: RECT, dx: i32, dy: i32| D2D_RECT_F {
            left: (r.left - dx) as f32,
            top: (r.top - dy) as f32,
            right: (r.right - dx) as f32,
            bottom: (r.bottom - dy) as f32,
        };
        // SAFETY: plain COM calls; the rectangles and the matrix outlive them.
        unsafe {
            // In whole pixels.
            self.rt.SetDpi(96.0, 96.0);
            self.set_origin(self.origin.0, self.origin.1);
            self.rt.DrawBitmap(
                &picture,
                Some(&rect(part, part.left, part.top)),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&rect(part, 0, rows.top)),
            );
            self.rt.SetDpi(self.dpi, self.dpi);
            self.set_origin(0.0, 0.0);
        }
        true
    }

    /// True when the render target was lost: the caller drops and rebuilds `Gfx`.
    pub fn end(&mut self) -> bool {
        if !self.drawing {
            return std::mem::take(&mut self.lost);
        }
        while self.clips > 0 {
            self.pop_clip();
        }
        self.drawing = false;
        // SAFETY: plain COM call, paired with the `BeginDraw` in `begin`.
        let failed = unsafe { self.rt.EndDraw(None, None).is_err() };
        self.release_dc();
        failed
    }

    fn release_dc(&mut self) {
        let Some(hwnd) = self.hwnd else { return };
        if let Some(hdc) = self.hdc.take() {
            // SAFETY: `hdc` came from `GetDC` on this window in `bind`.
            unsafe { ReleaseDC(Some(hwnd), hdc) };
        }
    }

    /// Limits drawing to `r` until the matching `pop_clip`. An unusable `r` hides everything.
    pub fn push_clip(&mut self, r: Rect) {
        if !self.drawing {
            return;
        }
        let r = if r.drawable() { r } else { Rect::default() };
        // SAFETY: the rectangle outlives the call.
        unsafe {
            self.rt
                .PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED)
        };
        self.clips += 1;
    }

    /// Does nothing without a matching `push_clip`. `end` pops what is left.
    pub fn pop_clip(&mut self) {
        if self.clips > 0 {
            self.clips -= 1;
            // SAFETY: paired with a `PushAxisAlignedClip` counted in `clips`.
            unsafe { self.rt.PopAxisAlignedClip() };
        }
    }

    /// One line, centered vertically in `r`, clipped to it, ending in an ellipsis when too long.
    /// Characters outside Roboto come from Windows fonts.
    pub fn text(&mut self, s: &str, r: Rect, font: Font, color: Color, align: Align) {
        if !self.drawing || s.is_empty() || !r.drawable() {
            return;
        }
        let Some(format) = self.format(font) else {
            return;
        };
        let text = utf16(s);
        // SAFETY: `text`, the rectangle and the color outlive the calls.
        unsafe {
            let _ = format.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            self.brush.SetColor(&self.ink(color));
            // shortcut: emoji are drawn in the text color, because color glyphs cost 8 MB
            // while the window is open (measured); add ENABLE_COLOR_FONT if that is acceptable.
            self.rt.DrawText(
                &text,
                &format,
                &r.d2d(),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// `text` at the right of `r`. Returns the width of `s` as `text_width` does, which costs as
    /// much as to draw it, and nearly nothing here.
    pub fn text_right(&mut self, s: &str, r: Rect, font: Font, color: Color) -> f32 {
        if !self.drawing || s.is_empty() || !r.drawable() {
            return 0.0;
        }
        let Some(format) = self.format(font) else {
            return 0.0;
        };
        let text = utf16(s);
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `text`, `metrics` and the color outlive the calls.
        let drawn = unsafe {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
            self.brush.SetColor(&self.ink(color));
            self.dwrite
                .CreateTextLayout(&text, &format, r.w, r.h)
                .and_then(|layout| {
                    let options = D2D1_DRAW_TEXT_OPTIONS_CLIP;
                    self.rt
                        .DrawTextLayout(v2!(r.x, r.y), &layout, &self.brush, options);
                    layout.GetMetrics(&mut metrics)
                })
        };
        let width = metrics.widthIncludingTrailingWhitespace;
        if drawn.is_ok() && width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        }
    }

    /// Width in DIPs of `s` on one line, untrimmed. 0 when it cannot be measured.
    pub fn text_width(&mut self, s: &str, font: Font) -> f32 {
        let Some(format) = self.format(font) else {
            return 0.0;
        };
        let text = utf16(s);
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `text` and `metrics` outlive the calls.
        let measured = unsafe {
            self.dwrite
                .CreateTextLayout(&text, &format, MAX_COORD, MAX_COORD)
                .and_then(|layout| layout.GetMetrics(&mut metrics))
        };
        let width = metrics.widthIncludingTrailingWhitespace;
        if measured.is_ok() && width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        }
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
        let Some(format) = self.format(font) else {
            return 0.0;
        };
        let text: String = s.chars().take(MAX_PARAGRAPH_CHARS).collect();
        let lines = text.lines().map(utf16_line);
        let text: Vec<u16> = lines.collect::<Vec<_>>().join(&u16::from(b'\n'));
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `text`, `metrics` and the color outlive the calls.
        let done = unsafe {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            self.dwrite
                .CreateTextLayout(&text, &format, w, MAX_COORD)
                .and_then(|layout| {
                    layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                    // As the descriptions in the panels of `docs/ui-notes.md`.
                    let line = (f32::from(font.size) * 1.4).round();
                    let base = (line * 0.75).round();
                    layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, base)?;
                    if let Some(color) = color.filter(|_| self.drawing) {
                        self.brush.SetColor(&self.ink(color));
                        let options = D2D1_DRAW_TEXT_OPTIONS_NONE;
                        self.rt
                            .DrawTextLayout(v2!(x, y), &layout, &self.brush, options);
                    }
                    layout.GetMetrics(&mut metrics)
                })
        };
        if done.is_ok() && metrics.height.is_finite() {
            metrics.height.max(0.0)
        } else {
            0.0
        }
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
        let rr = D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: `rr` and the colors outlive the calls.
        unsafe {
            if let Some(color) = fill {
                self.brush.SetColor(&self.ink(color));
                self.rt.FillRoundedRectangle(&rr, &self.brush);
            }
            if let Some((color, width)) = stroke {
                if width.is_finite() && width > 0.0 {
                    self.brush.SetColor(&self.ink(color));
                    self.rt
                        .DrawRoundedRectangle(&rr, &self.brush, width, &self.round);
                }
            }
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
        let style = if dotted { &self.dotted } else { &self.round };
        // SAFETY: the color outlives the call.
        unsafe {
            self.brush.SetColor(&self.ink(color));
            self.rt.DrawLine(
                v2!(clamp_coord(from.0), clamp_coord(from.1)),
                v2!(clamp_coord(to.0), clamp_coord(to.1)),
                &self.brush,
                width,
                style,
            );
        }
    }

    /// Open line through `pts` with round joins and ends. Non-finite points are skipped.
    pub fn polyline(&mut self, pts: &[(f32, f32)], color: Color, width: f32) {
        if !self.drawing || !width.is_finite() || width <= 0.0 {
            return;
        }
        let Some(geo) = self.path(pts, false) else {
            return;
        };
        // SAFETY: the color outlives the call.
        unsafe {
            self.brush.SetColor(&self.ink(color));
            self.rt.DrawGeometry(&geo, &self.brush, width, &self.round);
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
        let key = (index, size.to_bits());
        if !self.icons.contains_key(&key) {
            let built = self.build_icon(index, size);
            self.icons.insert(key, built);
        }
        let Some(parts) = self.icons.get(&key) else {
            return;
        };
        // SAFETY: the rectangle, matrix and color outlive the calls; the clip is popped below.
        unsafe {
            self.rt
                .PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED);
            self.set_origin(r.x + (r.w - size) / 2.0, r.y + (r.h - size) / 2.0);
            self.brush.SetColor(&self.ink(color));
            for part in parts {
                if part.fill {
                    self.rt.FillGeometry(&part.geo, &self.brush, None);
                }
                if let Some(width) = part.stroke {
                    self.rt
                        .DrawGeometry(&part.geo, &self.brush, width, &self.round);
                }
            }
            self.set_origin(0.0, 0.0);
            self.rt.PopAxisAlignedClip();
        }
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
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            // SAFETY: `bgra` holds `px` rows of `px * 4` bytes, checked above.
            let made = unsafe {
                self.rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: px,
                        height: px,
                    },
                    Some(bgra.as_ptr().cast()),
                    px * 4,
                    &props,
                )
            };
            let Ok(bitmap) = made else {
                return;
            };
            if self.bitmaps.len() >= MAX_BITMAPS {
                self.bitmaps.clear(); // those in use are made again at their next draw
            }
            self.bitmaps.insert(key, (bitmap, px));
        }
        if let Some((bitmap, _)) = self.bitmaps.get(&key) {
            // SAFETY: the rectangle outlives the call.
            unsafe {
                self.rt.DrawBitmap(
                    bitmap,
                    Some(&r.d2d()),
                    self.alpha,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }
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
        if !self.drawing {
            return;
        }
        let Some(brush) = self.gradient(stops, y0, y1) else {
            return;
        };
        if let Some(geo) = self.path(pts, true) {
            // SAFETY: plain COM call.
            unsafe { self.rt.FillGeometry(&geo, &brush, None) };
        }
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
        if !self.drawing || !width.is_finite() || width <= 0.0 {
            return;
        }
        let Some(brush) = self.gradient(stops, y0, y1) else {
            return;
        };
        if let Some(geo) = self.path(pts, false) {
            // SAFETY: plain COM call.
            unsafe { self.rt.DrawGeometry(&geo, &brush, width, &self.round) };
        }
    }

    /// Cached brush for `stops`, set to run from `y0` down to `y1`. `None` unless `y0 < y1`.
    fn gradient(
        &mut self,
        stops: &[(f32, Color)],
        y0: f32,
        y1: f32,
    ) -> Option<ID2D1LinearGradientBrush> {
        let usable = y0.is_finite() && y1.is_finite() && y0 < y1;
        if !usable || stops.is_empty() || stops.iter().any(|s| !s.0.is_finite()) {
            return None;
        }
        let key: Vec<(u32, u32)> = stops.iter().map(|s| (s.0.to_bits(), s.1 .0)).collect();
        if !self.gradients.contains_key(&key) {
            // Stops follow the scale of each graph, so the cache is bounded by starting over.
            if self.gradients.len() >= 64 {
                self.gradients.clear();
            }
            let stops: Vec<D2D1_GRADIENT_STOP> = stops
                .iter()
                .map(|s| D2D1_GRADIENT_STOP {
                    position: s.0.clamp(0.0, 1.0),
                    color: color_f(s.1),
                })
                .collect();
            // SAFETY: the stops and properties outlive the calls.
            let brush = unsafe {
                self.rt
                    .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                    .and_then(|collection| {
                        self.rt.CreateLinearGradientBrush(
                            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default(),
                            None,
                            &collection,
                        )
                    })
            }
            .ok()?;
            self.gradients.insert(key.clone(), brush);
        }
        let brush = self.gradients.get(&key)?.clone();
        // SAFETY: plain COM calls.
        unsafe {
            brush.SetStartPoint(v2!(0.0, clamp_coord(y0)));
            brush.SetEndPoint(v2!(0.0, clamp_coord(y1)));
        }
        Some(brush)
    }

    /// Moves the origin of everything drawn next, in DIPs of the window. (0, 0) is the normal
    /// state.
    ///
    /// # Safety
    /// Plain COM call; unsafe only so it can sit inside the callers' draw blocks.
    unsafe fn set_origin(&self, x: f32, y: f32) {
        // Borrowed from a struct for its matrix field: see `v2!`.
        let mut holder = D2D1_BRUSH_PROPERTIES::default();
        holder.transform.m11 = 1.0;
        holder.transform.m22 = 1.0;
        holder.transform.m31 = x + self.shift.0 - self.origin.0;
        holder.transform.m32 = y + self.shift.1 - self.origin.1;
        self.rt.SetTransform(&holder.transform);
    }

    /// Text format for `font`, made on first use.
    fn format(&mut self, font: Font) -> Option<IDWriteTextFormat> {
        if let Some(format) = self.formats.get(&font) {
            return Some(format.clone());
        }
        // SAFETY: the strings are static and the trimming options outlive the calls.
        let made = unsafe {
            self.dwrite
                .CreateTextFormat(
                    FAMILY,
                    &self.fonts,
                    DWRITE_FONT_WEIGHT(i32::from(font.weight.clamp(1, 999))),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    f32::from(font.size.max(1)),
                    w!("en-us"),
                )
                .and_then(|format| {
                    format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    let sign = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    format.SetTrimming(&trimming, &sign)?;
                    Ok(format)
                })
        };
        let format = made.ok()?;
        self.formats.insert(font, format.clone());
        Some(format)
    }

    fn build_icon(&self, index: usize, size: f32) -> Vec<IconGeo> {
        let Some((_, xml)) = ICONS.get(index) else {
            return Vec::new();
        };
        let Ok(icon) = icons::parse(xml) else {
            return Vec::new();
        };
        let scale = size / icon.viewport;
        if !scale.is_finite() || scale <= 0.0 {
            return Vec::new();
        }
        icon.paths
            .iter()
            .filter_map(|path| self.icon_path(path, scale).ok())
            .collect()
    }

    /// Geometry for one icon path, with the scale already applied to its coordinates.
    fn icon_path(&self, path: &IconPath, s: f32) -> Result<IconGeo> {
        let begin = if path.fill {
            D2D1_FIGURE_BEGIN_FILLED
        } else {
            D2D1_FIGURE_BEGIN_HOLLOW
        };
        // SAFETY: plain COM calls; every segment struct outlives its call, and each
        // `BeginFigure` is matched by an `EndFigure` before `Close`.
        unsafe {
            let geo = self.d2d.CreatePathGeometry()?;
            let sink = geo.Open()?;
            sink.SetFillMode(if path.even_odd {
                D2D1_FILL_MODE_ALTERNATE
            } else {
                D2D1_FILL_MODE_WINDING
            });
            let mut open = false;
            let mut start = (0.0f32, 0.0f32);
            for seg in &path.segs {
                match *seg {
                    Seg::Move(x, y) => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        start = (x, y);
                        sink.BeginFigure(v2!(x * s, y * s), begin);
                        open = true;
                        continue;
                    }
                    Seg::Close => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                        continue;
                    }
                    _ => {}
                }
                if !open {
                    // A segment right after a close starts again from the figure's first point.
                    sink.BeginFigure(v2!(start.0 * s, start.1 * s), begin);
                    open = true;
                }
                match *seg {
                    Seg::Line(x, y) => sink.AddLine(v2!(x * s, y * s)),
                    Seg::Cubic(x1, y1, x2, y2, x, y) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: v2!(x1 * s, y1 * s),
                        point2: v2!(x2 * s, y2 * s),
                        point3: v2!(x * s, y * s),
                    }),
                    Seg::Quad(x1, y1, x, y) => {
                        sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                            point1: v2!(x1 * s, y1 * s),
                            point2: v2!(x * s, y * s),
                        });
                    }
                    Seg::Arc {
                        rx,
                        ry,
                        rotation,
                        large,
                        sweep,
                        x,
                        y,
                    } => sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: v2!(x * s, y * s),
                        size: D2D_SIZE_F {
                            width: rx * s,
                            height: ry * s,
                        },
                        rotationAngle: rotation,
                        sweepDirection: if sweep {
                            D2D1_SWEEP_DIRECTION_CLOCKWISE
                        } else {
                            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                        },
                        arcSize: if large {
                            D2D1_ARC_SIZE_LARGE
                        } else {
                            D2D1_ARC_SIZE_SMALL
                        },
                    }),
                    Seg::Move(..) | Seg::Close => {}
                }
            }
            if open {
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
            }
            sink.Close()?;
            Ok(IconGeo {
                geo,
                stroke: path.stroke.map(|width| width * s).filter(|w| *w > 0.0),
                fill: path.fill,
            })
        }
    }

    /// Straight-line path through the finite points of `pts`. `None` with fewer than two.
    fn path(&self, pts: &[(f32, f32)], closed: bool) -> Option<ID2D1PathGeometry> {
        let mut points = pts
            .iter()
            .filter(|p| finite(**p))
            .map(|p| v2!(clamp_coord(p.0), clamp_coord(p.1)));
        let first = points.next()?;
        let rest: Vec<_> = points.collect();
        if rest.is_empty() {
            return None;
        }
        // SAFETY: plain COM calls; `rest` outlives `AddLines`.
        unsafe {
            let geo = self.d2d.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            sink.BeginFigure(
                first,
                if closed {
                    D2D1_FIGURE_BEGIN_FILLED
                } else {
                    D2D1_FIGURE_BEGIN_HOLLOW
                },
            );
            sink.AddLines(&rest);
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
            sink.Close().ok()?;
            Some(geo)
        }
    }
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

/// A collection holding the three embedded files as one family, "Roboto".
///
/// # Safety
/// `loader` must be registered with `dwrite`.
unsafe fn load_fonts(
    dwrite: &IDWriteFactory5,
    loader: &IDWriteInMemoryFontFileLoader,
    owner: &IUnknown,
) -> Result<IDWriteFontCollection1> {
    let builder = dwrite.CreateFontSetBuilder()?;
    for (data, weight) in FONTS {
        // The data is static, and a non-null owner tells DirectWrite not to copy it.
        // The loader holds the owner until the loader itself is released.
        let file = loader.CreateInMemoryFontFileReference(
            dwrite,
            data.as_ptr().cast(),
            data.len() as u32,
            owner,
        )?;
        let face = dwrite.CreateFontFaceReference(&file, 0, DWRITE_FONT_SIMULATIONS_NONE)?;
        let prop = |id, value| DWRITE_FONT_PROPERTY {
            propertyId: id,
            propertyValue: value,
            localeName: w!(""),
        };
        // Family and weight are stated here instead of read from the file.
        builder.AddFontFaceReference(
            &face,
            &[
                prop(DWRITE_FONT_PROPERTY_ID_FAMILY_NAME, FAMILY),
                prop(DWRITE_FONT_PROPERTY_ID_WEIGHT, weight),
                prop(DWRITE_FONT_PROPERTY_ID_STRETCH, w!("5")),
                prop(DWRITE_FONT_PROPERTY_ID_STYLE, w!("0")),
            ],
        )?;
    }
    let set = builder.CreateFontSet()?;
    dwrite.CreateFontCollectionFromFontSet(&set)
}

/// Windows, off-screen targets and counters for the ignored tests of the drawing files.
#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};

    use windows::core::{w, Result};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;

    use super::Gfx;

    /// 32-bit memory bitmap selected into its own DC.
    pub(crate) struct MemDc {
        hdc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        bits: *const u8,
        w: u32,
        h: u32,
    }

    impl Drop for MemDc {
        fn drop(&mut self) {
            // SAFETY: the handles were made in `Gfx::offscreen` and are not used after this.
            unsafe {
                SelectObject(self.hdc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.hdc);
            }
        }
    }

    impl Gfx {
        /// Draws into memory instead of a window. `w` and `h` are in pixels.
        pub(crate) fn offscreen(w: u32, h: u32, dpi: f32) -> Result<Gfx> {
            // SAFETY: plain GDI and COM calls with pointers to locals that outlive each call.
            unsafe {
                let hdc = CreateCompatibleDC(None);
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w as i32,
                        biHeight: -(h as i32),
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bitmap =
                    CreateDIBSection(Some(hdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
                let old = SelectObject(hdc, bitmap.into());
                let dc = MemDc {
                    hdc,
                    bitmap,
                    old,
                    bits: bits.cast(),
                    w,
                    h,
                };
                let mut gfx = Gfx::build(None, (w, h), dpi)?;
                gfx.hdc = Some(hdc);
                gfx.dc = Some(dc);
                Ok(gfx)
            }
        }

        /// What was drawn, 4 bytes a pixel. Call after `end`.
        pub(crate) fn drawn(&self) -> &[u8] {
            let dc = self.dc.as_ref().expect("an off-screen Gfx");
            // SAFETY: the bitmap holds `w * h` 4-byte pixels and lives as long as `dc`.
            unsafe {
                let _ = GdiFlush();
                std::slice::from_raw_parts(dc.bits, (dc.w * dc.h * 4) as usize)
            }
        }

        /// Writes what was drawn as a 24-bit BMP. Call after `end`.
        pub(crate) fn save_bmp(&self, path: &Path) {
            let dc = self.dc.as_ref().expect("an off-screen Gfx");
            let (w, h) = (dc.w as usize, dc.h as usize);
            let px = self.drawn();
            let row = (w * 3).div_ceil(4) * 4;
            let mut out = Vec::with_capacity(54 + row * h);
            out.extend_from_slice(b"BM");
            out.extend_from_slice(&((54 + row * h) as u32).to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&54u32.to_le_bytes());
            out.extend_from_slice(&40u32.to_le_bytes());
            out.extend_from_slice(&(w as i32).to_le_bytes());
            out.extend_from_slice(&(h as i32).to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&24u16.to_le_bytes());
            out.extend_from_slice(&[0; 24]);
            for y in (0..h).rev() {
                for x in 0..w {
                    out.extend_from_slice(&px[(y * w + x) * 4..][..3]);
                }
                out.resize(out.len() + row - w * 3, 0);
            }
            std::fs::write(path, out).expect("write the picture");
        }
    }

    /// Folder for rendered pictures, outside the repository.
    pub(crate) fn out_dir() -> PathBuf {
        let dir = std::env::temp_dir().join("taskcontrol-visual");
        std::fs::create_dir_all(&dir).expect("create the picture folder");
        dir
    }

    extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: forwards the arguments the system gave.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// A popup that is shown without taking focus and destroyed on drop.
    pub(crate) struct TestWindow(pub HWND);

    impl TestWindow {
        pub(crate) fn new(w: i32, h: i32) -> TestWindow {
            // SAFETY: the class and window names are static; registering twice only fails.
            unsafe {
                let module = GetModuleHandleW(None).expect("module handle");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: module.into(),
                    lpszClassName: w!("taskcontrol-gfx-test"),
                    ..Default::default()
                });
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("taskcontrol-gfx-test"),
                    w!("gfx test"),
                    WS_POPUP,
                    40,
                    40,
                    w,
                    h,
                    None,
                    None,
                    Some(module.into()),
                    None,
                )
                .expect("test window");
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                pump();
                TestWindow(hwnd)
            }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: the window was made by `new` on this thread.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
            pump();
        }
    }

    pub(crate) fn pump() {
        // SAFETY: `msg` outlives the calls.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Process memory in bytes.
    #[derive(Clone, Copy)]
    pub(crate) struct Mem {
        /// Private bytes (commit charge).
        pub private: usize,
        /// Private working set, the number the budgets are written in.
        pub private_ws: usize,
    }

    pub(crate) fn memory() -> Mem {
        let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is the extended struct and `cb` says so.
        unsafe {
            let _ = K32GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
                c.cb,
            );
        }
        Mem {
            private: c.PrivateUsage,
            private_ws: c.PrivateWorkingSetSize,
        }
    }

    /// GDI and USER object counts of this process.
    pub(crate) fn gui_objects() -> (u32, u32) {
        // SAFETY: plain calls on the current process.
        unsafe {
            (
                GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
                GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
            )
        }
    }

    pub(crate) fn mb(bytes: usize) -> f64 {
        bytes as f64 / 1048576.0
    }

    pub(crate) fn median(mut values: Vec<f64>) -> f64 {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::testutil::*;
    use super::*;
    use crate::ui::theme::{resolve, Accent, Mode, Theme};

    const WEIGHTS: [u16; 3] = [400, 500, 700];

    fn font(size: u8, weight: u16) -> Font {
        Font { size, weight }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn text_is_one_line_and_bounded() {
        assert_eq!(utf16("a\nb\tc"), utf16("a b c"));
        assert_eq!(utf16(&"x".repeat(10_000)).len(), MAX_TEXT_CHARS);
        // An emoji is two units and is never split.
        assert_eq!(utf16(&"\u{1F600}".repeat(600)).len(), MAX_TEXT_CHARS * 2);
    }

    #[test]
    fn bad_numbers_are_caught() {
        assert!(rect(0.0, 0.0, 1.0, 1.0).drawable());
        assert!(!rect(f32::NAN, 0.0, 1.0, 1.0).drawable());
        assert!(!rect(0.0, 0.0, f32::INFINITY, 1.0).drawable());
        assert!(!rect(0.0, 0.0, -1.0, 1.0).drawable());
        assert!(!rect(0.0, 0.0, 1.0, 0.0).drawable());
        assert!(!finite((0.0, f32::NAN)));
        assert_eq!(clamp_coord(f32::MAX), MAX_COORD);
        assert_eq!(sane_dpi(f32::NAN), 96.0);
        assert_eq!(sane_dpi(0.0), 96.0);
        assert_eq!(sane_dpi(144.0), 144.0);
        assert_eq!(color_f(Color(0x80FF0000)).r, 1.0);
        assert_eq!(color_f(Color(0x80FF0000)).b, 0.0);
    }

    const SCENE: (u32, u32) = (520, 470);

    /// Everything the layer can draw, then calls that must draw nothing.
    fn scene(g: &mut Gfx, t: &Theme) {
        let (w, h) = (SCENE.0 as f32, SCENE.1 as f32);
        g.begin(t.bg_bottom);
        g.gradient_fill(
            &[(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)],
            t.bg_top,
            t.bg_bottom,
        );
        let mut y = 8.0;
        for size in [12u8, 13, 14] {
            let mut x = 12.0;
            for weight in WEIGHTS {
                let s = format!("Roboto {size} px {weight} Rag");
                let r = rect(x, y, 165.0, 20.0);
                g.text(&s, r, font(size, weight), t.text, Align::Left);
                x += 168.0;
            }
            y += 22.0;
        }
        let scripts = [
            "Japanese: \u{30BF}\u{30B9}\u{30AF} \u{30DE}\u{30CD}\u{30FC}\u{30B8}\u{30E3}\u{30FC} \u{65E5}\u{672C}\u{8A9E}",
            "Arabic: \u{645}\u{62F}\u{64A}\u{631} \u{627}\u{644}\u{645}\u{647}\u{627}\u{645}",
            "Emoji: \u{1F600} \u{1F680} \u{2764}\u{FE0F} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} done",
            "Mixed: Caf\u{E9} \u{41C}\u{43E}\u{441}\u{43A}\u{432}\u{430} \u{4E2D}\u{6587} \u{D55C}\u{AD6D}\u{C5B4} \u{E44}\u{E17}\u{E22} \u{939}\u{93F}\u{928}\u{94D}\u{926}\u{940}",
        ];
        for s in scripts {
            let r = rect(12.0, y, 496.0, 22.0);
            g.text(s, r, font(14, 400), t.text, Align::Left);
            y += 24.0;
        }
        // Ellipsis: the same long name in a wide and a narrow box.
        let long =
            "A very long application name \u{30A2}\u{30D7}\u{30EA} that cannot fit in its column";
        for width in [300.0, 140.0] {
            let r = rect(12.0, y, width, 22.0);
            g.rrect(r, 4.0, Some(t.card), Some((t.text_secondary, 1.0)));
            g.text(long, r, font(14, 500), t.text, Align::Left);
            y += 26.0;
        }
        // Alignment.
        let aligns = [Align::Left, Align::Center, Align::Right];
        for (i, align) in aligns.into_iter().enumerate() {
            let r = rect(12.0 + 168.0 * i as f32, y, 160.0, 22.0);
            g.rrect(r, 11.0, Some(t.value_pill), None);
            g.text(&format!("{align:?}"), r, font(13, 700), t.text, align);
        }
        y += 28.0;
        // Clipping: the box is shorter than its text.
        let r = rect(12.0, y, 160.0, 8.0);
        g.rrect(r, 0.0, None, Some((t.text_secondary, 1.0)));
        g.text("Clipped to 8 px", r, font(14, 700), t.accent, Align::Left);
        g.line((190.0, y), (330.0, y), t.text, 1.0, false);
        g.line(
            (190.0, y + 8.0),
            (330.0, y + 8.0),
            t.text_secondary,
            1.0,
            true,
        );
        g.line((350.0, y), (500.0, y + 8.0), t.accent, 3.0, true);
        y += 18.0;
        // Icons: every one at 24 px, the first in the navigation pill, then at 16 px.
        for (row, size) in [(0, 24.0f32), (2, 16.0)] {
            for (i, (name, _)) in ICONS.iter().enumerate() {
                let (col, line) = ((i % 13) as f32, (i / 13 + row) as f32);
                let cell = rect(12.0 + col * 38.0, y + line * 34.0, 32.0, 28.0);
                if row == 0 && i == 0 {
                    g.rrect(cell, 14.0, Some(t.nav_pill), None);
                }
                let r = rect(
                    cell.x + (cell.w - size) / 2.0,
                    cell.y + (cell.h - size) / 2.0,
                    size,
                    size,
                );
                g.icon(name, r, t.text);
            }
        }
        y += 4.0 * 34.0 + 4.0;
        // Buttons, a bitmap, a line and a gradient.
        let button = rect(12.0, y, 120.0, 32.0);
        g.rrect(button, 16.0, Some(t.accent), None);
        g.text("Accent", button, font(14, 500), t.on_accent, Align::Center);
        let button = rect(144.0, y, 120.0, 32.0);
        g.rrect(button, 8.0, Some(t.tooltip), Some((t.focus, 2.0)));
        g.text(
            "Focus ring",
            button,
            font(13, 400),
            t.on_tooltip,
            Align::Center,
        );
        let mut pixels = Vec::new();
        for i in 0..16 * 16 {
            let on = (i % 16 / 4 + i / 16 / 4) % 2 == 0;
            pixels.extend_from_slice(if on {
                &[0xD0, 0x90, 0x20, 0xFF]
            } else {
                &[0; 4]
            });
        }
        g.bitmap(7, &pixels, 16, rect(280.0, y, 32.0, 32.0));
        // Already cached: the pixels are not needed again.
        g.bitmap(7, &[], 16, rect(320.0, y, 16.0, 16.0));
        g.polyline(
            &[
                (350.0, y + 30.0),
                (380.0, y + 4.0),
                (410.0, y + 30.0),
                (440.0, y + 4.0),
            ],
            t.accent,
            2.0,
        );
        g.gradient_fill(
            &[
                (450.0, y + 32.0),
                (450.0, y + 10.0),
                (480.0, y),
                (508.0, y + 20.0),
                (508.0, y + 32.0),
            ],
            Color(t.accent.0 & 0x99FF_FFFF),
            Color(t.accent.0 & 0x10FF_FFFF),
        );

        // A line whose color follows the height.
        let stops = [(0.0, Color(0xFFD9_3A3F)), (0.6, t.accent), (1.0, t.accent)];
        let zigzag = [
            (350.0, y + 60.0),
            (380.0, y + 36.0),
            (410.0, y + 60.0),
            (440.0, y + 36.0),
        ];
        g.gradient_line(&zigzag, &stops, y + 36.0, y + 60.0, 2.0);

        // None of these may draw or fail.
        let bad = rect(f32::NAN, 0.0, f32::INFINITY, -4.0);
        let small = rect(0.0, 0.0, 16.0, 16.0);
        g.text("never", bad, font(14, 400), t.text, Align::Left);
        g.text("", small, font(0, 0), t.text, Align::Left);
        g.rrect(bad, f32::NAN, Some(t.accent), Some((t.accent, f32::NAN)));
        g.rrect(small, f32::INFINITY, None, Some((t.accent, -1.0)));
        g.line((f32::NAN, 0.0), (1.0, 1.0), t.accent, 1.0, false);
        g.line((0.0, 0.0), (1.0, 1.0), t.accent, f32::NAN, true);
        g.polyline(&[(f32::NAN, 1.0)], t.accent, 1.0);
        g.polyline(&[], t.accent, 1.0);
        g.icon("no such icon", small, t.text);
        g.icon("cpu", bad, t.text);
        g.bitmap(8, &[1, 2, 3], 16, small);
        g.bitmap(9, &[], 0, small);
        g.bitmap(9, &[], u32::MAX, small);
        g.gradient_fill(&[(0.0, 0.0), (f32::NAN, f32::NAN)], t.accent, t.accent);
        g.gradient_fill(&[(0.0, 5.0), (9.0, 5.0), (4.0, 5.0)], t.accent, t.accent);
        let tri = [(0.0, 0.0), (9.0, 0.0), (4.0, 9.0)];
        g.gradient_fill_between(&tri, &[], 0.0, 9.0);
        g.gradient_fill_between(&tri, &[(f32::NAN, t.accent)], 0.0, 9.0);
        g.gradient_fill_between(&tri, &[(0.0, t.accent)], 9.0, 9.0);
        g.gradient_line(&tri, &[(0.0, t.accent)], f32::NAN, 9.0, 1.0);
        g.gradient_line(&tri, &[(0.0, t.accent)], 0.0, 9.0, f32::NAN);
        assert!(g.scale().is_finite() && g.scale() > 0.0);
        g.push_clip(bad);
        g.rrect(rect(0.0, 0.0, w, h), 0.0, Some(Color(0xFFFF_0000)), None);
        g.pop_clip();
        g.pop_clip();
        // Left open on purpose: `end` must close it.
        g.push_clip(rect(0.0, 0.0, 1.0, 1.0));
        assert_eq!(g.text_width("", font(14, 400)), 0.0);
        assert!(g
            .text_width(&"w".repeat(100_000), font(255, 9999))
            .is_finite());
    }

    /// The reference count that `u` has without the caller's own reference being special:
    /// 1 means the caller is the only holder.
    fn refs(u: &IUnknown) -> u32 {
        // SAFETY: `u` is a live COM object; the AddRef is undone at once.
        unsafe {
            (u.vtable().AddRef)(u.as_raw());
            (u.vtable().Release)(u.as_raw())
        }
    }

    #[test]
    fn only_whole_rows_of_the_screen_are_kept() {
        for (dpi, bottom, kept) in [
            (96.0, 40.0, true),
            (106.0, 40.0, false),
            (106.0, 48.0, true),
        ] {
            let mut g = Gfx::offscreen(64, 64, dpi).expect("gfx");
            let over = rect(8.0, 20.0, 16.0, 20.0);
            let mut frame = |over: Option<Rect>| {
                g.begin(Color(0xFFFF_FFFF));
                g.keep(over, rect(0.0, 0.0, 64.0, bottom));
                assert!(!g.end());
                // At another place in the same rows.
                let started = g.begin_over(rect(30.0, 20.0, 9.0, 20.0));
                assert!(!g.end());
                started
            };
            assert_eq!(frame(Some(over)), kept, "{dpi} {bottom}");
            assert!(!frame(None));
            assert!(!frame(Some(rect(8.0, 25.0, 16.0, 9.0))), "other rows");
        }
    }

    /// The three weights are three different files, none of them faked from another.
    #[test]
    #[ignore = "needs DirectWrite"]
    fn gfx_weights_differ() {
        let mut g = Gfx::offscreen(64, 64, 96.0).expect("gfx");
        let sample = "Hamburgefonstiv 0123456789";
        let widths = WEIGHTS.map(|weight| g.text_width(sample, font(14, weight)));
        println!("widths of {sample:?} at 400, 500, 700: {widths:?}");
        assert!(widths[0] > 50.0);
        assert!(widths[0] < widths[1] && widths[1] < widths[2], "{widths:?}");
        // SAFETY: plain COM calls with pointers to locals.
        unsafe {
            let (mut index, mut exists) = (0u32, windows::core::BOOL(0));
            g.fonts
                .FindFamilyName(FAMILY, &mut index, &mut exists)
                .expect("find family");
            assert!(exists.as_bool());
            assert_eq!(
                g.fonts.GetFontFamilyCount(),
                1,
                "one family, not one per file"
            );
            let family = g.fonts.GetFontFamily(index).expect("family");
            for weight in WEIGHTS {
                let found = family
                    .GetFirstMatchingFont(
                        DWRITE_FONT_WEIGHT(i32::from(weight)),
                        DWRITE_FONT_STRETCH_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                    )
                    .expect("matching font");
                assert_eq!(found.GetWeight().0, i32::from(weight));
                assert_eq!(found.GetSimulations(), DWRITE_FONT_SIMULATIONS_NONE);
            }
        }
    }

    /// Renders the scene to pictures: light and dark, 100% and 150%.
    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn gfx_visual() {
        for (mode, name) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
            for scale in [100u32, 150] {
                let t = resolve(mode, Accent::Teal);
                let (w, h) = (SCENE.0 * scale / 100, SCENE.1 * scale / 100);
                let mut g = Gfx::offscreen(w, h, 96.0 * scale as f32 / 100.0).expect("gfx");
                scene(&mut g, &t);
                assert!(!g.end(), "end reports a lost target");
                let path = out_dir().join(format!("gfx-{name}-{scale}.bmp"));
                g.save_bmp(&path);
                println!("{}", path.display());
            }
        }
    }

    /// The plan's smoke test: a real window, every helper, and nothing left behind.
    #[test]
    #[ignore = "opens a window"]
    fn gfx_smoke() {
        let before = gui_objects();
        {
            let window = TestWindow::new(SCENE.0 as i32, SCENE.1 as i32);
            let mut g = Gfx::new(window.0, 96.0).expect("gfx");
            let t = resolve(Mode::Light, Accent::Teal);
            // Helpers called outside a frame draw nothing and break nothing.
            g.text(
                "outside",
                rect(0.0, 0.0, 99.0, 20.0),
                font(14, 400),
                t.text,
                Align::Left,
            );
            g.icon("cpu", rect(0.0, 0.0, 24.0, 24.0), t.text);
            g.push_clip(rect(0.0, 0.0, 9.0, 9.0));
            assert!(!g.end(), "end without begin is not a lost target");
            let until = Instant::now() + Duration::from_secs(2);
            let mut frames = 0;
            while Instant::now() < until {
                scene(&mut g, &t);
                assert!(!g.end());
                g.resize(SCENE.0, SCENE.1);
                g.set_dpi(96.0);
                frames += 1;
                pump();
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("{frames} frames drawn");
        }
        let after = gui_objects();
        println!("GDI and USER objects: {before:?} before, {after:?} after");
        assert!(after.0.abs_diff(before.0) <= 2);
        assert!(after.1.abs_diff(before.1) <= 2);
    }

    /// Dropping `Gfx` leaves no reference on any of its objects.
    #[test]
    #[ignore = "opens a window"]
    fn gfx_drop_releases_everything() {
        let window = TestWindow::new(SCENE.0 as i32, SCENE.1 as i32);
        let mut g = Gfx::new(window.0, 96.0).expect("gfx");
        scene(&mut g, &resolve(Mode::Light, Accent::Teal));
        assert!(!g.end());
        let d2d: IUnknown = g.d2d.cast().expect("cast");
        let loader: IUnknown = g.loader.cast().expect("cast");
        let target: IUnknown = g.rt.cast().expect("cast");
        let fonts: IUnknown = g.fonts.cast().expect("cast");
        let brush: IUnknown = g.brush.cast().expect("cast");
        println!(
            "before drop: factory {}, loader {}, target {}, collection {}, brush {}",
            refs(&d2d),
            refs(&loader),
            refs(&target),
            refs(&fonts),
            refs(&brush)
        );
        drop(g);
        // Only this test holds them now.
        assert_eq!(refs(&brush), 1);
        assert_eq!(refs(&target), 1);
        assert_eq!(refs(&fonts), 1);
        assert_eq!(refs(&loader), 1, "the loader is unregistered");
        drop((brush, target, fonts));
        // The loader still holds its three font files, and each holds the owner object,
        // which is the factory. Releasing the loader must release all three.
        assert_eq!(refs(&d2d), 4);
        drop(loader);
        assert_eq!(refs(&d2d), 1, "a font file reference outlived the loader");
        println!("after drop: every count is 1, held by this test alone");
    }

    /// Opening and closing the window 50 times must not grow the process.
    #[test]
    #[ignore = "opens windows and measures memory"]
    fn gfx_memory() {
        let t = resolve(Mode::Dark, Accent::Teal);
        let report = |what: &str, m: Mem| {
            let (gdi, user) = gui_objects();
            println!(
                "{what}: {:.2} MB private bytes, {:.2} MB private working set, {gdi} GDI, {user} USER",
                mb(m.private),
                mb(m.private_ws)
            );
        };
        let start = memory();
        report("before the first window", start);
        let mut closed = Vec::new();
        let mut gdi = Vec::new();
        for round in 1..=50 {
            let window = TestWindow::new(853, 959);
            let mut g = Gfx::new(window.0, 96.0).expect("gfx");
            scene(&mut g, &t);
            assert!(!g.end());
            pump();
            if round == 1 {
                let open = memory();
                report("open, first frame drawn", open);
                println!(
                    "open costs {:.2} MB private bytes, {:.2} MB private working set",
                    mb(open.private - start.private),
                    mb(open.private_ws - start.private_ws)
                );
            }
            drop(g);
            drop(window);
            closed.push(memory());
            gdi.push(gui_objects());
            if [1, 2, 5, 10, 20, 30, 40, 50].contains(&round) {
                report(&format!("closed {round:2} times"), closed[round - 1]);
            }
        }
        // The first closes fill caches inside Windows' own libraries; after that it is flat.
        let level = |from: usize, to: usize| {
            median(closed[from..to].iter().map(|m| mb(m.private)).collect())
        };
        let (early, late) = (level(10, 30), level(30, 50));
        println!("median private bytes after close: rounds 11-30 {early:.2} MB, rounds 31-50 {late:.2} MB");
        assert!(late - early < 1.0, "private bytes climb");
        assert!(
            gdi[49].0 <= gdi[0].0 + 2 && gdi[49].1 <= gdi[0].1 + 2,
            "objects climb"
        );
    }
}
