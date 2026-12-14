"""Local process test. Its parent supplies a disposable database and a signed participant."""
import concurrent.futures
import contextlib
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit



def wait_for(predicate, message):
    until = time.monotonic() + 15
    while not predicate():
        if time.monotonic() > until:
            raise AssertionError(message)
        time.sleep(0.025)


def listening(port):
    with socket.socket() as sock:
        return sock.connect_ex(("127.0.0.1", port)) == 0


@contextlib.contextmanager
def process(args, env, cwd=None):
    lines = []
    child = subprocess.Popen(args, cwd=cwd, env=env, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, text=True)

    def alive():
        assert child.poll() is None, lines[-5:]
        return True

    import threading
    reader = threading.Thread(target=lambda: lines.extend(child.stdout))
    reader.start()
    try:
        yield alive, lines
        alive()
    finally:
        child.kill()
        child.wait(timeout=5)
        reader.join(timeout=5)


@contextlib.contextmanager
def proxy(port):
    # Use the repository's dispatch, deadline and handback rules verbatim.
    routes = Path("file-server/nginx/rust-api")
    locations = "".join((routes / f"{name}.location.conf.template").read_text()
                        for name in ("nextComment", "postVotes", "postComments"))
    conf = """
events {}
http {
    upstream rust { server host.docker.internal:%d; }
    upstream fallback { server host.docker.internal:%d; }
    server {
        listen 80;
        set $polis_api_target rust;
        set $polis_api_comment_target rust;
        set $polis_api_vote_target rust;
        set $polis_api_plain 1;
        add_header X-Test-Upstream $upstream_status always;
        location @polis_node_api { proxy_pass http://fallback; }
        %s
    }
}
""" % (port + 1, port + 2, locations)
    cid = subprocess.check_output([
        "docker", "run", "--pull=never", "--rm", "-d", "-p", f"127.0.0.1:{port}:80",
        "nginx:1.21.5-alpine", "sh", "-c",
        'echo "$1" >/tmp/test.conf && exec nginx -c /tmp/test.conf -g "daemon off;"',
        "sh", conf], text=True).strip()
    try:
        wait_for(lambda: listening(port), "nginx startup")
        yield
    finally:
        subprocess.run(["docker", "stop", cid], check=True)


# Only GET may fall back in this test. Invoke the existing Node handler with
# the fixture's resolved conversation and anonymous identity.
NODE = """
const app = require("express")();
const next = require("./src/routes/comments").handle_GET_nextComment;
app.get("/api/v3/nextComment", (req, res) => {
    if (req.query.conversation_id !== "big201") return res.sendStatus(400);
    req.p = {zid:201, pid:-1};
    return next(req,res);
});
app.listen(Number(process.env.TEST_PORT),"127.0.0.1");
"""


def main(c):
    import psycopg2

    for key in ("dsn", "worker", "reader"):
        assert urlsplit(c[key]).hostname == "127.0.0.1"
    port = int(os.environ["POLIS_TEST_PROXY_PORT"])
    assert 1024 <= port < 49150 and not any(listening(p) for p in range(port, port + 3))
    binaries = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"
    db = psycopg2.connect(c["dsn"])
    db.autocommit = True
    cur = db.cursor()

    def scalar(sql, *values):
        cur.execute(sql, values)
        return cur.fetchone()[0]

    def request(path, body=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            headers = {}
            if body:
                headers = {"Authorization": "Bearer " + c["token"], "Content-Type": "application/json"}
            conn.request("POST" if body else "GET", "/api/v3/" + path,
                         json.dumps(body) if body else None, headers)
            reply = conn.getresponse()
            data = reply.read()
            upstream = reply.getheader("X-Test-Upstream", "")
            assert reply.status == 200, (path, reply.status, upstream, data[:100])
            if body:
                assert upstream == "200", upstream
            else:
                assert json.loads(data).get("tid") is not None, data[:100]
            return upstream
        finally:
            conn.close()

    def traffic(tid):
        get = "nextComment?conversation_id=big201"
        assert request(get) == "200"
        assert "502" in request(get + "&lang=abcdefghijk")
        text = f"test comment {tid}"
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            vote = pool.submit(request, "votes", dict(conversation_id="big201", tid=tid, vote=c["wire"]))
            comment = pool.submit(request, "comments", dict(conversation_id="big201", txt=text))
            replies = list(pool.map(request, [get] * 25))
            vote.result()
            comment.result()
        for table in ("votes", "votes_latest_unique"):
            assert scalar(f"SELECT count(*) FROM {table} WHERE zid=201 AND pid=0 AND tid=%s AND vote=%s",
                          tid, c["stored"]) == 1
        assert scalar("SELECT count(*) FROM comments WHERE zid=201 AND pid=0 AND txt=%s", text) == 1
        print("final responses", tid, 29, "GET handbacks", 1 + sum("502" in r for r in replies))

    common = dict(PATH=os.environ["PATH"], NODE_ENV="test", MATH_ENV="test",
                  SHOULD_USE_TRANSLATION_API="false", TOPICAL_COMMENT_RATIO="0")
    jobs = dict(QUEUE_DATABASE_URL=c["worker"], POLIS_JOBS_POLL_SECONDS="1",
                POLIS_JOBS_TRANSPORT="loopback")
    node = dict(common, DATABASE_URL=c["dsn"], TEST_PORT=str(port + 2), AWS_EC2_METADATA_DISABLED="true")
    # Keep jobs in admission until the concurrent requests have finished.
    cur.execute("""
        CREATE FUNCTION public.test_admission() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_advisory_xact_lock_shared(938122); RETURN NEW; END $$;
        CREATE TRIGGER test_admission BEFORE INSERT ON math_job_admissions
          FOR EACH ROW EXECUTE FUNCTION public.test_admission()
    """)
    with tempfile.TemporaryDirectory() as tmp, proxy(port), process(
            ["node", "-r", "ts-node/register/transpile-only", "-e", NODE], node, "server") as (live, _):
        wait_for(lambda: live() and listening(port + 2), "Node startup")
        key = Path(tmp) / "public.pem"
        key.write_text(c["public"])
        for i, (get, vote) in enumerate(("00", "01", "10", "11")):
            api = dict(common, NODE_ENV="production", USE_NETWORK_HOST="true", POLIS_API_LISTEN=f"127.0.0.1:{port+1}", POLIS_API_DB_TRANSPORT="loopback",
                       POLIS_API_DATABASE_URL=c["dsn"], POLIS_API_REVOCATION_DATABASE_URL=c["dsn"], POLIS_API_NEXT_COMMENT_READS="1",
                       POLIS_API_POST_COMMENTS="1", POLIS_API_POST_VOTES="1",
                       POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE=str(key),
                       POLIS_JWT_ISSUER="fixture", POLIS_JWT_AUDIENCE="fixture",
                       POLIS_API_ROUTING_WEIGHTS_ENV=c["env"], POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=c["reader"],
                       POLIS_API_POST_VOTES_CONVERSATIONS="big201",
                       POLIS_API_NEXT_COMMENT_STORED_WEIGHTS=get, POLIS_API_POST_VOTES_STORED_WEIGHTS=vote,
                       POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_CONVERSATIONS="big201")
            for route in ("POST_COMMENTS", "POST_VOTES", "NEXT_COMMENT"):
                api[f"POLIS_API_{route}_DATABASE_URL"] = c["dsn"]
            with process([binaries / "polis-api"], api) as (ready, logs):
                wait_for(lambda: ready() and listening(port+1), "API startup")
                needed = int(get) + int(vote)
                wait_for(lambda: ready() and sum('"installed":1' in x for x in logs) >= needed, "loader startup")
                math = dict(jobs, QUEUE_ENV=f"math-test-{i}", POLIS_JOBS_ENABLED="1",
                            POLIS_JOBS_MATH_WORKER="1", POLIS_JOBS_WORKER_CLASS="math_compute",
                            POLIS_JOBS_MATH_KINDS="math_pca,math_kmeans,math_repness",
                            POLIS_JOBS_MATH_ENV="test", POLIS_JOBS_MATH_CONVERSATIONS="201")
                routing = dict(jobs, QUEUE_ENV=c["env"], POLIS_JOBS_ROUTING_WORKER="1",
                               POLIS_JOBS_ROUTING_CONVERSATIONS="201", POLIS_JOBS_ROUTING_MATH_ENV="test",
                               POLIS_JOBS_ROUTING_RULES='{"rule":"stored-weights/1","params":{},"terms":[]}')
                admissions = scalar("SELECT count(*) FROM math_job_admissions")
                idle = dict(math, POLIS_JOBS_MATH_CONVERSATIONS="202")
                with process([binaries / "polis-jobs"], idle) as (a, first), process(
                        [binaries / "polis-routing-jobs"], routing) as (b, second):
                    def quiet():
                        return (a() and b() and all(any("started owner=" in line for line in log)
                                                    for log in (first, second))
                                and scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                                           "AND usename=%s AND state='idle'", urlsplit(c["worker"]).username) >= 2)
                    wait_for(quiet, "idle workers")
                    traffic(2*i+1)
                    assert scalar("SELECT count(*) FROM math_job_admissions") == admissions
                cur.execute("SELECT pg_advisory_lock(938122)")
                cur.execute("UPDATE math_main SET math_tick=math_tick+1, modified=modified+1 WHERE zid=201")
                with process([binaries / "polis-jobs"], math) as (ordinary, _), process(
                        [binaries / "polis-routing-jobs"], routing) as (scores, _):
                    def active():
                        return ordinary() and scores() and scalar(
                            "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND objid=938122 "
                            "AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND NOT granted") == 2
                    wait_for(active, "both workers in admission")
                    traffic(2*i+2)
                    assert active()
                    cur.execute("SELECT pg_advisory_unlock(938122)")
                    wait_for(lambda: scalar("SELECT order_key FROM math_routing_weights WHERE zid=201") == i+2,
                             "publication after release")
    db.close()


if __name__ == "__main__":
    main(json.load(sys.stdin))
