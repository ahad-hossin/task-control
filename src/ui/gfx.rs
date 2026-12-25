//! Direct2D and DirectWrite resources and draw helpers. T12.

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::ui::theme::Color;

/// Rectangle in DIPs.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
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

/// Owns every graphics object. Dropping it frees them all.
pub struct Gfx {}

impl Gfx {
    pub fn new(_hwnd: HWND, _dpi: f32) -> Result<Gfx> {
        todo!()
    }

    pub fn resize(&mut self, _width_px: u32, _height_px: u32) {
        todo!()
    }

    /// Also clears the caches that depend on scale.
    pub fn set_dpi(&mut self, _dpi: f32) {
        todo!()
    }

    pub fn begin(&mut self, _background: Color) {
        todo!()
    }

    /// True when the render target was lost: the caller drops and rebuilds `Gfx`.
    pub fn end(&mut self) -> bool {
        todo!()
    }

    pub fn text(&mut self, _s: &str, _r: Rect, _font: Font, _color: Color, _align: Align) {
        todo!()
    }

    pub fn text_width(&mut self, _s: &str, _font: Font) -> f32 {
        todo!()
    }

    /// Rounded rectangle. `stroke` is color and width.
    pub fn rrect(
        &mut self,
        _r: Rect,
        _radius: f32,
        _fill: Option<Color>,
        _stroke: Option<(Color, f32)>,
    ) {
        todo!()
    }

    pub fn line(
        &mut self,
        _from: (f32, f32),
        _to: (f32, f32),
        _color: Color,
        _width: f32,
        _dotted: bool,
    ) {
        todo!()
    }

    /// Draws the icon named in `icons::ICONS` into the square at `r`.
    pub fn icon(&mut self, _name: &str, _r: Rect, _color: Color) {
        todo!()
    }

    /// Draws premultiplied BGRA pixels, `px * px * 4` bytes, cached under `key`.
    pub fn bitmap(&mut self, _key: u32, _bgra: &[u8], _px: u32, _r: Rect) {
        todo!()
    }

    /// Fills the closed outline `pts` with a vertical gradient.
    pub fn gradient_fill(&mut self, _pts: &[(f32, f32)], _top: Color, _bottom: Color) {
        todo!()
    }
}
