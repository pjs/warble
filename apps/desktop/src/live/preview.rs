// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Looks up what a link leads to, for the card below a message. Only the sender's app does this.
//!
//! It fetches public web addresses and nothing else, so that nobody can trick it into talking to the router or another
//! computer at home. The address is checked where the connection is made, not only by its name, and again after every
//! redirect.

use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use reqwest::Url;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, USER_AGENT};
use warble_media::{Opener, STILL};
use warble_sync::log::Preview;

/// How much of a page is read. The part that matters comes first.
const PAGE: u64 = 1 << 20;
const PICTURE: u64 = 8 << 20;
/// How long all of it may take.
const TIME: Duration = Duration::from_secs(12);
const REDIRECTS: usize = 5;
/// How large the picture of a card is at most.
const SIDE: u32 = 640;

/// Whether an address belongs to the public internet.
fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_broadcast()
                || a.is_documentation()
                || a.is_multicast()
                || x == 0
                || x >= 240
                // Behind a provider's own router.
                || (x == 100 && (64..128).contains(&y))
                || (x == 198 && (y == 18 || y == 19))
                || (x == 192 && y == 0 && z == 0)
                || (x == 192 && y == 88 && z == 99))
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            // Only this part of the internet is in use. Tunnels to IPv4 addresses lie in it too, and could lead home.
            s[0] & 0xe000 == 0x2000
                && s[0] != 0x2002
                && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}

/// Finds addresses, and only public ones.
struct Finder;

impl reqwest::dns::Resolve for Finder {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let name = name.as_str().to_owned();
            let all =
                tokio::task::spawn_blocking(move || (name.as_str(), 0).to_socket_addrs().map(Vec::from_iter)).await??;
            // One that is at home in any way is left alone altogether.
            if all.is_empty() || !all.iter().all(|a| is_public(a.ip())) {
                return Err("this isn't a public address".into());
            }
            Ok(Box::new(all.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

struct Web {
    client: Client,
    until: Instant,
    /// Which addresses are fine. Tests have their own.
    fine: fn(SocketAddr) -> bool,
}

impl Web {
    fn new() -> Option<Self> {
        let client = Client::builder()
            .dns_resolver(std::sync::Arc::new(Finder))
            .redirect(reqwest::redirect::Policy::none())
            // A proxy would look up the address by itself.
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(5))
            .timeout(TIME)
            .build()
            .map_err(|e| log::warn!("no link previews: {e}"))
            .ok()?;
        Some(Self { client, until: Instant::now() + TIME, fine: |a| is_public(a.ip()) })
    }

    /// Whether a link may be fetched at all.
    fn allowed(&self, u: &Url) -> bool {
        if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some() {
            return false;
        }
        match u.host() {
            Some(url::Host::Ipv4(a)) => (self.fine)(SocketAddr::new(a.into(), 0)),
            Some(url::Host::Ipv6(a)) => (self.fine)(SocketAddr::new(a.into(), 0)),
            Some(url::Host::Domain(d)) => d.contains('.') || cfg!(test),
            None => false,
        }
    }

    /// Gets something, and says where it was in the end.
    fn get(&self, from: &Url, accept: &str) -> Option<(Url, Response)> {
        let mut at = from.clone();
        for _ in 0..=REDIRECTS {
            let left = self.until.checked_duration_since(Instant::now())?;
            if !self.allowed(&at) {
                return None;
            }
            let r = self
                .client
                .get(at.clone())
                .header(USER_AGENT, "Mozilla/5.0 (compatible; Warble; link preview)")
                .header(ACCEPT, accept)
                .timeout(left)
                .send()
                .map_err(|e| log::debug!("a link has no preview: {}", e.without_url()))
                .ok()?;
            if !r.remote_addr().is_some_and(self.fine) {
                return None;
            }
            if r.status().is_redirection() {
                at = at.join(r.headers().get(LOCATION)?.to_str().ok()?).ok()?;
                continue;
            }
            return r.status().is_success().then_some((at, r));
        }
        None
    }
}

fn kind(r: &Response) -> String {
    let k = r.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    k.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// Reads no more than there is room for.
fn body(r: Response, most: u64) -> Vec<u8> {
    let mut b = vec![];
    if let Err(e) = r.take(most).read_to_end(&mut b) {
        log::debug!("a page ended early: {e}");
    }
    b
}

/// Everything there is to know about a link, or nothing when the page says nothing.
pub fn fetch(link: &str, opener: &Opener) -> Option<Preview> {
    look(&Web::new()?, link, &|b| opener.still(&b, SIDE, STILL).ok())
}

fn look(web: &Web, link: &str, shrink: &dyn Fn(Vec<u8>) -> Option<Vec<u8>>) -> Option<Preview> {
    let url = Url::parse(link).ok()?;
    let (at, r) = web.get(&url, "text/html,application/xhtml+xml,image/*;q=0.8")?;
    let mut p = Preview { url: link.to_owned(), ..Preview::default() };
    let kind = kind(&r);
    if kind.starts_with("image/") {
        p.still = shrink(body(r, PICTURE))?;
        p.title = at.path_segments().and_then(|mut s| s.next_back()).unwrap_or_default().chars().take(120).collect();
        return Some(p);
    }
    if kind != "text/html" && kind != "application/xhtml+xml" {
        return None;
    }
    let page = String::from_utf8_lossy(&body(r, PAGE)).into_owned();
    let f = facts(&page);
    p.title = tidy(&f.title, 200);
    p.text = tidy(&f.text, 400);
    p.site = tidy(&f.site, 60);
    p.ms = f.ms;
    if !f.picture.is_empty()
        && let Ok(u) = at.join(&f.picture)
        && let Some((_, r)) = web.get(&u, "image/*")
        && self::kind(&r).starts_with("image/")
    {
        p.still = shrink(body(r, PICTURE)).unwrap_or_default();
    }
    (!p.title.is_empty() || !p.still.is_empty()).then_some(p)
}

#[derive(Debug, Default, PartialEq)]
struct Facts {
    title: String,
    text: String,
    site: String,
    picture: String,
    ms: u32,
}

/// Reads the title and the `meta` tags of a page. It needs no more than that, so it doesn't build the whole page.
fn facts(page: &str) -> Facts {
    let mut f = Facts::default();
    let mut plain = (String::new(), String::new());
    let mut rest = page;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let name: String =
            rest.chars().take_while(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        match &*name {
            "" if rest.starts_with("!--") => rest = rest.find("-->").map_or("", |e| &rest[e + 3..]),
            "script" | "style" | "svg" | "noscript" => {
                // What is inside isn't markup.
                let end = format!("</{name}");
                let found = rest.as_bytes().windows(end.len()).position(|w| w.eq_ignore_ascii_case(end.as_bytes()));
                rest = found.map_or("", |e| &rest[e + 1..]);
            }
            "title" if plain.0.is_empty() => {
                let Some(b) = rest.find('>') else { break };
                let e = rest[b..].find('<').map_or(rest.len(), |e| b + e);
                plain.0 = rest[b + 1..e.max(b + 1)].to_owned();
                rest = &rest[e..];
            }
            "meta" => {
                let (a, after) = attributes(&rest[4..]);
                rest = after;
                let get = |n: &str| a.iter().find(|x| x.0 == n).map(|x| x.1.as_str());
                let Some(v) = get("content").filter(|v| !v.trim().is_empty()) else { continue };
                let Some(k) = get("property").or_else(|| get("name")).or_else(|| get("itemprop")) else { continue };
                let to = match &*k.to_ascii_lowercase() {
                    "og:title" => &mut f.title,
                    "og:description" => &mut f.text,
                    "og:site_name" => &mut f.site,
                    "og:image" | "og:image:url" | "og:image:secure_url" | "twitter:image" => &mut f.picture,
                    "description" | "twitter:description" => &mut plain.1,
                    "duration" => {
                        f.ms = duration(v);
                        continue;
                    }
                    "og:video:duration" | "video:duration" => {
                        f.ms = v.trim().parse::<u32>().unwrap_or(0).saturating_mul(1000);
                        continue;
                    }
                    _ => continue,
                };
                if to.is_empty() {
                    v.clone_into(to);
                }
            }
            _ => {}
        }
    }
    if f.title.is_empty() {
        f.title = plain.0;
    }
    if f.text.is_empty() {
        f.text = plain.1;
    }
    f.picture = decode(&f.picture);
    f
}

/// The attributes of a tag, and what comes after it.
fn attributes(s: &str) -> (Vec<(String, String)>, &str) {
    let mut out = vec![];
    let mut s = s;
    loop {
        s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if s.is_empty() || s.starts_with('>') || out.len() > 32 {
            return (out, s);
        }
        let n = s.find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '/')).unwrap_or(s.len());
        let name = s[..n].to_ascii_lowercase();
        s = s[n..].trim_start();
        let mut value = String::new();
        if let Some(v) = s.strip_prefix('=') {
            let v = v.trim_start();
            let quote = v.chars().next().filter(|c| matches!(c, '"' | '\''));
            let (from, end) = match quote {
                Some(q) => (1, v[1..].find(q).map_or(v.len(), |e| e + 1)),
                None => (0, v.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(v.len())),
            };
            v[from..end].clone_into(&mut value);
            s = v[end..].trim_start_matches(|c| Some(c) == quote);
        } else if n == 0 {
            // Something odd, such as a lone quote.
            s = s.char_indices().nth(1).map_or("", |(i, _)| &s[i..]);
        }
        out.push((name, value));
    }
}

/// Turns `&amp;` and the like into what they stand for.
fn decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.char_indices().take(10).find(|c| c.1 == ';').map(|c| c.0);
        let c = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            "hellip" => Some('…'),
            "middot" => Some('·'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            n => {
                let n = n.strip_prefix('#')?;
                let hex = n.strip_prefix(['x', 'X']);
                char::from_u32(hex.map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())?)
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// One line without anything that doesn't show.
fn tidy(s: &str, most: usize) -> String {
    let s = decode(s);
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= most { clean } else { clean.chars().take(most - 1).collect::<String>() + "…" }
}

/// A time such as `PT1H3M12S`, in milliseconds.
fn duration(s: &str) -> u32 {
    let Some(s) = s.trim().strip_prefix("PT") else { return 0 };
    let (mut n, mut sum) = (0u32, 0u32);
    for c in s.chars() {
        if let Some(d) = c.to_digit(10) {
            n = n.saturating_mul(10).saturating_add(d);
            continue;
        }
        let each = match c {
            'H' => 3600,
            'M' => 60,
            'S' => 1,
            _ => return 0,
        };
        sum = sum.saturating_add(n.saturating_mul(each));
        n = 0;
    }
    sum.saturating_mul(1000)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn only_public_addresses() {
        for a in [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "172.20.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
            "2002:c0a8:0101::1",
            "224.0.0.1",
            "2001:db8::1",
            "255.255.255.255",
        ] {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
        for a in ["1.1.1.1", "140.82.121.4", "2606:4700::1111", "2a00:1450:4001:80b::200e"] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
        let w = Web::new().unwrap();
        for u in [
            "http://127.0.0.1/",
            "http://[::1]/",
            "file:///etc/passwd",
            "http://a:b@example.org/",
            "http://2130706433/",
        ] {
            assert!(!w.allowed(&Url::parse(u).unwrap()), "{u}");
        }
        assert!(w.allowed(&Url::parse("https://example.org/a").unwrap()));
    }

    #[test]
    fn reads_pages() {
        let f = facts(
            r#"<!doctype html><!-- <title>no</title> --><head><script>var a = "<title>no</title>"</script>
            <title>Plain &amp; simple</title><META content='Night &quot;Owls&quot;' property="og:title">
            <meta name=description content="It&#39;s &#x201c;good&#x201d;"><meta property=og:image content="/a.png?x=1&amp;y=2"/>
            <meta itemprop="duration" content="PT1M5S"><meta property="og:image" content="/second.png">"#,
        );
        assert_eq!(tidy(&f.title, 99), "Night \"Owls\"");
        assert_eq!(tidy(&f.text, 99), "It's “good”");
        assert_eq!((&*f.picture, f.ms), ("/a.png?x=1&y=2", 65_000));
        assert_eq!(tidy(&facts("<title>A\n  b</title>").title, 99), "A b");
        assert_eq!(tidy("abcdef", 4), "abc…");
        // Broken pages must not get stuck.
        for s in [
            "<meta",
            "<meta \"",
            "<meta content=\"",
            "<title",
            "<title>",
            "<!--",
            "<script>",
            "<meta a='",
            "&",
            "&;",
            "<meta =>",
        ] {
            let _ = tidy(&facts(s).title, 9);
            let _ = decode(s);
        }
    }

    /// Answers a few requests on this computer.
    fn serve(answers: Vec<String>) -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for a in answers {
                let (mut s, _) = l.accept().unwrap();
                let mut b = [0; 4096];
                let _ = s.read(&mut b);
                let _ = s.write_all(a.as_bytes());
            }
        });
        at
    }

    fn answer(head: &str, body: &str) -> String {
        format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn follows_and_checks() {
        let page = r#"<title>T</title><meta property="og:image" content="/p.png">"#;
        let all = vec![
            answer("302 Found\r\nLocation: /next", ""),
            answer("200 OK\r\nContent-Type: text/html; charset=utf-8", page),
            answer("200 OK\r\nContent-Type: image/png", "pixels"),
        ];
        let at = serve(all.clone());
        let link = format!("http://{at}/a");
        // This computer isn't public, so the real rules say no.
        assert!(look(&Web::new().unwrap(), &link, &Some).is_none());
        let web = Web { fine: |_| true, ..Web::new().unwrap() };
        let p = look(&web, &link, &Some).unwrap();
        assert_eq!((&*p.title, &*p.still, &*p.url), ("T", &b"pixels"[..], &*link));
    }
}
