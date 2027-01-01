// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! GNOME says nothing when a shared screen is switched off in its settings. The stream stays open then and brings no more
//! pictures. So this asks GNOME which screens are on, whenever they change.

use std::collections::HashMap;

use ashpd::zbus::{Connection, OwnedVariant, Proxy, Result};
use futures_util::StreamExt as _;

const NAME: &str = "org.gnome.Mutter.DisplayConfig";
const PATH: &str = "/org/gnome/Mutter/DisplayConfig";

/// Connector, vendor, product and serial number.
type Screen = (String, String, String, String);
type More = HashMap<String, OwnedVariant>;
type Mode = (String, i32, i32, f64, f64, Vec<f64>, More);
/// A part of the desktop, and the screens that show it: where it is, its scale, how it is turned, and whether it is the main
/// one.
type Area = (i32, i32, f64, u32, bool, Vec<Screen>, More);
type State = (u32, Vec<(Screen, Vec<Mode>, More)>, Vec<Area>, More);

/// Waits until the screen that is at this place now is switched off. On other desktops it waits forever, and they end the
/// stream themselves.
pub async fn off(at: (i32, i32)) {
    let wait = async { until_off(&Connection::session().await?, at).await };
    if let Err(e) = wait.await {
        tracing::debug!("nobody tells which screens are on: {e}");
        std::future::pending::<()>().await;
    }
}

async fn until_off(c: &Connection, at: (i32, i32)) -> Result<()> {
    let p = Proxy::new(c, NAME, PATH, NAME).await?;
    let mut changes = p.receive_signal("MonitorsChanged").await?;
    let areas = async || p.call::<_, _, State>("GetCurrentState", &()).await.map(|s| s.2);
    let shared = areas().await?.into_iter().find(|a| (a.0, a.1) == at).map(|a| a.5).unwrap_or_default();
    if shared.is_empty() {
        return Err(ashpd::zbus::Error::Failure("there is no screen at this place".into()));
    }
    while changes.next().await.is_some() {
        // The screens that stay on can move, so the place alone says nothing.
        if !areas().await?.iter().flat_map(|a| &a.5).any(|s| shared.contains(s)) {
            return Ok(());
        }
    }
    Err(ashpd::zbus::Error::Failure("the desktop is gone".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ashpd::zbus::message::Type;
    use ashpd::zbus::{MessageStream, connection::Builder};
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::time::timeout;

    struct Stop(Child);

    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn screen(n: &str) -> Screen {
        (n.into(), "maker".into(), "screen".into(), "1".into())
    }

    fn state(on: &[(i32, &str)]) -> State {
        let area = |&(x, n): &(i32, &str)| (x, 0, 1.0, 0, x == 0, vec![screen(n)], More::new());
        let all = ["DP-1", "DP-2"].map(|n| (screen(n), vec![], More::new()));
        (1, all.into(), on.iter().map(area).collect(), More::new())
    }

    /// Asks the GNOME that runs here: `GNOME_AT=1920 cargo test -- --ignored gnome`, and then switch that screen off.
    #[test]
    #[ignore = "needs GNOME, and someone to switch a screen off"]
    fn a_real_screen_is_switched_off() {
        let x = std::env::var("GNOME_AT").unwrap().parse().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async { timeout(Duration::from_secs(20), off((x, 0))).await.unwrap() });
    }

    #[test]
    fn a_screen_that_is_switched_off_is_noticed() {
        let bus = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut bus) = bus else { return eprintln!("skipped: there is no dbus-daemon here") };
        let mut at = String::new();
        BufReader::new(bus.stdout.take().unwrap()).read_line(&mut at).unwrap();
        let (_bus, at) = (Stop(bus), at.trim());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let desktop = Builder::address(at).name(NAME).build().await.unwrap();
            let me = Builder::address(at).build().await.unwrap();
            let on = Arc::new(Mutex::new(vec![(0, "DP-1"), (1920, "DP-2")]));
            let (calls, now) = (desktop.clone(), on.clone());
            tokio::spawn(async move {
                let mut all = MessageStream::from(&calls);
                while let Some(Ok(m)) = all.next().await {
                    if m.message_type() == Type::MethodCall {
                        let s = state(&now.lock().unwrap());
                        calls.reply(&m.header(), &s).await.unwrap();
                    }
                }
            });
            let mut wait = std::pin::pin!(until_off(&me, (1920, 0)));
            let change = async |to: &[(i32, &'static str)]| {
                *on.lock().unwrap() = to.to_vec();
                desktop.emit_signal(None::<&str>, PATH, NAME, "MonitorsChanged", &()).await.unwrap();
            };
            let short = Duration::from_millis(300);
            assert!(timeout(short, &mut wait).await.is_err(), "nothing happened yet");
            change(&[(0, "DP-2"), (1280, "DP-1")]).await;
            assert!(timeout(short, &mut wait).await.is_err(), "it only changed places");
            change(&[(0, "DP-1")]).await;
            timeout(Duration::from_secs(5), &mut wait).await.expect("it's off").unwrap();
        });
    }
}
