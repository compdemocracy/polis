#!/usr/bin/env python3
"""Real nginx -> real polis-api -> PostgreSQL writer fault tests.

Only generated fixtures. Every vote goes through the HTTP writer and its vote
convention module. No application fault hooks, changed deadlines or migrations.
The fallback is a recorder, NOT the Node writer: a fallback is reported as
unproved acceptance, never as a successful write. See writer-faults.md.
"""
import argparse
import asyncio
import base64
import concurrent.futures
import http.client
import importlib.util
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[3]
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "vote_convention", ROOT / "delphi/polismath/utils/vote_convention.py")
convention = importlib.util.module_from_spec(spec)
# dataclasses resolves its module through sys.modules.
import sys
sys.modules[spec.name] = convention
spec.loader.exec_module(convention)


def run(*args, **kwargs):
    result = subprocess.run(args, text=True, capture_output=True, **kwargs)
    if result.returncode:
        print(result.stderr, file=sys.stderr)
        result.check_returncode()
    return result.stdout


def wait_until(check, label, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if check():
            return
        time.sleep(0.025)
    raise AssertionError("not observed: " + label)


class Fault:
    def __init__(self):
        self.mode = "none"
        self.hit = threading.Event()
        self.release = threading.Event()
        self.claimed = False
        self.errors = []

    def arm(self, mode):
        self.mode = mode
        self.hit.clear()
        self.release.clear()
        self.claimed = False

    def claim(self, modes):
        # Called only on the proxy event-loop thread.
        if self.mode in modes and not self.claimed:
            self.claimed = True
            self.hit.set()
            return self.mode
        return None

    async def held(self):
        end = time.monotonic() + 25
        while not self.release.is_set():
            if time.monotonic() > end:
                raise AssertionError("fault release watchdog")
            await asyncio.sleep(0.01)


class Proxies:
    def __init__(self, ports):
        self.ports = ports
        self.fault = Fault()
        self.fallbacks = 0
        self.loop = asyncio.new_event_loop()
        self.thread = threading.Thread(target=self.loop.run_forever, daemon=True)
        self.thread.start()
        asyncio.run_coroutine_threadsafe(self.start(), self.loop).result(10)

    async def start(self):
        self.servers = [
            await asyncio.start_server(self.pg, "127.0.0.1", self.ports["db_proxy"]),
            await asyncio.start_server(self.http, "0.0.0.0", self.ports["http_proxy"]),
            await asyncio.start_server(self.fallback, "0.0.0.0", self.ports["fallback"]),
        ]

    async def fallback(self, reader, writer):
        try:
            await self.request(reader)
            self.fallbacks += 1
            writer.write(b"HTTP/1.1 599 Unproved Node fallback\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            await writer.drain()
        finally:
            writer.close()

    @staticmethod
    async def request(reader):
        header = await reader.readuntil(b"\r\n\r\n")
        length = re.search(rb"(?im)^content-length: *([0-9]+)", header)
        return header + await reader.readexactly(int(length[1]) if length else 0)

    async def http(self, reader, writer):
        upstream = None
        try:
            request = await self.request(reader)
            incoming, upstream = await asyncio.open_connection("127.0.0.1", self.ports["api"])
            upstream.write(request)
            await upstream.drain()
            # Product nginx requests Connection: close; collect one response.
            response = await incoming.read()
            successful = response.split(b" ", 2)[1:2] == [b"200"]
            mode = self.fault.claim({"http_drop", "nginx_timeout"}) if successful else None
            if mode == "http_drop":
                return
            if mode == "nginx_timeout":
                await asyncio.sleep(11)
            writer.write(response)
            await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            writer.close()
            if upstream:
                upstream.close()

    async def pg(self, reader, writer):
        upstream = None
        tasks = []
        try:
            incoming, upstream = await asyncio.open_connection("127.0.0.1", self.ports["pg"])
            size = await reader.readexactly(4)
            startup = size + await reader.readexactly(struct.unpack("!I", size)[0] - 4)
            fields = startup[8:].rstrip(b"\0").split(b"\0")
            application = dict(zip(fields[::2], fields[1::2])).get(b"application_name")
            writer_connection = application in {
                b"polis-api-post-votes/1", b"polis-api-vote-first-contact/1", b"polis-api-post-comments/1"}
            # sslmode=disable: first packet is startup, not SSL negotiation.
            upstream.write(startup)
            await upstream.drain()

            async def copy(source, target, frontend):
                while True:
                    header = await source.readexactly(5)
                    payload = await source.readexactly(struct.unpack("!I", header[1:])[0] - 4)
                    commit = frontend and header[:1] == b"Q" and payload.rstrip(b"\0").strip().upper() == b"COMMIT"
                    ack = not frontend and header[:1] == b"C" and payload == b"COMMIT\0"
                    mode = None
                    if commit and writer_connection:
                        mode = self.fault.claim({"pg_drop", "restart_before_commit", "slow_commit"})
                    if ack and writer_connection:
                        mode = self.fault.claim({"lost_ack", "restart_after_commit"})
                    if mode in {"pg_drop", "lost_ack"}:
                        return
                    if mode in {"restart_before_commit", "restart_after_commit"}:
                        await self.fault.held()
                        return
                    if mode == "slow_commit":
                        # Hold the actual COMMIT packet beyond nginx's unchanged
                        # nine-second read timeout. PG's transaction deadline can
                        # abort it in the meantime; record what the caller sees.
                        await asyncio.sleep(11)
                    target.write(header + payload)
                    await target.drain()

            tasks = [asyncio.create_task(copy(reader, upstream, True)),
                     asyncio.create_task(copy(incoming, writer, False))]
            done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                task.result()
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        except Exception as error:
            self.fault.errors.append(repr(error))
        finally:
            for task in tasks:
                task.cancel()
            if tasks:
                await asyncio.gather(*tasks, return_exceptions=True)
            writer.close()
            if upstream:
                upstream.close()

    def close(self):
        async def stop():
            for server in self.servers:
                server.close()
                await server.wait_closed()
            pending = [task for task in asyncio.all_tasks() if task != asyncio.current_task()]
            for task in pending:
                task.cancel()
            await asyncio.gather(*pending, return_exceptions=True)
        asyncio.run_coroutine_threadsafe(stop(), self.loop).result(10)
        self.loop.call_soon_threadsafe(self.loop.stop)
        self.thread.join()
        self.loop.close()


class Stack:
    def __init__(self, args):
        self.args = args
        self.artifacts = Path(os.environ["WRITER_FAULT_ARTIFACTS"]).resolve()
        self.artifacts.mkdir(parents=True, exist_ok=False)
        self.ports = {key: int(os.environ["WRITER_FAULT_" + key.upper() + "_PORT"])
                      for key in ["pg", "nginx", "api", "db_proxy", "http_proxy", "fallback"]}
        assert len(set(self.ports.values())) == len(self.ports)
        assert all(1024 < port <= 32767 for port in self.ports.values())
        project = os.environ["COMPOSE_PROJECT_NAME"]
        assert re.fullmatch(r"[a-z0-9][a-z0-9_-]+", project)
        self.compose = ["docker", "compose", "-p", project, "-f", str(HERE / "writer-faults-compose.yml")]
        assert not run("docker", "ps", "-aq", "--filter", "label=com.docker.compose.project=" + project).strip(), "project already exists"
        self.api = None
        self.proxy = None
        self.logs = []
        self.results = []
        self.target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()

    def dc(self, *args):
        return run(*self.compose, *args)

    def sql(self, sql, database="writer_faults"):
        return self.dc("exec", "-T", "postgres", "psql", "-h", "127.0.0.1", "-XAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database, "-c", sql).strip()

    def pg_ready(self):
        try:
            self.sql("SELECT 1", "postgres")
            return True
        except subprocess.CalledProcessError:
            return False

    def setup(self):
        gateway = os.environ.get("WRITER_FAULT_HOST_GATEWAY", "host.lima.internal")
        assert re.fullmatch(r"[a-zA-Z0-9.-]+", gateway)
        locations = "\n".join((ROOT / "file-server/nginx/rust-api" / name).read_text()
                              for name in ["postVotes.location.conf.template", "postComments.location.conf.template"])
        config = f"""events {{}}
http {{
  access_log /dev/stdout combined;
  error_log /dev/stderr info;
  server {{
    listen 80;
    set $polis_api_plain 1;
    set $polis_api_target '';
    set $polis_api_vote_target '{gateway}:{self.ports['http_proxy']}';
    set $polis_api_comment_target '{gateway}:{self.ports['http_proxy']}';
    resolver 127.0.0.11 valid=1s;
    location @polis_node_api {{
      proxy_pass http://{gateway}:{self.ports['fallback']};
      proxy_set_header Connection close;
    }}
    location / {{ return 200 'ready'; }}
    {locations}
  }}
}}
"""
        (self.artifacts / "nginx.conf").write_text(config)
        self.dc("up", "-d", "postgres")
        wait_until(self.pg_ready, "Postgres TCP startup")
        self.dc("exec", "-T", "postgres", "createdb", "-h", "127.0.0.1", "-U", "postgres", "writer_faults")
        self.direct = f"postgresql://postgres@127.0.0.1:{self.ports['pg']}/writer_faults?sslmode=disable"
        migration = run(str(self.target / "debug/polis-migrate"), "apply", "--dir", str(ROOT / "server/postgres/migrations"),
                        env={**os.environ, "DATABASE_URL": self.direct})
        (self.artifacts / "migrations.log").write_text(migration)
        self.sql("INSERT INTO users(uid) VALUES(1),(9); SELECT setval(pg_get_serial_sequence('users','uid'), 100);")
        run("openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(self.artifacts / "private.pem"))
        run("openssl", "pkey", "-in", str(self.artifacts / "private.pem"), "-pubout", "-out", str(self.artifacts / "public.pem"))
        self.proxy = Proxies(self.ports)
        self.start_api()
        self.dc("up", "-d", "nginx")
        def ready():
            try:
                c = http.client.HTTPConnection("127.0.0.1", self.ports["nginx"], timeout=1)
                c.request("GET", "/")
                good = c.getresponse().status == 200
                c.close()
                return good
            except OSError:
                return False
        wait_until(ready, "nginx startup")
        (self.artifacts / "nginx-rendered.txt").write_text(self.dc("exec", "-T", "nginx", "nginx", "-T"))

    def start_api(self):
        writer = f"postgresql://postgres@127.0.0.1:{self.ports['db_proxy']}/writer_faults?sslmode=disable"
        env = {"PATH": os.environ["PATH"], "MATH_ENV": "test", "NODE_ENV": "production", "DEV_MODE": "true",
               "DATABASE_URL": self.direct, "POLIS_API_DB_TRANSPORT": "loopback",
               "POLIS_API_LISTEN": f"127.0.0.1:{self.ports['api']}",
               "JWT_PRIVATE_KEY_PATH": str(self.artifacts / "private.pem"),
               "JWT_PUBLIC_KEY_PATH": str(self.artifacts / "public.pem"),
               "POLIS_JWT_ISSUER": "fixture", "POLIS_JWT_AUDIENCE": "fixture",
               "POLIS_API_POST_VOTES_DATABASE_URL": writer, "POLIS_API_POST_COMMENTS_DATABASE_URL": writer,
               "TOPICAL_COMMENT_RATIO": "0", "SHOULD_USE_TRANSLATION_API": "false"}
        for name in ["POST_VOTES", "POST_VOTES_IDENTITY_NO_WRITE", "POST_VOTES_FIRST_CONTACT",
                     "POST_VOTES_WAIT", "POST_COMMENTS", "POST_COMMENTS_WAIT"]:
            env["POLIS_API_" + name] = "1"
        log = open(self.artifacts / f"api-{len(self.logs)}.log", "w")
        self.logs.append(log)
        self.api = subprocess.Popen([str(self.target / "debug/polis-api")], env=env, stdout=log, stderr=log)
        def ready():
            assert self.api.poll() is None, "API exited; see " + log.name
            try:
                with socket.create_connection(("127.0.0.1", self.ports["api"]), timeout=0.2):
                    return True
            except OSError:
                return False
        wait_until(ready, "polis-api startup")

    def stop_api(self):
        if self.api and self.api.poll() is None:
            self.api.kill()
            self.api.wait(timeout=10)

    def drain_api(self):
        # Let every dispatched task settle before the final database oracle.
        # This also prevents a damaged pool from contaminating the next case.
        if self.api and self.api.poll() is None:
            self.api.terminate()
            assert self.api.wait(timeout=17) == 0, "API did not drain cleanly"

    def token(self, cid):
        def b64(data):
            return base64.urlsafe_b64encode(data).rstrip(b"=")
        claims = {"uid": 1, "pid": 0, "conversation_id": cid, "sub": "anon:1", "iss": "fixture",
                  "aud": "fixture", "exp": int(time.time()) + 3600, "iat": int(time.time()), "anonymous_participant": True}
        message = b64(b'{"alg":"RS256","typ":"JWT"}') + b"." + b64(json.dumps(claims).encode())
        signed = subprocess.run(["openssl", "dgst", "-sha256", "-sign", str(self.artifacts / "private.pem")],
                                input=message, capture_output=True, check=True).stdout
        return (message + b"." + b64(signed)).decode()

    def request(self, route, body, token):
        c = http.client.HTTPConnection("127.0.0.1", self.ports["nginx"], timeout=20)
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            c.request("POST", "/api/v3/" + route, json.dumps(body), headers)
            response = c.getresponse()
            payload = response.read().decode()
            try:
                value = json.loads(payload)
            except ValueError:
                value = {}
            return response.status, value
        finally:
            c.close()

    def counts(self, zid, route):
        counts = self.sql(f"SELECT (SELECT count(*) FROM users), (SELECT count(*) FROM participants WHERE zid={zid}), "
                          f"(SELECT count(*) FROM participants_extended WHERE zid={zid}), "
                          f"(SELECT count(*) FROM votes WHERE zid={zid}), "
                          f"(SELECT count(*) FROM votes_latest_unique WHERE zid={zid}), "
                          f"(SELECT count(*) FROM comments WHERE zid={zid})")
        return list(map(int, counts.split("|")))

    def case(self, route, identity, mode):
        if self.api.poll() is not None:
            self.start_api()
        zid = 1000 + len(self.results)
        cid = "2faultfixture" + str(zid)
        self.sql(f"INSERT INTO conversations(zid,owner,is_active,modified) VALUES({zid},9,true,0); "
                 f"INSERT INTO zinvites(zid,zinvite) VALUES({zid},'{cid}');")
        if identity == "member":
            self.sql(f"INSERT INTO participants(zid,pid,uid,nsli) VALUES({zid},0,1,0);")
        token = self.token(cid) if identity == "member" else None
        body = {"conversation_id": cid}
        if route == "votes":
            body.update(tid=7, vote=convention.WIRE_AGREE_VALUE)
        else:
            body.update(txt="Generated writer fault comment " + str(zid), vote=convention.WIRE_AGREE_VALUE)
        before = self.counts(zid, route)
        fallback_before = self.proxy.fallbacks
        self.proxy.fault.arm(mode)
        start = time.monotonic()
        if mode == "db_refused":
            self.dc("stop", "-t", "1", "postgres")
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
            future = executor.submit(self.request, route, body, token)
            if mode.startswith("restart_"):
                if self.proxy.fault.hit.wait(10):
                    self.stop_api()
                    self.proxy.fault.release.set()
                    self.start_api()
            status, payload = future.result(timeout=25)
        elapsed = time.monotonic() - start
        if mode == "db_refused":
            self.dc("start", "postgres")
            wait_until(self.pg_ready, "Postgres recovery")
        # End delayed proxy operations before the next case; stop only this API.
        if mode in {"slow_commit", "nginx_timeout"}:
            time.sleep(max(0, 11.2 - elapsed))
        after = self.counts(zid, route)
        delta = [a - b for a, b in zip(after, before)]
        stored = delta[3] if route == "votes" else delta[5]
        fallback = self.proxy.fallbacks - fallback_before
        token_returned = bool((payload.get("auth") or {}).get("token"))
        errors = []
        if mode not in {"none", "db_refused"} and not self.proxy.fault.hit.is_set():
            errors.append("fault boundary not reached; case unexercised")
        if stored != 1:
            errors.append(f"expected one stored {route}, observed {stored}")
        if fallback:
            errors.append("Node fallback reached; acceptance not proved by recorder")
        if status != 200:
            errors.append(f"caller received {status}")
        if identity == "first" and not token_returned:
            errors.append("first-contact token not delivered")
        expected_people = 1 if identity == "first" else 0
        if delta[0] != expected_people or delta[1] != expected_people:
            errors.append("unexpected user/participant delta")
        if stored:
            signs = self.sql(f"SELECT DISTINCT vote FROM votes WHERE zid={zid}").splitlines()
            assert signs == [str(convention.STORAGE_AGREE_VALUE)], "agree sign changed"
            if delta[4] != 1:
                errors.append("latest vote differs from history")
            if delta[3] != 1:
                errors.append("expected one vote history row")
        result = {"case": f"{route}/{identity}/{mode}", "status": status, "elapsed_seconds": round(elapsed, 3),
                  "delta_users_participants_extended_history_latest_comments": delta,
                  "fallback_requests": fallback, "token_returned": token_returned,
                  "fault_exercised": self.proxy.fault.hit.is_set() if mode not in {"none", "db_refused"} else True,
                  "result": "fail" if errors else "pass", "errors": errors}
        # The original request may have lost its receipt. Replay exactly what
        # that caller still possesses, and distinguish recovery from duplicates.
        if mode != "none":
            self.proxy.fault.arm("none")
            retry_token = (payload.get("auth") or {}).get("token") or token
            retry_status, _ = self.request(route, body, retry_token)
            self.drain_api()
            final = self.counts(zid, route)
            result["retry_status"] = retry_status
            result["after_retry_delta"] = [a - b for a, b in zip(final, before)]
            final_stored = final[3] - before[3] if route == "votes" else final[5] - before[5]
            if final_stored != 1 or final[1] - before[1] != expected_people:
                errors.append("replay did not leave exactly one write and participant")
                result["result"] = "fail"
            if route == "comments" and final[3] - before[3] != final_stored:
                errors.append("comment and author vote were not atomic")
                result["result"] = "fail"
        else:
            self.drain_api()
        assert not self.proxy.fault.errors, self.proxy.fault.errors
        self.results.append(result)
        print(json.dumps(result), flush=True)
        (self.artifacts / "results.json").write_text(json.dumps(self.results, indent=2) + "\n")

    def close(self):
        self.stop_api()
        if self.proxy:
            self.proxy.close()
        try:
            (self.artifacts / "compose.log").write_text(self.dc("logs", "--no-color"))
        finally:
            self.dc("down", "-v", "--remove-orphans")
            for log in self.logs:
                log.close()
            for name in ["private.pem", "public.pem"]:
                (self.artifacts / name).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", help="exact route/identity/fault, or all cases when omitted")
    args = parser.parse_args()
    stack = Stack(args)
    try:
        stack.setup()
        modes = ["none", "pg_drop", "lost_ack", "slow_commit", "http_drop", "nginx_timeout",
                 "restart_before_commit", "restart_after_commit", "db_refused"]
        for route in ["votes", "comments"]:
            for identity in ["member", "first"]:
                for mode in modes:
                    if args.case and args.case != f"{route}/{identity}/{mode}":
                        continue
                    stack.case(route, identity, mode)
        assert stack.results, "no matching case"
        failed = sum(result["result"] == "fail" for result in stack.results)
        print(f"{len(stack.results)} cases: {len(stack.results) - failed} pass, {failed} fail", flush=True)
        return int(failed > 0)
    finally:
        stack.close()


if __name__ == "__main__":
    raise SystemExit(main())
