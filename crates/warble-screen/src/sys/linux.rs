// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Linux. On Wayland the desktop lets the person pick and hands over a PipeWire stream. On X11 Warble looks itself.

use std::os::fd::OwnedFd;
use std::sync::{Arc, mpsc};

use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use futures_util::StreamExt as _;
use warble_late::{Lib, has};

use super::gnome;
use super::pipes::{self, From};
use super::x11;
use crate::find::{Found, Kind, PICK, What};
use crate::picture::Slot;
use crate::share::Hear;
use crate::{Res, say};

pub fn system_picks() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Only PipeWire can take the sound of one program.
pub fn shares_sound() -> bool {
    let dirs = ["PIPEWIRE_RUNTIME_DIR", "XDG_RUNTIME_DIR"].into_iter().filter_map(std::env::var_os);
    dirs.map(std::path::PathBuf::from).any(|d| d.join("pipewire-0").exists()) && has(Lib::PipeWire)
}

pub fn allowed() -> bool {
    true
}

pub fn list() -> Res<Vec<Found>> {
    if !system_picks() {
        return x11::list();
    }
    let (title, app) = (String::new(), String::new());
    Ok(vec![Found { id: PICK.into(), kind: Kind::Screen, title, app, size: (0, 0), still: None }])
}

pub fn start(what: &What, slot: Arc<Slot>, hear: Hear) -> Res<Box<dyn Send>> {
    if what.id == PICK || system_picks() {
        let p = pick(what.cursor, slot.clone())?;
        // The desktop has to know before it asks what to share.
        slot.has_pointer(what.cursor, None);
        let video = pipes::watch(p.remote, p.node, slot)?;
        // The desktop doesn't say whose window it is, so all sound but Warble's goes along.
        let sound = pipes::listen(From::All, hear).map_err(|e| tracing::warn!("no sound: {e}")).ok();
        return Ok(Box::new((video, sound, p.session)));
    }
    let (video, pid) = x11::watch(what.id, what.cursor, slot)?;
    let sound = whose(what.id, pid).ok_or_else(|| "it isn't known whose window it is".into());
    let sound = sound.and_then(|from| pipes::listen(from, hear));
    let sound = sound.map_err(|e| tracing::warn!("no sound: {e}")).ok();
    Ok(Box::new((video, sound)))
}

/// Whose sound goes with what is shared. All of it goes only with a whole screen.
fn whose(id: &str, pid: Option<u32>) -> Option<From> {
    if x11::is_screen(id) { Some(From::All) } else { pid.map(From::Program) }
}

struct Picked {
    node: u32,
    remote: OwnedFd,
    /// The desktop stops the stream when this goes.
    session: Session,
}

struct Session(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            let _ = s.send(());
        }
    }
}

/// A line to the desktop for one share. The one that ashpd keeps for everybody only works as long as the thread that first
/// used it, and after that nobody would get an answer.
async fn line() -> ashpd::Result<ashpd::zbus::Connection> {
    let line = ashpd::zbus::Connection::session().await?;
    // A program that isn't in a sandbox says who it is, so that the desktop can name it.
    let dev = option_env!("WARBLE_CHANNEL").is_some_and(|c| c.eq_ignore_ascii_case("dev"));
    let id = if dev { "io.github.pjs.warble.dev" } else { "io.github.pjs.warble" };
    if let Ok(id) = ashpd::AppID::try_from(id)
        && let Err(e) = ashpd::register_host_app_with_connection(line.clone(), id).await
    {
        tracing::debug!("the desktop doesn't take the app's name: {e}");
    }
    Ok(line)
}

/// Asks the desktop to let the person pick something. It answers when they have.
fn pick(cursor: bool, slot: Arc<Slot>) -> Res<Picked> {
    // Nobody should pick something that can't be shown then.
    if !has(Lib::PipeWire) {
        return Err("libpipewire is missing".into());
    }
    let (tx, rx) = mpsc::channel();
    let (end, ended) = tokio::sync::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("portal".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => return drop(tx.send(Err(e.to_string()))),
            };
            rt.block_on(async {
                let ask = async {
                    let p = Screencast::with_connection(line().await?).await?;
                    let session = p.create_session(Default::default()).await?;
                    let modes = p.available_cursor_modes().await.unwrap_or(CursorMode::HIDDEN);
                    let cursor = if cursor && modes.contains(CursorMode::EMBEDDED) {
                        CursorMode::EMBEDDED
                    } else {
                        CursorMode::HIDDEN
                    };
                    let what = SelectSourcesOptions::default()
                        .set_cursor_mode(cursor)
                        .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                        .set_multiple(false)
                        .set_persist_mode(PersistMode::DoNot);
                    p.select_sources(&session, what).await?;
                    let got = p.start(&session, None, Default::default()).await?.response()?;
                    let first = got.streams().first();
                    if first.and_then(|s| s.source_type()) == Some(SourceType::WINDOW) {
                        slot.tell_window();
                    }
                    let node = first.map(|s| s.pipe_wire_node_id());
                    let at = first.filter(|s| s.source_type() == Some(SourceType::MONITOR)).and_then(|s| s.position());
                    let remote = p.open_pipe_wire_remote(&session, Default::default()).await?;
                    Ok::<_, ashpd::Error>((session, node, remote, at))
                };
                match ask.await {
                    Ok((session, Some(node), remote, at)) => {
                        let _ = tx.send(Ok((node, remote)));
                        // The desktop has a button of its own to stop it, and it ends when the shared window closes.
                        let closed = async {
                            match session.receive_closed().await {
                                Ok(mut c) => drop(c.next().await),
                                Err(e) => {
                                    tracing::warn!("nobody will hear when the desktop stops the stream: {e}");
                                    std::future::pending::<()>().await;
                                }
                            }
                        };
                        let off = async {
                            match at {
                                Some(at) => gnome::off(at).await,
                                None => std::future::pending().await,
                            }
                        };
                        tokio::select! {
                            _ = ended => drop(session.close().await),
                            () = closed => slot.end("the desktop stopped it"),
                            () = off => {
                                slot.end("the screen is gone");
                                drop(session.close().await);
                            }
                        }
                    }
                    Ok((_, None, ..)) => drop(tx.send(Err("nothing was picked".into()))),
                    Err(e) => drop(tx.send(Err(e.to_string()))),
                }
            });
        })
        .map_err(say("portal"))?;
    let (node, remote) = rx.recv().map_err(say("portal"))??;
    Ok(Picked { node, remote, session: Session(Some(end)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_never_takes_all_sound() {
        assert!(matches!(whose("s:70", None), Some(From::All)));
        assert!(matches!(whose("x:5:12", Some(12)), Some(From::Program(12))));
        assert!(whose("x:5:0", None).is_none());
    }
}
