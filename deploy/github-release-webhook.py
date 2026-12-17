#!/usr/bin/env python3
"""Receive a GitHub release webhook and update the PingoraOS binary.

Stdlib only. Intended to run as a small systemd service on the control plane,
reachable through the proxy or a private tunnel. It verifies the GitHub HMAC
signature, ignores anything except a published `v*` release, and runs the
update script with `TAG` set to the released tag.

Environment (see /etc/pingora-proxy/webhook.env):

  GITHUB_WEBHOOK_SECRET  shared secret configured in GitHub (required)
  WEBHOOK_HOST           listen address, default 127.0.0.1
  WEBHOOK_PORT           listen port, default 8099
  WEBHOOK_PATH           accepted path, default /webhook/github
  UPDATE_SCRIPT          update command, default /usr/local/sbin/pingora-update
  UPDATE_LOCK            lock file, default /run/pingora-update.lock
"""

import hashlib
import hmac
import json
import os
import re
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HOST = os.environ.get("WEBHOOK_HOST", "127.0.0.1")
PORT = int(os.environ.get("WEBHOOK_PORT", "8099"))
PATH = os.environ.get("WEBHOOK_PATH", "/webhook/github")
SECRET = os.environ.get("GITHUB_WEBHOOK_SECRET", "")
UPDATE_SCRIPT = os.environ.get("UPDATE_SCRIPT", "/usr/local/sbin/pingora-update")
UPDATE_LOCK = os.environ.get("UPDATE_LOCK", "/run/pingora-update.lock")
TAG_RE = re.compile(r"^v\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$")
MAX_BODY = 1 << 20


def log(msg):
    print(msg, flush=True)


def verify_signature(body, header):
    if not SECRET:
        return False
    if not header or not header.startswith("sha256="):
        return False
    expected = "sha256=" + hmac.new(SECRET.encode(), body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, header)


def run_update(tag, lock_fd):
    try:
        env = os.environ.copy()
        env["TAG"] = tag
        log(f"update start: TAG={tag}")
        result = subprocess.run([UPDATE_SCRIPT], env=env, check=False)
        log(f"update finished: TAG={tag} exit={result.returncode}")
    except Exception as exc:  # noqa: BLE001 - keep the service alive
        log(f"update error: {exc}")
    finally:
        try:
            os.close(lock_fd)
        except OSError:
            pass


class Handler(BaseHTTPRequestHandler):
    server_version = "pingora-release-webhook"

    def log_message(self, fmt, *args):
        log("%s %s" % (self.address_string(), fmt % args))

    def reply(self, status, payload):
        data = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/healthz":
            self.reply(200, {"ok": True})
        else:
            self.reply(404, {"error": "not found"})

    def do_POST(self):
        if self.path != PATH:
            self.reply(404, {"error": "not found"})
            return

        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = -1
        if length < 0 or length > MAX_BODY:
            self.reply(413, {"error": "bad length"})
            return

        body = self.rfile.read(length)
        if not verify_signature(body, self.headers.get("X-Hub-Signature-256")):
            log("rejected: bad signature")
            self.reply(401, {"error": "bad signature"})
            return

        if self.headers.get("X-GitHub-Event", "") != "release":
            self.reply(202, {"ok": True, "ignored": "not a release event"})
            return

        try:
            payload = json.loads(body)
        except ValueError:
            self.reply(400, {"error": "invalid json"})
            return

        action = payload.get("action")
        tag = (payload.get("release") or {}).get("tag_name", "")
        if action != "published" or not TAG_RE.match(tag):
            self.reply(202, {"ok": True, "ignored": "not a published v* release"})
            return

        try:
            lock_fd = os.open(UPDATE_LOCK, os.O_CREAT | os.O_RDWR, 0o600)
            import fcntl

            try:
                fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                os.close(lock_fd)
                log(f"rejected: update already running (TAG={tag})")
                self.reply(409, {"error": "update already running"})
                return
        except OSError as exc:
            log(f"lock error: {exc}")
            self.reply(500, {"error": "cannot lock update"})
            return

        threading.Thread(target=run_update, args=(tag, lock_fd), daemon=True).start()
        log(f"accepted: TAG={tag}")
        self.reply(202, {"ok": True, "tag": tag})


def main():
    if not SECRET:
        print("GITHUB_WEBHOOK_SECRET is required", file=sys.stderr)
        return 1
    server = ThreadingHTTPServer((HOST, PORT), Handler)
    log(f"listening on {HOST}:{PORT}{PATH}")
    server.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
