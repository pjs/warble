// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Works out where everything goes. Boxes are placed by Taffy, lines of text by [`crate::text`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use taffy::prelude::*;
use taffy::{
    BlockContext, CacheTree, CalcHandle, DetailedGridInfo, DetailedLayoutInfo, LayoutBlockContainer,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    RequestedAxis, RunMode, compute_block_layout, compute_cached_layout, compute_flexbox_layout, compute_grid_layout,
    compute_hidden_layout, compute_leaf_layout, compute_oof_layout, compute_root_layout,
};

use crate::el::Body;
use crate::geom::Rect;
use crate::quick::{Map, Quick};
use crate::style::{self, Align, Basis, Calc, Len, Lift, Overflow, Track, WhiteSpace};
use crate::text::{Face, Fit, Layout as Lines, Run, Text};
use crate::tree::{NONE, Node, flag};
use crate::ui::field_runs;

type TStyle = taffy::Style;

/// How many elements a part has that is worth keeping. One with more than `MOST` is only kept once it was the same twice in
/// a row, because something changes in most of these every time.
const LEAST: u32 = 6;
const MOST: u32 = 400;

/// Lines of text, and where they were put.
#[derive(Clone)]
pub struct Para {
    pub rect: Rect,
    /// Where it would be if nothing was scrolled.
    pub home: Rect,
    pub lines: Rc<Lines>,
    pub runs: Rc<[Run]>,
    /// Elements inside the text that draw something behind it, with the runs they cover.
    pub marks: Rc<[(u32, u16, u16)]>,
    pub align: style::TextAlign,
}

struct Flow {
    runs: Rc<[Run]>,
    marks: Rc<[(u32, u16, u16)]>,
    /// Elements inside the text that can be used, such as a link, with the runs they cover.
    parts: Vec<(u32, u16, u16)>,
    boxes: Vec<(u16, usize)>,
    fit: Fit,
    align: style::TextAlign,
}

/// What a paragraph is put together from.
#[derive(Default)]
struct Pieces {
    runs: Vec<Run>,
    marks: Vec<(u32, u16, u16)>,
    parts: Vec<(u32, u16, u16)>,
    boxes: Vec<(u16, usize)>,
}

/// A part of the screen that was laid out before, with everything in it.
struct Part {
    cache: taffy::Cache,
    /// The elements in it, in the order of [`Boxes::walk`].
    nodes: Vec<u32>,
    /// What was found out about each of them, and the corner it was measured from.
    placed: Vec<Placed>,
    corner: (f32, f32),
}

/// What is kept of the layout of one screen for the next one. A part in which nothing changed that could move something
/// doesn't have to be laid out again, wherever it is now.
#[derive(Default)]
pub struct Kept {
    parts: Map<u64, (Rc<Part>, u32)>,
    /// The large parts of the last time.
    large: Vec<u64>,
    pass: u32,
}

/// What stands for an element and everything in it.
#[derive(Clone, Copy, Default)]
struct Sum {
    hash: u64,
    count: u32,
    /// Whether it may be kept as one part.
    part: bool,
}

struct Item {
    style: TStyle,
    kids: Vec<NodeId>,
    source: u32,
    flow: Option<Flow>,
    cache: taffy::Cache,
    out: taffy::Layout,
    hoisted: Vec<NodeId>,
    grid: DetailedLayoutInfo,
    /// It is as it was, and nothing in it was looked at so far.
    part: Option<Rc<Part>>,
    /// Something in it is placed by an element further out.
    leaks: bool,
}

pub struct Boxes<'a, S> {
    nodes: &'a [Node<S>],
    text: &'a mut Text,
    items: Vec<Item>,
    calcs: Vec<(Rc<Calc>, Basis)>,
    view: (f32, f32),
    kept: &'a mut Kept,
    sums: Vec<Sum>,
    /// The parts that had to be laid out.
    fresh: Vec<usize>,
    /// Inside a line of text, where nothing is kept.
    in_line: u32,
}

/// What the layout found out about one element.
#[derive(Clone, Default)]
pub struct Placed {
    /// Relative to the window, before anything is scrolled.
    pub rect: Rect,
    /// How far the contents reach, measured from the element's own corner.
    pub reach: (f32, f32),
    pub paras: Vec<Para>,
    pub seen: bool,
}

fn ix(id: NodeId) -> usize {
    u64::from(id) as usize
}

impl<'a, S> Boxes<'a, S> {
    /// Lays out the whole tree in a window of the given size.
    pub fn run(nodes: &'a [Node<S>], text: &'a mut Text, view: (f32, f32), kept: &'a mut Kept) -> Vec<Placed> {
        kept.pass = kept.pass.wrapping_add(1);
        let mut b = Self {
            nodes,
            text,
            items: Vec::with_capacity(nodes.len() / 4),
            calcs: Vec::new(),
            view,
            kept,
            sums: Vec::new(),
            fresh: Vec::new(),
            in_line: 0,
        };
        b.sum_up();
        let mut out = vec![Placed::default(); nodes.len()];
        if nodes.is_empty() {
            return out;
        }
        let root = b.element(0);
        let space = Size { width: AvailableSpace::Definite(view.0), height: AvailableSpace::Definite(view.1) };
        compute_root_layout(&mut b, root, space);
        b.place(ix(root), 0.0, 0.0, &mut out);
        b.keep(&out);
        out
    }

    /// Finds out what every element comes to, with all that is in it.
    fn sum_up(&mut self) {
        self.sums = vec![Sum::default(); self.nodes.len()];
        let mut large = vec![];
        // Whatever is in an element comes after it.
        for i in (0..self.nodes.len()).rev() {
            let n = &self.nodes[i];
            if n.has(flag::GONE) {
                continue;
            }
            let mut h = Quick::default();
            let mut count = 1;
            n.shape.0.hash(&mut h);
            if n.shape.1 {
                let b = self.basis(i as u32);
                for v in [b.view.0, b.view.1, b.container.0, b.container.1] {
                    v.to_bits().hash(&mut h);
                }
            }
            if let Some(t) = &n.text {
                // People choose these, so they get the hash that nobody can work out keys for by the way.
                let mut words = DefaultHasher::new();
                t.hash(&mut words);
                words.finish().hash(&mut h);
            } else {
                (n.tag_atom, n.takes_focus(), std::mem::discriminant(&n.body)).hash(&mut h);
                if let Body::Field(f) = &n.body {
                    let mut words = DefaultHasher::new();
                    n.edit_text.as_deref().unwrap_or(&f.value).hash(&mut words);
                    (words.finish(), f.multiline).hash(&mut h);
                }
                if n.style.display != style::Display::None {
                    for k in &n.flow {
                        let kid = self.sums[*k as usize];
                        kid.hash.hash(&mut h);
                        count += kid.count;
                    }
                    n.flow.len().hash(&mut h);
                }
            }
            let shows = matches!(n.body, Body::None) && n.style.display != style::Display::None;
            let hash = h.finish();
            if shows && count > MOST {
                large.push(hash);
            }
            let part = shows && count >= LEAST && (count <= MOST || self.kept.large.contains(&hash));
            self.sums[i] = Sum { hash, count, part };
        }
        self.kept.large = large;
    }

    /// An element with everything in it that is laid out, always in the same order.
    fn walk(&self, node: u32) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.sums[node as usize].count as usize);
        let mut todo = vec![node];
        while let Some(i) = todo.pop() {
            out.push(i);
            let n = &self.nodes[i as usize];
            if n.style.display != style::Display::None {
                todo.extend(n.flow.iter().rev());
            }
        }
        out
    }

    /// Keeps the parts that were laid out, and forgets those that are gone.
    fn keep(&mut self, out: &[Placed]) {
        for i in std::mem::take(&mut self.fresh) {
            let node = self.items[i].source;
            if self.items[i].leaks || !out[node as usize].seen {
                continue;
            }
            let nodes = self.walk(node);
            let placed = nodes.iter().map(|n| out[*n as usize].clone()).collect();
            let r = out[node as usize].rect;
            let cache = std::mem::take(&mut self.items[i].cache);
            let part = Part { cache, nodes, placed, corner: (r.x, r.y) };
            self.kept.parts.insert(self.sums[node as usize].hash, (Rc::new(part), self.kept.pass));
        }
        let pass = self.kept.pass;
        self.kept.parts.retain(|_, (_, used)| pass.wrapping_sub(*used) < 2);
    }

    /// Puts a part that was kept where it is now.
    fn put_back(&self, part: &Part, node: u32, x: f32, y: f32, out: &mut [Placed]) {
        let (dx, dy) = (x - part.corner.0, y - part.corner.1);
        let nodes = self.walk(node);
        let still = nodes == part.nodes;
        let find = |old: u32| part.nodes.iter().position(|n| *n == old).map_or(old, |k| nodes[k]);
        for (n, p) in nodes.iter().zip(&part.placed) {
            let mut p = p.clone();
            if p.seen {
                p.rect = p.rect.shift(dx, dy);
            }
            for a in &mut p.paras {
                a.home = a.home.shift(dx, dy);
                a.rect = a.home;
                if !still {
                    a.runs = a.runs.iter().map(|r| Run { node: find(r.node), ..r.clone() }).collect();
                    a.marks = a.marks.iter().map(|(n, from, to)| (find(*n), *from, *to)).collect();
                }
            }
            out[*n as usize] = p;
        }
    }

    fn add(&mut self, style: TStyle, source: u32) -> usize {
        self.items.push(Item {
            style,
            kids: Vec::new(),
            source,
            flow: None,
            cache: taffy::Cache::new(),
            out: taffy::Layout::new(),
            hoisted: Vec::new(),
            grid: DetailedLayoutInfo::None,
            part: None,
            leaks: false,
        });
        self.items.len() - 1
    }

    fn basis(&self, node: u32) -> Basis {
        let mut up = self.nodes[node as usize].parent;
        while up != NONE {
            let n = &self.nodes[up as usize];
            if n.style.container.is_some() {
                return Basis { view: self.view, container: n.inner };
            }
            up = n.parent;
        }
        Basis { view: self.view, container: self.view }
    }

    fn handle(&mut self, c: &Rc<Calc>, node: u32) -> CalcHandle {
        let basis = self.basis(node);
        self.calcs.push((c.clone(), basis));
        // The lowest bits of a handle are taken by Taffy.
        CalcHandle::from_bits((self.calcs.len() as u64) << 3)
    }

    /// What doesn't depend on the element around it is settled here. Taffy only works out the rest once it knows how
    /// large that element is, and leaves it open where its height follows from what is in it.
    fn settled(&self, l: &Len, node: u32) -> Option<f32> {
        match l {
            Len::Calc(c) if !c.has_share() => Some(c.eval(0.0, &self.basis(node))),
            _ => None,
        }
    }

    fn lp(&mut self, l: &Len, node: u32) -> LengthPercentage {
        if let Some(v) = self.settled(l, node) {
            return LengthPercentage::length(v);
        }
        match l {
            Len::Px(v) => LengthPercentage::length(*v),
            Len::Pct(p) => LengthPercentage::percent(*p),
            Len::Calc(c) => LengthPercentage::calc(self.handle(c, node)),
            _ => LengthPercentage::length(0.0),
        }
    }

    fn lpa(&mut self, l: &Len, node: u32) -> LengthPercentageAuto {
        if let Some(v) = self.settled(l, node) {
            return LengthPercentageAuto::length(v);
        }
        match l {
            Len::Px(v) => LengthPercentageAuto::length(*v),
            Len::Pct(p) => LengthPercentageAuto::percent(*p),
            Len::Calc(c) => LengthPercentageAuto::calc(self.handle(c, node)),
            _ => LengthPercentageAuto::auto(),
        }
    }

    fn dim(&mut self, l: &Len, node: u32) -> Dimension {
        if let Some(v) = self.settled(l, node) {
            return Dimension::length(v);
        }
        match l {
            Len::Px(v) => Dimension::length(*v),
            Len::Pct(p) => Dimension::percent(*p),
            Len::Calc(c) => Dimension::calc(self.handle(c, node)),
            Len::MaxContent => Dimension::fit_content(),
            Len::Auto => Dimension::auto(),
        }
    }

    fn style(&mut self, node: u32) -> TStyle {
        let s = self.nodes[node as usize].style.clone();
        let edges = |b: &mut Self, v: &[Len; 4]| taffy::Rect {
            top: b.lp(&v[0], node),
            right: b.lp(&v[1], node),
            bottom: b.lp(&v[2], node),
            left: b.lp(&v[3], node),
        };
        let auto_edges = |b: &mut Self, v: &[Len; 4]| taffy::Rect {
            top: b.lpa(&v[0], node),
            right: b.lpa(&v[1], node),
            bottom: b.lpa(&v[2], node),
            left: b.lpa(&v[3], node),
        };
        let over = |o: Overflow| match o {
            Overflow::Visible => taffy::Overflow::Visible,
            Overflow::Hidden => taffy::Overflow::Hidden,
            Overflow::Scroll => taffy::Overflow::Scroll,
        };
        TStyle {
            display: match s.display {
                style::Display::None => Display::None,
                style::Display::Flex | style::Display::InlineFlex => Display::Flex,
                style::Display::Grid | style::Display::InlineGrid => Display::Grid,
                style::Display::InlineBlock => Display::FlowRoot,
                _ if s.clips() => Display::FlowRoot,
                _ => Display::Block,
            },
            position: match s.position {
                style::Position::Static => Position::Static,
                style::Position::Relative => Position::Relative,
                style::Position::Absolute => Position::Absolute,
            },
            overflow: taffy::Point { x: over(s.overflow[0]), y: over(s.overflow[1]) },
            inset: auto_edges(self, &s.inset),
            size: Size { width: self.dim(&s.width, node), height: self.dim(&s.height, node) },
            min_size: Size { width: self.lpa(&s.min[0], node), height: self.lpa(&s.min[1], node) },
            max_size: Size { width: self.lpa(&s.max[0], node), height: self.lpa(&s.max[1], node) },
            aspect_ratio: s.aspect,
            margin: auto_edges(self, &s.margin),
            padding: edges(self, &s.pad),
            border: taffy::Rect {
                top: LengthPercentage::length(s.border[0]),
                right: LengthPercentage::length(s.border[1]),
                bottom: LengthPercentage::length(s.border[2]),
                left: LengthPercentage::length(s.border[3]),
            },
            align_items: items(s.align_items).unwrap_or(AlignItems::NORMAL),
            align_self: items(s.align_self),
            justify_items: items(s.justify_items).unwrap_or(AlignItems::NORMAL),
            justify_self: items(s.justify_self),
            align_content: content(s.align_content),
            justify_content: content(s.justify),
            gap: Size { width: LengthPercentage::length(s.gap[1]), height: LengthPercentage::length(s.gap[0]) },
            flex_direction: if s.column { FlexDirection::Column } else { FlexDirection::Row },
            flex_wrap: if s.wrap { FlexWrap::Wrap } else { FlexWrap::NoWrap },
            flex_basis: self.dim(&s.basis, node),
            flex_grow: s.grow,
            flex_shrink: s.shrink,
            grid_template_columns: s.cols.iter().map(|t| track(*t)).collect(),
            grid_template_rows: s.rows.iter().map(|t| track(*t)).collect(),
            grid_row: if s.stacked {
                taffy::Line { start: line(1), end: auto() }
            } else {
                taffy::Line { start: auto(), end: auto() }
            },
            grid_column: if s.stacked {
                taffy::Line { start: line(1), end: auto() }
            } else {
                taffy::Line { start: auto(), end: auto() }
            },
            ..TStyle::default()
        }
    }

    /// The children that take part in the layout, with those of `display: contents` in their place.
    fn shown(&self, node: u32, out: &mut Vec<u32>) {
        for k in &self.nodes[node as usize].flow {
            let n = &self.nodes[*k as usize];
            match n.style.display {
                style::Display::None => {}
                style::Display::Contents if n.text.is_none() => self.shown(*k, out),
                _ => out.push(*k),
            }
        }
    }

    fn is_inline(&self, node: u32) -> bool {
        let n = &self.nodes[node as usize];
        n.text.is_some() || n.style.display.is_inline()
    }

    /// A box with a width of its own and no text beside it takes a line to itself, such as a field below its label.
    fn stands_alone(&self, node: u32, kids: &[u32]) -> bool {
        let n = &self.nodes[node as usize];
        let boxed = matches!(
            n.style.display,
            style::Display::InlineBlock | style::Display::InlineFlex | style::Display::InlineGrid
        );
        n.text.is_none()
            && boxed
            && matches!(n.style.width, Len::Pct(_) | Len::Calc(_))
            && kids.iter().all(|k| {
                let kid = &self.nodes[*k as usize];
                *k == node
                    || !self.is_inline(*k)
                    || (kid.text.is_none() && kid.style.position == style::Position::Absolute)
            })
    }

    fn element(&mut self, node: u32) -> NodeId {
        let style = self.style(node);
        let i = self.add(style, node);
        let n = &self.nodes[node as usize];
        if !matches!(n.body, Body::None) {
            return NodeId::from(i);
        }
        // A button keeps its text in the middle of its height.
        let flex = matches!(self.items[i].style.display, Display::Flex | Display::Grid);
        if n.tag == "button" && !flex && self.items[i].style.display != Display::None {
            let st = &mut self.items[i].style;
            st.display = Display::Flex;
            st.flex_direction = FlexDirection::Column;
            st.justify_content = JustifyContent::CENTER;
        }
        let sum = self.sums[node as usize];
        if sum.part && self.in_line == 0 {
            if let Some((p, used)) = self.kept.parts.get_mut(&sum.hash) {
                *used = self.kept.pass;
                (self.items[i].cache, self.items[i].part) = (p.cache.clone(), Some(p.clone()));
                return NodeId::from(i);
            }
            self.fresh.push(i);
        }
        self.fill(i, flex);
        NodeId::from(i)
    }

    /// Looks into a part after all, because it gets another size than before.
    fn unfold(&mut self, i: usize) {
        if self.items[i].part.take().is_none() {
            return;
        }
        // What is in it has no place yet, so nothing may count as done.
        self.items[i].cache.clear();
        self.fresh.push(i);
        let display = self.nodes[self.items[i].source as usize].style.display;
        let flex = matches!(
            display,
            style::Display::Flex | style::Display::InlineFlex | style::Display::Grid | style::Display::InlineGrid
        );
        self.fill(i, flex);
    }

    /// Makes the boxes for what is in an element.
    fn fill(&mut self, i: usize, flex: bool) {
        let node = self.items[i].source;
        let mut kids = Vec::new();
        self.shown(node, &mut kids);
        let mut made: Vec<NodeId> = Vec::with_capacity(kids.len());
        let mut line: Vec<u32> = Vec::new();
        for k in &kids {
            let kid = &self.nodes[*k as usize];
            let out = kid.style.position == style::Position::Absolute && kid.text.is_none();
            if flex {
                if kid.text.is_some() {
                    made.push(self.paragraph(node, &[*k]));
                } else {
                    let id = self.element(*k);
                    made.push(id);
                }
            } else if self.is_inline(*k) && !out && !self.stands_alone(*k, &kids) {
                line.push(*k);
            } else {
                if !out && !line.is_empty() {
                    let p = self.paragraph(node, &std::mem::take(&mut line));
                    made.push(p);
                }
                let id = self.element(*k);
                made.push(id);
            }
        }
        if !line.is_empty() {
            made.push(self.paragraph(node, &line));
        }
        self.items[i].kids = made;
    }

    /// Puts text and the small things in it into one paragraph.
    fn paragraph(&mut self, owner: u32, kids: &[u32]) -> NodeId {
        let s = self.nodes[owner as usize].style.clone();
        let i = self.add(TStyle { display: Display::Block, ..TStyle::default() }, owner);
        let mut to = Pieces::default();
        for k in kids {
            self.collect(*k, &mut to);
        }
        let Pieces { runs, marks, parts, boxes } = to;
        let fit = Fit {
            width: None,
            wrap: s.white.wraps(),
            break_any: s.break_any,
            ellipsis: s.ellipsis && s.white == WhiteSpace::NoWrap,
            lines: s.clamp.filter(|_| s.display == style::Display::Clamp),
            even: s.even,
        };
        if fit.ellipsis {
            self.items[i].style.min_size.width = LengthPercentageAuto::length(0.0);
        }
        self.items[i].flow =
            Some(Flow { runs: runs.into(), marks: marks.into(), parts, boxes, fit, align: s.text_align });
        NodeId::from(i)
    }

    fn collect(&mut self, node: u32, to: &mut Pieces) {
        let Pieces { runs, boxes, .. } = to;
        let n = &self.nodes[node as usize];
        let s = n.style.clone();
        if s.display == style::Display::None {
            return;
        }
        let gap = |w: f32| Run { text: "".into(), face: Face::of(&s), node, space: Some((w, 0.0, 0.0)) };
        if let Some(t) = &n.text {
            let text: Arc<str> =
                if s.white.keeps() || !t.contains('\n') { t.clone() } else { t.replace('\n', " ").into() };
            if !text.is_empty() {
                runs.push(Run { text, face: Face::of(&s), node, space: None });
            }
        } else if n.tag == "br" {
            runs.push(Run { text: "\n".into(), face: Face::of(&s), node, space: None });
        } else if s.display == style::Display::Inline && matches!(n.body, Body::None) {
            let px = |l: &Len| l.px(0.0, &Basis::default()).unwrap_or(0.0);
            let outer = [px(&s.margin[3]), px(&s.margin[1])];
            let inner = [px(&s.pad[3]), px(&s.pad[1])];
            if outer[0] != 0.0 {
                runs.push(gap(outer[0]));
            }
            let from = runs.len() as u16;
            if inner[0] != 0.0 {
                runs.push(gap(inner[0]));
            }
            for k in n.flow.clone() {
                self.collect(k, to);
            }
            let Pieces { runs, marks, parts, .. } = to;
            if inner[1] != 0.0 {
                runs.push(gap(inner[1]));
            }
            if !s.background.is_clear() {
                marks.push((node, from, runs.len() as u16));
            }
            if self.nodes[node as usize].takes_focus() {
                parts.push((node, from, runs.len() as u16));
            }
            if outer[1] != 0.0 {
                runs.push(gap(outer[1]));
            }
        } else {
            self.in_line += 1;
            let id = self.element(node);
            let space = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
            compute_root_layout(self, id, space);
            self.in_line -= 1;
            let l = &self.items[ix(id)].out;
            let (m, size) = (l.margin, l.size);
            // The box stands on the line with the text inside it, or with its own foot when it has none.
            let foot = size.height + m.bottom;
            let face = Face::of(&s);
            let on_line = self.baseline(ix(id)).map_or(0.0, |b| b - foot);
            let lift = match s.lift {
                Lift::Text => on_line,
                Lift::By(v) => on_line + v,
                Lift::Middle => face.size * 0.25 - (foot + m.top) / 2.0,
                Lift::Bottom => -self.text.below(&face),
            };
            boxes.push((runs.len() as u16, ix(id)));
            let space = Some((size.width + m.left + m.right, size.height + m.top + m.bottom, lift));
            runs.push(Run { space, ..gap(0.0) });
        }
    }

    /// How far below the top of a box its text stands.
    fn baseline(&mut self, i: usize) -> Option<f32> {
        if let Some(f) = &self.items[i].flow {
            let (runs, fit, width) = (f.runs.clone(), f.fit, self.items[i].out.size.width);
            let l = self.text.layout(&runs, Fit { width: Some(width + 0.01), ..fit });
            return l.lines.last().map(|l| l.baseline);
        }
        let kids = self.items[i].kids.clone();
        let mut each =
            kids.into_iter().filter(|k| self.items[ix(*k)].style.position != Position::Absolute).collect::<Vec<_>>();
        if !matches!(self.items[i].style.display, Display::Flex | Display::Grid) {
            each.reverse();
        }
        each.into_iter().find_map(|k| Some(self.baseline(ix(k))? + self.items[ix(k)].out.location.y))
    }

    fn measure(&mut self, i: usize, known: Size<Option<f32>>, room: Size<AvailableSpace>) -> Size<f32> {
        if let (Some(width), Some(height)) = (known.width, known.height) {
            return Size { width, height };
        }
        let width = known.width.or(match room.width {
            AvailableSpace::Definite(w) => Some(w.max(0.0)),
            AvailableSpace::MinContent => Some(0.0),
            AvailableSpace::MaxContent => None,
        });
        if let Some(f) = &self.items[i].flow {
            let (runs, fit) = (f.runs.clone(), f.fit);
            let min = room.width == AvailableSpace::MinContent && known.width.is_none();
            let l = self.text.layout(&runs, Fit { width, ellipsis: fit.ellipsis && !min, ..fit });
            // Whole pixels leave no room for a last letter to wrap by a hair.
            return Size { width: known.width.unwrap_or(l.width), height: known.height.unwrap_or(l.height) };
        }
        let n = &self.nodes[self.items[i].source as usize];
        let s = &n.style;
        match &n.body {
            Body::Field(f) => {
                let line = s.line_px();
                // What is known is the width with the padding, and the room is without it.
                let width = match room.width {
                    AvailableSpace::Definite(w) => Some(w.max(0.0)),
                    _ => width,
                };
                let height = if f.multiline {
                    let shown = n.edit_text.as_deref().unwrap_or(&f.value);
                    // Bold letters are wider, so the lines only break where they will if it is known what is bold.
                    let runs = field_runs(if shown.is_empty() { "\u{a0}" } else { shown }, &f.ink, &Face::of(s));
                    self.text.layout(&runs, Fit { width, wrap: true, break_any: true, ..Fit::default() }).height
                } else {
                    line
                };
                Size {
                    width: known.width.unwrap_or_else(|| width.unwrap_or(150.0).min(150.0)),
                    height: known.height.unwrap_or(height),
                }
            }
            Body::Slider { .. } => Size { width: known.width.unwrap_or(130.0), height: known.height.unwrap_or(16.0) },
            _ => known.unwrap_or(Size::ZERO),
        }
    }

    fn place(&mut self, i: usize, x: f32, y: f32, out: &mut [Placed]) {
        let l = self.items[i].out;
        let (x, y) = (x + l.location.x, y + l.location.y);
        let rect = Rect::new(x, y, l.size.width, l.size.height);
        let source = self.items[i].source as usize;
        if let Some(f) = &self.items[i].flow {
            let (runs, marks, boxes) = (f.runs.clone(), f.marks.clone(), f.boxes.clone());
            // A hair of extra room, so rounding never wraps a line that was measured to fit.
            let fit = Fit { width: Some(l.size.width + 0.01), ..f.fit };
            let (align, parts) = (f.align, f.parts.clone());
            let lines = self.text.layout(&runs, fit);
            for (node, from, to) in parts {
                // One that goes over several lines has the box around all of them.
                let mut around: Option<Rect> = None;
                for line in &lines.lines {
                    let x = x + shift(align, l.size.width, line.width);
                    for g in line.glyphs.iter().filter(|g| (from..to).contains(&g.run)) {
                        let r = Rect::new(x + g.left, y + line.top, g.width, line.height);
                        around = Some(around.map_or(r, |a| a.join(&r)));
                    }
                }
                if let Some(r) = around {
                    (out[node as usize].rect, out[node as usize].seen) = (r, true);
                }
            }
            for (run, item) in boxes {
                for line in &lines.lines {
                    let Some(g) = line.glyphs.iter().find(|g| g.run == run) else { continue };
                    let own = &self.items[item].out;
                    let (m, h) = (own.margin, own.size.height);
                    let lift = runs[run as usize].space.map_or(0.0, |s| s.2);
                    let shift = shift(align, l.size.width, line.width);
                    let top = y + line.baseline - lift - h - m.bottom;
                    self.place(item, x + shift + g.left + m.left - own.location.x, top - own.location.y, out);
                }
            }
            out[source].paras.push(Para { rect, home: rect, lines, runs, marks, align });
            return;
        }
        if let Some(part) = self.items[i].part.clone() {
            self.put_back(&part, source as u32, x, y, out);
            return;
        }
        out[source].rect = rect;
        out[source].seen = true;
        out[source].reach = (l.scrollable_overflow_rect.right(), l.scrollable_overflow_rect.bottom());
        if self.items[i].style.display == Display::None {
            return;
        }
        for k in self.items[i].kids.clone() {
            if self.items[ix(k)].style.position != Position::Absolute {
                self.place(ix(k), x, y, out);
            }
        }
        for k in self.items[i].hoisted.clone() {
            self.place(ix(k), x, y, out);
        }
    }
}

/// How far a line is moved right to sit where its alignment wants it.
pub fn shift(align: style::TextAlign, room: f32, width: f32) -> f32 {
    match align {
        style::TextAlign::Left => 0.0,
        style::TextAlign::Center => ((room - width) / 2.0).max(0.0),
        style::TextAlign::Right => (room - width).max(0.0),
    }
}

fn items(a: Align) -> Option<AlignItems> {
    Some(match a {
        Align::Auto => return None,
        Align::Start | Align::Between => AlignItems::START,
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::END,
        Align::Stretch => AlignItems::STRETCH,
        Align::Baseline => AlignItems::BASELINE,
    })
}

fn content(a: Align) -> AlignContent {
    match a {
        Align::Auto | Align::Baseline => AlignContent::NORMAL,
        Align::Start => AlignContent::START,
        Align::Center => AlignContent::CENTER,
        Align::End => AlignContent::END,
        Align::Stretch => AlignContent::STRETCH,
        Align::Between => AlignContent::SPACE_BETWEEN,
    }
}

fn track(t: Track) -> GridTemplateComponent<String> {
    GridTemplateComponent::Single(match t {
        Track::Px(v) => length(v),
        Track::Fr(f) => minmax(MinTrackSizingFunction::auto(), MaxTrackSizingFunction::fr(f)),
        Track::FlexFr(f) => minmax(MinTrackSizingFunction::length(0.0), MaxTrackSizingFunction::fr(f)),
        Track::Auto => auto(),
    })
}

impl<S> taffy::TraversePartialTree for Boxes<'_, S> {
    type ChildIter<'b>
        = std::iter::Copied<std::slice::Iter<'b, NodeId>>
    where
        Self: 'b;

    fn child_ids(&self, id: NodeId) -> Self::ChildIter<'_> {
        self.items[ix(id)].kids.iter().copied()
    }

    fn child_count(&self, id: NodeId) -> usize {
        self.items[ix(id)].kids.len()
    }

    fn get_child_id(&self, id: NodeId, i: usize) -> NodeId {
        self.items[ix(id)].kids[i]
    }
}

impl<S> taffy::TraverseTree for Boxes<'_, S> {}

impl<S> CacheTree for Boxes<'_, S> {
    fn cache_get(&self, id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        self.items[ix(id)].cache.get(input)
    }

    fn cache_store(&mut self, id: NodeId, input: &LayoutInput, output: LayoutOutput) {
        let item = &mut self.items[ix(id)];
        if input.run_mode == RunMode::PerformLayout {
            item.leaks = !output.oof_candidates.is_empty();
        }
        item.cache.store(input, output);
    }

    fn cache_clear(&mut self, id: NodeId) {
        self.items[ix(id)].cache.clear();
    }
}

impl<S> Boxes<'_, S> {
    fn child(&mut self, id: NodeId, input: LayoutInput, ctx: Option<&mut BlockContext<'_>>) -> LayoutOutput {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let i = ix(id);
            tree.unfold(i);
            let input = tree.fitted(id, input);
            let mut out = match (tree.items[i].style.display, tree.items[i].kids.is_empty()) {
                (Display::None, _) => compute_hidden_layout(tree, id),
                (_, true) => {
                    let style = tree.items[i].style.clone();
                    let calcs = std::mem::take(&mut tree.calcs);
                    let out = compute_leaf_layout(
                        input,
                        &style,
                        |h, of| eval(&calcs, h, of),
                        |known, room| tree.measure(i, known, room),
                    );
                    tree.calcs = calcs;
                    out
                }
                (Display::Block, _) => compute_block_layout(tree, id, input, ctx),
                (Display::FlowRoot, _) => compute_block_layout(tree, id, input, None),
                (Display::Grid, _) => compute_grid_layout(tree, id, input),
                _ => compute_flexbox_layout(tree, id, input),
            };
            if input.run_mode == RunMode::PerformLayout {
                compute_oof_layout(tree, id, &mut out);
            }
            out
        })
    }
}

impl<S> Boxes<'_, S> {
    /// A row takes as much of the free width as its contents would like to. Taffy only counts the flex basis of each
    /// child there, which is nothing for one with `flex: 1`.
    fn fitted(&mut self, id: NodeId, mut input: LayoutInput) -> LayoutInput {
        let s = &self.items[ix(id)].style;
        let row = s.display == Display::Flex && s.flex_direction == FlexDirection::Row;
        let AvailableSpace::Definite(room) = input.available_space.width else { return input };
        if !row || input.known_dimensions.width.is_some() || !s.size.width.is_auto() {
            return input;
        }
        let mut width = |space| {
            let mut ask = LayoutInput { run_mode: RunMode::ComputeSize, axis: RequestedAxis::Horizontal, ..input };
            ask.available_space.width = space;
            self.child(id, ask, None).size.width
        };
        let mut w = width(AvailableSpace::MaxContent);
        if w > room {
            w = w.min(width(AvailableSpace::MinContent).max(room));
        }
        input.known_dimensions.width = Some(w);
        input.known_dimensions_are_definite.width = true;
        input
    }
}

fn eval(calcs: &[(Rc<Calc>, Basis)], h: CalcHandle, of: f32) -> f32 {
    calcs.get((h.to_bits() >> 3) as usize - 1).map_or(0.0, |(c, b)| c.eval(of, b))
}

impl<S> LayoutPartialTree for Boxes<'_, S> {
    type CoreContainerStyle<'b>
        = &'b TStyle
    where
        Self: 'b;
    type CustomIdent = String;

    fn get_core_container_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn resolve_calc_value(&self, h: CalcHandle, basis: f32) -> f32 {
        eval(&self.calcs, h, basis)
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &taffy::Layout) {
        self.items[ix(id)].out = *layout;
    }

    fn compute_child_layout(&mut self, id: NodeId, input: LayoutInput) -> LayoutOutput {
        self.child(id, input, None)
    }
}

impl<S> LayoutContainingBlock for Boxes<'_, S> {
    type OofItemStyle<'b>
        = &'b TStyle
    where
        Self: 'b;

    fn get_oof_item_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn clear_hoisted_children(&mut self, id: NodeId) {
        self.items[ix(id)].hoisted.clear();
    }

    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        self.items[ix(id)].hoisted.extend_from_slice(hoisted);
    }

    fn get_detailed_layout_info(&self, id: NodeId) -> &DetailedLayoutInfo {
        &self.items[ix(id)].grid
    }
}

impl<S> LayoutBlockContainer for Boxes<'_, S> {
    type BlockContainerStyle<'b>
        = &'b TStyle
    where
        Self: 'b;
    type BlockItemStyle<'b>
        = &'b TStyle
    where
        Self: 'b;

    fn get_block_container_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn get_block_child_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn compute_block_child_layout(
        &mut self,
        id: NodeId,
        input: LayoutInput,
        ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        self.child(id, input, ctx)
    }
}

impl<S> LayoutFlexboxContainer for Boxes<'_, S> {
    type FlexboxContainerStyle<'b>
        = &'b TStyle
    where
        Self: 'b;
    type FlexboxItemStyle<'b>
        = &'b TStyle
    where
        Self: 'b;

    fn get_flexbox_container_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn get_flexbox_child_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }
}

impl<S> LayoutGridContainer for Boxes<'_, S> {
    type GridContainerStyle<'b>
        = &'b TStyle
    where
        Self: 'b;
    type GridItemStyle<'b>
        = &'b TStyle
    where
        Self: 'b;

    fn get_grid_container_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn get_grid_child_style(&self, id: NodeId) -> &TStyle {
        &self.items[ix(id)].style
    }

    fn set_detailed_grid_info(&mut self, id: NodeId, info: DetailedGridInfo) {
        self.items[ix(id)].grid = DetailedLayoutInfo::Grid(Box::new(info));
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use crate::css::Sheet;
    use crate::el::{El, button, div, input};
    use crate::stage::Stage;

    fn width(what: &str, view: fn() -> El<()>) -> f32 {
        let mut stage = Stage::new(Rc::new(Sheet::default()), (400.0, 300.0));
        stage.show(&mut (), |()| view());
        stage.ui.tree.nodes[stage.find(what).unwrap()].rect.w
    }

    #[test]
    fn a_row_fits_its_words() {
        fn toast(text: &'static str) -> El<()> {
            let words = div("words").css("flex:1;min-width:0").kid(text);
            let toast = div("toast").css("display:flex;padding:0 10px;max-width:180px").kid(words);
            div("").css("position:relative;width:400px;height:300px").kid(
                div("")
                    .css("position:absolute;left:50%;display:flex;flex-direction:column;align-items:center")
                    .kid(toast),
            )
        }
        let short = width(".toast", || toast("Copied"));
        assert!((50.0..100.0).contains(&short), "{short}");
        let long = width(".toast", || toast("This is far too long to fit into only one of these lines"));
        assert_eq!(long, 180.0);
    }

    #[test]
    fn a_field_takes_the_whole_line() {
        let w = width(".in", || {
            div("")
                .css("position:relative;width:300px")
                .kid(input("in", "", "").css("width:100%"))
                .kid(button("").css("position:absolute;right:6px;top:7px").kid("Paste"))
        });
        assert_eq!(w, 300.0);
    }
}
