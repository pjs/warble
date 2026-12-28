#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Writes everything that depends on protocol.json: the types Warble itself uses, and most of the helpers for bots.

    python3 bots/generate.py          writes the files
    python3 bots/generate.py --check  only says whether they are up to date
"""

import json
import re
import sys
import textwrap
from pathlib import Path

HERE = Path(__file__).resolve().parent
SPEC = json.loads((HERE / "protocol.json").read_text(encoding="utf-8"))
LICENSE = ["SPDX-License-Identifier: GPL-3.0-or-later", "Copyright (C) The Warble Contributors"]
# Which files a bot gets a copy of, and where.
COPIES = {
    "python/warble.py": "warble.py",
    "javascript/warble.js": "warble.js",
    "javascript/warble.d.ts": "warble.d.ts",
    "rust/Cargo.toml": "warble-bot/Cargo.toml",
    "rust/src/lib.rs": "warble-bot/src/lib.rs",
    "rust/src/messages.rs": "warble-bot/src/messages.rs",
}
# Events that come with a message to reply to.
ANSWERABLE = ("message", "command")
NOTE = "This part is written by bots/generate.py. Change protocol.json instead."


class Kind:
    """What a field holds: `text`, `[Person]`, `number?`, `yes=true` and so on."""

    def __init__(self, s):
        s, eq, start = s.partition("=")
        self.start = start if eq else None
        self.optional = s.endswith("?")
        s = s.rstrip("?")
        self.list = s.startswith("[")
        self.map = s.startswith("{")
        self.name = s.strip("[]{}")
        self.required = not (
            self.optional or self.list or self.map or self.start is not None or self.name in ("yes", "any")
        )


def fields(d):
    return [(n, Kind(k), about) for n, (k, about) in d["fields"].items()]


def split(d):
    """The fields that have to be there, and the others."""
    all = fields(d)
    return [f for f in all if f[1].required], [f for f in all if not f[1].required]


def actions(of_room):
    """What a bot does in one room, or anything else. The helpers do `ready` and `suggest` by themselves."""
    all = [(n, d) for n, d in SPEC["actions"].items() if n not in ("ready", "suggest")]
    return [(n, d) for n, d in all if ("room" in d["fields"]) == of_room]


def camel(s):
    return "".join(p.capitalize() for p in s.split("_"))


def lower_camel(s):
    c = camel(s)
    return c[0].lower() + c[1:]


def wrap(text, indent, width=120):
    return textwrap.wrap(text, width - indent)


# ---- Rust ----

RUST = {
    "text": "String",
    "room": "String",
    "number": "i64",
    "time": "i64",
    "yes": "bool",
    "any": "Value",
    "bytes": "Bytes",
}


def rust_struct(name, d):
    out = [f"/// {l}" for l in wrap(d["about"], 4)]
    out += ["#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]"]
    if not d["fields"]:
        return out + [f"pub struct {name} {{}}", ""]
    out += [f"pub struct {name} {{"]
    for n, k, about in fields(d):
        t = RUST.get(k.name, k.name)
        if k.list:
            t = f"Vec<{t}>"
        elif k.map:
            t = f"BTreeMap<String, {t}>"
        elif k.optional:
            t = f"Option<{t}>"
        out += [f"    /// {l}" for l in wrap(about, 8)]
        if k.optional:
            out += ['    #[serde(default, skip_serializing_if = "Option::is_none")]']
        elif k.name == "yes" and k.start == "true":
            out += ['    #[serde(default = "yes")]']
        elif k.name == "text" and k.start:
            out += [f'    #[serde(default = "{k.start}")]']
        elif not k.required:
            out += ["    #[serde(default)]"]
        out += [f"    pub {n}: {t},"]
    return out + ["}", ""]


def rust():
    out = [f"// {l}" for l in LICENSE]
    out += ["", "// " + NOTE, "", "use std::collections::BTreeMap;", ""]
    out += ["use serde::{Deserialize, Serialize};", "use serde_json::Value;", "", "use super::Bytes;", ""]
    out += ["fn yes() -> bool {", "    true", "}", "", "fn text() -> String {", '    "text".into()', "}", ""]
    out += [f"pub const VERSION: i64 = {SPEC['version']};", ""]
    for name, d in SPEC["types"].items():
        out += rust_struct(name, d)
    for part, about, end in (
        ("events", "What Warble tells a bot.", "Event"),
        ("actions", "What a bot can do.", ""),
    ):
        for name, d in SPEC[part].items():
            out += rust_struct(camel(name) + end, d)
        kind = "Event" if part == "events" else "Action"
        out += [f"/// {about}", "#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]"]
        out += ['#[serde(tag = "type", rename_all = "snake_case")]', f"pub enum {kind} {{"]
        out += [f"    {camel(n)}({camel(n)}{end})," for n in SPEC[part]]
        out += ["}", ""]
    for n in SPEC["actions"]:
        n = camel(n)
        out += [f"impl From<{n}> for Action {{", f"    fn from(a: {n}) -> Self {{", f"        Self::{n}(a)", "    }", "}", ""]
    return "\n".join(out).rstrip() + "\n"


# ---- Python ----

PYTHON = {
    "text": "str",
    "room": "Room",
    "number": "int",
    "time": "int",
    "yes": "bool",
    "any": "Any",
    "bytes": "bytes",
}


def python_type(k):
    t = PYTHON.get(k.name, k.name)
    if k.list:
        return f"list[{t}]"
    if k.map:
        return f"dict[str, {t}]"
    return f"{t} | None" if k.optional else t


def python_start(k):
    if k.optional or k.name == "any":
        return "None"
    if k.name == "yes":
        return str(k.start == "true")
    if k.start is not None:
        return json.dumps(k.start)
    return None


def python_doc(text, indent):
    pad = " " * indent
    lines = wrap(text, indent + 6)
    if len(lines) == 1:
        return [f'{pad}"""{lines[0]}"""']
    return [f'{pad}"""{lines[0]}'] + [pad + l for l in lines[1:]] + [pad + '"""']


def python_class(name, base, d):
    out = ["", "", "@dataclass", f"class {name}({base}):"] + python_doc(d["about"], 4)
    # What has to be there goes first.
    for n, k, about in sorted(fields(d), key=lambda f: not f[1].required):
        out += [""] + [f"    #: {l}" for l in wrap(about, 8)]
        start = "" if k.required else " = field(default_factory=%s)" % ("list" if k.list else "dict")
        if not k.required and not k.list and not k.map:
            start = f" = {python_start(k)}"
        out += [f"    {n}: {python_type(k)}{start}"]
    return out


GIVES = {"id": " Gives its id.", "path": " Gives the path.", "room": " Gives the room.", None: ""}


def python_actions(of_room):
    out = []
    for name, d in actions(of_room):
        need, rest = split(d)
        need, rest = [n for n, _, _ in need if not of_room or n != "room"], [(n, k) for n, k, _ in rest]
        args = ["self"] + need
        # `react(message, emoji, False)` reads well enough, the rest is clearer with its name.
        if len(rest) > 1:
            args.append("*")
        args += [f"{n}={'()' if k.list else python_start(k)}" for n, k in rest]
        gives = d.get("gives")
        out += ["", f"    def {name}({', '.join(args)}):"] + python_doc(d["about"] + GIVES[gives], 8)
        values = [json.dumps(name), json.dumps(gives) if gives else "None"] + ["room=self"] * of_room
        call = "self._bot._do" if of_room else "self._do"
        out += [f"        return {call}({', '.join(values + [f'{n}={n}' for n in need + [n for n, _ in rest]])})"]
    return out


def python():
    out = [f"# {NOTE}", "", f"VERSION = {SPEC['version']}"]
    out += ["", "", "class RoomActions(RoomBase):", '    """What a bot can do in a room."""'] + python_actions(True)
    for name, d in SPEC["types"].items():
        out += python_class(name, "RoomActions" if name == "Room" else "Thing", d)
    for name, d in SPEC["events"].items():
        out += python_class(camel(name) + "Event", "Answerable" if name in ANSWERABLE else "Event", d)
    out += ["", "", "TYPES = {"]
    out += [f'    "{n}": {n},' for n in SPEC["types"]]
    out += ["}", "", "EVENTS = {"]
    out += [f'    "{n}": {camel(n)}Event,' for n in SPEC["events"]]
    out += ["}", "", "", "class Actions:", '    """What a bot can do anywhere."""'] + python_actions(False)
    # Long lines are broken the way everyone does it.
    done = []
    for l in out:
        m = re.match(r"^( *)([^()]*\()(.*)(\):?)$", l)
        if len(l) > 120 and m and "#" not in l:
            pad = m[1]
            done += [pad + m[2]] + [f"{pad}    {a.strip()}," for a in m[3].split(", ")] + [pad + m[4]]
        else:
            done.append(l)
    return "\n".join(done) + "\n\n\n"


# ---- JavaScript ----

TS = {
    "text": "string",
    "room": "Room",
    "number": "number",
    "time": "number",
    "yes": "boolean",
    "any": "unknown",
    "bytes": "Uint8Array",
}


def ts_type(k):
    t = TS.get(k.name, k.name)
    if k.list:
        return f"{t}[]"
    if k.map:
        return f"Record<string, {'any' if k.name == 'any' else t}>"
    return t


def ts_doc(text, indent):
    pad = " " * indent
    lines = wrap(text, indent + 7)
    if len(lines) == 1:
        return [f"{pad}/** {lines[0]} */"]
    return [f"{pad}/**"] + [f"{pad} * {l}" for l in lines] + [f"{pad} */"]


def js_actions(of_room):
    out = []
    for name, d in actions(of_room):
        need, rest = split(d)
        need = [n for n, _, _ in need if not of_room or n != "room"]
        args, inner = list(need), ["room: this"] * of_room + need
        if len(rest) == 1:
            n, k, _ = rest[0]
            start = {"yes": k.start or "false", "text": json.dumps(k.start)}[k.name] if k.start is not None else None
            args.append(f"{n} = {start}" if start else n)
            inner.append(n)
        elif rest:
            args.append("more = {}")
            inner.append("...more")
        body = f"{{ {', '.join(inner)} }}" if inner else "{}"
        gives = json.dumps(d.get("gives")) if d.get("gives") else "null"
        call = "this._bot._do" if of_room else "this._do"
        out += [""] * bool(out) + [f"  {lower_camel(name)}({', '.join(args)}) {{"]
        out += [f"    return {call}({json.dumps(name)}, {gives}, {body});", "  }"]
    return out


def js():
    out = [f"// {NOTE}", "", f"const VERSION = {SPEC['version']};", ""]
    shape = {}
    for part in ("types", "events"):
        for name, d in SPEC[part].items():
            special = {n: k.name for n, k, _ in fields(d) if k.name in ("room", "bytes") or k.name in SPEC["types"]}
            if special:
                shape[name] = special
    out += ["// Which parts of a message are more than plain values.", "const SHAPES = {"]
    for n, s in shape.items():
        out += [f"  {n}: {{ {', '.join(f'{k}: {json.dumps(v)}' for k, v in s.items())} }},"]
    out += ["};", "", "class RoomActions extends RoomBase {"] + js_actions(True)
    out += ["}", "", "class Actions {"] + js_actions(False)
    return "\n".join(out + ["}"]) + "\n\n"


def ts_actions(of_room):
    def arg(n, k):
        if n in ("person", "watch") and k.name == "text":
            return "string | Person"
        if n == "to" and k.list:
            return "(string | Person)[]"
        if n in ("message", "question", "reply_to") and k.name == "text":
            return "string | { id: string }"
        if n == "file":
            return "string | File"
        t = {"bytes": "Uint8Array", "text": "string"}.get(k.name, TS.get(k.name, k.name))
        return f"{t}[]" if k.list else t

    out = []
    for name, d in actions(of_room):
        need, rest = split(d)
        args = [f"{n}: {arg(n, k)}" for n, k, _ in need if not of_room or n != "room"]
        if len(rest) == 1:
            args.append(f"{rest[0][0]}?: {arg(*rest[0][:2])}")
        elif rest:
            pad = "\n    " if len(rest) > 3 else " "
            more = "".join(f"{pad}{n}?: {arg(n, k)};" for n, k, _ in rest)
            args.append("more?: {" + (f"{more}\n  }}" if len(rest) > 3 else f"{more[:-1]} }}"))
        gives = {"room": "Room", None: "void"}.get(d.get("gives"), "string")
        about = d["about"] + GIVES[d.get("gives")]
        out += [""] * bool(out) + ts_doc(about, 2) + [f"  {lower_camel(name)}({', '.join(args)}): Promise<{gives}>;"]
    return out


def ts():
    out = [f"// {NOTE}", "", "/** What a bot can do in a room. */", "export interface RoomActions extends RoomBase {"]
    out += ts_actions(True) + ["}", ""]
    for name, d in SPEC["types"].items():
        out += ts_doc(d["about"], 0) + [f"export interface {name}{' extends RoomActions' if name == 'Room' else ''} {{"]
        for n, k, about in fields(d):
            soft = name in ("Param", "Command") and not k.required
            out += ts_doc(about, 2) + [f"  {n}{'?' if k.optional or soft else ''}: {ts_type(k)};"]
        out += ["}", ""]
    for name, d in SPEC["events"].items():
        base = " extends Answerable" if name in ANSWERABLE else ""
        out += ts_doc(d["about"], 0) + [f"export interface {camel(name)}Event{base} {{"]
        for n, k, about in fields(d):
            out += ts_doc(about, 2) + [f"  {n}{'?' if k.optional else ''}: {ts_type(k)};"]
        out += ["}", ""]
    out += ["/** The events by the name that `bot.on` takes. */", "export interface Events {"]
    out += [f"  {n}: {camel(n)}Event;" for n in SPEC["events"]]
    out += ["}", "", "/** What a bot can do anywhere. */", "export declare class Actions {"] + ts_actions(False)
    return "\n".join(out + ["}"]) + "\n\n"


# ---- the guide ----


def guide():
    def kind(k):
        name = {"room": "room", "yes": "yes or no", "any": "any value"}.get(k.name, k.name)
        name = f"list of {name}" if k.list else "values by name" if k.map else name
        start = {"yes": {"true": "yes", None: "no"}}.get(k.name, {}).get(k.start, k.start)
        if k.name == "yes" and k.start is None:
            return name
        return f"{name}, or nothing" if k.optional else f"{name}, `{start}` by default" if start else name

    def table(d):
        if not d["fields"]:
            return []
        rows = [f"| `{n}` | {kind(k)} | {about} |" for n, k, about in fields(d)]
        return ["", "| Name | Kind | What it is |", "| --- | --- | --- |"] + rows

    out = [""]
    for title, about, part in (
        ("Events", "Functions for `bot.on` get one of these.", "events"),
        ("Actions", "Those with a `room` belong to a room, as in `room.say`. The others belong to `bot`.", "actions"),
        ("Types", "What events and actions are made of.", "types"),
    ):
        out += [f"### {title}", "", about, ""]
        for name, d in SPEC[part].items():
            if name in ("done", "ready", "suggest"):
                # The libraries take care of these.
                continue
            out += [f"**`{name}`** {d['about']}{GIVES[d.get('gives')]}"] + table(d) + [""]
    names = [l.split("\t")[0] for l in (HERE.parent / "apps/desktop/assets/icons.txt").read_text().splitlines()]
    out += ["### Icons", ""] + textwrap.wrap(", ".join(f"`{n}`" for n in names), 120, break_on_hyphens=False) + [""]
    return "\n".join(out) + "\n"


def between(path, text, mark, end=""):
    """Puts text between the two marks of a file that is otherwise written by hand."""
    s = path.read_text(encoding="utf-8")
    a, b = f"{mark} generated{end}\n", f"{mark} end of the generated part{end}\n"
    i, j = s.index(a) + len(a), s.index(b)
    return s[:i] + text + s[j:]


def main():
    files = {
        HERE.parent / "crates/warble-core/src/program/messages.rs": rust(),
        HERE / "rust/src/messages.rs": rust(),
        HERE / "python/warble.py": between(HERE / "python/warble.py", python(), "# ----"),
        HERE / "javascript/warble.js": between(HERE / "javascript/warble.js", js(), "// ----"),
        HERE / "javascript/warble.d.ts": between(HERE / "javascript/warble.d.ts", ts(), "// ----"),
        HERE / "AGENTS.md": between(HERE / "AGENTS.md", guide(), "<!--", " -->"),
    }
    # The examples have copies, so that a folder is all it takes to use one.
    for d in sorted((HERE / "examples").iterdir()):
        for name, to in COPIES.items():
            if (d / {"python": "bot.py", "javascript": "bot.js", "rust": "Cargo.toml"}[name.split("/")[0]]).exists():
                files[d / to] = files.get(HERE / name) or (HERE / name).read_text(encoding="utf-8")
    old = [p for p, s in files.items() if not p.exists() or p.read_text(encoding="utf-8") != s]
    if "--check" in sys.argv:
        for p in old:
            print(f"{p.relative_to(HERE.parent)} is out of date. Run python3 bots/generate.py")
        sys.exit(1 if old else 0)
    for p in old:
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(files[p], encoding="utf-8", newline="\n")
        print(p.relative_to(HERE.parent))


if __name__ == "__main__":
    main()
