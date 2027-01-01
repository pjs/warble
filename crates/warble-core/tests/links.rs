// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! What other apps make of an invite on its way from one friend to another.

use data_encoding::HEXUPPER;
use warble_core::links::{DmLink, RoomLink, find};
use warble_crypto::Hash;
use warble_net::Here;

/// Everything except letters and digits as %XX, the way one link is put into another.
fn in_percent(t: &str) -> String {
    t.bytes()
        .map(
            |b| {
                if b.is_ascii_alphanumeric() {
                    char::from(b).to_string()
                } else {
                    format!("%{}", HEXUPPER.encode(&[b]))
                }
            },
        )
        .collect()
}

/// As Proofpoint's second version writes a link.
fn in_dashes(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            '/' => "_".into(),
            '.' => c.to_string(),
            c if c.is_ascii_alphanumeric() => c.to_string(),
            c => format!("-{}", HEXUPPER.encode(&[c as u8])),
        })
        .collect()
}

fn wrapped(t: &str, at: usize, between: &str) -> String {
    t.as_bytes().chunks(at).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(between)
}

/// A code with everything that can be in one: two dashes in a row, and a dash or a line at the end.
fn links() -> Vec<String> {
    let mut all = vec![];
    for end in [[0xff; 32], [0xfb; 32], [7; 32]] {
        let room = RoomLink {
            room: Hash([9; 48]),
            name: "Lounge".into(),
            by: "Bob".into(),
            secret: [0xfb, 0xef, 0xbe, 0xff].repeat(8).try_into().unwrap(),
            until: 1_800_000_000_000,
            answer: [4; 32],
            here: Here::default(),
            doors: vec![[3; 32], end],
            no_public: false,
        };
        // So that it ends at each place within four letters.
        for name in ["Lounge", "Lounge 1", "Lounge 12"] {
            all.push(RoomLink { name: name.into(), ..room.clone() }.write());
        }
        all.push(RoomLink { no_public: true, ..room }.write());
    }
    all.push(DmLink { who: Hash([0xfb; 48]), name: "Alice".into(), door: [0xff; 32], here: Here::default() }.write());
    all.into_iter().map(|l| l.replace("#dev/", "#")).collect()
}

#[test]
fn every_app_on_the_way() {
    let mut bad = std::collections::BTreeMap::<&str, usize>::new();
    let all = links();
    assert!(all.iter().any(|l| l.contains("--")) && all.iter().any(|l| l.ends_with('_')));
    for link in &all {
        let code = link.split_once('#').unwrap().1;
        let (start, secret) = link.split_at(link.find('#').unwrap() + 1);
        let kind = code.split_once('/').unwrap().0;
        let ways = [
            ("as it is", link.clone()),
            ("dot behind it", format!("{link}.")),
            ("marks of Discord, WhatsApp and Slack: *", format!("*{link}*")),
            ("marks: _", format!("_{link}_")),
            ("marks: __", format!("__{link}__")),
            ("marks: ~~", format!("~~{link}~~")),
            ("marks: `", format!("`{link}`")),
            ("Slack", format!("<{link}|our room>")),
            ("a dash behind it", format!("{link}- see you")),
            ("a long dash behind it", format!("{link}—see you")),
            ("a link in HTML", format!("<a href=\"{link}\">{link}</a>")),
            (
                "Outlook Safe Links",
                format!(
                    "https://nam01.safelinks.protection.outlook.com/?url={}&data=05%7C02%7C&sdata=abc%3D&reserved=0",
                    in_percent(link)
                ),
            ),
            ("small %xx", format!("https://l.facebook.com/l.php?u={}&h=AT0", in_percent(link).replace("%2F", "%2f"))),
            ("Steam", format!("https://steamcommunity.com/linkfilter/?u={}", in_percent(link))),
            ("one link in another, twice", format!("https://a.example/?u={}", in_percent(&in_percent(link)))),
            ("Proofpoint 2", format!("https://urldefense.proofpoint.com/v2/url?u={}&d=DwMF-g&c=x", in_dashes(link))),
            ("Proofpoint 3", format!("https://urldefense.com/v3/__{}__;Iw!!AbC!dEf$", link.replace('#', "*"))),
            ("Apple Mail, # as %23", link.replace('#', "%23")),
            ("-- as a long dash", link.replace("--", "—")),
            ("-- as a short dash", link.replace("--", "–")),
            ("- that doesn't break", link.replace('-', "\u{2011}")),
            ("minus", link.replace('-', "\u{2212}")),
            ("lines of 76, as in mails", wrapped(link, 76, "=\r\n")),
            ("lines of 72 in an answer", wrapped(link, 72, "\n> > ")),
            ("pasted into one line", wrapped(link, 72, " ")),
            ("a break behind the #", format!("{start}\n{secret}")),
            ("a break behind room/", link.replace(&format!("{kind}/"), &format!("{kind}/\n"))),
            ("a break in the word", link.replace(&format!("#{kind}"), &format!("#{}\n{}", &kind[..1], &kind[1..]))),
            ("a break before the /", link.replace(&format!("{kind}/"), &format!("{kind}\r\n/"))),
            ("a capital", link.replace(&format!("#{kind}"), &format!("#{}", kind.to_uppercase()))),
            ("a page in capitals", link.replace("https://pjs.github.io/warble", "HTTPS://PJS.GITHUB.IO/WARBLE")),
            ("joined with the next word by a tag", format!("{link}\u{200b}")),
            ("an emoji behind it", format!("{link}🎉")),
            ("a tracker behind it", format!("{link}?utm_source=chat&utm_medium=x")),
            ("right to left around it", format!("\u{2067}{link}\u{2069}")),
            ("WhatsApp, copied with time and name", format!("[10:23, 1/1/2027] Bob: {link}")),
            ("a mail program that puts it twice", format!("{link}<{link}>")),
        ];
        for (name, text) in ways {
            let found = find(&text);
            let same = |l: &String| {
                let (a, b) = (RoomLink::read(l), RoomLink::read(link));
                let (c, d) = (DmLink::read(l), DmLink::read(link));
                a == b && c == d
            };
            if !found.as_ref().is_some_and(same) {
                *bad.entry(name).or_default() += 1;
            }
        }
        // What is missing can't be made up, and has to be told.
        for text in [&link[..link.len() - 30], &format!("{}…", &link[..60]), &link.to_lowercase(), &link.to_uppercase()]
        {
            assert_eq!(find(text), None, "{text}");
        }
    }
    assert!(bad.is_empty(), "of {}: {bad:#?}", all.len());
}

/// Whatever is pasted, the window asks each time it draws.
#[test]
fn a_long_text_is_read_at_once() {
    for part in ["room/a b c d ", "room/", "r ", "%25", "r%6fom/–", "room/a–", "– "] {
        let text = part.repeat(100_000 / part.len());
        let t = std::time::Instant::now();
        assert_eq!(find(&text), None);
        println!("{part:?}: {:?}", t.elapsed());
    }
}
