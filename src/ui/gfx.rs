//! Direct2D and DirectWrite resources and draw helpers. T12.
//!
//! No draw helper panics or passes a non-finite number to Direct2D: a call with a bad
//! rectangle, point or size, or one made outside `begin` and `end`, draws nothing.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::mem::{replace, take};
use std::time::{Duration, Instant};

use windows::core::{w, Error, IUnknown, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, HMODULE, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, UpdateLayeredWindowIndirect, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
};

use crate::ui::icons::{self, IconPath, Seg, ICONS};
use crate::ui::theme::{self, Color};

/// The family name given to the embedded files. The files' own names are not used,
/// because the Medium file calls its family "Roboto Medium".
const FAMILY: PCWSTR = w!("Roboto"); // lang: no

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
/// The blurred picture behind glass is this many times smaller than the window, each way.
const COARSE: u32 = 8;
/// Pixels drawn in one go, more than a full HD screen has. A larger window is drawn one tile after
/// the other, in the same memory. The edges of lines then differ by up to a twelfth of their color
/// from those drawn in one, for not every row lies the same in a tile (measured).
const TILE: u32 = 1 << 21;
/// Pixels read back in one go.
const READ: u32 = 1 << 18;
/// Parts of the window closer together than this many pixels of nothing new are drawn as one.
const SLACK: i64 = 6000;
/// Most parts of the window in one frame.
const MAX_PARTS: usize = 12;
/// How many things may have come or gone between two that stayed.
const REACH: usize = 32;
/// A frame that draws more than this part of the window is a large one.
const LARGE: i64 = 4;
/// The memory for large frames is given back this long after the last one.
const KEEP: Duration = Duration::from_secs(3);
/// Most widths and heights of text kept, 16 bytes each.
const MAX_WIDTHS: usize = 4096;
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

    /// With `d` more on each side.
    fn grown(self, d: f32) -> Rect {
        Rect {
            x: self.x - d,
            y: self.y - d,
            w: (self.w + 2.0 * d).max(0.0),
            h: (self.h + 2.0 * d).max(0.0),
        }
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
    Glass(Rect, f32, ID2D1BitmapBrush),
    /// Its picture, and the pixels of its corner with the reach, and of the reach.
    Shadow(Rect, ID2D1Bitmap, f32, f32),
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
    Bitmap(ID2D1Bitmap, Rect),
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
    /// Who has drawn it.
    #[cfg(test)]
    from: &'static std::panic::Location<'static>,
}

/// The memory that is drawn in, and what it is read through. Both are as wide as the window.
struct Tile {
    target: ID2D1Bitmap1,
    read: ID2D1Bitmap1,
    /// Their heights.
    high: i32,
    rows: i32,
}

/// A 32-bit bitmap in memory, selected into its own DC.
struct Dib {
    hdc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    /// In bytes.
    len: usize,
    /// What the pixels lie in, when that is not the memory of the process.
    map: HANDLE,
}

impl Dib {
    /// `sparse` is for a bitmap of which only some rows are ever drawn: only those use memory.
    fn new(w: u32, h: u32, sparse: bool) -> Result<Dib> {
        // Declared here because the `windows` crate's memory feature is not enabled.
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateFileMappingW(
                file: isize,
                security: *const u8,
                protect: u32,
                high: u32,
                low: u32,
                name: *const u16,
            ) -> isize;
        }
        const PAGE_READWRITE: u32 = 4;
        let len = w as usize * h as usize * 4;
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
        // SAFETY: plain calls with pointers to locals. On failure `Drop` frees what is there.
        unsafe {
            let mut map = HANDLE::default();
            if sparse {
                let (high, low) = ((len as u64 >> 32) as u32, len as u32);
                let none = std::ptr::null();
                let made = CreateFileMappingW(-1, none, PAGE_READWRITE, high, low, none.cast());
                map = HANDLE(made as _);
            }
            let mut dib = Dib {
                hdc: CreateCompatibleDC(None),
                bitmap: HBITMAP::default(),
                old: HGDIOBJ::default(),
                bits: std::ptr::null_mut(),
                len,
                map,
            };
            let mut bits = std::ptr::null_mut();
            let section = Some(map).filter(|m| !m.is_invalid());
            dib.bitmap =
                CreateDIBSection(Some(dib.hdc), &info, DIB_RGB_COLORS, &mut bits, section, 0)?;
            dib.bits = bits.cast();
            dib.old = SelectObject(dib.hdc, dib.bitmap.into());
            Ok(dib)
        }
    }

    /// The pixels, 4 bytes each, blue first.
    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the bitmap holds `len` bytes and lives as long as `self`.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.len)
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: the handles were made in `new` and are not used after this.
        unsafe {
            if !self.bitmap.is_invalid() {
                SelectObject(self.hdc, self.old);
                let _ = DeleteObject(self.bitmap.into());
            }
            let _ = DeleteDC(self.hdc);
            if !self.map.is_invalid() {
                let _ = windows::Win32::Foundation::CloseHandle(self.map);
            }
        }
    }
}

/// Owns every graphics object. Dropping it frees them all.
///
/// The draw helpers only write down what to draw. `end` compares that with the last frame and draws
/// the parts of the window that look different now, and nothing when nothing does. So a caller can
/// say the whole window each time.
///
/// Direct2D draws on a device of our own that runs on the processor (WARP), never on the graphics
/// card, whose driver may hang. The device is told not to spread its work: the target Direct2D
/// makes by itself starts a thread for each processor, which took three times the CPU time for the
/// same picture, no sooner done (measured).
///
/// It draws in a `Tile`. The pixels go into `page` and from there to the
/// window, or, for a window that is glass, with their alpha to its layered child.
///
/// Fields are released in the order written: target resources, the target, fonts, factories.
pub struct Gfx {
    /// What the window shows, or, from `begin` to `end`, what it will show.
    items: Vec<Item>,
    back: Color,
    /// What it showed, without what is known to be the same.
    old: Vec<Item>,
    /// How many of `items` that are.
    same: usize,
    /// All of it has to be drawn.
    whole: bool,
    /// Where in `items` the top layer starts: see `keep`.
    top: Option<usize>,
    /// The blurred picture behind what is in front, while there is such a thing: `[0]` of the
    /// page, `[1]` of the page with the panel. See `snapshot`.
    glass: [Option<ID2D1BitmapBrush>; 2],
    /// Shadows by the pixels of their corner and reach, and their strength in percent.
    shadows: HashMap<(u32, u32, u32), ID2D1Bitmap>,
    /// Keyed by index in `ICONS` and the bits of the size in DIPs.
    icons: HashMap<(usize, u32), Vec<IconGeo>>,
    /// Bitmap and its side in pixels.
    bitmaps: HashMap<u32, (ID2D1Bitmap, u32)>,
    /// Keyed by the stops: the bits of each position, and its color.
    gradients: HashMap<Vec<(u32, u32)>, ID2D1LinearGradientBrush>,
    formats: HashMap<Font, IDWriteTextFormat>,
    /// Widths of lines and heights of paragraphs, by a hash of all they depend on.
    widths: HashMap<u64, f32>,
    /// One brush for every solid color: its color is set before each use.
    brush: ID2D1SolidColorBrush,
    round: ID2D1StrokeStyle,
    dotted: ID2D1StrokeStyle,
    tile: Option<Tile>,
    /// The same object twice: how it is drawn with, and what only it can do.
    rt: ID2D1RenderTarget,
    context: ID2D1DeviceContext,
    device: IDXGIDevice3,
    fonts: IDWriteFontCollection1,
    loader: IDWriteInMemoryFontFileLoader,
    dwrite: IDWriteFactory5,
    d2d: ID2D1Factory,
    /// `None` for a test, which reads `page`.
    hwnd: Option<HWND>,
    /// Target size in pixels.
    size: (u32, u32),
    dpi: f32,
    /// Where what is moving is drawn, from its own place, and how opaque: see `moved`.
    shift: (f32, f32),
    alpha: f32,
    /// How large it is drawn, and the point that stays where it is: see `grown`.
    zoom: (f32, (f32, f32)),
    /// Which picture of `glass` is used now: see `frost`.
    frosted: Option<usize>,
    /// The pixels keep their alpha, and `hwnd` is a layered window.
    clear: bool,
    /// When the last large frame was, until its memory is given back.
    large: Option<Instant>,
    /// As large as the window. Only what was drawn last is sure to be in it.
    page: Option<Dib>,
    drawing: bool,
    clips: Vec<[f32; 4]>,
    /// What does not fit in this frame: see `gallery::tests`.
    #[cfg(test)]
    pub(crate) misfits: Vec<crate::ui::gallery::tests::Misfit>,
    /// Last, so it runs after everything above is released.
    _trim: TrimHeaps,
}

impl Drop for Gfx {
    fn drop(&mut self) {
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

impl TrimHeaps {
    fn now() {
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

impl Drop for TrimHeaps {
    fn drop(&mut self) {
        TrimHeaps::now();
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
        Gfx::on_window(hwnd, hwnd, dpi, false)
    }

    /// For glass: draws with alpha into `layer`, a layered child window that takes the size of the
    /// client area of `hwnd`.
    pub fn layered(hwnd: HWND, layer: HWND, dpi: f32) -> Result<Gfx> {
        Gfx::on_window(hwnd, layer, dpi, true)
    }

    fn on_window(hwnd: HWND, draw: HWND, dpi: f32, clear: bool) -> Result<Gfx> {
        let mut client = RECT::default();
        // SAFETY: `client` outlives the call.
        unsafe { GetClientRect(hwnd, &mut client)? };
        let size = (
            (client.right - client.left).max(1) as u32,
            (client.bottom - client.top).max(1) as u32,
        );
        Gfx::build(Some(draw), size, dpi, clear)
    }

    fn build(hwnd: Option<HWND>, size: (u32, u32), dpi: f32, clear: bool) -> Result<Gfx> {
        let dpi = sane_dpi(dpi);
        // SAFETY: plain COM calls with pointers to locals that outlive each call.
        unsafe {
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let mut device = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_SINGLETHREADED
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device: IDXGIDevice3 = device.ok_or_else(Error::empty)?.cast()?;
            let context = d2d
                .CreateDevice(&device)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetDpi(dpi, dpi);
            let (rt, d2d): (ID2D1RenderTarget, ID2D1Factory) = (context.cast()?, d2d.cast()?);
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
                items: Vec::new(),
                back: Color(0),
                old: Vec::new(),
                same: 0,
                whole: true,
                top: None,
                glass: [None, None],
                shadows: HashMap::new(),
                icons: HashMap::new(),
                bitmaps: HashMap::new(),
                gradients: HashMap::new(),
                formats: HashMap::new(),
                widths: HashMap::new(),
                brush,
                round,
                dotted,
                tile: None,
                rt,
                context,
                device,
                fonts,
                loader,
                dwrite,
                d2d,
                hwnd,
                size,
                dpi,
                shift: (0.0, 0.0),
                alpha: 1.0,
                zoom: (1.0, (0.0, 0.0)),
                frosted: None,
                clear,
                large: None,
                page: None,
                drawing: false,
                clips: Vec::new(),
                #[cfg(test)]
                misfits: Vec::new(),
                _trim: TrimHeaps,
            })
        }
    }

    /// Takes effect at the next `begin`.
    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        let size = (width_px.max(1), height_px.max(1));
        if size != self.size {
            self.size = size;
            self.forget();
            (self.page, self.tile) = (None, None);
            self.glass = [None, None];
        }
    }

    /// Also clears the caches that depend on scale.
    pub fn set_dpi(&mut self, dpi: f32) {
        let dpi = sane_dpi(dpi);
        // SAFETY: plain COM call.
        unsafe { self.rt.SetDpi(dpi, dpi) };
        self.dpi = dpi;
        self.forget();
        self.tile = None;
        self.glass = [None, None];
        self.shadows.clear();
        self.icons.clear();
        self.bitmaps.clear();
    }

    /// The next frame is drawn as a whole, for a window that may have lost what it showed.
    pub fn forget(&mut self) {
        self.whole = true;
        self.top = None;
    }

    /// Once a second: calls `rest` some time after the last large frame.
    pub fn tick(&mut self) {
        if self.large.is_some_and(|at| at.elapsed() > KEEP) {
            self.rest();
        }
    }

    /// Gives back the memory that only a frame needs. The next one takes it again.
    pub fn rest(&mut self) {
        (self.page, self.tile, self.large) = (None, None, None);
        // SAFETY: plain COM calls.
        unsafe {
            self.context.SetTarget(None);
            self.device.Trim();
        }
        TrimHeaps::now();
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
            self.glass[depth] = self.blurred(dark, draw).ok();
        }
    }

    fn blurred(&mut self, dark: bool, draw: impl FnOnce(&mut Gfx)) -> Result<ID2D1BitmapBrush> {
        let (w, h) = (self.size.0.div_ceil(COARSE), self.size.1.div_ceil(COARSE));
        let mut dib = Dib::new(w, h, false)?;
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
        self.draw_parts(&items, ground, &[all], COARSE as i32, &mut dib)?;
        // SAFETY: plain COM calls with pointers to locals; `dib` stays until the pixels are read.
        unsafe {
            // Three boxes of this radius are close to a Gaussian blur of 20 DIPs.
            let sigma = 20.0 * self.scale() / COARSE as f32;
            let radius = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round() as usize;
            blur(dib.pixels(), w as usize, h as usize, radius.max(1));
            for p in dib.pixels().chunks_exact_mut(4) {
                let [b, g, r] = theme::through_glass([p[0], p[1], p[2]], false, dark);
                p.copy_from_slice(&[b, g, r, 0xFF]);
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: self.pixel_format(),
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let size = D2D_SIZE_U {
                width: w,
                height: h,
            };
            let from = dib.pixels().as_ptr().cast();
            let picture = self.rt.CreateBitmap(size, Some(from), w * 4, &props)?;
            let brush = self.rt.CreateBitmapBrush(&picture, None, None)?;
            brush.SetExtendModeX(D2D1_EXTEND_MODE_CLAMP);
            brush.SetExtendModeY(D2D1_EXTEND_MODE_CLAMP);
            Ok(brush)
        }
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
        let brush = self.frosted.and_then(|depth| self.glass[depth].clone());
        let Some(brush) = brush.filter(|_| self.drawing && r.drawable()) else {
            return false;
        };
        self.add(Op::Glass(r, radius, brush), r);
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
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let size = D2D_SIZE_U {
                width: side,
                height: side,
            };
            // SAFETY: `pixels` holds `side` rows of `side * 4` bytes.
            let made = unsafe {
                let from = Some(pixels.as_ptr().cast());
                self.rt.CreateBitmap(size, from, side * 4, &props)
            };
            let Ok(made) = made else { return };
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
    #[cfg_attr(test, track_caller)]
    fn add(&mut self, op: Op, r: Rect) {
        if !self.drawing || self.alpha <= 0.0 {
            return;
        }
        let (all, scale) = (self.bounds(), self.scale());
        let r = self.placed(r).map(|v| v * scale);
        // Halves of pixels, and one more for what Direct2D rounds.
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
            #[cfg(test)]
            from: std::panic::Location::caller(),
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

    /// Draws what has changed. True when that failed for good: the caller drops and rebuilds `Gfx`.
    pub fn end(&mut self) -> bool {
        if !take(&mut self.drawing) {
            return false;
        }
        self.clips.clear();
        #[cfg(test)]
        crate::ui::gallery::tests::look(self);
        let old = take(&mut self.old);
        let parts = match self.whole {
            true => vec![self.bounds()],
            false => merged(changed(&old, &self.items[self.same..]), self.bounds()),
        };
        drop(old);
        if parts.is_empty() {
            return false;
        }
        if parts.iter().map(area).sum::<i64>() > area(&self.bounds()) / LARGE {
            self.large = Some(Instant::now());
        }
        let done = self.show(&parts);
        self.whole = done.is_err();
        done.is_err()
    }

    /// Draws `parts` and hands them to the window.
    fn show(&mut self, parts: &[RECT]) -> Result<()> {
        let mut page = match self.page.take() {
            Some(page) => page,
            None => Dib::new(self.size.0, self.size.1, true)?,
        };
        let items = take(&mut self.items);
        let drawn = self.draw_parts(&items, self.back, parts, 1, &mut page);
        self.items = items;
        drawn?;
        let shown = self.hwnd.is_none_or(|hwnd| match self.clear {
            true => parts
                .iter()
                .all(|part| self.hand_over(hwnd, page.hdc, part)),
            // SAFETY: plain GDI calls; the DC is given back.
            false => unsafe {
                let to = GetDC(Some(hwnd));
                let done = parts.iter().all(|r| {
                    let (w, h) = (r.right - r.left, r.bottom - r.top);
                    let from = Some(page.hdc);
                    BitBlt(to, r.left, r.top, w, h, from, r.left, r.top, SRCCOPY).is_ok()
                });
                ReleaseDC(Some(hwnd), to);
                done
            },
        });
        self.page = Some(page);
        match shown {
            true => Ok(()),
            false => Err(Error::from_thread()),
        }
    }

    /// Hands the pixels of `part` in `from`, laid out as the whole window, to the layered window.
    fn hand_over(&self, hwnd: HWND, from: HDC, part: &RECT) -> bool {
        let size = SIZE {
            cx: self.bounds().right,
            cy: self.bounds().bottom,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        let whole = *part == self.bounds();
        // SAFETY: plain calls with pointers to locals that outlive them. Without a DC of the
        // screen a part would be left out silently (measured).
        unsafe {
            let screen = GetDC(None);
            let done = UpdateLayeredWindowIndirect(
                hwnd,
                &UPDATELAYEREDWINDOWINFO {
                    cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                    hdcDst: screen,
                    pptDst: std::ptr::null(),
                    psize: &size,
                    hdcSrc: from,
                    pptSrc: &POINT::default(),
                    crKey: COLORREF(0),
                    pblend: &blend,
                    dwFlags: ULW_ALPHA,
                    prcDirty: if whole { std::ptr::null() } else { part },
                },
            );
            ReleaseDC(None, screen);
            done.as_bool()
        }
    }

    fn pixel_format(&self) -> D2D1_PIXEL_FORMAT {
        D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: match self.clear {
                true => D2D1_ALPHA_MODE_PREMULTIPLIED,
                false => D2D1_ALPHA_MODE_IGNORE,
            },
        }
    }

    fn make_tile(&self) -> Result<Tile> {
        let (w, h) = self.size;
        // At least as high as a blurred copy.
        let high = (TILE / w).max(h.div_ceil(COARSE)).clamp(1, h);
        // Each tile starts a whole number of DIPs down, so that everything falls on the same part
        // of a pixel as in the first one.
        let step = (1..=64).find(|px| (px * 96) as f32 % self.dpi == 0.0);
        let high = match high < h {
            true => (high - high % step.unwrap_or(1)).max(1),
            false => h,
        };
        let rows = (READ / w).clamp(1, high);
        let make = |options, height| {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: self.pixel_format(),
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: options,
                ..Default::default()
            };
            // SAFETY: plain COM call; the properties outlive it.
            unsafe {
                self.context
                    .CreateBitmap(D2D_SIZE_U { width: w, height }, None, 0, &props)
            }
        };
        Ok(Tile {
            target: make(
                D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                high,
            )?,
            read: make(
                D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                rows,
            )?,
            high: high as i32,
            rows: rows as i32,
        })
    }

    /// Draws `parts` of the picture that `items` make on `back` to the same place in `to`. With
    /// `coarse` above 1 everything, also `parts`, is that many times smaller.
    fn draw_parts(
        &mut self,
        items: &[Item],
        back: Color,
        parts: &[RECT],
        coarse: i32,
        to: &mut Dib,
    ) -> Result<()> {
        let tile = match self.tile.take() {
            Some(tile) => tile,
            None => self.make_tile()?,
        };
        let (wide, high) = (self.size.0 as i32, tile.high);
        let dpi = self.dpi / coarse as f32;
        let row = self.size.0.div_ceil(coarse as u32) as usize;
        let last = parts.iter().map(|r| r.bottom).max().unwrap_or(0);
        for top in (0..last).step_by(high as usize) {
            let band = RECT {
                left: 0,
                top,
                right: wide,
                bottom: top + high,
            };
            let parts: Vec<RECT> = parts.iter().filter_map(|r| meet(r, &band)).collect();
            let Some(used) = parts.iter().copied().reduce(|a, b| join(&a, &b)) else {
                continue;
            };
            // SAFETY: plain COM calls with pointers to locals; each `BeginDraw` has its `EndDraw`,
            // and the pixels are read before `Unmap`.
            unsafe {
                self.context.SetTarget(&tile.target);
                self.rt.BeginDraw();
                for part in &parts {
                    self.draw_part(items, back, part, top, coarse, dpi);
                }
                self.rt.SetDpi(self.dpi, self.dpi);
                self.rt.EndDraw(None, None)?;
                for from in (used.top..used.bottom).step_by(tile.rows as usize) {
                    let rows = RECT {
                        top: from,
                        bottom: used.bottom.min(from + tile.rows),
                        ..used
                    };
                    let part = D2D_RECT_U {
                        left: rows.left as u32,
                        top: (rows.top - top) as u32,
                        right: rows.right as u32,
                        bottom: (rows.bottom - top) as u32,
                    };
                    tile.read.CopyFromBitmap(None, &tile.target, Some(&part))?;
                    let map = tile.read.Map(D2D1_MAP_OPTIONS_READ)?;
                    let out = to.pixels();
                    for r in parts.iter().filter_map(|r| meet(r, &rows)) {
                        let (left, len) = (r.left as usize * 4, (r.right - r.left) as usize * 4);
                        for y in r.top..r.bottom {
                            let from = (y - rows.top) as usize * map.pitch as usize + left
                                - rows.left as usize * 4;
                            let from = std::slice::from_raw_parts(map.bits.add(from), len);
                            let at = y as usize * row * 4 + left;
                            out[at..at + len].copy_from_slice(from);
                        }
                    }
                    tile.read.Unmap()?;
                }
            }
        }
        self.tile = Some(tile);
        Ok(())
    }

    /// Draws the pixels `r` of the picture into the tile, which starts at the row `top`. So each
    /// is always at the same place in it, whatever else is drawn: that alone makes sure that the
    /// edge of a line looks the same each time (measured).
    ///
    /// # Safety
    /// Between `BeginDraw` and `EndDraw`.
    unsafe fn draw_part(
        &mut self,
        items: &[Item],
        back: Color,
        r: &RECT,
        top: i32,
        coarse: i32,
        dpi: f32,
    ) {
        // In whole pixels.
        self.rt.SetDpi(96.0, 96.0);
        self.go(0.0, 0.0, 1.0);
        let place = D2D_RECT_F {
            left: r.left as f32,
            top: (r.top - top) as f32,
            right: r.right as f32,
            bottom: (r.bottom - top) as f32,
        };
        self.rt
            .PushAxisAlignedClip(&place, D2D1_ANTIALIAS_MODE_ALIASED);
        self.rt.Clear(Some(&color_f(back)));
        self.rt.SetDpi(dpi, dpi);
        let up = top as f32 * 96.0 / dpi;
        let seen = RECT {
            left: r.left * coarse,
            top: r.top * coarse,
            right: r.right * coarse,
            bottom: r.bottom * coarse,
        };
        let covers = items.iter().enumerate().filter(|_| coarse == 1);
        let covers = covers.filter_map(|(i, item)| Some((i, item.covers?)));
        let covers: Vec<(usize, RECT)> = covers.filter(|c| meet(&c.1, &seen).is_some()).collect();
        for (i, item) in items.iter().enumerate() {
            let Some(part) = meet(&item.bounds, &seen) else {
                continue;
            };
            let hidden = |c: &(usize, RECT)| c.0 > i && meet(&c.1, &part) == Some(part);
            if covers.iter().any(hidden) {
                continue;
            }
            let [left, top, right, bottom] = item.clip;
            let clipped = left > -MAX_COORD;
            if clipped {
                let clip = D2D_RECT_F {
                    left,
                    top,
                    right,
                    bottom,
                };
                self.go(0.0, -up, 1.0);
                self.rt
                    .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let (zoom, x, y) = item.way;
            self.go(x, y - up, zoom);
            self.draw_op(item, up, coarse == 1);
            if clipped {
                self.rt.PopAxisAlignedClip();
            }
        }
        self.rt.PopAxisAlignedClip();
    }

    /// # Safety
    /// Plain COM call; unsafe only so it can sit inside the callers' draw blocks.
    unsafe fn go(&self, x: f32, y: f32, zoom: f32) {
        self.rt
            .SetTransform(&D2D1_BRUSH_PROPERTIES::moved(x, y, zoom).transform);
    }

    /// Draws `item`, moved and clipped already. The whole picture is moved `up`, and as
    /// large as the window when it is `whole`.
    ///
    /// # Safety
    /// Between `BeginDraw` and `EndDraw`. Everything pointed to is a local or lives in `item`.
    unsafe fn draw_op(&mut self, item: &Item, up: f32, whole: bool) {
        let ink = |c: Color| {
            let mut f = color_f(c);
            f.a *= item.alpha;
            f
        };
        let scale = self.scale();
        let rounded = |r: &Rect, radius: f32| D2D1_ROUNDED_RECT {
            rect: r.d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        match &item.op {
            Op::Glass(r, radius, brush) => {
                // It covers the whole window and does not go along with what is moving.
                let (zoom, dx, dy) = item.way;
                let size = COARSE as f32 / scale / zoom;
                let place = D2D1_BRUSH_PROPERTIES::moved(-dx / zoom, -dy / zoom, size);
                brush.SetTransform(&place.transform);
                brush.SetOpacity(item.alpha);
                let shape = rounded(r, *radius);
                let Some(inner) = item.covers.filter(|_| whole) else {
                    self.rt.FillRoundedRectangle(&shape, brush);
                    return;
                };
                // The large plain middle as a plain rectangle, which takes half the time.
                let out = item.bounds;
                let row = RECT {
                    top: inner.top,
                    bottom: inner.bottom,
                    ..out
                };
                let sides = [
                    RECT {
                        bottom: inner.top,
                        ..out
                    },
                    RECT {
                        top: inner.bottom,
                        ..out
                    },
                    RECT {
                        right: inner.left,
                        ..row
                    },
                    RECT {
                        left: inner.right,
                        ..row
                    },
                ];
                let dips = |r: &RECT| D2D_RECT_F {
                    left: r.left as f32 / scale,
                    top: r.top as f32 / scale,
                    right: r.right as f32 / scale,
                    bottom: r.bottom as f32 / scale,
                };
                let sharp = D2D1_ANTIALIAS_MODE_ALIASED;
                for side in sides.iter().filter(|r| area(r) > 0) {
                    self.go(0.0, -up, 1.0);
                    self.rt.PushAxisAlignedClip(&dips(side), sharp);
                    self.go(dx, dy - up, zoom);
                    self.rt.FillRoundedRectangle(&shape, brush);
                    self.rt.PopAxisAlignedClip();
                }
                self.go(0.0, -up, 1.0);
                let place = D2D1_BRUSH_PROPERTIES::moved(0.0, 0.0, COARSE as f32 / scale);
                brush.SetTransform(&place.transform);
                let mode = self.rt.GetAntialiasMode();
                self.rt.SetAntialiasMode(sharp);
                self.rt.FillRectangle(&dips(&inner), brush);
                self.rt.SetAntialiasMode(mode);
            }
            Op::Shadow(r, picture, part, reach) => {
                // Nine parts: the corners as they are, what lies between them stretched.
                let side = picture.GetPixelSize().width as f32;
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
                    let to = D2D_RECT_F {
                        left: xs[i],
                        top: ys[j],
                        right: xs[i + 1],
                        bottom: ys[j + 1],
                    };
                    let from = D2D_RECT_F {
                        left: from[i],
                        top: from[j],
                        right: from[i + 1],
                        bottom: from[j + 1],
                    };
                    if to.left < to.right && to.top < to.bottom {
                        let how = D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
                        self.rt
                            .DrawBitmap(picture, Some(&to), item.alpha, how, Some(&from));
                    }
                }
            }
            Op::Shaded(r, radius, fill, edge) => {
                let shape = |d: f32| rounded(&r.grown(-d), (radius - d).max(0.0));
                let ends = |c: &(Color, Color)| [(0.0, c.0), (1.0, c.1)];
                let (y0, y1) = (r.y, r.y + r.h);
                if let Some(brush) = self.gradient(&ends(fill), y0, y1, item.alpha) {
                    self.rt.FillRoundedRectangle(&shape(0.0), &brush);
                }
                if let Some(brush) = self.gradient(&ends(edge), y0, y1, item.alpha) {
                    self.rt
                        .DrawRoundedRectangle(&shape(0.5), &brush, 1.0, &self.round);
                }
            }
            Op::Text(text, r, font, color, align) => {
                let Some(format) = self.format(*font) else {
                    return;
                };
                let _ = format.SetTextAlignment(match align {
                    Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                    Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                });
                self.brush.SetColor(&ink(*color));
                // shortcut: emoji are drawn in the text color, because color glyphs cost 8 MB
                // while the window is open (measured); add ENABLE_COLOR_FONT if that is acceptable.
                self.rt.DrawText(
                    text,
                    &format,
                    &r.d2d(),
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            Op::Paragraph(text, (x, y), w, font, color) => {
                let Some(layout) = self.lines(text, *w, *font) else {
                    return;
                };
                self.brush.SetColor(&ink(*color));
                let options = D2D1_DRAW_TEXT_OPTIONS_NONE;
                self.rt
                    .DrawTextLayout(v2!(*x, *y), &layout, &self.brush, options);
            }
            Op::Round(r, radius, color, width) => {
                self.brush.SetColor(&ink(*color));
                let shape = rounded(r, *radius);
                match width {
                    None => self.rt.FillRoundedRectangle(&shape, &self.brush),
                    Some(width) => {
                        self.rt
                            .DrawRoundedRectangle(&shape, &self.brush, *width, &self.round)
                    }
                }
            }
            Op::Line(from, to, color, width, dotted) => {
                let style = if *dotted { &self.dotted } else { &self.round };
                self.brush.SetColor(&ink(*color));
                let (from, to) = (v2!(from.0, from.1), v2!(to.0, to.1));
                self.rt.DrawLine(from, to, &self.brush, *width, style);
            }
            Op::Path(pts, color, width) => {
                let Some(geo) = self.path(pts, width.is_none()) else {
                    return;
                };
                let brush: ID2D1Brush = match color {
                    Ink::Flat(color) => {
                        self.brush.SetColor(&ink(*color));
                        self.brush.clone().into()
                    }
                    Ink::Fade(stops, y0, y1) => {
                        let Some(brush) = self.gradient(stops, *y0, *y1, item.alpha) else {
                            return;
                        };
                        brush.into()
                    }
                };
                match width {
                    None => self.rt.FillGeometry(&geo, &brush, None),
                    Some(width) => self.rt.DrawGeometry(&geo, &brush, *width, &self.round),
                }
            }
            Op::Icon(index, (x, y), size, color) => {
                let key = (*index, size.to_bits());
                if !self.icons.contains_key(&key) {
                    let built = self.build_icon(*index, *size);
                    self.icons.insert(key, built);
                }
                let (zoom, dx, dy) = item.way;
                self.go(x * zoom + dx, y * zoom + dy - up, zoom);
                self.brush.SetColor(&ink(*color));
                for part in &self.icons[&key] {
                    if part.fill {
                        self.rt.FillGeometry(&part.geo, &self.brush, None);
                    }
                    if let Some(width) = part.stroke {
                        self.rt
                            .DrawGeometry(&part.geo, &self.brush, width, &self.round);
                    }
                }
            }
            Op::Bitmap(picture, r) => {
                let how = D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
                self.rt
                    .DrawBitmap(picture, Some(&r.d2d()), item.alpha, how, None);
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
    #[cfg_attr(test, track_caller)]
    pub fn text(&mut self, s: &str, r: Rect, font: Font, color: Color, align: Align) {
        #[cfg(test)]
        let s = &*crate::lang::tests::longer(s);
        if self.drawing && !s.is_empty() && r.drawable() {
            self.add(Op::Text(utf16(s).into(), r, font, color, align), r);
        }
    }

    /// `text` at the right of `r`. Returns the width of what is seen of it.
    #[cfg_attr(test, track_caller)]
    pub fn text_right(&mut self, s: &str, r: Rect, font: Font, color: Color) -> f32 {
        if !self.drawing || s.is_empty() || !r.drawable() {
            return 0.0;
        }
        self.text(s, r, font, color, Align::Right);
        self.text_width(s, font).min(r.w)
    }

    /// Width in DIPs of `s` on one line, untrimmed. 0 when it cannot be measured.
    pub fn text_width(&mut self, s: &str, font: Font) -> f32 {
        #[cfg(test)]
        let s = &*crate::lang::tests::longer(s);
        self.measured((s, font, 0), |g| {
            let format = g.format(font)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            // SAFETY: the text and `metrics` outlive the calls.
            unsafe {
                let layout = g
                    .dwrite
                    .CreateTextLayout(&utf16(s), &format, MAX_COORD, MAX_COORD);
                layout.ok()?.GetMetrics(&mut metrics).ok()?;
            }
            Some(metrics.widthIncludingTrailingWhitespace)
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
    #[cfg_attr(test, track_caller)]
    pub fn paragraph(
        &mut self,
        s: &str,
        (x, y): (f32, f32),
        w: f32,
        font: Font,
        color: Option<Color>,
    ) -> f32 {
        #[cfg(test)]
        let s = &*crate::lang::tests::longer(s);
        if s.is_empty() || !finite((x, y)) || !w.is_finite() || w < 1.0 {
            return 0.0;
        }
        let text: String = s.chars().take(MAX_PARAGRAPH_CHARS).collect();
        let lines = text.lines().map(utf16_line);
        let text: Vec<u16> = lines.collect::<Vec<_>>().join(&u16::from(b'\n'));
        let height = self.measured((&text, font, w.to_bits()), |g| {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            // SAFETY: `metrics` outlives the call.
            unsafe { g.lines(&text, w, font)?.GetMetrics(&mut metrics).ok()? };
            Some(metrics.height)
        });
        if let Some(color) = color {
            let r = Rect { x, y, w, h: height };
            let op = Op::Paragraph(text.into(), (x, y), w, font, color);
            self.add(op, r.grown(f32::from(font.size)));
        }
        height
    }

    fn lines(&mut self, text: &[u16], w: f32, font: Font) -> Option<IDWriteTextLayout> {
        let format = self.format(font)?;
        // SAFETY: plain COM calls; the text outlives them.
        unsafe {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let layout = self.dwrite.CreateTextLayout(text, &format, w, MAX_COORD);
            let layout = layout.ok()?;
            layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP).ok()?;
            let near = DWRITE_PARAGRAPH_ALIGNMENT_NEAR;
            layout.SetParagraphAlignment(near).ok()?;
            // As the descriptions in the panels of `docs/ui-notes.md`.
            let line = (f32::from(font.size) * 1.4).round();
            let base = (line * 0.75).round();
            let even = DWRITE_LINE_SPACING_METHOD_UNIFORM;
            layout.SetLineSpacing(even, line, base).ok()?;
            Some(layout)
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

    /// Cached brush for `stops`, set to run from `y0` down to `y1`. `None` unless `y0 < y1`.
    fn gradient(
        &mut self,
        stops: &[(f32, Color)],
        y0: f32,
        y1: f32,
        alpha: f32,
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
            brush.SetOpacity(alpha);
        }
        Some(brush)
    }

    /// Where what is moving goes: how large, and how far from its place.
    fn way(&self) -> (f32, f32, f32) {
        let (zoom, point) = self.zoom;
        let to = |p: f32, shift: f32| p * (1.0 - zoom) + shift;
        (zoom, to(point.0, self.shift.0), to(point.1, self.shift.1))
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

/// A number of COM structs hold a matrix whose type cannot be named here: see `v2!`.
trait Moved {
    /// With a matrix that makes `zoom` times as large and then moves.
    fn moved(x: f32, y: f32, zoom: f32) -> Self;
}

impl Moved for D2D1_BRUSH_PROPERTIES {
    fn moved(x: f32, y: f32, zoom: f32) -> Self {
        let mut holder = Self::default();
        (holder.transform.m11, holder.transform.m22) = (zoom, zoom);
        (holder.transform.m31, holder.transform.m32) = (x, y);
        holder
    }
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

    use super::{Align, Gfx, Op, DWRITE_TEXT_METRICS};

    /// A text as it is seen. Places are left, top, right and bottom in DIPs of the window.
    pub(crate) struct Drawn {
        /// What has a higher number lies over it.
        pub order: usize,
        pub text: String,
        pub seen: [f32; 4],
        /// Width of the text, or of the longest word where it is wrapped.
        pub need: f32,
        pub room: f32,
        pub cut: bool,
        /// The surfaces over it, with their numbers.
        pub over: Vec<(usize, [f32; 4])>,
        pub from: &'static std::panic::Location<'static>,
    }

    /// Whether all of `a` is inside of `b`.
    pub(crate) fn within(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] >= b[0] && a[1] >= b[1] && a[2] <= b[2] && a[3] <= b[3]
    }

    impl Gfx {
        /// Draws into memory instead of a window. `w` and `h` are in pixels.
        pub(crate) fn offscreen(w: u32, h: u32, dpi: f32) -> Result<Gfx> {
            Gfx::in_memory(w, h, dpi, false)
        }

        /// The same with an alpha, as in a window that is glass.
        pub(crate) fn offscreen_clear(w: u32, h: u32, dpi: f32) -> Result<Gfx> {
            Gfx::in_memory(w, h, dpi, true)
        }

        fn in_memory(w: u32, h: u32, dpi: f32, clear: bool) -> Result<Gfx> {
            let mut gfx = Gfx::build(None, (w, h), dpi, clear)?;
            gfx.page = Some(super::Dib::new(w, h, false)?);
            Ok(gfx)
        }

        pub(crate) fn hdc(&self) -> HDC {
            self.page.as_ref().expect("an off-screen Gfx").hdc
        }

        /// What was drawn, 4 bytes a pixel. Call after `end`.
        pub(crate) fn drawn(&self) -> &[u8] {
            let dc = self.page.as_ref().expect("an off-screen Gfx");
            // SAFETY: the bitmap holds `len` bytes and lives as long as `dc`.
            unsafe {
                let _ = GdiFlush();
                std::slice::from_raw_parts(dc.bits, dc.len)
            }
        }

        /// Every text that is seen of the last frame, with what may lie over it.
        pub(crate) fn texts(&mut self) -> Vec<Drawn> {
            let items = std::mem::take(&mut self.items);
            let scale = self.scale();
            let edge = [
                0.0,
                0.0,
                self.size.0 as f32 / scale,
                self.size.1 as f32 / scale,
            ];
            let mut out = Vec::new();
            for (order, item) in items.iter().enumerate() {
                // On its way in or out: it is looked at when it is there.
                if item.alpha < 1.0 {
                    continue;
                }
                // Where its letters are, how wide it is, and how much of that has room.
                let (text, at, need, room) = match &item.op {
                    Op::Text(text, r, font, _, align) => {
                        let text = String::from_utf16_lossy(text);
                        let need = self.text_width(&text, *font);
                        let (w, high) = (need.min(r.w), f32::from(font.size));
                        let x = match align {
                            Align::Left => r.x,
                            Align::Center => r.x + (r.w - w) / 2.0,
                            Align::Right => r.x + r.w - w,
                        };
                        let y = r.y + (r.h - high) / 2.0;
                        (text, [x, y, x + w, y + high], need, r.w)
                    }
                    Op::Paragraph(text, (x, y), w, font, _) => {
                        let Some(lines) = self.lines(text, *w, *font) else {
                            continue;
                        };
                        let mut m = DWRITE_TEXT_METRICS::default();
                        // SAFETY: plain COM calls; `m` outlives them.
                        let word = unsafe {
                            let _ = lines.GetMetrics(&mut m);
                            lines.DetermineMinWidth().unwrap_or(0.0)
                        };
                        let text = String::from_utf16_lossy(text);
                        // A word that is broken is cut too.
                        (text, [*x, *y, x + m.width, y + m.height], word, *w)
                    }
                    _ => continue,
                };
                let (zoom, dx, dy) = item.way;
                let at = [
                    at[0] * zoom + dx,
                    at[1] * zoom + dy,
                    at[2] * zoom + dx,
                    at[3] * zoom + dy,
                ];
                let clip = [
                    item.clip[0].max(edge[0]),
                    item.clip[1].max(edge[1]),
                    item.clip[2].min(edge[2]),
                    item.clip[3].min(edge[3]),
                ];
                let seen = [
                    at[0].max(clip[0]),
                    at[1].max(clip[1]),
                    at[2].min(clip[2]),
                    at[3].min(clip[3]),
                ];
                let over = items[order + 1..].iter().zip(order + 1..);
                let over = over.filter_map(|(i, n)| {
                    let r = i.covers?;
                    let r = [r.left, r.top, r.right, r.bottom].map(|v| v as f32 / scale);
                    Some((n, r))
                });
                let over: Vec<_> = over.collect();
                if seen[0] >= seen[2]
                    || seen[1] >= seen[3]
                    || over.iter().any(|(_, r)| within(seen, *r))
                {
                    continue;
                }
                let beside = (seen[0] - at[0]).max(at[2] - seen[2]);
                out.push(Drawn {
                    order,
                    text,
                    seen,
                    need,
                    room: room.min(need - beside),
                    cut: need > room + 0.5 || beside > 0.5,
                    over,
                    from: item.from,
                });
            }
            self.items = items;
            out
        }

        /// Puts `ground`, laid out as the window, under what was drawn with an alpha.
        pub(crate) fn lay_over(&mut self, ground: &[u8]) {
            self.forget();
            let dc = self.page.as_mut().expect("an off-screen Gfx");
            for (p, q) in dc.pixels().chunks_exact_mut(4).zip(ground.chunks_exact(4)) {
                let rest = 255 - u32::from(p[3]);
                for c in 0..3 {
                    p[c] = (u32::from(p[c]) + (u32::from(q[c]) * rest + 127) / 255).min(255) as u8;
                }
                p[3] = 255;
            }
        }

        /// Writes what was drawn as a 24-bit BMP. Call after `end`.
        pub(crate) fn save_bmp(&self, path: &Path) {
            if crate::ui::gallery::tests::write(path, &self.misfits) {
                return;
            }
            let (w, h) = (self.size.0 as usize, self.size.1 as usize);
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

    /// What the compositor puts under a glass window of `w` by `h` pixels: colors, and a white and
    /// a dark window behind it, blurred.
    pub(crate) fn desktop(w: usize, h: usize, dark: bool) -> Vec<u8> {
        let mut px = vec![255u8; w * h * 4];
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
            let spot = |cx: f32, cy: f32, r: f32| {
                (1.0 - ((x - cx).hypot(y - cy) / r)).clamp(0.0, 1.0).powi(2)
            };
            let (a, b, c) = (
                spot(0.0, 0.1, 0.6),
                spot(0.9, 0.0, 0.7),
                spot(0.5, 0.9, 0.8),
            );
            let mix = |base: f32, one: f32, two: f32, three: f32| {
                (base + a * one + b * two + c * three).clamp(0.0, 255.0) as u8
            };
            p[0] = mix(130.0, 90.0, 60.0, -90.0);
            p[1] = mix(80.0, 20.0, -20.0, 60.0);
            p[2] = mix(40.0, -10.0, 190.0, 170.0);
            if (0.0..0.35).contains(&x) && (0.45..0.7).contains(&y) {
                p[..3].fill(250);
            }
            if (0.45..0.7).contains(&x) && y < 0.2 {
                p[..3].fill(24);
            }
        }
        super::blur(&mut px, w, h, 24);
        for p in px.chunks_exact_mut(4) {
            let [b, g, r] = crate::ui::theme::through_glass([p[0], p[1], p[2]], false, dark);
            p[..3].copy_from_slice(&[b, g, r]);
        }
        px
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
    fn blur_spreads_and_keeps_flat_color() {
        let mut flat = vec![200u8; 8 * 4 * 4];
        super::blur(&mut flat, 8, 4, 3);
        assert!(flat.iter().all(|v| *v == 200));
        let mut dot = vec![0u8; 21 * 21 * 4];
        dot[(10 * 21 + 10) * 4..][..3].fill(255);
        super::blur(&mut dot, 21, 21, 3);
        let at = |x: usize, y: usize| dot[(y * 21 + x) * 4];
        assert!(at(10, 10) < 40 && at(12, 10) > 0 && at(10, 12).abs_diff(at(12, 10)) <= 1);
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

    fn part(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn only_what_changed_is_drawn() {
        let item = |x: i32, color: u32| Item {
            bounds: part(x, 0, x + 10, 10),
            way: (1.0, 0.0, 0.0),
            alpha: 1.0,
            clip: [0.0; 4],
            covers: None,
            from: std::panic::Location::caller(),
            op: Op::Round(rect(0.0, 0.0, 1.0, 1.0), 0.0, Color(color), None),
        };
        let old: Vec<Item> = (0..100).map(|i| item(i * 10, 1)).collect();
        let at = |new: &[Item]| -> Vec<i32> { changed(&old, new).iter().map(|r| r.left).collect() };
        assert!(at(&old).is_empty());
        let mut new = old.clone();
        new[7] = item(70, 2);
        new.insert(20, item(5, 3));
        new.remove(51);
        assert_eq!(at(&new), [70, 70, 5, 500]);
        assert_eq!(at(&old[..98]), [980, 990]);
        // Two that change places: one of them stays.
        let mut new = old.clone();
        new.swap(3, 4);
        assert_eq!(at(&new).len(), 2);
    }

    #[test]
    fn parts_close_together_are_one() {
        let all = part(0, 0, 1000, 1000);
        let (a, b) = (part(0, 0, 50, 20), part(0, 22, 50, 40));
        assert_eq!(merged(vec![a, b], all), [part(0, 0, 50, 40)]);
        let far = part(900, 900, 950, 920);
        assert_eq!(merged(vec![a, far], all), [a, far]);
        let many =
            (0..400).map(|i| part(i % 20 * 50, i / 20 * 50, i % 20 * 50 + 4, i / 20 * 50 + 4));
        let many: Vec<RECT> = many.collect();
        let few = merged(many.clone(), all);
        assert!(few.len() <= MAX_PARTS);
        let held = |r: &RECT| few.iter().any(|f| meet(f, r) == Some(*r));
        assert!(many.iter().all(held));
        assert_eq!(merged(vec![part(0, 0, 1000, 900)], all), [all]);
    }

    /// A frame after another one is the same picture as one drawn from nothing.
    #[test]
    fn a_changed_frame_is_the_whole_picture() {
        for (dpi, clear) in [(96.0, false), (120.0, true), (144.0, false), (168.0, true)] {
            let make = if clear {
                Gfx::offscreen_clear
            } else {
                Gfx::offscreen
            };
            let (mut used, mut full) = (make(700, 640, dpi).unwrap(), make(700, 640, dpi).unwrap());
            let frame = |g: &mut Gfx, i: usize| {
                let t = resolve(Mode::Dark, Accent::Teal);
                scene(g, &t);
                g.pop_clip();
                let s = format!("{} of {i}", i * 7);
                g.text(
                    &s,
                    rect(20.3, 300.7, 90.0, 22.0),
                    font(13, 400),
                    t.text,
                    Align::Right,
                );
                // Not by half a pixel, where the shadow may take either of two.
                g.moved((i as f32 * 3.1, 0.0), 0.7);
                g.shadow(rect(200.0, 100.0, 90.0, 60.0), 8.0, 20.0, 0.5);
                g.rrect(
                    rect(200.0, 100.0, 90.0, 60.0),
                    8.0,
                    Some(t.card),
                    Some((t.text, 1.0)),
                );
                g.grown((50.0, 50.0), 0.9 + i as f32 * 0.02, 1.0);
                g.paragraph(&s, (60.0, 60.0), 40.0, font(12, 400), Some(t.text));
                assert!(!g.end());
            };
            for i in 0..5 {
                frame(&mut used, i);
                full.forget();
                frame(&mut full, i);
                assert!(used.drawn() == full.drawn(), "{dpi}, frame {i}");
            }
        }
    }

    #[test]
    fn the_top_layer_comes_off_again() {
        let mut g = Gfx::offscreen(64, 64, 96.0).unwrap();
        g.begin(Color(0xFFFF_FFFF));
        g.keep(false);
        assert!(!g.end() && !g.begin_over());
        g.begin(Color(0xFFFF_FFFF));
        g.rrect(
            rect(0.0, 0.0, 9.0, 9.0),
            0.0,
            Some(Color(0xFF00_0000)),
            None,
        );
        g.keep(true);
        g.rrect(
            rect(20.0, 20.0, 9.0, 9.0),
            0.0,
            Some(Color(0xFF00_0000)),
            None,
        );
        assert!(!g.end() && g.begin_over());
        g.rrect(
            rect(40.0, 40.0, 9.0, 9.0),
            0.0,
            Some(Color(0xFF00_0000)),
            None,
        );
        assert!(!g.end());
        let dark = [4, 24, 44].map(|at| g.drawn()[(at * 64 + at) * 4] == 0);
        assert_eq!(dark, [true, false, true]);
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
