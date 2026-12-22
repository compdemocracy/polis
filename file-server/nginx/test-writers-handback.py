#!/usr/bin/env python3
"""Live nginx hand-back test for the dedicated writers' upstream (polis-api-writers:5103).

Builds (or reuses NGINX_TEST_IMAGE) file-server/nginx.Dockerfile, starts stub
server:5000, client-participation-alpha:4321, polis-api:5100 and
polis-api-writers:5103 containers with RUST_API_ROUTES=pca2,postVotes,postComments,
and verifies:
  1. Reads (GET /api/v3/math/pca2) route to polis-api:5100 while writes
     (POST /api/v3/votes, POST /api/v3/comments) route to polis-api-writers:5103.
  2. Explicit 502 hand-back with X-Polis-Vote-Dispatch / X-Polis-Comment-Dispatch:
     marked not-started refusals return to Node while unmarked vote 502 stays final.
  3. With polis-api-writers stopped/down, reads continue on polis-api:5100 while
     POST /api/v3/votes and POST /api/v3/comments both hand back cleanly to Node
     (server:5000) with exact body bytes, and GET on both paths goes straight to Node.
"""
import http.client
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[2]

NODE_STUB = r"""from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def _reply(self, method):
        n = int(self.headers.get("Content-Length", "0") or "0")
        body = self.rfile.read(n) if n else b""
        payload = f"node:{method}:{self.path}:".encode() + body
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def do_GET(self): self._reply("GET")
    def do_POST(self): self._reply("POST")
    def log_message(self, *args): pass
ThreadingHTTPServer(("0.0.0.0", 5000), H).serve_forever()
"""

READS_STUB = r"""from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def _reply(self, method):
        n = int(self.headers.get("Content-Length", "0") or "0")
        body = self.rfile.read(n) if n else b""
        payload = f"reads:{method}:{self.path}:".encode() + body
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def do_GET(self): self._reply("GET")
    def do_POST(self): self._reply("POST")
    def log_message(self, *args): pass
ThreadingHTTPServer(("0.0.0.0", 5100), H).serve_forever()
"""

WRITERS_STUB = r"""from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0") or "0")
        body = self.rfile.read(n) if n else b""
        if self.path in ("/_polis/v1/votes/classify", "/_polis/v1/comments/classify"):
            import hashlib
            comment = "/comments/" in self.path
            answer = b"yes-v1 " + hashlib.sha256(body + (b"0"*64 if comment else b"")).hexdigest().encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(answer)))
            self.send_header("X-Polis-Comment-Writer-Gen" if comment else "X-Polis-Vote-Writer-Gen", "0" * 64)
            self.end_headers()
            self.wfile.write(answer)
            return
        if self.headers.get("Content-Type") in ("application/vnd.polis.vote-envelope+http", "application/vnd.polis.comment-envelope+http"):
            body = body.split(b"\r\n\r\n", 1)[1]
        if b'"handback":true' in body:
            hdr = "X-Polis-Vote-Dispatch" if self.path == "/api/v3/votes" else "X-Polis-Comment-Dispatch"
            self.send_response(502)
            self.send_header(hdr, "not-started")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if b'"unmarked":true' in body:
            self.send_response(502)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        payload = f"writers:{self.path}:".encode() + body
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"ok")
    def log_message(self, *args): pass
ThreadingHTTPServer(("0.0.0.0", 5103), H).serve_forever()
"""

CPA_STUB = r"""from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.send_header("Content-Length", "3"); self.end_headers(); self.wfile.write(b"cpa")
    def log_message(self, *args): pass
ThreadingHTTPServer(("0.0.0.0", 4321), H).serve_forever()
"""


def run(cmd, *, check=True):
    return subprocess.run(cmd, check=check, capture_output=True, text=True)


def request(port, method, path, body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    headers = {"Content-Type": "application/json"} if body is not None else {}
    try:
        conn.request(method, path, body=body, headers=headers)
        resp = conn.getresponse()
        return resp.status, resp.read().decode("utf-8", errors="replace")
    finally:
        conn.close()


def main():
    project = os.environ.get("WRITERS_HANDBACK_PROJECT") or f"writershb-{os.getpid()}-{random.randint(1000, 9999)}"
    py_image = os.environ.get("WRITERS_HANDBACK_PY_IMAGE", "python:3.12-alpine")
    nginx_image = os.environ.get("NGINX_TEST_IMAGE")
    own_image = nginx_image is None
    if own_image:
        nginx_image = f"{project}-nginx:local"

    with tempfile.TemporaryDirectory(prefix="writers-handback-") as tmp:
        compose_file = Path(tmp) / "compose.json"
        compose = ["docker", "compose", "-p", project, "-f", str(compose_file)]

        def py_svc(script):
            return {"image": py_image, "entrypoint": ["python3", "-u", "-c", script]}

        proxy = {
            "image": nginx_image,
            "depends_on": ["server", "client-participation-alpha", "polis-api"],
            "environment": {
                "POLIS_API_POST_COMMENTS_CONVERSATIONS": "2demo1,2demo2",
                "POLIS_API_POST_VOTES_CONVERSATIONS": "2ready,2demo1,2demo2",
                "RUST_API_ROUTES": "pca2,postVotes,postComments",
                "API_SERVER_PORT": "5000",
                "STATIC_FILES_PORT": "8080",
            },
            "ports": ["127.0.0.1::80"],
        }
        if own_image:
            proxy["build"] = {
                "context": str(ROOT / "file-server"),
                "dockerfile": "nginx.Dockerfile",
            }
        compose_file.write_text(json.dumps({
            "services": {
                "server": py_svc(NODE_STUB),
                "client-participation-alpha": py_svc(CPA_STUB),
                "polis-api": py_svc(READS_STUB),
                "polis-api-writers": py_svc(WRITERS_STUB),
                "nginx-proxy": proxy,
            }
        }))

        try:
            if own_image:
                run([*compose, "build", "nginx-proxy"])
            run([*compose, "up", "-d", "server", "client-participation-alpha",
                 "polis-api", "polis-api-writers", "nginx-proxy"])
            port = int(run([*compose, "port", "nginx-proxy", "80"]).stdout.strip().rsplit(":", 1)[1])

            vote_probe = '{"conversation_id":"2ready","tid":0,"vote":0}'
            for _ in range(80):
                try:
                    st1, b1 = request(port, "GET", "/api/v3/math/pca2")
                    st2, b2 = request(port, "POST", "/api/v3/votes", vote_probe)
                    st3, b3 = request(port, "GET", "/api/v3/votes")
                    if (
                        st1 == 200 and b1.startswith("reads:")
                        and st2 == 200 and b2.startswith("writers:")
                        and st3 == 200 and b3.startswith("node:")
                    ):
                        break
                except OSError:
                    pass
                time.sleep(0.1)
            else:
                raise AssertionError("nginx-proxy and stub upstreams did not become ready")

            vote_body = '{"conversation_id":"2demo1","tid":0,"vote":0}'
            comment_body = '{"conversation_id":"2demo1","txt":"hello"}'
            vote_hb = '{"conversation_id":"2demo2","tid":0,"vote":0,"handback":true}'
            comment_hb = '{"conversation_id":"2demo2","txt":"hello","handback":true}'

            # 1. With polis-api-writers up: reads -> polis-api:5100, writes -> polis-api-writers:5103.
            assert request(port, "GET", "/api/v3/math/pca2") == (200, "reads:GET:/api/v3/math/pca2:")
            assert request(port, "POST", "/api/v3/votes", vote_body) == (200, f"writers:/api/v3/votes:{vote_body}")
            assert request(port, "POST", "/api/v3/comments", comment_body) == (
                200, f"writers:/api/v3/comments:{comment_body}"
            )
            print("ok 1 reads route to polis-api:5100 and writes route to polis-api-writers:5103", flush=True)

            # 2. Explicit not-started 502 from polis-api-writers hands back votes and comments;
            #    an unmarked 502 on a vote write stays 502 and is never replayed to Node.
            got_vhb = request(port, "POST", "/api/v3/votes", vote_hb)
            assert got_vhb == (200, f"node:POST:/api/v3/votes:{vote_hb}"), got_vhb
            vote_unmarked = '{"conversation_id":"2demo2","tid":0,"vote":0,"unmarked":true}'
            got_vunm = request(port, "POST", "/api/v3/votes", vote_unmarked)
            assert got_vunm[0] == 502, got_vunm
            got_chb = request(port, "POST", "/api/v3/comments", comment_hb)
            assert got_chb == (200, f"node:POST:/api/v3/comments:{comment_hb}"), got_chb
            print("ok 2 explicit not-started 502 hands back both writers; unmarked vote 502 is final", flush=True)

            # 3. With polis-api-writers stopped/down: reads stay on polis-api:5100 and both writes
            #    hand back cleanly to Node (server:5000) with exact body bytes preserved.
            run([*compose, "stop", "polis-api-writers"])
            run([*compose, "rm", "-f", "polis-api-writers"])

            assert request(port, "GET", "/api/v3/math/pca2") == (200, "reads:GET:/api/v3/math/pca2:")
            assert request(port, "POST", "/api/v3/votes", vote_body) == (200, f"node:POST:/api/v3/votes:{vote_body}")
            assert request(port, "POST", "/api/v3/comments", comment_body) == (
                200, f"node:POST:/api/v3/comments:{comment_body}"
            )
            assert request(port, "GET", "/api/v3/votes") == (200, "node:GET:/api/v3/votes:")
            assert request(port, "GET", "/api/v3/comments") == (200, "node:GET:/api/v3/comments:")
            print("ok 3 with polis-api-writers down, postVotes and postComments hand back cleanly to Node", flush=True)
        finally:
            run([*compose, "down", "-v", "--remove-orphans"], check=False)
            if own_image:
                run(["docker", "image", "rm", "-f", nginx_image], check=False)


if __name__ == "__main__":
    main()
