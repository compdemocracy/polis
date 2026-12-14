#!/usr/bin/env python3
"""Test the private vote protocol through nginx and two real API binaries.

Use a disposable migrated PostgreSQL database with the three conversations
and one member per conversation from the fixture below. All ports are local.
The only key pair is generated in memory for this test.
"""
import base64
from contextlib import ExitStack
import hashlib
import http.client
import http.server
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
WRITE = '/_polis/v1/votes/write'
HOST = '127.0.0.1'
PROXY, NODE, SERVICE, RUST, OLD, EXPRESS = range(42500, 42506)
DB = 'postgres://postgres@127.0.0.1:42517/postgres'
CODES = '2testA,2testB'
IMAGE = os.environ['NGINX_TEST_IMAGE']
PG = os.environ['VOTE_TEST_PG']
ORIGIN = 42506
drop = threading.Event()
backend = RUST
selected = []
seen = []
fault = ''
stack = ExitStack()


def sql(query):
    return sp.check_output(['docker', 'exec', '-i', PG, 'psql', '-XAtq', '-v',
                            'ON_ERROR_STOP=1', '-U', 'postgres'], input=query.encode()).decode().strip()


def call(port, body, headers=(), path=PATH, chunk=False):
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
        return reply.status, reply.read()
    finally:
        c.close()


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
        data = self.rfile.read(int(self.headers['Content-Length']))
        mode = fault
        if self.server.server_port == NODE:
            seen.append(('N', data, self.path, self.headers.get('Authorization')))
            if mode.startswith('express'):
                status, data = call(EXPRESS, data, [(k, v) for k, v in self.headers.items()
                                                     if k.lower() not in ('host','content-length')], self.path)
            else:
                status, data = 200, b'node'
        else:
            assert self.path in (CHECK, WRITE)
            checking = self.path == CHECK
            seen.append(('C' if checking else 'W', data))
            if checking and mode == 'express-fallback':
                status, data = 503, b''
            elif checking and mode == 'old':
                status, data = call(OLD, data, path=CHECK)
            elif checking and mode in ('slow', 'close', 'trickle', 'garbage', 'partial', 'redirect',
                                        'overload', 'wrong', 'long', 'skew', 'accel'):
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
                    status, data = call(RUST, data[:32] + b'f'*64 + data[96:], path=CHECK)
                else:
                    yes = b'yes-v1 ' + hashlib.sha256(data).hexdigest().encode()
                    if mode == 'partial':
                        self.wfile.write(b'HTTP/1.0 200 OK\r\nContent-Length: 71\r\n\r\n' + yes[:70])
                        return
                    status = {'redirect': 302, 'overload': 503}.get(mode, 200)
                    data = {'wrong': b'yes-v1 ' + b'a'*64, 'long': yes+b'x'}.get(mode, yes)
            elif checking or mode.startswith('express'):
                status, data = call(backend, data, path=self.path)
            elif mode == 'close-write':
                return
            elif mode == 'stall':
                time.sleep(10)
                return
            else:
                status, data = (502 if mode == 'marked' else int(mode)), b'write'
        self.send_response(status)
        if mode == 'marked' and self.path == WRITE:
            self.send_header('X-Polis-Vote-Dispatch', 'not-started')
        if mode == 'accel' and self.path == CHECK:
            self.send_header('X-Accel-Redirect', WRITE)
        if mode == 'redirect':
            self.send_header('Location', WRITE)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def serve(port):
    server = http.server.ThreadingHTTPServer((HOST, port), Relay)
    stack.callback(server.server_close)
    stack.callback(server.shutdown)
    threading.Thread(target=server.serve_forever, daemon=True).start()


def nginx(codes=CODES, target=None, extra=(), command=()):
    target = target or sp.check_output([
        'docker', 'run', '--rm', '--pull', 'never', '--add-host', 'server:host-gateway',
        '--entrypoint', 'getent', IMAGE, 'hosts', 'server']).decode().split()[0]
    args = ['docker', 'run', '-d', '--rm', '--pull', 'never',
            '--add-host', 'server:host-gateway', '--add-host', 'file-server:127.0.0.1',
            '--add-host', 'client-participation-alpha:127.0.0.1',
            '-p', f'{HOST}:{PROXY}:80', '-p', f'{HOST}:42508:443', '-e', f'API_SERVER_PORT={NODE}',
            '-e', 'RUST_API_ROUTES=pca2,postVotes,commentsShadow,delphiTopicMap,commentsReadShadow,nextCommentShadow',
            '-e', f'RUST_API_WRITERS_UPSTREAM={target}:{SERVICE}',
            '-e', 'POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1',
            '-e', 'POLIS_API_POST_VOTES_WAIT=1', '-e', f'POLIS_API_POST_VOTES_CONVERSATIONS={codes}']
    container = sp.check_output([*args, *extra, IMAGE, *command]).decode().strip()
    def shutdown():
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
    for port, options in [(42510, dict(POLIS_API_POST_VOTES_IDENTITY_NO_WRITE='0')),
                          (42511, dict(POLIS_API_POST_VOTES_FIRST_CONTACT='1', JWT_PRIVATE_KEY=private)),
                          (42512, dict(POLIS_API_POST_VOTES_CONVERSATIONS='A'*100))]:
        special = dict(env, POLIS_API_LISTEN=f'{HOST}:{port}', **options)
        wait(port, process([os.environ['VOTE_TEST_API']], special))
    proxy = socketserver.ThreadingTCPServer((HOST, 42507), CommitConnection, bind_and_activate=False)
    proxy.allow_reuse_address = True
    proxy.daemon_threads = True
    proxy.server_bind()
    proxy.server_activate()
    stack.callback(proxy.server_close)
    stack.callback(proxy.shutdown)
    threading.Thread(target=proxy.serve_forever, daemon=True).start()
    origin = dict(env, POLIS_API_LISTEN=f'{HOST}:{ORIGIN}',
                  POLIS_API_POST_VOTES_DATABASE_URL=DB.replace('42517', '42507')+'?sslmode=disable')
    wait(ORIGIN, process([os.environ['VOTE_TEST_API']], origin))
    app = "const a=require('./app');a.appReady.then(()=>a.default.listen(%d,'127.0.0.1'))" % EXPRESS
    wait(EXPRESS, process(node+[app], dict(env, NODE_ENV='test', JWT_PRIVATE_KEY=private), ROOT/'server'))
    return member, other, second, wire, stored


def request(mode, body, auth, expected, calls, ct='application/json', path=PATH, chunk=False, extra=(), retries=4):
    global fault
    fault = mode
    headers = [('Content-Type', ct)] if ct else []
    if auth is not None:
        headers.append(('Authorization', auth))
    headers.extend(extra)
    seen.clear()
    start = time.monotonic()
    status, reply = call(PROXY, body, headers, path, chunk)
    elapsed = 1000*(time.monotonic()-start)
    if elapsed > 10 and len(seen) == 1 and seen[0][0] == 'N':
        # A timed-out classification may still arrive at the test relay.
        time.sleep(.05)
        if len(seen) == 2 and seen[1][0] == 'C':
            seen.reverse()
    trace = ''.join(x[0] for x in seen)
    if retries and trace == 'N' and calls == 'CN' and expected == 200 and elapsed >= 9 and not mode.startswith('express'):
        print('deadline before relay', mode, round(elapsed, 2))
        assert seen[0][1:] == (body, path, auth)
        return request(mode, body, auth, expected, calls, ct, path, chunk, extra, retries-1)
    assert (expected is None or expected == status) and trace in calls.split('|'), (mode, status, trace, expected, calls, elapsed)
    for event in seen:
        if event[0] == 'N':
            assert event[1:] == (body, path, auth)
        else:
            assert event[1] == seen[0][1]
            assert event[1][96:].startswith(f'POST {path} HTTP/1.0\r\n'.encode())
            assert event[1].split(b'\r\n\r\n', 1)[1] == body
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
        with socket.create_connection((HOST, 42517)) as pg:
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
                status, trace = call(EXPRESS, changed, headers)[0], 'Node'
            else:
                mode = 'express' if kind == 'admission' else 'express-fallback'
                _, status, trace = request(mode, changed, member, 200, 'CN')
            if holder:
                holder.join()
            latest = sql(f"select vote from votes_latest_unique where tid={tid}")
            print(kind, first, status, trace, history(), latest)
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
            assert status == 200 and seen[0][1] == seen[1][1]
            assert seen[1][1].split(b'\r\n\r\n', 1)[1] == data
            assert any(k == 'Authorization' and v == token for k, v in headers)
            selected.append((backend, c['id'], seen[1][1]))
        elif trace in ('N', 'CN'):
            assert status == 200 and seen[-1][1:3] == (data, target)
        else:
            assert status == 400 and not trace and c['id'] in (
                'token_16384_nginx_header_limit', 'auth_token_16385_too_long'), c['id']
        counts[trace] = counts.get(trace, 0)+1
    print('samples', len(codes), identity, first, counts)
    return sum(counts.values())


def reload(container, **settings):
    args = [arg for key, value in settings.items() for arg in ('-e', f'{key}={value}')]
    return sp.run(['docker', 'exec', *args, container, 'polis-rust-routes', '--reload'],
                  capture_output=True).returncode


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


def off(env):
    for port, name in [(42513, 'VOTE_TEST_API'), (42514, 'VOTE_TEST_OLD')]:
        options = dict(env, POLIS_API_LISTEN=f'{HOST}:{port}', POLIS_API_POST_VOTES='0',
                       POLIS_API_POST_VOTES_IDENTITY_NO_WRITE='0', POLIS_API_POST_VOTES_WAIT='0',
                       POLIS_API_POST_VOTES_CONVERSATIONS='')
        wait(port, process([os.environ[name]], options))
    def responses(port):
        result = []
        for method, path in [('GET', '/health'), ('POST', PATH), ('POST', CHECK), ('POST', WRITE)]:
            conn = http.client.HTTPConnection(HOST, port, timeout=5)
            conn.request(method, path, b'{}' if method == 'POST' else None)
            reply = conn.getresponse()
            result.append((reply.status, reply.getheaders(), reply.read()))
            conn.close()
        return result
    # Compare within a single HTTP Date tick, including the Date itself.
    for _ in range(3):
        second = int(time.time())
        new, old = responses(42513), responses(42514)
        if int(time.time()) == second:
            break
    assert new == old and new[0][0] == 200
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


def test():
    global backend
    assert sp.check_output(['docker', 'port', PG, '5432/tcp'], text=True).strip() == f'{HOST}:42517'
    assert sql('select zinvite from zinvites order by zid').splitlines() == ['2testA', '2testB', '2other']
    member, other, second, wire, stored = setup()
    listed = b'{"conversation_id":"2testA","tid":3,"vote":0}'
    unlisted = listed.replace(b'2testA', b'2other')
    serve(NODE)
    before = sql('select count(*) from votes;select count(*) from users;select count(*) from participants')
    container, stop = nginx()
    try:
        time.sleep(.3)
        for mode, expected in [('down', 200), ('marked', 502), ('close-write', 502),
                               ('502', 502), ('500', 500), ('202', 202), ('big', 200)]:
            if mode == 'marked':
                serve(SERVICE)
            for data, auth in [(unlisted, other), (listed, None), (listed, member)]:
                if mode in ('big', 'down'):
                    request(mode, data.ljust(10000) if mode == 'big' else data, auth, 200, 'N')
                elif auth == member:
                    positive(mode, data, auth, expected)
                else:
                    request(mode, data, auth, 200, 'CN')
            print('three routes', mode)
        positive('200', listed.replace(b'2testA', b'2testB'), second, 200)
        for mode in ['old', 'slow', 'close', 'trickle', 'garbage', 'partial', 'redirect',
                     'overload', 'wrong', 'long', 'skew', 'accel']:
            delays = [request(mode, data, auth, 200, 'CN')[0]
                      for data, auth in [(unlisted, other), (listed, None), (listed, member)]]
            print(mode, [round(d, 1) for d in delays])
            assert max(delays) < 100
        for i, (data, kw) in enumerate(shapes(listed)):
            allow = i in (2, 3, 15, 18, 21) or i >= 23
            trace = request('200', data, kw.pop('auth', member), 200,
                            'N|CN|CW' if allow else 'N' if i == 0 else 'CN', **kw)[2]
            if trace == 'CW':
                selected.append((RUST, str(i), seen[1][1]))
        print('34 shape checks')
        total = samples(member, second, CODES)
        measure('listed', listed, member, 'N|CN|CW')
        measure('other', unlisted, other, 'N|CN')
        seen.clear()
        h2 = sp.check_output(['curl', '--http2', '-ksS', '--max-time', '4', '-w', '%{http_version}',
                              '-H', 'Content-Type: application/json', '--data-binary', '@-',
                              f'https://{HOST}:42508{PATH}'], input=unlisted)
        assert h2 == b'node2' and seen[-1][0:2] == ('N', unlisted)
        assert reload(container, RUST_API_ROUTES='postVotes,votesShadow') != 0
        request('200', unlisted, other, 200, 'CN')
        for codes, identity, first, port in [
                ('2testA,2other', True, False, RUST), ('', True, False, RUST),
                ('A'*100, True, False, 42512), (CODES, False, False, 42510),
                (CODES, True, True, 42511)]:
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
        assert reload(container, POLIS_API_POST_VOTES_CONVERSATIONS='2testA\n2testB') == 0
        request('200', listed, member, 200, 'N')
        assert reload(container) == 0
        assert total == 234 and selected
        assert before == sql('select count(*) from votes;select count(*) from users;select count(*) from participants')
        # Use each selected request in a separate direct call to the real
        # writer. No input selected by the proxy may be refused on shape.
        for port, label, raw in selected:
            status, _ = call(port, raw, path=WRITE)
            assert status == 200, (label, status)
        print('real writer checks', len(selected))
        live(member, other, wire, stored)
        request('stall', unlisted, other, 200, 'CN')
        request('stall', listed, None, 200, 'CN')
        positive('stall', listed, member, 504)
        print('three routes stall')
        controls(member, wire, stored)
    finally:
        stop()
    startup(member, listed)


if __name__ == '__main__':
    with stack:
        test()
