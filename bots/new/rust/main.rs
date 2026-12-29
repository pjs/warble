use std::time::{SystemTime, UNIX_EPOCH};

use warble_bot::{Bot, Event, Param};

/// Good enough to pick something, and nothing to install.
fn random(below: usize) -> usize {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (now.as_nanos() / 97) as usize % below
}

fn main() {
    let mut bot = Bot::new();
    let from = Param::text("From").hint("pizza, noodles, soup");
    bot.command("pick", "Picks one of several things", vec![from], |bot, c| {
        let options: Vec<&str> = c.text("From").split(',').map(str::trim).filter(|o| !o.is_empty()).collect();
        if options.is_empty() {
            bot.reply(c, "There is nothing to pick from")?;
        } else {
            bot.reply(c, format!("I pick {}", options[random(options.len())]))?;
        }
        Ok(())
    });
    bot.on(|bot, event| {
        // This is every message in the bot's rooms, so it only answers those that are meant for it.
        if let Event::Message(m) = event
            && m.mentioned
            && !m.late
        {
            let greeted: u32 = bot.kept::<u32>(&m.room)? + 1;
            bot.keep(&m.room, &greeted)?;
            bot.reply(m, format!("Hello, {}! That makes {greeted} in here so far.", m.by.name))?;
        }
        Ok(())
    });
    bot.run();
}
