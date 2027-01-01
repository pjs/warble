// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Pc;
use warble_core::Cmd;
use warble_core::media::{Frame, Kind, Sink};
use warble_crypto::Hash;
use warble_net::MemberRelay;
use warble_net::pretend::{only_dht, set_public, set_slow};

const ALL: usize = 5;

/// When something was heard from each one, and how long after they said it.
struct Ear {
    begun: Instant,
    heard: Mutex<[Vec<(Instant, Duration)>; ALL]>,
}

impl Ear {
    /// What is wrong with what came from someone since then, when no silence may be longer than `gap`.
    fn check(&self, from: usize, then: Instant, gap: Duration) -> (String, bool) {
        let heard = self.heard.lock().unwrap();
        let all: Vec<_> = heard[from].iter().filter(|(at, _)| *at > then).collect();
        let times: Vec<Instant> = [then].into_iter().chain(all.iter().map(|a| a.0)).chain([Instant::now()]).collect();
        let silent = times.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        let late = all.iter().map(|a| a.1).max().unwrap_or_default();
        let want = then.elapsed().as_millis() as usize / 40;
        let what = format!("{} of {want} from {from}, silent for {silent:.0?}, {late:.0?} late", all.len());
        (what, all.len() >= want * 9 / 10 && silent <= gap && late < Duration::from_millis(400))
    }

    /// How long it took after that until someone was heard.
    fn first(&self, from: usize, then: Instant) -> Option<Duration> {
        self.heard.lock().unwrap()[from].iter().find(|(at, _)| *at > then).map(|(at, _)| *at - then)
    }

    /// How often something came twice.
    fn twice(&self, from: usize) -> usize {
        let heard = self.heard.lock().unwrap();
        // When it was said, to the hundredth of a second, as that is how it was sent.
        let said = |(at, late): &(Instant, Duration)| ((*at - self.begun - *late).as_millis() + 1) / 10;
        let all: std::collections::HashSet<u128> = heard[from].iter().map(said).collect();
        heard[from].len() - all.len()
    }
}

impl Sink for Ear {
    fn sound(&self, _: &Hash, _: Kind, _: u8, _: u32, data: &[u8]) {
        if let (Some(at), Some(from)) = (data.get(1..9), data.get(9)) {
            let said = self.begun + Duration::from_millis(u64::from_le_bytes(at.try_into().unwrap()));
            self.heard.lock().unwrap()[usize::from(*from)].push((Instant::now(), said.elapsed()));
        }
    }

    fn video(&self, _: &Hash, _: Frame) {}

    fn call(&self, _: &[Hash]) {}
}

/// Talks for a while, with packets as big as those of a real voice.
fn talk(who: &[Pc], begun: Instant, long: Duration) {
    let start = Instant::now();
    for unit in 0u32.. {
        std::thread::sleep((start + Duration::from_millis(10) * unit).saturating_duration_since(Instant::now()));
        if start.elapsed() > long {
            return;
        }
        let now = begun.elapsed().as_millis() as u64;
        for (i, p) in who.iter().enumerate() {
            for (level, on) in p.core.media().wanted(Kind::Voice).into_iter().enumerate() {
                let (units, size) = [(1, 160), (1, 200), (4, 195)][level];
                if on && unit.is_multiple_of(units) {
                    let mut data = vec![0; size];
                    data[1..9].copy_from_slice(&now.to_le_bytes());
                    data[9] = i as u8;
                    p.core.media().send_sound(Kind::Voice, level as u8, (now / 10) as u32, &data);
                }
            }
        }
    }
}

/// Five people come into voice at once, and there is nothing between them but a public relay, which takes only half a
/// megabit each second from everyone. All of them talk and hear each other. Then one goes and comes back, and the others
/// don't notice that the keys change. Whoever comes back hears them once all of them have the new keys, which takes about
/// five seconds here, and more on a busy computer. This is alone in its file because nobody in the same program has another
/// way after this.
#[test]
fn a_call_through_a_slow_relay() {
    common::log();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(only_dht());
    set_slow(65_000);
    let relay = rt.block_on(MemberRelay::start(0)).unwrap();
    set_public(relay.specs([[127, 0, 0, 1].into()]).remove(0));
    let mut all = ["Alice", "Bob", "Carol", "Dave", "Erin"].map(Pc::person_outside);
    let room = all[0].make_room("Lounge");
    let link = all[0].invite(room, false);
    for p in &mut all[1..] {
        p.send(Cmd::Join { link: link.clone(), name: None });
        p.within(60, "they are in the room", |p| p.rooms.get(&room).is_some_and(|r| r.ready));
    }
    let quiet = |secs: u64| {
        let was = relay.carried();
        std::thread::sleep(Duration::from_secs(secs));
        (relay.carried() - was) * 8 / 1000 / secs
    };
    while quiet(3) > 100 {}
    let begun = Instant::now();
    let ears = all.each_ref().map(|p| {
        let e = Arc::new(Ear { begun, heard: Mutex::default() });
        p.core.media().listen(Some(e.clone()));
        e
    });
    let mut bad = false;
    let mut check = |about: &str, who: usize, then: Instant, gap: u64| {
        for (i, e) in ears[..who].iter().enumerate() {
            for from in (0..who).filter(|j| *j != i) {
                let (what, ok) = e.check(from, then, Duration::from_millis(gap));
                println!("{about}: {i} heard {what}{}", if ok { "" } else { " !" });
                bad |= !ok;
            }
        }
    };
    let there = |p: &Pc| p.rooms[&room].voice.iter().flat_map(|(_, t)| t).count();
    // How long it takes until everyone hears someone who comes, and until they hear everyone.
    let slowest = |about: &str, who: &[usize], then: Instant| {
        let pairs = |i: usize| who.iter().flat_map(move |j| [(i, *j), (*j, i)]).filter(|(a, b)| a != b);
        let all = (0..ALL).flat_map(pairs).map(|(i, j)| (ears[i].first(j, then), i, j));
        let last = all.map(|(t, i, j)| (t.unwrap_or(Duration::MAX), i, j)).max().unwrap();
        println!("{about}: after {:.1?} everyone hears everyone. The last was {} from {}", last.0, last.1, last.2);
        last.0
    };
    let then = Instant::now();
    all.iter().for_each(|p| p.send(Cmd::Voice { room, side: String::new() }));
    talk(&all, begun, Duration::from_secs(25));
    let together = slowest("all at once", &[0, 1, 2, 3, 4], then);
    for p in &mut all {
        p.within(60, "they are in voice", |p| there(p) == ALL);
    }
    check("all at once", ALL, Instant::now().checked_sub(Duration::from_secs(5)).unwrap(), 400);

    let then = Instant::now();
    all[ALL - 1].send(Cmd::LeaveVoice);
    talk(&all[..ALL - 1], begun, Duration::from_secs(5));
    check("one goes", ALL - 1, then, 500);
    let then = Instant::now();
    all[ALL - 1].send(Cmd::Voice { room, side: String::new() });
    talk(&all, begun, Duration::from_secs(20));
    check("one comes", ALL - 1, then, 500);
    let alone = slowest("one comes", &[ALL - 1], then);
    let twice: usize = ears.iter().flat_map(|e| (0..ALL).map(|j| e.twice(j))).sum();
    println!("{twice} came twice");
    check("and is there", ALL, Instant::now().checked_sub(Duration::from_secs(5)).unwrap(), 400);
    assert!(!bad);
    assert!(alone < Duration::from_millis(1500) && together < Duration::from_millis(2500), "{alone:?} {together:?}");
    assert_eq!(twice, 0);
    // Once nobody says anything, next to nothing is on the line. The copies of everyone's lists that the others keep go out
    // one after the other a minute after something changed, and that may fall into this very moment.
    std::thread::sleep(Duration::from_secs(1));
    let kbps = (0..8).map(|_| quiet(5)).find(|k| *k < 200).unwrap_or_else(|| quiet(5));
    println!("{kbps} kbit/s while it is quiet");
    assert!(kbps < 200, "{kbps} kbit/s");
}
