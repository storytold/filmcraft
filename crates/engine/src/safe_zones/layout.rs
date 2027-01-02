//! One safe zone layout: the areas a player's own interface covers, as shares of the frame.
//! Read from a JSON file as untrusted input ([`Layout::parse`]): the file is refused when it is too
//! large, has a part this version does not know, or holds a number or a text outside its limits.
//! Nothing in a layout is ever used as a path or an address.

use serde::Deserialize;
use serde_json::Value;

use super::text::{check_text, is_id, short};

/// The file format this version reads (`"schema": 1`).
pub const SCHEMA: u64 = 1;
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_SHAPES: usize = 200;
pub const MAX_NAME: usize = 80;
pub const MAX_LABEL: usize = 40;
pub const MAX_SOURCE: usize = 500;
pub const MAX_NOTE: usize = 2000;
/// The largest number an aspect may hold, so 1080:1920 can be written as it is.
pub const MAX_ASPECT: u32 = 20_000;
/// Ids that start with this belong to the layouts built into the app.
pub const RESERVED_PREFIX: &str = "filmcraft.";
/// How far a shape may reach over the frame edge: numbers rounded to four places still fit.
const EDGE: f64 = 0.0005;

/// A box in shares of the frame: `x` and `w` of its width, `y` and `h` of its height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeKind {
    Rect(Area),
    /// `radius` is a share of the frame width.
    RoundRect {
        area: Area,
        radius: f64,
    },
    /// Round on screen: `r` is a share of the frame width.
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub kind: ShapeKind,
    /// Empty means no label.
    pub label: String,
    /// Whether the area is filled; a line never is.
    pub fill: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub id: String,
    pub name: String,
    /// The picture shape the layout is made for, as written (width, height).
    pub aspect: (u32, u32),
    pub note: String,
    /// The area that stays free of the player's interface.
    pub free: Area,
    pub shapes: Vec<Shape>,
}

impl Shape {
    /// The box around the shape, in shares of a frame of the shape `aspect`.
    pub fn bounds(&self, aspect: (u32, u32)) -> Area {
        match self.kind {
            ShapeKind::Rect(area) | ShapeKind::RoundRect { area, .. } => area,
            ShapeKind::Circle { cx, cy, r } => {
                // the radius is a share of the width; as a share of the height it is r × width ÷ height
                let ry = r * f64::from(aspect.0) / f64::from(aspect.1.max(1));
                Area { x: cx - r, y: cy - ry, w: 2.0 * r, h: 2.0 * ry }
            }
            ShapeKind::Line { x1, y1, x2, y2 } => Area { x: x1.min(x2), y: y1.min(y2), w: (x1 - x2).abs(), h: (y1 - y2).abs() },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLayout {
    schema: u64,
    id: String,
    name: String,
    aspect: Value,
    #[serde(default)]
    note: String,
    free: RawArea,
    #[serde(default)]
    shapes: Vec<RawShape>,
}

/// A number is kept as it was written until it is checked, so the reason can name its key.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArea {
    x: Option<Value>,
    y: Option<Value>,
    w: Option<Value>,
    h: Option<Value>,
    #[serde(default)]
    source: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawShape {
    #[serde(rename = "type")]
    kind: String,
    x: Option<Value>,
    y: Option<Value>,
    w: Option<Value>,
    h: Option<Value>,
    radius: Option<Value>,
    cx: Option<Value>,
    cy: Option<Value>,
    r: Option<Value>,
    x1: Option<Value>,
    y1: Option<Value>,
    x2: Option<Value>,
    y2: Option<Value>,
    #[serde(default)]
    label: String,
    fill: Option<bool>,
    #[serde(default)]
    source: String,
}

impl Layout {
    /// Read a layout file. The error is a short reason in plain words.
    pub fn parse(bytes: &[u8]) -> Result<Layout, String> {
        let layout = Self::read(bytes)?;
        if layout.id.to_ascii_lowercase().starts_with(RESERVED_PREFIX) {
            return Err(format!("the id `{}` starts with `{RESERVED_PREFIX}`, which is kept for the built-in layouts", short(&layout.id)));
        }
        Ok(layout)
    }

    /// Read a layout that ships with the app: as [`Layout::parse`], but its id may be a reserved one.
    pub(crate) fn parse_built_in(text: &str) -> Result<Layout, String> {
        Self::read(text.as_bytes())
    }

    fn read(bytes: &[u8]) -> Result<Layout, String> {
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("the file is larger than {} KB", MAX_FILE_BYTES / 1024));
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("the file is not valid JSON (line {}, column {})", e.line(), e.column()))?;
        let Some(object) = value.as_object() else {
            return Err("the file must be a JSON object".into());
        };
        match object.get("schema").and_then(Value::as_u64) {
            Some(SCHEMA) => {}
            Some(newer) if newer > SCHEMA => return Err(format!("made for a newer FilmCraft (schema {newer}; this version reads schema {SCHEMA})")),
            _ => return Err(format!("`schema` must be {SCHEMA}")),
        }
        let raw: RawLayout = serde_json::from_value(value).map_err(|e| short(&e.to_string()))?;
        raw.check()
    }

    /// What `safeZones.list` says about the layout.
    pub(crate) fn summary(&self) -> Value {
        serde_json::json!({
            "id": self.id, "name": self.name, "aspect": [self.aspect.0, self.aspect.1], "shapes": self.shapes.len(),
            "free": [self.free.x, self.free.y, self.free.w, self.free.h], "note": self.note,
        })
    }
}

impl RawLayout {
    fn check(self) -> Result<Layout, String> {
        if self.schema != SCHEMA {
            return Err(format!("`schema` must be {SCHEMA}"));
        }
        if !is_id(&self.id) {
            return Err(format!("the id `{}` must be 1 to 64 letters, digits, dots, dashes or underscores", short(&self.id)));
        }
        check_text("the name", &self.name, MAX_NAME, false)?;
        if self.name.trim().is_empty() {
            return Err("the name is empty".into());
        }
        check_text("the note", &self.note, MAX_NOTE, true)?;
        let aspect = aspect(&self.aspect).ok_or_else(|| format!("`aspect` must be two whole numbers from 1 to {MAX_ASPECT}, like [9, 16]"))?;
        if self.shapes.len() > MAX_SHAPES {
            return Err(format!("more than {MAX_SHAPES} shapes"));
        }
        check_text("the source of the free area", &self.free.source, MAX_SOURCE, true)?;
        let free = area("the free area", self.free.x.as_ref(), self.free.y.as_ref(), self.free.w.as_ref(), self.free.h.as_ref())?;
        inside("the free area", free)?;
        let mut shapes = Vec::with_capacity(self.shapes.len());
        for (n, raw) in self.shapes.into_iter().enumerate() {
            shapes.push(raw.check(&format!("shape {}", n + 1), aspect)?);
        }
        Ok(Layout { id: self.id, name: self.name, aspect, note: self.note, free, shapes })
    }
}

impl RawShape {
    fn check(self, what: &str, aspect: (u32, u32)) -> Result<Shape, String> {
        check_text(&format!("the label of {what}"), &self.label, MAX_LABEL, false)?;
        check_text(&format!("the source of {what}"), &self.source, MAX_SOURCE, true)?;
        // the keys each type has; any other key of another type is a mistake, said plainly
        let (kind, own): (ShapeKind, &[&str]) = match self.kind.as_str() {
            "rect" => (ShapeKind::Rect(area(what, self.x.as_ref(), self.y.as_ref(), self.w.as_ref(), self.h.as_ref())?), &["x", "y", "w", "h"]),
            "roundRect" => {
                let area = area(what, self.x.as_ref(), self.y.as_ref(), self.w.as_ref(), self.h.as_ref())?;
                (ShapeKind::RoundRect { area, radius: size(what, "radius", self.radius.as_ref())? }, &["x", "y", "w", "h", "radius"])
            }
            "circle" => {
                let (cx, cy) = (share(what, "cx", self.cx.as_ref())?, share(what, "cy", self.cy.as_ref())?);
                (ShapeKind::Circle { cx, cy, r: size(what, "r", self.r.as_ref())? }, &["cx", "cy", "r"])
            }
            "line" => {
                let (x1, y1) = (share(what, "x1", self.x1.as_ref())?, share(what, "y1", self.y1.as_ref())?);
                let (x2, y2) = (share(what, "x2", self.x2.as_ref())?, share(what, "y2", self.y2.as_ref())?);
                if x1 == x2 && y1 == y2 {
                    return Err(format!("{what}: the two ends of the line are the same point"));
                }
                (ShapeKind::Line { x1, y1, x2, y2 }, &["x1", "y1", "x2", "y2"])
            }
            other => return Err(format!("{what} has the unknown type `{}` (rect, roundRect, circle or line)", short(other))),
        };
        let given = [
            ("x", self.x.as_ref()),
            ("y", self.y.as_ref()),
            ("w", self.w.as_ref()),
            ("h", self.h.as_ref()),
            ("radius", self.radius.as_ref()),
            ("cx", self.cx.as_ref()),
            ("cy", self.cy.as_ref()),
            ("r", self.r.as_ref()),
            ("x1", self.x1.as_ref()),
            ("y1", self.y1.as_ref()),
            ("x2", self.x2.as_ref()),
            ("y2", self.y2.as_ref()),
        ];
        if let Some((key, _)) = given.iter().find(|(key, value)| value.is_some() && !own.contains(key)) {
            return Err(format!("{what}: `{key}` does not belong to a {}", self.kind));
        }
        let line = matches!(kind, ShapeKind::Line { .. });
        if line && self.fill.is_some() {
            return Err(format!("{what}: `fill` does not belong to a line"));
        }
        let shape = Shape { kind, label: self.label, fill: !line && self.fill.unwrap_or(true) };
        inside(what, shape.bounds(aspect))?;
        Ok(shape)
    }
}

/// Two whole numbers from 1 to [`MAX_ASPECT`].
fn aspect(v: &Value) -> Option<(u32, u32)> {
    let part = |v: &Value| v.as_u64().filter(|n| (1..=u64::from(MAX_ASPECT)).contains(n)).and_then(|n| u32::try_from(n).ok());
    match v.as_array()?.as_slice() {
        [w, h] => Some((part(w)?, part(h)?)),
        _ => None,
    }
}

/// A number from 0 to 1.
fn share(what: &str, key: &str, v: Option<&Value>) -> Result<f64, String> {
    match v.map(Value::as_f64) {
        None => Err(format!("{what}: `{key}` is missing")),
        Some(Some(n)) if n.is_finite() && (0.0..=1.0).contains(&n) => Ok(n),
        Some(_) => Err(format!("{what}: `{key}` must be a number from 0 to 1")),
    }
}

/// A width, height or radius: a number from 0 to 1 that is more than 0.
fn size(what: &str, key: &str, v: Option<&Value>) -> Result<f64, String> {
    let n = share(what, key, v)?;
    if n > 0.0 { Ok(n) } else { Err(format!("{what}: `{key}` must be more than 0")) }
}

fn area(what: &str, x: Option<&Value>, y: Option<&Value>, w: Option<&Value>, h: Option<&Value>) -> Result<Area, String> {
    Ok(Area { x: share(what, "x", x)?, y: share(what, "y", y)?, w: size(what, "w", w)?, h: size(what, "h", h)? })
}

fn inside(what: &str, b: Area) -> Result<(), String> {
    if b.x < -EDGE || b.y < -EDGE || b.x + b.w > 1.0 + EDGE || b.y + b.h > 1.0 + EDGE { Err(format!("{what} reaches outside the frame")) } else { Ok(()) }
}
