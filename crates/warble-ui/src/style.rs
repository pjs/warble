// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What an element looks like once every rule that applies to it has had its say.

use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use crate::color::Color;
use crate::css::{Tok, Unit, Vars};
use crate::quick::Quick;

/// A length that may depend on the space around it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Len {
    #[default]
    Auto,
    Px(f32),
    Pct(f32),
    MaxContent,
    Calc(Rc<Calc>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Calc {
    Px(f32),
    Pct(f32),
    /// A share of the nearest sized container: width, then height.
    Cq(f32, f32),
    /// A share of the window: width, then height.
    View(f32, f32),
    Num(f32),
    Add(Vec<Calc>),
    Mul(Box<Calc>, f32),
    Min(Vec<Calc>),
    Max(Vec<Calc>),
    Round(Box<Calc>, f32),
}

/// What lengths are measured against.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Basis {
    pub view: (f32, f32),
    pub container: (f32, f32),
}

impl Calc {
    pub fn eval(&self, pct: f32, b: &Basis) -> f32 {
        match self {
            Calc::Px(v) | Calc::Num(v) => *v,
            Calc::Pct(p) => pct * p,
            Calc::Cq(w, h) => b.container.0 * w + b.container.1 * h,
            Calc::View(w, h) => b.view.0 * w + b.view.1 * h,
            Calc::Add(v) => v.iter().map(|c| c.eval(pct, b)).sum(),
            Calc::Mul(c, k) => c.eval(pct, b) * k,
            Calc::Min(v) => v.iter().map(|c| c.eval(pct, b)).fold(f32::INFINITY, f32::min),
            Calc::Max(v) => v.iter().map(|c| c.eval(pct, b)).fold(f32::NEG_INFINITY, f32::max),
            Calc::Round(c, step) => (c.eval(pct, b) / step).round() * step,
        }
    }

    /// Whether it depends on how large the element around it is.
    pub fn has_share(&self) -> bool {
        match self {
            Calc::Pct(_) => true,
            Calc::Px(_) | Calc::Num(_) | Calc::Cq(..) | Calc::View(..) => false,
            Calc::Add(v) | Calc::Min(v) | Calc::Max(v) => v.iter().any(Calc::has_share),
            Calc::Mul(c, _) | Calc::Round(c, _) => c.has_share(),
        }
    }

    fn simple(self) -> Len {
        match self {
            Calc::Px(v) | Calc::Num(v) => Len::Px(v),
            Calc::Pct(p) => Len::Pct(p),
            c => Len::Calc(Rc::new(c)),
        }
    }
}

impl Len {
    pub const ZERO: Self = Self::Px(0.0);

    /// The length in pixels, or nothing when it is left open.
    pub fn px(&self, of: f32, b: &Basis) -> Option<f32> {
        match self {
            Len::Auto | Len::MaxContent => None,
            Len::Px(v) => Some(*v),
            Len::Pct(p) => Some(of * p),
            Len::Calc(c) => Some(c.eval(of, b)),
        }
    }

    fn calc(&self) -> Calc {
        match self {
            Len::Px(v) => Calc::Px(*v),
            Len::Pct(p) => Calc::Pct(*p),
            Len::Calc(c) => (**c).clone(),
            _ => Calc::Px(0.0),
        }
    }

    fn lerp(&self, to: &Self, t: f32) -> Self {
        match (self, to) {
            (Len::Px(a), Len::Px(b)) => Len::Px(a + (b - a) * t),
            (Len::Pct(a), Len::Pct(b)) => Len::Pct(a + (b - a) * t),
            (Len::Auto | Len::MaxContent, _) | (_, Len::Auto | Len::MaxContent) => {
                if t < 0.5 { self } else { to }.clone()
            }
            (a, b) => Len::Calc(Rc::new(Calc::Add(vec![
                Calc::Mul(Box::new(a.calc()), 1.0 - t),
                Calc::Mul(Box::new(b.calc()), t),
            ]))),
        }
    }
}

/// A colour that may still refer to the text colour.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    Color(Color),
    Current,
    Mix(Box<Paint>, f32, Box<Paint>, f32),
}

impl Paint {
    pub fn get(&self, current: Color) -> Color {
        match self {
            Paint::Color(c) => *c,
            Paint::Current => current,
            Paint::Mix(a, p, b, q) => a.get(current).mix(*p, b.get(current), *q),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum Display {
    None,
    #[default]
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Contents,
    /// `-webkit-box`, used only to clamp text to a number of lines.
    Clamp,
}

impl Display {
    pub fn is_inline(self) -> bool {
        matches!(self, Self::Inline | Self::InlineBlock | Self::InlineFlex | Self::InlineGrid)
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Family {
    #[default]
    Sans,
    Serif,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Px(f32),
    Times(f32),
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum Align {
    #[default]
    Auto,
    Start,
    Center,
    End,
    Stretch,
    Between,
    Baseline,
}

/// How something in a line of text stands in it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Lift {
    /// On the line, with the text in it on the same line.
    #[default]
    Text,
    By(f32),
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum WhiteSpace {
    #[default]
    Normal,
    NoWrap,
    Pre,
    PreWrap,
}

impl WhiteSpace {
    pub fn wraps(self) -> bool {
        matches!(self, Self::Normal | Self::PreWrap)
    }

    pub fn keeps(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap)
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Cursor {
    #[default]
    Default,
    Pointer,
    Text,
    ColResize,
    NsResize,
    EwResize,
    NwseResize,
    NeswResize,
    Grab,
    NotAllowed,
    /// There is none to see.
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    pub inset: bool,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    /// Degrees, 180 running from top to bottom.
    pub angle: f32,
    /// Where each colour sits: a share of the length plus a number of pixels.
    pub stops: Vec<(Color, f32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Px(f32),
    Fr(f32),
    /// `minmax(0, 1fr)`: shares the space without looking at what is inside.
    FlexFr(f32),
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Move {
    Translate(Len, Len),
    Scale(f32, f32),
    Rotate(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ease {
    Linear,
    Bezier(f32, f32, f32, f32),
}

impl Ease {
    pub fn at(self, x: f32) -> f32 {
        let Ease::Bezier(x1, y1, x2, y2) = self else { return x };
        if x <= 0.0 || x >= 1.0 {
            return x.clamp(0.0, 1.0);
        }
        let curve = |a: f32, b: f32, t: f32| {
            let u = 1.0 - t;
            3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
        };
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let mid = (lo + hi) / 2.0;
            if curve(x1, x2, mid) < x { lo = mid } else { hi = mid }
        }
        curve(y1, y2, (lo + hi) / 2.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub ms: f32,
    pub delay: f32,
    pub ease: Ease,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub prop: Prop,
    pub time: Timing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub name: Arc<str>,
    pub time: Timing,
    pub forever: bool,
    pub alternate: bool,
    pub fill: bool,
}

/// The properties that can move from one value to another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Prop {
    All,
    Background,
    Color,
    Opacity,
    Shadow,
    Transform,
    Width,
    Height,
    MinWidth,
    Margin,
    Bottom,
    Rows,
    Visibility,
}

pub const MOVING: [Prop; 12] = [
    Prop::Background,
    Prop::Color,
    Prop::Opacity,
    Prop::Shadow,
    Prop::Transform,
    Prop::Width,
    Prop::Height,
    Prop::MinWidth,
    Prop::Margin,
    Prop::Bottom,
    Prop::Rows,
    Prop::Visibility,
];

/// Fades the contents out along the top and bottom edges, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fade {
    pub top: f32,
    pub bottom: f32,
}

/// Puts together what [`Style::shape`] gives back.
struct Shape {
    to: Quick,
    leans: bool,
}

impl Shape {
    fn all(&mut self, v: &[f32]) {
        for v in v {
            v.to_bits().hash(&mut self.to);
        }
    }

    fn len(&mut self, l: &Len) {
        std::mem::discriminant(l).hash(&mut self.to);
        match l {
            Len::Auto | Len::MaxContent => {}
            Len::Px(v) | Len::Pct(v) => self.all(&[*v]),
            Len::Calc(c) => self.calc(c),
        }
    }

    fn calc(&mut self, c: &Calc) {
        std::mem::discriminant(c).hash(&mut self.to);
        match c {
            Calc::Px(v) | Calc::Pct(v) | Calc::Num(v) => self.all(&[*v]),
            Calc::Cq(w, h) | Calc::View(w, h) => {
                self.leans = true;
                self.all(&[*w, *h]);
            }
            Calc::Add(v) | Calc::Min(v) | Calc::Max(v) => {
                v.len().hash(&mut self.to);
                v.iter().for_each(|c| self.calc(c));
            }
            Calc::Mul(c, k) | Calc::Round(c, k) => {
                self.all(&[*k]);
                self.calc(c);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Style {
    // Passed on to children.
    pub color: Color,
    pub family: Family,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub line: LineHeight,
    pub spacing: f32,
    pub text_align: TextAlign,
    pub white: WhiteSpace,
    pub break_any: bool,
    pub even: crate::text::Even,
    pub tabular: bool,
    pub visible: bool,
    pub cursor: Cursor,
    pub pointer: bool,
    pub select: bool,
    pub vars: Rc<Vars>,
    // The element's own.
    pub display: Display,
    pub position: Position,
    pub inset: [Len; 4],
    pub width: Len,
    pub height: Len,
    pub min: [Len; 2],
    pub max: [Len; 2],
    pub margin: [Len; 4],
    pub pad: [Len; 4],
    pub border: [f32; 4],
    pub border_color: [Color; 4],
    pub radius: [Len; 4],
    pub overflow: [Overflow; 2],
    pub column: bool,
    pub wrap: bool,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Len,
    pub align_items: Align,
    pub align_self: Align,
    pub align_content: Align,
    pub justify: Align,
    pub justify_items: Align,
    pub justify_self: Align,
    pub gap: [f32; 2],
    pub cols: Rc<[Track]>,
    pub rows: Rc<[Track]>,
    pub stacked: bool,
    pub z: Option<i32>,
    pub background: Color,
    pub gradients: Rc<[Gradient]>,
    pub shadows: Rc<[Shadow]>,
    pub opacity: f32,
    pub transform: Rc<[Move]>,
    pub origin: [f32; 2],
    pub fill: Option<Color>,
    pub stroke: f32,
    pub ellipsis: bool,
    pub clamp: Option<u32>,
    pub underline: bool,
    pub strike: bool,
    pub lift: Lift,
    pub aspect: Option<f32>,
    pub transitions: Rc<[Transition]>,
    pub animation: Option<Rc<Animation>>,
    pub fade: Fade,
    pub content: Option<Arc<str>>,
    pub container: Option<Option<u32>>,
    pub scrollbar: Color,
    /// Drawn around the box without taking room: width, distance, colour.
    pub outline: (f32, f32, Color),
}

impl Default for Style {
    fn default() -> Self {
        thread_local! {
            static EMPTY: (Rc<[Track]>, Rc<[Gradient]>, Rc<[Shadow]>, Rc<[Move]>, Rc<[Transition]>) =
                (Rc::new([]), Rc::new([]), Rc::new([]), Rc::new([]), Rc::new([]));
        }
        let (tracks, gradients, shadows, transform, transitions) = EMPTY.with(Clone::clone);
        Self {
            color: Color::BLACK,
            family: Family::Sans,
            size: 14.0,
            weight: 400,
            italic: false,
            line: LineHeight::Px(20.0),
            spacing: 0.0,
            text_align: TextAlign::Left,
            white: WhiteSpace::Normal,
            break_any: false,
            even: crate::text::Even::No,
            tabular: false,
            visible: true,
            cursor: Cursor::Default,
            pointer: true,
            select: true,
            vars: Rc::default(),
            display: Display::Block,
            position: Position::Static,
            inset: Default::default(),
            width: Len::Auto,
            height: Len::Auto,
            min: Default::default(),
            max: Default::default(),
            margin: [Len::ZERO, Len::ZERO, Len::ZERO, Len::ZERO],
            pad: [Len::ZERO, Len::ZERO, Len::ZERO, Len::ZERO],
            border: [0.0; 4],
            border_color: [Color::CLEAR; 4],
            radius: [Len::ZERO, Len::ZERO, Len::ZERO, Len::ZERO],
            overflow: Default::default(),
            column: false,
            wrap: false,
            grow: 0.0,
            shrink: 1.0,
            basis: Len::Auto,
            align_items: Align::Auto,
            align_self: Align::Auto,
            align_content: Align::Auto,
            justify: Align::Auto,
            justify_items: Align::Auto,
            justify_self: Align::Auto,
            gap: [0.0; 2],
            rows: tracks.clone(),
            cols: tracks,
            stacked: false,
            z: None,
            background: Color::CLEAR,
            gradients,
            shadows,
            opacity: 1.0,
            transform,
            origin: [0.5, 0.5],
            fill: None,
            stroke: 0.0,
            ellipsis: false,
            clamp: None,
            underline: false,
            strike: false,
            lift: Lift::Text,
            aspect: None,
            transitions,
            animation: None,
            fade: Fade::default(),
            content: None,
            container: None,
            scrollbar: Color::CLEAR,
            outline: (0.0, 0.0, Color::CLEAR),
        }
    }
}

impl Style {
    /// The style a child starts out with.
    pub fn inherit(&self) -> Self {
        Self {
            color: self.color,
            family: self.family,
            size: self.size,
            weight: self.weight,
            italic: self.italic,
            line: self.line,
            spacing: self.spacing,
            text_align: self.text_align,
            white: self.white,
            break_any: self.break_any,
            even: self.even,
            tabular: self.tabular,
            visible: self.visible,
            cursor: self.cursor,
            pointer: self.pointer,
            select: self.select,
            vars: self.vars.clone(),
            ..Self::default()
        }
    }

    pub fn line_px(&self) -> f32 {
        match self.line {
            LineHeight::Px(v) => v,
            LineHeight::Times(k) => self.size * k,
        }
    }

    /// A number that is the same for all styles that put everything in the same place, and whether some of it depends on
    /// the size of the window or of a container.
    pub fn shape(&self) -> (u64, bool) {
        // Everything is named, so that nothing new can be left out by accident.
        let Self {
            color,
            family,
            size,
            weight,
            italic,
            line: _,
            spacing,
            text_align,
            white,
            break_any,
            even,
            tabular,
            visible: _,
            cursor: _,
            pointer: _,
            select: _,
            vars: _,
            display,
            position,
            inset,
            width,
            height,
            min,
            max,
            margin,
            pad,
            border,
            border_color: _,
            radius: _,
            overflow,
            column,
            wrap,
            grow,
            shrink,
            basis,
            align_items,
            align_self,
            align_content,
            justify,
            justify_items,
            justify_self,
            gap,
            cols,
            rows,
            stacked,
            z: _,
            background,
            gradients: _,
            shadows: _,
            opacity: _,
            transform: _,
            origin: _,
            fill: _,
            stroke: _,
            ellipsis,
            clamp,
            underline,
            strike,
            lift,
            aspect,
            transitions: _,
            animation: _,
            fade: _,
            content: _,
            container,
            scrollbar: _,
            outline: _,
        } = self;
        let mut h = Shape { to: Quick::default(), leans: false };
        // A paragraph holds the colour of its words.
        h.all(&[color.r, color.g, color.b, color.a, *size, self.line_px(), *spacing, *grow, *shrink]);
        h.all(border);
        h.all(gap);
        (family, weight, italic, text_align, white, break_any, even, tabular).hash(&mut h.to);
        (display, position, overflow, column, wrap, stacked, ellipsis, clamp, underline, strike).hash(&mut h.to);
        (align_items, align_self, align_content, justify, justify_items, justify_self).hash(&mut h.to);
        (background.is_clear(), container.is_some(), aspect.map(f32::to_bits)).hash(&mut h.to);
        for l in inset.iter().chain(margin).chain(pad).chain(min).chain(max).chain([width, height, basis]) {
            h.len(l);
        }
        for tracks in [cols, rows] {
            tracks.len().hash(&mut h.to);
            for t in tracks.iter() {
                std::mem::discriminant(t).hash(&mut h.to);
                h.all(&match t {
                    Track::Px(v) | Track::Fr(v) | Track::FlexFr(v) => [*v],
                    Track::Auto => [0.0],
                });
            }
        }
        std::mem::discriminant(lift).hash(&mut h.to);
        if let Lift::By(v) = lift {
            h.all(&[*v]);
        }
        (h.to.finish(), h.leans)
    }

    pub fn scrolls(&self) -> bool {
        self.overflow.contains(&Overflow::Scroll)
    }

    pub fn clips(&self) -> bool {
        self.overflow != [Overflow::Visible; 2]
    }

    /// Applies one declaration. The value must have its custom properties filled in already.
    pub fn apply(&mut self, up: &Self, name: &str, v: &[Tok]) {
        let first = v.first();
        let word = first.and_then(Tok::ident);
        if word == Some("inherit") {
            match name {
                "font" => {
                    self.family = up.family;
                    self.size = up.size;
                    self.weight = up.weight;
                    self.italic = up.italic;
                    self.line = up.line;
                }
                "border-radius" => self.radius = up.radius.clone(),
                "color" => self.color = up.color,
                _ => {}
            }
            return;
        }
        let em = self.size;
        let len = |t: Option<&Tok>| t.and_then(|t| length(t, em));
        let px = |t: Option<&Tok>| match t.and_then(|t| length(t, em)) {
            Some(Len::Px(v)) => Some(v),
            Some(Len::Calc(c)) => Some(c.eval(0.0, &Basis::default())),
            _ => None,
        };
        let num = match first {
            Some(Tok::Num(n, _)) => Some(*n),
            _ => None,
        };
        macro_rules! set {
            ($field:expr, $value:expr) => {
                if let Some(value) = $value {
                    $field = value;
                }
            };
        }
        match name {
            "color" => set!(self.color, first.and_then(paint).map(|p| p.get(up.color))),
            "font" => self.font(v),
            "font-family" => self.family = family(v),
            "font-size" => match first {
                Some(Tok::Num(n, Unit::Em)) => self.size = up.size * n,
                _ => set!(self.size, px(first)),
            },
            "font-weight" => set!(self.weight, num.map(|n| n as u16)),
            "font-style" => self.italic = word == Some("italic"),
            "line-height" => match first {
                Some(Tok::Num(n, Unit::None)) => self.line = LineHeight::Times(*n),
                _ => set!(self.line, px(first).map(LineHeight::Px)),
            },
            "letter-spacing" => set!(self.spacing, px(first)),
            "text-align" => {
                self.text_align = match word {
                    Some("center") => TextAlign::Center,
                    Some("right") => TextAlign::Right,
                    _ => TextAlign::Left,
                }
            }
            "text-wrap" => {
                self.even = match word {
                    Some("balance") => crate::text::Even::Balance,
                    Some("pretty") => crate::text::Even::Pretty,
                    _ => crate::text::Even::No,
                }
            }
            "white-space" => {
                self.white = match word {
                    Some("nowrap") => WhiteSpace::NoWrap,
                    Some("pre") => WhiteSpace::Pre,
                    Some("pre-wrap") => WhiteSpace::PreWrap,
                    _ => WhiteSpace::Normal,
                }
            }
            "overflow-wrap" => self.break_any = matches!(word, Some("anywhere" | "break-word")),
            "font-variant-numeric" => self.tabular = word == Some("tabular-nums"),
            "visibility" => self.visible = word == Some("visible"),
            "cursor" => {
                self.cursor = match word {
                    Some("pointer") => Cursor::Pointer,
                    Some("text") => Cursor::Text,
                    Some("col-resize") => Cursor::ColResize,
                    Some("ns-resize") => Cursor::NsResize,
                    Some("ew-resize") => Cursor::EwResize,
                    Some("nwse-resize") => Cursor::NwseResize,
                    Some("nesw-resize") => Cursor::NeswResize,
                    Some("grab") => Cursor::Grab,
                    Some("not-allowed") => Cursor::NotAllowed,
                    Some("none") => Cursor::None,
                    _ => Cursor::Default,
                }
            }
            "pointer-events" => self.pointer = word != Some("none"),
            "user-select" => self.select = word != Some("none"),
            "display" => {
                self.display = match word {
                    Some("none") => Display::None,
                    Some("inline") => Display::Inline,
                    Some("inline-block") => Display::InlineBlock,
                    Some("flex") => Display::Flex,
                    Some("inline-flex") => Display::InlineFlex,
                    Some("grid") => Display::Grid,
                    Some("inline-grid") => Display::InlineGrid,
                    Some("contents") => Display::Contents,
                    Some("-webkit-box") => Display::Clamp,
                    _ => Display::Block,
                }
            }
            "position" => {
                self.position = match word {
                    Some("relative") => Position::Relative,
                    Some("absolute" | "fixed") => Position::Absolute,
                    _ => Position::Static,
                }
            }
            "inset" => self.inset = sides(v, em),
            "top" => set!(self.inset[0], len(first)),
            "right" => set!(self.inset[1], len(first)),
            "bottom" => set!(self.inset[2], len(first)),
            "left" => set!(self.inset[3], len(first)),
            "width" => set!(self.width, len(first)),
            "height" => set!(self.height, len(first)),
            "min-width" => set!(self.min[0], len(first)),
            "min-height" => set!(self.min[1], len(first)),
            "max-width" => set!(self.max[0], len(first)),
            "max-height" => set!(self.max[1], len(first)),
            "margin" => self.margin = sides(v, em),
            "margin-top" => set!(self.margin[0], len(first)),
            "margin-right" => set!(self.margin[1], len(first)),
            "margin-bottom" => set!(self.margin[2], len(first)),
            "margin-left" => set!(self.margin[3], len(first)),
            "padding" => self.pad = sides(v, em),
            "padding-top" => set!(self.pad[0], len(first)),
            "padding-right" => set!(self.pad[1], len(first)),
            "padding-bottom" => set!(self.pad[2], len(first)),
            "padding-left" => set!(self.pad[3], len(first)),
            "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
                let w = v.iter().find_map(|t| px(Some(t).filter(|t| matches!(t, Tok::Num(..))))).unwrap_or(0.0);
                let c = v
                    .iter()
                    .filter(|t| t.ident() != Some("solid"))
                    .find_map(paint)
                    .map_or(self.color, |p| p.get(self.color));
                let which = match name {
                    "border-top" => 0..1,
                    "border-right" => 1..2,
                    "border-bottom" => 2..3,
                    "border-left" => 3..4,
                    _ => 0..4,
                };
                for i in which {
                    self.border[i] = w;
                    self.border_color[i] = c;
                }
            }
            "border-width" => set!(self.border, px(first).map(|w| [w; 4])),
            "border-color" => set!(self.border_color, first.and_then(paint).map(|p| [p.get(self.color); 4])),
            "border-top-color" => set!(self.border_color[0], first.and_then(paint).map(|p| p.get(self.color))),
            "border-left-color" => set!(self.border_color[3], first.and_then(paint).map(|p| p.get(self.color))),
            "border-radius" => self.radius = sides(v, em),
            "border-top-left-radius" => set!(self.radius[0], len(first)),
            "border-top-right-radius" => set!(self.radius[1], len(first)),
            "border-bottom-right-radius" => set!(self.radius[2], len(first)),
            "border-bottom-left-radius" => set!(self.radius[3], len(first)),
            "overflow" => {
                let x = overflow(word);
                self.overflow = [x, v.get(1).map_or(x, |t| overflow(t.ident()))];
            }
            "overflow-x" => self.overflow[0] = overflow(word),
            "overflow-y" => self.overflow[1] = overflow(word),
            "flex-direction" => self.column = word == Some("column"),
            "flex-wrap" => self.wrap = word == Some("wrap"),
            "flex-grow" => set!(self.grow, num),
            "flex-shrink" => set!(self.shrink, num),
            "flex-basis" => set!(self.basis, len(first)),
            "flex" => {
                if word == Some("none") {
                    (self.grow, self.shrink, self.basis) = (0.0, 0.0, Len::Auto);
                } else {
                    let plain: Vec<f32> = v
                        .iter()
                        .filter_map(|t| if let Tok::Num(n, Unit::None) = t { Some(*n) } else { None })
                        .collect();
                    self.grow = plain.first().copied().unwrap_or(1.0);
                    self.shrink = plain.get(1).copied().unwrap_or(1.0);
                    self.basis = match v.get(2) {
                        Some(t) => length(t, em).unwrap_or(Len::ZERO),
                        // Not just nothing: where the box around it fits what is in it, this counts what is in here.
                        None => Len::Pct(0.0),
                    };
                }
            }
            "align-items" => self.align_items = align(word),
            "align-self" => self.align_self = align(word),
            "align-content" => self.align_content = align(word),
            "justify-content" => self.justify = align(word),
            "justify-items" => self.justify_items = align(word),
            "justify-self" => self.justify_self = align(word),
            "place-items" => {
                self.align_items = align(word);
                self.justify_items = v.get(1).map_or(self.align_items, |t| align(t.ident()));
            }
            "gap" => {
                let row = px(first).unwrap_or(0.0);
                self.gap = [row, px(v.get(1)).unwrap_or(row)];
            }
            "row-gap" => set!(self.gap[0], px(first)),
            "column-gap" => set!(self.gap[1], px(first)),
            "grid-template-columns" => self.cols = tracks(v, em).into(),
            "grid-template-rows" => self.rows = tracks(v, em).into(),
            "grid-area" => self.stacked = true,
            "z-index" => self.z = num.map(|n| n as i32),
            "background" | "background-color" | "background-image" => {
                if name != "background-image" {
                    self.background = Color::CLEAR;
                }
                if name != "background-color" {
                    self.gradients = Rc::new([]);
                }
                for t in v {
                    if let Tok::Func(f, a) = t
                        && f == "linear-gradient"
                    {
                        let mut all = self.gradients.to_vec();
                        all.extend(gradient(a, em, self.color));
                        self.gradients = all.into();
                    } else if let Some(p) = paint(t) {
                        self.background = p.get(self.color);
                    }
                }
            }
            "box-shadow" => self.shadows = shadows(v, em, self.color).into(),
            "opacity" => set!(self.opacity, num),
            "transform" => self.transform = moves(v, em).into(),
            "transform-origin" => match word {
                Some("left") => self.origin = [0.0, 0.5],
                Some("top") => self.origin = [0.5, 0.0],
                _ => self.origin = [0.5, 0.5],
            },
            "fill" => self.fill = first.and_then(paint).map(|p| p.get(self.color)),
            "-webkit-text-stroke" => self.stroke = px(first).unwrap_or(0.0),
            "text-overflow" => self.ellipsis = word == Some("ellipsis"),
            "-webkit-line-clamp" => self.clamp = num.map(|n| n as u32),
            "text-decoration" => {
                self.underline = word == Some("underline");
                self.strike = word == Some("line-through");
            }
            "vertical-align" => {
                self.lift = match first.and_then(|v| v.ident()) {
                    Some("middle") => Lift::Middle,
                    Some("bottom" | "text-bottom") => Lift::Bottom,
                    _ => px(first).map_or(Lift::Text, Lift::By),
                }
            }
            "aspect-ratio" => {
                self.aspect = match (first, v.get(2)) {
                    (Some(Tok::Num(a, _)), Some(Tok::Num(b, _))) => Some(a / b),
                    (Some(Tok::Num(a, _)), None) => Some(*a),
                    _ => None,
                }
            }
            "transition" => self.transitions = transitions(v).into(),
            "animation" => self.animation = animation(v).map(Rc::new),
            "content" => {
                self.content = match first {
                    Some(Tok::Str(s)) => Some(s.as_str().into()),
                    _ => None,
                }
            }
            "container" | "container-type" => {
                let n = v.first().and_then(Tok::ident).filter(|_| name == "container");
                self.container = Some(n.map(crate::css::atom));
            }
            "fade" => self.fade = Fade { top: px(first).unwrap_or(0.0), bottom: px(v.get(1)).unwrap_or(0.0) },
            "scrollbar-color" => set!(self.scrollbar, first.and_then(paint).map(|p| p.get(self.color))),
            "outline" => {
                self.outline.0 =
                    v.iter().find_map(|t| px(Some(t).filter(|t| matches!(t, Tok::Num(..))))).unwrap_or(0.0);
                self.outline.2 = v
                    .iter()
                    .filter(|t| t.ident() != Some("solid"))
                    .find_map(paint)
                    .map_or(self.color, |p| p.get(self.color));
            }
            "outline-offset" => set!(self.outline.1, px(first)),
            _ => log::trace!("style property not used: {name}"),
        }
    }

    fn font(&mut self, v: &[Tok]) {
        let mut rest = v;
        self.italic = false;
        self.weight = 400;
        self.line = LineHeight::Times(1.25);
        while let Some(t) = rest.first() {
            match t {
                Tok::Ident(s) if s == "italic" => self.italic = true,
                Tok::Num(n, Unit::None) => self.weight = *n as u16,
                _ => break,
            }
            rest = &rest[1..];
        }
        if let Some(Len::Px(s)) = rest.first().and_then(|t| length(t, self.size)) {
            self.size = s;
            rest = &rest[1..];
        }
        if rest.first() == Some(&Tok::Delim('/')) {
            match rest.get(1) {
                Some(Tok::Num(n, Unit::None)) => self.line = LineHeight::Times(*n),
                Some(Tok::Num(n, _)) => self.line = LineHeight::Px(*n),
                _ => {}
            }
            rest = &rest[2.min(rest.len())..];
        }
        self.family = family(rest);
    }

    /// Whether a property that can move has the same value in both styles.
    pub fn same(&self, other: &Self, prop: Prop) -> bool {
        match prop {
            Prop::All => false,
            Prop::Background => self.background == other.background,
            Prop::Color => self.color == other.color,
            Prop::Opacity => self.opacity == other.opacity,
            Prop::Shadow => self.shadows == other.shadows,
            Prop::Transform => self.transform == other.transform,
            Prop::Width => self.width == other.width,
            Prop::Height => self.height == other.height,
            Prop::MinWidth => self.min[0] == other.min[0],
            Prop::Margin => self.margin == other.margin,
            Prop::Bottom => self.inset[2] == other.inset[2],
            Prop::Rows => self.rows == other.rows,
            Prop::Visibility => self.visible == other.visible,
        }
    }

    /// Sets a property to a point between its values in two other styles.
    pub fn between(&mut self, a: &Self, b: &Self, prop: Prop, t: f32) {
        let mid = |x: f32, y: f32| x + (y - x) * t;
        match prop {
            Prop::All => {}
            Prop::Background => self.background = a.background.lerp(b.background, t),
            Prop::Color => self.color = a.color.lerp(b.color, t),
            Prop::Opacity => self.opacity = mid(a.opacity, b.opacity),
            Prop::Shadow => {
                let n = a.shadows.len().max(b.shadows.len());
                self.shadows = (0..n)
                    .map(|i| {
                        let (x, y) = (a.shadows.get(i), b.shadows.get(i));
                        let clear =
                            |s: &Shadow| Shadow { color: Color::CLEAR, x: 0.0, y: 0.0, blur: 0.0, spread: 0.0, ..*s };
                        match (x, y) {
                            (Some(x), Some(y)) if x.inset != y.inset => if t < 0.5 { x } else { y }.clone(),
                            _ => {
                                let from = x.cloned().or_else(|| y.map(clear));
                                let to = y.cloned().or_else(|| x.map(clear));
                                let (Some(f), Some(g)) = (from, to) else { unreachable!("one of the two is there") };
                                Shadow {
                                    inset: f.inset,
                                    x: mid(f.x, g.x),
                                    y: mid(f.y, g.y),
                                    blur: mid(f.blur, g.blur),
                                    spread: mid(f.spread, g.spread),
                                    color: f.color.lerp(g.color, t),
                                }
                            }
                        }
                    })
                    .collect();
            }
            Prop::Transform => {
                let n = a.transform.len().max(b.transform.len());
                let rest = |m: &Move| match m {
                    Move::Translate(..) => Move::Translate(Len::ZERO, Len::ZERO),
                    Move::Scale(..) => Move::Scale(1.0, 1.0),
                    Move::Rotate(_) => Move::Rotate(0.0),
                };
                self.transform = (0..n)
                    .filter_map(|i| {
                        let (x, y) = (a.transform.get(i), b.transform.get(i));
                        let from = x.cloned().or_else(|| y.map(rest))?;
                        let to = y.cloned().or_else(|| x.map(rest))?;
                        Some(match (&from, &to) {
                            (Move::Translate(ax, ay), Move::Translate(bx, by)) => {
                                Move::Translate(ax.lerp(bx, t), ay.lerp(by, t))
                            }
                            (Move::Scale(ax, ay), Move::Scale(bx, by)) => Move::Scale(mid(*ax, *bx), mid(*ay, *by)),
                            (Move::Rotate(x), Move::Rotate(y)) => Move::Rotate(mid(*x, *y)),
                            _ => to,
                        })
                    })
                    .collect();
            }
            Prop::Width => self.width = a.width.lerp(&b.width, t),
            Prop::Height => self.height = a.height.lerp(&b.height, t),
            Prop::MinWidth => self.min[0] = a.min[0].lerp(&b.min[0], t),
            Prop::Margin => self.margin = std::array::from_fn(|i| a.margin[i].lerp(&b.margin[i], t)),
            Prop::Bottom => self.inset[2] = a.inset[2].lerp(&b.inset[2], t),
            Prop::Rows => {
                self.rows = if a.rows.len() == b.rows.len() {
                    a.rows
                        .iter()
                        .zip(b.rows.iter())
                        .map(|(x, y)| match (x, y) {
                            (Track::Fr(x), Track::Fr(y)) => Track::Fr(mid(*x, *y)),
                            (Track::Px(x), Track::Px(y)) => Track::Px(mid(*x, *y)),
                            _ => *y,
                        })
                        .collect()
                } else {
                    b.rows.clone()
                }
            }
            Prop::Visibility => self.visible = if t < 1.0 { a.visible } else { b.visible },
        }
    }
}

fn overflow(word: Option<&str>) -> Overflow {
    match word {
        Some("hidden" | "clip") => Overflow::Hidden,
        Some("auto" | "scroll") => Overflow::Scroll,
        _ => Overflow::Visible,
    }
}

fn align(word: Option<&str>) -> Align {
    match word {
        Some("start" | "flex-start") => Align::Start,
        Some("center") => Align::Center,
        Some("end" | "flex-end") => Align::End,
        Some("stretch") => Align::Stretch,
        Some("space-between") => Align::Between,
        Some("baseline") => Align::Baseline,
        _ => Align::Auto,
    }
}

fn family(v: &[Tok]) -> Family {
    match v.first() {
        Some(Tok::Str(s)) if s.contains("Serif") => Family::Serif,
        Some(Tok::Str(s)) if s.contains("Mono") => Family::Mono,
        _ => Family::Sans,
    }
}

/// Reads one length.
pub fn length(t: &Tok, em: f32) -> Option<Len> {
    match t {
        Tok::Num(n, Unit::Px) => Some(Len::Px(*n)),
        Tok::Num(n, Unit::None) if *n == 0.0 => Some(Len::ZERO),
        Tok::Num(n, Unit::Pct) => Some(Len::Pct(n / 100.0)),
        Tok::Num(n, Unit::Em) => Some(Len::Px(n * em)),
        Tok::Num(_, Unit::Vw | Unit::Vh | Unit::Cqw | Unit::Cqh) | Tok::Func(..) => Some(calc(t, em)?.simple()),
        Tok::Ident(s) => match s.as_str() {
            "auto" | "none" => Some(Len::Auto),
            "fit-content" | "max-content" => Some(Len::MaxContent),
            _ => None,
        },
        _ => None,
    }
}

fn calc(t: &Tok, em: f32) -> Option<Calc> {
    match t {
        Tok::Num(n, u) => Some(match u {
            Unit::Pct => Calc::Pct(n / 100.0),
            Unit::Em => Calc::Px(n * em),
            Unit::Vw => Calc::View(n / 100.0, 0.0),
            Unit::Vh => Calc::View(0.0, n / 100.0),
            Unit::Cqw => Calc::Cq(n / 100.0, 0.0),
            Unit::Cqh => Calc::Cq(0.0, n / 100.0),
            Unit::None => Calc::Num(*n),
            _ => Calc::Px(*n),
        }),
        Tok::Func(name, a) => {
            let parts: Vec<&[Tok]> = a.split(|t| *t == Tok::Comma).collect();
            let all = || parts.iter().map(|p| sum(p, em)).collect::<Option<Vec<_>>>();
            match name.as_str() {
                "calc" | "" => sum(a, em),
                "min" => Some(Calc::Min(all()?)),
                "max" => Some(Calc::Max(all()?)),
                "clamp" => {
                    let [lo, mid, hi]: [Calc; 3] = all()?.try_into().ok()?;
                    Some(Calc::Max(vec![lo, Calc::Min(vec![mid, hi])]))
                }
                "round" => {
                    let [v, step]: [Calc; 2] = all()?.try_into().ok()?;
                    Some(Calc::Round(Box::new(v), step.eval(0.0, &Basis::default())))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Reads a sum of products.
fn sum(v: &[Tok], em: f32) -> Option<Calc> {
    let mut terms = Vec::new();
    let mut i = 0;
    let mut sign = 1.0;
    while i < v.len() {
        let mut term = calc(&v[i], em)?;
        i += 1;
        while let Some(Tok::Delim(op @ ('*' | '/'))) = v.get(i) {
            let right = calc(v.get(i + 1)?, em)?;
            term = match (term, right) {
                (Calc::Num(a), b) if *op == '*' => Calc::Mul(Box::new(b), a),
                (a, b) => {
                    let k = b.eval(0.0, &Basis::default());
                    Calc::Mul(Box::new(a), if *op == '*' { k } else { 1.0 / k })
                }
            };
            i += 2;
        }
        terms.push(if sign < 0.0 { Calc::Mul(Box::new(term), sign) } else { term });
        match v.get(i) {
            Some(Tok::Delim('+')) => sign = 1.0,
            Some(Tok::Delim('-')) => sign = -1.0,
            None => break,
            _ => return None,
        }
        i += 1;
    }
    if terms.len() == 1 { terms.pop() } else { Some(Calc::Add(terms)) }
}

fn sides(v: &[Tok], em: f32) -> [Len; 4] {
    let l: Vec<Len> = v.iter().map_while(|t| length(t, em)).collect();
    let at = |i: usize| l.get(i).cloned();
    let top = at(0).unwrap_or(Len::ZERO);
    let right = at(1).unwrap_or_else(|| top.clone());
    let bottom = at(2).unwrap_or_else(|| top.clone());
    let left = at(3).unwrap_or_else(|| right.clone());
    [top, right, bottom, left]
}

/// Reads one colour.
pub fn paint(t: &Tok) -> Option<Paint> {
    match t {
        Tok::Hash(h) => Color::from_hex(h).map(Paint::Color),
        Tok::Ident(s) => match s.as_str() {
            "transparent" | "none" => Some(Paint::Color(Color::CLEAR)),
            "white" => Some(Paint::Color(Color::WHITE)),
            "black" => Some(Paint::Color(Color::BLACK)),
            "currentColor" => Some(Paint::Current),
            _ => None,
        },
        Tok::Func(f, a) if f == "rgba" || f == "rgb" => {
            let n: Vec<f32> = a.iter().filter_map(|t| if let Tok::Num(n, _) = t { Some(*n) } else { None }).collect();
            let [r, g, b, ..] = n[..] else { return None };
            Some(Paint::Color(Color::rgba(r / 255.0, g / 255.0, b / 255.0, n.get(3).copied().unwrap_or(1.0))))
        }
        Tok::Func(f, a) if f == "color-mix" => {
            let mut parts = a.split(|t| *t == Tok::Comma).skip(1).map(|p| {
                let share = p.iter().find_map(|t| if let Tok::Num(n, Unit::Pct) = t { Some(n / 100.0) } else { None });
                (p.iter().find_map(paint), share)
            });
            let (x, p) = parts.next()?;
            let (y, q) = parts.next()?;
            let (p, q) = match (p, q) {
                (Some(p), Some(q)) => (p, q),
                (Some(p), None) => (p, 1.0 - p),
                (None, Some(q)) => (1.0 - q, q),
                (None, None) => (0.5, 0.5),
            };
            Some(Paint::Mix(Box::new(x?), p, Box::new(y?), q))
        }
        _ => None,
    }
}

fn gradient(a: &[Tok], em: f32, current: Color) -> Option<Gradient> {
    let mut angle = 180.0;
    let mut stops: Vec<(Color, Option<(f32, f32)>)> = Vec::new();
    for part in a.split(|t| *t == Tok::Comma) {
        match part {
            [Tok::Num(n, Unit::Deg)] => angle = *n,
            [c, rest @ ..] => {
                let at = rest.first().and_then(|t| length(t, em)).map(|l| match l {
                    Len::Px(v) => (0.0, v),
                    Len::Pct(p) => (p, 0.0),
                    Len::Calc(c) => {
                        let b = Basis::default();
                        let px = c.eval(0.0, &b);
                        (c.eval(1.0, &b) - px, px)
                    }
                    _ => (0.0, 0.0),
                });
                stops.push((paint(c)?.get(current), at));
            }
            [] => {}
        }
    }
    let n = stops.len();
    let mut out: Vec<(Color, f32, f32)> = Vec::with_capacity(n);
    for (i, (c, at)) in stops.iter().enumerate() {
        let (p, x) = at.unwrap_or_else(|| {
            if i == 0 {
                (0.0, 0.0)
            } else {
                let next = (i..n).find_map(|j| stops[j].1.map(|(p, _)| (j, p))).unwrap_or((n - 1, 1.0));
                let from = out[i - 1].1;
                (from + (next.1 - from) / (next.0 + 1 - i) as f32, 0.0)
            }
        });
        out.push((*c, p, x));
    }
    Some(Gradient { angle, stops: out })
}

fn shadows(v: &[Tok], em: f32, current: Color) -> Vec<Shadow> {
    v.split(|t| *t == Tok::Comma)
        .filter_map(|p| {
            let n: Vec<f32> = p
                .iter()
                .filter(|t| matches!(t, Tok::Num(..)))
                .filter_map(|t| match length(t, em) {
                    Some(Len::Px(v)) => Some(v),
                    _ => None,
                })
                .collect();
            if n.len() < 2 {
                return None;
            }
            let color =
                p.iter().filter(|t| t.ident() != Some("inset")).find_map(paint).map_or(current, |c| c.get(current));
            Some(Shadow {
                inset: p.iter().any(|t| t.ident() == Some("inset")),
                x: n[0],
                y: n[1],
                blur: n.get(2).copied().unwrap_or(0.0),
                spread: n.get(3).copied().unwrap_or(0.0),
                color,
            })
        })
        .collect()
}

fn tracks(v: &[Tok], em: f32) -> Vec<Track> {
    let mut out = Vec::new();
    for t in v {
        match t {
            Tok::Num(n, Unit::Fr) => out.push(Track::Fr(*n)),
            Tok::Func(f, a) if f == "minmax" => match a.last() {
                Some(Tok::Num(n, Unit::Fr)) => out.push(Track::FlexFr(*n)),
                _ => out.push(Track::Auto),
            },
            Tok::Func(f, a) if f == "repeat" => {
                let n = if let Some(Tok::Num(n, _)) = a.first() { *n as usize } else { 1 };
                let inner = tracks(a.get(2..).unwrap_or_default(), em);
                for _ in 0..n {
                    out.extend(inner.iter().copied());
                }
            }
            Tok::Ident(s) if s == "auto" => out.push(Track::Auto),
            _ => {
                if let Some(Len::Px(p)) = length(t, em) {
                    out.push(Track::Px(p));
                }
            }
        }
    }
    out
}

fn moves(v: &[Tok], em: f32) -> Vec<Move> {
    let mut out = Vec::new();
    for t in v {
        let Tok::Func(f, a) = t else { continue };
        let args: Vec<&Tok> = a.iter().filter(|t| **t != Tok::Comma).collect();
        let len = |i: usize| args.get(i).and_then(|t| length(t, em)).unwrap_or(Len::ZERO);
        let num = |i: usize| if let Some(Tok::Num(n, _)) = args.get(i) { Some(*n) } else { None };
        match f.as_str() {
            "translate" => out.push(Move::Translate(len(0), len(1))),
            "translateX" => out.push(Move::Translate(len(0), Len::ZERO)),
            "translateY" => out.push(Move::Translate(Len::ZERO, len(0))),
            "scale" => out.push(Move::Scale(num(0).unwrap_or(1.0), num(1).or(num(0)).unwrap_or(1.0))),
            "scaleX" => out.push(Move::Scale(num(0).unwrap_or(1.0), 1.0)),
            "rotate" => out.push(Move::Rotate(num(0).unwrap_or(0.0))),
            _ => {}
        }
    }
    out
}

fn timing(p: &[Tok]) -> Timing {
    let mut times = p.iter().filter_map(|t| if let Tok::Num(n, Unit::Ms) = t { Some(*n) } else { None });
    let ms = times.next().unwrap_or(0.0);
    let delay = times.next().unwrap_or(0.0);
    let mut ease = Ease::Bezier(0.25, 0.1, 0.25, 1.0);
    for t in p {
        match t {
            Tok::Ident(s) => match s.as_str() {
                "linear" => ease = Ease::Linear,
                "ease-in" => ease = Ease::Bezier(0.42, 0.0, 1.0, 1.0),
                "ease-out" => ease = Ease::Bezier(0.0, 0.0, 0.58, 1.0),
                "ease-in-out" => ease = Ease::Bezier(0.42, 0.0, 0.58, 1.0),
                _ => {}
            },
            Tok::Func(f, a) if f == "cubic-bezier" => {
                let n: Vec<f32> =
                    a.iter().filter_map(|t| if let Tok::Num(n, _) = t { Some(*n) } else { None }).collect();
                if let [x1, y1, x2, y2] = n[..] {
                    ease = Ease::Bezier(x1, y1, x2, y2);
                }
            }
            _ => {}
        }
    }
    Timing { ms, delay, ease }
}

fn transitions(v: &[Tok]) -> Vec<Transition> {
    v.split(|t| *t == Tok::Comma)
        .filter_map(|p| {
            let prop = match p.first()?.ident()? {
                "all" => Prop::All,
                "background" | "background-color" => Prop::Background,
                "color" => Prop::Color,
                "opacity" => Prop::Opacity,
                "box-shadow" => Prop::Shadow,
                "transform" => Prop::Transform,
                "width" => Prop::Width,
                "height" => Prop::Height,
                "min-width" => Prop::MinWidth,
                "margin" | "margin-right" => Prop::Margin,
                "bottom" => Prop::Bottom,
                "grid-template-rows" => Prop::Rows,
                "visibility" => Prop::Visibility,
                _ => return None,
            };
            Some(Transition { prop, time: timing(p) })
        })
        .collect()
}

fn animation(v: &[Tok]) -> Option<Animation> {
    let words = || v.iter().filter_map(Tok::ident);
    let known =
        ["linear", "ease", "ease-in", "ease-out", "ease-in-out", "infinite", "alternate", "both", "forwards", "none"];
    let name = words().find(|w| !known.contains(w))?;
    Some(Animation {
        name: name.into(),
        time: timing(v),
        forever: words().any(|w| w == "infinite"),
        alternate: words().any(|w| w == "alternate"),
        fill: words().any(|w| w == "both" || w == "forwards"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::tokens;

    fn style(pairs: &[(&str, &str)]) -> Style {
        let up = Style::default();
        let mut s = up.inherit();
        for (k, v) in pairs {
            s.apply(&up, k, &tokens(v));
        }
        s
    }

    #[test]
    fn reads_lengths() {
        let b = Basis { view: (1000.0, 500.0), container: (300.0, 200.0) };
        let s = style(&[
            ("width", "calc(100% - 16px)"),
            ("height", "clamp(12px,100cqh - 430px,26vh)"),
            ("margin", "0 -8px 4px"),
        ]);
        assert_eq!(s.width.px(100.0, &b), Some(84.0));
        assert_eq!(s.height.px(0.0, &b), Some(12.0));
        assert_eq!(s.margin, [Len::ZERO, Len::Px(-8.0), Len::Px(4.0), Len::Px(-8.0)]);
        let s = style(&[("left", "max(0px,calc((100% + 0px - 784px)/2))"), ("top", "round(5%,1px)")]);
        assert_eq!(s.inset[3].px(984.0, &b), Some(100.0));
        assert_eq!(s.inset[0].px(111.0, &b), Some(6.0));
    }

    #[test]
    fn reads_fonts_and_shadows() {
        let s = style(&[
            ("font", "500 12px/16px \"Hanken Grotesk\""),
            ("box-shadow", "inset 0 0 0 1px #fff,0 1px 2px rgba(0,0,0,.5)"),
        ]);
        assert_eq!((s.weight, s.size, s.line), (500, 12.0, LineHeight::Px(16.0)));
        assert!(s.shadows[0].inset && s.shadows[0].spread == 1.0);
        assert_eq!(s.shadows[1].color.a, 0.5);
    }

    #[test]
    fn eases() {
        let e = Ease::Bezier(0.42, 0.0, 0.58, 1.0);
        assert!((e.at(0.5) - 0.5).abs() < 0.001);
        assert_eq!(e.at(0.0), 0.0);
        assert_eq!(e.at(1.0), 1.0);
    }

    #[test]
    fn spreads_gradient_stops() {
        let s = style(&[("background", "linear-gradient(transparent,#000 60%,#fff)")]);
        assert_eq!(s.gradients[0].stops[1].1, 0.6);
        assert_eq!(s.gradients[0].stops[2].1, 1.0);
    }
}
