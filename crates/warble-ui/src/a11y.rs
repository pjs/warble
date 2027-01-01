// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Describes the screen to screen readers, and does what they ask.

use accesskit::{
    Action, ActionData, ActionRequest, AriaCurrent, HasPopup, Invalid, Live, Node as Told, NodeId, Rect as Bounds,
    Role, TextDirection, TextPosition, TextSelection, Toggled, TreeId, TreeInfo, TreeUpdate,
};

use crate::cx::Cx;
use crate::el::{Body, On};
use crate::geom::Rect;
use crate::style::Display;
use crate::tree::{NONE, Node, flag};
use crate::ui::Ui;

const ROOT: NodeId = NodeId(1);

fn role<S>(n: &Node<S>) -> Role {
    if let Some(r) = n.attr("role") {
        return match r {
            "alert" => Role::Alert,
            "alertdialog" => Role::AlertDialog,
            "button" => Role::Button,
            "checkbox" => Role::CheckBox,
            "dialog" => Role::Dialog,
            "group" => Role::Group,
            "heading" => Role::Heading,
            "img" => Role::Image,
            "link" => Role::Link,
            "list" => Role::List,
            "listbox" => Role::ListBox,
            "listitem" => Role::ListItem,
            "log" => Role::Log,
            "menu" => Role::Menu,
            "menuitem" => Role::MenuItem,
            "menuitemcheckbox" => Role::MenuItemCheckBox,
            "menuitemradio" => Role::MenuItemRadio,
            "meter" => Role::Meter,
            "option" => Role::ListBoxOption,
            "progressbar" => Role::ProgressIndicator,
            "radio" => Role::RadioButton,
            "radiogroup" => Role::RadioGroup,
            "search" => Role::SearchInput,
            "status" => Role::Status,
            "switch" => Role::Switch,
            "tab" => Role::Tab,
            "tablist" => Role::TabList,
            "toolbar" => Role::Toolbar,
            "tooltip" => Role::Tooltip,
            _ => Role::GenericContainer,
        };
    }
    match (n.tag, &n.body) {
        ("button", _) => Role::Button,
        ("nav", _) => Role::Navigation,
        ("main", _) => Role::Main,
        ("article", _) => Role::Article,
        ("header", _) => Role::Header,
        ("h1" | "h2" | "h3", _) => Role::Heading,
        // As a paragraph, it would be silent on Linux.
        ("p", _) => Role::Label,
        (_, Body::Slider { .. }) => Role::Slider,
        (_, Body::Field(f)) if f.secret => Role::PasswordInput,
        (_, Body::Field(f)) if f.multiline => Role::MultilineTextInput,
        (_, Body::Field(_)) => Role::TextInput,
        (_, Body::Picture { .. } | Body::Video { .. }) if n.attr("aria-label").is_some() => Role::Image,
        _ => Role::GenericContainer,
    }
}

const MAC: bool = cfg!(target_os = "macos");

/// What is said so far, while going over the screen.
struct Out {
    scale: f64,
    nodes: Vec<(NodeId, Told)>,
}

/// The newest line of a chat that a screen reader has read out, so that it isn't read again when a dialog closes, someone
/// reacts to it, or only its time changes.
#[derive(Default)]
pub struct Heard {
    /// The chat, and its last line with what it said.
    chat: Option<NodeId>,
    last: Option<(NodeId, Option<String>)>,
    /// The lines that are read out as soon as they are there.
    fresh: Vec<NodeId>,
    /// Whether the chat was told the last time.
    there: bool,
    seen: bool,
}

/// How many new lines are read out if they come at once.
const AT_ONCE: usize = 5;

impl Heard {
    /// Which of these lines are new.
    fn take(&mut self, chat: NodeId, all: &[NodeId], name: Option<String>) -> &[NodeId] {
        let back = self.chat == Some(chat) && !self.there;
        let old = self.last.take().filter(|_| self.chat == Some(chat));
        self.seen = true;
        self.chat = Some(chat);
        let Some(last) = all.last().copied() else {
            self.fresh.clear();
            return &[];
        };
        match &old {
            Some((id, said)) if *id == last => {
                if back || *said != name {
                    self.fresh.clear();
                }
            }
            _ => {
                let from = old.and_then(|(id, _)| all.iter().position(|a| *a == id)).map_or(all.len() - 1, |i| i + 1);
                self.fresh = all[from.max(all.len().saturating_sub(AT_ONCE))..].to_vec();
            }
        }
        self.last = Some((last, name));
        &self.fresh
    }
}

/// Scrolling moves what is on the screen without describing it again, and a magnifier or voice control still has to find
/// it. This says when to tell them, now and then on the way and once at the end.
#[derive(Default)]
pub struct Places {
    told: u64,
    at: Option<f64>,
}

impl Places {
    /// The screen was told with everything in these places.
    pub fn told(&mut self, places: u64) {
        *self = Self { told: places, at: None };
    }

    /// The screen was drawn with everything in these places.
    pub fn drawn(&mut self, places: u64, now: f64) {
        if places != self.told && self.at.is_none() {
            self.at = Some(now + 0.2);
        }
    }

    /// When to tell the screen again, if anything has moved.
    pub fn due(&self) -> f64 {
        self.at.unwrap_or(f64::INFINITY)
    }
}

/// Words that belong together, such as those of a line with a bold one in the middle.
#[derive(Default)]
struct Said {
    id: u64,
    text: String,
    rect: Rect,
}

impl Out {
    fn bounds(&self, r: Rect) -> Bounds {
        let k = |v: f32| f64::from(v) * self.scale;
        Bounds::new(k(r.x), k(r.y), k(r.right()), k(r.bottom()))
    }

    /// Ends the words that were gathered.
    fn end(&mut self, said: &mut Said, up: &mut Vec<NodeId>) {
        let said = std::mem::take(said);
        let text = said.text.trim();
        if !text.is_empty() {
            let mut t = Told::new(Role::Label);
            t.set_value(text);
            t.set_bounds(self.bounds(said.rect));
            self.nodes.push((NodeId(said.id), t));
            up.push(NodeId(said.id));
        }
    }

    /// Keeps some of these from being read out along with what they are in.
    fn hush(&mut self, all: Vec<NodeId>, which: impl Fn(Role) -> bool) {
        for k in all {
            if let Some(t) = self.node(k).filter(|t| which(t.role())) {
                t.set_live(Live::Off);
            }
        }
    }

    fn node(&mut self, id: NodeId) -> Option<&mut Told> {
        self.nodes.iter_mut().rev().find(|(i, _)| *i == id).map(|(_, n)| n)
    }
}

impl<S> Ui<S> {
    /// The words of an element, if need be without those on buttons.
    pub fn words(&self, i: usize, buttons: bool, out: &mut String) {
        let n = &self.tree.nodes[i];
        if n.attr("aria-hidden").is_some() {
            return;
        }
        if let Some(t) = &n.text {
            out.push_str(t);
        } else if let Some(l) = n.attr("aria-label") {
            out.push_str(l);
        } else {
            self.words_in(i, buttons, out);
        }
    }

    fn words_in(&self, i: usize, buttons: bool, out: &mut String) {
        let mut apart = false;
        for &k in &self.tree.nodes[i].kids {
            if !buttons && self.tree.nodes[k as usize].tag == "button" {
                continue;
            }
            let flows = self.flows(k as usize);
            if !out.is_empty() && !out.ends_with(' ') && (apart || !flows) {
                out.push(' ');
            }
            apart = !flows;
            self.words(k as usize, buttons, out);
        }
    }

    /// Everything on the screen, the way a screen reader wants it.
    pub fn told(&self, name: &str, scale: f64) -> TreeUpdate {
        self.read.set(true);
        let mut out = Out { scale, nodes: vec![] };
        let mut root = Told::new(Role::Window);
        root.set_label(name);
        root.set_bounds(Bounds::new(0.0, 0.0, f64::from(self.size.0) * scale, f64::from(self.size.1) * scale));
        if !self.tree.nodes.is_empty() {
            let mut kids = Vec::new();
            self.heard.borrow_mut().seen = false;
            self.tell_all(&[0], &mut out, &mut kids, false);
            root.set_children(kids);
            let mut heard = self.heard.borrow_mut();
            heard.there = heard.seen;
        }
        let mut nodes = out.nodes;
        nodes.push((ROOT, root));
        let focus = self.focus.filter(|f| nodes.iter().any(|(id, _)| id.0 == *f)).map_or(ROOT, NodeId);
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo { root: ROOT, toolkit_name: Some("Warble".into()), toolkit_version: None }),
            tree_id: TreeId::ROOT,
            focus,
        }
    }

    /// Elements next to each other, with the words between them.
    fn tell_all(&self, kids: &[u32], out: &mut Out, up: &mut Vec<NodeId>, whole: bool) {
        let mut said = Said::default();
        for k in self.bottom_up(kids) {
            self.tell_node(k as usize, out, up, &mut said, whole);
        }
        out.end(&mut said, up);
    }

    /// Whoever asks what is at a place gets the last one there, so what lies over something that follows has to come after
    /// it. Everything else stays in the order it is read in.
    fn bottom_up(&self, kids: &[u32]) -> Vec<u32> {
        let nodes = &self.tree.nodes;
        let z = |k: &u32| nodes[*k as usize].style.z.unwrap_or(0);
        let mut kids = kids.to_vec();
        let covers = |a: &u32, b: &u32| {
            let both = nodes[*a as usize].rect.cross(&nodes[*b as usize].rect);
            z(a) > z(b) && both.w > 1.0 && both.h > 1.0
        };
        let mut above = kids.iter().enumerate().filter(|(_, k)| z(k) > 0);
        if above.any(|(i, a)| kids[i + 1..].iter().any(|b| covers(a, b))) {
            kids.sort_by_key(z);
        }
        kids
    }

    /// Whether an element is part of a line of text.
    fn flows(&self, i: usize) -> bool {
        let nodes = &self.tree.nodes;
        let n = &nodes[i];
        let mut over = n.parent;
        while over != NONE && nodes[over as usize].style.display == Display::Contents {
            over = nodes[over as usize].parent;
        }
        let apart = over == NONE
            || matches!(
                nodes[over as usize].style.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            );
        !apart && (n.text.is_some() || n.style.display == Display::Inline)
    }

    /// With `whole`, the words are already in the name of what is around it.
    fn tell_node(&self, i: usize, out: &mut Out, up: &mut Vec<NodeId>, said: &mut Said, whole: bool) {
        let n = &self.tree.nodes[i];
        let loose = matches!(n.style.display, Display::Contents | Display::Inline);
        let hidden = n.attr("aria-hidden").is_some() || n.has(flag::INERT) || n.style.display == Display::None;
        if n.text.is_none() && (hidden || !n.style.visible || !(n.seen || loose)) {
            return;
        }
        let flows = self.flows(i);
        if !flows && n.style.display != Display::Contents {
            out.end(said, up);
        }
        if let Some(text) = &n.text {
            if whole {
                return;
            }
            if said.id == 0 {
                let mut over = i;
                while !self.tree.nodes[over].seen && self.tree.nodes[over].parent != NONE {
                    over = self.tree.nodes[over].parent as usize;
                }
                (said.id, said.rect) = (n.id, self.in_sight(over));
            }
            said.text.push_str(text);
            if !flows {
                out.end(said, up);
            }
            return;
        }
        let role = role(n);
        let plain = role == Role::GenericContainer && n.attr("aria-label").is_none() && !n.takes_focus();
        if plain {
            // Boxes that only hold others are left out.
            if flows || n.style.display == Display::Contents {
                for &c in &n.kids {
                    self.tell_node(c as usize, out, up, said, whole);
                }
            } else {
                self.tell_all(&n.kids, out, up, whole);
            }
            return;
        }
        out.end(said, up);
        let opens = n.attr("aria-haspopup");
        // On a Mac, only this one says that it opens a menu.
        let menu = opens == Some("menu");
        let mut t = Told::new(if MAC && menu && role == Role::Button { Role::ComboBox } else { role });
        t.set_bounds(out.bounds(self.in_sight(i)));
        if opens.is_some() {
            t.set_has_popup(if menu { HasPopup::Menu } else { HasPopup::Dialog });
        }
        let named = matches!(
            role,
            Role::Button
                | Role::Link
                | Role::MenuItem
                | Role::MenuItemCheckBox
                | Role::MenuItemRadio
                | Role::RadioButton
                | Role::Switch
                | Role::CheckBox
                | Role::Tab
                | Role::ListBoxOption
                | Role::Heading
                | Role::Label
                | Role::Article
        );
        let label = n.attr("aria-label").map(str::to_owned).or_else(|| {
            named.then(|| {
                let mut s = String::new();
                self.words_in(i, role != Role::Article, &mut s);
                s.trim().to_owned()
            })
        });
        let label = label.filter(|l| !l.is_empty()).or_else(|| n.attr("data-tip").map(str::to_owned));
        if let Some(l) = label {
            if role == Role::Label { t.set_value(l) } else { t.set_label(l) }
        }
        if n.has(flag::DISABLED) {
            t.set_disabled();
        }
        if n.takes_focus() {
            t.add_action(Action::Focus);
        }
        if n.handler(On::Click).is_some() {
            t.add_action(Action::Click);
        }
        if n.handler(On::Menu).is_some() {
            t.add_action(Action::ShowContextMenu);
        }
        if let Some(v) = n.attr("aria-pressed").or(n.attr("aria-checked")) {
            t.set_toggled(Toggled::from(v == "true"));
        }
        // Picking something from a list under a text field does it at once, so that is pressed like a button and never stays
        // selected. The active descendant says which one the arrow keys are at.
        if let Some(v) = n.attr("aria-selected").filter(|_| role != Role::ListBoxOption) {
            t.set_selected(v == "true");
        }
        if let Some(v) = n.attr("aria-current") {
            t.set_aria_current(if v == "page" { AriaCurrent::Page } else { AriaCurrent::True });
            // A Mac doesn't hear about it otherwise.
            if MAC && role == Role::Button {
                t.set_toggled(Toggled::True);
            }
        }
        // The focus stays in a text field while the arrow keys go through the list under it.
        if let Some(i) = n.attr("aria-activedescendant").and_then(|id| self.by_name(id)) {
            t.set_active_descendant(NodeId(self.tree.nodes[i].id));
        }
        // Windows has no other way to press something that says that it opens a menu.
        if let Some(open) = self.is_open(i) {
            t.set_expanded(open);
            t.add_action(if open { Action::Collapse } else { Action::Expand });
        }
        if n.attr("aria-invalid").is_some() {
            t.set_invalid(Invalid::True);
        }
        // What shows while the pointer rests on it, such as who reacted, unless that is its name.
        let tip = n.attr("data-tip").filter(|v| t.label() != Some(*v));
        // On Linux, whatever is in a group is read with it already.
        let twice = cfg!(target_os = "linux") && role == Role::Group;
        if let Some(v) = n.attr("aria-description").or(tip).filter(|_| !twice) {
            t.set_description(v);
        }
        if let Some(v) = n.attr("data-key").filter(|v| !v.is_empty()) {
            t.set_keyboard_shortcut(v);
        }
        match role {
            Role::Status => t.set_live(Live::Polite),
            Role::Alert | Role::AlertDialog => t.set_live(Live::Assertive),
            Role::Dialog => t.set_modal(),
            // In percent. One that only turns has no number.
            Role::ProgressIndicator => {
                if let Some(v) = n.attr("aria-valuenow").and_then(|v| v.parse().ok()) {
                    t.set_min_numeric_value(0.0);
                    t.set_max_numeric_value(100.0);
                    t.set_numeric_value(v);
                }
            }
            Role::Heading => t.set_level(n.tag.as_bytes().get(1).map_or(2, |c| usize::from(c.saturating_sub(b'0')))),
            _ => {}
        }
        let mut kids = Vec::new();
        match &n.body {
            Body::Slider { min, max, step, value } => {
                t.set_min_numeric_value(f64::from(*min));
                t.set_max_numeric_value(f64::from(*max));
                t.set_numeric_value_step(f64::from(*step));
                t.set_numeric_value(f64::from(*value));
                t.add_action(Action::SetValue);
                t.add_action(Action::Increment);
                t.add_action(Action::Decrement);
            }
            Body::Field(f) => {
                if !f.hint.is_empty() {
                    t.set_placeholder(f.hint.clone());
                    if t.label().is_none() {
                        t.set_label(f.hint.clone());
                    }
                }
                t.add_action(Action::SetValue);
                t.add_action(Action::ReplaceSelectedText);
                t.add_action(Action::SetTextSelection);
                self.tell_field(i, f.secret, out.scale, &mut t, &mut out.nodes, &mut kids);
            }
            _ => {}
        }
        self.tell_all(&n.kids, out, &mut kids, named);
        if role == Role::Log {
            // Only new ones are read out by themselves, without the buttons in them. While the end of the chat isn't there,
            // what comes last is old.
            let older = n.parent != NONE && self.tree.nodes[n.parent as usize].open;
            let name = kids.last().and_then(|k| out.node(*k)).and_then(|t| t.label().map(str::to_owned));
            let fresh = if older { vec![] } else { self.heard.borrow_mut().take(NodeId(n.id), &kids, name).to_vec() };
            for k in fresh {
                let inner = out.node(k).map(|t| {
                    t.set_live(Live::Polite);
                    t.children().to_vec()
                });
                out.hush(inner.unwrap_or_default(), |_| true);
            }
        }
        if role == Role::AlertDialog {
            out.hush(kids.clone(), |r| r != Role::Label);
        }
        t.set_children(kids);
        out.nodes.push((NodeId(n.id), t));
        up.push(NodeId(n.id));
    }

    /// The lines of a text field, so a screen reader can follow the caret.
    fn tell_field(
        &self,
        i: usize,
        secret: bool,
        scale: f64,
        t: &mut Told,
        nodes: &mut Vec<(NodeId, Told)>,
        kids: &mut Vec<NodeId>,
    ) {
        let n = &self.tree.nodes[i];
        let text = n.edit_text.clone().unwrap_or_default();
        let (lines, at) = self.field_lines(i);
        let shown = if secret { "•".repeat(text.chars().count()) } else { text };
        t.set_value(shown.clone());
        let line_id = |l: usize| NodeId(n.id ^ (0x9E37_79B9_7F4A_7C15u64.wrapping_mul(l as u64 + 1)));
        let ends: Vec<usize> =
            (0..lines.lines.len()).map(|l| lines.lines.get(l + 1).map_or(shown.len(), |x| x.range.start)).collect();
        for (l, line) in lines.lines.iter().enumerate() {
            let part = shown.get(line.range.start..ends[l]).unwrap_or_default();
            let mut run = Told::new(Role::TextRun);
            run.set_value(part);
            run.set_character_lengths(part.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
            run.set_text_direction(TextDirection::LeftToRight);
            let (x, y) = (f64::from(at.x) * scale, f64::from(at.y + line.top) * scale);
            run.set_bounds(Bounds::new(x, y, x + f64::from(line.width) * scale, y + f64::from(line.height) * scale));
            nodes.push((line_id(l), run));
            kids.push(line_id(l));
        }
        let Some(e) = self.tree.keep.get(&n.id).and_then(|k| k.edit.as_ref()) else { return };
        let spot = |at: usize| {
            let l = lines.lines.iter().rposition(|l| l.range.start <= at).unwrap_or(0);
            let from = lines.lines.get(l).map_or(0, |l| l.range.start);
            TextPosition { node: line_id(l), character_index: shown.get(from..at).map_or(0, |s| s.chars().count()) }
        };
        if !lines.lines.is_empty() && !secret {
            t.set_text_selection(TextSelection { anchor: spot(e.anchor), focus: spot(e.caret) });
        }
    }

    /// Whether something that opens and closes is open. A Mac doesn't want to know that of a button with a menu.
    fn is_open(&self, i: usize) -> Option<bool> {
        let n = &self.tree.nodes[i];
        let menu = (n.attr("aria-haspopup").is_some() && !MAC).then(|| n.attr("data-open").is_some());
        n.attr("aria-expanded").map(|v| v == "true").or(menu)
    }

    /// Does what a screen reader asks for.
    pub fn asked(&mut self, r: &ActionRequest, state: &mut S, now: f64) {
        let id = r.target_node.0;
        let Some(i) = self.tree.index(id) else { return };
        let cx = Cx { keyboard: true, ..self.cx(now) };
        match r.action {
            Action::Click => {
                let n = &self.tree.nodes[i];
                if n.takes_focus() && n.attr("data-keep-focus").is_none() {
                    self.set_focus(Some(id), true, state, now);
                }
                self.tell(i, On::Click, cx, state);
            }
            Action::Expand | Action::Collapse => {
                let n = &self.tree.nodes[i];
                if self.is_open(i) == Some(r.action == Action::Expand) {
                    return;
                }
                // What opens and closes does both with a click, but a menu closes with one beside it.
                if n.attr("data-open").is_some() {
                    if let Some(under) = self.tree.nodes.iter().position(|n| n.attr("data-under").is_some()) {
                        self.tell(under, On::Down, cx, state);
                    }
                } else {
                    self.tell(i, On::Click, cx, state);
                }
            }
            Action::ShowContextMenu => {
                self.tell(i, On::Menu, cx, state);
            }
            Action::Focus => {
                self.set_focus(Some(id), true, state, now);
                self.reveal(i, false);
            }
            Action::Blur => self.set_focus(None, false, state, now),
            Action::ScrollIntoView => self.reveal(i, false),
            Action::SetValue | Action::ReplaceSelectedText => match &r.data {
                Some(ActionData::Value(v)) => {
                    self.set_focus(Some(id), true, state, now);
                    if r.action == Action::SetValue
                        && let Some(e) = self.tree.keep.get_mut(&id).and_then(|k| k.edit.as_mut())
                    {
                        e.pick_all();
                    }
                    self.type_text(v, state, now);
                }
                Some(ActionData::NumericValue(v)) => {
                    self.tell(i, On::Input, Cx { value: *v as f32, ..cx }, state);
                }
                _ => {}
            },
            Action::Increment | Action::Decrement => {
                if let Body::Slider { min, max, step, value } = self.tree.nodes[i].body {
                    let to = if r.action == Action::Increment { value + step } else { value - step };
                    self.tell(i, On::Input, Cx { value: to.clamp(min, max), ..cx }, state);
                }
            }
            _ => {}
        }
        self.stale = true;
    }
}
