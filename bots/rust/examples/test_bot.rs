// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! A bot that uses every part of the library. bots/tests/cases.json says what it has to do.

use warble_bot::{
    Ask, Bot, Bytes, Change, ChatWith, Close, Edit, Event, JoinVoice, LeaveVoice, Listen, Log, Param, Play, SaveFile,
    Say,
};

fn main() {
    let mut bot = Bot::new();
    let params = vec![
        Param::text("Text").hint("Something"),
        Param::number("Times", 1, 3).or(2),
        Param::yes_no("Loud").optional(),
    ];
    bot.command("echo", "Says it again", params, |bot, c| {
        let text = vec![c.text("Text"); c.number("Times").unwrap_or(2) as usize].join(" ");
        bot.reply(c, if c.yes("Loud") { text.to_uppercase() } else { text })?;
        Ok(())
    });
    bot.suggest("echo", "Text", |_, t| Ok(vec![format!("{}a", t.text), format!("{}b", t.text)]));
    bot.command("test who", "Names someone", vec![Param::person("Who")], |bot, c| {
        let who = c.person("Who").ok_or("nobody")?;
        bot.reply(c, format!("{} {}", who.name, who.id))?;
        Ok(())
    });
    bot.command("test save", "Saves a file", vec![Param::file("What")], |bot, c| {
        let f = c.file("What").ok_or("nothing")?;
        let d = bot.act(SaveFile { room: c.room.clone(), file: f.id, to: Some("here.txt".into()) })?;
        bot.act(Say {
            room: c.room.clone(),
            text: format!("Saved {}", f.name),
            reply_to: Some(c.id.clone()),
            files: d.path.into_iter().collect(),
        })?;
        Ok(())
    });
    bot.command("test count", "Counts by room", vec![], |bot, c| {
        let n = bot.kept::<u32>(&c.room)? + 1;
        bot.keep(&c.room, &n)?;
        bot.reply(c, n.to_string())?;
        Ok(())
    });
    bot.command("test chat", "Opens a chat", vec![], |bot, c| {
        let id = bot.act(ChatWith { person: c.by.id.clone() })?.id.unwrap_or_default();
        let direct = bot.room(&id).is_some_and(|r| r.direct);
        bot.say(&id, format!("Only you and me: {}", if direct { "True" } else { "False" }))?;
        Ok(())
    });
    bot.command("test fail", "Goes wrong", vec![], |_, _| Err("on purpose".into()));
    bot.on(|bot, e| {
        match e {
            Event::Message(m) if m.text == "ask" => {
                let buttons = vec!["A".to_owned(), "B".to_owned()];
                let id = bot.ask(Ask {
                    room: m.room.clone(),
                    title: "Which?".into(),
                    text: "Pick one".into(),
                    buttons: buttons.clone(),
                    fields: vec![Param::text("Why").optional()],
                    to: vec![m.by.id.clone()],
                    ..Ask::default()
                })?;
                bot.act(Change {
                    room: m.room.clone(),
                    question: id,
                    title: "Which one?".into(),
                    buttons,
                    fields: vec![Param::text("Why").optional()],
                    open: true,
                    ..Change::default()
                })?;
            }
            Event::Message(m) if m.text == "wrong" => {
                if let Err(e) = bot.act(Edit { room: m.room.clone(), message: "nothing".into(), text: "x".into() }) {
                    bot.reply(m, format!("It said: {e}"))?;
                }
            }
            Event::Message(m) if m.mentioned => bot.react(m, "👀")?,
            Event::Answer(a) if a.button.is_none() => {
                bot.say(&a.room, format!("{} wrote {}", a.by.name, a.text("Why")))?;
            }
            Event::Answer(a) => {
                let (room, question) = (a.room.clone(), a.question.clone());
                bot.act(Close { room, question, why: "Done".into(), winner: a.button })?;
            }
            Event::VoiceJoined(v) => {
                bot.act(JoinVoice { room: v.room.clone(), side: v.side.clone() })?;
                bot.act(Listen { on: true })?;
                bot.act(Play { pcm: Bytes([1, 0, 255, 255].repeat(480)) })?;
            }
            Event::Sound(s) => {
                let text = format!("{} {} {}", s.person.name, s.pcm.0.len(), s.pcm.0[0]);
                bot.act(Log { text })?;
            }
            Event::VoiceLeft(_) => drop(bot.act(LeaveVoice {})?),
            _ => {}
        }
        Ok(())
    });
    bot.run();
}
