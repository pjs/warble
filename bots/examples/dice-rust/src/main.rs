// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Rolls dice, such as `/roll 2d6+3`.

use std::hash::{BuildHasher, RandomState};

use warble_bot::{Bot, Param};

/// A random number from 1 to `sides`.
fn die(sides: i64) -> i64 {
    // The standard library has no random numbers, but the seed of its hash maps is one.
    (RandomState::new().hash_one(0) % sides as u64) as i64 + 1
}

/// Gives a line about the roll, or nothing if this isn't one.
fn roll(dice: &str) -> Option<String> {
    let dice = dice.replace(' ', "").to_lowercase();
    let (count, rest) = dice.split_once('d')?;
    let at = rest.find(['+', '-']).unwrap_or(rest.len());
    let (sides, more) = rest.split_at(at);
    let number = |s: &str, none| if s.is_empty() { Some(none) } else { s.parse::<i64>().ok() };
    let (count, sides, more) = (number(count, 1)?, number(sides, 0)?, number(more, 0)?);
    if !(1..=100).contains(&count) || !(1..=9999).contains(&sides) || more.abs() > 9999 {
        return None;
    }
    let rolls: Vec<i64> = (0..count).map(|_| die(sides)).collect();
    let mut parts = rolls.iter().map(i64::to_string).collect::<Vec<_>>().join(" + ");
    if more != 0 {
        parts += &format!(" {} {}", if more > 0 { '+' } else { '-' }, more.abs());
    }
    let total = rolls.iter().sum::<i64>() + more;
    Some(if parts == total.to_string() { format!("🎲 **{total}**") } else { format!("🎲 {parts} = **{total}**") })
}

fn main() {
    let mut bot = Bot::new();
    let dice = Param::text("Dice").or("d20").options(&["d6", "2d6", "d20", "4d6+2"]);
    bot.command("roll", "Rolls some dice", vec![dice], |bot, c| {
        let answer = roll(c.text("Dice"));
        bot.reply(c, answer.as_deref().unwrap_or("That isn't a roll I know. Try d20, 2d6 or 4d6+2"))?;
        Ok(())
    });
    bot.run();
}
