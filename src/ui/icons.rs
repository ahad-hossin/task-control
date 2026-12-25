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

pub fn parse(_xml: &str) -> Result<Icon, IconError> {
    todo!()
}

/// Icon name and file text. T11 fills this with `include_str!` of `assets/icons/<name>.xml`.
pub const ICONS: &[(&str, &str)] = &[];
