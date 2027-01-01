// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Shows a screen without a window, for tests and pictures of the app.

use std::cell::RefCell;
use std::rc::Rc;

use crate::color::Color;
use crate::css::Sheet;
use crate::el::{El, On};
use crate::geom::Point;
use crate::gpu::Gpu;
use crate::paint::Scene;
use crate::soft::Soft;
use crate::text::Text;
use crate::tree::NONE;
use crate::ui::{Button, Event, Ui};

pub struct Stage<S> {
    pub ui: Ui<S>,
    pub now: f64,
    /// What was asked for that takes a real window.
    pub left: Vec<crate::cx::Ask>,
}

impl<S> Stage<S> {
    pub fn new(sheet: Rc<Sheet>, size: (f32, f32)) -> Self {
        let mut ui = Ui::new(sheet, Rc::new(RefCell::new(Text::new(true))));
        ui.size = size;
        Self { ui, now: 1.0, left: Vec::new() }
    }

    /// Shows the screen again until it stops asking for it, then lets everything that moves come to rest.
    pub fn show(&mut self, state: &mut S, view: impl Fn(&mut S) -> El<S>) {
        for _ in 0..4 {
            self.ui.show(view(state), self.now);
            self.asks(state);
            self.now += 1.0;
            self.ui.frame(self.now);
            if !self.ui.sized(state, self.now) && !self.ui.stale {
                break;
            }
        }
        // Some things only start to move after a while.
        for _ in 0..4 {
            if !self.ui.tree.moving && !self.ui.tree.starts.is_finite() {
                break;
            }
            self.now += 1.0;
            self.ui.frame(self.now);
        }
    }

    /// Shows the screen as it is a moment later, with everything that moves on its way.
    pub fn step(&mut self, state: &mut S, view: impl Fn(&mut S) -> El<S>, by: f64) {
        self.now += by;
        self.ui.show(view(state), self.now);
        self.asks(state);
        self.ui.frame(self.now);
    }

    /// Does what was asked for while nothing was on the screen yet, as a window does it: with the next picture.
    pub fn wish(&mut self, state: &mut S, asks: Vec<crate::cx::Ask>) {
        self.ui.stale = true;
        self.ui.asks.extend(asks);
        self.asks(state);
    }

    fn asks(&mut self, state: &mut S) {
        for a in std::mem::take(&mut self.ui.asks) {
            if let Some(a) = self.ui.grant(a, state, self.now) {
                self.left.push(a);
            }
        }
    }

    pub fn event(&mut self, state: &mut S, e: Event) {
        self.ui.event(e, state, self.now);
        self.asks(state);
    }

    /// The first element with this class, attribute (`[name=value]`) or text. `a >> b` looks for b inside a.
    pub fn find(&self, what: &str) -> Option<usize> {
        let nodes = &self.ui.tree.nodes;
        if let Some((outer, inner)) = what.rsplit_once(" >> ") {
            let outer = self.find(outer)? as u32;
            return (0..nodes.len()).filter(|i| self.is(*i, inner)).find(|i| {
                std::iter::successors(Some(*i as u32), |i| Some(nodes[*i as usize].parent).filter(|p| *p != NONE))
                    .any(|i| i == outer)
            });
        }
        (0..nodes.len()).find(|i| self.is(*i, what))
    }

    fn is(&self, i: usize, what: &str) -> bool {
        let n = &self.ui.tree.nodes[i];
        if let Some(c) = what.strip_prefix('.') {
            let c = crate::css::atom(c);
            return n.classes.contains(&c);
        }
        if let Some((k, v)) = what.strip_prefix('[').and_then(|w| w.strip_suffix(']')).and_then(|w| w.split_once('=')) {
            return n.attr(k) == Some(v);
        }
        n.text.as_deref() == Some(what)
    }

    fn middle(&self, mut i: usize) -> Point {
        let nodes = &self.ui.tree.nodes;
        // Words have no place of their own, only what they are in.
        while !nodes[i].seen && nodes[i].parent != NONE {
            i = nodes[i].parent as usize;
        }
        let r = nodes[i].rect;
        Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    pub fn point(&mut self, state: &mut S, what: &str) -> bool {
        let Some(i) = self.find(what) else { return false };
        let at = self.middle(i);
        self.event(state, Event::Move(at));
        true
    }

    /// Moves the pointer there and clicks.
    pub fn click(&mut self, state: &mut S, what: &str, button: Button) -> bool {
        let there = self.point(state, what);
        if there {
            self.event(state, Event::Down(button, 1));
            self.event(state, Event::Up(button));
        }
        there
    }

    /// Presses it the way a screen reader does, without the pointer.
    pub fn press_told(&mut self, state: &mut S, what: &str) -> bool {
        self.told_to(state, what, accesskit::Action::Click)
    }

    /// Opens it the way a screen reader does, as a button with a menu.
    pub fn open_told(&mut self, state: &mut S, what: &str) -> bool {
        self.told_to(state, what, accesskit::Action::Expand)
    }

    /// Closes what that opened, the same way.
    pub fn close_told(&mut self, state: &mut S, what: &str) -> bool {
        self.told_to(state, what, accesskit::Action::Collapse)
    }

    fn told_to(&mut self, state: &mut S, what: &str, action: accesskit::Action) -> bool {
        let nodes = &self.ui.tree.nodes;
        let up = |i: &usize| Some(nodes[*i].parent as usize).filter(|p| *p != NONE as usize);
        let mut around = std::iter::successors(self.find(what), up);
        let Some(i) = around.find(|i| nodes[*i].handler(On::Click).is_some()) else { return false };
        let ask = accesskit::ActionRequest {
            action,
            target_tree: accesskit::TreeId::ROOT,
            target_node: accesskit::NodeId(nodes[i].id),
            data: None,
        };
        self.ui.asked(&ask, state, self.now);
        self.asks(state);
        true
    }

    /// Whether anything on the screen reacts to a click there.
    pub fn clicks(&self, what: &str) -> bool {
        self.find(what).is_some_and(|i| self.ui.tree.nodes[i].handler(On::Click).is_some())
    }

    pub fn picture(&mut self, gpu: &mut Gpu, scale: f32, back: Color) -> image::RgbaImage {
        let mut scene = Scene::new(scale);
        self.ui.draw(&mut scene, self.now);
        let (w, h) = ((self.ui.size.0 * scale).round() as u32, (self.ui.size.1 * scale).round() as u32);
        gpu.snapshot(&mut scene, &mut self.ui.text.borrow_mut(), w, h, back)
    }

    /// The same picture, drawn by the processor.
    pub fn soft_picture(&mut self, soft: &mut Soft, scale: f32, back: Color) -> Option<image::RgbaImage> {
        let mut scene = Scene::new(scale);
        self.ui.draw(&mut scene, self.now);
        let (w, h) = ((self.ui.size.0 * scale).round() as u32, (self.ui.size.1 * scale).round() as u32);
        let all = soft.draw(&scene, &mut self.ui.text.borrow_mut(), w, h, back)?;
        image::RgbaImage::from_raw(w, h, all.iter().flat_map(|[b, g, r, a]| [*r, *g, *b, *a]).collect())
    }
}

/// A graphics card without a window.
pub fn gpu() -> Result<Gpu, String> {
    Gpu::open(wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env()), None, false)
}
