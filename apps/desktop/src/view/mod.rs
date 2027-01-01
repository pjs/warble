// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything the windows show.

pub mod art;
pub mod bots;
pub mod chat;
pub mod dialogs;
pub mod parts;
pub mod people;
pub mod search;
pub mod settings;
pub mod setup;
pub mod shell;
pub mod streams;
pub mod tags;

use warble_ui::{El, On};

use crate::app::{App, Net, View};
use crate::dialog::Dlg;
use crate::t;
use tags::{div, span};

/// What every window starts with: the look that fits the system and your settings.
pub fn frame(a: &App) -> El<App> {
    let p = &a.prefs;
    let open = a.view != View::Setup;
    let by = a.menu.as_ref().map(|m| m.by.to_string()).unwrap_or_default();
    div("wb")
        .attr("data-opener", by)
        .cls(a.os.class())
        .cls_if(a.dark(), "dark")
        .cls_if(a.net == Net::Off, "netoff")
        .cls_if(p.contrast, "hc")
        .cls_if(a.calm(), "calm")
        .cls_if(a.rail && open, "rail")
        .cls_if(a.narrow && open, "nar")
}

/// The main window.
pub fn main(a: &App) -> El<App> {
    let joins = matches!(a.dlg, Some(Dlg::JoinAs { step: 1, .. }));
    let dialog = dialogs::show(a);
    let mut shell = shell::shell(a).inert(joins);
    if dialog.is_some() {
        // Nobody can press anything behind a dialog, so a screen reader doesn't get there either.
        shell = shell.attr("aria-hidden", "true");
    }
    frame(a)
        .on(On::Key, |a, c| a.pressed(c))
        .kid(shell)
        .kid(streams::full(a).map(|e| e.key("full")))
        .kid(a.tube.as_ref().filter(|t| t.full).map(|_| {
            div("fullv")
                .key("tube")
                .kid(div("").css("position:absolute;inset:0").body(warble_ui::Body::Hole("tube".into())))
        }))
        .kid(dialog.map(|e| e.key("dialog")))
        .kid(dialogs::ring(a).map(|e| e.key("ring")))
        .kid(toasts(a))
        .kid(menus(a, "main"))
}

/// The menu that is open in a window, if one is.
pub fn menus(a: &App, win: &str) -> Option<El<App>> {
    let m = a.menu.as_ref().filter(|m| &*m.win == win)?;
    // A click anywhere else closes it.
    let under = div("").css("position:absolute;inset:0").attr("data-under", "").on(On::Down, |a, _| a.menu = None);
    Some(div("").key("menus").css("position:absolute;inset:0;z-index:52").kid(under).kid(parts::menu(a, m)))
}

fn toasts(a: &App) -> El<App> {
    let list = a.toasts.iter().map(|t| {
        let id = t.id;
        let icon = t.icon.map(|n| span(if t.bad { "badt" } else { "t2" }).kid(art::ic(n, 18.0)));
        let words = if t.more.is_empty() {
            span("f1").kid(t.text.clone())
        } else {
            span("f1").kid(span("b5").css("display:block").kid(t.text.clone())).kid(span("t2 sm").kid(t.more.clone()))
        };
        let button = t.button.clone().map(|(l, f)| {
            parts::btn("s", l).click(move |a, c| {
                a.untoast(id);
                f(a, c);
            })
        });
        let shut = t.until.is_none().then(|| parts::ib("x", t!("Dismiss")).click(move |a, _| a.untoast(id)));
        let (hold, leave) = (move |a: &mut App| a.held = Some(id), |a: &mut App| a.held = None);
        div("toast")
            .attr("data-over", "")
            .key(id.to_string())
            .on(On::Enter, move |a, _| hold(a))
            .on(On::Leave, move |a, _| leave(a))
            .on(On::Focus, move |a, _| hold(a))
            .on(On::Blur, move |a, _| leave(a))
            .kid(icon)
            .kid(words)
            .kid(button)
            .kid(shut)
    });
    div("toasts")
        .role("status")
        .css(format!("left:{}px", a.notices_from.unwrap_or_else(|| a.covered())))
        .css_if(a.ringing.is_some(), "top:148px")
        .kids(list)
}
