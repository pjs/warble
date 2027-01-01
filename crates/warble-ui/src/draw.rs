// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Turns the laid out elements into shapes, from the back to the front.

use std::sync::Arc;

use crate::color::Color;
use crate::css::Tok;
use crate::el::{Body, Hole};
use crate::geom::{Point, Rect};
use crate::layout::{Para, shift};
use crate::paint::{Clip, Frame, Painter, Scene};
use crate::style::{Basis, Display, Fade, Len, Move, Shadow, Style, paint};
use crate::text::{Face, Fit};
use crate::ui::Ui;

/// Where a scroll bar's handle sits and how tall it is, in a box that shows part of its contents.
pub fn thumb(view: f32, content: f32, scroll: f32) -> (f32, f32) {
    let room = view - 4.0;
    let h = (view / content.max(1.0) * room).max(28.0).min(room);
    let max = (content - view).max(1.0);
    (2.0 + (room - h) * (scroll / max).clamp(0.0, 1.0), h)
}

/// The colour a custom property holds.
pub fn named(s: &Style, name: &str) -> Option<Color> {
    let v = s.vars.get(name)?;
    v.first().and_then(|t: &Tok| paint(t)).map(|p| p.get(s.color))
}

fn radii(s: &Style, r: &Rect) -> [f32; 4] {
    let b = Basis::default();
    std::array::from_fn(|i| match &s.radius[i] {
        Len::Pct(p) => r.w.min(r.h) * p,
        l => l.px(r.w, &b).unwrap_or(0.0),
    })
}

impl<S> Ui<S> {
    /// Draws the whole screen, and tells where it left holes.
    pub fn draw(&self, scene: &mut Scene, now: f64) -> Vec<Hole> {
        if self.tree.nodes.is_empty() {
            return vec![];
        }
        self.next.set(f64::INFINITY);
        let whole = Rect::new(0.0, 0.0, self.size.0, self.size.1);
        let clip = Clip { rect: whole, radii: [0.0; 4], fade: Fade::default(), edge: (0.0, 0.0) };
        let mut text = self.text.borrow_mut();
        let picks = self.picks();
        let mut p = Painter {
            scene,
            text: &mut text,
            frame: Frame { clip, opacity: 1.0, turn: None },
            rect: whole,
            color: Color::BLACK,
            now,
            holes: vec![],
        };
        self.node(0, &mut p, &picks);
        if let (Some(what), Some(at)) = (&self.carried, self.pointer) {
            self.carry(what, at, &mut p);
        }
        p.holes
    }

    /// A small label that follows the pointer while something is dragged.
    fn carry(&self, what: &str, at: Point, p: &mut Painter) {
        let label = what.split_once(':').map_or(what, |(_, l)| l);
        let label = label.rsplit_once('|').map_or(label, |(_, l)| l);
        let s = &self.tree.nodes[0].style;
        let face = Face { size: 13.0, line: 18.0, weight: 450, ..Face::of(s) };
        let run = [crate::text::Run { text: label.into(), face, node: 0, space: None }];
        let l = p.text.layout(&run, Fit::default());
        let r = Rect::new(at.x + 12.0, at.y + 10.0, l.width + 18.0, 26.0);
        p.shadow(
            r,
            [8.0; 4],
            &Shadow { inset: false, x: 0.0, y: 3.0, blur: 12.0, spread: 0.0, color: Color::BLACK.fade(0.18) },
        );
        p.fill(r, [8.0; 4], named(s, "--pop").unwrap_or(Color::WHITE));
        for g in l.lines.iter().flat_map(|l| &l.glyphs) {
            p.glyph(g, r.x + 9.0, r.y + 17.5, named(s, "--t1").unwrap_or(Color::BLACK));
        }
    }

    fn node(&self, i: usize, p: &mut Painter, picks: &[(usize, usize, std::ops::Range<usize>)]) {
        let n = &self.tree.nodes[i];
        let s = &n.style;
        if n.text.is_some() || s.display == Display::None {
            return;
        }
        let passes = s.display == Display::Contents || (!n.seen && s.display == Display::Inline);
        let was = p.frame;
        p.frame.opacity *= s.opacity;
        if p.frame.opacity <= 0.002 {
            p.frame = was;
            return;
        }
        if n.anchor.is_some() {
            p.frame.clip = Clip {
                rect: Rect::new(0.0, 0.0, self.size.0, self.size.1),
                radii: [0.0; 4],
                fade: Fade::default(),
                edge: (0.0, 0.0),
            };
        }
        let (mut angle, mut scale) = (0.0f32, (1.0f32, 1.0f32));
        for m in s.transform.iter() {
            match m {
                Move::Rotate(a) => angle += a,
                Move::Scale(x, y) => scale = (scale.0 * x, scale.1 * y),
                Move::Translate(..) => {}
            }
        }
        if angle != 0.0 || scale != (1.0, 1.0) {
            let a = angle.to_radians();
            let at = [n.rect.x + n.rect.w * s.origin[0], n.rect.y + n.rect.h * s.origin[1]];
            p.frame.turn = Some(([a.cos(), a.sin(), scale.0, scale.1], at));
        }
        let r = n.rect;
        let round = radii(s, &r);
        if !passes && n.seen && s.visible {
            let paints = !s.background.is_clear()
                || !s.gradients.is_empty()
                || !s.shadows.is_empty()
                || s.border.iter().zip(&s.border_color).any(|(w, c)| *w > 0.0 && !c.is_clear())
                || !matches!(n.body, Body::None);
            if paints && !p.holes.is_empty() {
                p.over_holes(r);
            }
            for sh in s.shadows.iter().rev().filter(|s| !s.inset) {
                p.shadow(r, round, sh);
            }
            p.fill(r, round, s.background);
            for g in s.gradients.iter().rev() {
                p.gradient(r, round, g);
            }
            for sh in s.shadows.iter().rev().filter(|s| s.inset) {
                p.shadow(r, round, sh);
            }
            p.border(r, round, s.border, s.border_color);
            self.body(i, p, round);
        }
        let outer = p.frame.clip;
        if s.clips() && !passes {
            p.frame.clip = cut(&outer, &r, round);
            if s.fade != Fade::default() {
                // An end that is in view has nothing to run on to, so it stays clear.
                let (top, bottom) = self.beyond(n);
                p.frame.clip.fade = Fade { top: s.fade.top.min(top), bottom: s.fade.bottom.min(bottom) };
                p.frame.clip.edge = (r.y, r.bottom());
            }
        }
        if s.visible {
            for (k, para) in n.paras.iter().enumerate() {
                if !p.holes.is_empty() {
                    p.over_holes(para.rect);
                }
                let mut mine = picks.iter().filter(|(a, b, _)| *a == i && *b == k).map(|(_, _, r)| r.clone());
                self.para(para, mine.next_back(), s, p);
            }
        }
        for k in Self::stacked(&self.tree.nodes, i).iter().copied() {
            self.node(k as usize, p, picks);
        }
        p.frame.clip = outer;
        if s.visible && s.scrolls() && !s.scrollbar.is_clear() && n.reach.1 > r.h + 1.0 {
            let scroll = self.tree.keep.get(&n.id).map_or(0.0, |k| k.scroll.1);
            let (top, h) = thumb(r.h, n.reach.1, scroll);
            p.fill(Rect::new(r.right() - 9.0, r.y + top, 6.0, h), [3.0; 4], s.scrollbar);
        }
        if s.outline.0 > 0.0 && s.visible && n.seen {
            let (w, off, c) = s.outline;
            let mut o = r.grow(w + off);
            // At the edge of what it is in, the ring goes around the inside, so that all of it can be seen.
            let edge = p.frame.clip.rect;
            let inside = |a: f32, b: f32| a >= b - 0.5;
            let (right, bottom) = (o.right(), o.bottom());
            if inside(r.x, edge.x) {
                o.x = o.x.max(edge.x);
            }
            if inside(r.y, edge.y) {
                o.y = o.y.max(edge.y);
            }
            o.w = if inside(edge.right(), r.right()) { right.min(edge.right()) } else { right } - o.x;
            o.h = if inside(edge.bottom(), r.bottom()) { bottom.min(edge.bottom()) } else { bottom } - o.y;
            p.border(o, round.map(|v| if v > 0.0 { v + w + off } else { 3.0 }), [w; 4], [c; 4]);
        }
        p.frame = was;
    }

    fn body(&self, i: usize, p: &mut Painter, round: [f32; 4]) {
        let n = &self.tree.nodes[i];
        let s = &n.style;
        let r = n.rect;
        match &n.body {
            Body::None => {}
            Body::Icon(src) => {
                if s.fill.is_some_and(|f| !f.is_clear()) {
                    let solid: Arc<str> = src.replace("fill=\"none\"", "fill=\"#fff\"").into();
                    p.icon(r, &solid, s.color);
                } else {
                    p.icon(r, src, s.color);
                }
            }
            Body::Picture { of, cover } => {
                let (of, stays) = of.at(p.now);
                if let Some(s) = stays.filter(|_| !r.cross(&p.frame.clip.rect).is_empty()) {
                    self.next.set(self.next.get().min(p.now + s));
                }
                p.picture(r, round, of, *cover);
            }
            Body::Video { of, cover } => p.video(r, round, of, *cover),
            Body::Hole(name) => {
                let seen = r.cross(&p.frame.clip.rect);
                p.holes.push(Hole { name: name.clone(), rect: r, seen, under: vec![] });
            }
            Body::Draw(f, _) => {
                p.rect = r;
                p.color = s.color;
                f(p);
            }
            Body::Slider { min, max, value, .. } => {
                let k = ((value - min) / (max - min).max(1e-6)).clamp(0.0, 1.0);
                // A thin one gets its knob when the pointer is over it.
                let thin = s.vars.get("--thin").is_some();
                let high = if thin { 3.0 } else { 4.0 };
                let track = Rect::new(r.x, (r.center().y - high / 2.0).round(), r.w, high);
                p.fill(track, [2.0; 4], named(s, "--fill2").unwrap_or(s.color.fade(0.15)));
                let on = named(s, "--sc").or_else(|| named(s, "--t1")).unwrap_or(s.color);
                p.fill(Rect { w: r.w * k, ..track }, [2.0; 4], on);
                let focused = n.has(crate::tree::flag::RING);
                if thin && !focused && !n.has(crate::tree::flag::HOVER) {
                    return;
                }
                let knob = Rect::new(r.x + (r.w - 14.0) * k, track.y - 5.0, 14.0, 14.0);
                let black = |a| Color::BLACK.fade(a);
                let ring = |spread, color| Shadow { inset: false, x: 0.0, y: 0.0, blur: 0.0, spread, color };
                if focused {
                    p.shadow(knob, [7.0; 4], &ring(6.0, named(s, "--infob").unwrap_or(black(0.1))));
                    p.shadow(knob, [7.0; 4], &ring(2.0, named(s, "--info").unwrap_or(black(0.5))));
                } else {
                    p.shadow(knob, [7.0; 4], &Shadow { y: 1.0, blur: 3.0, ..ring(0.0, black(0.25)) });
                    p.shadow(knob, [7.0; 4], &ring(1.0, black(0.16)));
                }
                p.fill(knob, [7.0; 4], Color::WHITE);
            }
            Body::Field(f) => self.field_body(i, f, p),
        }
    }

    fn field_body(&self, i: usize, f: &crate::el::Field, p: &mut Painter) {
        let n = &self.tree.nodes[i];
        let s = &n.style;
        let r = n.rect;
        let empty = n.edit_text.as_deref().unwrap_or_default().is_empty();
        let outer = p.frame.clip;
        let b = Basis::default();
        let pad = |k: usize| s.pad[k].px(r.w, &b).unwrap_or(0.0) + s.border[k];
        // A long line ends where the field's text does, with room for the caret.
        let side = |k: usize| (pad(k) - 2.0).max(0.0);
        p.frame.clip = cut(&outer, &Rect { x: r.x + side(3), w: r.w - side(1) - side(3), ..r }, [0.0; 4]);
        if empty && !f.hint.is_empty() {
            let face = Face { color: named(s, "--t3").unwrap_or(s.color.fade(0.6)), ..Face::of(s) };
            let run = [crate::text::Run { text: f.hint.as_str().into(), face: face.clone(), node: 0, space: None }];
            let w = r.w - pad(1) - pad(3);
            let l = p.text.layout(&run, Fit { width: Some(w), ellipsis: true, ..Fit::default() });
            let y = if f.multiline {
                r.y + pad(0)
            } else {
                r.y + pad(0) + ((r.h - pad(0) - pad(2) - l.height) / 2.0).max(0.0)
            };
            for line in &l.lines {
                for g in &line.glyphs {
                    p.glyph(g, r.x + pad(3), y + line.baseline, face.color);
                }
            }
        }
        // The text and the caret are laid out by the same code that handles typing.
        let (lines, o) = {
            let shown = n.edit_text.clone().unwrap_or_default();
            let shown = if f.secret { "•".repeat(shown.chars().count()) } else { shown };
            let runs = crate::ui::field_runs(&shown, &f.ink, &Face::of(s));
            let w = r.w - pad(1) - pad(3);
            let fit =
                Fit { width: f.multiline.then_some(w + 0.01), wrap: f.multiline, break_any: true, ..Fit::default() };
            let lines = p.text.layout(&runs, fit);
            let scroll = self.tree.keep.get(&n.id).and_then(|k| k.edit.as_ref()).map_or(0.0, |e| e.scroll);
            let y = if f.multiline {
                r.y + pad(0) - scroll
            } else {
                r.y + pad(0) + (r.h - pad(0) - pad(2) - lines.height).max(0.0) / 2.0
            };
            let x = if f.multiline { r.x + pad(3) } else { r.x + pad(3) - scroll };
            (lines, Point::new(x, y))
        };
        let edit = self.tree.keep.get(&n.id).and_then(|k| k.edit.as_ref());
        let focused = self.focus == Some(n.id);
        let wide = |at: usize| {
            if f.secret { n.edit_text.as_deref().unwrap_or_default()[..at].chars().count() * "•".len() } else { at }
        };
        // A long text has far more lines than fit into the field.
        let (clip, turned) = (p.frame.clip.rect, p.frame.turn.is_some());
        let shows = |l: &&crate::text::Line| {
            turned || (o.y + l.top + l.height > clip.y - 8.0 && o.y + l.top < clip.bottom() + 8.0)
        };
        let shown: Vec<_> = lines.lines.iter().filter(shows).collect();
        if let Some(e) = edit.filter(|e| focused && e.pending.is_empty()) {
            let r = e.range();
            let r = wide(r.start)..wide(r.end);
            let c = named(s, "--info").unwrap_or(s.color).fade(0.28);
            for line in &shown {
                for (a, z) in line.boxes(&r) {
                    p.fill(Rect::new(o.x + a, o.y + line.top, z - a, line.height), [0.0; 4], c);
                }
            }
        }
        for line in shown {
            let inks: Vec<_> =
                f.ink.iter().filter(|k| k.range.start < line.range.end && k.range.end > line.range.start).collect();
            for g in &line.glyphs {
                let ink = inks
                    .iter()
                    .find(|k| (g.range.start as usize) >= k.range.start && (g.range.end as usize) <= k.range.end);
                let color = match ink.map(|k| k.class) {
                    Some("mark") => named(s, "--t3").unwrap_or(s.color).fade(0.7),
                    Some("at") => named(s, "--ment").unwrap_or(s.color),
                    Some("wrong") | None | Some(_) => s.color,
                };
                if ink.is_some_and(|k| k.class == "code") {
                    let c = named(s, "--fill").unwrap_or(s.color.fade(0.06));
                    p.fill(Rect::new(o.x + g.left, o.y + line.top + 2.0, g.width, line.height - 4.0), [0.0; 4], c);
                }
                p.glyph(g, o.x, o.y + line.baseline, color);
            }
            for k in inks.iter().filter(|k| matches!(k.class, "strike" | "wrong")) {
                for (a, z) in line.boxes(&k.range) {
                    if k.class == "wrong" {
                        // A wavy line under a word that may be misspelled.
                        let c = named(s, "--bad").unwrap_or(s.color);
                        let mut x = a;
                        while x < z - 1.0 {
                            let y = line.baseline + 3.4 + (x * std::f32::consts::TAU / 5.0).sin() * 1.1;
                            p.fill_soft(Rect::new(o.x + x, o.y + y, 1.2, 1.2), 0.6, c);
                            x += 0.6;
                        }
                    } else {
                        p.fill(Rect::new(o.x + a, o.y + line.baseline - s.size * 0.28, z - a, 1.0), [0.0; 4], s.color);
                    }
                }
            }
        }
        if let Some(e) = edit.filter(|_| focused) {
            if !e.pending.is_empty() {
                let start = e.range().start;
                for (l, a, z) in lines.boxes(start..start + e.pending.len()) {
                    p.fill(Rect::new(o.x + a, o.y + lines.lines[l].baseline + 2.0, z - a, 1.0), [0.0; 4], s.color);
                }
            }
            if self.awake && e.blinks(p.now).0 && (e.range().is_empty() || !e.pending.is_empty()) {
                let (l, x) = if f.secret { lines.caret(wide(e.caret)) } else { e.place(&lines) };
                let (top, h) = lines.lines.get(l).map_or((0.0, s.line_px()), |l| (l.top, l.height));
                let tall = (s.size * 1.25).min(h);
                p.fill(
                    Rect::new((o.x + x).round(), (o.y + top + (h - tall) / 2.0).round(), 1.0, tall.round()),
                    [0.0; 4],
                    s.color,
                );
            }
        }
        p.frame.clip = outer;
    }

    fn para(&self, para: &Para, pick: Option<std::ops::Range<usize>>, s: &Style, p: &mut Painter) {
        let r = para.rect;
        let clip = p.frame.clip.rect;
        if p.frame.turn.is_none() && (r.y > clip.bottom() + 4.0 || r.bottom() < clip.y - 4.0) {
            return;
        }
        let lines = &para.lines;
        for (node, from, to) in para.marks.iter() {
            let m = &self.tree.nodes[*node as usize].style;
            let b = Basis::default();
            let pad = (m.pad[0].px(0.0, &b).unwrap_or(0.0), m.pad[2].px(0.0, &b).unwrap_or(0.0));
            for l in &lines.lines {
                let inside = l.glyphs.iter().filter(|g| g.run >= *from && g.run < *to);
                let (a, z) = inside.fold((f32::MAX, f32::MIN), |(a, z), g| (a.min(g.left), z.max(g.left + g.width)));
                if a < z {
                    let x = r.x + shift(para.align, r.w, l.width);
                    let up = (m.size * 1.0).round() + pad.0;
                    let down = (m.size * 0.3).round() + pad.1;
                    let mark = Rect::new(x + a, r.y + l.baseline - up, z - a, up + down);
                    p.fill(mark, radii(m, &mark), m.background);
                }
            }
        }
        if let Some(range) = pick {
            let c = named(s, "--info").unwrap_or(s.color).fade(0.28);
            for (l, a, z) in lines.boxes(range) {
                let l = &lines.lines[l];
                let x = r.x + shift(para.align, r.w, l.width);
                p.fill(Rect::new(x + a, r.y + l.top, z - a, l.height), [0.0; 4], c);
            }
        }
        for l in &lines.lines {
            let y = r.y + l.baseline;
            if p.frame.turn.is_none() && (r.y + l.top > clip.bottom() || r.y + l.top + l.height < clip.y) {
                continue;
            }
            let x = r.x + shift(para.align, r.w, l.width);
            let mut line: Option<(u16, f32, f32)> = None;
            let flush = |line: &mut Option<(u16, f32, f32)>, p: &mut Painter| {
                let Some((run, a, z)) = line.take() else { return };
                let f = &para.runs[run as usize].face;
                let thick = (f.size / 14.0).round().max(1.0);
                if f.underline {
                    p.fill(Rect::new(x + a, y + 2.0, z - a, thick), [0.0; 4], f.color);
                }
                if f.strike {
                    p.fill(Rect::new(x + a, y - (f.size * 0.3).round(), z - a, thick), [0.0; 4], f.color);
                }
            };
            for g in &l.glyphs {
                let Some(run) = para.runs.get(g.run as usize) else { continue };
                if run.space.is_some() {
                    continue;
                }
                p.glyph(g, x, y, run.face.color);
                if run.face.underline || run.face.strike {
                    match &mut line {
                        Some((r, _, z)) if *r == g.run => *z = g.left + g.width,
                        _ => {
                            flush(&mut line, p);
                            line = Some((g.run, g.left, g.left + g.width));
                        }
                    }
                }
            }
            flush(&mut line, p);
        }
    }
}

/// Cuts one box out of another. A corner stays round where it is still a corner.
fn cut(outer: &Clip, r: &Rect, round: [f32; 4]) -> Clip {
    let c = outer.rect.cross(r);
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    let corner = |i: usize, x: f32, y: f32| {
        let of = |r: &Rect, v: f32| {
            let (cx, cy) = match i {
                0 => (r.x, r.y),
                1 => (r.right(), r.y),
                2 => (r.right(), r.bottom()),
                _ => (r.x, r.bottom()),
            };
            if near(cx, x) && near(cy, y) { v } else { 0.0 }
        };
        of(r, round[i]).max(of(&outer.rect, outer.radii[i]))
    };
    let radii =
        [corner(0, c.x, c.y), corner(1, c.right(), c.y), corner(2, c.right(), c.bottom()), corner(3, c.x, c.bottom())];
    Clip { rect: c, radii, ..*outer }
}
