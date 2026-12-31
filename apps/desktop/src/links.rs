// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Warble's own links. They are ordinary web links, so every chat app makes them clickable. The part after the # stays
//! in the browser and never reaches a server.

pub const SITE: &str = "pjs.github.io/warble";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Room,
    Dm,
}

/// What the file of a notice about updates is called at the end. Only Warble's maintainer can sign one, and anyone may pass
/// it on.
pub const NOTICE: &str = ".warble-notice";

/// The site that a link leads to, by the name that is in the link itself.
pub fn site(link: &str) -> String {
    if warble_embed::Video::read(link).is_some() {
        return "YouTube".into();
    }
    let host = url::Url::parse(link).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
    host.strip_prefix("www.").map_or(host.clone(), str::to_owned)
}

/// What comes after the start that all of Warble's links have.
fn own(text: &str) -> Option<&str> {
    let site = text.strip_prefix("https://").and_then(|t| t.strip_prefix(SITE)?.strip_prefix("/#"));
    site.or_else(|| text.strip_prefix("warble://")).or_else(|| text.strip_prefix("warble-dev://"))
}

/// Whether the system hands this to Warble, also if nothing is behind it.
pub fn is_own(text: &str) -> bool {
    own(text.trim()).is_some()
}

/// Which kind of link this is, if it is one of Warble's.
pub fn kind(text: &str) -> Option<Kind> {
    let rest = own(text.trim())?;
    // Those of Warble Dev say so.
    let (kind, secret) = rest.strip_prefix("dev/").unwrap_or(rest).split_once('/')?;
    let fits =
        secret.len() >= 8 && secret.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    match kind {
        "room" if fits => Some(Kind::Room),
        "dm" if fits => Some(Kind::Dm),
        _ => None,
    }
}

/// The invite or link to a person in what someone typed or pasted, which may have more around it, and which kind it is.
pub fn find(text: &str) -> Option<(Kind, String)> {
    let link = warble_core::links::find(text).or_else(|| kind(text).map(|_| text.trim().to_owned()))?;
    Some((kind(&link)?, link))
}

/// Whether this may be the start of a link that someone is still typing.
pub fn begins(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    let t = t.strip_prefix("https://").or(t.strip_prefix("http://")).unwrap_or(&t);
    [SITE, "https://", "http://", "warble://", "warble-dev://"].iter().any(|l| l.starts_with(t) || t.starts_with(l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_its_own_links() {
        assert_eq!(kind(" https://pjs.github.io/warble/#room/q7Zk2vXn9TfR "), Some(Kind::Room));
        assert_eq!(kind("warble://dm/q7Zk2vXn9TfR"), Some(Kind::Dm));
        assert_eq!(kind("https://pjs.github.io/warble/#dev/room/q7Zk2vXn9TfR"), Some(Kind::Room));
        assert_eq!(kind("https://pjs.github.io/warble/#room/short"), None);
        assert_eq!(kind("https://example.com/#room/q7Zk2vXn9TfR"), None);
        assert_eq!(kind("https://pjs.github.io/warble/#room/q7Zk2v<b>9TfR"), None);
    }

    #[test]
    fn knows_the_start_of_a_link() {
        for t in
            ["h", "https:", " https://pjs", "pjs.github.io/warble/#ro", "HTTPS://PJS.GITHUB.IO/", "warble://room/q7"]
        {
            assert!(begins(t), "{t}");
        }
        for t in ["Night Owls", "https://example.com", "room", "www"] {
            assert!(!begins(t), "{t}");
        }
    }

    #[test]
    fn names_the_real_site() {
        assert_eq!(site("https://youtu.be/dQw4w9WgXcQ"), "YouTube");
        assert_eq!(site("https://www.example.com/watch?v=dQw4w9WgXcQ"), "example.com");
        assert_eq!(site("https://youtube.com@example.com/"), "example.com");
        // Letters from another alphabet that look the same are written out.
        assert_eq!(site("https://ехample.com/"), "xn--ample-ywe6i.com");
    }
}
