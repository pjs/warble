// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Someone with this version of Warble, for `.github/versions.py`, which puts people with different versions into one
//! room. Each line on the way in is something to do, in JSON, and gets one line of JSON back.
//!
//! Every release is tried with the peers of those before it, so nothing that the script says to them may change. New
//! things to do are fine, as long as the script gets along with peers that don't know them.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::io::{BufRead, Write, stdin};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Pc, config, folder};
use serde_json::{Value, json};
use warble_core::api::{Attach, Joining, Linking, MsgView, Pick, Showing};
use warble_core::media::{Frame, Kind, Sink};
use warble_core::{Cmd, Config, Event};
use warble_crypto::Hash;
use warble_net::pretend;
use warble_sync::log::FileKind;

/// What came from the others in a call, by their devices.
#[derive(Default)]
struct Ear {
    call: Mutex<usize>,
    sounds: Mutex<BTreeMap<String, usize>>,
    pictures: Mutex<BTreeMap<String, usize>>,
}

impl Sink for Ear {
    fn sound(&self, from: &Hash, _: Kind, _: u8, seq: u32, data: &[u8]) {
        if data == sound(seq) {
            *self.sounds.lock().unwrap().entry(from.hex()).or_default() += 1;
        }
    }

    fn video(&self, from: &Hash, f: Frame) {
        if f.data == picture(f.seq) {
            *self.pictures.lock().unwrap().entry(from.hex()).or_default() += 1;
        }
    }

    fn call(&self, who: &[Hash]) {
        *self.call.lock().unwrap() = who.len();
    }
}

fn sound(seq: u32) -> Vec<u8> {
    format!("sound {seq}").into_bytes()
}

fn picture(seq: u32) -> Vec<u8> {
    (0..20_000).map(|i| (i * 7 + seq) as u8).collect()
}

fn hash(s: &str) -> Hash {
    let b: Vec<u8> = (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect();
    Hash(b.try_into().expect("a hash"))
}

fn message(m: &MsgView) -> Value {
    let files: Vec<_> = m.files.iter().map(|(f, _)| json!([f.name, f.size])).collect();
    let mut reactions: Vec<_> = m.reactions.iter().flat_map(|(e, l)| l.iter().map(move |w| (e, w.hex()))).collect();
    reactions.sort();
    json!({
        "id": m.id.hex(), "who": m.who.hex(), "text": m.text, "edited": m.edited, "re": m.re.map(|r| r.hex()),
        "files": files, "reactions": reactions, "waits": m.wait.is_some(),
    })
}

/// What someone sees in a room, or in a chat with one other person.
fn looks(p: &Pc, chat: Hash) -> Value {
    let c = p.chats.get(&chat);
    let messages: Vec<_> = c.iter().flat_map(|c| &c.msgs).filter(|m| m.notice.is_none()).map(message).collect();
    let r = p.rooms.get(&chat);
    let talkers = r.iter().flat_map(|r| &r.voice).flat_map(|(_, all)| all);
    json!({
        "messages": messages,
        "ready": r.is_some_and(|r| r.ready && r.out.is_none()),
        "name": r.map(|r| r.settings.name.clone()),
        "members": r.map(|r| r.members.iter().map(|(w, _)| w.hex()).collect::<Vec<_>>()),
        "nicks": r.map(|r| r.nicks.iter().map(|(w, n, _)| (w.hex(), n.clone())).collect::<BTreeMap<_, _>>()),
        "voice": talkers.map(|t| (t.who.hex(), t.shows.is_some())).collect::<BTreeMap<_, _>>(),
    })
}

/// Signs in as a new device of someone, and gives the digits to type there, or what went wrong.
fn link_here(p: &mut Pc, words: String) -> String {
    p.until("nobody is here", |p| p.fresh);
    p.send(Cmd::LinkHere(words));
    let said = |e: &Event| match e {
        Event::Linking(Linking::Show(digits)) => Some(digits.clone()),
        Event::Linking(other) => Some(format!("{other:?}")),
        _ => None,
    };
    p.within(90, "the other device is found", |p| p.rest.iter().any(|e| said(e).is_some()));
    p.rest.iter().find_map(said).expect("it was there a moment ago")
}

fn say(answer: &Value) {
    println!("> {answer}");
    std::io::stdout().flush().unwrap();
}

fn main() {
    common::log();
    // All that they have to find each other outside of a room, as it is for people, but on this computer only.
    let Ok(nodes) = std::env::var("PEER_DHT") else {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _dht = rt.block_on(pretend::only_dht());
        say(&json!(pretend::dht()));
        stdin().lock().lines().for_each(drop);
        return;
    };
    pretend::only_dht_at(nodes.split(',').map(Into::into).collect());

    let name = std::env::var("PEER").expect("a name");
    let dir = std::env::var("PEER_DIR").map(PathBuf::from);
    let port = std::env::var("PEER_PORT").map_or(0, |p| p.parse().unwrap());
    let back = dir.is_ok();
    let c = config(dir.unwrap_or_else(|_| folder(&name)), &name);
    let mut p = Pc::with(&name, Config { outside: true, port, ..c });
    let mut digits = None;
    match std::env::var("PEER_LINK") {
        Ok(words) if !back => digits = Some(link_here(&mut p, words)),
        _ if !back => p = p.set_up(),
        _ => p.until("they are back", |p| p.me.is_some()),
    }
    let ear = Arc::new(Ear::default());
    p.core.media().listen(Some(ear.clone()));
    let mut seq = 0;
    say(&json!({"dir": p.dir, "digits": digits}));
    for line in stdin().lock().lines().map_while(Result::ok) {
        let what: Value = serde_json::from_str(&line).expect("JSON");
        let text = |k: &str| what[k].as_str().unwrap_or_default().to_owned();
        let id = |k: &str| hash(what[k].as_str().unwrap_or_else(|| panic!("{k} is missing in {line}")));
        let yes = what["yes"] != false;
        p.see();
        let out = match what["do"].as_str().expect("something to do") {
            "me" => json!(p.me.as_ref().map(|m| json!({"id": m.id.hex(), "device": m.device.hex()}))),
            "looks" => looks(&p, id("chat")),
            "chats" => json!(p.chats.keys().map(Hash::hex).collect::<Vec<_>>()),
            "strange" => json!(p.rest.iter().any(|e| matches!(e, Event::Joining(_, Joining::Strange)))),
            "make" => json!(p.make_room(&text("name")).hex()),
            "invite" => json!(p.invite(id("chat"), yes)),
            "link" => {
                p.send(Cmd::LinkOther);
                json!(p.hear("a code", |e| match e {
                    Event::Linking(Linking::Code { words, .. }) => Some(words.join(" ")),
                    _ => None,
                }))
            }
            "digits" => {
                p.hear("the other device is there", |e| matches!(e, Event::Linking(Linking::Digits)).then_some(()));
                p.send(Cmd::LinkDigits(text("digits")));
                json!(null)
            }
            "speak" => {
                for _ in 0..50 {
                    let wanted = p.core.media().wanted(Kind::Voice);
                    for (level, _) in (0..).zip(wanted).filter(|(_, on)| *on) {
                        p.core.media().send_sound(Kind::Voice, level, seq, &sound(seq));
                    }
                    seq += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                json!(null)
            }
            "film" => {
                let start = Instant::now();
                while !p.core.media().watched()[0].on && start.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(30));
                }
                for i in 0..30 {
                    let (size, at, data) = ((96, 54), seq * 33, picture(seq));
                    p.core.media().send_video(&Frame { level: 0, seq, key: i == 0, codec: 0, size, at, data });
                    p.core.media().watched();
                    seq += 1;
                    std::thread::sleep(Duration::from_millis(33));
                }
                json!(null)
            }
            "heard" => json!({
                "call": *ear.call.lock().unwrap(),
                "sounds": std::mem::take(&mut *ear.sounds.lock().unwrap()),
                "pictures": std::mem::take(&mut *ear.pictures.lock().unwrap()),
            }),
            "stop" => {
                let (_, dir) = p.off();
                say(&json!(dir));
                return;
            }
            other => {
                p.send(match other {
                    "join" => Cmd::Join { link: text("link"), name: None },
                    "say" => {
                        let files = what["file"].as_str().map(PathBuf::from).into_iter().map(|path| Attach {
                            name: path.file_name().unwrap_or_default().to_string_lossy().into(),
                            path,
                            kind: FileKind::Other,
                        });
                        let re = what["re"].as_str().map(hash);
                        Cmd::Say { chat: id("chat"), text: text("text"), re, files: files.collect(), post: 0 }
                    }
                    "edit" => Cmd::Edit { chat: id("chat"), msg: id("of"), text: text("text") },
                    "delete" => Cmd::Delete { chat: id("chat"), msg: id("of") },
                    "react" => Cmd::React { chat: id("chat"), msg: id("of"), emoji: text("emoji"), yes },
                    "nick" => Cmd::Nick { room: id("chat"), name: text("name"), face: Pick::Same },
                    "remove" => Cmd::Remove { room: id("chat"), who: vec![id("who")], since: None },
                    "direct" => Cmd::Direct(id("who")),
                    "save" => {
                        let all = p.chats[&id("chat")].msgs.iter().flat_map(|m| &m.files);
                        let file =
                            all.map(|(f, _)| f).find(|f| f.name == text("name")).expect("there is such a file").id;
                        Cmd::SaveFile { chat: id("chat"), file, to: text("to").into() }
                    }
                    "voice" if yes => Cmd::Voice { room: id("chat"), side: String::new() },
                    "voice" => Cmd::LeaveVoice,
                    "show" => {
                        let it =
                            Showing { title: "Editor".into(), layers: vec![(96, 54, 30, 1200)], ..Showing::default() };
                        Cmd::Show(yes.then_some(it))
                    }
                    "watch" => Cmd::Watch { who: id("who"), level: 0, plays: 0, on: yes },
                    _ => panic!("this version can't {other}"),
                });
                json!(null)
            }
        };
        say(&out);
    }
}
