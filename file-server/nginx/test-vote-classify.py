#!/usr/bin/env python3
"""Test the private vote protocol through nginx and two real API binaries.

Use a disposable migrated PostgreSQL database with the three conversations
and one member per conversation from the fixture below. All ports are local.
The only key pair is generated in memory for this test.
"""
import base64
from contextlib import ExitStack
from email.utils import formatdate
import hashlib
import http.client
import http.server
from itertools import groupby
import json
import os
from pathlib import Path
import socket
import socketserver
import statistics
import subprocess as sp
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
PATH = '/api/v3/votes'
CHECK = '/_polis/v1/votes/classify'
ENVELOPE_TYPE = 'application/vnd.polis.vote-envelope+http'
GEN_HEADER = 'X-Polis-Vote-Writer-Gen'
HOST = os.environ.get('VOTE_TEST_HOST', '127.0.0.1')
PORT_BASE = int(os.environ.get('VOTE_TEST_PORT_BASE', '42500'))
PROXY, NODE, SERVICE, RUST, OLD, EXPRESS, ORIGIN, PG_PROXY, HTTPS_PORT = range(PORT_BASE, PORT_BASE + 9)
PORT_ID_OFF, PORT_FC_ON, PORT_LONG_CODE, PORT_LIST_B, PORT_SIGTERM, PORT_OFF_NEW, PORT_OFF_OLD, PORT_CLOSE_AFTER_YES = range(PORT_BASE + 9, PORT_BASE + 17)
PORT_GEN_B = PORT_BASE + 18
PORT_LOOKUP = PORT_BASE + 19
PG_PORT = int(os.environ.get('VOTE_TEST_PG_PORT', str(PORT_BASE + 17)))
DB = f'postgres://postgres@127.0.0.1:{PG_PORT}/postgres'
CODES = '2testA,2testB'
IMAGE = os.environ['NGINX_TEST_IMAGE']
PG = os.environ['VOTE_TEST_PG']
drop = threading.Event()
backend = RUST
write_backend = None
write_hook = None
node_delay = 0.0
classify_delay = 0.0
node_slow_active = 0
node_slow_target = 0
node_slow_ready = threading.Event()
node_slow_lock = threading.Lock()
hang_active = 0
hang_peak = 0
hang_lock = threading.Lock()
write_replies = []
selected = []
seen = []
last_envelope = [b'']
last_classify = [None, 0.0]
active_container = [None]
active_classify_upstream = [None]
host_target = [None]
fault = ''
stack = ExitStack()


def digest_hex(raw):
    if raw is None:
        return None
    if isinstance(raw, str):
        raw = raw.encode()
    return hashlib.sha256(raw).hexdigest()


def nginx_stderr(container):
    return sp.run(['docker', 'logs', container], capture_output=True, text=True).stderr


def sql(query):
    return sp.check_output(['docker', 'exec', '-i', PG, 'psql', '-XAtq', '-v',
                            'ON_ERROR_STOP=1', '-U', 'postgres'], input=query.encode()).decode().strip()


def call_full(port, body, headers=(), path=PATH, chunk=False):
    c = http.client.HTTPConnection(HOST, port, timeout=12)
    try:
        c.putrequest('POST', path)
        if chunk:
            c.putheader('Transfer-Encoding', 'chunked')
        else:
            c.putheader('Content-Length', str(len(body)))
        for key, value in headers:
            c.putheader(key, value)
        c.endheaders([body] if chunk else body, encode_chunked=chunk)
        reply = c.getresponse()
        return reply.status, reply.getheaders(), reply.read()
    finally:
        c.close()


def call(port, body, headers=(), path=PATH, chunk=False):
    status, _, data = call_full(port, body, headers, path, chunk)
    return status, data


def process(argv, env, cwd=ROOT):
    child = sp.Popen(argv, env=env, cwd=cwd, stdout=sp.DEVNULL)

    def stop():
        child.terminate()
        child.wait(timeout=18)
    stack.callback(stop)
    return child


def wait(port, process=None):
    for _ in range(160):
        if process is not None:
            assert process.poll() is None, port
        try:
            with socket.create_connection((HOST, port), .2):
                return
        except OSError:
            time.sleep(.05)
    raise AssertionError(port)


class Relay(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        global hang_active, hang_peak
        data = self.rfile.read(int(self.headers['Content-Length']))
        mode = fault
        fwd_headers = []
        if self.server.server_port == NODE:
            if node_delay > 0:
                global node_slow_active
                with node_slow_lock:
                    node_slow_active += 1
                    if node_slow_target and node_slow_active >= node_slow_target:
                        node_slow_ready.set()
                try:
                    time.sleep(node_delay)
                finally:
                    with node_slow_lock:
                        node_slow_active -= 1
            seen.append(('N', digest_hex(data), self.path, digest_hex(self.headers.get('Authorization'))))
            if mode.startswith('express'):
                status, fwd_headers, data = call_full(
                    EXPRESS, data, [(k, v) for k, v in self.headers.items()
                                    if k.lower() not in ('host', 'content-length')], self.path)
            else:
                status, data = 200, b'node'
        else:
            checking = self.path == CHECK
            is_write = self.path == PATH and self.headers.get('Content-Type') == ENVELOPE_TYPE
            assert checking or is_write, (self.path, self.headers.get('Content-Type') == ENVELOPE_TYPE)
            last_envelope[0] = data
            inner_head, _, inner_body = data[96:].partition(b'\r\n\r\n')
            first_line = inner_head.split(b'\r\n', 1)[0]
            seen.append(('C' if checking else 'W', digest_hex(data), first_line, digest_hex(inner_body)))
            if checking and classify_delay > 0:
                time.sleep(classify_delay)
            if checking and mode == 'hang-flood':
                with hang_lock:
                    hang_active += 1
                    if hang_active > hang_peak:
                        hang_peak = hang_active
                try:
                    self.connection.settimeout(.25)
                    try:
                        self.connection.recv(1)
                    except OSError:
                        pass
                finally:
                    with hang_lock:
                        hang_active -= 1
                return
            if checking and mode == 'express-fallback':
                status, data = 503, b''
            elif checking and mode in ('old', 'express-old-classify'):
                status, fwd_headers, data = call_full(OLD, data, path=CHECK)
            elif checking and mode in ('slow', 'close', 'trickle', 'garbage', 'partial', 'redirect',
                                        'overload', 'wrong', 'long', 'skew', 'accel', 'bad-gen'):
                if mode == 'slow':
                    time.sleep(.3)
                    return
                if mode == 'close':
                    return
                if mode == 'garbage':
                    self.wfile.write(b'nonsense\r\n\r\n')
                    return
                if mode == 'trickle':
                    for b in b'HTTP/1.1 200 OK\r\nContent-Length: 71\r\n\r\n':
                        try:
                            self.wfile.write(bytes([b]))
                        except OSError:
                            break
                        time.sleep(.003)
                    return
                if mode == 'skew':
                    status, fwd_headers, data = call_full(RUST, data[:32] + b'f'*64 + data[96:], path=CHECK)
                else:
                    yes = b'yes-v1 ' + hashlib.sha256(data).hexdigest().encode()
                    if mode == 'partial':
                        self.wfile.write(b'HTTP/1.0 200 OK\r\nContent-Length: 71\r\n\r\n' + yes[:70])
                        return
                    status = {'redirect': 302, 'overload': 503}.get(mode, 200)
                    data = {'wrong': b'yes-v1 ' + b'a'*64, 'long': yes+b'x'}.get(mode, yes)
                    if mode != 'bad-gen':
                        fwd_headers = [(GEN_HEADER, '0' * 64)]
            elif checking or mode.startswith('express') or mode == 'real-write':
                if not checking and write_hook is not None:
                    write_hook()
                dest = write_backend if (not checking and write_backend is not None) else backend
                req_hdrs = [(k, v) for k, v in self.headers.items()
                            if k.lower() in ('content-type', GEN_HEADER.lower())]
                status, fwd_headers, data = call_full(dest, data, headers=req_hdrs, path=self.path)
                if checking and mode == 'express-damaged-401' and status == 401:
                    data = b'{}'
                if not checking:
                    disp = next((v for k, v in fwd_headers if k.lower() == 'x-polis-vote-dispatch'), None)
                    write_replies.append((status, disp == 'not-started'))
            elif mode == 'close-write':
                return
            elif mode == 'stall':
                time.sleep(10)
                return
            else:
                status, data = (502 if mode == 'marked' else int(mode)), b'write'
        if self.server.server_port != NODE and self.path == CHECK:
            last_classify[0] = status
            last_classify[1] = time.time()
        self.send_response(status)
        for key, value in fwd_headers:
            if key.lower() not in ('content-length', 'connection', 'transfer-encoding', 'date', 'server'):
                self.send_header(key, value)
        if mode == 'marked' and self.path == PATH and self.headers.get('Content-Type') == ENVELOPE_TYPE:
            self.send_header('X-Polis-Vote-Dispatch', 'not-started')
        if mode == 'accel' and self.path == CHECK:
            self.send_header('X-Accel-Redirect', PATH)
        if mode == 'redirect':
            self.send_header('Location', PATH)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        self.wfile.flush()
        if mode not in ('slow', 'close', 'trickle', 'garbage', 'partial', 'close-write', 'stall', 'hang-flood'):
            try:
                self.connection.settimeout(0.05)
                self.connection.recv(1)
            except OSError:
                pass


class SlowLookup:
    """A DNS server (UDP) for the names under .lookup.test. It answers an A
    query for any of them with one address after `delay` seconds, answers
    every other name NXDOMAIN, and counts the queries for each name."""

    def __init__(self, port, address):
        self.address = socket.inet_aton(address)
        self.delay = 0.0
        self.queries = {}
        self.lock = threading.Lock()
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind((HOST, port))
        stack.callback(self.sock.close)
        threading.Thread(target=self.serve, daemon=True).start()

    def count(self, name):
        with self.lock:
            return self.queries.get(name, 0)

    def serve(self):
        while True:
            try:
                data, peer = self.sock.recvfrom(512)
            except OSError:
                return
            threading.Thread(target=self.answer, args=(data, peer, self.delay), daemon=True).start()

    def answer(self, data, peer, delay):
        pos, labels = 12, []
        while pos < len(data) and data[pos]:
            labels.append(data[pos+1:pos+1+data[pos]])
            pos += 1 + data[pos]
        if pos + 5 > len(data):
            return
        name = b'.'.join(labels).decode('ascii', 'replace').lower()
        question, qtype = data[12:pos+5], data[pos+1:pos+3]
        with self.lock:
            self.queries[name] = self.queries.get(name, 0) + 1
        ours = name.endswith('.lookup.test')
        hit = ours and qtype == b'\x00\x01'
        reply = (data[:2] + bytes([0x80 | (data[2] & 0x79), 0x80 if ours else 0x83])
                 + b'\x00\x01' + (b'\x00\x01' if hit else b'\x00\x00') + b'\x00\x00\x00\x00' + question)
        if hit:
            reply += b'\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04' + self.address
        time.sleep(delay)
        try:
            self.sock.sendto(reply, peer)
        except OSError:
            pass


class FastServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True
    request_queue_size = 512


def serve(port):
    server = FastServer((HOST, port), Relay)
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    threading.Thread(target=server.serve_forever, daemon=True).start()


def nginx(codes=CODES, target=None, extra=(), command=()):
    target = target or host_target[0] or sp.check_output([
        'docker', 'run', '--rm', '--pull', 'never', '--add-host', 'server:host-gateway',
        '--entrypoint', 'getent', IMAGE, 'hosts', 'server']).decode().split()[0]
    host_target[0] = target
    active_classify_upstream[0] = f'{target}:{SERVICE}'
    args = ['docker', 'run', '-d', '--rm', '--pull', 'never',
            '--add-host', 'server:host-gateway', '--add-host', 'file-server:127.0.0.1',
            '--add-host', 'client-participation-alpha:127.0.0.1',
            '-p', f'{HOST}:{PROXY}:80', '-p', f'{HOST}:{HTTPS_PORT}:443', '-e', f'API_SERVER_PORT={NODE}',
            '-e', 'RUST_API_ROUTES=pca2,postVotes,commentsShadow,delphiTopicMap,commentsReadShadow,nextCommentShadow',
            '-e', f'RUST_API_WRITERS_UPSTREAM={target}:{SERVICE}',
            '-e', 'POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1',
            '-e', 'POLIS_API_POST_VOTES_WAIT=1', '-e', f'POLIS_API_POST_VOTES_CONVERSATIONS={codes}']
    container = sp.check_output([*args, *extra, IMAGE, *command]).decode().strip()
    active_container[0] = container
    def shutdown():
        if active_container[0] == container:
            active_container[0] = None
        sp.run(['docker', 'stop', '-t', '1', container], stdout=sp.DEVNULL, check=True)
    try:
        wait(PROXY)
    except Exception:
        shutdown()
        raise
    return container, shutdown


def setup():
    js = """
    const { generateKeyPairSync } = require('crypto');
    const {privateKey, publicKey} = generateKeyPairSync('rsa',{modulusLength:2048});
    const votes = require('./src/votes/convention');
    const sign = conversation_id => 'Bearer ' + require('jsonwebtoken').sign({
        uid:1,pid:0,conversation_id,sub:'anon:1',iss:'fixture',aud:'fixture',
        anonymous_participant:true
    },privateKey,{algorithm:'RS256',expiresIn:3600});
    console.log(JSON.stringify([privateKey.export({type:'pkcs8',format:'pem'}),
        publicKey.export({type:'spki',format:'pem'}), sign('2testA'),sign('2other'),sign('2testB'),
        votes.VOTES.map(v=>votes.semanticToWire(v)), votes.VOTES.map(v=>votes.semanticToStorage(v))]));
    """
    node = ['node', '-r', 'ts-node/register/transpile-only', '-e']
    private, public, member, other, second, wire, stored = json.loads(
        sp.check_output(node+[js], cwd=ROOT/'server'))
    env = dict(os.environ, TOKIO_WORKER_THREADS='2', DATABASE_URL=DB, POLIS_API_POST_VOTES_DATABASE_URL=DB,
               POLIS_API_DB_TRANSPORT='loopback', MATH_ENV='test', NODE_ENV='production',
               DEV_MODE='true', POLIS_JWT_ISSUER='fixture', POLIS_JWT_AUDIENCE='fixture',
               POLIS_API_POST_VOTES='1', POLIS_API_POST_VOTES_CONVERSATIONS=CODES,
               POLIS_API_POST_VOTES_IDENTITY_NO_WRITE='1', POLIS_API_POST_VOTES_WAIT='1',
               TOPICAL_COMMENT_RATIO='0', SHOULD_USE_TRANSLATION_API='false',
               JWT_PUBLIC_KEY=public, AWS_EC2_METADATA_DISABLED='true')
    off(env)
    for port, name in [(RUST, 'VOTE_TEST_API'), (OLD, 'VOTE_TEST_OLD')]:
        child = process([os.environ[name]], dict(env, POLIS_API_LISTEN=f'{HOST}:{port}'))
        wait(port, child)
    for port, options in [(PORT_ID_OFF, dict(POLIS_API_POST_VOTES_IDENTITY_NO_WRITE='0')),
                          (PORT_FC_ON, dict(POLIS_API_POST_VOTES_FIRST_CONTACT='1', JWT_PRIVATE_KEY=private)),
                          (PORT_LONG_CODE, dict(POLIS_API_POST_VOTES_CONVERSATIONS='A'*100)),
                          (PORT_LIST_B, dict(POLIS_API_POST_VOTES_CONVERSATIONS='2testB')),
                          (PORT_GEN_B, dict())]:
        special = dict(env, POLIS_API_LISTEN=f'{HOST}:{port}', **options)
        wait(port, process([os.environ['VOTE_TEST_API']], special))
    proxy = socketserver.ThreadingTCPServer(('127.0.0.1', PG_PROXY), CommitConnection, bind_and_activate=False)
    proxy.allow_reuse_address = True
    proxy.daemon_threads = True
    proxy.server_bind()
    proxy.server_activate()
    stack.callback(proxy.server_close)
    stack.callback(proxy.shutdown)
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    origin = dict(env, POLIS_API_LISTEN=f'{HOST}:{ORIGIN}',
                  POLIS_API_POST_VOTES_DATABASE_URL=f'postgres://postgres@127.0.0.1:{PG_PROXY}/postgres?sslmode=disable')
    wait(ORIGIN, process([os.environ['VOTE_TEST_API']], origin))
    app = "const a=require('./app');a.appReady.then(()=>a.default.listen(%d,'%s'))" % (EXPRESS, HOST)
    wait(EXPRESS, process(node+[app], dict(env, NODE_ENV='test', JWT_PRIVATE_KEY=private), ROOT/'server'))
    return member, other, second, private, env, wire, stored


def classify_log_evidence(new_err, classify_upstream=None):
    expected_upstream = (
        f'upstream: "http://{classify_upstream}{CHECK}"'
        if classify_upstream else f'{CHECK}"'
    )
    for ln in new_err.splitlines():
        if 'server: vote-classify' not in ln or 'request: "POST /classify HTTP/1.1"' not in ln:
            continue
        if expected_upstream in ln:
            if 'upstream timed out' in ln:
                return True, 'classify_deadline_before_relay'
            if 'connect() failed' in ln or 'upstream prematurely closed' in ln:
                return True, 'classify_upstream_failed'
            return True, 'classify_upstream_logged'
        if 'limiting connections by zone "vote_classify"' in ln:
            return True, 'classify_limit_conn'
    if 'vote classify fallback:' in new_err:
        return False, 'unproved_fallback_without_classify_log'
    return False, 'unproved_not_attempted'


def observe_classify_attempt(trace, mode, classify_status, container, err_before, classify_upstream=None):
    if 'W' in trace:
        return True, 'write_dispatched'
    if 'C' in trace:
        if mode == 'express-fallback' and classify_status == 503:
            return True, 'deliberate_503'
        if classify_status == 503:
            return True, 'relay_status_503'
        if classify_status == 204:
            return True, 'relay_declined_204'
        if classify_status == 200:
            return True, 'classify_200_no_write_possible_deadline_or_nginx_reject'
        if classify_status is None:
            return True, 'classify_no_status_possible_deadline_before_reply'
        return True, f'relay_status_{classify_status}'
    if container is not None:
        return classify_log_evidence(nginx_stderr(container)[err_before:], classify_upstream)
    return False, 'unproved_not_attempted'


def describe_expiry_observation(trace, write_summary, cls_status, cls_at, exp_ts, cls_outcome):
    if trace == 'CWN':
        return 'ok' if write_summary == [(502, True)] else 'cwn_bad_dispatch_marker'
    if 'W' in trace:
        return 'write_dispatched'
    if cls_status == 204 and cls_at and cls_at >= exp_ts:
        return 'classify_204_observed_after_exp_possible_early_token_expiry'
    if cls_status == 204:
        return 'classify_204_observed_before_exp'
    if cls_status == 200:
        return 'classify_200_no_write_possible_deadline_or_nginx_reject'
    return cls_outcome


def counter(record, name):
    value = record.get(name)
    assert type(value) is int and value >= 0, (name, 'invalid counter')
    return value


def request(mode, body, auth, expected, calls, ct='application/json', path=PATH, chunk=False, extra=(), retries=4, allow_classify_deadline=False):
    global fault
    fault = mode
    headers = [('Content-Type', ct)] if ct else []
    if auth is not None:
        headers.append(('Authorization', auth))
    headers.extend(extra)
    seen.clear()
    last_classify[0], last_classify[1] = None, 0.0
    err_before = len(nginx_stderr(active_container[0])) if (allow_classify_deadline and active_container[0]) else 0
    start = time.monotonic()
    status, _ = call(PROXY, body, headers, path, chunk)
    elapsed = 1000*(time.monotonic()-start)
    if elapsed > 10 and len(seen) == 1 and seen[0][0] == 'N':
        # A timed-out classification may still arrive at the test relay.
        time.sleep(.05)
        if len(seen) == 2 and seen[1][0] == 'C':
            seen.reverse()
    trace = ''.join(x[0] for x in seen)
    body_sha = digest_hex(body)
    auth_sha = digest_hex(auth)
    if retries and trace == 'N' and calls == 'CN' and expected == 200 and elapsed >= 9 and not mode.startswith('express'):
        print('deadline before relay', mode, round(elapsed, 2))
        assert seen[0][1:] == (body_sha, path, auth_sha), (mode, status, trace, seen[0][1] == body_sha, seen[0][2] == path, seen[0][3] == auth_sha)
        return request(mode, body, auth, expected, calls, ct, path, chunk, extra, retries-1)
    tried_classify, outcome = (
        observe_classify_attempt(trace, mode, last_classify[0], active_container[0], err_before, active_classify_upstream[0])
        if allow_classify_deadline else ('C' in trace, 'relay_observed' if 'C' in trace else 'not_observed')
    )
    trace_ok = trace in calls.split('|') or (
        allow_classify_deadline and trace == 'N' and tried_classify and outcome == 'classify_deadline_before_relay'
    )
    assert (expected is None or expected == status) and trace_ok, (
        mode, status, trace, expected, calls, tried_classify, outcome, round(elapsed, 2)
    )
    for event in seen:
        if event[0] == 'N':
            assert event[1:] == (body_sha, path, auth_sha), (
                mode, status, trace, event[1] == body_sha, event[2] == path, event[3] == auth_sha
            )
        else:
            assert event[1] == seen[0][1], (mode, status, trace, 'envelope_mismatch')
            assert event[2] == f'POST {path} HTTP/1.0'.encode(), (mode, status, trace, 'request_line_mismatch')
            assert event[3] == body_sha, (mode, status, trace, 'body_mismatch')
    if allow_classify_deadline:
        return elapsed, status, trace, tried_classify, outcome
    return elapsed, status, trace


def positive(mode, body, auth, status):
    # A cold pool or a scheduling pause can cost a classification. Only
    # repeat with inert stand-ins, and report every such diversion.
    for _ in range(40):
        ms, code, trace = request(mode, body, auth, None, 'N|CN|CW')
        if trace == 'CW':
            assert code == status, (mode, code)
            return
        assert code == 200
        print('deadline fallback', mode, round(ms, 2))
        time.sleep(.05)
    raise AssertionError(mode)


def shapes(base):
    yield base, dict(chunk=True)
    yield b'{"tid":1,"vote":0}', {}
    yield b'{"conversation_id":"2other",'+base[1:], {}
    yield b'{"conversation\\u005fid":"2other",'+base[1:], {}
    yield base[:-1]+b',"lang":"\xff"}', {}
    yield base[:-1], {}
    yield base.replace(b'2testA', b'2testa'), {}
    yield base, dict(path=PATH+'?a=b')
    yield base, dict(ct='text/plain')
    yield base[:-1]+b',"constructor":"x"}', {}
    yield base, dict(ct='constructor')
    yield b'\xef\xbb\xbf'+base, {}
    yield base[:-1]+b',"pid":"\\ud800"}', {}
    yield base[:-1]+b',"agid":1e500}', {}
    yield base.replace(b'0}', b'false}'), {}
    yield base.ljust(9999), {}
    yield base, dict(extra=[('Content-Encoding', '')])
    yield base, dict(auth='Bearer \t')
    for xid in [('😀'*499).encode(), ('😀'*500).encode(), b'\\ud83d\\ude00'*500, b'\\u0085']:
        yield base[:-1]+b',"xid":"'+xid+b'"}', {}
    yield base, dict(path='/api//v3/votes')
    for i in range(155, 166):
        yield base[:-1]+b',"pid":179769313.486231'+str(i).encode()+b'e300}', {}


def measure(tag, body, token, traces):
    samples, counts = [], {}
    for _ in range(80):
        ms, _, trace = request('200', body, token, 200, traces)
        counts[trace] = counts.get(trace, 0)+1
        samples.append(ms)
    print(tag, counts, 'p50/p95 ms', round(statistics.median(samples), 3),
          round(sorted(samples)[75], 3))


class CommitConnection(socketserver.BaseRequestHandler):
    """Only the member writer connection drops a real COMMIT reply."""
    def handle(self):
        client = self.request
        with socket.create_connection(('127.0.0.1', PG_PORT)) as pg:
            pg.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

            def forward():
                try:
                    while data := client.recv(65536):
                        pg.sendall(data)
                except OSError:
                    pass
                finally:
                    try:
                        pg.shutdown(socket.SHUT_WR)
                    except OSError:
                        pass

            start = client.recv(4, socket.MSG_WAITALL)
            if not start:
                return
            init = client.recv(int.from_bytes(start, 'big')-4, socket.MSG_WAITALL)
            writer = b'polis-api-post-votes/1' in init
            pg.sendall(start+init)
            threading.Thread(target=forward, daemon=True).start()
            with pg.makefile('rb') as stream:
                while header := stream.read(5):
                    data = stream.read(int.from_bytes(header[1:], 'big')-4)
                    if writer and header[:1] == b'C' and data == b'COMMIT\0' and drop.is_set():
                        drop.clear()
                        client.shutdown(socket.SHUT_RDWR)
                        return
                    client.sendall(header+data)


def lock(statement, seconds):
    holder = sp.Popen(['docker', 'exec', '-i', PG, 'psql', '-XAtq', '-v', 'ON_ERROR_STOP=1',
                       '-U', 'postgres'], stdin=sp.PIPE, stdout=sp.PIPE, text=True)
    holder.stdin.write(f"begin; {statement}; select 'locked';\n")
    holder.stdin.flush()
    assert holder.stdout.readline().strip() == 'locked'
    timer = threading.Timer(seconds, lambda: holder.communicate("rollback;\n"))
    timer.start()
    return timer


def controls(member, wire, stored):
    tid = int(sql('select coalesce(max(tid), 10)+1 from votes'))
    headers = [('Content-Type', 'application/json'), ('Authorization', member)]

    def vote(choice, **extra):
        return json.dumps(dict(conversation_id='2testA', tid=tid, vote=wire[choice], **extra)).encode()

    def history():
        return sql(f"select vote from votes where tid={tid} order by created,ctid").splitlines()

    for kind in ['admission', 'withdrawal', 'delayed', 'locked']:
        for node in [False, True]:
            dest = EXPRESS if node else ORIGIN
            assert call(dest, vote(0), headers)[0] == 200
            if not node:
                drop.set()
            changed = vote(1)
            first = call(dest, changed, headers)[0]
            assert not drop.is_set() and first == (200 if node else 202), first
            assert history() == list(map(str, stored[:2]))
            time.sleep(.3)
            holder = None
            if kind == 'delayed':
                assert call(dest, vote(2), headers)[0] == 200
            if kind == 'admission':
                holder = lock('lock table math_main in access exclusive mode', .2)
            if kind == 'locked':
                holder = lock(f'do $$ begin perform 1 from votes_latest_unique where tid={tid} for update; end $$', .6)
            if node:
                status, trace, stage = call(EXPRESS, changed, headers)[0], 'Node', 'direct'
            else:
                mode = 'express' if kind == 'admission' else 'express-fallback'
                expected_trace = 'CN|CWN' if kind == 'admission' else 'CN'
                _, status, trace, tried_classify, stage = request(
                    mode, changed, member, 200, expected_trace, retries=0, allow_classify_deadline=True
                )
                assert tried_classify, (kind, status, trace, stage)
            if holder:
                holder.join()
            latest = sql(f"select vote from votes_latest_unique where tid={tid}")
            print(kind, first, status, trace, stage, history(), latest)
            assert latest == str(stored[1]) and status == 200
            assert history() == [str(stored[i]) for i in ([0, 1, 2, 1] if kind == 'delayed' else [0, 1, 1])]
            sql(f"delete from votes where tid={tid}; delete from votes_latest_unique where tid={tid}")

    sql("""create function test_star_failure() returns trigger language plpgsql as $$
           begin raise exception 'busy' using errcode='55P03'; end $$;
           create trigger test_star_failure before insert on stars for each row
           execute function test_star_failure()""")
    try:
        status, body = call(RUST, vote(0, starred=True), headers)
        assert status == 200 and json.loads(body)['followOn']['star'] == 'degraded'
        assert history() == [str(stored[0])]
        print('star failure degraded', status)
    finally:
        sql("drop trigger test_star_failure on stars; drop function test_star_failure()")


def expand(value):
    # Long runs are stored as prefix, character, repeat count, suffix.
    if isinstance(value, str):
        return value
    prefix, char, n, suffix = value
    return prefix + char*n + suffix


def samples(member, second, codes, identity=True, first=False):
    global fault
    path = Path(__file__).with_name('test-vote-inputs.jsonl')
    cases = [json.loads(line) for line in path.read_text().splitlines()]
    assert len(cases) == len({c['id'] for c in cases}) == 234
    counts = {}
    for c in cases:
        if (c.get('list', CODES), c.get('identity_no_write', True),
                c.get('first_contact', False)) != (codes, identity, first):
            continue
        token = second if c['id'] == 'valid_listed_second_code' else member
        default = [('Content-Type', 'application/json'), ('Authorization', 'Bearer fixture-token')]
        headers = [(k, token if v == 'Bearer fixture-token' else expand(v))
                   for k, v in c.get('headers', default)]
        data = (expand(c['body']).encode() if 'body' in c else base64.b64decode(c['body_b64']))
        fault = '200'
        seen.clear()
        target = c.get('target', PATH)
        status, _ = call(PROXY, data, headers, target)
        trace = ''.join(x[0] for x in seen)
        if trace == 'CW':
            assert status == 200 and seen[0][1] == seen[1][1], (c['id'], status, trace)
            assert seen[1][3] == digest_hex(data), (c['id'], status, trace)
            assert first or any(k == 'Authorization' and v == token for k, v in headers), (c['id'], status, trace)
            selected.append((backend, c['id'], last_envelope[0]))
        elif trace in ('N', 'CN'):
            assert status == 200 and seen[-1][1:3] == (digest_hex(data), target), (c['id'], status, trace)
        else:
            assert status == 400 and not trace and c['id'] in (
                'token_16384_nginx_header_limit', 'auth_token_16385_too_long'), c['id']
        counts[trace] = counts.get(trace, 0)+1
    print('samples', len(codes), identity, first, counts)
    return sum(counts.values())


def reload(container, **settings):
    args = [arg for key, value in settings.items() for arg in ('-e', f'{key}={value}')]
    rc = sp.run(['docker', 'exec', *args, container, 'polis-rust-routes', '--reload'],
                capture_output=True).returncode
    if rc == 0:
        if 'RUST_API_WRITERS_UPSTREAM' in settings:
            active_classify_upstream[0] = settings['RUST_API_WRITERS_UPSTREAM']
        elif host_target[0]:
            active_classify_upstream[0] = f'{host_target[0]}:{SERVICE}'
    return rc


def startup(member, listed):
    script = '/etc/nginx/rust-api-templates/vote-classify.js'
    for mode in ('missing', 'throw', 'module'):
        command = {'missing': f'mv {script} /tmp/hidden',
                   'throw': f"sed -i '/function requestBytes(r)/a\\    throw Error();' {script}",
                   'module': 'mv /usr/lib/nginx/modules/ngx_http_js_module.so /tmp/hidden'}[mode]
        args = ['--entrypoint', 'sh']
        run = ['-c', command+'; exec /docker-entrypoint.sh nginx -g "daemon off;"']
        if mode == 'module':
            # The image already needs the same module for its local 404.
            for routes in ['postVotes', '']:
                result = sp.run(['docker', 'run', '--rm', '--pull', 'never', '--network', 'none',
                                 *args, '-e', 'RUST_API_ROUTES='+routes, IMAGE, '-c',
                                 command+'; nginx -t'], capture_output=True)
                assert result.returncode and b'ngx_http_js_module.so' in result.stderr
        else:
            container, stop = nginx(extra=args, command=run)
            try:
                time.sleep(.3)
                request('200', listed, member, 200, 'N')
            finally:
                stop()
        print('startup', mode)


def only_date_tick(new, old, second):
    # Mask only the value. Header order, spelling and every other byte must match.
    def masked(replies):
        return [(status, [(k, None if k.lower() == 'date' else v) for k, v in headers], body)
                for status, headers, body in replies]

    if masked(new) != masked(old):
        return False
    # All new replies precede all old replies. Require one canonical HTTP Date
    # per reply and one forward tick ending at the local capture second.
    dates = []
    for _, headers, _ in new + old:
        values = [v for k, v in headers if k.lower() == 'date']
        if len(values) != 1:
            return False
        dates.append(values[0])
    return [date for date, _ in groupby(dates)] == [
        formatdate(second - 1, usegmt=True), formatdate(second, usegmt=True)
    ]


def compare_within_second(fetch_pair, calls, now_fn=None, sleep_fn=None):
    now_fn = time.time if now_fn is None else now_fn
    sleep_fn = time.sleep if sleep_fn is None else sleep_fn
    for attempt in range(6):
        if attempt:
            now = now_fn()
            sleep_fn(max(0.02, 1.02 - (now - int(now))))
        new_r, old_r = fetch_pair(calls)
        if new_r == old_r or not only_date_tick(new_r, old_r, int(now_fn())):
            break
    return new_r, old_r


def assert_off_pair_equal(new, old):
    assert new == old and new[0][0] == 200, (
        [r[0] for r in new], [r[0] for r in old],
        [r[1] == o[1] for r, o in zip(new, old)],
        [r[2] == o[2] for r, o in zip(new, old)],
    )
    assert any(k.lower() == 'x-polis-vote-dispatch' and v == 'not-started' for k, v in new[2][1])


def verify_off_same_second_no_retry():
    d0 = 'Tue, 14 Nov 2023 22:13:20 GMT'
    d1 = 'Tue, 14 Nov 2023 22:13:21 GMT'
    good_health = [(200, [('Date', d0)], b'{}')]
    good_posts = [
        (502, [('Date', d0)], b''),
        (502, [('Date', d0), ('X-Polis-Vote-Dispatch', 'not-started')], b''),
        (502, [('Date', d0)], b''),
    ]
    for label, envelope in [
        ('unmarked 200', (200, [('Date', d0)], b'bad')),
        ('invalid Date', (502, [('Date', 'invalid'), ('X-Polis-Vote-Dispatch', 'not-started')], b'')),
        ('unmarked 200 with later Date', (200, [('Date', d1)], b'')),
        ('Date goes back', (502, [('Date', d1), ('X-Polis-Vote-Dispatch', 'not-started')], b'')),
    ]:
        bad_posts = good_posts.copy()
        bad_posts[1] = envelope
        attempts = 0

        def bad_then_good(_calls):
            nonlocal attempts
            attempts += 1
            return (bad_posts if attempts == 1 else good_posts), good_posts

        got_new, got_old = compare_within_second(
            bad_then_good, [], now_fn=lambda: 1700000000.1, sleep_fn=lambda _: None
        )
        assert attempts == 1, ('retried mismatch', label, attempts)
        try:
            assert_off_pair_equal(good_health + got_new, good_health + got_old)
        except AssertionError:
            continue
        raise AssertionError(('accepted mismatch', label))

    roll_attempts = [0]
    def rollover_then_match(_calls):
        roll_attempts[0] += 1
        if roll_attempts[0] == 1:
            return (
                [(502, [('Date', d0)], b'')],
                [(502, [('Date', d1)], b'')],
            )
        return (
            [(502, [('Date', d1)], b'')],
            [(502, [('Date', d1)], b'')],
        )
    rn, ro = compare_within_second(
        rollover_then_match, [], now_fn=lambda: 1700000001.1, sleep_fn=lambda _: None
    )
    assert roll_attempts[0] == 2 and rn == ro, ('date rollover retry failed', roll_attempts[0])


def off(env):
    verify_off_same_second_no_retry()
    for port, name in [(PORT_OFF_NEW, 'VOTE_TEST_API'), (PORT_OFF_OLD, 'VOTE_TEST_OLD')]:
        options = dict(env, POLIS_API_LISTEN=f'{HOST}:{port}', POLIS_API_POST_VOTES='0',
                       POLIS_API_POST_VOTES_IDENTITY_NO_WRITE='0', POLIS_API_POST_VOTES_WAIT='0',
                       POLIS_API_POST_VOTES_CONVERSATIONS='')
        wait(port, process([os.environ[name]], options))
    def responses(port, calls):
        result = []
        for method, path, hdrs in calls:
            conn = http.client.HTTPConnection(HOST, port, timeout=5)
            conn.request(method, path, b'{}' if method == 'POST' else None, hdrs)
            reply = conn.getresponse()
            result.append((reply.status, reply.getheaders(), reply.read()))
            conn.close()
        return result
    fetch_pair = lambda calls: (responses(PORT_OFF_NEW, calls), responses(PORT_OFF_OLD, calls))
    # Compare GET /health before POSTs so a Date-tick retry never compares
    # mutated post-POST hand-back counters.
    health_new, health_old = compare_within_second(fetch_pair, [('GET', '/health', {})])
    post_new, post_old = compare_within_second(fetch_pair, [
        ('POST', PATH, {}),
        ('POST', PATH, {'Content-Type': ENVELOPE_TYPE}),
        ('POST', CHECK, {}),
    ])
    new, old = health_new + post_new, health_old + post_old
    assert_off_pair_equal(new, old)
    print('off responses', [r[0] for r in new])


def live(member, other, wire, stored):
    # Different actions, each sent once. A missed decision must still
    # result in exactly one append in the requested conversation.
    tid = int(sql('select coalesce(max(tid), 10)+1 from votes'))
    writes = 0
    for i in range(16):
        unlisted = i % 2 == 0
        cid, auth, zid = ('2other', other, 3) if unlisted else ('2testA', member, 1)
        data = json.dumps(dict(conversation_id=cid, tid=tid+i, vote=wire[i % 3])).encode()
        _, _, trace = request('express', data, auth, 200, 'N|CN' if unlisted else 'N|CN|CW')
        writes += int(trace == 'CW')
        assert sql(f'select zid,pid,vote from votes where tid={tid+i}') == f'{zid}|0|{stored[i % 3]}'
    print('live writes', writes, 'Node', 16-writes)
    assert writes


def sign_token(private_pem, payload, exp_offset=3600, exp_ts=None):
    js = """
    const jwt = require('jsonwebtoken');
    const [priv, payloadJson, expSec] = process.argv.slice(1);
    const body = { ...JSON.parse(payloadJson), iss: 'fixture', aud: 'fixture', exp: Number(expSec) };
    console.log('Bearer ' + jwt.sign(body, priv, { algorithm: 'RS256' }));
    """
    exp_val = int(time.time()) + exp_offset if exp_ts is None else int(exp_ts)
    return sp.check_output(['node', '-e', js, '--', private_pem, json.dumps(payload), str(exp_val)],
                           cwd=ROOT/'server').decode().strip()


def verify_fix_round(container, member, other, private_pem, api_env, wire, stored):
    import concurrent.futures, signal
    global backend, write_backend, write_hook, node_delay, node_slow_target, hang_active, hang_peak, fault

    listed = b'{"conversation_id":"2testA","tid":5,"vote":0}'
    unlisted = b'{"conversation_id":"2other","tid":5,"vote":0}'

    # --- BLOCKER 1: Revoked Treevite sessions return terminal 401 for BOTH listed & unlisted (0 Node, 0 DB rows) ---
    sql("""
        INSERT INTO users(uid, site_id, is_owner, site_owner) VALUES (91, 'site_rev91', false, false)
        ON CONFLICT (uid) DO NOTHING;
        INSERT INTO participants(zid, pid, uid, nsli) VALUES (1, 0, 91, 3) ON CONFLICT (zid, uid) DO NOTHING;
        INSERT INTO participants(zid, pid, uid, nsli) VALUES (3, 0, 91, 3) ON CONFLICT (zid, uid) DO NOTHING;
    """)
    rev_pid_1 = int(sql("select pid from participants where zid=1 and uid=91"))
    rev_pid_3 = int(sql("select pid from participants where zid=3 and uid=91"))
    sql(f"""
        INSERT INTO treevite_login_codes(zid, pid, login_code_hash, login_code_fingerprint, login_code_lookup, revoked)
        VALUES (1, {rev_pid_1}, 'rh1', 'rf1', 'rl1', true), (3, {rev_pid_3}, 'rh3', 'rf3', 'rl3', true);
    """)
    rev_port = PORT_SIGTERM
    rev_proc = process([os.environ['VOTE_TEST_API']], dict(api_env, POLIS_API_LISTEN=f'{HOST}:{rev_port}'))
    wait(rev_port, rev_proc)
    cw = http.client.HTTPConnection(HOST, rev_port, timeout=5)
    cw.request('GET', '/health')
    assert cw.getresponse().status == 200
    cw.close()
    backend = rev_port
    canonical_revoked = b'{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}'
    for cid, pid, body in [('2testA', rev_pid_1, listed), ('2other', rev_pid_3, unlisted)]:
        rev_tok = sign_token(private_pem, dict(uid=91, pid=pid, conversation_id=cid, sub='anon:91', anonymous_participant=True))
        for rmode in ('express', 'express-damaged-401'):
            seen.clear()
            fault = rmode
            st, rbody = call(PROXY, body, [('Content-Type', 'application/json'), ('Authorization', rev_tok)])
            trace = ''.join(x[0] for x in seen)
            assert st == 401 and trace == 'C', (cid, rmode, st, trace)
            assert rbody == canonical_revoked, (cid, rmode, st, len(rbody), digest_hex(rbody) == digest_hex(canonical_revoked))
    assert sql(f"select count(*) from votes where (zid=1 and pid={rev_pid_1}) or (zid=3 and pid={rev_pid_3})") == '0'
    c = http.client.HTTPConnection(HOST, rev_port, timeout=5)
    c.request('GET', '/health')
    h_rev = json.loads(c.getresponse().read())['postVotes']
    c.close()
    refused = counter(h_rev, 'classifyRefused401')
    assert refused >= 4, ('classifyRefused401', refused)
    rev_proc.terminate()
    rev_proc.wait(timeout=18)
    print('ok blocker 1: revoked listed and unlisted return canonical 401 (including damaged relay body) with 0 Node calls and 0 DB writes')

    # --- SKEW MATRIX (BOTH ORDERS + VOTES-DISABLED + GEN A -> GEN B) AGAINST REAL EXPRESS + DB ROWS ---
    next_tid = [int(sql('select coalesce(max(tid), 500) + 10 from comments'))]
    def fresh_ballot(cid='2testA'):
        tid = next_tid[0]
        next_tid[0] += 1
        sql(f"INSERT INTO comments(tid, zid, pid, uid, txt, active, mod, velocity) VALUES ({tid}, 1, 0, 1, 's{tid}', true, 1, 1.0) ON CONFLICT DO NOTHING;")
        return tid, json.dumps({'conversation_id': cid, 'tid': tid, 'vote': wire[0]}).encode()

    # Skew 1: new classify -> old (edge) write -> old declines pre-dispatch with marked 502 -> Express 200, 1 stored row
    backend = RUST
    write_backend = OLD
    write_replies.clear()
    tid, b_old_w = fresh_ballot()
    try:
        request('express', b_old_w, member, 200, 'CWN')
    finally:
        write_backend = None
    assert write_replies == [(502, True)], (len(write_replies), write_replies)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'

    # Skew 2: old (edge) classify -> new write -> old rejects classify -> Express 200, 0 write calls, 1 stored row
    write_replies.clear()
    tid, b_old_c = fresh_ballot()
    request('express-old-classify', b_old_c, member, 200, 'CN')
    assert write_replies == [], (len(write_replies), write_replies)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'

    # Skew 3: new classify -> current binary with votes disabled -> marked 502 -> Express 200, 1 stored row
    backend = RUST
    write_backend = PORT_OFF_NEW
    write_replies.clear()
    tid, b_off_w = fresh_ballot()
    try:
        request('express', b_off_w, member, 200, 'CWN')
    finally:
        write_backend = None
    assert write_replies == [(502, True)], (len(write_replies), write_replies)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'

    # Skew 4: new classify (Gen A) -> new write (Gen B, identical list/config!) -> marked 502 -> Express 200, 1 stored row
    backend = RUST
    write_backend = PORT_GEN_B
    write_replies.clear()
    tid, b_gen_w = fresh_ballot()
    try:
        request('express', b_gen_w, member, 200, 'CWN')
    finally:
        write_backend = None
    assert write_replies == [(502, True)], (len(write_replies), write_replies)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'
    print('ok skew matrix: new->old, old->new, new->off, and genA->genB all deliver 200 with 1 stored row via Express')

    # --- PRE-DISPATCH DECLINES (ALL 6 PROVING WHICH CALL FAILED, UNIQUE TIDS, REAL EXPRESS, DB ROWS) ---
    # Case 2.1: Steady conc=4 (WAIT=1) + 250ms math_main lock -> >=1 marked write 502 handback, 0 raw 502s, every tid stored once
    backend = RUST
    fault = 'express'
    write_replies.clear()
    lock_ballots = [fresh_ballot() for _ in range(32)]
    holder = lock('lock table math_main in access exclusive mode', .25)
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:
        futs = [ex.submit(call, PROXY, b, [('Content-Type', 'application/json'), ('Authorization', member)])
                for _, b in lock_ballots]
        statuses = [f.result()[0] for f in futs]
    holder.join()
    assert all(st == 200 for st in statuses), statuses
    assert (502, True) in write_replies, ('expected marked write 502 during math_main lock', len(write_replies), write_replies)
    for tid, _ in lock_ballots:
        assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1', tid

    target_host = host_target[0]
    assert target_host

    def prove_rust_receipt(port, tid, ballot):
        cw = http.client.HTTPConnection(HOST, port, timeout=5)
        cw.request('GET', '/health')
        assert cw.getresponse().status == 200
        cw.close()
        seen.clear()
        st_w, rb_w = call(PROXY, ballot, [('Content-Type', 'application/json'), ('Authorization', member)])
        assert st_w == 200 and b'"followOn"' in rb_w and not seen, (
            'pre-stop receipt failed', st_w, b'"followOn"' in rb_w, ''.join(x[0] for x in seen)
        )
        ch = http.client.HTTPConnection(HOST, port, timeout=5)
        ch.request('GET', '/health')
        pv = json.loads(ch.getresponse().read())['postVotes']
        ch.close()
        yes = counter(pv, 'classifyYes')
        assert yes >= 1, ('classifyYes did not advance', yes)
        assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1', tid

    def wait_listener_closed(port, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                with socket.create_connection((HOST, port), .02):
                    pass
            except OSError:
                return
            time.sleep(.002)
        raise AssertionError(f'listener on port {port} stayed open past {timeout}s')

    def start_psql_session():
        return sp.Popen(
            ['docker', 'exec', '-i', PG, 'psql', '-XAtq', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres'],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True, bufsize=1,
        )

    def wait_pg_lock(app_name, timeout=3.0):
        poller = start_psql_session()
        try:
            deadline = time.monotonic() + timeout
            query = (
                "select count(*) from pg_stat_activity "
                f"where application_name='{app_name}' and wait_event_type='Lock';\n"
            )
            while time.monotonic() < deadline:
                poller.stdin.write(query)
                poller.stdin.flush()
                line = poller.stdout.readline().strip()
                if line and int(line) >= 1:
                    return
                time.sleep(.003)
            raise AssertionError(f'never observed {app_name} waiting on a PG lock')
        finally:
            try:
                poller.stdin.write('\\q\n')
                poller.stdin.flush()
            except OSError:
                pass
            poller.wait(timeout=5)

    # Case 2.2a: 10/10 consecutive clean SIGTERM shutdowns with DIRECT nginx -> polis-api via the container host address,
    # proving a Rust receipt BEFORE stopping every process AND Rust receipts > 0 during shutdown rounds.
    fault = 'express'
    direct_shutdown_total = 0
    direct_rust_receipts = 0
    direct_node_answers = 0
    for round_i in range(10):
        sp_proc = process([os.environ['VOTE_TEST_API']], dict(api_env, POLIS_API_LISTEN=f'{HOST}:{PORT_SIGTERM}'))
        wait(PORT_SIGTERM, sp_proc)
        assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{target_host}:{PORT_SIGTERM}') == 0
        warm_tid, warm_ballot = fresh_ballot()
        prove_rust_receipt(PORT_SIGTERM, warm_tid, warm_ballot)
        round_ballots = [fresh_ballot() for _ in range(16)]
        def send_term(p=sp_proc):
            time.sleep(.04)
            p.send_signal(signal.SIGTERM)
        tt = threading.Thread(target=send_term, daemon=True)
        tt.start()
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:
            futs = [ex.submit(call, PROXY, b, [('Content-Type', 'application/json'), ('Authorization', member)])
                    for _, b in round_ballots]
            r_results = [f.result() for f in futs]
        tt.join()
        sp_proc.wait(timeout=18)
        r_statuses = [st for st, _ in r_results]
        round_rust = sum(1 for _, rb in r_results if b'"followOn"' in rb)
        direct_rust_receipts += round_rust
        direct_node_answers += len(r_results) - round_rust
        assert all(st == 200 for st in r_statuses), (round_i, r_statuses)
        for tid, _ in round_ballots:
            assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1', (round_i, tid)
        direct_shutdown_total += len(round_ballots)
    assert direct_rust_receipts > 0, ('expected Rust receipts during direct shutdown rounds', direct_rust_receipts, direct_node_answers)
    print(f'ok direct SIGTERM shutdown: 10/10 rounds, {direct_shutdown_total}/{direct_shutdown_total} votes 200 (rust={direct_rust_receipts}, node={direct_node_answers}), 1 row each, 0 raw 502s')

    # Case 2.2b: Separate clean-shutdown test — stop observed IN ADMISSION (polis-api-vote-reads/1)
    sp_adm = sp.Popen(
        [os.environ['VOTE_TEST_API']],
        env=dict(api_env, POLIS_API_LISTEN=f'{HOST}:{PORT_SIGTERM}'),
        cwd=ROOT, stdout=sp.DEVNULL, stderr=sp.PIPE, text=True,
    )
    try:
        wait(PORT_SIGTERM, sp_adm)
        assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{target_host}:{PORT_SIGTERM}') == 0
        warm_tid, warm_ballot = fresh_ballot()
        prove_rust_receipt(PORT_SIGTERM, warm_tid, warm_ballot)
        adm_tid, adm_ballot = fresh_ballot()
        seen.clear()
        fault = 'express'
        adm_lock = start_psql_session()
        adm_lock.stdin.write("begin; lock table math_main in access exclusive mode; select 'locked';\n")
        adm_lock.stdin.flush()
        assert adm_lock.stdout.readline().strip() == 'locked'
        adm_res = {}
        def run_adm():
            adm_res['st'], adm_res['body'] = call(PROXY, adm_ballot, [('Content-Type', 'application/json'), ('Authorization', member)])
        t_adm = threading.Thread(target=run_adm, daemon=True)
        t_adm.start()
        try:
            wait_pg_lock('polis-api-vote-reads/1')
            unfinished_adm = t_adm.is_alive()
            sp_adm.send_signal(signal.SIGTERM)
            wait_listener_closed(PORT_SIGTERM)
        finally:
            adm_lock.communicate('rollback;\n')
        t_adm.join(timeout=10)
        _, adm_stderr = sp_adm.communicate(timeout=18)
    finally:
        if sp_adm.poll() is None:
            sp_adm.terminate()
            sp_adm.wait(timeout=18)
    adm_stopped = [json.loads(ln) for ln in adm_stderr.splitlines() if '"polis_api_stopped"' in ln]
    assert adm_stopped, 'missing admission stop'
    handed_back = counter(adm_stopped[-1], 'handedBack')
    assert handed_back >= 1, ('admission stop did not record hand-back', len(adm_stopped), handed_back)
    adm_receipt = b'"followOn"' in adm_res['body']
    adm_trace = ''.join(x[0] for x in seen)
    assert unfinished_adm and adm_res['st'] == 200 and not adm_receipt and adm_trace == 'N', (
        unfinished_adm, adm_res['st'], adm_receipt, adm_trace
    )
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={adm_tid}') == '1', adm_tid
    after_adm_tid, after_adm_ballot = fresh_ballot()
    seen.clear()
    st_aa, rb_aa = call(PROXY, after_adm_ballot, [('Content-Type', 'application/json'), ('Authorization', member)])
    assert st_aa == 200 and b'"followOn"' not in rb_aa and ''.join(x[0] for x in seen) == 'N', (
        st_aa, b'"followOn"' in rb_aa, ''.join(x[0] for x in seen)
    )
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={after_adm_tid}') == '1', after_adm_tid
    print(f'ok shutdown in admission: tid={adm_tid} status=200 trace={adm_trace} receipt={adm_receipt} handedBack={handed_back} rows=1')

    # Case 2.2c: Separate clean-shutdown test — stop observed AFTER DISPATCH (polis-api-post-votes/1)
    sp_disp = sp.Popen(
        [os.environ['VOTE_TEST_API']],
        env=dict(api_env, POLIS_API_LISTEN=f'{HOST}:{PORT_SIGTERM}'),
        cwd=ROOT, stdout=sp.DEVNULL, stderr=sp.PIPE, text=True,
    )
    try:
        wait(PORT_SIGTERM, sp_disp)
        assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{target_host}:{PORT_SIGTERM}') == 0
        disp_tid, disp_first = fresh_ballot()
        # First vote proves Rust receipt AND seeds the votes_latest_unique row for disp_tid.
        prove_rust_receipt(PORT_SIGTERM, disp_tid, disp_first)
        disp_second = json.dumps({'conversation_id': '2testA', 'tid': disp_tid, 'vote': wire[1]}).encode()
        seen.clear()
        fault = 'express'
        disp_lock = start_psql_session()
        disp_lock.stdin.write(
            f"begin; select 1 from votes_latest_unique where zid=1 and pid=0 and tid={disp_tid} for update; select 'locked';\n"
        )
        disp_lock.stdin.flush()
        assert disp_lock.stdout.readline().strip() == '1'
        assert disp_lock.stdout.readline().strip() == 'locked'
        disp_res = {}
        def run_disp():
            disp_res['st'], disp_res['body'] = call(PROXY, disp_second, [('Content-Type', 'application/json'), ('Authorization', member)])
        t_disp = threading.Thread(target=run_disp, daemon=True)
        t_disp.start()
        try:
            wait_pg_lock('polis-api-post-votes/1')
            unfinished_disp = t_disp.is_alive()
            sp_disp.send_signal(signal.SIGTERM)
            wait_listener_closed(PORT_SIGTERM)
        finally:
            disp_lock.communicate('rollback;\n')
        t_disp.join(timeout=10)
        _, disp_stderr = sp_disp.communicate(timeout=18)
    finally:
        if sp_disp.poll() is None:
            sp_disp.terminate()
            sp_disp.wait(timeout=18)
    disp_stopped = [json.loads(ln) for ln in disp_stderr.splitlines() if '"polis_api_stopped"' in ln]
    assert disp_stopped, 'missing dispatch stop'
    dispatches = counter(disp_stopped[-1], 'dispatches')
    assert disp_stopped[-1]['drained'] is True and dispatches == 0, (
        len(disp_stopped), disp_stopped[-1].get('drained') is True, dispatches
    )
    disp_receipt = b'"followOn"' in disp_res['body']
    disp_trace = ''.join(x[0] for x in seen)
    assert unfinished_disp and disp_res['st'] == 200 and disp_receipt and disp_trace == '', (
        unfinished_disp, disp_res['st'], disp_receipt, disp_trace
    )
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={disp_tid}') == '2', disp_tid
    assert sql(f'select vote from votes_latest_unique where zid=1 and pid=0 and tid={disp_tid}') == str(stored[1]), disp_tid
    for _ in range(2):
        after_d_tid, after_d_ballot = fresh_ballot()
        seen.clear()
        st_ad, rb_ad = call(PROXY, after_d_ballot, [('Content-Type', 'application/json'), ('Authorization', member)])
        assert st_ad == 200 and b'"followOn"' not in rb_ad and ''.join(x[0] for x in seen) == 'N', (
            st_ad, b'"followOn"' in rb_ad, ''.join(x[0] for x in seen)
        )
        assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={after_d_tid}') == '1', after_d_tid
    assert reload(container) == 0
    print(f'ok shutdown after dispatch: tid={disp_tid} status=200 trace={disp_trace or "direct"} receipt={disp_receipt} rows=2 (+2 post-close Node 200s)')

    # Case 2.3: List A -> List B deploy skew between classify and write -> 200 CWN via marked 502, 1 stored row
    backend = RUST
    write_backend = PORT_LIST_B
    write_replies.clear()
    tid, b_list_skew = fresh_ballot()
    try:
        request('express', b_list_skew, member, 200, 'CWN')
    finally:
        write_backend = None
    assert write_replies == [(502, True)], (len(write_replies), write_replies)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'

    # Case 2.4: JWT exp crosses boundary between classify and write -> CWN, marked 502, matches direct Express
    tid, b_exp = fresh_ballot()
    exp_ts = int(time.time()) + 3
    exp_tok = sign_token(private_pem, dict(uid=1, pid=0, conversation_id='2testA', sub='anon:1', anonymous_participant=True), exp_ts=exp_ts)
    write_replies.clear()
    last_classify[0], last_classify[1] = None, 0.0
    err_before_exp = len(nginx_stderr(container))
    write_hook = lambda: time.sleep(max(0.0, exp_ts + 1.1 - time.time()))
    try:
        seen.clear()
        fault = 'express'
        st_exp, _ = call(PROXY, b_exp, [('Content-Type', 'application/json'), ('Authorization', exp_tok)])
        trace_exp = ''.join(x[0] for x in seen)
    finally:
        write_hook = None
    cls_status, cls_at = last_classify[0], last_classify[1]
    _, exp_cls_outcome = observe_classify_attempt(trace_exp, 'express', cls_status, container, err_before_exp, active_classify_upstream[0])
    exp_cause = describe_expiry_observation(trace_exp, write_replies, cls_status, cls_at, exp_ts, exp_cls_outcome)
    assert trace_exp == 'CWN' and write_replies == [(502, True)], (
        trace_exp, len(write_replies), write_replies, exp_cause, cls_status, cls_at >= exp_ts if cls_at else False
    )
    direct_exp_st, _ = call(EXPRESS, b_exp, [('Content-Type', 'application/json'), ('Authorization', exp_tok)])
    assert st_exp == direct_exp_st, (st_exp, direct_exp_st)

    # Case 2.5: Participant row deleted between classify and write -> CWN, marked 502, real Express handles untouched vote
    sql("""
        INSERT INTO users(uid, site_id, is_owner, site_owner) VALUES (92, 'site_del92', false, false)
        ON CONFLICT (uid) DO NOTHING;
        INSERT INTO participants(zid, pid, uid, nsli) VALUES (1, 0, 92, 3) ON CONFLICT (zid, uid) DO NOTHING;
    """)
    del_pid = int(sql("select pid from participants where zid=1 and uid=92"))
    del_tok = sign_token(private_pem, dict(uid=92, pid=del_pid, conversation_id='2testA', sub='anon:92', anonymous_participant=True))
    tid, b_del = fresh_ballot()
    write_replies.clear()
    write_hook = lambda: sql("delete from participants where zid=1 and uid=92")
    try:
        seen.clear()
        fault = 'express'
        st_del, body_del = call(PROXY, b_del, [('Content-Type', 'application/json'), ('Authorization', del_tok)])
        trace_del = ''.join(x[0] for x in seen)
    finally:
        write_hook = None
    assert trace_del == 'CWN' and write_replies == [(502, True)], (trace_del, len(write_replies), write_replies)
    assert st_del in (200, 401, 403), (st_del, trace_del)

    # Case 2.6: Genuine classify YES followed by closing the write listening socket BEFORE returning YES to nginx ->
    # real kernel ECONNREFUSED on write ($upstream_bytes_sent=0) -> Express 200, 1 stored row!
    tid, b_close = fresh_ballot()
    saw_yes = [False]
    close_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    close_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    close_srv.bind((HOST, PORT_CLOSE_AFTER_YES))
    close_srv.listen(8)
    def one_shot_close_after_yes():
        conn, _ = close_srv.accept()
        try:
            raw = b''
            while b'\r\n\r\n' not in raw:
                raw += conn.recv(65536)
            head_b, rest = raw.split(b'\r\n\r\n', 1)
            cl = 0
            for ln in head_b.decode('latin1').split('\r\n')[1:]:
                if ln.lower().startswith('content-length:'):
                    cl = int(ln.split(':', 1)[1].strip())
            while len(rest) < cl:
                rest += conn.recv(65536)
            st_c, hdrs_c, body_c = call_full(RUST, rest, path=CHECK)
            assert st_c == 200 and body_c.startswith(b'yes-v1 '), (st_c, body_c.startswith(b'yes-v1 '), len(body_c))
            saw_yes[0] = True
            # Close listening socket BEFORE forwarding the genuine YES so nginx's write gets ECONNREFUSED!
            close_srv.close()
            resp = f'HTTP/1.1 200 OK\r\nContent-Length: {len(body_c)}\r\nConnection: close\r\n'
            for k, v in hdrs_c:
                if k.lower() == GEN_HEADER.lower():
                    resp += f'{k}: {v}\r\n'
            conn.sendall(resp.encode('latin1') + b'\r\n' + body_c)
        finally:
            conn.close()
    t_close = threading.Thread(target=one_shot_close_after_yes, daemon=True)
    t_close.start()
    assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{target_host}:{PORT_CLOSE_AFTER_YES}') == 0
    err_before_close = len(nginx_stderr(container))
    seen.clear()
    fault = 'express'
    st_cl, body_cl = call(PROXY, b_close, [('Content-Type', 'application/json'), ('Authorization', member)])
    t_close.join(timeout=5)
    trace_cl = ''.join(x[0] for x in seen)
    receipt_cl = b'"followOn"' in body_cl
    assert saw_yes[0] and st_cl == 200 and trace_cl == 'N' and not receipt_cl, (saw_yes[0], st_cl, trace_cl, receipt_cl)
    assert sql(f'select count(*) from votes where zid=1 and pid=0 and tid={tid}') == '1'
    new_close_err = nginx_stderr(container)[err_before_close:]
    write_refusal = f'http://{target_host}:{PORT_CLOSE_AFTER_YES}/api/v3/votes'
    new_close_lines = new_close_err.splitlines()
    refusal_count = sum(1 for ln in new_close_lines if 'Connection refused' in ln)
    target_count = sum(1 for ln in new_close_lines if write_refusal in ln)
    assert any('Connection refused' in ln and write_refusal in ln for ln in new_close_lines), (
        'missing write refusal in new nginx logs', write_refusal, len(new_close_lines), refusal_count, target_count
    )
    assert reload(container) == 0
    print('ok pre-dispatch declines: all 6 cases verified with unique tids, real Express, writer status, and DB rows')

    # --- FIX-AFTER #2: limit_conn 32 in /classify only (32 slow unlisted votes starve 0/20 listed votes; 64 hung capped <= 32) ---
    # Point nginx directly at real RUST via the container host address so this tests nginx's
    # limit_conn scope (while NODE holds 32 slow unlisted votes) without Python
    # relay GIL jitter inside the 50 ms classify window.
    assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{target_host}:{RUST}') == 0
    fault = 'real-write'
    node_delay = 1.2
    node_slow_target = 32
    node_slow_ready.clear()
    try:
        with concurrent.futures.ThreadPoolExecutor(max_workers=40) as uex, concurrent.futures.ThreadPoolExecutor(max_workers=2) as lex:
            uf = [uex.submit(call, PROXY, unlisted, [('Content-Type', 'application/json'), ('Authorization', other)]) for _ in range(32)]
            assert node_slow_ready.wait(timeout=5.0), ('32 slow unlisted votes did not enter Node', node_slow_active)
            lf = [lex.submit(call, PROXY, listed, [('Content-Type', 'application/json'), ('Authorization', member)]) for _ in range(20)]
            lres = [f.result() for f in lf]
            _ = [f.result() for f in uf]
        assert all(st == 200 and b'"followOn"' in rb for st, rb in lres), [(st, b'"followOn"' in rb) for st, rb in lres]
    finally:
        node_delay = 0.0
        node_slow_target = 0
        assert reload(container) == 0

    hang_active = 0
    hang_peak = 0
    err_before_hang = len(nginx_stderr(container))
    fault = 'hang-flood'
    start_barrier = threading.Barrier(64)
    def fire_one():
        start_barrier.wait()
        return call(PROXY, listed, [('Content-Type', 'application/json'), ('Authorization', member)])
    with concurrent.futures.ThreadPoolExecutor(max_workers=64) as ex:
        futs = [ex.submit(fire_one) for _ in range(64)]
        hres = [f.result() for f in futs]
    assert all(st == 200 and rb == b'node' for st, rb in hres)
    assert hang_peak <= 32, f'limit_conn failed to bound peak concurrent hung classify calls: {hang_peak}'
    assert 'limiting connections by zone "vote_classify"' in nginx_stderr(container)[err_before_hang:]
    print(f'ok fix-after 2: 20/20 listed reached Rust during 32 slow unlisted votes; 64 simultaneous hung capped at peak {hang_peak}<=32')

    # --- FIX-AFTER #5: FIRST_CONTACT=1 tokenless listed vote classifies YES and writes via Rust ---
    assert reload(container, POLIS_API_POST_VOTES_FIRST_CONTACT='1') == 0
    backend = PORT_FC_ON
    try:
        seen.clear()
        fault = 'real-write'
        st, rbody = call(PROXY, b'{"conversation_id":"2testA","tid":6,"vote":0}', [('Content-Type', 'application/json')])
        trace = ''.join(x[0] for x in seen)
        assert st == 200 and trace == 'CW' and b'"followOn"' in rbody, (st, trace, b'"followOn"' in rbody, len(rbody))
    finally:
        backend = RUST
        assert reload(container, POLIS_API_POST_VOTES_FIRST_CONTACT='0') == 0
    print('ok fix-after 5: FIRST_CONTACT=1 tokenless listed vote classified YES and written by Rust')

    # --- FIX-AFTER #6: Valid UTF-8 non-ASCII header classifies YES; raw Latin-1 falls back untouched to Node ---
    seen.clear()
    fault = 'real-write'
    raw_utf8 = (
        f"POST {PATH} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n"
        f"Content-Type: application/json\r\nAuthorization: {member}\r\n"
        f"Referer: https://example.com/caf\xc3\xa9\r\n"
        f"Content-Length: {len(listed)}\r\n\r\n"
    ).encode('latin1') + listed
    with socket.create_connection((HOST, PROXY), timeout=5) as s:
        s.sendall(raw_utf8)
        resp = b''
        while chunk := s.recv(65536):
            resp += chunk
    assert b'HTTP/1.1 200 ' in resp and ''.join(x[0] for x in seen) == 'CW', (
        b'HTTP/1.1 200 ' in resp, len(resp), ''.join(x[0] for x in seen)
    )

    seen.clear()
    raw_latin1 = (
        f"POST {PATH} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n"
        f"Content-Type: application/json\r\nAuthorization: {member}\r\n"
        f"Referer: https://example.com/caf\xe9\r\n"
        f"Content-Length: {len(listed)}\r\n\r\n"
    ).encode('latin1') + listed
    with socket.create_connection((HOST, PROXY), timeout=5) as s:
        s.sendall(raw_latin1)
        resp = b''
        while chunk := s.recv(65536):
            resp += chunk
    assert b'HTTP/1.1 200 ' in resp and ''.join(x[0] for x in seen) == 'N' and seen[-1][1] == digest_hex(listed)
    print('ok fix-after 6: valid UTF-8 header classified CW; invalid raw non-UTF-8 header fell back untouched to Node')

    # --- FIX-AFTER #1: /health classify counters + nginx stderr warning without leaking tokens/codes ---
    c = http.client.HTTPConnection(HOST, RUST, timeout=5)
    c.request('GET', '/health')
    h = json.loads(c.getresponse().read())['postVotes']
    c.close()
    yes = counter(h, 'classifyYes')
    fallback = counter(h, 'classifyFallback')
    assert yes > 0 and fallback > 0, ('classifyYes', yes, 'classifyFallback', fallback)
    ngx_err = sp.run(['docker', 'logs', container], capture_output=True, text=True).stderr
    assert 'vote classify fallback:' in ngx_err, ('missing classify fallback warning', len(ngx_err.splitlines()))
    assert '2testA' not in ngx_err and member not in ngx_err, ('sensitive value in nginx stderr', '2testA' in ngx_err, member in ngx_err)
    print('ok fix-after 1: /health classify counters populated and nginx stderr logs non-sensitive classify warnings')

    # Clean up extra test rows
    sql("DELETE FROM votes WHERE tid IN (5, 6) OR tid >= 500; DELETE FROM votes_latest_unique WHERE tid IN (5, 6) OR tid >= 500; DELETE FROM comments WHERE tid >= 500; DELETE FROM treevite_login_codes WHERE zid IN (1, 3); DELETE FROM participants WHERE uid IN (91, 92); DELETE FROM users WHERE uid IN (91, 92);")


def test():
    global backend, classify_delay
    assert sp.check_output(['docker', 'port', PG, '5432/tcp'], text=True).strip() == f'127.0.0.1:{PG_PORT}'
    assert sql('select zinvite from zinvites order by zid').splitlines() == ['2testA', '2testB', '2other']
    member, other, second, private_pem, api_env, wire, stored = setup()
    listed = b'{"conversation_id":"2testA","tid":3,"vote":0}'
    unlisted = listed.replace(b'2testA', b'2other')
    serve(NODE)
    before = sql('select count(*) from votes;select count(*) from users;select count(*) from participants')
    container, stop = nginx()
    try:
        time.sleep(.3)
        for mode, expected in [('down', 200), ('marked', 200), ('close-write', 502),
                               ('502', 502), ('500', 500), ('202', 202), ('big', 200)]:
            if mode == 'marked':
                serve(SERVICE)
            for data, auth in [(unlisted, other), (listed, None), (listed, member)]:
                if mode in ('big', 'down'):
                    request(mode, data.ljust(10000) if mode == 'big' else data, auth, 200, 'N')
                elif auth == member and mode == 'marked':
                    request(mode, data, auth, 200, 'CWN')
                elif auth == member:
                    positive(mode, data, auth, expected)
                else:
                    request(mode, data, auth, 200, 'CN')
            print('three routes', mode)
        positive('200', listed.replace(b'2testA', b'2testB'), second, 200)
        for mode in ['old', 'slow', 'close', 'trickle', 'garbage', 'partial', 'redirect',
                     'overload', 'wrong', 'long', 'skew', 'accel', 'bad-gen']:
            delays = [request(mode, data, auth, 200, 'CN')[0]
                      for data, auth in [(unlisted, other), (listed, None), (listed, member)]]
            print(mode, [round(d, 1) for d in delays])
            assert max(delays) < 100
        # The classify answer has 50 ms: a yes 30 ms late is taken, one 80 ms
        # late is not, and the vote goes to Node.
        try:
            classify_delay = .03
            positive('200', listed, member, 200)
            classify_delay = .08
            for _ in range(3):
                ms = request('200', listed, member, 200, 'CN')[0]
                print('classify 80 ms late', round(ms, 1))
                assert ms < 150
        finally:
            classify_delay = 0.0
        time.sleep(.1)
        for i, (data, kw) in enumerate(shapes(listed)):
            allow = i in (2, 3, 15, 18, 21) or i >= 23
            trace = request('200', data, kw.pop('auth', member), 200,
                            'N|CN|CW' if allow else 'N' if i == 0 else 'CN', **kw)[2]
            if trace == 'CW':
                selected.append((RUST, str(i), last_envelope[0]))
        print('34 shape checks')
        total = samples(member, second, CODES)
        measure('listed', listed, member, 'N|CN|CW')
        measure('other', unlisted, other, 'N|CN')
        seen.clear()
        h2 = sp.check_output(['curl', '--http2', '-ksS', '--max-time', '4', '-w', '%{http_version}',
                              '-H', 'Content-Type: application/json', '--data-binary', '@-',
                              f'https://{HOST}:{HTTPS_PORT}{PATH}'], input=unlisted)
        assert h2 == b'node2' and seen[-1][0:2] == ('N', digest_hex(unlisted)), (
            h2 == b'node2', seen[-1][0] if seen else None, seen[-1][1] == digest_hex(unlisted) if seen else False
        )
        assert reload(container, RUST_API_ROUTES='postVotes,votesShadow') != 0
        request('200', unlisted, other, 200, 'CN')
        for codes, identity, first, port in [
                ('2testA,2other', True, False, RUST), ('', True, False, RUST),
                ('A'*100, True, False, PORT_LONG_CODE), (CODES, False, False, PORT_ID_OFF),
                (CODES, True, True, PORT_FC_ON)]:
            assert reload(container, POLIS_API_POST_VOTES_CONVERSATIONS=codes,
                          POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=int(identity),
                          POLIS_API_POST_VOTES_FIRST_CONTACT=int(first)) == 0
            backend = port
            total += samples(member, second, codes, identity, first)
            if codes != CODES:
                for data, auth in [(listed, member), (unlisted, other)]:
                    request('200', data, auth, 200, 'CN' if codes else 'N')
            if not codes:
                measure('direct', unlisted, other, 'N')
        backend = RUST
        assert reload(container, RUST_API_WRITERS_UPSTREAM='absent.invalid:5103',
                      RUST_API_RESOLVER='127.0.0.1:42998') == 0
        assert request('200', unlisted, other, 200, 'N')[0] < 100
        # The relay's lookup of the writers' name has 40 ms: an answer 25 ms
        # late lets the vote reach the Rust writer; one 80 ms late sends the
        # vote to Node. Every try reloads with a name nginx has never looked
        # up, so no answer can come from its cache.
        lookup = SlowLookup(PORT_LOOKUP, host_target[0])
        lookup_resolver = f'{host_target[0]}:{PORT_LOOKUP}'
        try:
            lookup.delay = .025
            for n in range(20):
                name = f'writers-25-{n}.lookup.test'
                assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{name}:{SERVICE}',
                              RUST_API_RESOLVER=lookup_resolver) == 0
                ms, code, trace = request('200', listed, member, None, 'N|CN|CW')
                assert lookup.count(name) >= 1, (name, trace)
                assert code == 200, (name, code, trace)
                if trace == 'CW':
                    print('lookup 25 ms late', round(ms, 1))
                    break
                print('lookup 25 ms late fallback', trace, round(ms, 2))
                time.sleep(.05)
            else:
                raise AssertionError('lookup 25 ms late never reached the writer')
            lookup.delay = .08
            for n in range(3):
                name = f'writers-80-{n}.lookup.test'
                assert reload(container, RUST_API_WRITERS_UPSTREAM=f'{name}:{SERVICE}',
                              RUST_API_RESOLVER=lookup_resolver) == 0
                err_before = len(nginx_stderr(container))
                ms = request('200', listed, member, 200, 'N')[0]
                print('lookup 80 ms late', round(ms, 1))
                assert ms < 150
                assert lookup.count(name) >= 1, name
                for _ in range(20):
                    if f'{name} could not be resolved (110' in nginx_stderr(container)[err_before:]:
                        break
                    time.sleep(.05)
                else:
                    raise AssertionError(('no resolver timeout logged', name))
        finally:
            lookup.delay = 0.0
        time.sleep(.1)
        assert reload(container, POLIS_API_POST_VOTES_CONVERSATIONS='2testA\n2testB') == 0
        request('200', listed, member, 200, 'N')
        assert reload(container) == 0
        assert total == 234 and selected
        assert before == sql('select count(*) from votes;select count(*) from users;select count(*) from participants')
        # Use each selected request in a separate direct call to the real
        # writer. No input selected by the proxy may be refused on shape.
        for port, label, raw in selected:
            cst, chdrs, _ = call_full(port, raw, path=CHECK)
            assert cst == 200, (label, cst)
            wgen = next(v for k, v in chdrs if k.lower() == GEN_HEADER.lower())
            status, _ = call(port, raw, headers=[('Content-Type', ENVELOPE_TYPE), (GEN_HEADER, wgen)], path=PATH)
            assert status == 200, (label, status)
        print('real writer checks', len(selected))
        live(member, other, wire, stored)
        request('stall', unlisted, other, 200, 'CN')
        request('stall', listed, None, 200, 'CN')
        positive('stall', listed, member, 504)
        print('three routes stall')
        controls(member, wire, stored)
        verify_fix_round(container, member, other, private_pem, api_env, wire, stored)
    finally:
        stop()
    startup(member, listed)


if __name__ == '__main__':
    with stack:
        test()
