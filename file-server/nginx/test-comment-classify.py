#!/usr/bin/env python3
"""Comment routing test. Use only a disposable, migrated PostgreSQL container.
The postgres database needs two users and four conversations (ordinary, strict,
unlisted, owner seed), each with user one as participant zero. Two new copies
isolate the candidate and Express control. No messages leave this test.
"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import socket
import statistics
import subprocess as sp
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
BASE = int(os.environ['COMMENT_TEST_BASE'])
NODE, SERVICE, RUST, OLD, EXPRESS, CONTROL, OTHER, STOP, OFF, OLD_OFF = range(BASE+1, BASE+11)
PROXY = BASE+13
HOST = '127.0.0.1'
IMAGE = os.environ['NGINX_TEST_IMAGE']
PG = os.environ['COMMENT_TEST_PG']
API = os.environ['COMMENT_TEST_API']
BEFORE = os.environ['COMMENT_TEST_OLD']
PATH = '/api/v3/comments'
CHECK = '/_polis/v1/comments/classify'
TYPE = 'application/vnd.polis.comment-envelope+http'
GEN = 'X-Polis-Comment-Writer-Gen'
MARK = 'X-Polis-Comment-Dispatch'
REFUSAL = 'X-Polis-Comment-Classify'
CODES = '2seed,2testB,2testA'
SETTINGS = dict(POLIS_API_POST_COMMENTS_CONVERSATIONS=CODES,
                POLIS_API_POST_COMMENTS_IDENTITY_NO_WRITE='1',
                POLIS_API_POST_COMMENTS_FIRST_CONTACT='1',
                POLIS_API_POST_COMMENTS_WAIT='1', POLIS_API_POST_COMMENTS_SEEDS='1')
stack = ExitStack()
mode = 'real'
events = []
answers = []
mail = {EXPRESS: [], CONTROL: []}
local_mail = []


def database(name):
    return f'postgres://postgres@{HOST}:{BASE+17}/{name}'


def sql(db, query):
    return sp.check_output(['docker', 'exec', '-i', PG, 'psql', '-XAtq', '-v', 'ON_ERROR_STOP=1',
                            '-U', 'postgres', db], input=query.encode()).decode().strip()


def start(args, env, port):
    child = sp.Popen(args, cwd=ROOT/'server', env=env, stdout=sp.DEVNULL)

    def stop():
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=18)
    stack.callback(stop)
    wait(port, child)
    return child


def wait(port, child=None):
    for _ in range(200):
        if child:
            assert child.poll() is None, port
        try:
            socket.create_connection((HOST, port), .1).close()
            return
        except OSError:
            time.sleep(.05)
    raise AssertionError(port)


def call(port, data=None, headers=None, path=PATH):
    conn = http.client.HTTPConnection(HOST, port, timeout=12)
    try:
        conn.request('GET' if data is None else 'POST', path, data, headers or {})
        reply = conn.getresponse()
        return reply.status, reply.headers, reply.read()
    finally:
        conn.close()


def health(port):
    return json.loads(call(port, path='/health')[2])['postComments']


class Relay(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = self.rfile.read(int(self.headers['Content-Length']))
        if self.path == '/v2/email/outbound-emails':
            msg = json.loads(data)
            simple = msg['Content']['Simple']
            assert msg['FromEmailAddress'] == 'sender@example.invalid'
            local_mail.append((msg['Destination']['ToAddresses'], simple['Subject']['Data'],
                               simple['Body']['Text']['Data']))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{}')
            return
        if self.path == '/mail':
            port, subject, body = json.loads(data)
            mail[port].append((subject, body))
            self.send_response(204)
            self.end_headers()
            return
        node = self.server.server_port == NODE
        checking = self.path == CHECK
        case = mode
        events.append(('N' if node else 'C' if checking else 'W', data, self.headers.get('Authorization')))
        headers = {}
        if node:
            assert self.path == PATH
            if case in ('real', 'wrong-refusal', 'lost', 'restart', 'old-check', 'old-write', 'new-process', 'disabled'):
                status, _, data = call(EXPRESS, data, {k: v for k, v in self.headers.items()
                                                      if k.lower() not in ('host', 'content-length')})
            else:
                status, data = 200, b'node'
        elif checking and case.startswith('check-'):
            if case == 'check-slow':
                time.sleep(.4)
                return
            if case == 'check-close':
                return
            if case == 'check-garbage':
                self.wfile.write(b'not HTTP\r\n')
                return
            gen = 'a'*64
            yes = b'yes-v1 ' + hashlib.sha256(data + gen.encode()).hexdigest().encode()
            if case == 'check-trickle':
                try:
                    self.wfile.write(b'HTTP/1.0 200 OK\r\nContent-Length: 71\r\n' +
                                     GEN.encode()+b': '+gen.encode()+b'\r\n\r\n')
                    for byte in yes:
                        self.wfile.write(bytes([byte]))
                        time.sleep(.004)
                except OSError:
                    pass
                return
            if case == 'check-short':
                self.wfile.write(b'HTTP/1.0 200 OK\r\nContent-Length: 71\r\n' +
                                 GEN.encode()+b': '+gen.encode()+b'\r\n\r\n'+yes[:70])
                return
            status = {'check-busy': 429, 'check-error': 503, 'check-redirect': 302}.get(case, 200)
            data = {'check-wrong': yes.upper(), 'check-long': yes+b'x'}.get(case, yes)
            headers[GEN] = 'b'*64 if case == 'check-gen' else gen
            if case == 'check-accel':
                headers['X-Accel-Redirect'] = PATH
        elif checking:
            port = {'old-check': OLD, 'wrong-refusal': BASE+15, 'damaged-refusal': BASE+15}.get(case, RUST)
            status, response, data = call(port, data, path=CHECK)
            if GEN in response:
                headers[GEN] = response[GEN]
            if REFUSAL in response:
                headers[REFUSAL] = response[REFUSAL]
                if case == 'wrong-refusal':
                    headers[REFUSAL] = 'refuse-v1 ' + '0'*64
                if case == 'damaged-refusal':
                    data = b'damaged'
            answers.append(('C', status, GEN in response))
            if case == 'depart':
                # Close the listening socket before returning the answer.
                self.server.server_close()
        else:
            assert self.path == PATH and self.headers['Content-Type'] == TYPE and self.headers[GEN]
            if case == 'write-close':
                return
            if case == 'write-timeout':
                time.sleep(9.4)
                return
            if case.startswith('write-') or case == 'cost':
                status = {'write-error': 500, 'write-unmarked': 502, 'write-marked': 502, 'write-late': 504}.get(case, 200)
                if case in ('write-marked', 'write-late'):
                    headers[MARK] = 'not-started'
                data = b'writer'
            else:
                port = {'old-write': OLD, 'new-process': OTHER, 'disabled': OFF}.get(case, RUST)
                status, response, data = call(port, data, {'Content-Type': TYPE, GEN: self.headers[GEN]})
                answers.append(('W', status, response.get(MARK)))
                if case == 'lost':
                    return
                if MARK in response:
                    headers[MARK] = response[MARK]
        try:
            self.send_response(status)
            for k, v in headers.items():
                self.send_header(k, v)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except OSError:
            pass  # A late classify answer can find its socket closed.


def setup():
    global container, gateway
    for db in ('candidate', 'control'):
        sql('template1', f'create database {db} template postgres')
        sql(db, "update users set email='moderator@example.invalid',hname=null where uid=2")
    for port in (NODE, SERVICE):
        server = http.server.ThreadingHTTPServer((HOST, port), Relay)
        stack.callback(server.server_close)
        stack.callback(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
    node = ['node', '-r', 'ts-node/register/transpile-only', '-e']
    js = """
    const {privateKey, publicKey} = require('crypto').generateKeyPairSync('rsa',{modulusLength:2048});
    const v = require('./src/votes/convention');
    const sign = conversation_id => 'Bearer ' + require('jsonwebtoken').sign({
        uid:1,pid:0,conversation_id,sub:'anon:1',iss:'fixture',aud:'fixture',
        anonymous_participant:true
    },privateKey,{algorithm:'RS256',expiresIn:3600});
    console.log(JSON.stringify([privateKey.export({type:'pkcs8',format:'pem'}),
        publicKey.export({type:'spki',format:'pem'}),
        Object.fromEntries(['2testA','2testB','2seed','2other'].map(c=>[c,sign(c)])),
        v.semanticToWire('agree'), v.semanticToStorage('agree')]));
    """
    private, public, tokens, agree, storage = json.loads(sp.check_output(node+[js], cwd=ROOT/'server'))
    env = dict(os.environ, TOKIO_WORKER_THREADS='2', DATABASE_URL=database('candidate'),
               POLIS_API_DB_TRANSPORT='loopback', MATH_ENV='test', NODE_ENV='production',
               POLIS_FROM_ADDRESS='sender@example.invalid',
               DEV_MODE='true', POLIS_JWT_ISSUER='fixture', POLIS_JWT_AUDIENCE='fixture',
               TOPICAL_COMMENT_RATIO='0', SHOULD_USE_TRANSLATION_API='false', JWT_PRIVATE_KEY=private,
               JWT_PUBLIC_KEY=public, AWS_EC2_METADATA_DISABLED='true')
    for port, db in [(EXPRESS, 'candidate'), (CONTROL, 'control')]:
        # Capture the handler's send request, never contact a mail provider.
        app = """
        const a=require('./app');
        require('./src/server-helpers').sendEmailByUid = async (uid,subject,body) => {
            if (uid !== 2) throw Error('unexpected recipient');
            await fetch('http://127.0.0.1:%d/mail', {method:'POST',body:JSON.stringify([%d,subject,body])})
        };
        a.appReady.then(()=>a.default.listen(%d,'127.0.0.1'));
        """ % (NODE, port, port)
        start(node+[app], dict(env, NODE_ENV='test', DATABASE_URL=database(db)), port)
    for port, exe in [(OFF, API), (OLD_OFF, BEFORE)]:
        start([exe], dict(env, POLIS_API_LISTEN=f'{HOST}:{port}'), port)
    live = dict(env, POLIS_API_POST_COMMENTS_DATABASE_URL=database('candidate'),
                POLIS_API_POST_COMMENTS='1', **SETTINGS)
    for port, exe in [(RUST, API), (OLD, BEFORE), (OTHER, API)]:
        start([exe], dict(live, POLIS_API_LISTEN=f'{HOST}:{port}'), port)
    gateway = sp.check_output(['docker','run','--rm','--pull','never','--add-host','server:host-gateway',
                               '--entrypoint','getent',IMAGE,'hosts','server']).decode().split()[0]
    args = ['docker','run','-d','--rm','--pull','never','--add-host','server:host-gateway',
            '--add-host','file-server:127.0.0.1','--add-host','client-participation-alpha:127.0.0.1',
            '-p',f'{HOST}:{PROXY}:80','-e',f'API_SERVER_PORT={NODE}',
            '-e','RUST_API_ROUTES=postVotes,postComments,comments',
            '-e',f'RUST_API_WRITERS_UPSTREAM={gateway}:{SERVICE}']
    for key, val in SETTINGS.items():
        args.extend(['-e', f'{key}={val}'])
    container = sp.check_output(args+[IMAGE]).decode().strip()
    stack.callback(sp.run, ['docker','stop','-t','1',container], stdout=sp.DEVNULL, check=True)
    wait(PROXY)

    def reload(port=SERVICE, **settings):
        settings['RUST_API_WRITERS_UPSTREAM'] = f'{gateway}:{port}'
        args = [arg for key, val in settings.items() for arg in ('-e', f'{key}={val}')]
        sp.run(['docker','exec',*args,container,'polis-rust-routes','--reload'], check=True,
               stdout=sp.DEVNULL)
    return live, tokens, agree, storage, reload


def request(case, text, cid='2testA', first=False, port=PROXY, **extra):
    global mode
    mode = case
    data = json.dumps(dict(conversation_id=cid, txt=text, **extra), ensure_ascii=False).encode()
    headers = {'Content-Type': 'application/json; charset=UTF-8'}
    if not first:
        headers['Authorization'] = tokens[cid]
    events.clear()
    answers.clear()
    began = time.monotonic()
    status, _, body = call(port, data, headers)
    elapsed = (time.monotonic()-began)*1000
    trace = ''.join(e[0] for e in events)
    for kind, requestBytes, auth in events:
        if kind == 'N':
            assert requestBytes == data and auth == headers.get('Authorization')
        else:
            assert requestBytes == events[0][1] and requestBytes.partition(b'\r\n\r\n')[2] == data
    return status, trace, body, elapsed


def off():
    def responses(port):
        return [(status, list(headers.items()), data) for status, headers, data in (
            call(port, path='/health'), call(port, b'{}'), call(port, b'{}', {'Content-Type': TYPE}),
            call(port, b'{}', path=CHECK))]
    for _ in range(4):
        before, after = responses(OLD_OFF), responses(OFF)
        if before == after:
            print('Off responses', [v[0] for v in after])
            return
    raise AssertionError('off response difference')


def faults():
    kinds = [('2testA', False), ('2other', False), ('2testA', True)]
    reload(BASE+12)
    for cid, first in kinds:
        assert request('down', 'absent', cid, first)[:2] == (200, 'N')
    reload()
    for fault in ('close', 'short', 'garbage', 'error', 'busy', 'redirect', 'wrong', 'gen', 'long', 'accel', 'slow', 'trickle'):
        for cid, first in kinds:
            result = request('check-'+fault, 'classify é', cid, first)
            assert result[:3] == (200, 'CN', b'node'), (fault, result[:2])
            if fault in ('slow','trickle'):
                print(fault, 'classify ms', round(result[3], 3))
                assert result[3] < 200
    print('39 classify faults')
    for codes in ('2testB,2testA', '2other,'+CODES):
        reload(POLIS_API_POST_COMMENTS_CONVERSATIONS=codes)
        for cid, first in kinds:
            assert request('skew', 'list', cid, first)[:2] == (200, 'CN')
            assert answers == [('C', 204, False)]
    reload(POLIS_API_POST_COMMENTS_SEEDS='0')
    assert request('skew', 'switch')[:2] == (200, 'CN') and answers == [('C', 204, False)]
    reload(POLIS_API_POST_COMMENTS_CONVERSATIONS='')
    assert request('empty', 'skip')[:2] == (200, 'N')
    reload(POLIS_API_POST_COMMENTS_CONVERSATIONS=','.join(reversed(CODES.split(','))))
    print('8 configuration cases')
    for fault, expected in [('close', 502), ('unmarked', 502), ('error', 500), ('marked', 200), ('late', 504), ('timeout', 504)]:
        for cid, first in kinds:
            # Only inert destinations here. Account for every deadline
            # diversion and still require the intended fault to happen.
            for attempt in range(10):
                status, trace, body, _ = request('write-'+fault, 'write', cid, first)
                if 'W' in trace or (cid == '2other' and trace == 'CN'):
                    break
                print('diversion', fault, cid, first, status, trace, answers)
                assert (status, body) == (200, b'node') and trace in ('N','CN')
                time.sleep(.05)
            print('fault', fault, cid, first, status, trace, answers)
            if cid == '2other':
                assert (status, trace, body) == (200, 'CN', b'node'), (fault,status,trace,answers)
            else:
                assert (status, trace) == (expected, 'CWN' if fault == 'marked' else 'CW'), (fault,status,trace)
    print('18 write faults')
    for extra in [dict(xid='x'), dict(txt_extra='bad')]:
        result = request('skip', 'shape', **extra)
        assert result[:3] == (200, 'CN', b'node'), (extra, result[:2], answers)
        assert call(RUST, events[0][1], path=CHECK)[0] == 204
    assert request('skip', 'a'*10000)[:2] == (200, 'N')
    # Get the actual bytes of a valid envelope with an inert destination.
    assert request('check-busy','raw')[:2] == (200, 'CN')
    original = events[0][1]
    raw = original.partition(b'\r\n\r\n')[2]
    status, headers, _ = call(RUST, original, path=CHECK)
    assert status == 200
    wrong_nonce = (b'0' if original[:1] != b'0' else b'1') + original[1:]
    for body, head in [(raw, {'Content-Type':'application/json', 'Authorization':tokens['2testA']}),
                       (original, {'Content-Type':TYPE}),
                       (wrong_nonce, {'Content-Type':TYPE, GEN:headers[GEN]})]:
        status, reply, _ = call(RUST, body, head)
        assert status == 502 and reply[MARK] == 'not-started'
    for data in (raw, original[:-1], original.replace(PATH.encode(),b'/api/v3/votes',1)):
        assert call(RUST, data, path=CHECK)[0] == 204
    print('3 invalid write calls and 3 invalid classify calls')
    assert sql('candidate', 'select count(*) from comments') == '0'
    assert sql('candidate', 'select count(*) from users') == '2'
    assert sql('candidate', 'select count(*) from votes') == '0'


def nginx_errors():
    return sp.run(['docker', 'logs', container], capture_output=True, check=True).stderr.splitlines()


def depart():
    port = BASE+14
    reload(port)
    for cid, first in [('2testA',False), ('2other',False), ('2testA',True)]:
        start_line = len(nginx_errors())
        with http.server.HTTPServer((HOST,port), Relay) as one:
            one.timeout = 2
            with ThreadPoolExecutor(1) as executor:
                listener = executor.submit(one.handle_request)
                result = request('depart', 'gone', cid, first)
                listener.result()
        print('depart', result[:2], answers, round(result[3],3))
        assert result[:3] == (200,'CN',b'node')
        assert answers == [('C',204,False) if cid == '2other' else ('C',200,True)]
        destination = f'http://{gateway}:{port}{PATH}'.encode()
        refused = any(b'Connection refused' in line and destination in line
                      for line in nginx_errors()[start_line:])
        assert refused == (cid != '2other'), (cid, first, refused)


def snapshot(db, zid):
    return sql(db, f"""
        select coalesce(json_agg(json_build_array(c.tid,c.pid,c.mod,c.active,c.is_seed,
          (select count(*) from votes v where v.zid=c.zid and v.pid=c.pid and v.tid=c.tid),
          (select count(*) from votes_latest_unique v where v.zid=c.zid and v.pid=c.pid and v.tid=c.tid
            and v.vote={storage})) order by c.tid)::text,'[]') from comments c where zid={zid};
        select count(*) from notification_tasks where zid={zid};
        select count(*) from participants where zid={zid} and nsli=0;
    """).splitlines()


def controls():
    reload(RUST)
    before = health(RUST)
    a = request('real','unlisted','2other')
    after = health(RUST)
    b = request('real','unlisted','2other',port=CONTROL)
    assert a[:2] == (200, 'N') and b[0] == 200 and snapshot('candidate',3) == snapshot('control',3)
    assert after['classifyFallback'] == before['classifyFallback']+1 and after['served'] == before['served']
    print('unlisted through Node and direct', a[0], b[0], snapshot('candidate',3))
    for name, cid, zid, first, fields, trace in [
            ('ordinary', '2testA', 1, False, {}, 'CW'),
            ('author', '2testA', 1, False, dict(vote=agree), 'CW'),
            ('duplicate', '2testA', 1, False, dict(vote=agree), 'CW'),
            ('strict', '2testB', 2, False, {}, 'CWN'),
            ('seed', '2seed', 4, False, dict(is_seed=True), 'CW'),
            ('first', '2testA', 1, True, dict(vote=agree), 'CW'),
            ('first duplicate', '2testA', 1, True, dict(vote=agree), 'CWN')]:
        text = {'duplicate':'author', 'first duplicate':'first'}.get(name, name)
        before = health(RUST)
        a = request('real', text, cid, first, **fields)
        after = health(RUST)
        delta = [after[k]-before[k] for k in ('classifyYes','served','handedBack')]
        print(name, a[:2], delta)
        assert a[1] == trace[2:] and delta == [1, int(trace == 'CW'), int(trace == 'CWN')]
        b = request('real', text, cid, first, CONTROL, **fields)
        def result(res):
            obj = json.loads(res[2])
            return (res[0], obj.get('tid'), obj.get('currentPid'), obj.get('error'), 'auth' in obj)
        if name == 'strict':
            for _ in range(100):
                if all(mail.values()):
                    break
                time.sleep(.02)
            print('mail', mail)
            assert mail[CONTROL] == mail[EXPRESS] and len(mail[EXPRESS]) == 1
        left, right = snapshot('candidate', zid), snapshot('control', zid)
        print('Node-equivalent comparison', name, result(a), left, result(b), right)
        assert a[0] == b[0] == (409 if 'duplicate' in name else 200)
        assert result(a) == result(b) and left == right
        assert left[1] == ('0' if name == 'strict' else '1')
        row = json.loads(left[0]).pop()
        assert row[2:5] == ([1,True,True] if name == 'seed' else [0,True,False])
        assert row[5:] == ([1,1] if fields.get('vote') is not None else [0,0])


def strict_mail():
    port = BASE+11
    settings = dict(POLIS_API_POST_COMMENTS_MODERATION_EMAIL='1')
    start([API], dict(live, **settings, POLIS_API_LISTEN=f'{HOST}:{port}',
                      SES_ENDPOINT=f'http://{HOST}:{NODE}', NO_PROXY=HOST,
                      AWS_ACCESS_KEY_ID='test', AWS_SECRET_ACCESS_KEY='test'), port)
    reload(port, **settings)
    before = health(port)
    a = request('real','moderated','2testB')
    after = health(port)
    b = request('real','moderated','2testB',port=CONTROL)
    assert a[:2] == (200, '') and b[0] == 200 and json.loads(a[2]) == json.loads(b[2])
    assert after['served'] == before['served']+1 and after['classifyYes'] == before['classifyYes']+1
    for _ in range(150):
        if local_mail and len(mail[CONTROL]) == 2:
            break
        time.sleep(.02)
    (recipients, subject, body), = local_mail
    assert recipients == ['moderator@example.invalid'] and len(mail[EXPRESS]) == 1
    assert len(mail[CONTROL]) == 2
    title, text = mail[CONTROL][1]
    assert subject == title and body.startswith(text+' - ')
    left, right = snapshot('candidate', 2), snapshot('control', 2)
    assert left == right and left[1] == '0'
    print('Node-equivalent strict mail', a[0], left, local_mail, b[0], right, mail[CONTROL][1])


def rows(text):
    assert text.isalpha()
    return int(sql('candidate', f"select count(*) from comments where txt='{text}'"))


def skew():
    reload()
    for case, trace in [('old-check','CN'), ('old-write','CWN'), ('new-process','CWN'),
                        ('disabled','CWN'), ('real','CW'), ('lost','CW')]:
        text = 'skew'+case.replace('-', '')
        status, route, _, _ = request(case, text)
        count = rows(text)
        print(case, status, route, answers, count)
        assert count == 1 and route == trace and status == (502 if case == 'lost' else 200)
        if case == 'old-check':
            assert answers == [('C', 502, False)]
        elif trace == 'CWN':
            assert answers == [('C', 200, True), ('W', 502, 'not-started')]
        else:
            assert answers == [('C', 200, True), ('W', 200, None)]
    assert request('real', text)[:2] == (409, 'CW') and rows(text) == 1
    assert request('real', text, port=CONTROL)[0] == 200
    assert request('real', text, port=CONTROL)[0] == 409
    assert sql('control', f"select count(*) from comments where txt='{text}'") == '1'
    print('Node-equivalent lost reply and retry: 502/409 one row, control discarded 200/409 one row')


def cost():
    for label, cid, first in [('listed','2testA',False), ('unlisted','2other',False),
                              ('first','2testA',True), ('direct','2other',False)]:
        if label == 'direct':
            reload(POLIS_API_POST_COMMENTS_CONVERSATIONS='')
        times = []
        writes = 0
        for _ in range(80):
            status, trace, _, elapsed = request('cost', 'sample', cid, first)
            assert status == 200 and trace in ('CW', 'CN', 'N')
            times.append(elapsed)
            writes += trace == 'CW'
        print('cost', label, 'Rust selections', writes, 'of 80, median/p95 ms',
              round(statistics.median(times),3), round(sorted(times)[75],3))
        assert (writes > 0) == (label in ('listed','first'))


def stored_cost():
    # Same public socket, gateway, Node proxy and database. Only the
    # classifier and destination change. Each input has distinct text.
    for label, cid, codes in [('listed','2testA',CODES), ('unlisted','2other',CODES),
                              ('direct','2other','')]:
        reload(RUST, POLIS_API_POST_COMMENTS_CONVERSATIONS=codes)
        before = health(RUST)
        times = []
        selected = 0
        for i in range(40):
            status, trace, _, elapsed = request('real', f'sample {label} {i}', cid)
            assert status == 200 and trace in ('','N')
            times.append(elapsed)
            selected += trace == ''
        assert health(RUST)['served']-before['served'] == selected
        assert (selected > 0) == (label == 'listed')
        assert sql('candidate', f"select count(*) from comments where txt like 'sample {label} %'") == '40'
        print('stored cost', label, 'Rust selections', selected, 'of 40, median/p95 ms',
              round(statistics.median(times),3), round(sorted(times)[37],3))


def session():
    child = sp.Popen(['docker','exec','-i',PG,'psql','-XAtq','-v','ON_ERROR_STOP=1','-U','postgres','candidate'],
                     stdin=sp.PIPE,stdout=sp.PIPE,text=True)
    stack.callback(child.communicate)

    def execute(query):
        child.stdin.write(query+';\n')
        child.stdin.flush()
        return child.stdout.readline().strip()
    return execute


def shutdown():
    global mode
    mode = 'real'
    child = start([API], dict(live, POLIS_API_LISTEN=f'{HOST}:{STOP}'), STOP)
    reload(STOP)
    # The comment success body has no writer discriminator. Require a new
    # Rust served count, a matching stored row and zero Node requests.
    before = health(STOP)
    status, trace, receipt, _ = request('real', 'warm')
    after = health(STOP)
    assert (status, trace) == (200, '') and after['served'] == before['served']+1
    assert after['classifyYes'] == before['classifyYes']+1
    tid = json.loads(receipt)['tid']
    assert sql('candidate', f"select txt from comments where zid=1 and tid={tid}") == 'warm'
    print('gateway Rust receipt', tid, 'served', after['served'])
    hold, observe = session(), session()
    assert hold("begin; lock table comments in share mode; select 'held'") == 'held'
    events.clear()

    def post(text):
        data = json.dumps(dict(conversation_id='2testA', txt=text)).encode()
        return call(PROXY, data, {'Authorization':tokens['2testA'], 'Content-Type':'application/json'})[0]

    def waiting(count):
        until = time.monotonic()+2
        while time.monotonic() < until:
            seen = observe("""select string_agg(application_name,',' order by application_name)
                from pg_stat_activity where datname=current_database() and wait_event_type='Lock'
                and application_name in ('polis-api-comment-reads/1','polis-api-post-comments/1')""")
            if seen == ['polis-api-post-comments/1',
                        'polis-api-comment-reads/1,polis-api-post-comments/1'][count-1]:
                print('waiting', seen)
                return
        raise AssertionError(('missing lock witnesses', count, seen))

    with ThreadPoolExecutor(2) as executor:
        try:
            dispatched = executor.submit(post, 'dispatched')
            waiting(1)
            assert hold("lock table zinvites in access exclusive mode; select 'held'") == 'held'
            admission = executor.submit(post, 'admission')
            waiting(2)
            assert not dispatched.done() and not admission.done()
            child.terminate()
            for _ in range(100):
                try:
                    socket.create_connection((HOST, STOP), .02).close()
                except ConnectionRefusedError:
                    break
                time.sleep(.001)
            else:
                raise AssertionError('listener still open')
        finally:
            assert hold("rollback; select 'free'") == 'free'
        assert (dispatched.result(), admission.result()) == (200, 200)
        assert child.wait(timeout=18) == 0
    assert [(kind,json.loads(data)['txt']) for kind,data,_ in events] == [('N','admission')]
    assert rows('dispatched') == rows('admission') == 1
    assert request('real','stopped')[:2] == (200,'N') and rows('stopped') == 1
    print('shutdown dispatched Rust, admission Node, stopped Node, all 200 one row each')


def withdrawals():
    # Load the same withdrawn sessions into both binaries at startup.
    sql('candidate', """
        insert into treevite_login_codes
          (zid,pid,login_code_hash,login_code_fingerprint,login_code_lookup,revoked)
        values (1,0,'rh1','rf1','rl1',true),(3,0,'rh3','rf3','rl3',true)
    """)
    new, old = BASE+15, BASE+16
    for exe, port in [(API, new), (BEFORE, old)]:
        start([exe], dict(live, POLIS_API_LISTEN=f'{HOST}:{port}'), port)
        state = json.loads(call(port, path='/health')[2])['treeviteRevocations']
        assert state['loaded'] and state['revoked'] == 2
    reload(new)
    before = health(new)
    expected = b'{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}'
    for cid, name, extra, suffix, media in [
            ('2testA', 'withdrawnlisted', {}, '', 'application/json'),
            ('2other', 'withdrawnunlisted', {}, '', 'application/json'),
            ('2testA', 'withdrawnextra', {'x':1}, '', 'application/json'),
            ('2testA', 'withdrawncharset', {}, '', 'application/json;charset=utf-8'),
            ('2testA', 'withdrawnquery', {}, '?foo=1', 'application/json')]:
        data = json.dumps(dict(conversation_id=cid, txt=name, **extra)).encode()
        headers = {'Content-Type':media, 'Authorization':tokens[cid], 'Origin':'https://example.invalid'}
        events.clear()
        a, ah, ab = call(old, data, headers, PATH+suffix)
        b, bh, bb = call(PROXY, data, headers, PATH+suffix)
        assert (a, ab) == (b, bb) == (401, expected), (name, a, b)
        for key in ('Content-Type', 'ETag', 'Access-Control-Allow-Origin', 'Access-Control-Allow-Headers',
                    'Access-Control-Allow-Methods', 'X-Powered-By'):
            assert ah.get(key) == bh.get(key), (name, key)
        assert REFUSAL not in bh and not events and rows(name) == 0
    after = health(new)
    assert after['classifyRefused401'] == before['classifyRefused401'] + 5
    assert after['served'] == before['served'] and after['classifyYes'] == before['classifyYes']
    print('5 withdrawals match the previous writer, 401 with no Node calls or stores')

    reload()
    assert request('damaged-refusal', 'damaged')[:3] == (401, 'C', expected)
    assert rows('damaged') == 0
    assert request('wrong-refusal', 'wrongdigest')[:2] == (200, 'CN')
    assert answers == [('C',401,False)] and rows('wrongdigest') == 1
    # Even the right claims with a bad signature cannot prove withdrawal.
    data = events[0][1]
    signed = tokens['2testA'].encode()
    prefix, signature = signed.rsplit(b'.', 1)
    bad = prefix + b'.' + (b'A' if signature[:1] != b'A' else b'B') + signature[1:]
    assert signed in data and call(new, data.replace(signed, bad), path=CHECK)[0] == 204
    print('damaged refusal body canonical, wrong digest goes to Node, invalid signature declined')

    # No answer means Node decides. Compare with the writer disabled on
    # the same proxy and database, including the participant on the row.
    for label, port, routes in [('absent', BASE+12, 'postComments'), ('off', OFF, '')]:
        reload(port, RUST_API_ROUTES=routes)
        for cid, zid, suffix in [('2testA', 1, 'listed'), ('2other', 3, 'unlisted')]:
            text = label + suffix
            assert request('real', text, cid)[:2] == (200, 'N')
            assert rows(text) == 1
            assert sql('candidate', f"select zid,pid,uid from comments where txt='{text}'") == f'{zid}|0|1'
            print('Node control', label, suffix, '200 one row')


if __name__ == '__main__':
    with stack:
        live, tokens, agree, storage, reload = setup()
        off()
        faults()
        depart()
        controls()
        strict_mail()
        skew()
        cost()
        stored_cost()
        shutdown()
        withdrawals()
