import random

from warble import Bot, Param

bot = Bot()


@bot.command("pick", "Picks one of several things", [Param("From", hint="pizza, noodles, soup")])
def pick(c):
    options = [o.strip() for o in c.values["From"].split(",") if o.strip()]
    c.reply(f"I pick {random.choice(options)}" if options else "There is nothing to pick from")


@bot.on("message")
def message(m):
    # This is every message in the bot's rooms, so it only answers those that are meant for it.
    if m.mentioned and not m.late:
        m.room.data["greeted"] = m.room.data.get("greeted", 0) + 1
        m.reply(f"Hello, {m.by.name}! That makes {m.room.data['greeted']} in here so far.")


bot.run()
