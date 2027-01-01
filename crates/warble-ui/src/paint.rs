// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The list of simple shapes a screen is made of, in the order they are drawn.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};

use crate::color::Color;
use crate::el::{Hole, Picture, Video};
use crate::geom::Rect;
use crate::style::{Fade, Gradient};
use crate::text::{Glyph, Text};

/// What a shape is filled with.
pub mod kind {
    pub const FILL: u32 = 0;
    pub const SHADOW: u32 = 1;
    pub const INNER_SHADOW: u32 = 2;
    pub const MASK: u32 = 3;
    pub const COLOR: u32 = 4;
    pub const PICTURE: u32 = 5;
    pub const VIDEO: u32 = 6;
    pub const RING: u32 = 7;
}

/// One shape, the way the graphics card gets it. Positions are in pixels of the screen.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Shape {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub color: [f32; 4],
    pub color2: [f32; 4],
    /// Gradient: direction, start and end. Shadow: offset, blur and spread. Ring: widths of the four sides. Letter: how
    /// much heavier its edges get.
    pub extra: [f32; 4],
    pub uv: [f32; 4],
    pub clip: [f32; 4],
    pub clip_radii: [f32; 4],
    /// Where the contents fade out: top edge, bottom edge, and how far each fade reaches.
    pub fade: [f32; 4],
    /// Turns the shape around its middle: cosine, sine, then the scale both ways.
    pub turn: [f32; 4],
    pub around: [f32; 2],
    pub kind: u32,
    pub opacity: f32,
}

/// What has to be bound to draw a stretch of shapes.
#[derive(Clone)]
pub enum Source {
    Atlas,
    Picture(Picture, [u32; 2]),
    Video(Arc<dyn Video>),
}

/// Glyphs and icons, before they are found in the atlas.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Sprite {
    Glyph(cosmic_text::CacheKey),
    Icon(Arc<str>, u32, u32),
}

pub struct Batch {
    pub source: Source,
    pub from: u32,
    pub to: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Clip {
    pub rect: Rect,
    pub radii: [f32; 4],
    pub fade: Fade,
    /// The edges the fade is measured from.
    pub edge: (f32, f32),
}

/// Collects shapes.
pub struct Scene {
    pub shapes: Vec<Shape>,
    pub batches: Vec<Batch>,
    pub sprites: Vec<(u32, Sprite)>,
    pub scale: f32,
    /// There is a video in it, so it has to be drawn again for each new picture.
    pub video: bool,
}

impl Scene {
    pub fn new(scale: f32) -> Self {
        Self { shapes: Vec::new(), batches: Vec::new(), sprites: Vec::new(), scale, video: false }
    }

    fn push(&mut self, shape: Shape, source: Source) {
        let at = self.shapes.len() as u32;
        let joins = matches!((self.batches.last().map(|b| &b.source), &source), (Some(Source::Atlas), Source::Atlas));
        if joins {
            if let Some(b) = self.batches.last_mut() {
                b.to = at + 1;
            }
        } else {
            self.batches.push(Batch { source, from: at, to: at + 1 });
        }
        self.shapes.push(shape);
    }
}

/// How the shapes that follow are placed, cut off and faded.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub clip: Clip,
    pub opacity: f32,
    /// Turns and scales about a point: cosine, sine, both scales, and the point.
    pub turn: Option<([f32; 4], [f32; 2])>,
}

/// Draws into a scene. Positions are in logical pixels.
pub struct Painter<'a> {
    pub scene: &'a mut Scene,
    pub text: &'a mut Text,
    pub frame: Frame,
    /// The box of the element being drawn.
    pub rect: Rect,
    /// The text colour of the element being drawn.
    pub color: Color,
    pub now: f64,
    pub holes: Vec<Hole>,
}

/// Moves the edges to whole pixels of the screen.
fn snap(r: Rect, k: f32) -> [f32; 4] {
    let (x, y) = ((r.x * k).round(), (r.y * k).round());
    [x, y, (r.right() * k).round() - x, (r.bottom() * k).round() - y]
}

/// The same, but what is as wide as it is high stays so. At 125 %, one side could be a pixel longer otherwise.
fn snap_even(r: Rect, k: f32) -> [f32; 4] {
    let at = snap(r, k);
    if (r.w - r.h).abs() > 0.01 {
        return at;
    }
    // A hair more, so that sizes which differ by less than anyone sees come out the same.
    let side = (r.w * k + 0.01).round();
    [at[0], at[1], side, side]
}

impl Painter<'_> {
    /// Something is drawn here, which may be over a hole.
    pub fn over_holes(&mut self, r: Rect) {
        let r = r.cross(&self.frame.clip.rect);
        for h in &mut self.holes {
            let c = r.cross(&h.seen);
            if c.w > 0.0 && c.h > 0.0 && !h.under.iter().any(|u| u.cross(&c) == c) {
                h.under.push(c);
            }
        }
    }

    fn snap(&self, r: Rect) -> [f32; 4] {
        snap(r, self.scene.scale)
    }

    /// The same for something with round corners, where a circle stays one.
    fn snap_round(&self, r: Rect, radii: [f32; 4]) -> [f32; 4] {
        if radii.iter().all(|q| *q >= r.w / 2.0 - 0.01) { snap_even(r, self.scene.scale) } else { self.snap(r) }
    }

    fn base(&self, rect: [f32; 4], radii: [f32; 4], kind: u32) -> Shape {
        let k = self.scene.scale;
        let c = &self.frame.clip;
        let half = rect[2].min(rect[3]) / 2.0;
        let (turn, around) = self.frame.turn.unwrap_or(([1.0, 0.0, 1.0, 1.0], [0.0, 0.0]));
        Shape {
            rect,
            radii: radii.map(|r| (r * k).min(half)),
            clip: self.snap_round(c.rect, c.radii),
            clip_radii: c.radii.map(|r| r * k),
            fade: [c.edge.0 * k, c.edge.1 * k, c.fade.top * k, c.fade.bottom * k],
            turn,
            around: around.map(|v| v * k),
            kind,
            opacity: self.frame.opacity,
            ..Shape::default()
        }
    }

    fn off(&self, r: &Rect, spill: f32) -> bool {
        self.frame.turn.is_none() && r.grow(spill).cross(&self.frame.clip.rect).is_empty()
    }

    pub fn fill(&mut self, r: Rect, radii: [f32; 4], color: Color) {
        if color.is_clear() || r.is_empty() || self.off(&r, 0.0) {
            return;
        }
        let mut s = self.base(self.snap_round(r, radii), radii, kind::FILL);
        s.color = color.array();
        s.color2 = s.color;
        self.scene.push(s, Source::Atlas);
    }

    /// Fills without moving the edges to whole pixels, for things that move smoothly.
    pub fn fill_soft(&mut self, r: Rect, radius: f32, color: Color) {
        if color.is_clear() || self.off(&r, 1.0) {
            return;
        }
        let k = self.scene.scale;
        let mut s = self.base([r.x * k, r.y * k, r.w * k, r.h * k], [radius; 4], kind::FILL);
        s.color = color.array();
        s.color2 = s.color;
        self.scene.push(s, Source::Atlas);
    }

    pub fn gradient(&mut self, r: Rect, radii: [f32; 4], g: &Gradient) {
        if r.is_empty() || self.off(&r, 0.0) {
            return;
        }
        let a = g.angle.to_radians();
        let (dx, dy) = (a.sin(), -a.cos());
        let length = (r.w * dx).abs() + (r.h * dy).abs();
        let at = |s: &(Color, f32, f32)| if length > 0.0 { s.1 + s.2 / length } else { s.1 };
        // Drawn in stretches, one between every two colours.
        for (i, pair) in g.stops.windows(2).enumerate() {
            let (from, to) = (at(&pair[0]), at(&pair[1]));
            let first = i == 0;
            let last = i + 2 == g.stops.len();
            let mut s = self.base(self.snap_round(r, radii), radii, kind::FILL);
            s.color = pair[0].0.array();
            s.color2 = pair[1].0.array();
            s.extra = [dx, dy, from, to.max(from + 1e-4)];
            s.uv = [1.0, if first { -1e6 } else { from }, if last { 1e6 } else { to }, 0.0];
            self.scene.push(s, Source::Atlas);
        }
    }

    pub fn shadow(&mut self, r: Rect, radii: [f32; 4], s: &crate::style::Shadow) {
        if s.color.is_clear() || self.off(&r, s.blur + s.spread.abs() + s.x.abs().max(s.y.abs())) {
            return;
        }
        let k = self.scene.scale;
        let mut p =
            self.base(self.snap_round(r, radii), radii, if s.inset { kind::INNER_SHADOW } else { kind::SHADOW });
        // A hairline stays at least one whole pixel wide.
        let hair = |v: f32| if v != 0.0 && v.abs() * k < 1.0 { v.signum() } else { v * k };
        let spread = if s.blur == 0.0 { hair(s.spread) } else { s.spread * k };
        let (x, y) = if s.blur == 0.0 { ((hair(s.x)).round(), (hair(s.y)).round()) } else { (s.x * k, s.y * k) };
        p.extra = [x, y, s.blur * k, if s.blur == 0.0 { (spread * 2.0).round() / 2.0 } else { spread }];
        p.color = s.color.array();
        self.scene.push(p, Source::Atlas);
    }

    /// Draws a border, each side with its own width and colour.
    pub fn border(&mut self, r: Rect, radii: [f32; 4], widths: [f32; 4], colors: [Color; 4]) {
        if widths == [0.0; 4] || self.off(&r, 0.0) {
            return;
        }
        let k = self.scene.scale;
        for i in 0..4 {
            if widths[i] == 0.0
                || colors[i].is_clear()
                || colors[..i].iter().zip(widths).any(|(c, w)| *c == colors[i] && w > 0.0)
            {
                continue;
            }
            let mut s = self.base(self.snap_round(r, radii), radii, kind::RING);
            s.extra = widths.map(|w| if w > 0.0 { (w * k).round().max(1.0) } else { 0.0 });
            // Which sides have this colour.
            s.uv = std::array::from_fn(|j| f32::from(u8::from(colors[j] == colors[i] && widths[j] > 0.0)));
            s.color = colors[i].array();
            self.scene.push(s, Source::Atlas);
        }
    }

    pub fn icon(&mut self, r: Rect, src: &Arc<str>, color: Color) {
        if color.is_clear() || r.is_empty() || self.off(&r, 1.0) {
            return;
        }
        let rect = snap_even(r, self.scene.scale);
        let size = (rect[2] as u32, rect[3] as u32);
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let mut s = self.base(rect, [0.0; 4], kind::MASK);
        s.color = color.array();
        let at = self.scene.shapes.len() as u32;
        self.scene.sprites.push((at, Sprite::Icon(src.clone(), size.0, size.1)));
        self.scene.push(s, Source::Atlas);
    }

    pub fn glyph(&mut self, g: &Glyph, x: f32, baseline: f32, color: Color) {
        let c = &self.frame.clip.rect;
        if self.frame.turn.is_none()
            && (baseline + g.size < c.y || baseline - g.size * 1.5 > c.bottom() || x + g.x > c.right())
        {
            return;
        }
        let k = self.scene.scale;
        let (key, px, py) = Text::key(g, k, (x + g.x) * k, (baseline + g.y) * k);
        let mut s = self.base([px as f32, py as f32, 0.0, 0.0], [0.0; 4], kind::MASK);
        s.color = color.array();
        s.extra[0] = if cfg!(windows) { heavier(color) } else { 0.0 };
        let at = self.scene.shapes.len() as u32;
        self.scene.sprites.push((at, Sprite::Glyph(key)));
        self.scene.push(s, Source::Atlas);
    }

    pub fn picture(&mut self, r: Rect, radii: [f32; 4], of: &Picture, cover: bool) {
        if r.is_empty() || self.off(&r, 0.0) {
            return;
        }
        let rect = self.snap_round(r, radii);
        let mut s = self.base(rect, radii, kind::PICTURE);
        s.color = [1.0; 4];
        s.uv = match of {
            Picture::Pixels { width, height, .. } => fit(rect, *width as f32, *height as f32, cover),
            Picture::Svg(_) => [0.0, 0.0, 1.0, 1.0],
            // Whoever draws picks the frame first.
            Picture::Moving(_) => return,
        };
        self.scene.push(s, Source::Picture(of.clone(), [rect[2] as u32, rect[3] as u32]));
    }

    pub fn video(&mut self, r: Rect, radii: [f32; 4], of: &Arc<dyn Video>, cover: bool) {
        if r.is_empty() || self.off(&r, 0.0) {
            return;
        }
        self.scene.video = true;
        let Some(f) = of.frame() else { return };
        let rect = self.snap(r);
        let mut s = self.base(rect, radii, kind::VIDEO);
        s.color = [1.0; 4];
        s.uv = fit(rect, f.width as f32, f.height as f32, cover);
        self.scene.push(s, Source::Video(of.clone()));
    }
}

/// How much heavier the edges of a letter get, from 0 to 1. Bright letters look thin when they are mixed with a dark
/// background as they are. Browsers and other apps on Windows make up for it, those on other systems hardly do.
fn heavier(c: Color) -> f32 {
    let bright = c.r * 0.299 + c.g * 0.587 + c.b * 0.114;
    0.7 * ((bright - 0.5) / 0.4).clamp(0.0, 1.0)
}

/// The part of a picture that shows in a box of another shape. Beyond 0 and 1 there is nothing.
fn fit(rect: [f32; 4], w: f32, h: f32, cover: bool) -> [f32; 4] {
    let (rw, rh) = (rect[2] / w.max(1.0), rect[3] / h.max(1.0));
    let k = if cover { rw.max(rh) } else { rw.min(rh) };
    let (u, v) = (rect[2] / (w * k), rect[3] / (h * k));
    [(1.0 - u) / 2.0, (1.0 - v) / 2.0, u, v]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bright_letters_get_heavier() {
        let k = |hex| heavier(Color::from_hex(hex).unwrap());
        assert_eq!([k("1f1e1b"), k("73716a")], [0.0; 2]);
        assert!(k("a8a59b") > 0.0 && k("a8a59b") < k("c0bdb3") && k("c0bdb3") < k("f3f1ea"));
        assert!(k("ffffff") <= 1.0);
    }

    #[test]
    fn circles_stay_round_at_every_scale() {
        for k in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            for step in 0..64 {
                let r = Rect::new(step as f32 * 0.37, step as f32 * 1.21, 18.0, 18.0);
                let [x, y, w, h] = snap_even(r, k);
                assert_eq!((w, h), ((18.0 * k + 0.01).round(), (18.0 * k + 0.01).round()), "{r:?} at {k}");
                assert_eq!([x, y], [(r.x * k).round(), (r.y * k).round()]);
            }
        }
        // Everything else ends where the next thing begins.
        let (a, b) = (Rect::new(0.3, 0.0, 18.4, 7.0), Rect::new(18.7, 0.0, 9.0, 7.0));
        let (a, b) = (snap_even(a, 1.25), snap_even(b, 1.25));
        assert_eq!(a[0] + a[2], b[0]);
    }
}
