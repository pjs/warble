// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Plays videos of a few sites in Warble's window, with the web engine that comes with the system.
//!
//! Nothing here runs before someone presses play. From a link, only the number of the video and where to start are taken,
//! and the address of the player is made here. The player can't leave its site, open windows, download, or ask for the
//! camera, the microphone or the location. It can't reach the home network, and it forgets everything when it closes.

use std::path::Path;

use raw_window_handle::RawWindowHandle;
use url::Url;

#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod system;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "none.rs"]
mod system;
#[cfg(windows)]
#[path = "win.rs"]
mod system;

/// The site wants to know which app its player is in. This is Warble's id, written as an address.
#[cfg(any(windows, target_os = "macos"))]
const APP: &str = "https://io.github.pjs.warble/";

/// A video on YouTube.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Video {
    id: String,
    /// In seconds.
    start: u32,
}

impl Video {
    /// The video that a link leads to, if it is on a site that Warble has a player for.
    pub fn read(link: &str) -> Option<Self> {
        let u = Url::parse(link).ok().filter(|u| matches!(u.scheme(), "https" | "http"))?;
        let get = |n: &str| u.query_pairs().find(|(k, _)| k == n).map(|(_, v)| v.into_owned());
        let mut path = u.path_segments()?;
        let id = match site(&u)? {
            "youtu.be" => path.next()?.to_owned(),
            _ => match path.next()? {
                "watch" => get("v")?,
                "shorts" | "live" | "embed" => path.next()?.to_owned(),
                _ => return None,
            },
        };
        let fits = id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        let start = get("t").or_else(|| get("start")).and_then(|t| seconds(&t)).unwrap_or(0);
        fits.then_some(Self { id, start })
    }

    fn player(&self) -> String {
        let start = if self.start > 0 { format!("&start={}", self.start) } else { String::new() };
        format!("https://www.youtube-nocookie.com/embed/{}?autoplay=1&playsinline=1&rel=0{start}", self.id)
    }
}

/// YouTube's name for itself, without the parts that don't matter.
fn site(u: &Url) -> Option<&str> {
    let h = u.host_str()?;
    let h = ["www.", "m.", "music."].iter().find_map(|p| h.strip_prefix(p)).unwrap_or(h);
    matches!(h, "youtube.com" | "youtube-nocookie.com" | "youtu.be").then_some(h)
}

/// Reads times such as `90`, `90s` and `1h2m3s`.
fn seconds(t: &str) -> Option<u32> {
    let mut all = 0u32;
    let mut n = String::new();
    for c in t.chars() {
        let of = match c {
            '0'..='9' => {
                n.push(c);
                continue;
            }
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        all = all.checked_add(n.parse::<u32>().ok()?.checked_mul(of)?)?;
        n.clear();
    }
    if n.is_empty() { Some(all) } else { all.checked_add(n.parse().ok()?) }
}

/// Whether the player may go to this address by itself. Everything else opens in the browser, or not at all.
#[cfg(any(windows, target_os = "macos", test))]
fn is_player(address: &str) -> bool {
    Url::parse(address).is_ok_and(|u| {
        u.scheme() == "https" && u.host_str() == Some("www.youtube-nocookie.com") && u.path().starts_with("/embed/")
    })
}

/// Whether a click in the player may open this in the browser.
#[cfg(any(windows, target_os = "macos", test))]
fn may_open(address: &str) -> bool {
    Url::parse(address).is_ok_and(|u| u.scheme() == "https" && site(&u).is_some())
}

/// Whether an address is on the internet, and not in the home network or on this device.
#[cfg(any(windows, test))]
fn is_public(address: &str) -> bool {
    let Ok(u) = Url::parse(address) else { return false };
    match u.scheme() {
        "https" | "wss" => {}
        // These hold what the page made itself.
        "data" | "blob" | "about" => return true,
        _ => return false,
    }
    let Some(url::Host::Domain(d)) = u.host() else { return false };
    let d = d.trim_end_matches('.').to_ascii_lowercase();
    let last = d.rsplit('.').next().unwrap_or_default();
    d.contains('.') && !matches!(last, "local" | "localhost" | "lan" | "home" | "internal" | "localdomain" | "arpa")
}

/// What a player tells.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum News {
    /// There is something to see.
    Ready,
    /// It wants to fill the screen, or doesn't any more.
    Full(bool),
    /// The keyboard goes to the player, or comes back.
    Focus(bool),
    /// This letter or digit was pressed there together with Ctrl, and with Shift if it says so.
    Shortcut(char, bool),
    /// Someone clicked something that belongs in the browser.
    Open(String),
    /// It couldn't start, or it broke.
    Gone,
}

/// A box: left, top, width and height.
pub type Area = [f32; 4];

/// Where a player goes in its window: in pixels on Windows, and in points on a Mac.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub rect: Area,
    /// The part of it that can be seen.
    pub seen: Area,
    /// What lies over it, such as a menu. The player is cut out there.
    pub under: Vec<Area>,
    /// How round the corners at the top are.
    pub round: f32,
}

/// Whether this system has an engine that can be used.
pub fn works() -> bool {
    system::works()
}

/// A video that is playing. It ends when this is dropped.
pub struct Player(system::Player);

impl Player {
    /// Opens a player in a window. It stays hidden until it has been placed and has something to show. Has to be called
    /// on the main thread, and `tell` is called there too. The engine keeps what it needs while it runs in `dir`.
    pub fn open(on: RawWindowHandle, video: &Video, dir: &Path, tell: impl Fn(News) + 'static) -> Result<Self, String> {
        system::Player::open(on, video, dir, Box::new(tell)).map(Self)
    }

    /// Without a place, it is hidden and plays on.
    pub fn place(&self, at: Option<&Place>) {
        self.0.place(at);
    }

    /// Gives the keyboard back to the window.
    pub fn let_go(&self) {
        self.0.let_go();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_links() {
        let id = "dQw4w9WgXcQ";
        let v = |start| Some(Video { id: id.into(), start });
        assert_eq!(Video::read(&format!("https://www.youtube.com/watch?v={id}")), v(0));
        assert_eq!(Video::read(&format!("https://youtube.com/watch?list=abc&v={id}&t=1m30s")), v(90));
        assert_eq!(Video::read(&format!("https://youtu.be/{id}?si=xyz&t=42")), v(42));
        assert_eq!(Video::read(&format!("https://m.youtube.com/shorts/{id}")), v(0));
        assert_eq!(Video::read(&format!("https://music.youtube.com/watch?v={id}&t=2h")), v(7200));
        for l in [
            "https://www.youtube.com/",
            "https://www.youtube.com/@someone",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/watch?v=dQw4w9WgXc%22",
            "https://youtube.com.example.com/watch?v=dQw4w9WgXcQ",
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "javascript:alert(1)",
        ] {
            assert_eq!(Video::read(l), None, "{l}");
        }
    }

    #[test]
    fn makes_the_address_itself() {
        let v = Video::read("https://youtu.be/dQw4w9WgXcQ?t=5&autoplay=0&x=<script>").unwrap();
        let p = v.player();
        assert_eq!(p, "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?autoplay=1&playsinline=1&rel=0&start=5");
        assert!(is_player(&p));
        assert!(!is_player("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!is_player("https://www.youtube-nocookie.com.example.com/embed/dQw4w9WgXcQ"));
        assert!(may_open("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!may_open("https://example.com/"));
        assert!(!may_open("file:///etc/passwd"));
    }

    #[test]
    fn reads_times() {
        assert_eq!(seconds("90"), Some(90));
        assert_eq!(seconds("1h2m3s"), Some(3723));
        assert_eq!(seconds("5m"), Some(300));
        assert_eq!(seconds(""), Some(0));
        assert_eq!(seconds("m"), None);
        assert_eq!(seconds("99999999999"), None);
        assert_eq!(seconds("9999999h"), None);
    }

    #[test]
    fn stays_out_of_the_home_network() {
        for a in
            ["https://i.ytimg.com/vi/x/hq720.jpg", "wss://a.example.com/", "blob:https://www.youtube.com/1", "data:,"]
        {
            assert!(is_public(a), "{a}");
        }
        for a in [
            "http://example.com/",
            "https://192.168.1.1/",
            "https://[fe80::1]/",
            "https://router/",
            "https://router.local/",
            "https://localhost:8080/",
            "https://2130706433/",
            "file:///C:/",
            "ftp://example.com/",
        ] {
            assert!(!is_public(a), "{a}");
        }
    }
}
