#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Tries whether one version of Warble updates itself to another: `update.py <old download> <folder> <site> [public]`.

The old one is what people download: an AppImage, an installer for Windows or a disk image for macOS. The folder has the
signed files of the new version, and the site what the website will say about updates. If the old one is of the new
version already, this only tries whether it can be installed, starts, looks for updates and trusts its own signed list.

Until it is set up, Warble contacts nobody. So this first tries whether that is true, and then sets it up as a new person.

The old version isn't changed in any way, and loads the new one by itself as it does for everyone. Nothing of this is on the
web yet, so it reaches a web of this script's own. That one cuts the download off twice. With `public`, the files are at
GitHub already, and only the website doesn't name them yet. Then they come from there.

It takes OpenSSL, and on Linux a screen, or `xvfb-run`.

On Windows and macOS it installs Warble for this user and makes the whole computer trust that web, so it only runs on
GitHub's machines there.
"""

import http.server
import json
import os
import re
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

WEBSITE, FILES = "pjs.github.io", "github.com"
HOSTS = [FILES, WEBSITE]
MINUTES = 6
# It would look for updates after 15 seconds.
SILENT = 40
WINDOWS, MAC = sys.platform == "win32", sys.platform == "darwin"


def run(*command, **more):
    print("+", *command, flush=True)
    return subprocess.run([str(c) for c in command], check=True, **more)


def certificates(folder):
    """An authority that only this test trusts, and a certificate for those hosts."""

    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=folder, capture_output=True)

    def extensions(name, *lines):
        (folder / name).write_text("\n".join(["[req]", "distinguished_name=dn", "[dn]", "[more]", *lines]) + "\n")
        return ["-extensions", "more"]

    names = ",".join(f"DNS:{h}" for h in HOSTS)
    new = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-noenc"]
    of = extensions("ca.cnf", "basicConstraints=critical,CA:TRUE", "keyUsage=critical,keyCertSign",
                    "subjectKeyIdentifier=hash")
    openssl("req", "-x509", *new, "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Warble Test",
            "-config", "ca.cnf", *of)
    openssl("req", *new, "-keyout", "web.key", "-out", "web.csr", "-subj", "/CN=web", "-config", "ca.cnf")
    of = extensions("web.cnf", f"subjectAltName={names}", "basicConstraints=CA:FALSE", "extendedKeyUsage=serverAuth",
                    "authorityKeyIdentifier=keyid")
    openssl("x509", "-req", "-in", "web.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", "web.pem",
            "-days", "2", "-extfile", "web.cnf", *of)


class Package:
    """How the package of the new version is sent: each way in which a download may have to go on comes once."""

    def __init__(self):
        # Where each request wanted to begin.
        self.asked = []
        self.half = threading.Event()
        self.ended = threading.Event()

    def send(self, web, file):
        size, have = file.stat().st_size, 0
        if wants := re.fullmatch(r"bytes=(\d+)-", web.headers.get("Range", "")):
            have = int(wants[1])
        self.asked.append(have)
        turn = len(self.asked)
        print(f"  request {turn} for {file.name}, from byte {have} of {size}", flush=True)
        if turn == 1:
            # It stands still, until Warble is ended in the middle of it.
            web.send_file(file, 0, size * 3 // 10)
            self.half.set()
            self.ended.wait()
            web.cut()
        elif turn == 2:
            # The rest was asked for, but some servers send everything again. Then the line is cut.
            web.send_file(file, 0, size * 6 // 10)
            web.cut()
        else:
            web.send_file(file, have, size)

    def check(self):
        if len(self.asked) < 3 or self.asked[0] != 0 or 0 in self.asked[1:3]:
            sys.exit(f"it didn't go on with what it had: it asked from {self.asked}")


def web(folder, files, site, version, package, public, asked):
    """Starts a proxy that answers for those hosts by itself, and notes which ones were asked for. If the files are public, it only answers for the website, and
    passes on what goes to GitHub."""
    tls = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    tls.load_cert_chain(folder / "web.pem", folder / "web.key")

    class Web(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_CONNECT(self):
            host = self.path.split(":")[0]
            asked.append(host)
            if public and (host == FILES or host.endswith(".githubusercontent.com")):
                return self.pass_on(host)
            if host not in HOSTS:
                return self.send_error(403)
            self.send_response(200)
            self.end_headers()
            self.connection = tls.wrap_socket(self.connection, server_side=True)
            self.rfile, self.wfile = self.connection.makefile("rb"), self.connection.makefile("wb", 0)
            self.close_connection = False

        def pass_on(self, host):
            self.close_connection = True
            try:
                there = socket.create_connection((host, 443), timeout=60)
            except OSError:
                return self.send_error(502)
            print(f"  it reaches {host}", flush=True)
            there.settimeout(None)
            self.send_response(200)
            self.end_headers()

            def copy(a, b):
                try:
                    while part := a.recv(1 << 16):
                        b.sendall(part)
                    b.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

            back = threading.Thread(target=copy, args=(there, self.connection), daemon=True)
            back.start()
            copy(self.connection, there)
            back.join()
            there.close()

        def do_GET(self):
            name = self.path.rsplit("/", 1)[1]
            if self.path == f"/warble/updates/{name}":
                file = site / "updates" / name
            elif self.path == f"/pjs/warble/releases/download/v{version}/{name}":
                file = files / name
            else:
                file = Path("nowhere")
            if not file.is_file():
                return self.send_error(404)
            if name.endswith(".nupkg"):
                return package.send(self, file)
            print(f"  it loads {name}", flush=True)
            self.send_file(file, 0, file.stat().st_size)

        def send_file(self, file, start, end):
            """Promises everything from the start on, and sends what comes before the end."""
            size = file.stat().st_size
            self.send_response(206 if start else 200)
            if start:
                self.send_header("Content-Range", f"bytes {start}-{size - 1}/{size}")
            self.send_header("Content-Length", str(size - start))
            self.end_headers()
            with open(file, "rb") as f:
                f.seek(start)
                while start < end and (part := f.read(min(1 << 16, end - start))):
                    self.wfile.write(part)
                    start += len(part)

        def cut(self):
            self.close_connection = True
            try:
                self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Web)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_port


def wait_for(what, found):
    print(f"waiting until {what}", flush=True)
    end = time.monotonic() + MINUTES * 60
    while time.monotonic() < end:
        if found():
            return
        time.sleep(1)
    sys.exit(f"it took more than {MINUTES} minutes until {what}")


def silent(here, asked):
    end = time.monotonic() + SILENT
    while time.monotonic() < end:
        if found := [*asked, *here.sockets()]:
            sys.exit(f"it isn't set up, and contacts somebody: {found}")
        time.sleep(0.2)
    if not (here.data / "warble.db").exists():
        sys.exit("it didn't even start")


class Linux:
    """Everything is in a folder of its own, so this can run on any computer."""

    def __init__(self, folder):
        self.home = folder / "home"
        self.home.mkdir()
        self.app = self.home / "Warble.AppImage"
        self.console = self.app
        self.data = self.home / ".local/share/warble"
        self.env = {"HOME": str(self.home), "SSL_CERT_FILE": str(folder / "ca.pem")}

    def install(self, old):
        shutil.copy(old, self.app)
        self.app.chmod(0o755)

    def own(self):
        """Every copy that this test has started, also those that the update has."""
        mark = f"HOME={self.home}\0".encode()
        for p in Path("/proc").glob("[0-9]*"):
            try:
                if mark in (p / "environ").read_bytes():
                    yield p
            except OSError:
                pass

    def sockets(self):
        """What it has open to the network, also what goes past the proxy."""
        # Without IPv6, two of these aren't there.
        kinds = [k for name in ["tcp", "tcp6", "udp", "udp6"] if (k := Path("/proc/net", name)).exists()]
        lines = [line.split() for k in kinds for line in k.read_text().splitlines()[1:]]
        open_ones = {f"socket:[{line[9]}]": f"{line[1]} to {line[2]}" for line in lines}
        for p in self.own():
            try:
                for f in (p / "fd").iterdir():
                    if there := open_ones.get(os.readlink(f)):
                        yield there
            except OSError:
                pass

    def stop(self):
        for p in self.own():
            try:
                os.kill(int(p.name), signal.SIGTERM)
            except OSError:
                pass


class Windows:
    def __init__(self, folder):
        local = Path(os.environ["LOCALAPPDATA"])
        self.app = local / "io.github.pjs.warble/current/Warble.exe"
        # This one has something to write to.
        self.console = self.app.with_name("warble.com")
        self.data = local / "Warble"
        self.env = {}
        run("certutil", "-addstore", "Root", folder / "ca.pem")

    def sockets(self):
        return []

    def install(self, old):
        run(old, "--silent")

    def stop(self):
        subprocess.run(["taskkill", "/f", "/im", "Warble.exe"], capture_output=True)


class Mac:
    def __init__(self, folder):
        self.folder = folder
        self.app = Path("/Applications/Warble.app/Contents/MacOS/Warble")
        self.console = self.app
        self.data = Path.home() / "Library/Application Support/Warble"
        self.env = {}
        run("sudo", "security", "add-trusted-cert", "-d", "-r", "trustRoot", "-k",
            "/Library/Keychains/System.keychain", folder / "ca.pem")

    def sockets(self):
        return []

    def install(self, old):
        disk = self.folder / "disk"
        run("hdiutil", "attach", old, "-nobrowse", "-readonly", "-mountpoint", disk)
        run("ditto", disk / "Warble.app", "/Applications/Warble.app")
        run("hdiutil", "detach", disk, "-force")

    def stop(self):
        subprocess.run(["pkill", "-x", "Warble"])


def main():
    public = sys.argv[4:] == ["public"]
    if len(sys.argv) != 4 + public:
        sys.exit(__doc__)
    if (WINDOWS or MAC) and "GITHUB_ACTIONS" not in os.environ:
        sys.exit("this would change what this computer trusts, so it only runs on GitHub's machines")
    old, files, site = (Path(a).resolve() for a in sys.argv[1:4])
    version = re.search(r"^# version (.+)$", (files / "SHA256SUMS.txt").read_text(), re.M)[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as t:
        folder = Path(t).resolve()
        certificates(folder)
        package = Package()
        asked = []
        port = web(folder, files, site, version, package, public, asked)
        here = (Windows if WINDOWS else Mac if MAC else Linux)(folder)
        if here.app.exists() or here.data.exists():
            sys.exit("there is a Warble on this computer already")
        here.install(old)
        kept = {k: v for k, v in os.environ.items() if not re.match(r"(?i)xdg_|.*_proxy$", k)}
        env = {**kept, "HTTPS_PROXY": f"http://127.0.0.1:{port}", **here.env}

        def says():
            # While it is being replaced, there may be none for a moment.
            try:
                r = subprocess.run([here.console, "--version"], env=env, capture_output=True, text=True, timeout=60)
                return r.stdout.strip()
            except (OSError, subprocess.TimeoutExpired):
                return ""

        before = says()
        if not before:
            sys.exit("the old one doesn't start")
        print(f"{before} is installed")
        state, notebook = here.data / "updates.json", here.data / "warble.log"

        def knows(name):
            try:
                return json.loads(state.read_text())[name]
            except (OSError, ValueError):
                return None

        try:
            def start(*more):
                subprocess.Popen([here.app, "--quiet", *more], env=env, start_new_session=True)

            if not public:
                start()
                print(f"waiting for {SILENT} seconds, in which it contacts nobody", flush=True)
                silent(here, asked)
                here.stop()
                time.sleep(5)
            # Later starts find that somebody is there.
            start("--set-up", "Test")
            if not before.endswith(f" {version}"):
                if not public:
                    wait_for("it has a part of the new version", package.half.is_set)
                    time.sleep(5)
                    here.stop()
                    time.sleep(5)
                    package.ended.set()
                    # Warble takes the two that were stopped here for starts that came to nothing. It would load and install
                    # the new version before anything else then, and be stopped in the middle of that. This is to try what it
                    # does for everyone.
                    (here.data / "unsettled").unlink(missing_ok=True)
                    start()
                wait_for("it has the new version", lambda: knows("ready"))
                if not public:
                    package.check()
                here.stop()
                time.sleep(5)
                start()
                wait_for("it has installed it", lambda: says().endswith(f" {version}"))
            # It only has this once it has looked for updates by itself and trusts the list of its own version. So it can
            # also find the next one.
            wait_for(f"{version} runs and looks for updates", lambda: knows("own"))
        except SystemExit:
            print(notebook.read_text(errors="replace") if notebook.exists() else "it wrote nothing down")
            raise
        finally:
            here.stop()
    print(f"{before} was installed, and {version} runs")


if __name__ == "__main__":
    main()
