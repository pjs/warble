// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Turns styled text into lines of placed glyphs, and remembers the result while it is in use.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

use cosmic_text::{
    Attrs, Buffer, CacheKey, CacheKeyFlags, Fallback, FeatureTag, FontFeatures, FontSystem, Metrics, PlatformFallback,
    Shaping, SwashCache, Weight, Wrap, fontdb,
};

use crate::color::Color;
use crate::style::Family;

const SANS: &str = "Hanken Grotesk";
const SERIF: &str = "Warble Serif";
const MONO: &str = "JetBrains Mono";

/// How a run of text is set. The colour and the decorations don't change where glyphs go.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    pub family: Family,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub line: f32,
    pub spacing: f32,
    pub tabular: bool,
    pub color: Color,
    pub underline: bool,
    pub strike: bool,
}

impl Face {
    pub fn of(s: &crate::style::Style) -> Self {
        Self {
            family: s.family,
            size: s.size,
            weight: s.weight,
            italic: s.italic,
            line: s.line_px(),
            spacing: s.spacing,
            tabular: s.tabular,
            color: s.color,
            underline: s.underline,
            strike: s.strike,
        }
    }

    fn hash(&self, h: &mut impl Hasher) {
        self.family.hash(h);
        for v in [self.size, self.line, self.spacing] {
            v.to_bits().hash(h);
        }
        (self.weight, self.italic, self.tabular).hash(h);
    }

    fn attrs(&self) -> Attrs<'static> {
        let family = match self.family {
            Family::Sans => SANS,
            Family::Serif => SERIF,
            Family::Mono => MONO,
        };
        let mut a = Attrs::new()
            .family(cosmic_text::Family::Name(family))
            .weight(Weight(self.weight))
            .metrics(Metrics::new(self.size, self.line));
        if self.italic {
            a = a.cache_key_flags(CacheKeyFlags::FAKE_ITALIC);
        }
        if self.spacing != 0.0 {
            a = a.letter_spacing(self.spacing / self.size);
        }
        if self.tabular {
            let mut f = FontFeatures::new();
            f.enable(FeatureTag::new(b"tnum"));
            a = a.font_features(f);
        }
        a
    }
}

/// A piece of a paragraph: some text, or room for a small box that sits in the line.
#[derive(Clone, Debug)]
pub struct Run {
    pub text: Arc<str>,
    pub face: Face,
    /// The element this came from, to find what is under the pointer.
    pub node: u32,
    /// The size of the box, and how far it is lifted above the baseline.
    pub space: Option<(f32, f32, f32)>,
}

#[derive(Clone, Debug)]
pub struct Glyph {
    pub font: fontdb::ID,
    pub id: u16,
    pub size: f32,
    pub weight: Weight,
    pub flags: CacheKeyFlags,
    pub x: f32,
    pub y: f32,
    /// Where the character starts and how wide it is, for the caret and for picking.
    pub left: f32,
    pub width: f32,
    pub run: u16,
    pub range: Range<u32>,
    pub rtl: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub top: f32,
    pub height: f32,
    pub baseline: f32,
    pub width: f32,
    pub range: Range<usize>,
    pub glyphs: Vec<Glyph>,
    /// Whether the paragraph is read from right to left.
    pub rtl: bool,
}

impl Line {
    /// The boxes that cover the part of a stretch of the text that is in this line.
    pub fn boxes(&self, range: &Range<usize>) -> Vec<(f32, f32)> {
        let mut out: Vec<(f32, f32)> = Vec::new();
        for g in &self.glyphs {
            if (g.range.start as usize) < range.end && (g.range.end as usize) > range.start {
                match out.last_mut() {
                    Some((_, end)) if (*end - g.left).abs() < 0.75 => *end = g.left + g.width,
                    _ => out.push((g.left, g.left + g.width)),
                }
            }
        }
        if self.glyphs.is_empty() && range.start <= self.range.start && range.end > self.range.end {
            out.push((0.0, 4.0));
        }
        out
    }
}

/// A laid out paragraph. Positions are in logical pixels from its top left corner.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub lines: Vec<Line>,
    pub width: f32,
    pub height: f32,
    pub cut: bool,
    /// The whole text. A box in it counts as a space.
    pub text: String,
}

impl Layout {
    fn line_at(&self, at: usize) -> usize {
        let last = self.lines.len().saturating_sub(1);
        self.lines
            .iter()
            .position(|l| at < l.range.end || (at == l.range.end && l.glyphs.is_empty()))
            .unwrap_or(last)
            .min(last)
    }

    /// Where the caret goes: the line, and how far along it.
    pub fn caret(&self, at: usize) -> (usize, f32) {
        let mut i = self.line_at(at);
        // The end of a hard line belongs to that line, not to the start of the next.
        if i > 0 && self.lines[i].range.start > at {
            i -= 1;
        }
        let Some(l) = self.lines.get(i) else { return (0, 0.0) };
        let mut x = if l.glyphs.first().is_some_and(|g| g.rtl) { l.width } else { 0.0 };
        for g in &l.glyphs {
            let (s, e) = (g.range.start as usize, g.range.end as usize);
            if at >= e {
                x = if g.rtl { g.left } else { g.left + g.width };
            } else if at >= s {
                let part = (at - s) as f32 / (e - s).max(1) as f32;
                return (i, if g.rtl { g.left + g.width * (1.0 - part) } else { g.left + g.width * part });
            }
        }
        (i, x)
    }

    /// The same for a caret that is at the end of a line which goes on below, rather than at the start of that one.
    pub fn caret_late(&self, at: usize) -> (usize, f32) {
        let (i, x) = self.caret(at);
        match i.checked_sub(1).map(|i| (i, &self.lines[i])) {
            Some((up, l)) if l.range.end == at && self.lines[i].range.start == at => {
                (up, l.glyphs.iter().map(|g| g.left + g.width).fold(0.0, f32::max))
            }
            _ => (i, x),
        }
    }

    /// The place in the text nearest to a point.
    pub fn hit(&self, x: f32, y: f32) -> usize {
        let Some(l) = self.lines.iter().find(|l| y < l.top + l.height).or(self.lines.last()) else { return 0 };
        self.hit_line(l, x)
    }

    pub fn hit_line(&self, l: &Line, x: f32) -> usize {
        for g in &l.glyphs {
            if x >= g.left + g.width {
                continue;
            }
            // One glyph can stand for a few letters, such as "fi".
            let (s, e) = (g.range.start as usize, g.range.end as usize);
            let far = ((x - g.left) / g.width.max(0.01)).max(0.0);
            let far = if g.rtl { 1.0 - far } else { far };
            let letters = self.text.get(s..e).unwrap_or_default();
            let stops = letters.grapheme_indices(true).map(|(i, _)| i).chain([e - s]);
            let off = |i: usize| (i as f32 / (e - s).max(1) as f32 - far).abs();
            return s + stops.min_by(|a, b| off(*a).total_cmp(&off(*b))).unwrap_or(0);
        }
        l.glyphs.iter().map(|g| g.range.end as usize).max().unwrap_or(l.range.start)
    }

    /// The boxes that cover a stretch of the text, one or more to a line.
    pub fn boxes(&self, range: Range<usize>) -> Vec<(usize, f32, f32)> {
        let on = |(i, l): (usize, &Line)| l.boxes(&range).into_iter().map(move |(a, z)| (i, a, z));
        self.lines.iter().enumerate().flat_map(on).collect()
    }

    /// The run under a point, if a glyph is there.
    pub fn run_at(&self, x: f32, y: f32) -> Option<u16> {
        let l = self.lines.iter().find(|l| y >= l.top && y < l.top + l.height)?;
        l.glyphs.iter().find(|g| x >= g.left && x < g.left + g.width).map(|g| g.run)
    }
}

/// How a paragraph fits the space it gets.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fit {
    pub width: Option<f32>,
    pub wrap: bool,
    pub break_any: bool,
    pub ellipsis: bool,
    pub lines: Option<u32>,
    pub even: Even,
}

/// How the ends of the lines are kept from looking ragged.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq)]
pub enum Even {
    #[default]
    No,
    /// All lines about as long as each other.
    Balance,
    /// No short last line.
    Pretty,
}

/// A glyph drawn at a certain size.
pub struct Bitmap {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub color: bool,
    pub data: Vec<u8>,
}

/// A font of the system that has arrows as plain letters.
const SIGNS: &str = if cfg!(target_os = "macos") {
    "Apple Symbols"
} else if cfg!(windows) {
    "Segoe UI Symbol"
} else {
    "DejaVu Sans"
};

/// Splits off the arrows that fonts for emoji have, too, like the one on a Return key. They are letters unless the
/// text asks for the picture. True for the pieces that are such arrows.
fn arrows(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let is = |at: usize, c: char| {
        matches!(c, '\u{2194}'..='\u{2199}' | '\u{21a9}' | '\u{21aa}')
            && !text[at + c.len_utf8()..].starts_with('\u{fe0f}')
    };
    let mut from = 0;
    std::iter::from_fn(move || {
        let rest = &text[from..];
        let first = rest.chars().next()?;
        let arrow = is(from, first);
        let len = if arrow {
            first.len_utf8()
        } else {
            rest.char_indices().find(|&(i, c)| is(from + i, c)).map_or(rest.len(), |(i, _)| i)
        };
        from += len;
        Some((&rest[..len], arrow))
    })
}

/// Where to look for letters our own fonts don't have: emoji in colour before any font that has them in black.
struct Others(Vec<&'static str>);

impl Default for Others {
    fn default() -> Self {
        let emoji = ["Segoe UI Emoji", "Apple Color Emoji", "Noto Color Emoji", "Twemoji"];
        Self(emoji.into_iter().chain(PlatformFallback.common_fallback().iter().copied()).collect())
    }
}

impl Fallback for Others {
    fn common_fallback(&self) -> &[&'static str] {
        &self.0
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        PlatformFallback.forbidden_fallback()
    }

    fn script_fallback(&self, script: unicode_script::Script, locale: &str) -> &[&'static str] {
        PlatformFallback.script_fallback(script, locale)
    }
}

/// Whose shapes the characters get that Chinese, Japanese and Korean share, going by the languages that someone has set,
/// the favourite first. These are the names that the lists of fonts know.
fn reads(languages: impl IntoIterator<Item = String>) -> &'static str {
    let of = |l: String| {
        let l = l.to_lowercase().replace('_', "-");
        let mut parts = l.split(['-', '.', '@']);
        let first = parts.next()?;
        let has = |p: &[&str]| parts.clone().any(|x| p.contains(&x));
        match first {
            "ja" => Some("ja"),
            "ko" => Some("ko"),
            "zh" if has(&["hk", "mo"]) => Some("zh-HK"),
            "zh" if has(&["tw", "hant"]) => Some("zh-TW"),
            "zh" => Some("zh-CN"),
            _ => None,
        }
    };
    languages.into_iter().find_map(of).unwrap_or("en-US")
}

/// Lets the letters of one of our fonts be fitted to whole rows of pixels. That only happens for fonts without
/// instructions of their own. Ours have a few in `prep`, but they do nothing except stop it, so the table is emptied.
fn fitted(font: &[u8]) -> Vec<u8> {
    let mut font = font.to_vec();
    let count = font.get(4..6).map_or(0, |n| usize::from(u16::from_be_bytes([n[0], n[1]])));
    if let Some(table) =
        font.get_mut(12..).and_then(|t| t.chunks_exact_mut(16).take(count).find(|t| t.starts_with(b"prep")))
    {
        table[12..].fill(0);
    }
    font
}

/// The fonts, and every paragraph on screen.
pub struct Text {
    fonts: FontSystem,
    swash: SwashCache,
    cache: HashMap<u64, (Rc<Layout>, u32)>,
    metrics: HashMap<(Family, u16), (f32, f32)>,
    pass: u32,
    /// Something was to be written that Warble's own fonts don't have, and the system's aren't there yet.
    lacks: bool,
    /// How often other fonts came. What was laid out before the last time is out of date.
    pub edition: u32,
}

/// Every font there is: Warble's own, and the system's for every script they don't cover.
pub struct Fonts(FontSystem);

impl Fonts {
    /// It can take a while to find the system's.
    pub fn find(system: bool) -> Self {
        let own = [
            &include_bytes!("../fonts/HankenGrotesk.ttf")[..],
            &include_bytes!("../fonts/WarbleSerif.ttf")[..],
            &include_bytes!("../fonts/JetBrainsMono.ttf")[..],
        ];
        // Ours come first, so they have the same numbers with and without the system's.
        let mut db = fontdb::Database::new();
        for f in own {
            db.load_font_source(fontdb::Source::Binary(Arc::new(fitted(f))));
        }
        if system {
            db.load_system_fonts();
        }
        let locale = reads(sys_locale::get_locales());
        Self(FontSystem::new_with_locale_and_db_and_fallback(locale.into(), db, Others::default()))
    }
}

impl Default for Text {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Text {
    /// Opens Warble's own fonts, and the system's for every script they don't cover.
    pub fn new(system: bool) -> Self {
        Self {
            fonts: Fonts::find(system).0,
            swash: SwashCache::new(),
            cache: HashMap::new(),
            metrics: HashMap::new(),
            pass: 0,
            lacks: false,
            edition: 0,
        }
    }

    /// Goes on with these fonts. If something [is lacking](Text::lacks), everything has to be laid out again after it.
    pub fn take(&mut self, all: Fonts) {
        self.fonts = all.0;
        // Each window lays its texts out again by itself when this changes.
        if std::mem::take(&mut self.lacks) {
            self.cache.clear();
            self.edition += 1;
        }
    }

    /// Whether anything was written since the last [`Text::take`] that may look different with more fonts.
    pub fn lacks(&self) -> bool {
        self.lacks
    }

    /// Lets go of paragraphs that have not been used for a while. Called once per layout.
    pub fn tick(&mut self) {
        self.pass += 1;
        if self.pass.is_multiple_of(64) {
            let old = self.pass - 64;
            self.cache.retain(|_, (_, used)| *used >= old);
        }
    }

    /// How far a font reaches above and below its baseline, per pixel of size.
    fn reach(&mut self, face: &Face) -> (f32, f32) {
        let key = (face.family, face.weight);
        if let Some(m) = self.metrics.get(&key) {
            return *m;
        }
        let attrs = face.attrs();
        let query = cosmic_text::fontdb::Query {
            families: &[attrs.family],
            weight: attrs.weight,
            stretch: attrs.stretch,
            style: attrs.style,
        };
        let id = self.fonts.db().query(&query);
        let m = id.and_then(|id| self.fonts.get_font(id, Weight(face.weight))).map_or((0.95, 0.25), |f| {
            let m = f.metrics();
            let em = f32::from(m.units_per_em);
            (m.ascent / em, -m.descent / em)
        });
        self.metrics.insert(key, m);
        m
    }

    /// Space above and below the baseline for one run, the line's spare height shared evenly.
    fn half(&mut self, face: &Face) -> (f32, f32) {
        let (a, d) = self.reach(face);
        let (a, d) = ((a * face.size).round(), (d * face.size).round());
        let spare = face.line - (a + d);
        let above = a + (spare / 2.0).floor();
        (above, face.line - above)
    }

    /// How far a line reaches below its letters.
    pub fn below(&mut self, face: &Face) -> f32 {
        self.half(face).1
    }

    /// Lays out a paragraph, or finds it again.
    pub fn layout(&mut self, runs: &[Run], fit: Fit) -> Rc<Layout> {
        let mut h = DefaultHasher::new();
        for r in runs {
            r.text.hash(&mut h);
            r.face.hash(&mut h);
            r.space.map(|(a, b, c)| (a.to_bits(), b.to_bits(), c.to_bits())).hash(&mut h);
        }
        (fit.wrap, fit.break_any).hash(&mut h);
        let natural = h.finish();
        let pass = self.pass;
        let base = if let Some((l, used)) = self.cache.get_mut(&natural) {
            *used = pass;
            l.clone()
        } else {
            let l = Rc::new(self.shape(runs, None, fit));
            self.cache.insert(natural, (l.clone(), pass));
            l
        };
        let Some(width) = fit.width else { return base };
        let too_many = fit.lines.is_some_and(|n| base.lines.len() > n as usize);
        if base.width <= width + 0.02 && !too_many {
            return base;
        }
        if !fit.wrap && !fit.ellipsis {
            return base;
        }
        (width.to_bits(), fit.ellipsis, fit.lines, fit.even).hash(&mut h);
        let key = h.finish();
        if let Some((l, used)) = self.cache.get_mut(&key) {
            *used = pass;
            return l.clone();
        }
        let mut l = if fit.wrap { self.even(runs, width, fit) } else { (*base).clone() };
        let keep = if fit.wrap { fit.lines.map(|n| n as usize) } else { fit.ellipsis.then_some(1) };
        if let Some(n) = keep {
            let more = l.lines.len() > n;
            l.lines.truncate(n);
            if more || l.lines.last().is_some_and(|x| x.width > width + 0.02) {
                self.cut(&mut l, runs, width);
            }
            l.width = l.lines.iter().map(|x| x.width).fold(0.0, f32::max);
            l.height = l.lines.last().map_or(0.0, |x| x.top + x.height);
        }
        let l = Rc::new(l);
        self.cache.insert(key, (l.clone(), pass));
        l
    }

    /// Wraps text, then makes the lines narrower for as long as they stay as many.
    fn even(&mut self, runs: &[Run], width: f32, fit: Fit) -> Layout {
        let l = self.shape(runs, Some(width), fit);
        let (count, last) = (l.lines.len(), l.lines.last().map_or(0.0, |x| x.width));
        let short = |l: &Layout| l.lines.last().is_some_and(|x| x.width < width / 3.0);
        match fit.even {
            Even::Balance if (2..=6).contains(&count) => {
                let (mut low, mut high, mut best) = (last, width, l);
                while high - low > 4.0 {
                    let mid = f32::midpoint(low, high);
                    let l = self.shape(runs, Some(mid), fit);
                    if l.lines.len() == count && l.width <= mid + 0.02 {
                        (high, best) = (mid, l);
                    } else {
                        low = mid;
                    }
                }
                best
            }
            Even::Pretty if (2..=6).contains(&count) && short(&l) => {
                let mut w = width;
                while w > width * 0.7 {
                    w -= 8.0;
                    let l = self.shape(runs, Some(w), fit);
                    if l.lines.len() != count {
                        break;
                    }
                    if !short(&l) {
                        return l;
                    }
                }
                l
            }
            _ => l,
        }
    }

    /// Ends the last line with three dots. What doesn't fit is what would be read last, wherever in the line that is.
    fn cut(&mut self, l: &mut Layout, runs: &[Run], width: f32) {
        let Some(line) = l.lines.last_mut() else { return };
        let run = line.glyphs.iter().max_by_key(|g| g.range.start).map_or(0, |g| g.run);
        let Some(face) = runs.get(run as usize).map(|r| r.face.clone()) else { return };
        let dots = self.layout(&[Run { text: "…".into(), face, node: 0, space: None }], Fit::default());
        let Some(dot) = dots.lines.first().and_then(|x| x.glyphs.first()) else { return };
        // Letters that belong together, such as one and its accent, go together.
        let mut parts: Vec<(u32, f32)> = line.glyphs.iter().map(|g| (g.range.start, g.width)).collect();
        parts.sort_by_key(|p| std::cmp::Reverse(p.0));
        let mut left: f32 = parts.iter().map(|p| p.1).sum();
        let mut end = line.range.end as u32;
        for part in parts.chunk_by(|a, b| a.0 == b.0) {
            if left + dot.width <= width {
                break;
            }
            left -= part.iter().map(|p| p.1).sum::<f32>();
            end = part[0].0;
        }
        let start = line.glyphs.iter().map(|g| g.left).fold(f32::MAX, f32::min);
        line.glyphs.retain(|g| g.range.start < end);
        // Letters come in the order they are read. From here on, it is where they are that matters.
        line.glyphs.sort_by(|a, b| a.left.total_cmp(&b.left));
        let run = line.glyphs.iter().max_by_key(|g| g.range.start).map_or(run, |g| g.run);
        let whole: f32 = line.glyphs.iter().map(|g| g.width).sum::<f32>() + dot.width;
        // The dots are where reading ends: on the right, or on the left.
        let dots = Glyph { run, range: end..line.range.end as u32, rtl: line.rtl, ..dot.clone() };
        let mut at = 0.0;
        if line.rtl {
            // A line that was wrapped keeps its place on the right.
            at = if start > 0.5 { (line.width.min(width) - whole).max(0.0) } else { 0.0 };
            line.glyphs.insert(0, dots);
        } else {
            line.glyphs.push(dots);
        }
        for g in &mut line.glyphs {
            g.x += at - g.left;
            g.left = at;
            at += g.width;
        }
        line.width = at;
        l.cut = true;
    }

    fn shape(&mut self, runs: &[Run], width: Option<f32>, fit: Fit) -> Layout {
        let Some(first) = runs.first() else { return Layout::default() };
        let mut buf = Buffer::new_empty(Metrics::new(first.face.size, first.face.line.max(1.0)));
        buf.set_wrap(match (fit.wrap, fit.break_any) {
            (false, _) => Wrap::None,
            (true, _) => Wrap::WordOrGlyph,
        });
        buf.set_size(width.map(|w| w.max(1.0)), None);
        // A box in the line is a space that is spread to the width of the box.
        let gaps: Vec<f32> = runs
            .iter()
            .map(|r| match r.space {
                Some((w, _, _)) => {
                    let mut face = r.face.clone();
                    face.spacing = 0.0;
                    let plain = self.advance(&face);
                    (w - plain) / face.size
                }
                None => 0.0,
            })
            .collect();
        let spans = runs.iter().enumerate().flat_map(|(i, r)| {
            let mut a = r.face.attrs().metadata(i);
            if r.space.is_some() {
                a = a.letter_spacing(gaps[i]);
            }
            arrows(if r.space.is_some() { "\u{a0}" } else { &r.text }).map(move |(text, arrow)| {
                (text, if arrow { a.clone().family(cosmic_text::Family::Name(SIGNS)) } else { a.clone() })
            })
        });
        buf.set_rich_text(spans, &first.face.attrs(), Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.fonts, false);
        // The next stop of a tab can be so close that two columns run into each other. Then all stops are further apart.
        let tabs = (buf.tab_width() + 1)..=(2 * buf.tab_width());
        if runs.iter().any(|r| r.text.contains('\t')) && runs.iter().map(|r| r.text.len()).sum::<usize>() < 5000 {
            for apart in tabs {
                let tight = |g: &cosmic_text::LayoutGlyph, t: &str| {
                    g.w < g.font_size * 0.5 && t.get(g.start..g.end) == Some("\t")
                };
                if !buf.layout_runs().any(|l| l.glyphs.iter().any(|g| tight(g, l.text))) {
                    break;
                }
                buf.set_tab_width(apart);
                buf.shape_until_scroll(&mut self.fonts, false);
            }
        }

        // Where each hard line starts in the whole text.
        let mut starts = Vec::with_capacity(buf.lines.len());
        let whole: usize = runs.iter().map(|r| if r.space.is_some() { 2 } else { r.text.len() }).sum();
        let mut at = 0;
        for l in &buf.lines {
            starts.push(at);
            at += l.text().len() + l.ending().as_str().len();
        }
        let halves: Vec<(f32, f32)> = runs
            .iter()
            .map(|r| {
                let (up, down) = self.half(&r.face);
                match r.space {
                    Some((_, h, lift)) => (up.max(h + lift), down.max(-lift)),
                    None => (up, down),
                }
            })
            .collect();
        let text = runs.iter().map(|r| if r.space.is_some() { "\u{a0}" } else { &*r.text }).collect();
        let mut out = Layout { text, ..Layout::default() };
        let mut top = 0.0;
        for r in buf.layout_runs() {
            let start = starts[r.line_i];
            let (mut up, mut down) = halves[0];
            let mut glyphs = Vec::with_capacity(r.glyphs.len());
            let mut right: f32 = 0.0;
            for g in r.glyphs {
                let (a, d) = halves.get(g.metadata).copied().unwrap_or((up, down));
                up = up.max(a);
                down = down.max(d);
                right = right.max(g.x + g.w);
                self.lacks |= g.glyph_id == 0;
                glyphs.push(Glyph {
                    font: g.font_id,
                    id: g.glyph_id,
                    size: g.font_size,
                    weight: g.font_weight,
                    flags: g.cache_key_flags,
                    x: g.x + g.font_size * g.x_offset,
                    y: g.y - g.font_size * g.y_offset,
                    left: g.x,
                    width: g.w,
                    run: g.metadata as u16,
                    range: (start + g.start) as u32..(start + g.end) as u32,
                    rtl: g.level.is_rtl(),
                });
            }
            let from = glyphs.iter().map(|g| g.range.start as usize).min();
            let to = glyphs.iter().map(|g| g.range.end as usize).max();
            let from = from.unwrap_or(start);
            out.lines.push(Line {
                top,
                height: up + down,
                baseline: top + up,
                width: right,
                range: from..to.unwrap_or(from).min(whole.max(from)),
                glyphs,
                rtl: r.rtl,
            });
            top += up + down;
        }
        out.width = out.lines.iter().map(|l| l.width).fold(0.0, f32::max);
        out.height = top;
        out
    }

    /// The width of a plain space.
    fn advance(&mut self, face: &Face) -> f32 {
        self.layout(&[Run { text: "\u{a0}".into(), face: face.clone(), node: 0, space: None }], Fit::default()).width
    }

    /// Draws one glyph. The position decides which quarter of a pixel it is drawn for.
    pub fn key(g: &Glyph, scale: f32, x: f32, y: f32) -> (CacheKey, i32, i32) {
        // Screens this fine show the letters as they were drawn.
        let flags = if scale >= 2.0 { g.flags | CacheKeyFlags::DISABLE_HINTING } else { g.flags };
        CacheKey::new(g.font, g.id, g.size * scale, (x, y.round()), g.weight, flags)
    }

    pub fn bitmap(&mut self, key: CacheKey) -> Option<Bitmap> {
        let img = self.swash.get_image_uncached(&mut self.fonts, key)?;
        let p = img.placement;
        if p.width == 0 || p.height == 0 {
            return None;
        }
        Some(Bitmap {
            left: p.left,
            top: p.top,
            width: p.width,
            height: p.height,
            color: img.content == cosmic_text::SwashContent::Color,
            data: img.data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face() -> Face {
        Face {
            family: Family::Sans,
            size: 14.0,
            weight: 400,
            italic: false,
            line: 20.0,
            spacing: 0.0,
            tabular: false,
            color: Color::BLACK,
            underline: false,
            strike: false,
        }
    }

    fn run(text: &str) -> Run {
        Run { text: text.into(), face: face(), node: 0, space: None }
    }

    #[test]
    fn it_says_when_more_fonts_would_help() {
        let mut t = Text::new(false);
        let write = |t: &mut Text, what: &str| drop(t.layout(&[run(what)], Fit::default()));
        write(&mut t, "Bring soup");
        assert!(!t.lacks());
        write(&mut t, "\u{13000}");
        assert!(t.lacks());
        t.take(Fonts::find(false));
        assert!(!t.lacks());
    }

    #[test]
    fn a_tab_keeps_columns_apart() {
        let mut t = Text::new(false);
        for word in ["", "i", "it", "Sum", "Oats", "Total", "Apples", "Carrots", "Blueberries"] {
            let l = t.layout(&[run(&format!("{word}\t15\n1\t2"))], Fit::default());
            let gap = l.lines[0].glyphs[word.len()].width;
            assert!(gap >= 7.0, "{gap} after {word}");
            // Both lines have the same stops.
            let second = |i: usize, at: usize| l.lines[i].glyphs[at].left;
            assert!(word.len() > 2 || second(0, word.len() + 1) == second(1, 2), "{word}");
        }
    }

    #[test]
    fn wraps_and_cuts() {
        let mut t = Text::new(false);
        let words = [run("Bring soup for the winter map, it drains stamina like mad.")];
        let one = t.layout(&words, Fit { wrap: true, ..Fit::default() });
        assert_eq!((one.lines.len(), one.height), (1, 20.0));
        let many = t.layout(&words, Fit { width: Some(120.0), wrap: true, ..Fit::default() });
        assert!(many.lines.len() > 2 && many.width <= 120.0);
        let cut = t.layout(&words, Fit { width: Some(120.0), ellipsis: true, ..Fit::default() });
        assert!(cut.cut && cut.lines.len() == 1 && cut.width <= 120.0);
        let two = t.layout(&words, Fit { width: Some(120.0), wrap: true, lines: Some(2), ..Fit::default() });
        assert!(two.cut && two.lines.len() == 2);
    }

    /// The dots are at the end of what is read, which is on the left in Arabic and Hebrew, and nothing lies under them.
    #[test]
    fn cuts_where_reading_ends() {
        let mut t = Text::new(false);
        let narrow = Fit { width: Some(90.0), ellipsis: true, ..Fit::default() };
        for (text, left) in [
            ("Bring soup for the winter map", false),
            ("محمد عبد الرحمن بن خالد الأندلسي", true),
            ("שלום לכולם וברוכים הבאים לחדר", true),
            ("Map of שלום לכולם וברוכים הבאים", false),
        ] {
            let l = t.layout(&[run(text)], narrow);
            let line = &l.lines[0];
            assert!(l.cut && line.width <= 90.0, "{text}");
            let dots = if left { line.glyphs.first() } else { line.glyphs.last() }.unwrap();
            assert_eq!(dots.range.end as usize, text.len(), "{text}");
            let start = line.glyphs.iter().map(|g| g.range.start).min();
            assert_eq!(start, Some(0), "{text}: its start is there");
            let first = line.glyphs.iter().rfind(|g| g.range.start == 0).unwrap();
            assert!(!left || first.left + first.width > line.width - 0.1, "{text}: it starts on the right");
            for pair in line.glyphs.windows(2) {
                assert!((pair[0].left + pair[0].width - pair[1].left).abs() < 0.01, "{text}");
            }
        }
    }

    #[test]
    fn shared_characters_look_like_at_home() {
        let fonts = |l: &[&str]| {
            let of = reads(l.iter().map(|l| (*l).to_owned()));
            PlatformFallback.script_fallback(unicode_script::Script::Han, of)
        };
        let all = [&["zh-CN"], &["ja-JP"], &["ko-KR"], &["zh-TW"], &["zh-HK"]].map(|l| fonts(l));
        for (i, f) in all.iter().enumerate() {
            assert!(!f.is_empty() && !all[..i].contains(f), "{f:?}");
        }
        assert_eq!(fonts(&["en-US", "ja-JP"]), all[1], "the second language tells, if the first doesn't use them");
        assert_eq!(fonts(&["zh-Hant-TW"]), all[3]);
        assert_eq!(fonts(&["zh-Hant-HK"]), all[4]);
        assert_eq!(fonts(&["zh_Hans_SG.UTF-8"]), all[0]);
        assert_eq!(fonts(&["tr-TR"]), fonts(&[]));
    }

    #[test]
    fn arrows_are_letters() {
        let parts = |t| arrows(t).collect::<Vec<_>>();
        assert_eq!(parts(""), []);
        assert_eq!(parts("plain → text"), [("plain → text", false)]);
        assert_eq!(parts("⇧↩ sends"), [("⇧", false), ("↩", true), (" sends", false)]);
        assert_eq!(parts("↩↪"), [("↩", true), ("↪", true)]);
        // Someone picked the emoji.
        assert_eq!(parts("a ↩\u{fe0f} b"), [("a ↩\u{fe0f} b", false)]);
        let mut t = Text::new(false);
        let l = t.layout(&[run("a↩b")], Fit::default());
        assert_eq!((l.text.as_str(), l.lines[0].glyphs.len()), ("a↩b", 3));
    }

    #[test]
    fn finds_the_caret_and_back() {
        let mut t = Text::new(false);
        let l = t.layout(&[run("Watch this\nfirst")], Fit { wrap: true, ..Fit::default() });
        assert_eq!(l.lines.len(), 2);
        for at in 0..=16 {
            let (line, x) = l.caret(at);
            assert_eq!(line, usize::from(at > 10), "at {at}");
            assert_eq!(l.hit(x + 0.1, l.lines[line].top + 1.0), at);
        }
    }

    /// How dark the top and the bottom row of an "x" are, next to its darkest one.
    fn ends(family: Family, size: f32, scale: f32) -> (f32, f32) {
        let mut t = Text::new(false);
        let l = t.layout(&[Run { face: Face { family, size, ..face() }, ..run("x") }], Fit::default());
        let b = t.bitmap(Text::key(&l.lines[0].glyphs[0], scale, 0.0, 0.0).0).unwrap();
        let rows: Vec<f32> =
            b.data.chunks(b.width as usize).map(|r| r.iter().map(|v| f32::from(*v)).sum::<f32>()).collect();
        let most = rows.iter().copied().fold(0.0, f32::max);
        (rows[0] / most, rows[rows.len() - 1] / most)
    }

    #[test]
    fn letters_fill_whole_rows() {
        for family in [Family::Sans, Family::Mono] {
            for size in [12.0, 12.5, 13.0, 13.5, 14.0] {
                for scale in [1.0, 1.25, 1.5] {
                    let (top, bottom) = ends(family, size, scale);
                    assert!(top > 0.6 && bottom > 0.6, "{family:?} {size} at {scale}: {top} {bottom}");
                }
            }
        }
    }

    #[test]
    fn leaves_room_for_boxes() {
        let mut t = Text::new(false);
        let gap = Run { space: Some((20.0, 20.0, -4.0)), ..run("") };
        let l = t.layout(&[run("a"), gap, run("b")], Fit { wrap: true, ..Fit::default() });
        let g = l.lines[0].glyphs.iter().find(|g| g.run == 1).unwrap();
        assert!((g.width - 20.0).abs() < 0.1, "{}", g.width);
    }
}
