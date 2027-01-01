// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How Warble does with very many rooms. `friends` is a few people who make them, `me` is who is in all of them. Both
//! take orders line by line and say how long things took.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::BufRead;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{Pc, config};
use warble_core::api::{Joining, Pick};
use warble_core::{Cmd, Event};
use warble_crypto::Hash;

fn orders() -> mpsc::Receiver<Vec<String>> {
    let (to, from) = mpsc::channel();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = to.send(l.split_whitespace().map(str::to_owned).collect());
        }
        let _ = to.send(vec!["stop".into()]);
    });
    from
}

fn cpu() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let v: Vec<&str> = s.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    (v[11].parse::<f64>().unwrap() + v[12].parse::<f64>().unwrap()) / 100.0
}

fn mb() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let l = s.lines().find(|l| l.starts_with("VmRSS")).unwrap_or("0 0");
    l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024
}

/// Until something is so, without giving up early.
fn wait(p: &mut Pc, secs: u64, what: &str, ok: impl Fn(&Pc) -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while !ok(p) {
        if Instant::now() > end {
            println!("GAVE UP {what}");
            return false;
        }
        p.see();
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

fn join(p: &mut Pc, link: &str) -> Option<Hash> {
    p.rest.clear();
    p.send(Cmd::Join { link: link.into(), name: None });
    let is = |e: &Event| if let Event::Joining(Joining::In(id)) = e { Some(*id) } else { None };
    let over = |e: &Event| matches!(e, Event::Joining(j) if !matches!(j, Joining::Looking { .. }));
    wait(p, 20, "joining", |p| p.rest.iter().any(over));
    let id = p.rest.iter().find_map(is)?;
    wait(p, 60, "keys", |p| p.rooms.get(&id).is_some_and(|r| r.ready));
    Some(id)
}

/// How many packets this network has sent so far.
fn packets() -> u64 {
    let s = std::fs::read_to_string("/proc/net/snmp").unwrap_or_default();
    let l = s.lines().filter(|l| l.starts_with("Udp:")).nth(1).unwrap_or("");
    l.split_whitespace().nth(4).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// away DIR SECONDS: what goes out after a start while nobody else is there, with a DHT that is all in this program. For
/// every question there is an answer.
fn away(a: &[String]) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _dht = rt.block_on(warble_net::pretend::only_dht());
    std::thread::sleep(Duration::from_secs(3));
    let before = packets();
    std::thread::sleep(Duration::from_secs(3));
    println!("the DHT by itself: {} a second", (packets() - before) / 3);
    let mut p = Pc::moved("Me", a[0].clone().into());
    let (began, mut each) = (Instant::now(), vec![]);
    for _ in 0..a[1].parse::<u64>().unwrap() {
        let n = packets();
        std::thread::sleep(Duration::from_secs(1));
        each.push(packets() - n);
        p.see();
    }
    let people = p.people.len() - 1;
    println!(
        "{} rooms, {people} people away: {} packets in {} s, most in a second {}",
        p.rooms.len(),
        each.iter().sum::<u64>(),
        began.elapsed().as_secs(),
        each.iter().max().unwrap()
    );
    println!("each second: {each:?}");
    p.send(Cmd::Stop);
    wait(&mut p, 30, "stop", |p| p.stopped);
    p.dir = Default::default();
}

fn start(name: &str, dir: std::path::PathBuf) -> Pc {
    let fresh = !dir.exists();
    let p = Pc::at(name, dir);
    if fresh { p.set_up() } else { p }
}

/// friends DIR HOW_MANY ROOMS EACH MESSAGES LINKS: rooms with this many of the friends in each.
fn friends(a: &[String]) {
    let n = |i: usize| a[i].parse::<usize>().unwrap();
    let (dir, many, rooms, each, msgs) = (std::path::PathBuf::from(&a[0]), n(1), n(2), n(3), n(4));
    let old = dir.exists();
    let mut all: Vec<Pc> = (0..many).map(|i| start(&format!("Friend{i}"), dir.join(i.to_string()))).collect();
    if !old {
        let began = Instant::now();
        // Each of them makes their part, all at the same time.
        let made: Vec<Vec<(usize, String)>> = std::thread::scope(|s| {
            let make = |(i, p): (usize, &mut Pc)| -> Vec<(usize, String)> {
                let mut out = vec![];
                for r in (i..rooms).step_by(many) {
                    let id = p.make_room(&format!("Room {r:04}"));
                    for m in 0..msgs {
                        p.say(id, &format!("message {m} of room {r} about apples and pears number{r}"));
                    }
                    // One with history would work only once.
                    out.push((r, p.invite(id, false)));
                }
                out
            };
            let t: Vec<_> = all.iter_mut().enumerate().map(|x| s.spawn(move || make(x))).collect();
            t.into_iter().map(|t| t.join().unwrap()).collect()
        });
        println!("made {rooms} in {:.1} s", began.elapsed().as_secs_f32());
        let mut links: Vec<(usize, String)> = made.into_iter().flatten().collect();
        links.sort();
        std::thread::scope(|s| {
            for (i, p) in all.iter_mut().enumerate() {
                let links = &links;
                s.spawn(move || {
                    for (r, l) in links {
                        // The next ones after whoever made it are in there as well.
                        if (1..each).any(|k| (r + k) % many == i) {
                            join(p, l);
                        }
                    }
                });
            }
        });
        println!("friends joined after {:.1} s", began.elapsed().as_secs_f32());
        std::fs::write(&a[5], links.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join("\n")).unwrap();
    }
    for p in &mut all {
        wait(p, 60, "rooms", |p| p.rooms.len() >= rooms / many);
    }
    println!("ready");
    let orders = orders();
    loop {
        for p in &mut all {
            p.see();
        }
        let Ok(o) = orders.recv_timeout(Duration::from_millis(20)) else { continue };
        match &*o[0] {
            // say TEXT: a message in each room.  flood N: N messages a second all over the place, for 10 s.
            "say" => {
                for (i, p) in all.iter().enumerate() {
                    let mine = |n: &str| n.strip_prefix("Room ").and_then(|n| n.parse::<usize>().ok());
                    for r in p.rooms.values().filter(|r| mine(&r.settings.name).is_some_and(|n| n % many == i)) {
                        p.say(r.id, &format!("{} here", o[1]));
                    }
                }
                println!("said");
            }
            // talk N: this many in each room.
            "talk" => {
                for m in 0..o[1].parse().unwrap() {
                    for (i, p) in all.iter_mut().enumerate() {
                        p.see();
                        for r in p.rooms.values() {
                            let n: usize = r.settings.name[5..].parse().unwrap();
                            if n % many == i {
                                p.say(r.id, &format!("message {m} of room {n} about apples and pears number{n}"));
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1100));
                }
                println!("talked");
            }
            "flood" => {
                let rate: u64 = o[1].parse().unwrap();
                let began = Instant::now();
                for m in 0..rate * 10 {
                    let p = &mut all[m as usize % many];
                    let ids: Vec<Hash> = p.rooms.keys().copied().collect();
                    p.say(ids[(m as usize / many) % ids.len()], &format!("flood {m}"));
                    p.see();
                    std::thread::sleep(
                        (began + Duration::from_micros(1_000_000 * m / rate)).saturating_duration_since(Instant::now()),
                    );
                }
                println!("flooded");
            }
            "stop" => break,
            _ => println!("?"),
        }
    }
    for p in all.iter_mut() {
        p.send(Cmd::Stop);
    }
    for mut p in all {
        wait(&mut p, 20, "stop", |p| p.stopped);
        p.dir = Default::default();
    }
}

fn me(a: &[String]) {
    let dir = std::path::PathBuf::from(&a[0]);
    let want: usize = a[1].parse().unwrap();
    let began = Instant::now();
    let mut p = start("Me", dir);
    wait(&mut p, 300, "rooms", |p| p.rooms.len() >= want);
    println!("start {} rooms {} ms, cpu {:.2} s, {} MB", p.rooms.len(), began.elapsed().as_millis(), cpu(), mb());
    let orders = orders();
    loop {
        p.see();
        let Ok(o) = orders.recv_timeout(Duration::from_millis(10)) else { continue };
        let t = Instant::now();
        let c = cpu();
        match &*o[0] {
            "join" => {
                let links = std::fs::read_to_string(&o[1]).unwrap();
                let (mut times, mut ok) = (vec![], 0);
                for l in links.lines() {
                    let t = Instant::now();
                    ok += usize::from(join(&mut p, l).is_some());
                    times.push(t.elapsed().as_millis());
                }
                let n = times.len();
                let part = |x: &[u128]| x.iter().sum::<u128>() / x.len().max(1) as u128;
                println!(
                    "joined {ok} of {n}, first tenth {} ms, last tenth {} ms each, cpu {:.1} s, {} MB",
                    part(&times[..n.div_ceil(10)]),
                    part(&times[n - n.div_ceil(10)..]),
                    cpu() - c,
                    mb()
                );
            }
            // idle SECONDS: what it takes, and how soon it answers meanwhile.
            "idle" => {
                let end = t + Duration::from_secs(o[1].parse().unwrap());
                let (mut waits, mut events) = (vec![], 0);
                while Instant::now() < end {
                    let t = Instant::now();
                    p.rest.clear();
                    p.send(Cmd::Search { text: String::new(), chat: None });
                    while !p.rest.iter().any(|e| matches!(e, Event::Found { .. })) {
                        events += p.see().len();
                        std::thread::sleep(Duration::from_micros(300));
                        if t.elapsed() > Duration::from_secs(30) {
                            break;
                        }
                    }
                    waits.push(t.elapsed().as_micros() as f64 / 1000.0);
                    std::thread::sleep(Duration::from_millis(97));
                }
                waits.sort_by(f64::total_cmp);
                let secs = t.elapsed().as_secs_f64();
                println!(
                    "idle cpu {:.1} %, {} MB, answers after {:.1} ms, 99 %: {:.1}, worst {:.1}, {} events, {} online",
                    (cpu() - c) / secs * 100.0,
                    mb(),
                    waits[waits.len() / 2],
                    waits[waits.len() * 99 / 100],
                    waits[waits.len() - 1],
                    events,
                    p.people.values().filter(|x| x.online).count()
                );
            }
            "look" => {
                let ids: Vec<Hash> = p.rooms.keys().copied().collect();
                let mut times = vec![];
                for id in ids.iter().step_by((ids.len() / 30).max(1)) {
                    p.chats.remove(id);
                    let t = Instant::now();
                    p.send(Cmd::Look(Some(*id)));
                    wait(&mut p, 10, "chat", |p| p.chats.contains_key(id));
                    times.push(t.elapsed().as_millis());
                }
                times.sort();
                p.send(Cmd::Look(None));
                println!("switch {} ms, worst {}", times[times.len() / 2], times[times.len() - 1]);
            }
            "search" => {
                p.rest.clear();
                p.send(Cmd::Search { text: o[1].clone(), chat: None });
                let found = |p: &Pc| {
                    p.rest.iter().find_map(|e| if let Event::Found { hits, .. } = e { Some(hits.len()) } else { None })
                };
                wait(&mut p, 60, "search", |p| found(p).is_some());
                println!("search {:?} found {:?} in {} ms", o[1], found(&p), t.elapsed().as_millis());
            }
            // news TEXT N: until so many chats show it, and say that there is something unread.
            "news" => {
                let (text, n) = (format!("{} here", o[1]), o[2].parse::<usize>().unwrap());
                let has =
                    |p: &Pc| p.chats.values().filter(|c| c.unread > 0 && c.msgs.iter().any(|m| m.text == text)).count();
                wait(&mut p, 120, "news", |p| has(p) >= n);
                println!("news in {} after {} ms, cpu {:.2} s", has(&p), t.elapsed().as_millis(), cpu() - c);
            }
            // msgs N: until each chat shows this many.
            "msgs" => {
                let n: usize = o[1].parse().unwrap();
                wait(&mut p, 120, "messages", |p| {
                    p.rooms.keys().all(|r| {
                        p.chats.get(r).is_some_and(|c| c.msgs.iter().filter(|m| m.notice.is_none()).count() >= n)
                    })
                });
                println!("msgs after {} ms, cpu {:.2} s", t.elapsed().as_millis(), cpu() - c);
            }
            "make" => {
                p.make_room(&o[1]);
                println!("made in {} ms", t.elapsed().as_millis());
            }
            // leave N: leaves and deletes this many, one after the other.
            "leave" => {
                let n: usize = o[1].parse().unwrap();
                let ids: Vec<Hash> = p.rooms.keys().copied().take(n).collect();
                for id in &ids {
                    p.send(Cmd::LeaveRoom { room: *id, delete: true });
                }
                wait(&mut p, 60, "leaving", |p| ids.iter().all(|i| !p.rooms.contains_key(i)));
                println!(
                    "left {n} in {} ms, {} remain, cpu {:.1} s",
                    t.elapsed().as_millis(),
                    p.rooms.len(),
                    cpu() - c
                );
            }
            // direct: a direct chat with everyone who is there.
            "direct" => {
                let all: Vec<Hash> = p.people.keys().copied().filter(|w| *w != p.id()).collect();
                all.iter().for_each(|w| p.send(Cmd::Direct(*w)));
                println!("direct chats with {}", all.len());
            }
            // dm: a message to everyone, until nobody is missing it any more.
            "dm" => {
                let me = p.id();
                let all: Vec<Hash> = p.people.values().filter(|x| x.online && x.id != me).map(|x| x.id).collect();
                all.iter().for_each(|w| p.say(*w, "just you and me"));
                let there = |p: &Pc, w: &Hash| p.msg(*w, "just you and me").is_some_and(|m| m.wait.is_none());
                wait(&mut p, 60, "direct messages", |p| all.iter().all(|w| there(p, w)));
                println!("dm to {} after {} ms, cpu {:.2} s", all.len(), t.elapsed().as_millis(), cpu() - c);
            }
            "voice" => {
                let id = *p.rooms.keys().next().unwrap();
                p.send(Cmd::Voice { room: id, side: String::new() });
                println!("voice");
            }
            "stop" => break,
            _ => println!("?"),
        }
    }
    let t = Instant::now();
    p.send(Cmd::Stop);
    wait(&mut p, 60, "stop", |p| p.stopped);
    println!("stopped in {} ms", t.elapsed().as_millis());
    p.dir = Default::default();
}

fn main() {
    common::log();
    let _ = (config, Pick::Same);
    let a: Vec<String> = std::env::args().skip(1).collect();
    match &*a[0] {
        "friends" => friends(&a[1..]),
        "me" => me(&a[1..]),
        "away" => away(&a[1..]),
        _ => panic!("friends or me"),
    }
}
