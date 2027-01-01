# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Hands for an app on Linux: a line of JSON in, a line of JSON out. See `use.py`."""

import json
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

ROLES = {"button": ("push button", "button", "toggle button"), "field": ("entry", "text", "password text")}


def walk(n, deep=0):
    if n is None or deep > 60:
        return
    yield n
    try:
        count = n.get_child_count()
    except Exception:
        return
    for i in range(count):
        try:
            yield from walk(n.get_child_at_index(i), deep + 1)
        except Exception:
            continue


def everything(pid):
    desk = Atspi.get_desktop(0)
    for i in range(desk.get_child_count()):
        app = desk.get_child_at_index(i)
        if app is None or app.get_process_id() != pid:
            continue
        for n in walk(app):
            try:
                yield n, n.get_name() or "", n.get_role_name()
            except Exception:
                continue


def window(pid, front=False):
    ids = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(pid)], capture_output=True, text=True).stdout.split()
    if ids and front:
        subprocess.run(["xdotool", "windowactivate", "--sync", ids[-1]], capture_output=True, timeout=5)
    return ids


def do(c):
    what, pid = c["do"], c.get("pid")
    if what == "tree":
        return {"tree": [f"{r}: {n[:100]}" for _, n, r in everything(pid) if n]}
    if what in ("has", "press"):
        roles = ROLES.get(c.get("role"))
        for n, name, role in everything(pid):
            if (name == c["name"] or c.get("part") and c["name"] in name) and (not roles or role in roles):
                if what == "press":
                    if c.get("role") == "field":
                        return {"ok": bool(n.get_component_iface().grab_focus())}
                    return {"ok": bool(n.get_action_iface().do_action(0))}
                return {"ok": True}
        return {"ok": False}
    if what == "window":
        return {"ok": bool(window(pid))}
    if what == "front":
        return {"ok": bool(window(pid, True))}
    if what == "type":
        if c["text"].isascii():
            subprocess.run(["xdotool", "type", "--delay", "8", c["text"]], check=True)
        else:
            # The layout here has no keys for these, and what xdotool does about that gets some of them lost.
            subprocess.run(["xclip", "-selection", "clipboard"], input=c["text"], text=True, check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            subprocess.run(["xdotool", "key", "ctrl+v"], check=True)
    elif what == "key":
        names = {"cmd": "ctrl", "enter": "Return", "escape": "Escape", ",": "comma"}
        subprocess.run(["xdotool", "key", "+".join(names.get(k, k) for k in c["keys"].split("+"))], check=True)
    elif what == "shot":
        subprocess.run(["import", "-window", "root", c["path"]], check=True)
    elif what == "elsewhere":
        # Something that isn't Warble, as a game would be.
        if not subprocess.run(["xdotool", "search", "--name", "^elsewhere$"], capture_output=True).stdout:
            subprocess.Popen(["xterm", "-T", "elsewhere"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(1)
        subprocess.run(["xdotool", "search", "--name", "^elsewhere$", "windowactivate", "--sync"], check=True, timeout=5)
    elif what == "clip":
        r = subprocess.run(["timeout", "3", "xclip", "-o", "-selection", "clipboard"], capture_output=True, text=True)
        return {"text": r.stdout}
    else:
        return {"error": f"there is no {what}"}
    return {"ok": True}


Atspi.init()
Atspi.set_timeout(3000, 5000)
for line in sys.stdin:
    began = time.time()
    try:
        answer = do(json.loads(line))
    except Exception as e:
        answer = {"error": f"{type(e).__name__}: {e}"}
    print(json.dumps(answer | {"ms": round((time.time() - began) * 1000)}), flush=True)
