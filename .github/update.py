#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Tries whether one version of Warble updates itself to another: `update.py <old download> <folder> <site>`.

The old one is what people download: an AppImage, an installer for Windows or a disk image for macOS. The folder has the
signed files of the new version, and the site what the website will say about updates. If the old one is of the new
version already, this only tries whether it can be installed, starts, looks for updates and trusts its own signed list. Nothing of this is on the web yet,
so the old version, which isn't changed in any way, reaches a web of this script's own. It takes OpenSSL, and on Linux a
screen, or `xvfb-run`.

On Windows and macOS it installs Warble for this user and makes the whole computer trust that web, so it only runs on
GitHub's machines there.
"""

import http.server
import json
import os
import re
import shutil
import signal
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HOSTS = ["github.com", "pjs.github.io"]
MINUTES = 6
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


def web(folder, files, site, version):
    """Starts a proxy that answers for those hosts by itself, and for no others."""
    tls = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    tls.load_cert_chain(folder / "web.pem", folder / "web.key")

    class Web(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_CONNECT(self):
            if self.path.split(":")[0] not in HOSTS:
                return self.send_error(403)
            self.send_response(200)
            self.end_headers()
            self.connection = tls.wrap_socket(self.connection, server_side=True)
            self.rfile, self.wfile = self.connection.makefile("rb"), self.connection.makefile("wb", 0)
            self.close_connection = False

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
            print(f"  it loads {name}", flush=True)
            self.send_response(200)
            self.send_header("Content-Length", str(file.stat().st_size))
            self.end_headers()
            with open(file, "rb") as f:
                shutil.copyfileobj(f, self.wfile)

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

    def stop(self):
        """Ends every copy that this test has started, also those that the update has."""
        mark = f"HOME={self.home}\0".encode()
        for p in Path("/proc").glob("[0-9]*"):
            try:
                if mark in (p / "environ").read_bytes():
                    os.kill(int(p.name), signal.SIGTERM)
            except (OSError, ValueError):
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
        # Otherwise a window would ask for a password.
        run("sudo", "security", "authorizationdb", "write", "com.apple.trust-settings.admin", "allow")
        run("sudo", "security", "add-trusted-cert", "-d", "-r", "trustRoot", "-k",
            "/Library/Keychains/System.keychain", folder / "ca.pem")

    def install(self, old):
        disk = self.folder / "disk"
        run("hdiutil", "attach", old, "-nobrowse", "-readonly", "-mountpoint", disk)
        run("ditto", disk / "Warble.app", "/Applications/Warble.app")
        run("hdiutil", "detach", disk, "-force")

    def stop(self):
        subprocess.run(["pkill", "-x", "Warble"])


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    if (WINDOWS or MAC) and "GITHUB_ACTIONS" not in os.environ:
        sys.exit("this would change what this computer trusts, so it only runs on GitHub's machines")
    old, files, site = (Path(a).resolve() for a in sys.argv[1:])
    version = re.search(r"^# version (.+)$", (files / "SHA256SUMS.txt").read_text(), re.M)[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as t:
        folder = Path(t).resolve()
        certificates(folder)
        port = web(folder, files, site, version)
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
            start = lambda: subprocess.Popen([here.app, "--quiet"], env=env, start_new_session=True)
            start()
            if not before.endswith(f" {version}"):
                wait_for("it has the new version", lambda: knows("ready"))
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
