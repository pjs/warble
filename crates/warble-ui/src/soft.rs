// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Draws a scene without a graphics card. Some take a quarter of a second to open, and nobody should have to look at
//! nothing for that long, so the first pictures come from here. They look the same: every formula is the one in
//! `shapes.wgsl`, and a change there has to be made here, too. The tests compare the two.

use std::collections::HashMap;

use crate::Color;
use crate::el::Picture;
use crate::gpu::pixels;
use crate::paint::{Scene, Shape, Source, Sprite, kind};
use crate::svg::Svgs;
use crate::text::Text;

/// What a shape is filled with: one byte for each pixel, or four that are multiplied already.
struct Map {
    w: u32,
    h: u32,
    data: Vec<u8>,
    bytes: usize,
    /// How far the middle of the letter is from where it is written.
    at: (f32, f32),
}

impl Map {
    fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        let at = (y as usize * self.w as usize + x as usize) * self.bytes;
        if self.bytes == 1 {
            return [f32::from(self.data[at]) / 255.0; 4];
        }
        std::array::from_fn(|c| f32::from(self.data[at + c]) / 255.0)
    }

    /// The color at a point, mixed from the four pixels around it. Around a letter there is nothing, and a picture goes on
    /// with its last pixels.
    fn look(&self, x: f32, y: f32, goes_on: bool) -> [f32; 4] {
        let (x, y) = (x - 0.5, y - 0.5);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let (x, y) = (x.floor() as i32, y.floor() as i32);
        let (w, h) = (self.w as i32, self.h as i32);
        let one = |x: i32, y: i32| {
            if goes_on {
                self.texel(x.clamp(0, w - 1), y.clamp(0, h - 1))
            } else if (0..w).contains(&x) && (0..h).contains(&y) {
                self.texel(x, y)
            } else {
                [0.0; 4]
            }
        };
        if fx == 0.0 && fy == 0.0 {
            return one(x, y);
        }
        let (a, b, c, d) = (one(x, y), one(x + 1, y), one(x, y + 1), one(x + 1, y + 1));
        std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
    }

    /// See `shrunk` in the shader.
    fn shrunk(&self, u: f32, v: f32, px: (f32, f32)) -> [f32; 4] {
        let (w, h) = (self.w as f32, self.h as f32);
        let n = |px: f32, size: f32| ((px.abs() * size / 1.5).ceil() as i32).clamp(1, 6);
        let (nx, ny) = (n(px.0, w), n(px.1, h));
        let mut sum = [0.0; 4];
        for y in 0..ny {
            for x in 0..nx {
                let at = |i: i32, n: i32| (i as f32 + 0.5) / n as f32 - 0.5;
                let c = self.look((u + at(x, nx) * px.0) * w, (v + at(y, ny) * px.1) * h, true);
                (0..4).for_each(|i| sum[i] += c[i]);
            }
        }
        sum.map(|c| c / (nx * ny) as f32)
    }
}

#[derive(Clone, Copy)]
struct Box4 {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl From<[f32; 4]> for Box4 {
    fn from([x, y, w, h]: [f32; 4]) -> Self {
        Self { x, y, w, h }
    }
}

/// How far a point is from the edge of a rounded box. Inside is negative.
fn edge(x: f32, y: f32, r: Box4, radii: &[f32; 4]) -> f32 {
    let (hw, hh) = (r.w * 0.5, r.h * 0.5);
    let (qx, qy) = (x - (r.x + hw), y - (r.y + hh));
    let (left, right) = if qy < 0.0 { (radii[0], radii[1]) } else { (radii[3], radii[2]) };
    let c = if qx > 0.0 { right } else { left };
    let (dx, dy) = (qx.abs() - hw + c, qy.abs() - hh + c);
    let (ox, oy) = (dx.max(0.0), dy.max(0.0));
    let out = if ox == 0.0 || oy == 0.0 { ox + oy } else { (ox * ox + oy * oy).sqrt() };
    dx.max(dy).min(0.0) + out - c
}

fn cover(x: f32, y: f32, r: Box4, radii: &[f32; 4]) -> f32 {
    (0.5 - edge(x, y, r, radii)).clamp(0.0, 1.0)
}

fn erf(x: f32) -> f32 {
    let s = if x == 0.0 { 0.0 } else { x.signum() };
    let a = x.abs();
    let mut r = 1.0 + (0.278_393 + (0.230_389 + 0.078_108 * (a * a)) * a) * a;
    r *= r;
    s - s / (r * r)
}

/// A rounded box blurred the way a browser blurs a shadow.
fn blurred(x: f32, y: f32, r: Box4, corner: f32, sigma: f32) -> f32 {
    let (hw, hh) = (r.w * 0.5, r.h * 0.5);
    let (qx, qy) = (x - (r.x + hw), y - (r.y + hh));
    let (low, high) = (qy - hh, qy + hh);
    let (start, end) = ((-3.0 * sigma).clamp(low, high), (3.0 * sigma).clamp(low, high));
    let step = (end - start) / 6.0;
    let mut at = start + step * 0.5;
    let mut v = 0.0;
    for _ in 0..6 {
        let g = (-(at * at) / (2.0 * sigma * sigma)).exp() / (std::f32::consts::TAU.sqrt() * sigma);
        let d = (hh - corner - (qy - at).abs()).min(0.0);
        let c = hw - corner + (corner * corner - d * d).max(0.0).sqrt();
        let k = std::f32::consts::FRAC_1_SQRT_2 / sigma;
        v += 0.5 * (erf((qx + c) * k) - erf((qx - c) * k)) * g * step;
        at += step;
    }
    v
}

fn soft(x: f32, y: f32, r: Box4, radii: &[f32; 4], blur: f32) -> f32 {
    if r.w <= 0.0 || r.h <= 0.0 {
        return 0.0;
    }
    if blur <= 0.0 {
        return cover(x, y, r, radii);
    }
    let corner = radii.iter().fold(0.0f32, |a, b| a.max(*b)).min(r.w.min(r.h) * 0.5);
    blurred(x, y, r, corner, blur * 0.5)
}

fn multiplied(c: &[f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

fn times(c: [f32; 4], k: f32) -> [f32; 4] {
    c.map(|v| v * k)
}

fn is_straight(s: &Shape) -> bool {
    s.turn[0] == 1.0 && s.turn[2] == 1.0 && s.turn[3] == 1.0
}

/// How far a shape reaches out of its box.
fn spill(s: &Shape) -> f32 {
    match s.kind {
        kind::SHADOW => s.extra[2] * 1.5 + s.extra[3].max(0.0) + s.extra[0].abs().max(s.extra[1].abs()) + 2.0,
        kind::MASK | kind::COLOR => 0.0,
        _ => 1.0,
    }
}

/// What a shape has at a point, before it is cut off and faded. See `fill` in the shader.
fn fill(s: &Shape, map: Option<&Map>, x: f32, y: f32) -> [f32; 4] {
    let r = Box4::from(s.rect);
    let color = multiplied(&s.color);
    let part = || ((x - r.x) / r.w.max(1.0), (y - r.y) / r.h.max(1.0));
    match s.kind {
        kind::FILL => {
            let c = cover(x, y, r, &s.radii);
            if s.uv[0] <= 0.5 || c == 0.0 {
                return times(color, c);
            }
            let span = (r.w * s.extra[0]).abs() + (r.h * s.extra[1]).abs();
            let along = (x - (r.x + r.w * 0.5)) * s.extra[0] + (y - (r.y + r.h * 0.5)) * s.extra[1];
            let k = along / span.max(1.0) + 0.5;
            if k < s.uv[1] || k >= s.uv[2] {
                return [0.0; 4];
            }
            let m = ((k - s.extra[2]) / (s.extra[3] - s.extra[2])).clamp(0.0, 1.0);
            let far = multiplied(&s.color2);
            std::array::from_fn(|i| (color[i] * (1.0 - m) + far[i] * m) * c)
        }
        kind::SHADOW => {
            let out = 1.0 - cover(x, y, r, &s.radii);
            if out == 0.0 {
                return [0.0; 4];
            }
            let [dx, dy, blur, by] = s.extra;
            let to = Box4 { x: r.x + dx - by, y: r.y + dy - by, w: r.w + by * 2.0, h: r.h + by * 2.0 };
            let radii = s.radii.map(|r| if r > 0.0 { (r + by).max(0.0) } else { 0.0 });
            times(color, soft(x, y, to, &radii, blur) * out)
        }
        kind::INNER_SHADOW => {
            let c = cover(x, y, r, &s.radii);
            if c == 0.0 {
                return [0.0; 4];
            }
            let [dx, dy, blur, by] = s.extra;
            let to = Box4 { x: r.x + dx + by, y: r.y + dy + by, w: r.w - by * 2.0, h: r.h - by * 2.0 };
            times(color, (1.0 - soft(x, y, to, &s.radii.map(|r| (r - by).max(0.0)), blur)) * c)
        }
        kind::MASK | kind::COLOR => {
            let Some(map) = map else { return [0.0; 4] };
            let (u, v) = part();
            let c = map.look(u * map.w as f32, v * map.h as f32, false);
            if s.kind == kind::COLOR {
                return times(c, s.color[3]);
            }
            times(color, c[0] + c[0] * (1.0 - c[0]) * s.extra[0])
        }
        kind::PICTURE => {
            let Some(map) = map else { return [0.0; 4] };
            let (u, v) = part();
            let (u, v) = (s.uv[0] + u * s.uv[2], s.uv[1] + v * s.uv[3]);
            let c = cover(x, y, r, &s.radii);
            // The middle of a pixel may lie right on the edge, and then it is inside.
            let inside = |v: f32| (-1e-5..=1.0 + 1e-5).contains(&v);
            if c == 0.0 || !inside(u) || !inside(v) {
                return [0.0; 4];
            }
            times(map.shrunk(u, v, (s.uv[2] / r.w.max(1.0), s.uv[3] / r.h.max(1.0))), c)
        }
        kind::RING => {
            let w = s.extra;
            let c = cover(x, y, r, &s.radii);
            let inner = Box4 { x: r.x + w[3], y: r.y + w[0], w: r.w - w[3] - w[1], h: r.h - w[0] - w[2] };
            let most = w.iter().fold(f32::MIN, |a, b| a.max(*b));
            let hole = if inner.w > 0.0 && inner.h > 0.0 {
                cover(x, y, inner, &s.radii.map(|r| (r - most).max(0.0)))
            } else {
                0.0
            };
            let ring = c * (1.0 - hole);
            if ring == 0.0 {
                return [0.0; 4];
            }
            // The corner between two sides runs from the outer corner to the inner one.
            let least = w.iter().fold(f32::MAX, |a, b| a.min(b.max(0.001)));
            let far = [y - r.y, r.x + r.w - x, r.y + r.h - y, x - r.x];
            let (mut side, mut low) = (0, f32::MAX);
            for i in 0..4 {
                let n = far[i] / (w[i].max(least) + 0.0).max(0.001);
                if w[i] > 0.0 && n < low {
                    (side, low) = (i, n);
                }
            }
            times(color, ring * s.uv[side])
        }
        _ => [0.0; 4],
    }
}

/// One shape with what it needs, and the pixels it can reach.
struct Job<'a> {
    shape: Shape,
    map: Option<&'a Map>,
    x: (i32, i32),
    y: (i32, i32),
}

/// Whole pixels whose middle lies between two points.
fn between(a: f32, b: f32, most: u32) -> (i32, i32) {
    let end = |v: f32| ((v - 0.5).ceil().max(0.0) as i32).min(most as i32);
    (end(a), end(b))
}

impl<'a> Job<'a> {
    fn new(s: Shape, map: Option<&'a Map>, w: u32, h: u32) -> Option<Self> {
        let by = spill(&s);
        let (mut l, mut t) = (s.rect[0] - by, s.rect[1] - by);
        let (mut r, mut b) = (s.rect[0] + s.rect[2] + by, s.rect[1] + s.rect[3] + by);
        if !is_straight(&s) {
            let ends = [(l, t), (r, t), (l, b), (r, b)].map(|(x, y)| turned(&s, x, y));
            let of = |f: fn(f32, f32) -> f32, i: usize| ends.iter().map(|e| [e.0, e.1][i]).reduce(f).unwrap_or(0.0);
            (l, r, t, b) = (of(f32::min, 0), of(f32::max, 0), of(f32::min, 1), of(f32::max, 1));
        }
        let c = Box4::from(s.clip);
        let x = between(l.max(c.x - 1.0), r.min(c.x + c.w + 1.0), w);
        let y = between(t.max(c.y - 1.0), b.min(c.y + c.h + 1.0), h);
        let seen = s.opacity > 0.0 && x.0 < x.1 && y.0 < y.1 && s.turn[2] != 0.0 && s.turn[3] != 0.0;
        seen.then_some(Self { shape: s, map, x, y })
    }

    /// The pixels of a row that this shape fills evenly.
    fn even(&self, y: f32) -> (i32, i32) {
        let s = &self.shape;
        let plain = s.kind == kind::FILL && s.uv[0] <= 0.5 && is_straight(s) && s.fade[2] <= 0.0 && s.fade[3] <= 0.0;
        let (mut l, mut r) = (f32::MIN, f32::MAX);
        for (b, radii) in [(Box4::from(s.rect), &s.radii), (Box4::from(s.clip), &s.clip_radii)] {
            let round = radii.iter().fold(0.5f32, |a, b| a.max(*b + 0.5));
            let across = if y >= b.y + round && y <= b.y + b.h - round { 0.5 } else { round };
            if !plain || y < b.y + 0.5 || y > b.y + b.h - 0.5 {
                return (0, 0);
            }
            (l, r) = (l.max(b.x + across), r.min(b.x + b.w - across));
        }
        let from = ((l - 0.5).ceil().max(self.x.0 as f32)) as i32;
        let to = ((r - 0.5).floor().min(self.x.1 as f32 - 1.0)) as i32 + 1;
        if from < to { (from, to) } else { (0, 0) }
    }

    fn row(&self, at: i32, row: &mut [[u8; 4]]) {
        let s = &self.shape;
        let y = at as f32 + 0.5;
        let (from, to) = self.even(y);
        if from < to {
            let c = times(multiplied(&s.color), s.opacity);
            let row = &mut row[from as usize..to as usize];
            if c[3] >= 1.0 {
                let mut one = [[0; 4]];
                put(&mut one[0], c);
                row.fill(one[0]);
            } else {
                row.iter_mut().for_each(|p| put(p, c));
            }
        }
        let clip = Box4::from(s.clip);
        let straight = is_straight(s);
        for px in (self.x.0..self.x.1).filter(|x| !(from..to).contains(x)) {
            let x = px as f32 + 0.5;
            let mut show = s.opacity * cover(x, y, clip, &s.clip_radii);
            if s.fade[2] > 0.0 {
                show *= ((y - s.fade[0]) / s.fade[2]).clamp(0.0, 1.0);
            }
            if s.fade[3] > 0.0 {
                show *= ((s.fade[1] - y) / s.fade[3]).clamp(0.0, 1.0);
            }
            if show <= 0.0 {
                continue;
            }
            let (ax, ay) = if straight { (x, y) } else { back(s, x, y) };
            let by = spill(s);
            let r = Box4::from(s.rect);
            if !straight && (ax < r.x - by || ax >= r.x + r.w + by || ay < r.y - by || ay >= r.y + r.h + by) {
                continue;
            }
            put(&mut row[px as usize], times(fill(s, self.map, ax, ay), show));
        }
    }
}

/// Where a point of a shape is seen.
fn turned(s: &Shape, x: f32, y: f32) -> (f32, f32) {
    let ([cos, sin, sx, sy], [ox, oy]) = (s.turn, s.around);
    let (x, y) = ((x - ox) * sx, (y - oy) * sy);
    (ox + x * cos - y * sin, oy + x * sin + y * cos)
}

/// Which point of a shape is seen here.
fn back(s: &Shape, x: f32, y: f32) -> (f32, f32) {
    let ([cos, sin, sx, sy], [ox, oy]) = (s.turn, s.around);
    let (x, y) = (x - ox, y - oy);
    (ox + (x * cos + y * sin) / sx, oy + (y * cos - x * sin) / sy)
}

/// Lays a color over a pixel, which has blue first.
fn put(p: &mut [u8; 4], c: [f32; 4]) {
    if c[3] <= 0.0 && c[0] <= 0.0 && c[1] <= 0.0 && c[2] <= 0.0 {
        return;
    }
    let rest = 1.0 - c[3].min(1.0);
    for (p, c) in p.iter_mut().zip([c[2], c[1], c[0], c[3]]) {
        *p = (c * 255.0 + f32::from(*p) * rest + 0.5) as u8;
    }
}

/// Draws on the processor. It keeps what it has drawn before.
#[derive(Default)]
pub struct Soft {
    sprites: HashMap<Sprite, Option<Map>>,
    pictures: HashMap<(u64, u32, u32), Option<Map>>,
    drawings: HashMap<(std::sync::Arc<str>, u32, u32), Option<Map>>,
    svgs: Svgs,
}

impl Soft {
    fn sprite(&mut self, sprite: &Sprite, text: &mut Text) {
        if self.sprites.contains_key(sprite) {
            return;
        }
        let map = match sprite {
            Sprite::Glyph(key) => text.bitmap(*key).map(|b| {
                let at = (b.left as f32, -b.top as f32);
                let (mut data, bytes) = (b.data, if b.color { 4 } else { 1 });
                if b.color {
                    crate::gpu::multiply(&mut data);
                }
                Map { w: b.width, h: b.height, data, bytes, at }
            }),
            Sprite::Icon(src, w, h) => self.svgs.draw(src, *w, *h).map(|r| {
                let data = r.data.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
                Map { w: r.width, h: r.height, data, bytes: 1, at: (0.0, 0.0) }
            }),
        };
        self.sprites.insert(sprite.clone(), map);
    }

    fn picture(&mut self, p: &Picture, [w, h]: [u32; 2]) {
        let svgs = &mut self.svgs;
        let make = || {
            let (w, h, data) = pixels(p, [w, h], svgs)?;
            Some(Map { w, h, data, bytes: 4, at: (0.0, 0.0) })
        };
        match p {
            Picture::Pixels { id, .. } => _ = self.pictures.entry((*id, w, h)).or_insert_with(make),
            Picture::Svg(s) => _ = self.drawings.entry((s.clone(), w, h)).or_insert_with(make),
            Picture::Moving(_) => {}
        }
    }

    /// Draws a scene with blue first, then green, red and alpha. Gives nothing if there is a video in it, which only a
    /// graphics card draws.
    pub fn draw(&mut self, scene: &Scene, text: &mut Text, w: u32, h: u32, back: Color) -> Option<Vec<[u8; 4]>> {
        for (_, s) in &scene.sprites {
            self.sprite(s, text);
        }
        for b in &scene.batches {
            match &b.source {
                Source::Picture(p, size) => self.picture(p, *size),
                Source::Video(_) => return None,
                Source::Atlas => {}
            }
        }
        let mut shapes = scene.shapes.clone();
        let mut maps: HashMap<u32, &Map> = HashMap::new();
        for (at, sprite) in &scene.sprites {
            let s = &mut shapes[*at as usize];
            let Some(m) = self.sprites.get(sprite).and_then(Option::as_ref) else {
                s.opacity = 0.0;
                continue;
            };
            if matches!(sprite, Sprite::Glyph(_)) && s.rect[2] == 0.0 {
                s.rect = [s.rect[0] + m.at.0, s.rect[1] + m.at.1, m.w as f32, m.h as f32];
            }
            s.kind = if m.bytes == 4 { kind::COLOR } else { kind::MASK };
            maps.insert(*at, m);
        }
        let mut jobs = Vec::with_capacity(shapes.len());
        for b in &scene.batches {
            let picture = match &b.source {
                Source::Picture(Picture::Pixels { id, .. }, [w, h]) => self.pictures.get(&(*id, *w, *h)),
                Source::Picture(Picture::Svg(s), [w, h]) => self.drawings.get(&(s.clone(), *w, *h)),
                _ => None,
            };
            let picture = picture.and_then(Option::as_ref);
            let shapes = (b.from..b.to).zip(&shapes[b.from as usize..b.to as usize]);
            jobs.extend(shapes.filter_map(|(i, s)| Job::new(*s, picture.or_else(|| maps.get(&i).copied()), w, h)));
        }
        let mut ground = [0; 4];
        put(&mut ground, multiplied(&[back.r, back.g, back.b, back.a]));
        let mut out = vec![ground; (w * h) as usize];
        if out.is_empty() {
            return Some(out);
        }
        // Narrow strips in turn, so that each thread gets its share of the busy parts.
        const STRIP: usize = 16;
        let threads = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, 8);
        let mut shares: Vec<Vec<_>> = (0..threads).map(|_| vec![]).collect();
        for (i, strip) in out.chunks_mut(w as usize * STRIP).enumerate() {
            shares[i % threads].push((i * STRIP, strip));
        }
        let jobs = &jobs;
        std::thread::scope(|all| {
            for share in shares {
                all.spawn(move || {
                    for (top, strip) in share {
                        let rows = (strip.len() / w as usize) as i32;
                        for j in jobs {
                            let (from, to) = (j.y.0.max(top as i32), j.y.1.min(top as i32 + rows));
                            for y in from..to {
                                let at = (y as usize - top) * w as usize;
                                j.row(y, &mut strip[at..at + w as usize]);
                            }
                        }
                    }
                });
            }
        });
        Some(out)
    }
}
