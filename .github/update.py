#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

"""Tries whether a version that people have updates itself to a new one: `update.py <old AppImage> <folder> <news>`.

The folder has the signed files of the new version, and the news is the signed text that the website will have. Nothing
of this is on the web yet, so the old version, which isn't changed in any way, reaches a web of this script's own. It
runs on Linux with a screen, or `xvfb-run`.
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


def certificates(folder):
    """An authority that only this test trusts, and a certificate for those hosts."""

    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, cwd=folder, capture_output=True)

    names = ",".join(f"DNS:{h}" for h in HOSTS)
    (folder / "names").write_text(f"subjectAltName={names}\nbasicConstraints=CA:FALSE\n")
    new = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-noenc"]
    openssl("req", "-x509", *new, "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Test")
    openssl("req", *new, "-keyout", "web.key", "-out", "web.csr", "-subj", "/CN=web")
    openssl("x509", "-req", "-in", "web.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-out", "web.pem", "-days", "2",
            "-extfile", "names")


def web(folder, files, news, version):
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
            if self.path == "/warble/updates/stable.txt":
                file = news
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


def stop(home):
    """Ends every copy that this test has started, also those that the installer has."""
    mark = f"HOME={home}\0".encode()
    for p in Path("/proc").glob("[0-9]*"):
        try:
            if mark in (p / "environ").read_bytes():
                os.kill(int(p.name), signal.SIGTERM)
        except (OSError, ValueError):
            pass


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    old, files, news = (Path(a).resolve() for a in sys.argv[1:])
    version = re.search(r"^# version (.+)$", (files / "SHA256SUMS.txt").read_text(), re.M)[1]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as t:
        folder, home = Path(t), Path(t, "home")
        home.mkdir()
        certificates(folder)
        port = web(folder, files, news, version)
        app = home / "Warble.AppImage"
        shutil.copy(old, app)
        app.chmod(0o755)
        kept = {k: v for k, v in os.environ.items() if not re.match(r"(?i)xdg_|.*_proxy$", k)}
        env = {**kept, "HOME": str(home), "HTTPS_PROXY": f"http://127.0.0.1:{port}", "SSL_CERT_FILE": f"{t}/ca.pem"}
        says = lambda: subprocess.run([app, "--version"], env=env, capture_output=True, text=True).stdout.strip()
        before = says()
        print(f"{before} has to become {version}")
        state = home / ".local/share/warble/updates.json"
        notebook = state.with_name("warble.log")
        try:
            run = lambda: subprocess.Popen([app, "--quiet"], env=env, start_new_session=True)
            run()
            wait_for("it has the new version", lambda: state.exists() and json.loads(state.read_text())["ready"])
            stop(home)
            time.sleep(5)
            run()
            wait_for("it has installed it", lambda: says().endswith(f" {version}"))
            wait_for("the new version runs", lambda: json.loads(state.read_text())["own"])
        except SystemExit:
            print(notebook.read_text() if notebook.exists() else "it wrote nothing down")
            raise
        finally:
            stop(home)
    print(f"{before} has become {version}")


if __name__ == "__main__":
    main()
