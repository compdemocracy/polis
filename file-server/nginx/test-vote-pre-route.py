#!/usr/bin/env python3
'''Live nginx pre-routing test for POST /api/v3/votes.

Builds (or reuses NGINX_TEST_IMAGE) file-server/nginx.Dockerfile and runs the
real rendered nginx configuration with POLIS_API_POST_VOTES_CONVERSATIONS set
against local loopback stubs inside one container network namespace, verifying:
  1. All eight failure-hop cases (down, marked, close, 502, 500, 202, big
     [10,000 B], stall) across three caller classes:
       - valid listed member (preserves exact no-replay rule),
       - valid unlisted member (200 from Node, 0 writer calls in all 8 cases),
       - valid tokenless first-contact on a listed conversation with
         first_contact=0 (200 from Node, 0 writer calls in all 8 cases).
  2. First-contact enabled (POLIS_API_POST_VOTES_FIRST_CONTACT=1), empty
     conversation list (mode none), and renderer input refusals.
  3. Parser, header, and credential edge cases (duplicate JSON keys, unicode
     escapes, ASCII space trimming, invalid UTF-8 raw-byte preservation,
     non-JSON/duplicate Content-Type, unknown keys, query strings,
     Content-Encoding, chunked Transfer-Encoding, 9,999-byte boundary,
     cookie-only vs Bearer vs duplicate Authorization, xid with identity_no_write
     on/off, split TCP bodies).
  4. Optional --bench [N] latency measurement (direct proxy_pass vs pre-routed
     listed vs pre-routed unlisted, reporting p50/p95/p99 in milliseconds).
'''
import argparse
import os
from pathlib import Path
import random
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]

DRIVER = r'''
import http.client
import http.server
import os
import socket
import statistics
import sys
import threading
import time

MODE_BENCH = int(os.environ.get("PRE_ROUTE_BENCH_N", "0"))
PORT_PROXY = 80
PORT_NODE = 5000
PORT_WRITER = 5103
PORT_CPA = 4321
PORT_DIRECT = 8081

writer_case = "200"
node_calls = []
writer_calls = []
writer_server = None


class StubHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _read_body(self):
        te = self.headers.get("Transfer-Encoding", "")
        if "chunked" in te.lower():
            out = bytearray()
            while True:
                line = self.rfile.readline()
                size = int(line.strip().split(b";", 1)[0], 16)
                if size == 0:
                    self.rfile.readline()
                    break
                out.extend(self.rfile.read(size))
                self.rfile.readline()
            return bytes(out)
        n = int(self.headers.get("Content-Length", "0") or "0")
        return self.rfile.read(n) if n else b""

    def do_GET(self):
        payload = b"ok"
        self.send_response(200)
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self):
        body = self._read_body()
        port = self.server.server_port
        if port == PORT_NODE:
            node_calls.append(body)
            self.send_response(200)
            self.send_header("X-Target", "node")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
            return
        writer_calls.append(body)
        c = writer_case
        if c == "close":
            return
        if c == "stall":
            time.sleep(10.5)
            return
        if c == "marked":
            self.send_response(502)
            self.send_header("X-Polis-Vote-Dispatch", "not-started")
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            return
        code = int(c)
        self.send_response(code)
        self.send_header("X-Target", "writer")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)


class ReusableServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True


def start_server(port):
    srv = ReusableServer(("127.0.0.1", port), StubHandler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv


def send_raw(port, method, path, header_lines, body=b"", split=False, timeout=14.0):
    head = (
        f"{method} {path} HTTP/1.1\r\n"
        f"Host: localhost\r\n"
        f"Connection: close\r\n"
        + "".join(f"{h}\r\n" for h in header_lines)
        + "\r\n"
    ).encode("latin-1")
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        if split and len(body) >= 2:
            mid = len(body) // 2
            sock.sendall(head + body[:mid])
            time.sleep(0.15)
            sock.sendall(body[mid:])
        else:
            sock.sendall(head + body)
        resp = http.client.HTTPResponse(sock, method=method)
        resp.begin()
        data = resp.read()
        return resp.status, resp.getheader("X-Target"), data


def post_vote(body, *, headers=None, path="/api/v3/votes", port=PORT_PROXY, split=False, timeout=14.0):
    hdrs = list(headers) if headers is not None else [
        "Content-Type: application/json",
        f"Content-Length: {len(body)}",
    ]
    return send_raw(port, "POST", path, hdrs, body, split=split, timeout=timeout)


def wait_proxy(port=PORT_PROXY):
    for _ in range(80):
        try:
            st, _, _ = send_raw(port, "GET", "/api/v3/testConnection", [], b"", timeout=2.0)
            if st == 200:
                return
        except OSError:
            pass
        time.sleep(0.05)
    raise AssertionError(f"proxy on port {port} did not become ready")


start_server(PORT_NODE)
start_server(PORT_CPA)
wait_proxy(PORT_PROXY)

PHASE = os.environ["PRE_ROUTE_PHASE"]
TOKEN = "Bearer test-participant-token"

if PHASE == "matrix_and_edges":
    listed = b'{"conversation_id":"2listed","tid":0,"vote":0}'
    unlisted = b'{"conversation_id":"2unlisted","tid":0,"vote":0}'
    big = b'{"conversation_id":"2listed","lang":"' + (b'a' * (10000 - 39)) + b'"}'
    assert len(big) == 10000
    big_unlisted = b'{"conversation_id":"2unlisted","lang":"' + (b'a' * (10000 - 41)) + b'"}'
    assert len(big_unlisted) == 10000

    # 1. All 8 failure-hop cases x 3 caller classes = 24 live assertions.
    cases = [
        ("down",   (200, 0, 1), (200, 0, 1), (200, 0, 1)),
        ("marked", (200, 1, 1), (200, 0, 1), (200, 0, 1)),
        ("close",  (502, 1, 0), (200, 0, 1), (200, 0, 1)),
        ("502",    (502, 1, 0), (200, 0, 1), (200, 0, 1)),
        ("500",    (500, 1, 0), (200, 0, 1), (200, 0, 1)),
        ("202",    (202, 1, 0), (200, 0, 1), (200, 0, 1)),
        ("big",    (200, 0, 1), (200, 0, 1), (200, 0, 1)),
        ("stall",  (504, 1, 0), (200, 0, 1), (200, 0, 1)),
    ]

    for case_name, exp_listed, exp_unlisted, exp_fc in cases:
        if case_name == "marked":
            writer_server = start_server(PORT_WRITER)
        writer_case = "200" if case_name in ("down", "big") else case_name

        # (a) Valid listed member (with Bearer token)
        node_calls.clear(); writer_calls.clear()
        payload = big if case_name == "big" else listed
        st, _, data = post_vote(payload, headers=[
            "Content-Type: application/json",
            f"Content-Length: {len(payload)}",
            f"Authorization: {TOKEN}",
        ])
        got = (st, len(writer_calls), len(node_calls))
        assert got == exp_listed, f"listed {case_name}: got {got}, expected {exp_listed}"
        if exp_listed[2] == 1:
            assert node_calls == [payload] and data == payload
        if exp_listed[1] == 1:
            assert writer_calls == [payload]

        # (b) Valid unlisted member (with Bearer token): MUST hit Node directly with 0 writer calls!
        node_calls.clear(); writer_calls.clear()
        payload_u = big_unlisted if case_name == "big" else unlisted
        st, _, data = post_vote(payload_u, headers=[
            "Content-Type: application/json",
            f"Content-Length: {len(payload_u)}",
            f"Authorization: {TOKEN}",
        ])
        got = (st, len(writer_calls), len(node_calls))
        assert got == exp_unlisted, f"unlisted {case_name}: got {got}, expected {exp_unlisted}"
        assert node_calls == [payload_u] and data == payload_u and writer_calls == []

        # (c) Valid first-contact (tokenless) on listed conversation with first_contact=0:
        #     MUST hit Node directly with 0 writer calls!
        node_calls.clear(); writer_calls.clear()
        st, _, data = post_vote(payload, headers=[
            "Content-Type: application/json",
            f"Content-Length: {len(payload)}",
        ])
        got = (st, len(writer_calls), len(node_calls))
        assert got == exp_fc, f"first-contact {case_name}: got {got}, expected {exp_fc}"
        assert node_calls == [payload] and data == payload and writer_calls == []

        print(f"ok matrix {case_name}: listed={exp_listed} unlisted={exp_unlisted} first_contact={exp_fc}", flush=True)

    # 2. Edge cases with writer in healthy 200 mode AND close mode.
    writer_case = "200"

    def expect_route(label, body, target, *, headers=None, path="/api/v3/votes", split=False):
        node_calls.clear(); writer_calls.clear()
        hdrs = headers if headers is not None else [
            "Content-Type: application/json",
            f"Content-Length: {len(body)}",
            f"Authorization: {TOKEN}",
        ]
        st, hdr_target, data = post_vote(body, headers=hdrs, path=path, split=split)
        if target == "writer":
            assert (st, hdr_target, len(writer_calls), len(node_calls)) == (200, "writer", 1, 0), (
                f"{label}: expected writer, got {(st, hdr_target, len(writer_calls), len(node_calls))}"
            )
            assert writer_calls == [body] and data == body, f"{label}: body mismatch at writer"
        else:
            assert (st, hdr_target, len(writer_calls), len(node_calls)) == (200, "node", 0, 1), (
                f"{label}: expected node (0 writer calls), got {(st, hdr_target, len(writer_calls), len(node_calls))}"
            )
            if not any("Transfer-Encoding" in h for h in hdrs):
                assert node_calls == [body] and data == body, f"{label}: body mismatch at node"

    # Positive matches mirroring post_votes.rs
    expect_route("listed plain", listed, "writer")
    expect_route("listed second code", b'{"conversation_id":"2second","tid":1,"vote":0}', "writer")
    expect_route("listed ASCII spaces", b'{"conversation_id":" 2listed ","tid":0,"vote":0}', "writer")
    expect_route("listed unicode escape", b'{"conversation_id":"\\u0032listed","tid":0,"vote":0}', "writer")
    expect_route("listed charset lowercase", listed, "writer", headers=[
        "Content-Type: application/json; charset=utf-8",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("listed charset uppercase", listed, "writer", headers=[
        "Content-Type: application/json; charset=UTF-8",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("listed with valid xid and bearer (identity=1)",
                 b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":"user42","x_name":"Sam"}', "writer")
    expect_route("listed with null xid and bearer",
                 b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":null}', "writer")
    expect_route("listed empty query marker ?", listed, "writer", path="/api/v3/votes?")
    max_listed = b'{"conversation_id":"2listed","lang":"' + (b'a' * (9999 - 39)) + b'"}'
    assert len(max_listed) == 9999
    expect_route("listed 9999B boundary", max_listed, "writer")

    # Negative / bypass cases: MUST reach Node with 0 writer calls (even with writer_case='close'!)
    writer_case = "close"
    expect_route("case mismatch 2LISTED", b'{"conversation_id":"2LISTED","tid":0,"vote":0}', "node")
    expect_route("alias mismatch", b'{"conversation_id":"2alias","tid":0,"vote":0}', "node")
    expect_route("missing conversation_id", b'{"tid":0,"vote":0}', "node")
    expect_route("null conversation_id", b'{"conversation_id":null,"tid":0,"vote":0}', "node")
    expect_route("numeric conversation_id", b'{"conversation_id":123,"tid":0,"vote":0}', "node")
    expect_route("empty conversation_id", b'{"conversation_id":"","tid":0,"vote":0}', "node")
    expect_route("non-alnum conversation_id", b'{"conversation_id":"2bad-code","tid":0,"vote":0}', "node")
    expect_route("over-100 conversation_id",
                 b'{"conversation_id":"' + (b'a' * 101) + b'","tid":0,"vote":0}', "node")
    expect_route("duplicate key unlisted then listed",
                 b'{"conversation_id":"2unlisted","conversation_id":"2listed","tid":0,"vote":0}', "node")
    expect_route("duplicate key listed then unlisted",
                 b'{"conversation_id":"2listed","conversation_id":"2unlisted","tid":0,"vote":0}', "node")
    expect_route("duplicate key unicode escaped",
                 b'{"conversation_id":"2listed","conversation\\u005fid":"2listed","tid":0,"vote":0}', "node")
    expect_route("malformed json", b'{"conversation_id":"2listed"', "node")
    expect_route("json array", b'["2listed"]', "node")
    expect_route("invalid utf8 raw bytes preserved", b'{"conversation_id":"2listed","lang":"\xff\xfe"}', "node")
    expect_route("unknown body key", b'{"conversation_id":"2listed","tid":0,"vote":0,"weight":0}', "node")
    expect_route("prototype key constructor", b'{"conversation_id":"2listed","tid":0,"vote":0,"constructor":"x"}', "node")
    expect_route("prototype key __proto__", b'{"conversation_id":"2listed","tid":0,"vote":0,"__proto__":"x"}', "node")
    expect_route("prototype content-type constructor", listed, "node", headers=[
        "Content-Type: constructor",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("utf8 bom prefix", b'\xef\xbb\xbf' + listed, "node")
    expect_route("escaped lone high surrogate", b'{"conversation_id":"2listed","tid":0,"vote":0,"pid":"\\ud800"}', "node")
    expect_route("escaped lone low surrogate", b'{"conversation_id":"2listed","tid":0,"vote":0,"pid":"\\udc00"}', "node")
    expect_route("overflowing number 1e500", b'{"conversation_id":"2listed","tid":0,"vote":0,"agid":1e500}', "node")
    expect_route("deeply nested ignored value", b'{"conversation_id":"2listed","tid":0,"vote":0,"pid":' + b'[' * 130 + b'0' + b']' * 130 + b'}', "node")
    expect_route("whitespace-only xid",
                 b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":"   \\u00a0"}', "node")
    expect_route("non-string xid", b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":99}', "node")
    form_body = b'conversation_id=2listed&tid=0&vote=0'
    expect_route("form content-type", form_body, "node", headers=[
        "Content-Type: application/x-www-form-urlencoded",
        f"Content-Length: {len(form_body)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("missing content-type", listed, "node", headers=[
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("duplicate content-type", listed, "node", headers=[
        "Content-Type: application/json",
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    expect_route("non-empty query string", listed, "node", path="/api/v3/votes?x=1")
    expect_route("content-encoding gzip", listed, "node", headers=[
        "Content-Type: application/json",
        "Content-Encoding: gzip",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    chunked_wire = f"{len(listed):x}\r\n".encode() + listed + b"\r\n0\r\n\r\n"
    expect_route("chunked transfer-encoding", chunked_wire, "node", headers=[
        "Content-Type: application/json",
        "Transfer-Encoding: chunked",
        f"Authorization: {TOKEN}",
    ])
    expect_route("empty body Content-Length 0", b"", "node", headers=[
        "Content-Type: application/json",
        "Content-Length: 0",
        f"Authorization: {TOKEN}",
    ])
    expect_route("leading-zero Content-Length", listed, "node", headers=[
        "Content-Type: application/json",
        f"Content-Length: 0{len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    max_unlisted = b'{"conversation_id":"2unlisted","lang":"' + (b'b' * (9999 - 41)) + b'"}'
    assert len(max_unlisted) == 9999
    expect_route("unlisted 9999B boundary", max_unlisted, "node")
    expect_route("cookie-only no bearer", listed, "node", headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        "Cookie: token=abc.def.ghi",
    ])
    expect_route("basic auth not bearer", listed, "node", headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        "Authorization: Basic dXNlcjpwYXNz",
    ])
    expect_route("empty bearer", listed, "node", headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        "Authorization: Bearer ",
    ])
    # nginx 1.30 rejects duplicate Authorization headers itself (400, 0 calls to writer or Node).
    node_calls.clear(); writer_calls.clear()
    st_dup, _, _ = post_vote(listed, headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
        f"Authorization: {TOKEN}",
    ])
    assert (st_dup, len(writer_calls), len(node_calls)) == (400, 0, 0)
    expect_route("split tcp unlisted", unlisted, "node", split=True)

    # Split TCP listed + marked handback (all 4 internal redirects!)
    writer_case = "marked"
    node_calls.clear(); writer_calls.clear()
    st, hdr_target, data = post_vote(listed, headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ], split=True)
    assert (st, hdr_target, writer_calls, node_calls, data) == (200, "node", [listed], [listed], listed)
    print("ok edge cases: 42 positive/negative parser, header, credential, and split-body checks passed", flush=True)

elif PHASE == "first_contact_on":
    writer_server = start_server(PORT_WRITER)
    listed = b'{"conversation_id":"2listed","tid":0,"vote":0}'
    listed_xid = b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":"u1"}'
    unlisted = b'{"conversation_id":"2unlisted","tid":0,"vote":0}'

    writer_case = "200"
    node_calls.clear(); writer_calls.clear()
    st, target, data = post_vote(listed)
    assert (st, target, len(writer_calls), len(node_calls), data) == (200, "writer", 1, 0, listed)

    writer_case = "close"
    node_calls.clear(); writer_calls.clear()
    st, _, _ = post_vote(listed)
    assert (st, len(writer_calls), len(node_calls)) == (502, 1, 0)

    node_calls.clear(); writer_calls.clear()
    st, target, data = post_vote(unlisted)
    assert (st, target, len(writer_calls), len(node_calls), data) == (200, "node", 0, 1, unlisted)

    node_calls.clear(); writer_calls.clear()
    st, target, data = post_vote(listed_xid)
    assert (st, target, len(writer_calls), len(node_calls), data) == (200, "node", 0, 1, listed_xid)
    print("ok first_contact=1: listed tokenless -> writer (no-replay kept); unlisted & tokenless+xid -> Node (0 writer calls)", flush=True)

elif PHASE == "identity_off":
    writer_server = start_server(PORT_WRITER)
    writer_case = "close"
    listed_xid = b'{"conversation_id":"2listed","tid":0,"vote":0,"xid":"u1"}'
    node_calls.clear(); writer_calls.clear()
    st, target, data = post_vote(listed_xid, headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed_xid)}",
        f"Authorization: {TOKEN}",
    ])
    assert (st, target, len(writer_calls), len(node_calls), data) == (200, "node", 0, 1, listed_xid)
    print("ok identity_no_write=0: xid body key -> Node directly (0 writer calls)", flush=True)

elif PHASE in ("empty_list", "unset_list"):
    writer_server = start_server(PORT_WRITER)
    writer_case = "close"
    listed = b'{"conversation_id":"2listed","tid":0,"vote":0}'
    node_calls.clear(); writer_calls.clear()
    st, target, data = post_vote(listed, headers=[
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ])
    assert (st, target, len(writer_calls), len(node_calls), data) == (200, "node", 0, 1, listed)
    print(f"ok {PHASE} POLIS_API_POST_VOTES_CONVERSATIONS (mode none): 0 writer calls, 200 straight from Node", flush=True)

elif PHASE == "bench":
    writer_server = start_server(PORT_WRITER)
    writer_case = "200"
    wait_proxy(PORT_DIRECT)
    listed = b'{"conversation_id":"2listed","tid":0,"vote":0,"agid":1,"pid":"mypid","lang":"en"}'
    unlisted = b'{"conversation_id":"2unlisted","tid":0,"vote":0,"agid":1,"pid":"mypid","lang":"en"}'
    hdr_listed = [
        "Content-Type: application/json",
        f"Content-Length: {len(listed)}",
        f"Authorization: {TOKEN}",
    ]
    hdr_unlisted = [
        "Content-Type: application/json",
        f"Content-Length: {len(unlisted)}",
        f"Authorization: {TOKEN}",
    ]

    def measure(label, port, body, hdrs, want_target, n):
        for _ in range(30):
            st, tgt, _ = post_vote(body, headers=hdrs, port=port)
            assert st == 200 and tgt == want_target
        samples = []
        for _ in range(n):
            t0 = time.perf_counter()
            st, tgt, _ = post_vote(body, headers=hdrs, port=port)
            dt_ms = (time.perf_counter() - t0) * 1000.0
            assert st == 200 and tgt == want_target
            samples.append(dt_ms)
        samples.sort()
        p50 = statistics.median(samples)
        p95 = samples[int(0.95 * (n - 1))]
        p99 = samples[int(0.99 * (n - 1))]
        print(f"bench {label} (n={n}): p50={p50:.3f}ms p95={p95:.3f}ms p99={p99:.3f}ms", flush=True)
        return p50, p95, p99

    n = MODE_BENCH
    b_direct = measure("direct_proxy_pass_baseline", PORT_DIRECT, listed, hdr_listed, "writer", n)
    b_listed = measure("njs_pre_route_listed", PORT_PROXY, listed, hdr_listed, "writer", n)
    b_unlisted = measure("njs_pre_route_unlisted", PORT_PROXY, unlisted, hdr_unlisted, "node", n)
    print(
        f"bench delta (njs_listed - direct_baseline): "
        f"p50={b_listed[0]-b_direct[0]:+.3f}ms p95={b_listed[1]-b_direct[1]:+.3f}ms p99={b_listed[2]-b_direct[2]:+.3f}ms",
        flush=True,
    )
'''


def run(cmd, *, input_text=None, check=True):
    return subprocess.run(cmd, input=input_text, check=check, capture_output=True, text=True)


def run_phase(image, py_image, prefix, phase, env_vars, *, bench_n=0):
    name = f"{prefix}-{phase}"
    run(["docker", "rm", "-f", name], check=False)
    docker_env = [
        "-e", "API_SERVER_PORT=5000",
        "-e", "STATIC_FILES_PORT=8080",
        "-e", "RUST_API_ROUTES=postVotes",
        "-e", "RUST_API_UPSTREAM=127.0.0.1:5100",
        "-e", "RUST_API_WRITERS_UPSTREAM=127.0.0.1:5103",
        "-e", "RUST_API_RESOLVER=127.0.0.1",
    ]
    for k, v in env_vars.items():
        docker_env += ["-e", f"{k}={v}"]

    extra_hosts = [
        "--add-host", "server:127.0.0.1",
        "--add-host", "client-participation-alpha:127.0.0.1",
        "--add-host", "file-server:127.0.0.1",
    ]

    if phase == "bench":
        boot = (
            "/docker-entrypoint.sh sh -c '"
            "cat >> /etc/nginx/conf.d/default.conf <<\"EOF\"\n"
            "server {\n"
            "  listen 127.0.0.1:8081;\n"
            "  access_log off;\n"
            "  location = /api/v3/votes {\n"
            "    proxy_pass http://127.0.0.1:5103;\n"
            "    proxy_set_header Connection close;\n"
            "    proxy_buffering off;\n"
            "    proxy_request_buffering on;\n"
            "  }\n"
            "  location = /api/v3/testConnection {\n"
            "    proxy_pass http://127.0.0.1:5000;\n"
            "    proxy_set_header Connection close;\n"
            "  }\n"
            "}\n"
            "EOF\n"
            "exec nginx -g \"daemon off;\"'"
        )
        cmd = ["docker", "run", "-d", "--rm", "--name", name, "--network", "none",
               *extra_hosts, *docker_env, "--entrypoint", "sh", image, "-c", boot]
    else:
        cmd = ["docker", "run", "-d", "--rm", "--name", name, "--network", "none",
               *extra_hosts, *docker_env, image]

    run(cmd)
    try:
        proc = subprocess.run(
            [
                "docker", "run", "-i", "--rm",
                "--network", f"container:{name}",
                "-e", f"PRE_ROUTE_PHASE={phase}",
                "-e", f"PRE_ROUTE_BENCH_N={bench_n}",
                py_image, "python3", "-u", "-I", "-",
            ],
            input=DRIVER,
            text=True,
            capture_output=True,
            timeout=180,
        )
        if proc.stdout:
            sys.stdout.write(proc.stdout)
            sys.stdout.flush()
        if proc.returncode != 0:
            logs = run(["docker", "logs", name], check=False)
            sys.stderr.write(proc.stderr)
            sys.stderr.write("\n--- nginx logs ---\n" + logs.stdout + logs.stderr)
            raise AssertionError(f"phase {phase} failed with exit {proc.returncode}")
    finally:
        run(["docker", "stop", "-t", "1", name], check=False)


def check_renderer_refusals(image):
    bad_cases = [
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "2listed,2listed"}, "ERROR POLIS_API_POST_VOTES_CONVERSATIONS:"),
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "2bad-code"}, "ERROR POLIS_API_POST_VOTES_CONVERSATIONS:"),
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "all-conversations"}, "ERROR POLIS_API_POST_VOTES_CONVERSATIONS:"),
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "2listed,"}, "ERROR POLIS_API_POST_VOTES_CONVERSATIONS:"),
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "2listed", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "yes"},
         "ERROR POLIS_API_POST_VOTES_IDENTITY_NO_WRITE:"),
        ({"POLIS_API_POST_VOTES_CONVERSATIONS": "2listed", "POLIS_API_POST_VOTES_FIRST_CONTACT": "1"},
         "ERROR POLIS_API_POST_VOTES_FIRST_CONTACT:"),
    ]
    for env_map, expected_err in bad_cases:
        args = ["docker", "run", "--rm", "--network", "none", "--entrypoint", "sh",
                "-e", "RUST_API_ROUTES=postVotes"]
        for k, v in env_map.items():
            args += ["-e", f"{k}={v}"]
        args += [image, "-c", "/usr/local/bin/render-rust-api /tmp/out"]
        proc = run(args, check=False)
        assert proc.returncode != 0, f"malformed {env_map} should be rejected"
        assert expected_err in proc.stderr, f"expected {expected_err!r}, got {proc.stderr!r}"
        for code in ("2listed", "2bad-code", "all-conversations"):
            assert code not in proc.stdout + proc.stderr, f"code leaked in stderr: {proc.stderr!r}"
    print("ok renderer refusals: 6 malformed pre-route setting combinations rejected without leaking codes", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bench", type=int, default=0,
                        help="also run N requests per path to measure vote-path latency in ms")
    args = parser.parse_args()

    prefix = os.environ.get("PRE_ROUTE_PREFIX") or f"vote-pre-route-{os.getpid()}-{random.randint(1000, 9999)}"
    py_image = os.environ.get("PRE_ROUTE_PY_IMAGE", "python:3.12-alpine")
    image = os.environ.get("NGINX_TEST_IMAGE")
    own_image = image is None
    if own_image:
        image = f"{prefix}-nginx:local"
        run(["docker", "build", "-q", "-t", image,
             "-f", str(ROOT / "file-server/nginx.Dockerfile"),
             str(ROOT / "file-server")])

    try:
        run_phase(image, py_image, prefix, "matrix_and_edges", {
            "POLIS_API_POST_VOTES_CONVERSATIONS": "2listed,2second",
            "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
            "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
        })
        run_phase(image, py_image, prefix, "first_contact_on", {
            "POLIS_API_POST_VOTES_CONVERSATIONS": "2listed",
            "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
            "POLIS_API_POST_VOTES_FIRST_CONTACT": "1",
        })
        run_phase(image, py_image, prefix, "identity_off", {
            "POLIS_API_POST_VOTES_CONVERSATIONS": "2listed",
            "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "0",
            "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
        })
        run_phase(image, py_image, prefix, "empty_list", {
            "POLIS_API_POST_VOTES_CONVERSATIONS": "",
            "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
            "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
        })
        run_phase(image, py_image, prefix, "unset_list", {})
        check_renderer_refusals(image)
        if args.bench > 0:
            run_phase(image, py_image, prefix, "bench", {
                "POLIS_API_POST_VOTES_CONVERSATIONS": "2listed,2second",
                "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
                "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
            }, bench_n=args.bench)
        print("PASS: vote pre-router live nginx suite", flush=True)
    finally:
        if own_image:
            run(["docker", "rmi", "-f", image], check=False)


if __name__ == "__main__":
    main()
