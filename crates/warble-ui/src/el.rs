// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! The elements a screen is described with. A screen is a plain function from the app's state to a tree of these,
//! built again whenever the state changes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::Arc;

use crate::css::{self, Decl};
use crate::cx::Cx;
use crate::geom::Rect;
use crate::paint::Painter;

pub type Handler<S> = Rc<dyn Fn(&mut S, &mut Cx)>;

/// What a handler waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum On {
    Click,
    /// Right click, or the menu key.
    Menu,
    /// The button goes down, before it is a click.
    Down,
    /// The pointer moves after going down here, wherever it goes.
    Drag,
    /// The button comes up again after going down here.
    Up,
    Enter,
    Leave,
    /// The pointer moves over the element.
    Move,
    /// A key is pressed here or further inside.
    Key,
    /// The text or the slider's value changed. The new value is in [`Cx::text`] or [`Cx::value`].
    Input,
    /// Something else is picked in the text field.
    Select,
    /// The element has another size than before.
    Size,
    Scroll,
    /// A list gets close to its end, or away from it, for whatever reason. It is also told where it starts out.
    /// [`Cx::scroll`] says how far it is.
    End,
    /// The element goes out of sight over the top of its list, or comes back. It is also told where it starts out.
    /// [`Cx::value`] is 1 while it is up there.
    Above,
    /// The element comes so close that scrolling on for as much as its list shows would bring it into sight, or goes
    /// further away again or isn't there any more. [`Cx::value`] is 1 while it is close. The screen isn't shown anew
    /// for it.
    Soon,
    /// The element of a list gets close to what can be seen of it, or far away from that. Many of them are told at once, and
    /// only when it is worth it. [`Cx::value`] is 1 when it is close, and [`Cx::rect`] says how large it is. Everything is
    /// taken to be close at first, unless it is [`El::far`].
    Near,
    Focus,
    Blur,
    /// Something that is dragged is over the element, or is let go there. It is named by [`Cx::text`].
    Over,
    Drop,
}

/// Where the pixels of a picture come from.
#[derive(Clone)]
pub enum Picture {
    /// Red, green, blue and alpha, not multiplied. The number tells one picture from another.
    Pixels {
        id: u64,
        width: u32,
        height: u32,
        data: Arc<Vec<u8>>,
    },
    Svg(Arc<str>),
    /// Pictures that follow each other, each with how long it stays, in milliseconds.
    Moving(Arc<Vec<(Picture, u32)>>),
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pixels { id, width, height, .. } => write!(f, "Pixels({id}, {width}x{height})"),
            Self::Svg(s) => write!(f, "Svg({} bytes)", s.len()),
            Self::Moving(all) => write!(f, "Moving({})", all.len()),
        }
    }
}

/// Two pictures are the same when they come from the same place. Nothing compares pixels.
impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pixels { id: a, .. }, Self::Pixels { id: b, .. }) => a == b,
            (Self::Svg(a), Self::Svg(b)) => a == b,
            (Self::Moving(a), Self::Moving(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Picture {
    pub fn svg(source: impl Into<Arc<str>>) -> Self {
        Self::Svg(source.into())
    }

    /// The one that shows at a time in seconds, and how long it still does.
    pub fn at(&self, now: f64) -> (&Self, Option<f64>) {
        let Self::Moving(all) = self else { return (self, None) };
        let whole: u64 = all.iter().map(|(_, ms)| u64::from(*ms)).sum();
        let mut left = ((now * 1000.0) as u64).checked_rem(whole).unwrap_or(0);
        for (p, ms) in all.iter() {
            if left < u64::from(*ms) {
                return (p, Some((u64::from(*ms) - left) as f64 / 1000.0));
            }
            left -= u64::from(*ms);
        }
        (all.first().map_or(self, |(p, _)| p), None)
    }

    /// A picture of pixels: red, green, blue and alpha, not multiplied.
    pub fn pixels(width: u32, height: u32, data: Vec<u8>) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::Pixels { id: NEXT.fetch_add(1, Ordering::Relaxed), width, height, data: Arc::new(data) }
    }
}

/// A picture that keeps changing, such as a stream.
pub trait Video: Send + Sync {
    /// Goes up with every new frame.
    fn serial(&self) -> u64;
    /// Hands over the newest frame.
    fn frame(&self) -> Option<Frame>;
}

/// One frame of video: brightness, then two planes of colour at half the size.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub planes: Arc<[Vec<u8>; 3]>,
    pub strides: [u32; 3],
}

/// Where a [`Body::Hole`] ended up, in window coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct Hole {
    pub name: Arc<str>,
    pub rect: Rect,
    /// The part of it that isn't scrolled or cut away.
    pub seen: Rect,
    /// What is drawn over it.
    pub under: Vec<Rect>,
}

/// A stretch of a text field that looks different from the rest.
#[derive(Clone, Debug, PartialEq)]
pub struct Ink {
    pub range: Range<usize>,
    pub class: &'static str,
}

/// A text field.
#[derive(Clone, Default)]
pub struct Field {
    pub value: String,
    pub hint: String,
    pub multiline: bool,
    pub secret: bool,
    pub max: Option<usize>,
    pub ink: Vec<Ink>,
}

pub type Draw = Rc<dyn Fn(&mut Painter)>;

/// What an element shows besides its children.
#[derive(Clone, Default)]
pub enum Body {
    #[default]
    None,
    /// A drawing in the text colour.
    Icon(Arc<str>),
    Picture {
        of: Picture,
        cover: bool,
    },
    Video {
        of: Arc<dyn Video>,
        cover: bool,
    },
    Field(Box<Field>),
    Slider {
        min: f32,
        max: f32,
        step: f32,
        value: f32,
    },
    /// Room for something that isn't drawn by Warble, such as the player of a site. The program is told where it is.
    Hole(Arc<str>),
    /// Draws itself. `true` asks for a new frame every time the screen is ready for one.
    Draw(Draw, bool),
}

pub enum Kid<S> {
    /// Holds the place of something that isn't shown, so its neighbours keep their identity.
    None,
    Text(Arc<str>),
    El(El<S>),
}

pub struct El<S>(Box<Inner<S>>);

/// What an element is made of. It goes from hand to hand while a screen is put together, so it stays where it is.
pub struct Inner<S> {
    pub tag: &'static str,
    pub key: Option<Arc<str>>,
    pub class: String,
    pub css: Vec<Rc<Vec<Decl>>>,
    pub attrs: Vec<(&'static str, String)>,
    pub kids: Vec<Kid<S>>,
    pub body: Body,
    pub on: Vec<(On, Handler<S>)>,
    pub disabled: bool,
    pub inert: bool,
    /// Stays scrolled to the end while it is there.
    pub stick: bool,
    pub far: bool,
    /// More comes after its end, so that is no place to stay at.
    pub open: bool,
    /// The size a drawing has unless the sheet says otherwise.
    pub size: Option<(f32, f32)>,
    pub anchor: Option<Anchor>,
}

/// Puts an element next to something else once its own size is known, moved as far as it takes to stay in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Anchor {
    /// Under a box, or over it when there is no room. `end` lines up the right edges instead of the left.
    Below {
        of: Rect,
        gap: f32,
        end: bool,
    },
    Above {
        of: Rect,
        gap: f32,
        end: bool,
    },
    /// Beside a box, to its right, or to its left when there is no room. Their top edges line up, or their middles.
    Beside {
        of: Rect,
        gap: f32,
        middle: bool,
    },
    /// Centred under a box, or over it.
    Tip {
        of: Rect,
    },
    /// In the middle at first. After that the top edge stays where it is while the contents change.
    Window,
}

thread_local! {
    static INLINE: RefCell<HashMap<String, Rc<Vec<Decl>>>> = RefCell::new(HashMap::new());
}

fn inline(src: &str) -> Rc<Vec<Decl>> {
    INLINE.with_borrow_mut(|m| {
        if let Some(d) = m.get(src) {
            return d.clone();
        }
        if m.len() > 4000 {
            m.clear();
        }
        let d = Rc::new(css::declarations(src));
        m.insert(src.to_owned(), d.clone());
        d
    })
}

impl<S> Deref for El<S> {
    type Target = Inner<S>;

    fn deref(&self) -> &Inner<S> {
        &self.0
    }
}

impl<S> DerefMut for El<S> {
    fn deref_mut(&mut self) -> &mut Inner<S> {
        &mut self.0
    }
}

impl<S> El<S> {
    pub fn new(tag: &'static str, class: impl Into<String>) -> Self {
        Self(Box::new(Inner {
            tag,
            key: None,
            class: class.into(),
            css: Vec::new(),
            attrs: Vec::new(),
            kids: Vec::new(),
            body: Body::None,
            on: Vec::new(),
            disabled: false,
            inert: false,
            stick: false,
            far: false,
            open: false,
            size: None,
            anchor: None,
        }))
    }

    pub(crate) fn open_up(self) -> Inner<S> {
        *self.0
    }

    /// Names the element among its siblings, so it is recognised when they move.
    pub fn key(mut self, key: impl Into<Arc<str>>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn cls(mut self, class: &str) -> Self {
        if !self.class.is_empty() {
            self.class.push(' ');
        }
        self.class.push_str(class);
        self
    }

    pub fn cls_if(self, on: bool, class: &str) -> Self {
        if on { self.cls(class) } else { self }
    }

    /// Styles for this element alone, written the way a style sheet writes them.
    pub fn css(mut self, src: impl AsRef<str>) -> Self {
        self.css.push(inline(src.as_ref()));
        self
    }

    pub fn css_if(self, on: bool, src: impl AsRef<str>) -> Self {
        if on { self.css(src) } else { self }
    }

    pub fn attr(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.attrs.push((name, value.into()));
        self
    }

    pub fn attr_if(self, on: bool, name: &'static str, value: impl Into<String>) -> Self {
        if on { self.attr(name, value) } else { self }
    }

    pub fn role(self, role: &'static str) -> Self {
        self.attr("role", role)
    }

    /// What a screen reader calls the element.
    pub fn label(self, text: impl Into<String>) -> Self {
        self.attr("aria-label", text)
    }

    /// What appears when the pointer rests on the element, in place of what was said before.
    pub fn tip(mut self, text: impl Into<String>) -> Self {
        self.attrs.retain(|(n, _)| *n != "data-tip");
        self.attr("data-tip", text)
    }

    pub fn kid(mut self, kid: impl IntoKid<S>) -> Self {
        self.kids.push(kid.into_kid());
        self
    }

    pub fn kids<K: IntoKid<S>>(mut self, kids: impl IntoIterator<Item = K>) -> Self {
        self.kids.extend(kids.into_iter().map(IntoKid::into_kid));
        self
    }

    pub fn body(mut self, body: Body) -> Self {
        self.body = body;
        self
    }

    pub fn disabled(mut self, off: bool) -> Self {
        self.disabled = off;
        self
    }

    /// Out of reach of the pointer and the keyboard, though it may still be seen.
    pub fn inert(mut self, on: bool) -> Self {
        self.inert = on;
        self
    }

    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.size = Some((w, h));
        self
    }

    pub fn anchor(mut self, a: Anchor) -> Self {
        self.anchor = Some(a);
        self
    }

    /// Only stands for what belongs there, as it is too far away to be seen. See [`On::Near`].
    pub fn far(mut self) -> Self {
        self.far = true;
        self
    }

    pub fn stick(mut self) -> Self {
        self.stick = true;
        self
    }

    pub fn open_if(mut self, yes: bool) -> Self {
        self.open = yes;
        self
    }

    pub fn on(mut self, what: On, f: impl Fn(&mut S, &mut Cx) + 'static) -> Self {
        self.on.push((what, Rc::new(f)));
        self
    }

    pub fn click(self, f: impl Fn(&mut S, &mut Cx) + 'static) -> Self {
        self.on(On::Click, f)
    }

    pub fn menu(self, f: impl Fn(&mut S, &mut Cx) + 'static) -> Self {
        self.on(On::Menu, f)
    }

    /// Changes the element some more, in place.
    pub fn with(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }
}

pub trait IntoKid<S> {
    fn into_kid(self) -> Kid<S>;
}

impl<S> IntoKid<S> for El<S> {
    fn into_kid(self) -> Kid<S> {
        Kid::El(self)
    }
}

impl<S> IntoKid<S> for Kid<S> {
    fn into_kid(self) -> Self {
        self
    }
}

impl<S> IntoKid<S> for &str {
    fn into_kid(self) -> Kid<S> {
        Kid::Text(self.into())
    }
}

impl<S> IntoKid<S> for String {
    fn into_kid(self) -> Kid<S> {
        Kid::Text(self.into())
    }
}

impl<S> IntoKid<S> for Arc<str> {
    fn into_kid(self) -> Kid<S> {
        Kid::Text(self)
    }
}

impl<S, K: IntoKid<S>> IntoKid<S> for Option<K> {
    fn into_kid(self) -> Kid<S> {
        self.map_or(Kid::None, IntoKid::into_kid)
    }
}

macro_rules! tags {
    ($($name:ident)*) => { $(
        pub fn $name<S>(class: impl Into<String>) -> El<S> {
            El::new(stringify!($name), class)
        }
    )* };
}

tags!(div span button p h1 h2 h3 b i nav main header time label aside section);

/// A one-line text field.
pub fn input<S>(class: impl Into<String>, value: impl Into<String>, hint: impl Into<String>) -> El<S> {
    El::new("input", class).body(Body::Field(Box::new(Field {
        value: value.into(),
        hint: hint.into(),
        ..Field::default()
    })))
}

/// A text field that grows with what is in it.
pub fn textarea<S>(class: impl Into<String>, value: impl Into<String>, hint: impl Into<String>) -> El<S> {
    let field = Field { value: value.into(), hint: hint.into(), multiline: true, ..Field::default() };
    El::new("textarea", class).body(Body::Field(Box::new(field)))
}

impl<S> El<S> {
    /// Changes the text field this element is.
    pub fn field(mut self, f: impl FnOnce(&mut Field)) -> Self {
        if let Body::Field(field) = &mut self.body {
            f(field);
        }
        self
    }
}

pub fn slider<S>(class: impl Into<String>, min: f32, max: f32, step: f32, value: f32) -> El<S> {
    El::new("input", class).body(Body::Slider { min, max, step, value })
}
