"""scripts/after_install.sh migrates before replacing any service, and a queue
worker box (delphi-large, delphi-worker) starts only its polis-jobs.service.

Runs the real deploy hook (and the stop hook) with every external command
faked on PATH: sudo runs its arguments, and docker, docker-compose, systemctl,
aws, git, yum, curl and jq only record their arguments. The hooks' absolute
paths (/usr/local/bin/docker-compose, /etc/app-info, /etc/systemd/system,
/opt/polis) are rewritten into a temporary root; each rewrite is counted, so
a path the hook stops using fails the test instead of silently escaping.

For every service type the test checks which compose services start, which
systemd units are touched, and which containers the cleanup removes:

  server, delphi, math, an unknown type: exactly as before (no systemctl; the
      cleanup removes every container);
  server: polis-api is pulled on every deploy and starts independently when
      POLIS_API_START is 1 or nginx-proxy receives a nonempty route selection;
  delphi-large, delphi-worker: no compose service starts; the pulled Delphi
      image is tagged as the unit's image; polis-jobs.service alone is
      restarted (queued); the cleanup spares the polis-jobs container so the
      restart can drain its job; a box whose worker class or unit does not
      match its service type fails the deploy before anything is restarted.

Nothing is built on any box: every image is pulled by the digest the bundle's
manifest (scripts/deploy-images.txt) names, before the migration runs, and a
bundle without a well-formed manifest for its commit deploys nothing.

The hooks are located like ``test_compose_math_env.py`` locates them:
$POLIS_CHECKOUT_DIR, else an ancestor of this file.
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

HOOK = Path("scripts") / "after_install.sh"
STOP = Path("scripts") / "application_stop.sh"


def _find(rel):
    override = os.environ.get("POLIS_CHECKOUT_DIR")
    candidates = [Path(override)] if override else []
    here = Path(__file__).resolve()
    candidates += [here.parent, *here.parents]
    for candidate in candidates:
        if (candidate / rel).is_file():
            return candidate / rel
    return None


HOOK_PATH = _find(HOOK)
STOP_PATH = _find(STOP)
pytestmark = [
    pytest.mark.skipif(HOOK_PATH is None or STOP_PATH is None,
                       reason=f"{HOOK} / {STOP} not found in $POLIS_CHECKOUT_DIR nor any ancestor"),
    pytest.mark.skipif(shutil.which("bash") is None, reason="bash not available"),
]

# Containers on the box before the deploy: (id, name).
CONTAINERS = [("c0ffee000001", "polis-delphi-1"), ("c0ffee000002", "polis-jobs"),
              ("c0ffee000003", "polis-math-python-1")]
JOBS_ID = "c0ffee000002"

RECORD = '#!/bin/bash\necho "$(basename "$0") $*" >> "$FAKE_LOG"\n'
FAKES = {
    "sudo": '#!/bin/bash\nexec "$@"\n',
    "yum": RECORD,
    # The fetch of the signing keys waits between tries; the tests do not.
    "sleep": RECORD,
    "timeout": '#!/bin/bash\n[ "$1 $2 $3" = "-k 5 10" ] || exit 2\nshift 3\nexec "$@"\n',
    "systemctl": RECORD,
    # `ps -a --services` names the services that still have a container in
    # this project (on the Delphi box, after `down`: the profile-gated ones).
    # The fake exits with its last line's status (a failed Rust start), so
    # that line stays last.
    "docker-compose": RECORD
                      + r'''
if [ "$*" = "-f docker-compose.yml --profile scores-worker config --format json" ]; then
  printf '%s\n' "$FAKE_SCORES_MODEL"
  exit
fi
if [[ " $* " == *" -f - "* ]]; then
  # Keep each call and its exact stdin together, including repeated calls.
  shopt -s nullglob
  inputs=("$HOME"/compose-*.stdin)
  printf -v input '%s/compose-%04d.stdin' "$HOME" "${#inputs[@]}"
  printf '%s\n' "$*" > "$input"
  cat >> "$input"
  case "$*" in
    *" -f - --profile scores-worker config --format json") printf '%s\n' "$FAKE_SCORES_MODEL"; exit;;
    *" -f - up -d --no-deps --no-build --force-recreate polis-api") tail -n +2 "$input" > "$HOME/api-start.json";;
    *" -f - run --rm --no-deps -T --name "*" polis-api-writers --check-vote-writer") tail -n +2 "$input" > "$HOME/api-check.json";;
    *" -f - up -d scores-worker "*) tail -n +2 "$input" > "$HOME/scores-start.yml";;
    *" -f - up -d "*" polis-api-writers") tail -n +2 "$input" > "$HOME/writer-start.json";;
  esac
fi
'''
                      # The candidate image's vote writer check, a stand-in that
                      # follows its interface: one line, "vote writer check: ok"
                      # unless a test says otherwise, with its exit status; or it
                      # never ends. It also writes a login to both of its streams,
                      # which the hook must never print.
                      + r'''
if [[ "$*" == *" polis-api-writers --check-vote-writer" ]]; then
  for arg do
    if [[ "$arg" == */network.json ]]; then cp "$arg" "$HOME/probe-model.json"; fi
  done
  if [ "${FAKE_PENDING:-}" = container ]; then
    touch "$HOME/create-pending"
    if [ "${FAKE_CLIENT_LOST_RESULT:-}" = 1 ]; then exit 1; fi
    kill -TERM "$(cat "$HOME/hook.pid")"
    exec /bin/sleep 600
  fi
  touch "$HOME/probe"
  if [ "${FAKE_INTERRUPT:-0}" = 1 ]; then
    kill -TERM "$(cat "$HOME/hook.pid")"
    exec /bin/sleep 8
  fi
  echo "postgres://writer:secret@db.invalid/polis" >&2
  echo "postgres://writer:secret@db.invalid/polis"
  [ "${FAKE_VOTE_WRITER_CHECK_HANG:-0}" != 1 ] || exec /bin/sleep 600
  printf "%s\n" "${FAKE_VOTE_WRITER_CHECK_OUT-vote writer check: ok}"
  [ "${FAKE_REMOVAL:-ok}" != ok ] || rm -f "$HOME/probe"
  exit "${FAKE_VOTE_WRITER_CHECK_STATUS:-0}"
fi
'''
                      + 'case "$*" in *"docker-compose.images.yml"*"--profile rust-api config --format json") printf "%s" "$FAKE_FINAL_MODEL"; exit;; *"--profile rust-api config --format json") printf "%s" "$FAKE_WRITER_MODEL"; exit;; esac\n'
                      + 'case "$*" in *" check-blocs-reader") exit "${FAKE_BLOCS_CONNECTOR_STATUS:-0}";; *" check-topic-report-reader") exit "${FAKE_CONNECTOR_STATUS:-0}";; *"--profile rust-api --profile delphi-derived-worker config --format json") echo "$FAKE_REPORT_MODEL"; exit 0;; esac\n'
                      + 'case "$*" in *" ps -a --services") [ "${FAKE_COMPOSE_PS_FAILURE:-0}" != 1 ] || exit 1; printf "%s\\n" ${FAKE_COMPOSE_PS-}; exit 0;; esac\n' + 'case "$*" in *"--force-recreate polis-api-shadow-reads"*) [ "${FAKE_READS_START_FAILURE:-0}" != 1 ]; exit $?;; esac\n' + 'case "$*" in *"--profile rust-api down"*) rm -f "$HOME/rust-running";; *"up -d --no-deps --no-build --force-recreate polis-api"*) [ "$FAKE_RUST_START_FAILURE" = 1 ] || touch "$HOME/rust-running";; esac\n' + 'case "$*" in *"--force-recreate polis-api-shadow"*) [ "${FAKE_SHADOW_START_FAILURE:-0}" != 1 ] || exit 1;; esac\n' + 'case "$*" in *"up -d delphi-shadow delphi-shadow-scheduler "*) [ "${FAKE_DELPHI_SHADOW_START_FAILURE:-0}" != 1 ] || exit 1;; esac\n' + 'case "$*" in *"shadow-graph-off.yml --profile delphi-shadow config"*) [ "${FAKE_GRAPH_LIST_COMPOSED-}" != __compose_fail__ ] || exit 1;; esac\n'                      + 'case "$*" in *"up -d delphi-derived-worker "*) [ "${FAKE_DERIVED_WORKER_START_FAILURE:-0}" != 1 ] || exit 1;; esac\n'
                      # `rm` refuses its whole list when a name is not in the Compose file, or fails.
                      + 'case "$*" in *" rm -s -f "*) [ "${FAKE_COMPOSE_RM_FAILURE:-0}" != 1 ] || { echo "no such service" >&2; exit 1; };; esac\n'
                      + 'case "$*" in *"up -d math-worker "*) [ "${FAKE_MATH_WORKER_START_FAILURE:-0}" != 1 ] || exit 1;; *" ps -a -q math-worker") echo f00d00000004;; esac\n'
                      + 'case "$*" in *"up -d scores-worker "*) [ "${FAKE_SCORES_WORKER_START_FAILURE:-0}" != 1 ] || exit 1;; *" ps -a -q scores-worker") echo f00d00000005;; esac\n'
                      + 'case "$*" in *"up -d --no-deps --no-build --force-recreate polis-api"*) [ "$FAKE_RUST_START_FAILURE" != 1 ];; esac\n',
    # JWKS_URI answers FAKE_JWKS_BODY, or fails as curl -f does on an error.
    "curl": RECORD + 'case "$*" in *instance-id*) echo i-0123456789abcdef0;; *jwks*) [ "${FAKE_JWKS_FETCH_FAILURE:-0}" != 1 ] || exit 22; printf "%s" "$FAKE_JWKS_BODY";; *) echo token;; esac\n',
    # Real jq consumes its input; the fake must too, or pipefail can report
    # SIGPIPE from the producer when this reader exits before it writes.
    # The hook reads RUST_API_ROUTES from the composed config with jq.
    # The comment observer's switch is answered as Compose would compose it:
    # from the override file the hook wrote in its working directory, unless
    # a test says what the composed configuration holds.
    # The read-back of the shadow service's own settings prints the names of
    # the ones that are wrong: none, unless a test says which. So do the read
    # shadow service's two read-backs: its lanes' switches and its settings.
    # The signing keys: the switches that need them (none unless a test says),
    # the settings they need that are empty (none unless a test says), the
    # composed JWKS_URI, their read-back (nothing wrong unless a test says)
    # and the check of a key set (one that names a kid passes, unless a test
    # says none does).
    # The Delphi shadow's read-back prints the names of its wrong settings:
    # none, unless a test says which (or __fail__: jq itself fails).
    # The scheduler's graph list, read back after a refused graph executor,
    # is answered as Compose would compose it: blank when the hook wrote the
    # file that blanks it, unless a test says what the composed list holds.
    # (__fail__: jq itself fails; __compose_fail__: the docker-compose fake
    # fails to render the files for that read-back.)
    # The live vote writer's switch is read by real jq, with the hook's own
    # expression, from a composed model whose polis-api environment holds the
    # value a test gives (no such key unless a test gives one), so the
    # comparison under test is the hook's and jq's, not this fake's.
    "jq": RECORD
          + 'if [ "$1" = -j ] || [ "$1" = -er ] || [[ "$*" == *\'image == $image\'* ]]; then PATH=/usr/bin:/bin exec jq "$@"; fi\n'
          + 'if [ "$1" = -s ]; then\n'
          + '  if [ "$FAKE_READER_MERGE_FAILURE" = 1 ]; then cat >&2; echo partial; exit 1; fi\n'
          + '  PATH=/usr/bin:/bin exec jq "$@"\n'
          + 'fi\nstdin=$(cat)\n'
          # Both writer plans (VOTE_WRITER_PLAN and COMMENT_WRITER_PLAN) run
          # through real jq on the composed model built by _deploy.
          + 'case "$*" in *POLIS_API_POST_VOTES_FIRST_CONTACT*|*"refused POLIS_API_POST_COMMENTS"*) printf "%s\\n" "$stdin" | PATH=/usr/bin:/bin jq "$@"; exit;; esac\n'
          + 'case "$*" in *POLIS_API_DELPHI_BLOCS_READS*) echo "${FAKE_BLOCS_READS:-0}";; *POLIS_API_DELPHI_TOPIC_REPORT_READS*) echo "${FAKE_REPORT_READS:-0}";; *"or .POLIS_JOBS_TOPIC_REPORT_TEXT"*) echo "${FAKE_REPORT_JOBS:-false}";; *POLIS_API_ROUTING_WEIGHTS_DATABASE_URL*) printf "%s\\n" "${FAKE_ROUTING_SETTINGS_ELSEWHERE-}";; *\'"scores-worker." + \'*) [ "${FAKE_SCORES_WORKER_WRONG-}" != __fail__ ] || exit 3; printf "%s\\n" "${FAKE_SCORES_WORKER_WRONG-}";; *math-worker*) [ "${FAKE_MATH_WORKER_WRONG-}" != __fail__ ] || exit 3; printf "%s\\n" "${FAKE_MATH_WORKER_WRONG-}";; *AUTH_ISSUER*) printf "%s\\n" "${FAKE_JWKS_SETTINGS_MISSING-}";; *POLIS_API_TREEVITE_CODE_WRITES*) printf "%s\\n" "${FAKE_JWKS_SWITCHES_ON-}";; *environment.JWKS_URI*) printf "%s\\n" "${FAKE_JWKS_URI-https://tenant.example.invalid/.well-known/jwks.json}";; *read-jwks.json*) printf "%s\\n" "${FAKE_JWKS_SETTINGS_WRONG-}";; *.kid*) [ "${FAKE_JWKS_INVALID:-0}" != 1 ] || exit 1; case "$stdin" in *kid*) echo true;; *) exit 1;; esac;; "-r .name // empty") printf "%s\\n" "${FAKE_PROJECT-polis}";; *delphi-derived-worker.QUEUE_DATABASE_URL*) [ "${FAKE_DERIVED_WORKER_WRONG-}" != __fail__ ] || exit 3; printf "%s\\n" "${FAKE_DERIVED_WORKER_WRONG-}";; *delphi-shadow-scheduler.DELPHI_SHADOW_ENV*) [ "${FAKE_DELPHI_SHADOW_SETTINGS_WRONG-}" != __fail__ ] || exit 3; printf "%s\\n" "${FAKE_DELPHI_SHADOW_SETTINGS_WRONG-}";; *polis-api-shadow-reads*POLIS_API_ROLE*) printf "%s\\n" "${FAKE_READS_SETTINGS_WRONG-}";; *polis-api-shadow-reads*_COMMENT_READS*) printf "%s\\n" "${FAKE_READS_SWITCHES_WRONG-}";; *POLIS_API_ROLE*) printf "%s\\n" "${FAKE_SHADOW_SETTINGS_WRONG-}";; *POLIS_API_DB_TRANSPORT*) printf "%s\\n" "${FAKE_POLIS_API_TRANSPORT:-tls}";; *POLIS_API_START*) printf "%s\\n" "${FAKE_POLIS_API_START-0}";; *RUST_API_ROUTES*) printf "%s\\n" "$FAKE_RUST_API_ROUTES";; *POLIS_API_POST_COMMENTS*) if [ -n "${FAKE_SHADOW_COMMENTS_SWITCH+set}" ]; then printf "%s\\n" "$FAKE_SHADOW_COMMENTS_SWITCH"; elif grep -qx "      - POLIS_API_POST_COMMENTS=observe" docker-compose.images.yml 2>/dev/null; then echo observe; else echo; fi;; *environment.DELPHI_SHADOW_GRAPH_CONVERSATIONS*) [ "${FAKE_GRAPH_LIST_COMPOSED-}" != __fail__ ] || exit 3; if [ -n "${FAKE_GRAPH_LIST_COMPOSED+set}" ]; then printf "%s\\n" "$FAKE_GRAPH_LIST_COMPOSED"; elif grep -qx "      - DELPHI_SHADOW_GRAPH_CONVERSATIONS=" docker-compose.shadow-graph-off.yml 2>/dev/null; then echo; else echo zzgraphlist9; fi;; *) echo value;; esac\n',
    "git": RECORD + ('case "$1" in clone) mkdir -p "${!#}";; rev-parse) echo 0123456789abcdef0123456789abcdef01234567;;\n'
                     '  merge-base) [ -z "$FAKE_NOT_ON_BRANCH" ] || exit 1;; esac\n'),
    "aws": RECORD + (
        'case "$*" in\n'
        '  *ollama*) exit 255;;\n'
        '  *polis-web-app-env-vars*) echo "PUBLIC_SERVICE_URL=https://example.invalid"; [ -z "${FAKE_ENV_EXTRA-}" ] || printf "%s\\n" "$FAKE_ENV_EXTRA";;\n'
        '  *"ssm get-parameter"*) echo "${FAKE_SSM_VALUE:-value}";;\n'
        '  *"sts get-caller-identity"*) echo 123456789012;;\n'
        '  *"ecr get-login-password"*) echo token;;\n'
        '  *) [ "${FAKE_DB_SECRET_EMPTY:-0}" != 1 ] || exit 0; echo \'{"username":"u","password":"p","dbname":"d"}\';;\n'
        'esac\n'),
    "docker": RECORD + (
        r'''
if [ "$1 $2" = "image inspect" ]; then
  if [ "${FAKE_TIME_CHECK:-}" = 1 ]; then python3 -c 'import time; print(time.monotonic())' > "$HOME/start"; fi
  echo "${FAKE_CAPABLE:-true}"; exit
fi
if [[ "$1" = run && "$*" == *"/usr/local/bin/render-rust-api"* ]]; then
  [ "${FAKE_RENDER_UNAVAILABLE:-}" != 1 ] || exit 125
  exit 0
fi
# A canceled daemon request becomes visible just after the first empty listing.
pending_snapshot() {
  if [ -f "$HOME/create-pending" ]; then
    if [ "${FAKE_VISIBILITY:-delayed}" = delayed ]; then mv "$HOME/create-pending" "$1"; fi
    exit 0
  fi
}
bridge=$(printf 'abc123%058d' 0)
prefix=${bridge:0:12}
if [ "$1 $2" = "network create" ]; then
  echo "${@: -1}" > "$HOME/net-name"
  if [ "${FAKE_PENDING:-}" = bridge ]; then
    touch "$HOME/create-pending"
    kill -TERM "$(cat "$HOME/hook.pid")"
    exec /bin/sleep 600
  fi
  touch "$HOME/owned-net"; echo "$bridge"; exit
fi
if [ "$1 $2" = "network ls" ]; then
  if [[ "$*" != *label=* ]]; then
    [ "${FAKE_PROJECT_NET:-existing}" != existing ] || echo def456
  else
    name=$(cat "$HOME/net-name")
    [[ "$*" == *"label=org.pol.is.writer-check-owner=$name"* ]] || exit 1
    if [[ "$*" == *name=^* && "$*" != *"name=^${name}$"* ]]; then exit 1; fi
    pending_snapshot "$HOME/owned-net"
    if [ -f "$HOME/owned-net" ]; then
      case "${FAKE_BRIDGE_LIST:-normal}" in
        short) echo "$prefix";;
        ambiguous) echo "$bridge"; printf '%064x\n' 9;;
        changed) printf '%064x\n' 9;;
        *) if [[ "$*" == *--no-trunc* ]]; then echo "$bridge"; else echo "$prefix"; fi;;
      esac
    fi
  fi
  exit 0
fi
if [ "$1 $2" = "network rm" ]; then
  if [ "$3" = "$prefix" ] && [ -f "$HOME/$prefix" ]; then rm "$HOME/$prefix"; exit; fi
  [[ "$3" = "$bridge" || "$3" = "$prefix" ]] || exit 1
  [ ! -f "$HOME/probe" ] || exit 1
  [ "${FAKE_KEEP_BRIDGE:-}" = 1 ] || rm "$HOME/owned-net"
  exit 0
fi
if [[ "$1" == ps && "$*" == *"name=^/polis-vote-writer-check-"* ]]; then
  [[ "$*" == *"label=org.pol.is.writer-check-owner=polis-vote-writer-check-"* ]] || exit 1
  pending_snapshot "$HOME/probe"
  [ ! -f "$HOME/probe" ] || printf '%064x\n' 1
  exit 0
fi
if [[ "$1 $2 $3" == "rm -f $(printf '%064x' 1)" ]]; then
  case "${FAKE_REMOVAL:-ok}" in fail) exit 1;; hang) echo "$$" > "$HOME/removing.pid"; exec /bin/sleep 600;; esac
  rm -f "$HOME/probe"; exit
fi
'''
        'if [ "$1" = login ]; then cat >/dev/null; fi\n'
        'if [ "$1" = "$FAKE_MIGRATION_FAILURE" ]; then exit 17; fi\n'
        'if [ "$1" = pull ] && [ "$2" = "$FAKE_PULL_FAILURE_REF" ]; then exit 17; fi\n'
        # The comment scores worker's container a few seconds after its start, then the math worker's: up, unless a test says otherwise.
        'if [ "$1" = inspect ] && [ "${@: -1}" = f00d00000005 ]; then [ "${FAKE_SCORES_WORKER_STATE-}" != __fail__ ] || exit 1; echo "${FAKE_SCORES_WORKER_STATE-running, 0 restarts, last exit code 0}"; exit 0; fi\n'
        'if [ "$1 $2" = "logs f00d00000005" ]; then [ "${FAKE_SCORES_WORKER_LINES-}" != __fail__ ] || exit 1; echo "${FAKE_SCORES_WORKER_LINES-polis_jobs math started owner=o}" >&2; exit 0; fi\n'
        'if [ "$1" = inspect ]; then [ "${FAKE_MATH_WORKER_STATE-}" != __fail__ ] || exit 1; echo "${FAKE_MATH_WORKER_STATE-running, 0 restarts, last exit code 0}"; fi\n'
        'if [ "$1" = logs ]; then [ "${FAKE_MATH_WORKER_LINES-}" != __fail__ ] || exit 1; echo "${FAKE_MATH_WORKER_LINES-polis_jobs math started owner=o}" >&2; fi\n'
        'if [ "$1" = rm ] && [ "${FAKE_DOCKER_RM_FAILURE:-0}" = 1 ]; then exit 1; fi\n'
        'if [ "$1" = stop ] && [ "${FAKE_DOCKER_STOP_FAILURE:-0}" = 1 ]; then exit 1; fi\n'
        # By label: the containers of LABELLED whose project and service both match exactly.
        'case "$*" in "ps -aq --filter label=com.docker.compose.project="*" --filter label=com.docker.compose.service="*)\n'
        '  [ "${FAKE_DOCKER_PS_FAILURE:-0}" != 1 ] || exit 1\n'
        '  while read -r id project service; do\n'
        '    if [ "$4 $6" = "label=com.docker.compose.project=$project label=com.docker.compose.service=$service" ]; then echo "$id"; fi\n'
        '  done <<< "${FAKE_LABELLED-}"; exit 0;; esac\n'
        'if [ "$1" = ps ]; then\n'
        '  filter=""\n'
        '  while [ $# -gt 0 ]; do [ "$1" = --filter ] && filter="${2#name=}"; shift; done\n'
        '  while read -r id name; do\n'
        '    if [ -z "$filter" ] || printf "/%s\\n" "$name" | grep -Eq -- "$filter"; then echo "$id"; fi\n'
        '  done < "$FAKE_CONTAINERS"\n'
        'fi\n'),
}


@pytest.mark.parametrize("command", [
    ["jq", "-r", ".username"],
    ["jq", "-r", '.services["nginx-proxy"].environment.RUST_API_ROUTES // ""'],
    ["docker", "login", "--username", "AWS", "--password-stdin", "registry.invalid"],
])
def test_pipeline_fakes_consume_all_input(tmp_path, command):
    _, env = _box(tmp_path, "server")
    payload = tmp_path / "input"
    # Larger than a pipe buffer: a non-reading fake cannot pass just because
    # the producer happened to finish before the consumer exited.
    payload.write_bytes(b"x" * (1024 * 1024))
    proc = subprocess.run(
        ["bash", "-o", "pipefail", "-c", 'cat "$1" | "${@:2}"',
         "pipeline", str(payload), *command],
        env=env, capture_output=True, text=True, timeout=10,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr


def _rewrite(text, root, rules):
    for old, new, at_least in rules:
        n = text.count(old)
        assert n >= at_least, f"the hook no longer contains {old!r}; update this test's rewrite"
        text = text.replace(old, new)
    return text


# What the identity tenant's JWKS_URI answers: its public signing keys.
JWKS_BODY = '{"keys":[{"kty":"RSA","use":"sig","alg":"RS256","kid":"tenant-key-1","n":"0vx7agoebGcQ","e":"AQAB"}]}'


def _box(tmp_path, service_type, worker_class=None, unit=True):
    root = tmp_path / "root"
    (root / "etc/app-info").mkdir(parents=True)
    (root / "etc/systemd/system").mkdir(parents=True)
    (root / "opt").mkdir()
    (root / "etc/app-info/service_type.txt").write_text(service_type + "\n")
    if worker_class is not None:
        (root / "etc/app-info/worker_class.txt").write_text(worker_class + "\n")
    (root / "etc/app-info/polis-jobs.env").write_text(f"POLIS_JOBS_IMAGE={JOBS_IMAGE}\n")
    if unit:
        (root / "etc/systemd/system/polis-jobs.service").write_text("[Service]\n")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "python3").symlink_to(sys.executable)
    for name, body in FAKES.items():
        (bin_dir / name).write_text(body)
        (bin_dir / name).chmod(0o755)
    containers = tmp_path / "containers"
    containers.write_text("".join(f"{i} {n}\n" for i, n in CONTAINERS))
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "HOME": str(tmp_path),
           "FAKE_LOG": str(tmp_path / "log"), "FAKE_CONTAINERS": str(containers),
           "FAKE_JWKS_BODY": JWKS_BODY}
    return root, env


def _run(tmp_path, script_path, rules, root, env):
    scripts = tmp_path / "scripts"
    scripts.mkdir(exist_ok=True)
    script = scripts / script_path.name
    script.write_text(_rewrite(script_path.read_text(), root, rules))
    proc = subprocess.run(["bash", str(script)], env=env, cwd=tmp_path,
                          capture_output=True, text=True, timeout=60)
    log = (tmp_path / "log").read_text().splitlines() if (tmp_path / "log").exists() else []
    return proc, log


REVISION = "89abcdef0123456789abcdef0123456789abcdef"
REGISTRY = "123456789012.dkr.ecr.us-east-1.amazonaws.com"
JOBS_IMAGE = f"{REGISTRY}/polis/delphi:latest"
REPOS = {"server": "polis/server", "nginx-proxy": "polis/nginx-proxy",
         "client-participation-alpha": "polis/client-participation-alpha",
         "delphi": "polis/delphi", "math-python": "polis/delphi", "migrate": "polis",
         "polis-api": "polis"}
# math-python runs the delphi image (deploy/build-images.sh).
IMAGES = {name: f"{REGISTRY}/{repo}@sha256:"
                + hashlib.sha256(("delphi" if name == "math-python" else name).encode()).hexdigest()
          for name, repo in REPOS.items()}
# The fake jq prints "value"; the hook hashes what jq prints.
WEB_ARGS_SHA256 = hashlib.sha256(b"value\n").hexdigest()
ROLE_IMAGES = {"server": ["server", "nginx-proxy", "client-participation-alpha", "polis-api"],
               "delphi": ["delphi", "math-python"], "math": [],
               "delphi-large": ["delphi"], "delphi-worker": ["delphi"]}
COMPOSE_FILES = "-f docker-compose.yml -f docker-compose.images.yml "
RUST_CONFIG = "-f docker-compose.yml --profile rust-api config --format json"


def _manifest(revision=REVISION, changes=None):
    """The image manifest the deploy workflow writes; a None value drops a line."""
    lines = {"revision": revision, **IMAGES, "web-build-args-sha256": WEB_ARGS_SHA256, **(changes or {})}
    return "".join(f"{k}={v}\n" for k, v in lines.items() if v is not None)


def _deploy(tmp_path, service_type, migration_failure="", revision=REVISION,
            not_on_branch=False, images="default", previous=None, pull_failure_ref="", rust_api_routes="", polis_api_start="0", rust_start_failure=False, transport="tls",
            shadow_start_failure=False, shadow_comments_switch=None, shadow_settings_wrong=None,
            reads_start_failure=False, reads_switches_wrong=None, reads_settings_wrong=None,
            env_extra=None, delphi_shadow_settings_wrong=None, delphi_shadow_start_failure=False,
            compose_ps="math-python", compose_ps_failure=False, hook_rules=(), graph_list_composed=None,
            derived_worker_wrong=None, derived_worker_start_failure=False,
            math_worker_wrong=None, math_worker_start_failure=False, math_worker_state=None, math_worker_lines=None,
            jwks_switches_on=None, jwks_uri=None, jwks_body=None, jwks_fetch_failure=False, jwks_invalid=False,
            jwks_settings_wrong=None, jwks_stale=None, jwks_settings_missing=None, fakes=None,
            routing_settings_elsewhere=None, previous_env=None, writer_env=None, main_writer_env=None, nginx_env=None,
            shadow_env=None, previous_password=None, hook_path=None, **kw):
    root, env = _box(tmp_path, service_type, **kw)
    env.update(fakes or {})
    # The composed model both writer plans read from: routes on nginx-proxy,
    # writer settings on polis-api-writers, and main_writer_env (normally empty)
    # on polis-api so main-service refusal can be exercised directly.
    writers_env = dict(writer_env or {})
    if "FAKE_POST_VOTES_SWITCH" in env:
        writers_env["POLIS_API_POST_VOTES"] = env["FAKE_POST_VOTES_SWITCH"]
    if "FAKE_POST_COMMENTS_SWITCH" in env:
        writers_env["POLIS_API_POST_COMMENTS"] = env["FAKE_POST_COMMENTS_SWITCH"]
    main_env = dict(main_writer_env or {})
    proxy_env = {"RUST_API_ROUTES": rust_api_routes, **(nginx_env or {})}
    env["FAKE_WRITER_MODEL"] = json.dumps({"services": {
        "polis-api": {"environment": main_env},
        "polis-api-writers": {"environment": writers_env},
        "nginx-proxy": {"environment": proxy_env}}})
    if shadow_env is not None:
        model = json.loads(env["FAKE_WRITER_MODEL"])
        model["services"]["polis-api-shadow"] = {"environment": shadow_env}
        env["FAKE_WRITER_MODEL"] = json.dumps(model)
    final = json.loads(env["FAKE_WRITER_MODEL"])
    if "FAKE_FINAL_SWITCH" in env:
        final["services"]["polis-api-writers"]["environment"]["POLIS_API_POST_VOTES"] = env["FAKE_FINAL_SWITCH"]
    if "FAKE_FINAL_COMMENT_SWITCH" in env:
        final["services"]["polis-api-writers"]["environment"]["POLIS_API_POST_COMMENTS"] = env["FAKE_FINAL_COMMENT_SWITCH"]
    final["services"]["polis-api"]["image"] = IMAGES["polis-api"]
    final["services"]["polis-api-writers"]["image"] = env.get("FAKE_FINAL_IMAGE", IMAGES["polis-api"])
    final["services"]["nginx-proxy"]["environment"]["RUST_API_ROUTES"] = env.get("FAKE_FINAL_ROUTES", rust_api_routes)
    final["networks"] = {"polis-net": {"name": "polis_polis-net"}}
    env["FAKE_FINAL_MODEL"] = json.dumps(final)
    if routing_settings_elsewhere is not None:
        env["FAKE_ROUTING_SETTINGS_ELSEWHERE"] = routing_settings_elsewhere
    if jwks_switches_on is not None:
        env["FAKE_JWKS_SWITCHES_ON"] = jwks_switches_on
    if jwks_uri is not None:
        env["FAKE_JWKS_URI"] = jwks_uri
    if jwks_body is not None:
        env["FAKE_JWKS_BODY"] = jwks_body
    env["FAKE_JWKS_FETCH_FAILURE"] = "1" if jwks_fetch_failure else "0"
    env["FAKE_JWKS_INVALID"] = "1" if jwks_invalid else "0"
    if jwks_settings_wrong is not None:
        env["FAKE_JWKS_SETTINGS_WRONG"] = jwks_settings_wrong
    if jwks_settings_missing is not None:
        env["FAKE_JWKS_SETTINGS_MISSING"] = jwks_settings_missing
    if derived_worker_wrong is not None:
        env["FAKE_DERIVED_WORKER_WRONG"] = derived_worker_wrong
    env["FAKE_DERIVED_WORKER_START_FAILURE"] = "1" if derived_worker_start_failure else "0"
    if math_worker_wrong is not None:
        env["FAKE_MATH_WORKER_WRONG"] = math_worker_wrong
    env["FAKE_MATH_WORKER_START_FAILURE"] = "1" if math_worker_start_failure else "0"
    if math_worker_state is not None:
        env["FAKE_MATH_WORKER_STATE"] = math_worker_state
    if math_worker_lines is not None:
        env["FAKE_MATH_WORKER_LINES"] = math_worker_lines
    if env_extra is not None:
        env["FAKE_ENV_EXTRA"] = env_extra
    if graph_list_composed is not None:
        env["FAKE_GRAPH_LIST_COMPOSED"] = graph_list_composed
    if delphi_shadow_settings_wrong is not None:
        env["FAKE_DELPHI_SHADOW_SETTINGS_WRONG"] = delphi_shadow_settings_wrong
    env["FAKE_DELPHI_SHADOW_START_FAILURE"] = "1" if delphi_shadow_start_failure else "0"
    # What `ps -a --services` prints after `down`: by default the Delphi box's
    # math-python, which `down` leaves running (Compose v2.40.0, -f named).
    env["FAKE_COMPOSE_PS"] = compose_ps
    env["FAKE_COMPOSE_PS_FAILURE"] = "1" if compose_ps_failure else "0"
    env["FAKE_READS_START_FAILURE"] = "1" if reads_start_failure else "0"
    if reads_switches_wrong is not None:
        env["FAKE_READS_SWITCHES_WRONG"] = reads_switches_wrong
    if reads_settings_wrong is not None:
        env["FAKE_READS_SETTINGS_WRONG"] = reads_settings_wrong
    if shadow_comments_switch is not None:
        env["FAKE_SHADOW_COMMENTS_SWITCH"] = shadow_comments_switch
    if shadow_settings_wrong is not None:
        env["FAKE_SHADOW_SETTINGS_WRONG"] = shadow_settings_wrong
    env["FAKE_MIGRATION_FAILURE"] = migration_failure
    env["FAKE_PULL_FAILURE_REF"] = pull_failure_ref
    env["FAKE_RUST_API_ROUTES"] = rust_api_routes
    env["FAKE_POLIS_API_START"] = polis_api_start
    env["FAKE_POLIS_API_TRANSPORT"] = transport
    env["FAKE_RUST_START_FAILURE"] = "1" if rust_start_failure else "0"
    env["FAKE_SHADOW_START_FAILURE"] = "1" if shadow_start_failure else "0"
    env["FAKE_NOT_ON_BRANCH"] = "1" if not_on_branch else ""
    # The deploy workflow writes the bundle's commit and image manifest next to the hook.
    scripts = tmp_path / "scripts"
    scripts.mkdir()
    if revision is not None:
        (scripts / "deploy-revision.txt").write_text(revision + "\n")
    if images is not None:
        (scripts / "deploy-images.txt").write_text(_manifest() if images == "default" else images)
    if previous is not None:
        (root / "opt/polis").mkdir()
        (root / "opt/polis/deployed-images.txt").write_text(previous)
    if previous_password is not None:
        settings = root / "opt/polis/service-settings"
        settings.mkdir(parents=True, mode=0o700)
        for old in ("routing-password", "routing-password.new"):
            if previous_password in ("dir", "nonempty"):
                (settings / old).mkdir()
                if previous_password == "nonempty" and old == "routing-password":
                    (settings / old / "existing").touch()
            else:
                (settings / old).write_bytes(previous_password)
    if previous_env is not None:
        checkout = root / "opt/polis/polis"
        checkout.mkdir(parents=True, exist_ok=True)
        (checkout / ".env").write_bytes(previous_env)
    # What an earlier deploy left at the keys' path: file text, or "dir".
    if jwks_stale is not None:
        (root / "opt/polis/polis").mkdir(parents=True, exist_ok=True)
        stale = root / "opt/polis/polis/polis-api-read-jwks.json"
        if jwks_stale == "dir":
            stale.mkdir()
        else:
            stale.write_text(jwks_stale)
    rules = [("/usr/local/bin/docker-compose", "docker-compose", 2),
             ("/etc/app-info/", f"{root}/etc/app-info/", 2),
             ("/etc/systemd/system/", f"{root}/etc/systemd/system/", 0),
             ("/opt/polis", f"{root}/opt/polis", 2), *hook_rules]
    helper = HOOK_PATH.parent / "topic-report-environment.py"
    rules.append(("scripts/topic-report-environment.py", str(helper), 1))
    # Stage the release files at the same paths relative to the hook as the bundle.
    nginx = HOOK_PATH.parents[1] / "file-server/nginx"
    bundle = tmp_path / "file-server/nginx"
    bundle.parent.mkdir()
    if env.get("FAKE_ALTER_LOCATION"):
        shutil.copytree(nginx / "rust-api", bundle / "rust-api")
        (bundle / "render-rust-api.sh").symlink_to(nginx / "render-rust-api.sh")
        marker = "location @polis_api_vote_write {"
        template = bundle / "rust-api/postVotes.location.conf.template"
        template.write_text(template.read_text().replace(marker, "location @changed {"))
        with (bundle / "rust-api/pca2.location.conf.template").open("a") as template:
            template.write(marker + "\n")
    else:
        bundle.symlink_to(nginx)
    if (helper.parent / "vote-writer-probe.py").exists():
        rules.append(("scripts/vote-writer-probe.py", str(helper.parent / "vote-writer-probe.py"), 1))
    rules.append(("set -eo pipefail", 'set -eo pipefail\necho "$$" > "$HOME/hook.pid"', 1))
    return _run(tmp_path, hook_path or HOOK_PATH, rules, root, env)


def _writer_on(routes):
    """Each writer's switch at 1 when its route is selected, as the deploy requires."""
    words = routes.replace(",", " ").split()
    out = {}
    if "postVotes" in words:
        out["FAKE_POST_VOTES_SWITCH"] = "1"
    if "postComments" in words:
        out["FAKE_POST_COMMENTS_SWITCH"] = "1"
    return out


def _calls(log, tool):
    return [line[len(tool) + 1:] for line in log if line.split(" ", 1)[0] == tool]


def _compose(log):
    """docker-compose calls, without the image override every replacement carries."""
    return [c[len(COMPOSE_FILES):] if c.startswith(COMPOSE_FILES) else c for c in _calls(log, "docker-compose")]


def _removed(log):
    """The container ids the cleanup's `docker rm -f` named."""
    (rm,) = [c for c in _calls(log, "docker") if c.startswith("rm -f")]
    return set(rm.split()[2:])


ALL_IDS = {i for i, _ in CONTAINERS}
UNCHANGED = {
    "server": ["up -d server nginx-proxy client-participation-alpha --no-build --force-recreate"],
    "delphi": ["up -d delphi math-python --no-build --force-recreate"],
    "math": [],

}


@pytest.mark.parametrize("service_type", sorted(UNCHANGED))
def test_the_other_service_types_behave_as_before(tmp_path, service_type):
    proc, log = _deploy(tmp_path, service_type)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert [c for c in compose if c.startswith("up")] == UNCHANGED[service_type]
    assert not [c for c in compose if c.startswith("build")]
    if UNCHANGED[service_type]:
        down = "--profile rust-api down" if service_type == "server" else "down"
        assert compose.index(down) < compose.index(UNCHANGED[service_type][0])
    assert _calls(log, "systemctl") == []
    assert not [c for c in _calls(log, "docker") if c.startswith(("rm ", "system prune"))]


# nginx's entrypoint splits RUST_API_ROUTES on commas and blanks; a value with
# no route in it renders no Rust route, so polis-api is not started either.
@pytest.mark.parametrize("routes,starts", [
    ("", False), (" ", False), (",", False), (" , ,", False),
    ("robots,about", True), ("pca2", True), (" robots ", True),
])
def test_route_selection_starts_polis_api_without_the_independent_start_flag(tmp_path, routes, starts):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    ups = [c for c in _compose(log) if c.startswith("up")]
    if starts:
        assert ups == UNCHANGED["server"] + ["up -d --no-deps --no-build --force-recreate polis-api"]
    else:
        assert ups == UNCHANGED["server"]
    # Environment comes from the new revision before its image-only override
    # is written; the old deployment's override is not needed to resolve it.
    assert RUST_CONFIG in _calls(log, "docker-compose")
    assert '-r .services["nginx-proxy"].environment.RUST_API_ROUTES // ""' in _calls(log, "jq")
    # Pulled either way, before the migration, so turning the switch on needs
    # no other change to the bundle.
    assert log.index(f"docker pull {IMAGES['polis-api']}") < log.index(
        "docker run --rm --network host --env-file .env polis-migrate:deploy deploy")


@pytest.mark.parametrize("service_type,worker_class", [("delphi-large", "large"),
                                                       ("delphi-worker", "delphi")])
def test_a_worker_box_restarts_only_its_daemon_unit(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert not [c for c in compose if c.startswith("up")], "a worker box starts no compose service"
    assert not [c for c in compose if c.startswith("build")]
    assert _calls(log, "systemctl") == ["restart --no-block polis-jobs.service"]
    # Tagged as the unit's image before the restart, so the restart runs it.
    assert log.index(f"docker tag {IMAGES['delphi']} {JOBS_IMAGE}") < log.index(
        "systemctl restart --no-block polis-jobs.service")
    # The cleanup spares the running daemon; the restart drains it.
    assert not [c for c in _calls(log, "docker") if c.startswith(("rm ", "system prune"))]
    assert f"worker class '{worker_class}'" in proc.stdout


def test_only_the_large_box_writes_the_readiness_identity(tmp_path):
    for service_type, worker_class in (("delphi-large", "large"), ("delphi-worker", "delphi")):
        box = tmp_path / service_type
        box.mkdir()
        proc, log = _deploy(box, service_type, worker_class=worker_class)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        env_file = box / "root/opt/polis/polis/.env"
        wrote = "MATH_POLLER_SOURCE_COMMIT=" in env_file.read_text()
        assert wrote == (service_type == "delphi-large")


@pytest.mark.parametrize("service_type,worker_class,unit,reason", [
    ("delphi-large", "delphi", True, "worker_class.txt says 'delphi'"),
    ("delphi-worker", "large", True, "worker_class.txt says 'large'"),
    ("delphi-worker", None, True, "worker_class.txt says ''"),
    ("delphi-large", "large", False, "polis-jobs.service is missing"),
])
def test_a_worker_box_that_does_not_match_fails_the_deploy(tmp_path, service_type, worker_class,
                                                           unit, reason):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class, unit=unit)
    assert proc.returncode != 0
    assert reason in proc.stdout
    assert not [c for c in _compose(log) if c.startswith(("build", "up"))]
    assert _calls(log, "systemctl") == []


@pytest.mark.parametrize("service_type", ["server", "delphi", "math", "delphi-large", "delphi-worker", "unknown"])
def test_the_stop_hook_leaves_every_service_running(tmp_path, service_type):
    root, env = _box(tmp_path, service_type)
    # No path rewrite: the revised hook has no external calls or absolute paths.
    proc, log = _run(tmp_path, STOP_PATH, [], root, env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert log == []
    assert "AfterInstall" in proc.stdout


@pytest.mark.parametrize("service_type,worker_class", [
    ("server", None), ("delphi", None), ("math", None),
    ("delphi-large", "large"), ("delphi-worker", "delphi"),
])
def test_migration_succeeds_before_any_service_replacement(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    pull = f"docker pull {IMAGES['migrate']}"
    apply = "docker run --rm --network host --env-file .env polis-migrate:deploy deploy"
    assert log.count(pull) == log.count(apply) == 1
    assert log.index(pull) < log.index(apply)
    assert not [c for c in log if c.startswith("docker build")]
    for name in ROLE_IMAGES[service_type]:
        assert log.index(f"docker pull {IMAGES[name]}") < log.index(apply)
    # Compose calls carry the image override files; compare their subcommands.
    unprefixed = [call.replace(f"docker-compose {COMPOSE_FILES}", "docker-compose ", 1) for call in log]
    replacements = [i for i, call in enumerate(unprefixed) if call.startswith((
        "docker-compose down", "docker-compose --profile rust-api down", "docker rm ", "docker system prune",
        "docker-compose up", "systemctl restart"))]
    assert replacements or service_type == "math"
    assert not replacements or log.index(apply) < min(replacements)


@pytest.mark.parametrize("failure", ["pull", "run"])
@pytest.mark.parametrize("service_type,worker_class", [
    ("server", None), ("delphi", None), ("math", None),
    ("delphi-large", "large"), ("delphi-worker", "delphi"),
])
def test_migration_failure_preserves_every_running_service(tmp_path, service_type, worker_class, failure):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        migration_failure=failure)
    assert proc.returncode == 17, proc.stdout + proc.stderr
    assert [c for c in _compose(log) if c not in ("config --format json", RUST_CONFIG)] == []
    assert _calls(log, "systemctl") == []
    docker = _calls(log, "docker")
    pulls = ["pull"] * (1 + len(ROLE_IMAGES[service_type]))
    assert [call.split()[0] for call in docker] == (["login", "pull"] if failure == "pull" else ["login", *pulls, "tag", "run"])


@pytest.mark.parametrize("start", ["0", "1"])
@pytest.mark.parametrize("routes", ["", " , ", "pca2"])
def test_rust_digest_pull_failure_only_fails_when_a_route_is_selected(tmp_path, start, routes):
    proc, log = _deploy(tmp_path, "server", polis_api_start=start,
                        rust_api_routes=routes, pull_failure_ref=IMAGES["polis-api"])
    selected = routes == "pca2"
    assert proc.returncode == (17 if selected else 0), proc.stdout + proc.stderr
    pulls = [c for c in _calls(log, "docker") if c.startswith("pull ")]
    assert pulls == [f"pull {IMAGES[name]}" for name in ["migrate", *ROLE_IMAGES["server"]]]
    assert log.index(f"docker-compose {RUST_CONFIG}") < log.index(f"docker pull {IMAGES['migrate']}")
    calls = _compose(log)
    assert not any(c.startswith("up") and c.endswith("polis-api") for c in calls)
    assert [c for c in calls if c.startswith("up")] == ([] if selected else UNCHANGED["server"])
    assert ("--profile rust-api down" in calls) == (not selected)
    assert proc.stderr.count("Could not pull polis-api;") == (0 if selected else 1)
    migrations = [c for c in _calls(log, "docker") if c.startswith("run ")]
    assert bool(migrations) == (not selected)
    deployed = tmp_path / "root/opt/polis/deployed-images.txt"
    assert deployed.exists() == (not selected)
    if not selected:
        assert deployed.read_text() == _manifest()


@pytest.mark.parametrize("name", ["migrate", "server", "nginx-proxy", "client-participation-alpha"])
def test_required_image_pull_failure_stays_fatal_with_warm_rust(tmp_path, name):
    proc, log = _deploy(tmp_path, "server", polis_api_start="1", pull_failure_ref=IMAGES[name])
    assert proc.returncode == 17, proc.stdout + proc.stderr
    assert not [c for c in _calls(log, "docker") if c.startswith("run ")]
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]
    assert "Could not pull polis-api;" not in proc.stderr


def test_the_checkout_is_the_bundle_commit_not_the_branch_head(tmp_path):
    proc, log = _deploy(tmp_path, "server")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    git = _calls(log, "git")
    assert f"reset --hard {REVISION}" in git
    assert not [c for c in git if c.startswith(("pull", "reset --hard origin/"))]
    assert git.index(f"merge-base --is-ancestor {REVISION} origin/stable") < git.index(f"reset --hard {REVISION}")
    # Checked out before the runner image for this commit is pulled.
    assert log.index(f"git reset --hard {REVISION}") < log.index(f"docker pull {IMAGES['migrate']}")


@pytest.mark.parametrize("revision,not_on_branch,reason", [
    (None, False, "names no source commit"),
    ("stable", False, "names no source commit"),
    ("0123", False, "names no source commit"),
    (REVISION, True, "is not on origin/stable"),
])
def test_a_bundle_without_an_on_branch_commit_deploys_nothing(tmp_path, revision, not_on_branch, reason):
    proc, log = _deploy(tmp_path, "server", revision=revision, not_on_branch=not_on_branch)
    assert proc.returncode != 0
    assert reason in proc.stdout
    assert not [c for c in _calls(log, "git") if c.startswith("reset")]
    assert _calls(log, "docker") == [] and _calls(log, "docker-compose") == []


@pytest.mark.parametrize("service_type,worker_class", [
    ("server", None), ("delphi", None), ("math", None),
    ("delphi-large", "large"), ("delphi-worker", "delphi"),
])
def test_every_image_is_pulled_by_digest_and_nothing_is_built(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    pulls = [c.split()[1] for c in _calls(log, "docker") if c.startswith("pull")]
    assert pulls == [IMAGES["migrate"]] + [IMAGES[name] for name in ROLE_IMAGES[service_type]]
    assert not [c for c in _compose(log) if c.startswith("build")]
    # Every replacement runs the override, which names the pulled digests.
    assert all(c.startswith(COMPOSE_FILES) for c in _calls(log, "docker-compose") if c not in ("config --format json", RUST_CONFIG))
    override = (tmp_path / "root/opt/polis/polis/docker-compose.images.yml").read_text()
    for name in ROLE_IMAGES[service_type]:
        assert f"  {name}:\n    image: {IMAGES[name]}\n" in override
    assert ROLE_IMAGES[service_type] or override == "services: {}\n"


@pytest.mark.parametrize("images,reason", [
    (None, "has no image manifest for commit"),
    (_manifest(revision="0" * 40), "has no image manifest for commit"),
    (_manifest(changes={"server": None}), "no digest in this registry for 'server'"),
    (_manifest(changes={"polis-api": None}), "no digest in this registry for 'polis-api'"),
    (_manifest(changes={"server": f"{REGISTRY}/polis/server:{REVISION}"}), "no digest in this registry for 'server'"),
    (_manifest(changes={"server": IMAGES["server"].replace("123456789012", "999999999999")}),
     "no digest in this registry for 'server'"),
])
def test_a_bundle_without_its_images_deploys_nothing(tmp_path, images, reason):
    proc, log = _deploy(tmp_path, "server", images=images)
    assert proc.returncode != 0
    assert reason in proc.stdout
    assert not [c for c in _calls(log, "docker") if c.startswith("run")]
    assert all(c == RUST_CONFIG for c in _compose(log))


def test_a_web_image_built_with_other_public_settings_is_refused(tmp_path):
    proc, log = _deploy(tmp_path, "server", images=_manifest(changes={"web-build-args-sha256": "0" * 64}))
    assert proc.returncode != 0
    assert "other public settings" in proc.stdout
    assert not [c for c in _calls(log, "docker") if c.startswith("run")]
    assert _compose(log) == [RUST_CONFIG, RUST_CONFIG, "config --format json"]


def test_the_previous_deployments_replaced_images_are_removed(tmp_path):
    old = IMAGES["server"][:-64] + "c" * 64
    proc, log = _deploy(tmp_path, "server", previous=_manifest(changes={"server": old}))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert [c for c in _calls(log, "docker") if c.startswith("image rm")] == [f"image rm {old}"]
    assert log.index(f"docker image rm {old}") > log.index(
        f"docker-compose {COMPOSE_FILES}{UNCHANGED['server'][0]}")
    assert (tmp_path / "root/opt/polis/deployed-images.txt").read_text() == _manifest()


@pytest.mark.parametrize("start", ["", "true", "2", " 1"])
def test_invalid_start_refuses_before_down(tmp_path, start):
    proc, log = _deploy(tmp_path, "server", polis_api_start=start)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("routes", ["", " , ", "pca2"])
def test_failed_rust_start_only_fails_deploy_when_a_route_is_selected(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", polis_api_start="1", rust_api_routes=routes, rust_start_failure=True)
    assert (proc.returncode != 0) == (routes == "pca2")
    if routes != "pca2":
        assert "continuing the Node deployment" in proc.stderr
        assert (tmp_path / "root/opt/polis/deployed-images.txt").read_text() == _manifest()
    calls = _compose(log)
    assert calls[-2:] == UNCHANGED["server"] + ["up -d --no-deps --no-build --force-recreate polis-api"]
    assert calls.count("--profile rust-api down") == 1


def test_warm_service_starts_with_no_selected_routes(tmp_path):
    proc, log = _deploy(tmp_path, "server", polis_api_start="1")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["server"] + [
        "up -d --no-deps --no-build --force-recreate polis-api"]


@pytest.mark.parametrize("transport", ["docker-internal", "loopback", "local"])
def test_web_service_refuses_unverified_transport_before_down(tmp_path, transport):
    proc, log = _deploy(tmp_path, "server", polis_api_start="1", transport=transport)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("routes", ["", " , "])
def test_disabling_the_warm_start_removes_the_previous_profile_container(tmp_path, routes):
    # Model an already-running profile service: plain down does not remove it.
    running = tmp_path / "rust-running"
    running.touch()
    proc, log = _deploy(tmp_path, "server", polis_api_start="0", rust_api_routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not running.exists()
    calls = _compose(log)
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])
    assert not any(c.startswith("up") and c.endswith("polis-api") for c in calls)


# The vote shadow (RUST_API_ROUTES names votesShadow): nginx copies each vote
# Node answers to polis-api-shadow, which runs the polis-api image the hook
# already pulls. The route list is split on commas and blanks, as nginx's
# renderer splits it.
POLIS_API_UP = "up -d --no-deps --no-build --force-recreate polis-api"
WRITERS_UP = "up -d --no-deps --no-build --force-recreate polis-api-writers"
SHADOW_UP = "up -d --no-deps --no-build --force-recreate polis-api-shadow"
SHADOW_TRANSPORT = '-r .services["polis-api-shadow"].environment.POLIS_API_DB_TRANSPORT // "tls"'


@pytest.mark.parametrize("routes", ["votesShadow", "pca2,votesShadow", " pca2 , votesShadow ",
                                    "pca2 votesShadow", "votesShadow,votesShadow", "votesRead,votesShadow"])
def test_the_vote_shadow_starts_after_polis_api_when_selected(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _compose(log)
    assert [c for c in calls if c.startswith("up")] == UNCHANGED["server"] + [POLIS_API_UP, SHADOW_UP]
    # The shared teardown removes the previous shadow container too.
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])
    # It runs the polis-api digest; nothing else is pulled for it.
    pulls = [c for c in _calls(log, "docker") if c.startswith("pull ")]
    assert pulls == [f"pull {IMAGES[name]}" for name in ["migrate", *ROLE_IMAGES["server"]]]
    override = (tmp_path / "root/opt/polis/polis/docker-compose.images.yml").read_text()
    assert f"  polis-api-shadow:\n    image: {IMAGES['polis-api']}\n" in override
    # Its database transport is checked before anything is replaced.
    assert SHADOW_TRANSPORT in _calls(log, "jq")
    assert log.index(f"jq {SHADOW_TRANSPORT}") < log.index(f"docker pull {IMAGES['migrate']}")


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "votesRead", "votesShadows", "xvotesShadow",
                                    "votesshadow", "pca2,votesRead"])
def test_the_vote_shadow_is_not_started_unselected(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _compose(log)
    assert SHADOW_UP not in calls
    assert SHADOW_TRANSPORT not in _calls(log, "jq")
    # The shadow is in the rust-api profile, so a container from an earlier
    # selection is removed by the teardown before anything starts.
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])


@pytest.mark.parametrize("routes", ["postVotes,votesShadow", "votesShadow postVotes",
                                    "pca2, postVotes ,votesShadow"])
def test_the_shadow_and_the_live_vote_writer_are_refused_together(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode != 0
    assert "votesShadow and postVotes" in proc.stderr
    # Refused before any image, migration or service replacement.
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


def test_a_shadow_start_failure_fails_the_deploy(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,votesShadow", shadow_start_failure=True)
    assert proc.returncode != 0
    assert "polis-api-shadow start failed" in proc.stderr
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["server"] + [POLIS_API_UP, SHADOW_UP]
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("transport", ["docker-internal", "loopback", "local"])
def test_the_shadow_refuses_unverified_transport_before_down(tmp_path, transport):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="votesShadow", transport=transport)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


def test_the_shadow_service_carries_its_own_writer_settings():
    # The writer's settings live in the service's own environment, so the
    # shared env document carries none of them; the signing key is blanked.
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api-shadow:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    for line in ["profiles: [rust-api]", "image: polis/polis-api:local",
                 "- POLIS_API_ROLE=shadow", "- POLIS_API_SHADOW_LISTEN=0.0.0.0:5101",
                 "- POLIS_API_POST_VOTES=observe",
                 "- POLIS_API_POST_VOTES_DATABASE_URL=${DATABASE_URL:-}",
                 "- TOPICAL_COMMENT_RATIO=0", "- SHOULD_USE_TRANSLATION_API=false",
                 "- POLIS_API_WRITER_PRIORITIES_CACHE_BYTES=134217728",
                 "- JWT_PRIVATE_KEY=", "- JWT_PRIVATE_KEY_PATH=",
                 "- POLIS_API_DB_TRANSPORT=${POLIS_API_DB_TRANSPORT:-tls}",
                 "- POLIS_API_DB_CA_FILE=${POLIS_API_DB_CA_FILE:-/etc/polis/rds-global-bundle.pem}",
                 "- POLIS_API_DB_HOST_ALLOWLIST=${POLIS_API_DB_HOST_ALLOWLIST:-}",
                 "cpus: 0.25", "mem_limit: 384m", "read_only: true", "cap_drop: [ALL]"]:
        assert line in lines, line
    (rate,) = [line for line in lines if line.startswith("- POLIS_API_SHADOW_MAX_PER_SECOND=")]
    assert 1 <= int(rate.split("=", 1)[1]) <= 25
    assert not [line for line in lines if line.startswith("ports:")], "the shadow publishes no port"


# The comment shadow (RUST_API_ROUTES names commentsShadow): nginx copies each
# comment Node answers to the same polis-api-shadow service, which starts when
# either shadow is selected. Its comment observer's switch is derived here
# from the route list and written into the Compose override the hook writes:
# observe exactly when commentsShadow is named, and otherwise nothing, which
# leaves docker-compose.yml's empty switch.
SHADOW_COMMENTS_SWITCH = '-r .services["polis-api-shadow"].environment.POLIS_API_POST_COMMENTS // ""'
SHADOW_CONFIG = COMPOSE_FILES + "--profile rust-api config --format json"
SHADOW_IMAGE_LINES = f"  polis-api-shadow:\n    image: {IMAGES['polis-api']}\n"
SHADOW_OBSERVE_LINES = "    environment:\n      - POLIS_API_POST_COMMENTS=observe\n"


VOTE_PROXY_LINES = (
    "    environment:\n"
    "      - POLIS_API_POST_VOTES_CONVERSATIONS=${POLIS_API_POST_VOTES_CONVERSATIONS:-}\n"
    "      - POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=${POLIS_API_POST_VOTES_IDENTITY_NO_WRITE:-}\n"
    "      - POLIS_API_POST_VOTES_FIRST_CONTACT=${POLIS_API_POST_VOTES_FIRST_CONTACT:-}\n"
    "      - POLIS_API_POST_VOTES_WAIT=${POLIS_API_POST_VOTES_WAIT:-}\n"
)


def _override(tmp_path):
    return (tmp_path / "root/opt/polis/polis/docker-compose.images.yml").read_text()


@pytest.mark.parametrize("routes", ["commentsShadow", "pca2,commentsShadow", " pca2 , commentsShadow ",
                                    "pca2 commentsShadow", "commentsShadow,commentsShadow",
                                    "comments,commentsShadow", "pca2,votesShadow,commentsShadow",
                                    "commentsShadow,votesShadow,pca2", "pca2 votesShadow commentsShadow",
                                    "commentsShadow,postVotes"])
def test_the_shadow_service_starts_with_the_comment_observer_when_selected(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _compose(log)
    has_writer = "postVotes" in routes.replace(",", " ").split()
    assert [c for c in calls if c.startswith("up")] == UNCHANGED["server"] + [POLIS_API_UP] + (
        [WRITERS_UP] if has_writer else []) + [SHADOW_UP]
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])
    # One service, started once, on the polis-api digest; nothing else is pulled.
    assert calls.count(SHADOW_UP) == 1
    pulls = [c for c in _calls(log, "docker") if c.startswith("pull ")]
    assert pulls == [f"pull {IMAGES[name]}" for name in ["migrate", *ROLE_IMAGES["server"]]]
    # The override names the image and switches the comment observer on, and
    # says nothing else about the service.
    override = _override(tmp_path)
    assert override.endswith(SHADOW_IMAGE_LINES + SHADOW_OBSERVE_LINES)
    # Only the proxy and the dedicated writer gain settings with postVotes.
    proxy = f"  nginx-proxy:\n    image: {IMAGES['nginx-proxy']}\n"
    assert _service_block(override, "nginx-proxy") == proxy + (VOTE_PROXY_LINES if has_writer else "")
    if has_writer:
        assert _service_block(override, "polis-api-writers") == WRITERS_IMAGE_LINES + "    environment:\n" + WRITER_LINES
    assert override.count("POLIS_API_POST_COMMENTS") == 1
    assert override.count("environment:") == 1 + 2 * has_writer
    # The composed switch is read back before anything is replaced.
    assert SHADOW_COMMENTS_SWITCH in _calls(log, "jq")
    assert log.index(f"jq {SHADOW_COMMENTS_SWITCH}") < log.index(
        f"docker-compose {COMPOSE_FILES}--profile rust-api down")
    assert SHADOW_CONFIG in _calls(log, "docker-compose")
    assert SHADOW_TRANSPORT in _calls(log, "jq")


@pytest.mark.parametrize("routes", ["votesShadow", "pca2,votesShadow", " pca2 , votesShadow ",
                                    "pca2 votesShadow", "votesRead,votesShadow", "votesShadow,postComments"])
def test_the_vote_shadow_alone_leaves_the_comment_observer_off(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    has_comment = "postComments" in routes.replace(",", " ").split()
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["server"] + [POLIS_API_UP] + (
        [WRITERS_UP] if has_comment else []) + [SHADOW_UP]
    override = _override(tmp_path)
    writers_block = (WRITERS_IMAGE_LINES + "    environment:\n" + COMMENT_WRITER_LINES) if has_comment else ""
    expected = "services:\n" + "".join(f"  {name}:\n    image: {IMAGES[name]}\n"
                                       for name in ROLE_IMAGES["server"]) + writers_block + SHADOW_IMAGE_LINES
    if has_comment:
        image = f"  nginx-proxy:\n    image: {IMAGES['nginx-proxy']}\n"
        settings = "".join("      - POLIS_API_POST_COMMENTS_%s=${POLIS_API_POST_COMMENTS_%s:-}\n" % (key, key)
                           for key in ("CONVERSATIONS", "IDENTITY_NO_WRITE", "FIRST_CONTACT",
                                       "WAIT", "SEEDS", "MODERATION_EMAIL"))
        expected = expected.replace(image, image + "    environment:\n" + settings)
    assert override == expected
    if not has_comment:
        assert "environment" not in override and "POLIS_API_POST_COMMENTS" not in override
    else:
        assert "POLIS_API_POST_COMMENTS" not in _service_block(override, "polis-api-shadow")
    # The composed switch is still read back, and must be empty.
    assert SHADOW_COMMENTS_SWITCH in _calls(log, "jq")


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "pca2,version", "comments", "pca2,comments",
                                    "commentsShadows", "xcommentsShadow", "commentsshadow", "CommentsShadow",
                                    "commentShadow", "postComments"])
def test_no_shadow_selected_starts_no_shadow_service_and_writes_no_switch(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _compose(log)
    assert SHADOW_UP not in calls
    assert SHADOW_TRANSPORT not in _calls(log, "jq")
    assert SHADOW_COMMENTS_SWITCH not in _calls(log, "jq")
    override = _override(tmp_path)
    assert override.endswith(SHADOW_IMAGE_LINES)
    if "postComments" not in routes.replace(",", " ").split():
        assert "environment" not in override and "POLIS_API_POST_COMMENTS" not in override
    else:
        assert "POLIS_API_POST_COMMENTS" not in _service_block(override, "polis-api-shadow")
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])


@pytest.mark.parametrize("routes", ["postComments,commentsShadow", "commentsShadow postComments",
                                    "pca2,votesShadow, postComments ,commentsShadow"])
def test_the_comment_shadow_and_a_live_comment_route_are_refused_together(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode != 0
    assert "commentsShadow and postComments" in proc.stderr
    # Refused before any image, migration or service replacement.
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


def test_the_vote_refusal_still_applies_beside_the_comment_shadow(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="commentsShadow,postVotes,votesShadow")
    assert proc.returncode != 0
    assert "votesShadow and postVotes" in proc.stderr
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]


@pytest.mark.parametrize("routes,composed", [
    ("pca2,commentsShadow", ""), ("pca2,commentsShadow", "0"), ("pca2,commentsShadow", "1"),
    ("pca2,votesShadow,commentsShadow", ""), ("pca2,votesShadow,commentsShadow", "Observe"),
    ("pca2,votesShadow", "observe"), ("pca2,votesShadow", "1"), ("pca2,votesShadow", "0"),
    ("votesShadow", "value"),
])
def test_a_composed_switch_that_does_not_follow_the_route_list_is_refused_before_replacement(tmp_path, routes, composed):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_comments_switch=composed)
    assert proc.returncode != 0
    assert "comment observer switch does not follow RUST_API_ROUTES" in proc.stderr
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("routes,composed", [("pca2,commentsShadow", "observe"), ("pca2,votesShadow", ""),
                                             ("pca2,votesShadow,commentsShadow", "observe")])
def test_a_composed_switch_that_follows_the_route_list_is_accepted(tmp_path, routes, composed):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_comments_switch=composed)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert SHADOW_UP in _compose(log)


@pytest.mark.parametrize("routes", ["commentsShadow", "pca2,votesShadow,commentsShadow"])
def test_a_comment_shadow_start_failure_fails_the_deploy(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_start_failure=True)
    assert proc.returncode != 0
    assert "polis-api-shadow start failed" in proc.stderr
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("transport", ["docker-internal", "loopback", "local"])
def test_the_comment_shadow_refuses_unverified_transport_before_down(tmp_path, transport):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="commentsShadow", transport=transport)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("service_type,worker_class", [("delphi", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_other_roles_never_read_or_write_the_comment_switch(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        rust_api_routes="pca2,votesShadow,commentsShadow")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert SHADOW_COMMENTS_SWITCH not in _calls(log, "jq")
    assert "polis-api-shadow" not in _override(tmp_path)


def test_the_shadow_service_carries_the_comment_observers_settings_with_its_switch_off():
    # The switch is a literal empty value, so neither this file nor the env
    # document can turn the comment observer on; what the observer requires is
    # always present, so the hook's override line is the only thing that changes.
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api-shadow:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    assert "- POLIS_API_POST_COMMENTS=" in lines
    assert not [line for line in lines if line.startswith("- POLIS_API_POST_COMMENTS=") and line != "- POLIS_API_POST_COMMENTS="]
    assert "- POLIS_API_POST_COMMENTS_DATABASE_URL=${DATABASE_URL:-}" in lines
    assert "- SHOULD_USE_TRANSLATION_API=false" in lines
    (rate,) = [line for line in lines if line.startswith("- POLIS_API_SHADOW_COMMENTS_MAX_PER_SECOND=")]
    assert 1 <= int(rate.split("=", 1)[1]) <= 6
    # The vote observer's settings are untouched.
    assert "- POLIS_API_POST_VOTES=observe" in lines
    assert "- POLIS_API_SHADOW_MAX_PER_SECOND=8" in lines
    # The main read service, shadow service and read shadow all blank the
    # comment writer switch; only polis-api-writers reads it from .env.
    main = compose.split("\n  polis-api:\n", 1)[1].split("\n\n", 1)[0]
    assert [line.strip() for line in main.splitlines() if "POLIS_API_POST_COMMENTS=" in line] == ["- POLIS_API_POST_COMMENTS="]
    writers = compose.split("\n  polis-api-writers:\n", 1)[1].split("\n\n", 1)[0]
    assert [line.strip() for line in writers.splitlines() if "POLIS_API_POST_COMMENTS=" in line] == [
        "- POLIS_API_POST_COMMENTS=${POLIS_API_POST_COMMENTS:-}"
    ]
    reads = compose.split("\n  polis-api-shadow-reads:\n", 1)[1].split("\n\n", 1)[0]
    assert [line.strip() for line in reads.splitlines() if "POLIS_API_POST_COMMENTS=" in line] == ["- POLIS_API_POST_COMMENTS="]
    assert compose.count("POLIS_API_POST_COMMENTS=") == 4


# The read-back also covers what makes the service the shadow service at all:
# the settings docker-compose.yml gives it and the hook's override never
# names. A composition that lost them (the service's environment list
# replaced by the override's one entry, say) would pass the switch's check
# and start the main role. The hook reads them from the same composed
# configuration, before anything is replaced, and jq prints only the names of
# the settings that are wrong.
SHADOW_SETTINGS = {"POLIS_API_ROLE": "shadow", "POLIS_API_SHADOW_LISTEN": "0.0.0.0:5101",
                   "POLIS_API_POST_VOTES": "observe", "JWT_PRIVATE_KEY": "", "JWT_PRIVATE_KEY_PATH": "",
                   # The read lanes never run beside the vote and comment observers.
                   "POLIS_API_VOTES_READS": "", "POLIS_API_COMMENT_READS": "", "POLIS_API_NEXT_COMMENT_READS": ""}
SHADOW_ROUTES = ["votesShadow", "pca2,votesShadow", "pca2,commentsShadow", "pca2,votesShadow,commentsShadow"]


def _settings_program():
    """The jq program the hook runs on the composed configuration."""
    (line,) = [line for line in HOOK_PATH.read_text().splitlines() if line.lstrip().startswith("SHADOW_SETTINGS_WRONG=$(")]
    assert line.count("'") == 2, "the read-back's jq program is not one single-quoted argument"
    command, program, closing = line.split("'")
    assert command.strip() == ("SHADOW_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml "
                               "-f docker-compose.images.yml --profile rust-api config --format json | jq -r")
    assert closing == ")"
    return program


def _settings_call():
    return "-r " + _settings_program()


@pytest.mark.parametrize("routes", SHADOW_ROUTES)
@pytest.mark.parametrize("wrong", [*SHADOW_SETTINGS, " ".join(SHADOW_SETTINGS),
                                   "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_POST_VOTES"])
def test_a_composed_shadow_service_without_its_own_settings_is_refused_before_replacement(tmp_path, routes, wrong):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_settings_wrong=wrong)
    assert proc.returncode != 0
    assert f"composed settings are not the shadow service's ({wrong}); refusing service replacement" in proc.stderr
    # Nothing was torn down or started, and the box's record of what it runs
    # is untouched.
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()
    # The comment switch's own check had passed: this is the case it cannot see.
    assert "comment observer switch does not follow" not in proc.stderr


@pytest.mark.parametrize("routes", SHADOW_ROUTES)
def test_the_shadow_services_own_settings_are_read_back_before_anything_is_replaced(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "jq").count(_settings_call()) == 1
    # From the composed configuration, override included (one such call for
    # the switch, one for these, one for the routing comparison's settings on
    # the other services, and one for the vote writer's plan), after the
    # switch's check and before the teardown.
    assert _calls(log, "docker-compose").count(SHADOW_CONFIG) == 4
    read = log.index(f"jq {_settings_call()}")
    assert read < log.index(f"docker-compose {COMPOSE_FILES}--profile rust-api down")
    assert log.index(f"jq {SHADOW_COMMENTS_SWITCH}") < read
    assert SHADOW_UP in _compose(log)


@pytest.mark.parametrize("routes", ["pca2,votesShadow", "pca2,votesShadow,commentsShadow"])
def test_a_wrong_comment_switch_is_still_refused_first(tmp_path, routes):
    # Both wrong: the switch's verdict is the one given, as before.
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_comments_switch="1",
                        shadow_settings_wrong="POLIS_API_ROLE")
    assert proc.returncode != 0
    assert "comment observer switch does not follow RUST_API_ROUTES" in proc.stderr
    assert "composed settings are not the shadow service's" not in proc.stderr
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "pca2,version", "comments", "votesRead", "postComments",
                                    "commentsShadows", "votesshadow"])
def test_no_shadow_selected_reads_back_no_shadow_setting(tmp_path, routes):
    # Even a composition that would be refused is not read when no shadow
    # starts: the deploy is what it was.
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, shadow_settings_wrong="POLIS_API_ROLE",
                        fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _settings_call() not in _calls(log, "jq")
    assert SHADOW_UP not in _compose(log)


@pytest.mark.parametrize("service_type,worker_class", [("delphi", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_other_roles_never_read_back_the_shadow_services_settings(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        rust_api_routes="pca2,votesShadow,commentsShadow", shadow_settings_wrong="POLIS_API_ROLE")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _settings_call() not in _calls(log, "jq")


def test_the_read_back_names_settings_and_never_prints_a_value():
    # The program is exactly one comparison for each setting, each printing
    # the setting's name when it is not the value docker-compose.yml gives the
    # service: no part of it prints what a setting holds.
    comparisons = ", ".join(f'(if ($e.{name} // "") == "{value}" then empty else "{name}" end)'
                            for name, value in SHADOW_SETTINGS.items())
    assert _settings_program() == f'.services["polis-api-shadow"].environment as $e | [{comparisons}] | join(" ")'
    # And those values are the literals of the service in docker-compose.yml.
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api-shadow:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    for name, value in SHADOW_SETTINGS.items():
        assert [line for line in lines if line.startswith(f"- {name}=")] == [f"- {name}={value}"], name


# The program itself, run by the real jq on the shapes Compose prints for a
# service's environment (an object of names to strings; a setting given as
# `NAME=` is "", one Compose leaves unresolved is null, one it does not print
# is absent). The tests above give jq's answer; this one is jq's. A machine
# without jq skips it (the stack test runs the same program on what the real
# Compose composes).
_RIGHT = dict(SHADOW_SETTINGS, POLIS_API_POST_COMMENTS="", POLIS_API_DB_TRANSPORT="tls",
              DATABASE_URL="postgres://u:not-printed@db/polis", JWT_PUBLIC_KEY="-----BEGIN PUBLIC KEY-----")
_KEY = "-----BEGIN PRIVATE KEY-----not-printed"


def _without(*names):
    return {name: value for name, value in _RIGHT.items() if name not in names}


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq program with the real jq")
@pytest.mark.parametrize("environment,named", [
    (_RIGHT, ""),
    (dict(_RIGHT, JWT_PRIVATE_KEY=None, JWT_PRIVATE_KEY_PATH=None), ""),
    (_without("JWT_PRIVATE_KEY", "JWT_PRIVATE_KEY_PATH"), ""),
    (dict(_RIGHT, POLIS_API_POST_COMMENTS="observe"), ""),
    (dict(_RIGHT, POLIS_API_ROLE="main"), "POLIS_API_ROLE"),
    (dict(_RIGHT, POLIS_API_ROLE=""), "POLIS_API_ROLE"),
    (dict(_RIGHT, POLIS_API_ROLE=None), "POLIS_API_ROLE"),
    (_without("POLIS_API_ROLE"), "POLIS_API_ROLE"),
    (dict(_RIGHT, POLIS_API_SHADOW_LISTEN="0.0.0.0:5100"), "POLIS_API_SHADOW_LISTEN"),
    (_without("POLIS_API_SHADOW_LISTEN"), "POLIS_API_SHADOW_LISTEN"),
    (dict(_RIGHT, POLIS_API_POST_VOTES="1"), "POLIS_API_POST_VOTES"),
    (dict(_RIGHT, POLIS_API_POST_VOTES=""), "POLIS_API_POST_VOTES"),
    (_without("POLIS_API_POST_VOTES"), "POLIS_API_POST_VOTES"),
    (dict(_RIGHT, JWT_PRIVATE_KEY=_KEY), "JWT_PRIVATE_KEY"),
    (dict(_RIGHT, JWT_PRIVATE_KEY_PATH="/run/secrets/not-printed"), "JWT_PRIVATE_KEY_PATH"),
    (dict(_RIGHT, JWT_PRIVATE_KEY=_KEY, JWT_PRIVATE_KEY_PATH="/run/secrets/not-printed"),
     "JWT_PRIVATE_KEY JWT_PRIVATE_KEY_PATH"),
    # A read lane switched on in this service, beside the vote and comment
    # observers whose CPU it would share, is named; one Compose leaves
    # unresolved or does not print is off.
    (dict(_RIGHT, POLIS_API_VOTES_READS="observe"), "POLIS_API_VOTES_READS"),
    (dict(_RIGHT, POLIS_API_COMMENT_READS="observe"), "POLIS_API_COMMENT_READS"),
    (dict(_RIGHT, POLIS_API_NEXT_COMMENT_READS="observe"), "POLIS_API_NEXT_COMMENT_READS"),
    (dict(_RIGHT, POLIS_API_NEXT_COMMENT_READS="1"), "POLIS_API_NEXT_COMMENT_READS"),
    (dict(_RIGHT, POLIS_API_VOTES_READS="observe", POLIS_API_COMMENT_READS="observe",
          POLIS_API_NEXT_COMMENT_READS="observe"),
     "POLIS_API_VOTES_READS POLIS_API_COMMENT_READS POLIS_API_NEXT_COMMENT_READS"),
    (dict(_RIGHT, POLIS_API_VOTES_READS=None, POLIS_API_COMMENT_READS=None, POLIS_API_NEXT_COMMENT_READS=None), ""),
    (_without("POLIS_API_VOTES_READS", "POLIS_API_COMMENT_READS", "POLIS_API_NEXT_COMMENT_READS"), ""),
    # The service's list replaced by the override's one entry, with the env
    # document's signing key then reaching the service.
    ({"POLIS_API_POST_COMMENTS": "observe", "JWT_PRIVATE_KEY": _KEY},
     "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_POST_VOTES JWT_PRIVATE_KEY"),
    ({}, "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_POST_VOTES"),
    (None, "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_POST_VOTES"),
])
def test_the_real_jq_names_exactly_the_wrong_settings_and_prints_no_value(environment, named):
    composed = {"services": {"polis-api": {"environment": {"POLIS_API_ROLE": "main"}},
                             "polis-api-shadow": {"environment": environment}}}
    if environment is None:
        del composed["services"]["polis-api-shadow"]
    proc = subprocess.run(["jq", "-r", _settings_program()], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr


# The routing comparison's settings, and those of the stored comment scores it
# draws from, reach the vote shadow alone.
ROUTING_SETTINGS = {
    "POLIS_API_ROUTING_COMPARE_CONVERSATIONS": "${POLIS_API_ROUTING_COMPARE_CONVERSATIONS:-}",
    "POLIS_API_ROUTING_COMPARE_RULE": "${POLIS_API_ROUTING_COMPARE_RULE:-}",
    "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL": "${POLIS_API_ROUTING_WEIGHTS_DATABASE_URL:-}",
    "POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE": "${POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE:-}",
    "POLIS_API_ROUTING_WEIGHTS_ENV": "${POLIS_ROUTING_QUEUE_ENV:-}",
    "POLIS_API_ROUTING_PLAN_CACHE_BYTES": "${POLIS_API_ROUTING_PLAN_CACHE_BYTES:-67108864}",
}


def test_compose_gives_the_routing_settings_to_the_vote_shadow_alone():
    compose = _find(Path("docker-compose.yml")).read_text()
    for service, values in [("polis-api", dict.fromkeys(ROUTING_SETTINGS, "")),
                            ("polis-api-shadow", ROUTING_SETTINGS),
                            ("polis-api-shadow-reads", dict.fromkeys(ROUTING_SETTINGS, ""))]:
        block = compose.split(f"\n  {service}:\n", 1)[1].split("\n\n", 1)[0]
        lines = [line.strip() for line in block.splitlines() if "- POLIS_API_ROUTING_" in line]
        assert lines == [f"- {name}={value}" for name, value in values.items()], service
    assert sum("- POLIS_API_ROUTING_" in line for line in compose.splitlines()) == 3 * len(ROUTING_SETTINGS)


@pytest.mark.parametrize("routes", ["pca2", "pca2,votesShadow"])
def test_a_routing_setting_on_another_polis_api_service_is_refused_before_replacement(tmp_path, routes):
    wrong = "polis-api.POLIS_API_ROUTING_WEIGHTS_DATABASE_URL"
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, routing_settings_elsewhere=wrong)
    assert proc.returncode != 0
    assert f"settings are not polis-api-shadow's alone ({wrong}); refusing service replacement" in proc.stderr
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("service_type,routes", [("server", ""), ("delphi", "pca2,votesShadow")])
def test_a_deploy_that_starts_no_polis_api_reads_back_no_routing_setting(tmp_path, service_type, routes):
    proc, log = _deploy(tmp_path, service_type, rust_api_routes=routes, routing_settings_elsewhere="polis-api.X")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not [c for c in _calls(log, "jq") if "POLIS_API_ROUTING_" in c]


_SCORES_LOGIN = "postgres://reader:not-printed@db/polis"


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq program with the real jq")
@pytest.mark.parametrize("changes,named", [
    ({}, ""),
    # All of them on the vote shadow, where they belong.
    ({"polis-api-shadow": dict.fromkeys(ROUTING_SETTINGS, _SCORES_LOGIN)}, ""),
    ({"polis-api": dict.fromkeys(ROUTING_SETTINGS, "")}, ""),
    ({"polis-api": dict.fromkeys(ROUTING_SETTINGS)}, ""),
    ({"polis-api": None, "polis-api-shadow-reads": None}, ""),
    # Another service's environment is not this check's.
    ({"server": {"POLIS_API_ROUTING_WEIGHTS_DATABASE_URL": _SCORES_LOGIN}}, ""),
    *[({service: {name: _SCORES_LOGIN}}, f"{service}.{name}")
      for service in ("polis-api", "polis-api-shadow-reads", "polis-api-later") for name in ROUTING_SETTINGS],
    ({"polis-api": dict.fromkeys(ROUTING_SETTINGS, _SCORES_LOGIN)},
     " ".join(f"polis-api.{name}" for name in ROUTING_SETTINGS)),
])
def test_the_real_jq_names_exactly_the_routing_settings_on_another_service(changes, named):
    services = {"polis-api": {}, "polis-api-shadow": {}, "polis-api-shadow-reads": {}, "server": {}, **changes}
    composed = {"services": {name: {"environment": environment} for name, environment in services.items()}}
    proc = subprocess.run(["jq", "-r", _program("ROUTING_SETTINGS_ELSEWHERE")], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr


# The read shadow (RUST_API_ROUTES names votesReadShadow, commentsReadShadow
# or nextCommentShadow): nginx copies each GET of that read Node answers to
# polis-api-shadow-reads, a service of its own on the polis-api image the
# hook already pulls, which starts when any read shadow is selected and only
# then. Each lane's switch is derived here from the route list and written
# into the Compose override: observe exactly for the named selectors. With no
# read shadow named the override says nothing of the service.
READS_UP = "up -d --no-deps --no-build --force-recreate polis-api-shadow-reads"
READS_TRANSPORT = '-r .services["polis-api-shadow-reads"].environment.POLIS_API_DB_TRANSPORT // "tls"'
READ_SWITCHES = {"votesReadShadow": "POLIS_API_VOTES_READS", "commentsReadShadow": "POLIS_API_COMMENT_READS",
                 "nextCommentShadow": "POLIS_API_NEXT_COMMENT_READS"}
READS_SETTINGS = {"POLIS_API_ROLE": "shadow", "POLIS_API_SHADOW_LISTEN": "0.0.0.0:5102", "POLIS_API_POST_VOTES": "",
                  "POLIS_API_POST_VOTES_IDENTITY": "", "POLIS_API_POST_COMMENTS": "",
                  "POLIS_API_PARTICIPANT_READS": "observe", "JWT_PRIVATE_KEY": "", "JWT_PRIVATE_KEY_PATH": "",
                  "POLIS_API_READ_JWKS_FILE": ""}


def _named_reads(routes):
    words = routes.replace(",", " ").split()
    return [name for name in READ_SWITCHES if name in words]


def _program(name):
    """The jq program of the hook's line `NAME=$(... | jq -r ... '<program>')`."""
    (line,) = [line for line in HOOK_PATH.read_text().splitlines() if line.lstrip().startswith(f"{name}=$(")]
    assert line.count("'") == 2, f"{name}: the jq program is not one single-quoted argument"
    command, program, closing = line.split("'")
    assert command.lstrip().startswith(f"{name}=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml "
                                       "-f docker-compose.images.yml --profile rust-api config --format json | jq -r")
    assert closing == ")"
    return program


def _reads_calls(log):
    return [c for c in _calls(log, "jq") if "polis-api-shadow-reads" in c]


@pytest.mark.parametrize("routes", [
    "votesReadShadow", "commentsReadShadow", "nextCommentShadow", "pca2,votesReadShadow",
    " pca2 , nextCommentShadow ", "votesReadShadow,votesReadShadow", "votesReadShadow commentsReadShadow nextCommentShadow",
    "nextCommentShadow,commentsReadShadow,votesReadShadow,pca2", "postVotes,votesReadShadow",
    "votesShadow,votesReadShadow", "pca2,votesShadow,commentsShadow,votesReadShadow,commentsReadShadow,nextCommentShadow",
    "comments,votesReadShadow", "votesRead,nextCommentShadow", "nextComment,commentsReadShadow"])
def test_the_read_shadow_starts_last_when_selected(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _compose(log)
    words = routes.replace(",", " ").split()
    write = "votesShadow" in words or "commentsShadow" in words
    writers = "postVotes" in words or "postComments" in words
    assert [c for c in calls if c.startswith("up")] == UNCHANGED["server"] + [POLIS_API_UP] + (
        [WRITERS_UP] if writers else []) + ([SHADOW_UP] if write else []) + [READS_UP]
    assert calls.count(READS_UP) == 1
    # The shared teardown removes the previous read shadow container too.
    assert calls.index("--profile rust-api down") < calls.index(UNCHANGED["server"][0])
    # It runs the polis-api digest; nothing else is pulled for it.
    pulls = [c for c in _calls(log, "docker") if c.startswith("pull ")]
    assert pulls == [f"pull {IMAGES[name]}" for name in ["migrate", *ROLE_IMAGES["server"]]]
    # The override names the image and switches on exactly the named lanes.
    override = _override(tmp_path)
    lines = "".join(f"      - {READ_SWITCHES[name]}=observe\n" for name in _named_reads(routes))
    assert override.endswith(f"  polis-api-shadow-reads:\n    image: {IMAGES['polis-api']}\n    environment:\n" + lines)
    for name, switch in READ_SWITCHES.items():
        assert override.count(switch) == (1 if name in words else 0), (name, override)
    # The write shadows' part of the override is what it was.
    head = override.split("  polis-api-shadow-reads:\n", 1)[0]
    assert head.endswith(SHADOW_IMAGE_LINES + (SHADOW_OBSERVE_LINES if "commentsShadow" in words else ""))
    # Its transport is checked before anything is pulled, and its two
    # read-backs run before the teardown.
    assert log.index(f"jq {READS_TRANSPORT}") < log.index(f"docker pull {IMAGES['migrate']}")
    down = log.index(f"docker-compose {COMPOSE_FILES}--profile rust-api down")
    for name in ("READS_SHADOW_SWITCHES_WRONG", "READS_SHADOW_SETTINGS_WRONG"):
        call = [c for c in _reads_calls(log) if _program(name) in c]
        assert len(call) == 1, name
        assert log.index(f"jq {call[0]}") < down


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "votesShadow", "pca2,votesShadow,commentsShadow",
                                    "votesRead,comments,nextComment", "votesreadshadow", "VotesReadShadow",
                                    "readShadow", "nextCommentShadows", "xnextCommentShadow", "commentReadShadow",
                                    "votesRead", "postVotes"])
def test_no_read_shadow_selected_starts_no_read_shadow_and_writes_nothing_of_it(tmp_path, routes):
    # Even a composition that would be refused is not read: the deploy is
    # what it was before the read shadow existed.
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, reads_switches_wrong="POLIS_API_VOTES_READS",
                        reads_settings_wrong="POLIS_API_ROLE", fakes=_writer_on(routes))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert READS_UP not in _compose(log)
    assert _reads_calls(log) == []
    override = _override(tmp_path)
    assert "polis-api-shadow-reads" not in override and "_READS=" not in override
    words = routes.replace(",", " ").split()
    writer = (WRITERS_IMAGE_LINES + "    environment:\n" + WRITER_LINES) if "postVotes" in words else ""
    expected = "services:\n"
    for name in ROLE_IMAGES["server"]:
        expected += f"  {name}:\n    image: {IMAGES[name]}\n"
        if name == "nginx-proxy" and "postVotes" in words:
            expected += VOTE_PROXY_LINES
    expected += writer + SHADOW_IMAGE_LINES + (SHADOW_OBSERVE_LINES if "commentsShadow" in words else "")
    assert override == expected


@pytest.mark.parametrize("routes,message", [
    ("votesRead,votesReadShadow", "votesReadShadow and votesRead"),
    ("votesReadShadow votesRead", "votesReadShadow and votesRead"),
    ("pca2,comments,commentsReadShadow", "commentsReadShadow and comments"),
    ("nextCommentShadow , nextComment", "nextCommentShadow and nextComment"),
    ("votesShadow,commentsShadow,nextComment,nextCommentShadow", "nextCommentShadow and nextComment"),
])
def test_a_read_shadow_and_its_read_route_are_refused_together(tmp_path, routes, message):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes)
    assert proc.returncode != 0
    assert f"{message} cannot be selected together" in proc.stderr
    # Refused before any image, migration or service replacement.
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


def test_the_write_refusals_still_apply_beside_the_read_shadows(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="votesReadShadow,postVotes,votesShadow")
    assert proc.returncode != 0
    assert "votesShadow and postVotes" in proc.stderr
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]


@pytest.mark.parametrize("routes", ["nextCommentShadow", "pca2,votesShadow,commentsShadow,votesReadShadow"])
def test_a_read_shadow_start_failure_fails_the_deploy(tmp_path, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, reads_start_failure=True)
    assert proc.returncode != 0
    assert "polis-api-shadow-reads start failed" in proc.stderr
    assert _compose(log)[-1] == READS_UP
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("transport", ["docker-internal", "loopback", "local"])
def test_the_read_shadow_refuses_unverified_transport_before_down(tmp_path, transport):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="commentsReadShadow", transport=transport)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]


@pytest.mark.parametrize("routes", ["votesReadShadow", "pca2,votesShadow,commentsShadow,nextCommentShadow"])
@pytest.mark.parametrize("wrong", ["POLIS_API_VOTES_READS", "POLIS_API_COMMENT_READS POLIS_API_NEXT_COMMENT_READS"])
def test_composed_read_lane_switches_that_do_not_follow_the_route_list_are_refused(tmp_path, routes, wrong):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, reads_switches_wrong=wrong)
    assert proc.returncode != 0
    assert f"read lane switches do not follow RUST_API_ROUTES ({wrong}); refusing service replacement" in proc.stderr
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("routes", ["nextCommentShadow", "pca2,votesShadow,votesReadShadow,commentsReadShadow"])
@pytest.mark.parametrize("wrong", [*READS_SETTINGS, " ".join(READS_SETTINGS)])
def test_a_composed_read_shadow_without_its_own_settings_is_refused_before_replacement(tmp_path, routes, wrong):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, reads_settings_wrong=wrong)
    assert proc.returncode != 0
    assert f"composed settings are not the read shadow service's ({wrong}); refusing service replacement" in proc.stderr
    assert not [c for c in _compose(log) if c.endswith("down") or c.startswith("up")]
    assert not (tmp_path / "root/opt/polis/deployed-images.txt").exists()


@pytest.mark.parametrize("service_type,worker_class", [("delphi", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_other_roles_never_start_or_read_back_the_read_shadow(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        rust_api_routes="votesReadShadow,commentsReadShadow,nextCommentShadow",
                        reads_settings_wrong="POLIS_API_ROLE")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _reads_calls(log) == [] and READS_UP not in _compose(log)
    assert "polis-api-shadow-reads" not in _override(tmp_path)


def test_the_api_service_reads_the_comment_list_from_the_box_database_with_its_switch_off():
    # GET /api/v3/comments needs POLIS_API_COMMENTS_DATABASE_URL whenever its
    # switch is on, and startup refuses the switch without it. The main API
    # service takes it from the box's own DATABASE_URL (never the env
    # document), and its switch stays the env file's alone: off by default.
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    assert [line for line in lines if line.startswith("- POLIS_API_COMMENTS_DATABASE_URL=")] == [
        "- POLIS_API_COMMENTS_DATABASE_URL=${POLIS_API_COMMENTS_DATABASE_URL:-${DATABASE_URL:-}}"]
    assert not [line for line in lines if line.startswith("- POLIS_API_COMMENT_READS=")]


def test_the_read_shadow_service_carries_its_own_settings_with_every_lane_off():
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api-shadow-reads:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    for line in ["profiles: [rust-api]", "image: polis/polis-api:local",
                 "- POLIS_API_ROLE=shadow", "- POLIS_API_SHADOW_LISTEN=0.0.0.0:5102",
                 "- POLIS_API_POST_VOTES=", "- POLIS_API_POST_VOTES_IDENTITY=", "- POLIS_API_POST_COMMENTS=",
                 "- POLIS_API_VOTES_READS=", "- POLIS_API_COMMENT_READS=", "- POLIS_API_NEXT_COMMENT_READS=",
                 "- POLIS_API_VOTES_READ_DATABASE_URL=${DATABASE_URL:-}",
                 "- POLIS_API_COMMENTS_DATABASE_URL=${DATABASE_URL:-}",
                 "- POLIS_API_NEXT_COMMENT_DATABASE_URL=${DATABASE_URL:-}",
                 "- POLIS_API_PARTICIPANT_READS=observe", "- TOPICAL_COMMENT_RATIO=0",
                 "- JWT_PRIVATE_KEY=", "- JWT_PRIVATE_KEY_PATH=",
                 "- POLIS_API_DB_TRANSPORT=${POLIS_API_DB_TRANSPORT:-tls}",
                 "- POLIS_API_DB_CA_FILE=${POLIS_API_DB_CA_FILE:-/etc/polis/rds-global-bundle.pem}",
                 "- POLIS_API_DB_HOST_ALLOWLIST=${POLIS_API_DB_HOST_ALLOWLIST:-}",
                 "cpus: 0.25", "mem_limit: 384m", "read_only: true", "cap_drop: [ALL]"]:
        assert line in lines, line
    # Each lane's switch is empty, once: nothing in this file or the env
    # document turns a lane on; the hook's override does, per selector.
    for switch in READ_SWITCHES.values():
        assert [line for line in lines if line.startswith(f"- {switch}=")] == [f"- {switch}="], switch
    # Each lane's cap is above nginx's 4 copies a second, within the 10 the
    # validation allows.
    for setting in ("POLIS_API_SHADOW_VOTES_READ_MAX_PER_SECOND", "POLIS_API_SHADOW_COMMENTS_READ_MAX_PER_SECOND",
                    "POLIS_API_SHADOW_NEXT_COMMENT_MAX_PER_SECOND"):
        (rate,) = [line for line in lines if line.startswith(f"- {setting}=")]
        assert 4 <= int(rate.split("=", 1)[1]) <= 10, rate
    (rate,) = [line for line in lines if line.startswith("- POLIS_API_SHADOW_MAX_PER_SECOND=")]
    assert 1 <= int(rate.split("=", 1)[1]) <= 25
    assert not [line for line in lines if line.startswith("ports:")], "the read shadow publishes no port"
    # And the write shadows' service never builds a read lane: its three
    # switches are empty literals.
    shadow = compose.split("\n  polis-api-shadow:\n", 1)[1].split("\n\n", 1)[0]
    shadow_lines = [line.strip() for line in shadow.splitlines()]
    for switch in READ_SWITCHES.values():
        assert [line for line in shadow_lines if line.startswith(f"- {switch}=")] == [f"- {switch}="], switch


def test_the_read_shadow_read_backs_name_settings_and_never_print_a_value():
    comparisons = ", ".join(f'(if ($e.{name} // "") == "{value}" then empty else "{name}" end)'
                            for name, value in READS_SETTINGS.items())
    assert _program("READS_SHADOW_SETTINGS_WRONG") == (
        f'.services["polis-api-shadow-reads"].environment as $e | [{comparisons}] | join(" ")')
    compose = _find(Path("docker-compose.yml")).read_text()
    block = compose.split("\n  polis-api-shadow-reads:\n", 1)[1].split("\n\n", 1)[0]
    lines = [line.strip() for line in block.splitlines()]
    for name, value in READS_SETTINGS.items():
        assert [line for line in lines if line.startswith(f"- {name}=")] == [f"- {name}={value}"], name
    (line,) = [line for line in HOOK_PATH.read_text().splitlines()
               if line.lstrip().startswith("READS_SHADOW_SWITCHES_WRONG=$(")]
    assert ('--arg votes "$VOTES_READ_SHADOW_SELECTED" --arg comments "$COMMENTS_READ_SHADOW_SELECTED" '
            '--arg next "$NEXT_COMMENT_SHADOW_SELECTED"') in line


_READS_RIGHT = dict(READS_SETTINGS, POLIS_API_VOTES_READS="", POLIS_API_COMMENT_READS="",
                    POLIS_API_NEXT_COMMENT_READS="", DATABASE_URL="postgres://u:not-printed@db/polis")


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("environment,named", [
    (_READS_RIGHT, ""),
    (dict(_READS_RIGHT, POLIS_API_POST_VOTES=None, POLIS_API_POST_COMMENTS=None), ""),
    ({k: v for k, v in _READS_RIGHT.items() if k not in ("POLIS_API_POST_VOTES", "JWT_PRIVATE_KEY")}, ""),
    (dict(_READS_RIGHT, POLIS_API_POST_VOTES="observe"), "POLIS_API_POST_VOTES"),
    (dict(_READS_RIGHT, POLIS_API_POST_VOTES="1"), "POLIS_API_POST_VOTES"),
    (dict(_READS_RIGHT, POLIS_API_POST_VOTES_IDENTITY="observe"), "POLIS_API_POST_VOTES_IDENTITY"),
    (dict(_READS_RIGHT, POLIS_API_POST_COMMENTS="observe"), "POLIS_API_POST_COMMENTS"),
    (dict(_READS_RIGHT, POLIS_API_PARTICIPANT_READS="1"), "POLIS_API_PARTICIPANT_READS"),
    (dict(_READS_RIGHT, POLIS_API_SHADOW_LISTEN="0.0.0.0:5101"), "POLIS_API_SHADOW_LISTEN"),
    (dict(_READS_RIGHT, POLIS_API_ROLE="main"), "POLIS_API_ROLE"),
    (dict(_READS_RIGHT, JWT_PRIVATE_KEY="-----BEGIN PRIVATE KEY-----not-printed"), "JWT_PRIVATE_KEY"),
    ({"POLIS_API_VOTES_READS": "observe"},
     "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_PARTICIPANT_READS"),
    (None, "POLIS_API_ROLE POLIS_API_SHADOW_LISTEN POLIS_API_PARTICIPANT_READS"),
])
def test_the_real_jq_names_exactly_the_read_shadows_wrong_settings(environment, named):
    composed = {"services": {"polis-api-shadow": {"environment": {"POLIS_API_ROLE": "shadow"}},
                             "polis-api-shadow-reads": {"environment": environment}}}
    if environment is None:
        del composed["services"]["polis-api-shadow-reads"]
    proc = subprocess.run(["jq", "-r", _program("READS_SHADOW_SETTINGS_WRONG")], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("selected,composed,named", [
    ("100", {"POLIS_API_VOTES_READS": "observe"}, ""),
    ("100", {"POLIS_API_VOTES_READS": "observe", "POLIS_API_COMMENT_READS": "", "POLIS_API_NEXT_COMMENT_READS": None}, ""),
    ("111", {"POLIS_API_VOTES_READS": "observe", "POLIS_API_COMMENT_READS": "observe",
             "POLIS_API_NEXT_COMMENT_READS": "observe"}, ""),
    ("001", {"POLIS_API_NEXT_COMMENT_READS": "observe"}, ""),
    ("100", {}, "POLIS_API_VOTES_READS"),
    ("100", {"POLIS_API_VOTES_READS": "1"}, "POLIS_API_VOTES_READS"),
    ("100", {"POLIS_API_VOTES_READS": "Observe"}, "POLIS_API_VOTES_READS"),
    ("100", {"POLIS_API_VOTES_READS": "observe", "POLIS_API_COMMENT_READS": "observe"}, "POLIS_API_COMMENT_READS"),
    ("010", {"POLIS_API_VOTES_READS": "observe", "POLIS_API_NEXT_COMMENT_READS": "observe"},
     "POLIS_API_VOTES_READS POLIS_API_COMMENT_READS POLIS_API_NEXT_COMMENT_READS"),
    ("111", None, "POLIS_API_VOTES_READS POLIS_API_COMMENT_READS POLIS_API_NEXT_COMMENT_READS"),
])
def test_the_real_jq_names_exactly_the_read_lane_switches_that_do_not_follow(selected, composed, named):
    document = {"services": {"polis-api-shadow-reads": {"environment": composed}}}
    if composed is None:
        del document["services"]["polis-api-shadow-reads"]
    votes, comments, nxt = selected
    proc = subprocess.run(["jq", "-r", "--arg", "votes", votes, "--arg", "comments", comments, "--arg", "next", nxt,
                           _program("READS_SHADOW_SWITCHES_WRONG")], input=json.dumps(document),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"


# --- The free-only Delphi shadow: started only by its switch, never fatal ----

DELPHI_SHADOW_UP = "up -d delphi-shadow delphi-shadow-scheduler --no-build --force-recreate"


@pytest.mark.parametrize("extra", [None, "DELPHI_SHADOW_ENABLED=0", "DELPHI_SHADOW_ENABLED=true",
                                   "DELPHI_SHADOW_ENABLED=1 ", "# DELPHI_SHADOW_ENABLED=1"])
def test_the_delphi_shadow_is_not_started_without_its_switch(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"]
    assert "delphi-shadow" not in (tmp_path / "root/opt/polis/polis/docker-compose.images.yml").read_text()


def test_the_delphi_shadow_starts_after_the_engine_when_switched_on(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    ups = [c for c in _compose(log) if c.startswith("up")]
    assert ups == UNCHANGED["delphi"] + [DELPHI_SHADOW_UP]
    images = (tmp_path / "root/opt/polis/polis/docker-compose.images.yml").read_text()
    for service in ("delphi-shadow", "delphi-shadow-scheduler"):
        assert f"  {service}:\n    image: {IMAGES['delphi']}\n" in images


@pytest.mark.parametrize("service_type", ["server", "math"])
def test_other_roles_never_start_the_delphi_shadow(tmp_path, service_type):
    proc, log = _deploy(tmp_path, service_type, env_extra="DELPHI_SHADOW_ENABLED=1")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert DELPHI_SHADOW_UP not in _compose(log)


# The optional graph executor (DELPHI_SHADOW_GRAPH_ENABLED=1 beside the
# shadow's switch) is checked by scripts/check-shadow-graph.py against the
# composed configuration, after the shadow's own read-back. Its refusal is
# about the executor alone: the full-pipeline shadow, already accepted, still
# starts. Here the check is a stand-in that reads the composed configuration
# and accepts or refuses it.
DELPHI_SHADOW_GRAPH_UP = "up -d delphi-shadow-graph --no-build --force-recreate"
DELPHI_SHADOW_GRAPH_CONFIG = COMPOSE_FILES + "--profile delphi-shadow --profile delphi-shadow-graph config --format json"
GRAPH_SWITCHES = "DELPHI_SHADOW_ENABLED=1\nDELPHI_SHADOW_GRAPH_ENABLED=1"


def _graph_check(tmp_path, accepts):
    # Run by this interpreter: the hook's PATH here holds the fakes and
    # /usr/bin:/bin, which need not hold a python3 (the test image's is in
    # /usr/local/bin).
    check = tmp_path / "graph-check.py"
    check.write_text("import sys\nsys.stdin.read()\n" + ("" if accepts else (
        "print('graph shadow settings: QUEUE_ENV/DELPHI_RESULT_ENV', file=sys.stderr)\nsys.exit(1)\n")))
    return [("python3 scripts/check-shadow-graph.py", f"{sys.executable} {check}", 1)]


def test_valid_graph_settings_start_the_graph_executor_before_the_shadow(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=GRAPH_SWITCHES, hook_rules=_graph_check(tmp_path, True))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "docker-compose").count(DELPHI_SHADOW_GRAPH_CONFIG) == 1
    ups = [c for c in _compose(log) if c.startswith("up")]
    assert ups == UNCHANGED["delphi"] + [DELPHI_SHADOW_GRAPH_UP, DELPHI_SHADOW_UP]
    # The scheduler keeps its conversation list: no file blanks it.
    assert not (tmp_path / "root/opt/polis/polis" / GRAPH_OFF).exists()
    assert not [c for c in _calls(log, "docker-compose") if GRAPH_OFF in c]


# Refused, the executor is not started and the scheduler does no graph work
# for the deploy: its start is given one more Compose file that composes its
# conversation list blank, so it admits no graph that nothing could claim.
# The hook reads the composed list back before starting it, and says so in
# one line naming the setting, never a value.
GRAPH_OFF = "docker-compose.shadow-graph-off.yml"
GRAPH_OFF_TEXT = "services:\n  delphi-shadow-scheduler:\n    environment:\n      - DELPHI_SHADOW_GRAPH_CONVERSATIONS=\n"
GRAPH_OFF_FILES = COMPOSE_FILES + f"-f {GRAPH_OFF} "
GRAPH_REFUSED_LINE = (
    "Error: the graph executor's composed settings are invalid (QUEUE_ENV/DELPHI_RESULT_ENV): not starting it, "
    "and the scheduler starts with DELPHI_SHADOW_GRAPH_CONVERSATIONS blank, so no conversation's graph is "
    "admitted until a deploy whose graph settings are valid (the full-pipeline shadow still starts)")


def test_invalid_graph_settings_refuse_the_graph_executor_only(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=GRAPH_SWITCHES + "\nDELPHI_SHADOW_GRAPH_CONVERSATIONS=zzgraphlist9",
                        compose_ps=SHADOW_LEFT_RUNNING, hook_rules=_graph_check(tmp_path, False))
    # The Delphi box's deploy is not failed, and the full-pipeline shadow
    # starts, its scheduler with no graph list.
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "not starting either shadow" not in proc.stderr
    # One loud line, naming the refused settings and the blanked list by key.
    graph_lines = [line for line in proc.stderr.splitlines() if "graph" in line]
    assert graph_lines == [GRAPH_REFUSED_LINE], proc.stderr
    off = tmp_path / "root/opt/polis/polis" / GRAPH_OFF
    assert off.read_text() == GRAPH_OFF_TEXT
    calls = _calls(log, "docker-compose")
    assert GRAPH_OFF_FILES + "--profile delphi-shadow config --format json" in calls
    assert '-r .services["delphi-shadow-scheduler"].environment.DELPHI_SHADOW_GRAPH_CONVERSATIONS // ""' in _calls(log, "jq")
    ups = [c for c in calls if " up " in f" {c} "]
    assert ups == [COMPOSE_FILES + u for u in UNCHANGED["delphi"]] + [GRAPH_OFF_FILES + DELPHI_SHADOW_UP]
    assert DELPHI_SHADOW_GRAPH_UP not in _compose(log)
    # Only the shadow's start carries the file: the engine's `up` and `down`
    # are as before.
    assert [c for c in calls if GRAPH_OFF in c] == [GRAPH_OFF_FILES + "--profile delphi-shadow config --format json",
                                                    GRAPH_OFF_FILES + DELPHI_SHADOW_UP]
    # The validator names settings only; nothing of the environment document
    # reaches the deploy's output.
    for text in ("PUBLIC_SERVICE_URL", "example.invalid", "zzgraphlist9"):
        assert text not in proc.stdout + proc.stderr


def test_a_graph_list_that_cannot_be_composed_blank_refuses_the_shadow(tmp_path):
    # Should Compose not let the file's empty value stand, the scheduler
    # would admit graphs nothing claims: the shadow is not started, as when
    # its own settings are refused, and the deploy goes on.
    proc, log = _deploy(tmp_path, "delphi", env_extra=GRAPH_SWITCHES, compose_ps=SHADOW_LEFT_RUNNING,
                        hook_rules=_graph_check(tmp_path, False), graph_list_composed="zzgraphlist9")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    graph_lines = [line for line in proc.stderr.splitlines() if "graph" in line]
    assert graph_lines == [
        "Error: the graph executor's composed settings are invalid (QUEUE_ENV/DELPHI_RESULT_ENV) and the "
        "scheduler's DELPHI_SHADOW_GRAPH_CONVERSATIONS is not composed blank; not starting the Delphi shadow"], proc.stderr
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"]
    assert not [c for c in _calls(log, "docker-compose") if c.endswith(DELPHI_SHADOW_UP)]
    assert "zzgraphlist9" not in proc.stdout + proc.stderr


@pytest.mark.parametrize("failure", ["__fail__", "__compose_fail__"])
def test_a_graph_list_whose_read_back_fails_refuses_the_shadow(tmp_path, failure):
    # Should the read-back itself fail (Compose cannot render the files with
    # the one that blanks the list, or jq cannot read what it rendered), the
    # list is not known to be blank: the shadow is not started, as when the
    # list is not composed blank, and the deploy goes on.
    proc, log = _deploy(tmp_path, "delphi", env_extra=GRAPH_SWITCHES, compose_ps=SHADOW_LEFT_RUNNING,
                        hook_rules=_graph_check(tmp_path, False), graph_list_composed=failure)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    graph_lines = [line for line in proc.stderr.splitlines() if "graph" in line]
    assert graph_lines == [
        "Error: the graph executor's composed settings are invalid (QUEUE_ENV/DELPHI_RESULT_ENV) and the "
        "scheduler's DELPHI_SHADOW_GRAPH_CONVERSATIONS is not composed blank; not starting the Delphi shadow"], proc.stderr
    calls = _calls(log, "docker-compose")
    assert GRAPH_OFF_FILES + "--profile delphi-shadow config --format json" in calls
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"]
    assert not [c for c in calls if c.endswith(DELPHI_SHADOW_UP)]


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq program with the real jq")
@pytest.mark.parametrize("environment,printed", [
    ({"DELPHI_SHADOW_GRAPH_CONVERSATIONS": ""}, ""),
    ({}, ""),
    ({"DELPHI_SHADOW_GRAPH_CONVERSATIONS": "c1 c2"}, "c1 c2"),
    (None, ""),
])
def test_the_real_jq_reads_the_schedulers_composed_graph_list(environment, printed):
    (line,) = [line for line in HOOK_PATH.read_text().splitlines()
               if line.lstrip().startswith("DELPHI_SHADOW_GRAPH_LIST=$(")]
    command, program, closing = line.split("'")
    assert command.lstrip() == ('DELPHI_SHADOW_GRAPH_LIST=$("${DELPHI_SHADOW_COMPOSE[@]}" --profile delphi-shadow '
                                'config --format json | jq -r ')
    assert closing.startswith(")")
    document = {"services": {"delphi-shadow-scheduler": {"environment": environment}}}
    if environment is None:
        del document["services"]["delphi-shadow-scheduler"]
    proc = subprocess.run(["jq", "-r", program], input=json.dumps(document), text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == printed + "\n"


# The Delphi box's `down` (with -f files named) leaves a profile-gated
# service's containers running, and the shadow's are: `ps -a --services`
# lists them after `down`. The Delphi role removes by name every service it
# does not name, the shadow's included, before the engine's `up`; switched
# on, the shadow's own start then starts them again. No other role touches
# them.
DELPHI_SHADOW_RM = "rm -s -f delphi-shadow delphi-shadow-scheduler"
SHADOW_LEFT_RUNNING = "math-python delphi-shadow delphi-shadow-scheduler"


@pytest.mark.parametrize("extra", [None, "DELPHI_SHADOW_ENABLED=0", "# DELPHI_SHADOW_ENABLED=1"])
def test_switching_the_delphi_shadow_off_removes_its_containers(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra, compose_ps=SHADOW_LEFT_RUNNING)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose.count(DELPHI_SHADOW_RM) == 1
    assert compose.index("down") < compose.index(DELPHI_SHADOW_RM) < compose.index(UNCHANGED["delphi"][0])
    assert DELPHI_SHADOW_UP not in compose


def test_switched_on_the_delphi_shadow_left_running_is_removed_and_started_again(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1", compose_ps=SHADOW_LEFT_RUNNING)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose.count(DELPHI_SHADOW_RM) == 1
    assert compose.index(DELPHI_SHADOW_RM) < compose.index(UNCHANGED["delphi"][0]) < compose.index(DELPHI_SHADOW_UP)


def test_a_delphi_shadow_that_fails_to_start_does_not_fail_the_deploy(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1", compose_ps=SHADOW_LEFT_RUNNING,
                        delphi_shadow_start_failure=True)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "The Delphi shadow did not start; the deploy continues without it" in proc.stderr
    compose = _compose(log)
    assert [c for c in compose if c.startswith("up")] == UNCHANGED["delphi"] + [DELPHI_SHADOW_UP]
    # The previous deploy's shadow was removed before the engine's start, so
    # nothing of it is left running on the previous image.
    assert compose.index(DELPHI_SHADOW_RM) < compose.index(UNCHANGED["delphi"][0])


# The shadow is optional work, so the Delphi role never names it: ValidateService
# requires exactly the services DELPHI_SERVICES names, and a named shadow that
# failed to start would fail the deploy and roll it back.
def test_the_delphi_services_line_never_names_the_shadow():
    (line,) = [line for line in HOOK_PATH.read_text().splitlines() if line.startswith("  DELPHI_SERVICES=(")]
    assert line == "  DELPHI_SERVICES=(delphi math-python)"
    compose = _find(Path("docker-compose.yml")).read_text()
    for service in ("delphi-shadow", "delphi-shadow-scheduler"):
        block = compose.split(f"\n  {service}:\n", 1)[1].split("\n\n", 1)[0]
        assert "depends_on" not in block, f"{service} would start what it depends on"


def test_switched_on_with_math_python_stopped_the_shadow_starts_and_math_python_does_not(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1", compose_ps=SHADOW_LEFT_RUNNING,
                        hook_rules=[("DELPHI_SERVICES=(delphi math-python)", "DELPHI_SERVICES=(delphi)", 1)])
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    replacing = compose[compose.index("down"):]
    assert replacing == ["down", "ps -a --services", "rm -s -f math-python delphi-shadow delphi-shadow-scheduler",
                         "up -d delphi --no-build --force-recreate", DELPHI_SHADOW_UP]
    assert not [c for c in compose if c.startswith("up") and "math-python" in c]


@pytest.mark.parametrize("service_type", ["server", "math"])
def test_other_roles_never_remove_the_delphi_shadows_containers(tmp_path, service_type):
    proc, log = _deploy(tmp_path, service_type, compose_ps=SHADOW_LEFT_RUNNING)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert DELPHI_SHADOW_RM not in _compose(log)


# Before the shadow starts, the hook reads back what the composed
# configuration gives its two services: one shadow- env for the daemon's jobs
# and results, the start through the check that refuses any other env, and
# the same env for the scheduler. jq prints only the names of the settings
# that are not so. Refused, the shadow is not started and its containers are
# removed by name; the Delphi box's own deploy goes on, unchanged.
DELPHI_SHADOW_CONFIG = COMPOSE_FILES + "--profile delphi-shadow config --format json"
DELPHI_SHADOW_NAMES = ["delphi-shadow.QUEUE_ENV", "delphi-shadow.DELPHI_RESULT_ENV", "delphi-shadow.command",
                       "delphi-shadow-scheduler.DELPHI_SHADOW_ENV", "delphi-shadow-scheduler.QUEUE_ENV"]


def _delphi_shadow_program():
    """The jq program of the hook's Delphi shadow read-back."""
    (line,) = [line for line in HOOK_PATH.read_text().splitlines()
               if line.lstrip().startswith("DELPHI_SHADOW_SETTINGS_WRONG=$(")]
    assert line.count("'") == 2, "the read-back's jq program is not one single-quoted argument"
    command, program, closing = line.split("'")
    assert command.strip() == ("DELPHI_SHADOW_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml "
                               "-f docker-compose.images.yml --profile delphi-shadow config --format json | jq -r")
    assert closing.strip() == ") \\"
    return program


def test_the_delphi_shadows_settings_are_read_back_before_it_starts(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "docker-compose").count(DELPHI_SHADOW_CONFIG) == 1
    assert _calls(log, "jq").count("-r " + _delphi_shadow_program()) == 1
    # From the composed configuration, the image override included, before
    # the Delphi box replaces anything.
    read = log.index(f"docker-compose {DELPHI_SHADOW_CONFIG}")
    assert read < log.index(f"docker-compose {COMPOSE_FILES}down")
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"] + [DELPHI_SHADOW_UP]
    assert DELPHI_SHADOW_RM not in _compose(log)


@pytest.mark.parametrize("wrong", [*DELPHI_SHADOW_NAMES, " ".join(DELPHI_SHADOW_NAMES), "unreadable"])
def test_a_delphi_shadow_composed_without_a_shadow_env_is_not_started(tmp_path, wrong):
    proc, log = _deploy(tmp_path, "delphi", env_extra="DELPHI_SHADOW_ENABLED=1", compose_ps=SHADOW_LEFT_RUNNING,
                        delphi_shadow_settings_wrong="__fail__" if wrong == "unreadable" else wrong)
    # The Delphi box's deploy is not failed: its engine starts as before.
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert f"The Delphi shadow's composed settings are not a shadow's ({wrong}); not starting it" in proc.stderr
    compose = _compose(log)
    assert [c for c in compose if c.startswith("up")] == UNCHANGED["delphi"]
    assert DELPHI_SHADOW_UP not in compose
    # And a shadow a previous deploy started does not keep running.
    assert compose.count(DELPHI_SHADOW_RM) == 1
    assert compose.index(DELPHI_SHADOW_RM) < compose.index(UNCHANGED["delphi"][0])


@pytest.mark.parametrize("service_type,extra", [("delphi", None), ("delphi", "DELPHI_SHADOW_ENABLED=0"),
                                                ("server", "DELPHI_SHADOW_ENABLED=1"),
                                                ("math", "DELPHI_SHADOW_ENABLED=1")])
def test_no_delphi_shadow_selected_reads_back_no_delphi_shadow_setting(tmp_path, service_type, extra):
    proc, log = _deploy(tmp_path, service_type, env_extra=extra, delphi_shadow_settings_wrong="__fail__")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert DELPHI_SHADOW_CONFIG not in _calls(log, "docker-compose")
    assert "-r " + _delphi_shadow_program() not in _calls(log, "jq")


_SHADOW_DAEMON = {"QUEUE_ENV": "shadow-delphi-1", "DELPHI_RESULT_ENV": "shadow-delphi-1",
                  "DATABASE_URL": "postgres://u:not-printed@db/polis"}
_SHADOW_SCHEDULER = {"DELPHI_SHADOW_ENV": "shadow-delphi-1", "QUEUE_ENV": "shadow-delphi-1",
                     "DELPHI_SHADOW_READ_DATABASE_URL": "postgres://u:not-printed@db/polis"}
_SHADOW_COMMAND = ["polis-delphi-shadow", "daemon"]


def _composed(daemon=_SHADOW_DAEMON, scheduler=_SHADOW_SCHEDULER, command=_SHADOW_COMMAND):
    services = {"delphi": {"environment": {"DELPHI_RESULT_ENV": "import-example-1"}, "command": None}}
    if daemon is not None:
        services["delphi-shadow"] = {"environment": daemon, "command": command}
    if scheduler is not None:
        services["delphi-shadow-scheduler"] = {"environment": scheduler, "command": ["polis-delphi-shadow"]}
    return {"services": services}


_SERVED = "import-example-1"


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq program with the real jq")
@pytest.mark.parametrize("composed,named", [
    (_composed(), ""),
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV="shadow-twin-1", DELPHI_RESULT_ENV="shadow-twin-1"),
               scheduler=dict(_SHADOW_SCHEDULER, DELPHI_SHADOW_ENV="shadow-twin-1", QUEUE_ENV="shadow-twin-1")), ""),
    # One wrong line in the environment document: the served env for both.
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV=_SERVED, DELPHI_RESULT_ENV=_SERVED),
               scheduler=dict(_SHADOW_SCHEDULER, DELPHI_SHADOW_ENV=_SERVED, QUEUE_ENV=_SERVED)),
     "delphi-shadow.QUEUE_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(daemon=dict(_SHADOW_DAEMON, DELPHI_RESULT_ENV=_SERVED)), "delphi-shadow.DELPHI_RESULT_ENV"),
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV=_SERVED)),
     "delphi-shadow.QUEUE_ENV delphi-shadow.DELPHI_RESULT_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV="shadow-", DELPHI_RESULT_ENV="shadow-")),
     "delphi-shadow.QUEUE_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV="Shadow-Delphi", DELPHI_RESULT_ENV="Shadow-Delphi")),
     "delphi-shadow.QUEUE_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(daemon=dict(_SHADOW_DAEMON, QUEUE_ENV=None, DELPHI_RESULT_ENV=None)),
     "delphi-shadow.QUEUE_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(command=["polis-jobs"]), "delphi-shadow.command"),
    (_composed(command=None), "delphi-shadow.command"),
    (_composed(scheduler=dict(_SHADOW_SCHEDULER, DELPHI_SHADOW_ENV="shadow-twin-1", QUEUE_ENV="shadow-twin-1")),
     "delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(scheduler=dict(_SHADOW_SCHEDULER, QUEUE_ENV=_SERVED)), "delphi-shadow-scheduler.QUEUE_ENV"),
    # The daemon's list replaced by an override's: no env at all.
    (_composed(daemon={}), "delphi-shadow.QUEUE_ENV delphi-shadow-scheduler.DELPHI_SHADOW_ENV"),
    (_composed(daemon=None, scheduler=None),
     " ".join(n for n in DELPHI_SHADOW_NAMES
              if n not in ("delphi-shadow.DELPHI_RESULT_ENV", "delphi-shadow-scheduler.QUEUE_ENV"))),
])
def test_the_real_jq_names_exactly_the_delphi_shadows_wrong_settings(composed, named):
    proc = subprocess.run(["jq", "-r", _delphi_shadow_program()], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr
    assert _SERVED not in proc.stdout + proc.stderr


# The Delphi box's durable stop: a service taken off DELPHI_SERVICES stops at
# the next deploy. With the -f files named, Compose v2.40.0's `down` leaves a
# profile-gated service's container running (math-python is one), so the hook
# removes by name each service that `ps -a --services` still lists and the
# list does not name, after `down` and before `up`. The services the list
# names see exactly the calls they saw before: `down`, then `up`.
DELPHI_DOWN = "down"
DELPHI_PS = "ps -a --services"
DELPHI_UP = UNCHANGED["delphi"][0]
DELPHI_STOP_MATH = [("DELPHI_SERVICES=(delphi math-python)", "DELPHI_SERVICES=(delphi)", 1)]


def _compose_rm(compose):
    return [c for c in compose if c.startswith("rm ")]


@pytest.mark.parametrize("survivors", ["math-python", "", "delphi math-python"])
def test_the_delphi_box_with_both_services_named_runs_what_it_ran_before(tmp_path, survivors):
    proc, log = _deploy(tmp_path, "delphi", compose_ps=survivors)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    replacing = compose[compose.index(DELPHI_DOWN):]
    assert replacing == [DELPHI_DOWN, DELPHI_PS, DELPHI_UP]
    assert _compose_rm(compose) == []
    assert "no longer runs" not in proc.stdout


def test_taking_math_python_off_the_list_removes_its_container_before_up(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", hook_rules=DELPHI_STOP_MATH)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    replacing = compose[compose.index(DELPHI_DOWN):]
    assert replacing == [DELPHI_DOWN, DELPHI_PS, "rm -s -f math-python",
                         "up -d delphi --no-build --force-recreate"]
    assert "services this box no longer runs: math-python" in proc.stdout


def test_a_stopped_math_python_with_no_container_left_removes_nothing(tmp_path):
    # The deploy after the stop: nothing of math-python is left, and `rm -s -f`
    # is never run without a service name (it would remove every service's).
    proc, log = _deploy(tmp_path, "delphi", compose_ps="", hook_rules=DELPHI_STOP_MATH)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose[compose.index(DELPHI_DOWN):] == [DELPHI_DOWN, DELPHI_PS,
                                                    "up -d delphi --no-build --force-recreate"]
    assert _compose_rm(compose) == []


def test_every_unnamed_service_left_running_is_removed_and_no_named_one(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", compose_ps="math-python delphi-shadow ollama delphi")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose[compose.index(DELPHI_DOWN):] == [DELPHI_DOWN, DELPHI_PS,
                                                    "rm -s -f delphi-shadow ollama", DELPHI_UP]


# A rollback to this release: the box still has a service a later release
# added, which this Compose file does not name, so `rm` refuses the whole list.
# Beside its containers: one of the same service in another project, one whose
# service name only begins the same, and this project's own two.
LATER_SERVICES = "math-python delphi-shadow-graph later-worker"
LABELLED = [("1a7e00000001", "polis", "later-worker"), ("1a7e00000002", "polis", "later-worker"),
            ("1a7e00000003", "polis", "delphi-shadow-graph"), ("07e400000001", "other", "later-worker"),
            ("07e400000002", "polis", "later-worker-2"), ("07e400000003", "polis", "math-python"),
            ("07e400000004", "polis", "delphi")]


def _deploy_with_a_later_service(tmp_path, fakes):
    return _deploy(tmp_path, "delphi", compose_ps=LATER_SERVICES, fakes={
        "FAKE_COMPOSE_RM_FAILURE": "1", "FAKE_LABELLED": "\n".join(map(" ".join, LABELLED)), **fakes})


@pytest.mark.parametrize("fakes", [{}, {"FAKE_DOCKER_STOP_FAILURE": "1"}])
def test_a_service_this_release_does_not_know_is_removed_by_its_labels(tmp_path, fakes):
    proc, log = _deploy_with_a_later_service(tmp_path, fakes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    touched = [c for c in _calls(log, "docker") if c.startswith(("stop ", "rm ", "kill "))]
    # Each stopped with its grace period, then removed, and no other container.
    assert touched == [c for i in ("1a7e00000003", "1a7e00000001", "1a7e00000002")
                       for c in (f"stop -t 60 {i}", f"rm -f {i}")]
    compose = _compose(log)
    assert compose[compose.index(DELPHI_DOWN):] == [
        DELPHI_DOWN, DELPHI_PS, "rm -s -f delphi-shadow-graph later-worker", "config --format json", DELPHI_UP]
    assert log.index("docker rm -f 1a7e00000002") < log.index(f"docker-compose {COMPOSE_FILES}{DELPHI_UP}")


@pytest.mark.parametrize("fakes", [{"FAKE_DOCKER_RM_FAILURE": "1"}, {"FAKE_DOCKER_PS_FAILURE": "1"},
                                   {"FAKE_PROJECT": ""}])
def test_a_container_that_cannot_be_removed_by_its_labels_either_fails_the_deploy(tmp_path, fakes):
    proc, log = _deploy_with_a_later_service(tmp_path, fakes)
    assert proc.returncode != 0
    assert not [c for c in _compose(log) if c.startswith("up")]
    # The first that cannot be removed ends it; without a project name nothing is tried.
    assert [c for c in _calls(log, "docker") if c.startswith(("stop ", "rm "))] == (
        ["stop -t 60 1a7e00000003", "rm -f 1a7e00000003"] if "FAKE_DOCKER_RM_FAILURE" in fakes else [])


def test_an_ordinary_removal_never_reads_the_labels(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", compose_ps="math-python delphi-shadow")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "config --format json" not in _compose(log)
    assert not [c for c in _calls(log, "docker") if c.startswith(("ps ", "stop ", "rm "))]


def test_a_failed_listing_fails_the_deploy_before_anything_starts(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", compose_ps_failure=True)
    assert proc.returncode != 0
    compose = _compose(log)
    assert DELPHI_PS in compose
    assert not [c for c in compose if c.startswith(("up", "rm "))]


@pytest.mark.parametrize("service_type,worker_class", [
    ("server", None), ("math", None), ("delphi-large", "large"), ("delphi-worker", "delphi"),
])
def test_other_roles_never_list_or_remove_services_by_name(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        compose_ps="math-python delphi-shadow")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert DELPHI_PS not in compose
    assert _compose_rm(compose) == []


# --- Derived topic maps: nothing without their exact lines ------------------
# The worker (delphi-derived-worker) starts on the Delphi box only on the
# exact line POLIS_JOBS_DERIVED_WORKER=1, after its composed settings are read
# back; the scheduler's backfill settings (docker-compose.derived.yml) are
# composed only with the shadow and only on the exact line
# DELPHI_SHADOW_DERIVED_BACKFILL=1, and with no worker started its admission
# is composed off. Every Delphi deploy removes a worker container a previous
# deploy left, as it removes the shadow's.

DERIVED_WORKER_UP = "up -d delphi-derived-worker --no-build --force-recreate"
DERIVED_WORKER_CONFIG = COMPOSE_FILES + "--profile delphi-shadow --profile delphi-derived-worker config --format json"
DERIVED_WORKER_RM = "rm -s -f delphi-derived-worker"
DERIVED_FILE = "docker-compose.derived.yml"
ADMISSION_OFF = "docker-compose.derived-admission-off.yml"
ADMISSION_OFF_TEXT = "services:\n  delphi-shadow-scheduler:\n    environment:\n      - POLIS_JOBS_DERIVED_ADMISSION=0\n"
ADMISSION_HELD_LINE = ("DELPHI_SHADOW_DERIVED_BACKFILL=1 with no derived topic map worker started: the scheduler starts "
                       "with POLIS_JOBS_DERIVED_ADMISSION=0, so it asks for no map job that nothing would run")
WORKER_ON = "POLIS_JOBS_DERIVED_WORKER=1"
BACKFILL_ON = "DELPHI_SHADOW_DERIVED_BACKFILL=1"
SHADOW_ON = "DELPHI_SHADOW_ENABLED=1"
# Every derived line in a form that is not exactly on, and the switches whose
# lines this hook never reads (they reach their processes only through the
# composed files it adds when a line it reads is on).
DERIVED_NOT_ON = "\n".join([
    "POLIS_JOBS_DERIVED_WORKER=0", "POLIS_JOBS_DERIVED_WORKER=true", "POLIS_JOBS_DERIVED_WORKER=1 ",
    "# POLIS_JOBS_DERIVED_WORKER=1", "DELPHI_SHADOW_DERIVED_BACKFILL=true", " DELPHI_SHADOW_DERIVED_BACKFILL=1",
    "POLIS_JOBS_DERIVED_ADMISSION=1", "DELPHI_SHADOW_DERIVED_PER_CYCLE=20", "DELPHI_SHADOW_DERIVED_DAILY=2000",
    "DELPHI_SHADOW_DERIVED_EVERY_SECONDS=60", "POLIS_API_DELPHI_TOPIC_MAP_DERIVED_READS=1"])


def _box_dir(tmp_path):
    return tmp_path / "root/opt/polis/polis"


# What any derived work by the hook would name (the test's own temporary
# directory is named after the test, so not the bare word).
DERIVED_MARKS = re.compile(r"delphi-derived-worker|docker-compose\.derived|DERIVED|derived topic map")


def _assert_no_derived_work(tmp_path, proc, log):
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not [line for line in log if DERIVED_MARKS.search(line)], log
    assert not DERIVED_MARKS.search(proc.stdout + proc.stderr)
    assert not (_box_dir(tmp_path) / ADMISSION_OFF).exists()
    images = _box_dir(tmp_path) / "docker-compose.images.yml"
    assert not images.exists() or "derived" not in images.read_text()


# The first-deploy proof: with no derived line at all, or with every derived
# line in a form that is not exactly on, a deploy of each role makes exactly
# the calls it makes without derived jobs, and names nothing derived.
@pytest.mark.parametrize("service_type", sorted(UNCHANGED))
@pytest.mark.parametrize("shadow", [None, SHADOW_ON])
@pytest.mark.parametrize("derived", [None, DERIVED_NOT_ON])
def test_with_no_derived_line_on_a_deploy_does_no_derived_work(tmp_path, service_type, shadow, derived):
    extra = "\n".join(x for x in (shadow, derived) if x) or None
    proc, log = _deploy(tmp_path, service_type, env_extra=extra)
    _assert_no_derived_work(tmp_path, proc, log)
    ups = [c for c in _compose(log) if c.startswith("up")]
    expected = UNCHANGED[service_type] + ([DELPHI_SHADOW_UP] if shadow and service_type == "delphi" else [])
    assert ups == expected


@pytest.mark.parametrize("shadow", [None, SHADOW_ON])
def test_the_derived_worker_starts_on_its_exact_line_before_the_shadow(tmp_path, shadow):
    extra = "\n".join(x for x in (WORKER_ON, shadow) if x)
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "docker-compose").count(DERIVED_WORKER_CONFIG) == 1
    ups = [c for c in _compose(log) if c.startswith("up")]
    assert ups == UNCHANGED["delphi"] + [DERIVED_WORKER_UP] + ([DELPHI_SHADOW_UP] if shadow else [])
    images = (_box_dir(tmp_path) / "docker-compose.images.yml").read_text()
    assert f'  delphi-derived-worker:\n    image: "{IMAGES["delphi"]}"\n' in images
    assert "POLIS_JOBS_DERIVED_WORKER=1: starting the derived topic map worker (delphi-derived-worker)" in proc.stdout
    # Without the backfill's line the scheduler composes no derived setting.
    assert not [c for c in _calls(log, "docker-compose") if DERIVED_FILE in c or ADMISSION_OFF in c]


@pytest.mark.parametrize("service_type", ["server", "math"])
def test_other_roles_never_start_the_derived_worker(tmp_path, service_type):
    proc, log = _deploy(tmp_path, service_type, env_extra="\n".join([WORKER_ON, SHADOW_ON, BACKFILL_ON]))
    _assert_no_derived_work(tmp_path, proc, log)


@pytest.mark.parametrize("wrong,named", [("delphi-derived-worker.QUEUE_DATABASE_URL",) * 2,
                                         ("delphi-derived-worker.POLIS_JOBS_ENV delphi-derived-worker.DATABASE_URL",) * 2,
                                         ("__fail__", "unreadable")])
def test_a_worker_whose_settings_cannot_work_is_not_started_and_the_deploy_goes_on(tmp_path, wrong, named):
    proc, log = _deploy(tmp_path, "delphi", env_extra=WORKER_ON, derived_worker_wrong=wrong)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert DERIVED_WORKER_UP not in _compose(log)
    lines = [line for line in proc.stderr.splitlines() if "derived" in line]
    assert lines == [f"The derived topic map worker's composed settings cannot work ({named}); not starting it"]
    assert "example.invalid" not in proc.stdout + proc.stderr


def test_a_worker_that_fails_to_start_does_not_fail_the_deploy(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=WORKER_ON, derived_worker_start_failure=True)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "The derived topic map worker did not start; the deploy continues without it" in proc.stderr
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"] + [DERIVED_WORKER_UP]


def test_the_backfill_with_the_worker_composes_its_settings_and_admission_as_set(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra="\n".join([SHADOW_ON, BACKFILL_ON, WORKER_ON]))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    calls = _calls(log, "docker-compose")
    assert COMPOSE_FILES + f"-f {DERIVED_FILE} " + DELPHI_SHADOW_UP in calls
    assert not (_box_dir(tmp_path) / ADMISSION_OFF).exists()
    assert ADMISSION_HELD_LINE not in proc.stderr
    ups = [c for c in _compose(log) if c.startswith("up") or "up -d" in c]
    assert ups == UNCHANGED["delphi"] + [DERIVED_WORKER_UP, f"-f {DERIVED_FILE} " + DELPHI_SHADOW_UP]


@pytest.mark.parametrize("worker,wrong", [(None, None), (WORKER_ON, "delphi-derived-worker.QUEUE_DATABASE_URL")])
def test_the_backfill_with_no_worker_started_asks_for_nothing(tmp_path, worker, wrong):
    extra = "\n".join(x for x in (SHADOW_ON, BACKFILL_ON, "POLIS_JOBS_DERIVED_ADMISSION=1", worker) if x)
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra, derived_worker_wrong=wrong)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert (_box_dir(tmp_path) / ADMISSION_OFF).read_text() == ADMISSION_OFF_TEXT
    assert ADMISSION_HELD_LINE in proc.stderr.splitlines()
    calls = _calls(log, "docker-compose")
    assert COMPOSE_FILES + f"-f {DERIVED_FILE} -f {ADMISSION_OFF} " + DELPHI_SHADOW_UP in calls
    assert DERIVED_WORKER_UP not in _compose(log)


def test_the_backfill_line_without_the_shadow_does_nothing(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=BACKFILL_ON)
    _assert_no_derived_work(tmp_path, proc, log)
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED["delphi"]


# The way back: a deploy with the worker's line off removes the container a
# previous deploy started (before the engine's start) and starts nothing of
# it; switched on, it is removed and started again on the new image.
@pytest.mark.parametrize("extra", [None, "POLIS_JOBS_DERIVED_WORKER=0", "# POLIS_JOBS_DERIVED_WORKER=1"])
def test_switching_the_worker_off_removes_its_container(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra, compose_ps="math-python delphi-derived-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose.count(DERIVED_WORKER_RM) == 1
    assert compose.index("down") < compose.index(DERIVED_WORKER_RM) < compose.index(UNCHANGED["delphi"][0])
    assert DERIVED_WORKER_UP not in compose


def test_switched_on_a_worker_left_running_is_removed_and_started_again(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=WORKER_ON, compose_ps="math-python delphi-derived-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose.index(DERIVED_WORKER_RM) < compose.index(UNCHANGED["delphi"][0]) < compose.index(DERIVED_WORKER_UP)


# --- The math worker: nothing without its exact line --------------------------
# math-worker starts on the Delphi box only, on the exact line
# POLIS_JOBS_MATH_WORKER=1, after its composed settings are read back; a few
# seconds later the hook says whether it is up. Nothing about it ever fails the
# deploy. Every Delphi deploy removes a container of it a previous deploy left.

MATH_WORKER_UP = "up -d math-worker --no-build --force-recreate"
MATH_WORKER_RM = "rm -s -f math-worker"
MATH_WORKER_PS = "ps -a -q math-worker"
MATH_WORKER_CONFIG = COMPOSE_FILES + ("--profile math-python --profile delphi-shadow --profile delphi-shadow-graph "
                                      "--profile delphi-derived-worker --profile math-worker config --format json")
MATH_WORKER_ON = "POLIS_JOBS_MATH_WORKER=1"
MATH_WORKER_NOT_ON = "\n".join([
    "POLIS_JOBS_MATH_WORKER=0", "POLIS_JOBS_MATH_WORKER=true", "POLIS_JOBS_MATH_WORKER=1 ", " POLIS_JOBS_MATH_WORKER=1",
    "# POLIS_JOBS_MATH_WORKER=1", "POLIS_JOBS_MATH_CONVERSATIONS=1,2", "POLIS_MATH_QUEUE_ENV=math-1",
    "POLIS_MATH_QUEUE_DATABASE_URL=postgresql://m:not-printed@db.example.invalid/polis"])
MATH_WORKER_MARKS = re.compile(r"math-worker|MATH_WORKER|math worker")


def _assert_no_math_worker(tmp_path, proc, log):
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not [line for line in log if MATH_WORKER_MARKS.search(line)], log
    assert not MATH_WORKER_MARKS.search(proc.stdout + proc.stderr)
    images = _box_dir(tmp_path) / "docker-compose.images.yml"
    assert "math-worker" not in images.read_text()


@pytest.mark.parametrize("extra", [None, MATH_WORKER_NOT_ON])
@pytest.mark.parametrize("service_type,worker_class", [("server", None), ("delphi", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_without_the_math_workers_exact_line_a_deploy_does_nothing_about_it(tmp_path, service_type, worker_class, extra):
    proc, log = _deploy(tmp_path, service_type, env_extra=extra, worker_class=worker_class)
    _assert_no_math_worker(tmp_path, proc, log)
    assert [c for c in _compose(log) if c.startswith("up")] == UNCHANGED.get(service_type, [])


@pytest.mark.parametrize("service_type,worker_class", [("server", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_only_the_delphi_box_ever_starts_the_math_worker(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, env_extra=MATH_WORKER_ON, worker_class=worker_class)
    _assert_no_math_worker(tmp_path, proc, log)


@pytest.mark.parametrize("others", [None, "\n".join([WORKER_ON, SHADOW_ON])])
def test_the_math_worker_starts_on_its_exact_line_on_the_releases_image(tmp_path, others):
    proc, log = _deploy(tmp_path, "delphi", env_extra="\n".join(x for x in (others, MATH_WORKER_ON) if x))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "docker-compose").count(MATH_WORKER_CONFIG) == 1
    # Its settings are read back before the Delphi box replaces anything.
    assert log.index(f"docker-compose {MATH_WORKER_CONFIG}") < log.index(f"docker-compose {COMPOSE_FILES}down")
    ups = [c for c in _compose(log) if c.startswith("up")]
    assert ups == UNCHANGED["delphi"] + ([DERIVED_WORKER_UP, DELPHI_SHADOW_UP] if others else []) + [MATH_WORKER_UP]
    images = (_box_dir(tmp_path) / "docker-compose.images.yml").read_text()
    assert f"  math-worker:\n    image: {IMAGES['delphi']}\n" in images
    assert "POLIS_JOBS_MATH_WORKER=1: starting the math worker (math-worker)" in proc.stdout
    # Looked at after a wait, and said.
    compose = _compose(log)
    assert compose.index(MATH_WORKER_UP) < compose.index(MATH_WORKER_PS)
    assert log.index(f"docker-compose {COMPOSE_FILES}{MATH_WORKER_UP}") < log.index("sleep 10")
    assert log.index("sleep 10") < log.index(f"docker-compose {COMPOSE_FILES}{MATH_WORKER_PS}")
    assert [c for c in _calls(log, "docker") if c.startswith("inspect") and c.endswith(" f00d00000004")]
    assert "The math worker is up 10 seconds after its start, logged in to its database" in proc.stdout.splitlines()
    assert "math worker" not in proc.stderr


@pytest.mark.parametrize("wrong,named", [("math-worker.QUEUE_DATABASE_URL",) * 2,
                                         ("math-worker.POLIS_JOBS_MATH_CONVERSATIONS math-worker.volumes",) * 2,
                                         ("__fail__", "unreadable")])
def test_a_math_worker_whose_settings_cannot_work_is_not_started_and_the_deploy_goes_on(tmp_path, wrong, named):
    proc, log = _deploy(tmp_path, "delphi", env_extra=MATH_WORKER_ON, math_worker_wrong=wrong,
                        compose_ps="math-python math-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert [c for c in compose if c.startswith("up")] == UNCHANGED["delphi"]
    # One an earlier deploy started does not keep running either.
    assert compose.count(MATH_WORKER_RM) == 1
    assert [line for line in proc.stderr.splitlines() if "math worker" in line] == [
        f"The math worker's composed settings cannot work ({named}); not starting it"]
    assert "math worker" not in proc.stdout


def test_a_math_worker_that_fails_to_start_does_not_fail_the_deploy(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=MATH_WORKER_ON, math_worker_start_failure=True)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "The math worker did not start; the deploy continues without it" in proc.stderr
    assert "is up" not in proc.stdout
    assert MATH_WORKER_PS not in _compose(log)
    # The deploy went on to its last step.
    assert (tmp_path / "root/opt/polis/deployed-images.txt").read_text() == _manifest()


@pytest.mark.parametrize("state,said", [
    ("restarting, 6 restarts, last exit code 2",) * 2, ("running, 3 restarts, last exit code 0",) * 2,
    ("restarting, 5 restarts, last exit code 3",) * 2, ("exited, 0 restarts, last exit code 0",) * 2,
    ("__fail__", "its container cannot be read")])
def test_a_math_worker_not_up_after_its_start_is_said_and_does_not_fail_the_deploy(tmp_path, state, said):
    proc, log = _deploy(tmp_path, "delphi", env_extra=MATH_WORKER_ON, math_worker_state=state)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert f"The math worker is not up 10 seconds after its start ({said}); its own log line says why" in proc.stderr
    assert "Docker keeps restarting it, at most about once a minute; the deploy continues" in proc.stderr
    assert "is up" not in proc.stdout
    assert (tmp_path / "root/opt/polis/deployed-images.txt").read_text() == _manifest()


# A wrong password or host does not end the process: it runs and tries again.
@pytest.mark.parametrize("lines", ["polis_jobs math starting env=math-1 dsn=not-printed\n"
                                   "polis_jobs math database unreachable at start: not-printed", "", "__fail__"])
def test_a_math_worker_that_cannot_log_in_is_said_and_does_not_fail_the_deploy(tmp_path, lines):
    proc, log = _deploy(tmp_path, "delphi", env_extra=MATH_WORKER_ON, math_worker_lines=lines)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "but has not logged in to its database; it keeps trying" in proc.stderr
    assert "is up" not in proc.stdout
    # The worker's own lines stay in its own log.
    assert "not-printed" not in proc.stdout + proc.stderr


@pytest.mark.parametrize("extra", [None, "POLIS_JOBS_MATH_WORKER=0", "# POLIS_JOBS_MATH_WORKER=1"])
def test_switching_the_math_worker_off_removes_its_container(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra, compose_ps="math-python math-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert compose.count(MATH_WORKER_RM) == 1
    assert compose.index("down") < compose.index(MATH_WORKER_RM) < compose.index(UNCHANGED["delphi"][0])
    assert MATH_WORKER_UP not in compose


def test_an_old_math_worker_is_removed_before_the_new_one_starts(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", env_extra=MATH_WORKER_ON, compose_ps="math-python math-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    # Never math-python's container, which its own `up` replaces as before.
    assert _compose_rm(compose) == [MATH_WORKER_RM]
    assert compose.index(MATH_WORKER_RM) < compose.index(UNCHANGED["delphi"][0]) < compose.index(MATH_WORKER_UP)


# --- The comment scores worker: as the math worker, on its own exact line -----
# scores-worker starts on the Delphi box only, on the exact line
# POLIS_JOBS_ROUTING_WORKER=1, with or without the math worker.

SCORES_WORKER_UP = "up -d scores-worker --no-build --force-recreate"
SCORES_WORKER_PS = "ps -a -q scores-worker"
SCORES_WORKER_CONFIG = MATH_WORKER_CONFIG.replace("--profile math-worker", "--profile math-worker --profile scores-worker")
SCORES_WORKER_ON = "POLIS_JOBS_ROUTING_WORKER=1"
SCORES_WORKER_NOT_ON = "\n".join([
    "POLIS_JOBS_ROUTING_WORKER=0", "POLIS_JOBS_ROUTING_WORKER=true", "POLIS_JOBS_ROUTING_WORKER=1 ",
    " POLIS_JOBS_ROUTING_WORKER=1", "# POLIS_JOBS_ROUTING_WORKER=1", "POLIS_JOBS_ROUTING_CONVERSATIONS=1,2",
    'POLIS_JOBS_ROUTING_RULES={"rule":"stored-weights/1","params":{},"terms":[]}',
    "POLIS_MATH_QUEUE_DATABASE_URL=postgresql://m:not-printed@db.example.invalid/polis"])
# The math worker's read-back names scores-worker as its one sibling, so a line
# of this worker is its commands, its messages or its override, not any mention.
SCORES_WORKER_MARKS = re.compile(r"(profile|-d|-q|-f) scores-worker|SCORES_WORKER|ROUTING_WORKER|comment scores worker")


def _assert_no_scores_worker(tmp_path, proc, log):
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not [line for line in log if SCORES_WORKER_MARKS.search(line)], log
    assert not SCORES_WORKER_MARKS.search(proc.stdout + proc.stderr)
    assert "scores-worker" not in (_box_dir(tmp_path) / "docker-compose.images.yml").read_text()


@pytest.mark.parametrize("extra", [None, SCORES_WORKER_NOT_ON, MATH_WORKER_ON])
def test_without_the_scores_workers_exact_line_a_deploy_does_nothing_about_it(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra)
    _assert_no_scores_worker(tmp_path, proc, log)
    assert [c for c in _compose(log) if c.startswith("up")] == (
        UNCHANGED["delphi"] + ([MATH_WORKER_UP] if extra == MATH_WORKER_ON else []))


@pytest.mark.parametrize("service_type,worker_class", [("server", None), ("math", None),
                                                       ("delphi-large", "large"), ("delphi-worker", "delphi")])
def test_only_the_delphi_box_ever_starts_the_scores_worker(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, env_extra=SCORES_WORKER_ON, worker_class=worker_class)
    _assert_no_scores_worker(tmp_path, proc, log)


@pytest.mark.parametrize("math", [False, True])
def test_the_scores_worker_starts_with_or_without_the_math_worker_on_the_releases_image(tmp_path, math):
    proc, log = _deploy(tmp_path, "delphi", env_extra=SCORES_WORKER_ON + ("\n" + MATH_WORKER_ON if math else ""))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _calls(log, "docker-compose").count(SCORES_WORKER_CONFIG) == 1
    assert _calls(log, "docker-compose").count(MATH_WORKER_CONFIG) == int(math)
    # Its settings are read back before the Delphi box replaces anything.
    assert log.index(f"docker-compose {SCORES_WORKER_CONFIG}") < log.index(f"docker-compose {COMPOSE_FILES}down")
    ups = [c for c in _compose(log) if c.startswith("up")]
    assert ups == UNCHANGED["delphi"] + ([MATH_WORKER_UP] if math else []) + [SCORES_WORKER_UP]
    images = (_box_dir(tmp_path) / "docker-compose.images.yml").read_text()
    assert f"  scores-worker:\n    image: {IMAGES['delphi']}\n" in images
    assert ("  math-worker:" in images) == math
    assert "POLIS_JOBS_ROUTING_WORKER=1: starting the comment scores worker (scores-worker)" in proc.stdout
    # Looked at after a wait, and said.
    after = log[log.index(f"docker-compose {COMPOSE_FILES}{SCORES_WORKER_UP}"):]
    assert after.index("sleep 10") < after.index(f"docker-compose {COMPOSE_FILES}{SCORES_WORKER_PS}")
    assert [c for c in _calls(after, "docker") if c.startswith("inspect") and c.endswith(" f00d00000005")]
    said = "The {} is up 10 seconds after its start, logged in to its database"
    assert said.format("comment scores worker") in proc.stdout.splitlines()
    assert (said.format("math worker") in proc.stdout.splitlines()) == math
    assert "worker" not in proc.stderr


@pytest.mark.parametrize("refused,started", [("SCORES", MATH_WORKER_UP), ("MATH", SCORES_WORKER_UP)])
@pytest.mark.parametrize("wrong,named", [("x-worker.QUEUE_DATABASE_URL",) * 2, ("__fail__", "unreadable")])
def test_one_of_the_two_refused_is_not_started_and_the_other_is(tmp_path, refused, started, wrong, named):
    proc, log = _deploy(tmp_path, "delphi", env_extra=f"{MATH_WORKER_ON}\n{SCORES_WORKER_ON}",
                        compose_ps="math-python math-worker scores-worker", fakes={f"FAKE_{refused}_WORKER_WRONG": wrong})
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert [c for c in compose if c.startswith("up")] == UNCHANGED["delphi"] + [started]
    # Those an earlier deploy started are removed first, the refused one's too.
    assert _compose_rm(compose) == ["rm -s -f math-worker scores-worker"]
    name = {"SCORES": "comment scores worker", "MATH": "math worker"}[refused]
    assert [line for line in proc.stderr.splitlines() if "worker" in line] == [
        f"The {name}'s composed settings cannot work ({named}); not starting it"]


@pytest.mark.parametrize("fakes,said", [
    ({"FAKE_SCORES_WORKER_START_FAILURE": "1"}, "The comment scores worker did not start; the deploy continues without it"),
    ({"FAKE_SCORES_WORKER_STATE": "restarting, 6 restarts, last exit code 2"},
     "The comment scores worker is not up 10 seconds after its start (restarting, 6 restarts, last exit code 2); its own"),
    ({"FAKE_SCORES_WORKER_STATE": "__fail__"}, "(its container cannot be read); its own log line says why"),
    ({"FAKE_SCORES_WORKER_LINES": "polis_jobs math starting env=math-1 dsn=not-printed"},
     "The comment scores worker is running 10 seconds after its start but has not logged in to its database"),
    ({"FAKE_SCORES_WORKER_LINES": "__fail__"}, "but has not logged in to its database; it keeps trying"),
])
def test_a_scores_worker_that_is_not_up_is_said_and_does_not_fail_the_deploy(tmp_path, fakes, said):
    proc, log = _deploy(tmp_path, "delphi", env_extra=f"{MATH_WORKER_ON}\n{SCORES_WORKER_ON}", fakes=fakes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert said in proc.stderr and "comment scores worker is up" not in proc.stdout
    assert "The math worker is up 10 seconds after its start, logged in to its database" in proc.stdout
    assert "not-printed" not in proc.stdout + proc.stderr
    assert (tmp_path / "root/opt/polis/deployed-images.txt").read_text() == _manifest()


@pytest.mark.parametrize("extra", [None, "POLIS_JOBS_ROUTING_WORKER=0", SCORES_WORKER_ON])
def test_an_old_scores_worker_is_removed_before_anything_starts(tmp_path, extra):
    proc, log = _deploy(tmp_path, "delphi", env_extra=extra, compose_ps="math-python scores-worker")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    compose = _compose(log)
    assert _compose_rm(compose) == ["rm -s -f scores-worker"]
    assert compose.index("down") < compose.index("rm -s -f scores-worker") < compose.index(UNCHANGED["delphi"][0])
    assert (SCORES_WORKER_UP in compose) == (extra == SCORES_WORKER_ON)


# --- The signing keys: fetched and mounted into the main polis-api alone ------

JWKS_SWITCHES = ("POLIS_API_DELPHI_ENTITLEMENT_WRITES", "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES",
                 "POLIS_API_TREEVITE_CODE_WRITES")
JWKS_FETCH = ("-fsS --proto =https --proto-redir =https --max-time 10 --max-filesize 65536 "
              "https://tenant.example.invalid/.well-known/jwks.json")
JWKS_MOUNT_LINES = ("    volumes:\n      - ./polis-api-read-jwks.json:/etc/polis/read-jwks.json:ro\n"
                    "    environment:\n      - POLIS_API_READ_JWKS_FILE=/etc/polis/read-jwks.json\n")


def _jwks_file(tmp_path):
    return tmp_path / "root/opt/polis/polis/polis-api-read-jwks.json"


def _early_program(name):
    """The jq program of the hook's line NAME=$(... -f docker-compose.yml --profile rust-api config ... | jq -r '...')."""
    (line,) = [line for line in HOOK_PATH.read_text().splitlines() if line.lstrip().startswith(f"{name}=$(")]
    assert line.count("'") == 2, f"{name}: the jq program is not one single-quoted argument"
    command, program, closing = line.split("'")
    assert command.lstrip().startswith(f"{name}=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml "
                                       "--profile rust-api config --format json | jq -r")
    assert closing == ")"
    return program


def _jwks_check_program():
    """The jq -e program the hook checks what JWKS_URI answered with."""
    function = HOOK_PATH.read_text().split("jwks_usable() {", 1)[1].split("\n    }", 1)[0]
    (line,) = [line for line in function.splitlines() if "| jq -e '" in line]
    return line.split("jq -e '", 1)[1].split("'", 1)[0]


def _jwks_fetches(log):
    return [c for c in _calls(log, "curl") if "jwks" in c]


@pytest.mark.parametrize("routes,start", [("", "0"), ("", "1"), ("pca2", "0"),
                                          ("pca2,votesShadow,commentsShadow,delphiTopicMap,commentsReadShadow,"
                                           "nextCommentShadow", "0")])
def test_no_switch_that_needs_the_signing_keys_fetches_or_mounts_any(tmp_path, routes, start):
    # Production today: polis-api starts as it did, with no file and no path,
    # and a file an earlier deploy left is removed.
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, polis_api_start=start, jwks_stale=JWKS_BODY)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _jwks_fetches(log) == []
    assert "read-jwks" not in _override(tmp_path)
    assert not _jwks_file(tmp_path).exists()
    assert not [c for c in _calls(log, "jq") if "read-jwks.json" in c]
    assert not [c for c in _calls(log, "jq") if "environment.JWKS_URI" in c]


def test_a_directory_left_at_the_keys_path_is_removed_with_no_switch_on(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2", jwks_stale="dir")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert not _jwks_file(tmp_path).exists()


def test_a_switch_is_not_asked_for_when_polis_api_does_not_start(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="", polis_api_start="0",
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _jwks_fetches(log) == []
    assert not [c for c in _calls(log, "jq") if "POLIS_API_TREEVITE_CODE_WRITES" in c]
    assert "read-jwks" not in _override(tmp_path)


@pytest.mark.parametrize("switches", ["POLIS_API_DELPHI_ENTITLEMENT_WRITES",
                                      "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES POLIS_API_TREEVITE_CODE_WRITES"])
@pytest.mark.parametrize("routes", ["pca2,delphiTopicMap",
                                    "pca2,votesShadow,commentsShadow,delphiTopicMap,commentsReadShadow,"
                                    "nextCommentShadow,delphiEntitlements"])
def test_a_switch_that_needs_the_signing_keys_mounts_them_into_the_main_api_alone(tmp_path, switches, routes):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, jwks_switches_on=switches)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    # Fetched once, HTTPS only, bounded, from the env document's JWKS_URI,
    # and written as fetched, readable by the image's unprivileged user.
    assert _jwks_fetches(log) == [JWKS_FETCH]
    assert _calls(log, "sleep") == []
    keys = _jwks_file(tmp_path)
    assert keys.read_text() == JWKS_BODY
    assert keys.stat().st_mode & 0o777 == 0o644
    assert not (keys.parent / "polis-api-read-jwks.json.new").exists()
    # The override mounts it into polis-api and names the path there, and
    # nowhere else: the shadows' parts are what they were.
    override = _override(tmp_path)
    assert f"  polis-api:\n    image: {IMAGES['polis-api']}\n" + JWKS_MOUNT_LINES in override
    assert override.count(JWKS_MOUNT_LINES) == 1
    assert "jwks" not in override.replace(JWKS_MOUNT_LINES, "").lower()
    # Every check runs before anything is pulled or replaced: the switches
    # and the fetch before the first pull, the read-back before the teardown.
    first_pull = log.index(f"docker pull {IMAGES['migrate']}")
    (fetch,) = [i for i, line in enumerate(log) if line.startswith("curl ") and "jwks" in line]
    assert fetch < first_pull
    (read_back,) = [i for i, line in enumerate(log) if line.startswith("jq ") and "read-jwks.json" in line]
    assert read_back < log.index(f"docker-compose {COMPOSE_FILES}--profile rust-api down")
    assert POLIS_API_UP in _compose(log)
    assert "for " + switches in proc.stdout


@pytest.mark.parametrize("case,message,tries", [
    (dict(jwks_settings_missing="AUTH_AUDIENCE"), "leaves AUTH_AUDIENCE empty", 0),
    (dict(jwks_settings_missing="JWKS_URI AUTH_ISSUER"), "leaves JWKS_URI AUTH_ISSUER empty", 0),
    (dict(jwks_fetch_failure=True), "fetching JWKS_URI failed (3 tries), and this box holds no keys", 3),
    (dict(jwks_body="x" * 65537), "not a key set polis-api loads (3 tries)", 3),
    (dict(jwks_invalid=True), "not a key set polis-api loads (3 tries)", 3),
    (dict(jwks_fetch_failure=True, jwks_stale='{"keys":[]}'), "fetching JWKS_URI failed (3 tries)", 3),
    (dict(jwks_fetch_failure=True, jwks_stale="dir"), "fetching JWKS_URI failed (3 tries)", 3),
])
def test_signing_keys_that_cannot_be_had_refuse_before_anything_is_pulled_or_replaced(tmp_path, case, message, tries):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiTopicMap",
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES", **case)
    assert proc.returncode != 0
    assert message in proc.stderr and "refusing service replacement" in proc.stderr
    assert len(_jwks_fetches(log)) == tries
    assert _calls(log, "sleep") == (["2", "4"] if tries else [])
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull ", "run "))]
    assert not [c for c in _compose(log) if c.startswith("up") or c.endswith(" down")]
    # Nothing is written: a file an earlier deploy left stays as it was.
    stale = case.get("jwks_stale")
    if stale is None or stale == "dir":
        assert not _jwks_file(tmp_path).is_file()
    else:
        assert _jwks_file(tmp_path).read_text() == stale


def test_a_failed_fetch_keeps_keys_an_earlier_deploy_wrote_when_they_still_load(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiTopicMap",
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES", jwks_fetch_failure=True,
                        jwks_stale=JWKS_BODY)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert len(_jwks_fetches(log)) == 3
    assert "keeping the signing keys an earlier deploy wrote" in proc.stderr
    assert _jwks_file(tmp_path).read_text() == JWKS_BODY
    assert JWKS_MOUNT_LINES in _override(tmp_path)
    assert POLIS_API_UP in _compose(log)


def test_a_directory_left_at_the_keys_path_is_replaced_by_the_fetched_keys(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiTopicMap",
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES", jwks_stale="dir")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _jwks_file(tmp_path).is_file()
    assert _jwks_file(tmp_path).read_text() == JWKS_BODY


def test_a_composed_mount_that_is_not_polis_apis_alone_is_refused_before_replacement(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiTopicMap",
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES",
                        jwks_settings_wrong="polis-api.volumes polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE")
    assert proc.returncode != 0
    assert "(polis-api.volumes polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE)" in proc.stderr
    assert not [c for c in _compose(log) if c.startswith("up") or c.endswith(" down")]


@pytest.mark.parametrize("service_type,worker_class", [("delphi", None), ("delphi-large", "large"),
                                                       ("delphi-worker", "delphi")])
def test_other_roles_never_fetch_or_mount_the_signing_keys(tmp_path, service_type, worker_class):
    proc, log = _deploy(tmp_path, service_type, worker_class=worker_class,
                        jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _jwks_fetches(log) == []
    assert not [c for c in _calls(log, "jq") if "POLIS_API_TREEVITE_CODE_WRITES" in c or "read-jwks.json" in c]


def test_compose_gives_no_service_a_signing_key_path_and_blanks_the_read_shadows():
    compose = _find(Path("docker-compose.yml")).read_text()
    api = compose.split("\n  polis-api:\n", 1)[1].split("\n\n", 1)[0]
    assert "POLIS_API_READ_JWKS_FILE" not in api
    assert "volumes:" not in api
    reads = compose.split("\n  polis-api-shadow-reads:\n", 1)[1].split("\n\n", 1)[0]
    assert [line.strip() for line in reads.splitlines() if "POLIS_API_READ_JWKS_FILE" in line] == [
        "- POLIS_API_READ_JWKS_FILE="]


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("environment,named", [
    ({}, ""),
    (None, ""),
    ({"POLIS_API_DELPHI_ENTITLEMENT_WRITES": "0", "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES": ""}, ""),
    ({"POLIS_API_DELPHI_ENTITLEMENT_WRITES": "1"}, "POLIS_API_DELPHI_ENTITLEMENT_WRITES"),
    ({"POLIS_API_DELPHI_ENTITLEMENT_WRITES": "true", "POLIS_API_TREEVITE_CODE_WRITES": "1 "}, ""),
    ({"POLIS_API_TREEVITE_CODE_WRITES": "1", "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES": "1",
      "POLIS_API_DELPHI_ENTITLEMENT_WRITES": "1", "POLIS_API_DELPHI_TOPIC_MAP_READS": "1",
      "JWKS_URI": "https://not-printed.example.invalid/jwks"}, " ".join(JWKS_SWITCHES)),
    ({"POLIS_API_DELPHI_TOPIC_MAP_READS": "1", "POLIS_API_COMMENT_READS": "1"}, ""),
])
def test_the_real_jq_names_exactly_the_switches_that_need_the_signing_keys(environment, named):
    composed = {"services": {"polis-api": {"environment": environment}}}
    if environment is None:
        del composed["services"]["polis-api"]
    proc = subprocess.run(["jq", "-r", _early_program("JWKS_SWITCHES_ON")], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("body,accepted", [
    (JWKS_BODY, True),
    ('{"keys":[{"kty":"RSA","kid":"a","n":"x","e":"AQAB"},{"kty":"EC","kid":"b","crv":"P-256","x":"x","y":"y"}]}', True),
    ('{"keys":[]}', False),
    ('{}', False),
    ('{"keys":{}}', False),
    ('{"keys":[{"kty":"RSA","n":"x","e":"AQAB"}]}', False),
    ('{"keys":[{"kty":"RSA","kid":"","n":"x","e":"AQAB"}]}', False),
    ('{"keys":[{"kid":"a","n":"x","e":"AQAB"}]}', False),
    ('{"keys":[{"kty":"RSA","kid":"a"},{"kty":"RSA","kid":7}]}', False),
    ('{"keys":[{"kty":"RSA","kid":"a"}]}', False),
    ('{"keys":[{"kty":"RSA","kid":"a","n":"x","e":"AQAB"},{"kty":"RSA","kid":"a","n":"y","e":"AQAB"}]}', False),
    ('{"keys":[' + ",".join('{"kty":"RSA","kid":"k%d","n":"x","e":"AQAB"}' % i for i in range(32)) + ']}', True),
    ('{"keys":[' + ",".join('{"kty":"RSA","kid":"k%d","n":"x","e":"AQAB"}' % i for i in range(33)) + ']}', False),
    ('{"keys":[{"kty":"RSA","kid":"a","alg":"RSA-OAEP","n":"x","e":"AQAB"}]}', False),
    ('{"keys":[{"kty":"EC","kid":"a","crv":"secp256k1","x":"x","y":"y"}]}', False),
    ('{"keys":[{"kty":"OKP","kid":"a","crv":"Ed25519","x":"x"}]}', True),
    ('{"keys":[{"kty":"oct","kid":"a","k":"secret"}]}', False),
    ('{"keys":[{"alg":"RS256","kty":"RSA","use":"sig","n":"0vx7","e":"AQAB","kid":"auth0-1",'
     '"x5t":"abc","x5c":["MIIC"]},{"alg":"RS256","kty":"RSA","use":"sig","n":"1abc","e":"AQAB","kid":"auth0-2",'
     '"x5t":"def","x5c":["MIID"]}]}', True),
    ('[]', False),
    ('not json', False),
    ('', False),
])
def test_the_real_jq_accepts_only_a_key_set_with_a_key_id_on_every_key(body, accepted):
    proc = subprocess.run(["jq", "-e", _jwks_check_program()], input=body, text=True, capture_output=True)
    assert (proc.returncode == 0) == accepted, (body, proc.returncode, proc.stderr)


def _jwks_composed(**changes):
    api = {"environment": {"POLIS_API_LISTEN": "0.0.0.0:5100", "POLIS_API_READ_JWKS_FILE": "/etc/polis/read-jwks.json",
                           "DATABASE_URL": "postgres://u:not-printed@db/polis"},
           "volumes": [{"type": "bind", "source": "/opt/polis/polis/polis-api-read-jwks.json",
                        "target": "/etc/polis/read-jwks.json", "read_only": True, "bind": {"create_host_path": True}}]}
    reads = {"environment": {"POLIS_API_READ_JWKS_FILE": "", "POLIS_API_ROLE": "shadow"}}
    services = {"polis-api": api, "polis-api-shadow-reads": reads}
    for path, value in changes.items():
        service, key = path.split(".", 1)
        target = services[service]
        if key == "volumes":
            target["volumes"] = value
        elif value is None:
            target["environment"].pop(key, None)
        else:
            target["environment"][key] = value
    return {"services": services}


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("changes,named", [
    ({}, ""),
    ({"polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE": None}, ""),
    ({"polis-api.POLIS_API_READ_JWKS_FILE": None}, "polis-api.POLIS_API_READ_JWKS_FILE"),
    ({"polis-api.POLIS_API_READ_JWKS_FILE": "/etc/polis/other.json"}, "polis-api.POLIS_API_READ_JWKS_FILE"),
    ({"polis-api.POLIS_API_LISTEN": None}, "polis-api.POLIS_API_LISTEN"),
    ({"polis-api.volumes": []}, "polis-api.volumes"),
    ({"polis-api.volumes": [{"type": "bind", "source": "/opt/polis/polis/polis-api-read-jwks.json",
                             "target": "/etc/polis/read-jwks.json"}]}, "polis-api.volumes"),
    ({"polis-api.volumes": [{"type": "volume", "source": "keys", "target": "/etc/polis/read-jwks.json",
                             "read_only": True}]}, "polis-api.volumes"),
    ({"polis-api.volumes": [{"type": "bind", "source": "/tmp/elsewhere.json", "target": "/etc/polis/read-jwks.json",
                             "read_only": True}]}, "polis-api.volumes"),
    ({"polis-api.volumes": [{"type": "bind", "source": "/opt/polis/polis/polis-api-read-jwks.json",
                             "target": "/etc/polis/read-jwks.json", "read_only": True}] * 2}, "polis-api.volumes"),
    ({"polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE": "/etc/polis/read-jwks.json"},
     "polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE"),
])
def test_the_real_jq_names_exactly_the_signing_keys_wrong_settings(changes, named):
    proc = subprocess.run(["jq", "-r", _program("JWKS_SETTINGS_WRONG")], input=json.dumps(_jwks_composed(**changes)),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr


@pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq programs with the real jq")
@pytest.mark.parametrize("environment,named", [
    ({"JWKS_URI": "https://t.example.invalid/jwks", "AUTH_ISSUER": "i", "AUTH_AUDIENCE": "a"}, ""),
    ({"JWKS_URI": "https://t.example.invalid/jwks", "AUTH_ISSUER": "", "AUTH_AUDIENCE": "a"}, "AUTH_ISSUER"),
    ({"AUTH_ISSUER": "not-printed"}, "JWKS_URI AUTH_AUDIENCE"),
    ({}, "JWKS_URI AUTH_ISSUER AUTH_AUDIENCE"),
    (None, "JWKS_URI AUTH_ISSUER AUTH_AUDIENCE"),
])
def test_the_real_jq_names_exactly_the_empty_settings_the_signing_keys_need(environment, named):
    composed = {"services": {"polis-api": {"environment": environment}}}
    if environment is None:
        del composed["services"]["polis-api"]
    proc = subprocess.run(["jq", "-r", _early_program("JWKS_SETTINGS_MISSING")], input=json.dumps(composed),
                          text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout == named + "\n"
    assert "not-printed" not in proc.stdout + proc.stderr

API_READER = "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL"
BLOCS_READER = "POLIS_API_DELPHI_BLOCS_DATABASE_URL"
WORKER_READER = "POLIS_TOPIC_REPORT_READ_DATABASE_URL"
TEXT_KEY = "POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY"
SCOPE = "POLIS_JOBS_DERIVED_REPORT_ONLY"


@pytest.mark.parametrize("role", ["server", "delphi"])
@pytest.mark.parametrize("separate_web", [False, True])
def test_non_plain_settings_stop_before_service_changes(tmp_path, role, separate_web):
    previous = b"RUNNING_SETTING=yes\r\n"
    document = f"{TEXT_KEY}=example-first-line\nexample-second-line"
    if separate_web:
        web = tmp_path / "web-source.env"
        web.write_text(document)
        document = f"SERVER_ENV_FILE={web}"
    proc, log = _deploy(tmp_path, role, env_extra=document, previous_env=previous)
    assert proc.returncode != 0
    source = "separate web settings" if separate_web else "fetched settings"
    line = 2 if separate_web else 3  # The fetched settings fixture starts with PUBLIC_SERVICE_URL.
    assert proc.stderr == f"Refusing {source}\nline {line}: expected NAME=VALUE in column one\n"
    output = proc.stdout + proc.stderr + "\n".join(log)
    assert "example-first-line" not in output
    assert "example-second-line" not in output
    assert (tmp_path / "root/opt/polis/polis/.env").read_bytes() == previous
    assert not _compose(log)
    assert not _calls(log, "docker")
    assert not _calls(log, "systemctl")


def _report_model():
    services = {name: {"environment": {}} for name in
                ("server", "polis-api", "polis-api-shadow", "polis-api-shadow-reads", "delphi-derived-worker")}
    services["polis-api"]["environment"].update(READ_ONLY_DATABASE_URL="postgres://common@db.invalid/web",
                                                POLIS_API_DB_PASSWORD_FILE="/private/common-password")
    services["delphi-derived-worker"]["environment"]["QUEUE_DATABASE_URL"] = "postgres://queue@db.invalid/db"
    services["polis-api-shadow"]["environment"]["POLIS_API_POST_VOTES_DATABASE_URL"] = "postgres://voter@db.invalid/db"
    return json.dumps({"services": services})


@pytest.mark.parametrize("role", ["server", "delphi", "delphi-worker"])
def test_fresh_deployment_rebuilds_private_settings(tmp_path, role):
    document = (f"{API_READER}=postgres://published@replica.invalid/db\n"
                f"{WORKER_READER}=postgres://capture@replica.invalid/db\n"
                f"{TEXT_KEY}=generated-$literal\n{SCOPE}=1\n{WORKER_ON}")
    proc, log = _deploy(tmp_path, role, rust_api_routes="delphiTopicReport", env_extra=document,
                        worker_class="delphi" if role == "delphi-worker" else None,
                        fakes={"FAKE_REPORT_READS": "1", "FAKE_REPORT_JOBS": "true",
                               "FAKE_REPORT_MODEL": _report_model()})
    assert proc.returncode == 0, proc.stderr
    folder = tmp_path / "root/opt/polis/service-settings"
    assert folder.stat().st_mode & 0o777 == 0o700
    assert all(path.stat().st_mode & 0o777 == 0o600 for path in folder.iterdir())
    shared = (_box_dir(tmp_path) / ".env").read_text()
    assert all(key not in shared for key in (API_READER, WORKER_READER, TEXT_KEY, SCOPE))
    assert "replica.invalid" not in proc.stdout + proc.stderr + str(log)
    assert "$literal" not in proc.stdout + proc.stderr + str(log)
    if role == "server":
        assert "-f - up -d --no-deps --no-build --force-recreate polis-api" in _compose(log)
    elif role == "delphi":
        assert "-f - " + DERIVED_WORKER_UP in _compose(log)
        assert 'x-derived-report-only: &report_scope "1"' in (_box_dir(tmp_path) / "docker-compose.images.yml").read_text()
    else:
        assert _calls(log, "systemctl") == ["restart --no-block polis-jobs.service"]


@pytest.mark.parametrize("routes,reads,other", [
    ("pca2,delphiTopicReport", "0", "pca2"), ("pca2", "1", "pca2"),
    ("", "1", ""), ("delphiTopicReport", "1", ""), ("pca2,delphiTopicReport", "1", "pca2"),
])
def test_incomplete_report_settings_disable_only_the_report(tmp_path, routes, reads, other):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes,
                        fakes={"FAKE_REPORT_READS": reads, "FAKE_REPORT_MODEL": _report_model()})
    assert proc.returncode == 0, proc.stderr
    assert "disabling the report route" in proc.stderr
    assert UNCHANGED["server"][0] in _compose(log)
    assert ("up -d --no-deps --no-build --force-recreate polis-api" in _compose(log)) == bool(other)
    assert f"RUST_API_ROUTES='{other}'\nPOLIS_API_DELPHI_TOPIC_REPORT_READS=0" in (_box_dir(tmp_path) / ".env").read_text()


@pytest.mark.parametrize("connector_status", ["0", "1"])
def test_enabled_report_checks_its_connector_before_web_replacement(tmp_path, connector_status):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiTopicReport",
                        env_extra=f"{API_READER}=postgres://published@db/polis",
                        fakes={"FAKE_REPORT_READS": "1", "FAKE_REPORT_MODEL": _report_model(),
                               "FAKE_CONNECTOR_STATUS": connector_status})
    calls = _compose(log)
    check = "-f - run --rm --no-deps -T polis-api check-topic-report-reader"
    assert proc.returncode == 0, proc.stderr
    assert calls.index(check) < calls.index("--profile rust-api down")
    start = "up -d --no-deps --no-build --force-recreate polis-api"
    assert (("-f - " if connector_status == "0" else "") + start) in calls
    assert ("disabling the report route" in proc.stderr) == (connector_status != "0")
    assert "published@db" not in proc.stderr + proc.stdout + str(log)


def test_withdraw_report_and_keep_the_other_rust_route(tmp_path):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2")
    assert proc.returncode == 0, proc.stderr
    calls = _compose(log)
    assert "up -d --no-deps --no-build --force-recreate polis-api" in calls
    assert not any("check-topic-report-reader" in c or "check-blocs-reader" in c or "-f -" in c for c in calls)
    assert "disabling" not in proc.stderr

@pytest.mark.parametrize("role,reader,accepted", [
    ("server", "common", False), ("delphi", "common", False), ("delphi", "capture", True),
])
def test_only_a_distinct_report_reader_can_start(tmp_path, role, reader, accepted):
    web = role == "server"
    target = "polis-api" if web else "delphi-derived-worker"
    setting = "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL" if web else "POLIS_TOPIC_REPORT_READ_DATABASE_URL"
    fake = {"FAKE_REPORT_READS": "1", "FAKE_REPORT_JOBS": "true", "FAKE_REPORT_MODEL": _report_model()}
    proc, log = _deploy(tmp_path, role, rust_api_routes="pca2,delphiTopicReport" if web else "",
                        env_extra=f"{WORKER_ON}\n{setting}=postgres://{reader}@replica.invalid/report", fakes=fake)
    calls = _compose(log)
    assert proc.returncode == 0, proc.stderr
    assert any(c.startswith("-f - up -d") and target in c for c in calls) == accepted
    if web:
        assert UNCHANGED["server"][0] in calls
    assert "replica.invalid" not in proc.stdout + proc.stderr


@pytest.mark.parametrize("login", [None, "invalid", "common", "queue", "voter", "%70ublished", "capture"])
def test_unusable_blocs_login_withdraws_only_blocs(tmp_path, login):
    routes = "pca2,delphiBlocs,delphiTopicReport"
    settings = (f"{API_READER}=postgres://published@replica.invalid/db\n"
                f"{WORKER_READER}=postgres://capture@replica.invalid/db")
    if login:
        url = login if login == "invalid" else f"postgres://{login}@replica.invalid/db"
        settings += f"\n{BLOCS_READER}={url}"
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, env_extra=settings,
                        fakes={"FAKE_REPORT_READS": "1", "FAKE_BLOCS_READS": "1",
                               "FAKE_REPORT_MODEL": _report_model()})
    assert proc.returncode == 0, proc.stderr
    assert "disabling the blocs route" in proc.stderr
    assert "disabling the report route" not in proc.stderr
    assert UNCHANGED["server"][0] in _compose(log)
    env = (_box_dir(tmp_path) / ".env").read_text()
    assert "RUST_API_ROUTES='pca2,delphiTopicReport'\nPOLIS_API_DELPHI_BLOCS_READS=0" in env
    assert BLOCS_READER not in env
    assert json.loads((tmp_path / "api-start.json").read_text())["services"] == {
        "polis-api": {"environment": {API_READER: "postgres://published@replica.invalid/db"}}}
    assert "replica.invalid" not in proc.stdout + proc.stderr + str(log)


@pytest.mark.parametrize("report,report_check,blocs_check", [(False, "0", "0"), (True, "0", "0"),
                                                           (True, "1", "0"), (True, "0", "1")])
def test_selected_blocs_connector_and_service_credentials(tmp_path, report, report_check, blocs_check):
    routes = "pca2,delphiBlocs" + (",delphiTopicReport" if report else "")
    login = "postgres://blocs@replica.invalid/db"
    published = "postgres://published@replica.invalid/db"
    document = f"{BLOCS_READER}={login}" + (f"\n{API_READER}={published}" if report else "")
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, env_extra=document,
                        fakes={"FAKE_REPORT_READS": str(int(report)), "FAKE_BLOCS_READS": "1",
                               "FAKE_CONNECTOR_STATUS": report_check, "FAKE_BLOCS_CONNECTOR_STATUS": blocs_check,
                               "FAKE_REPORT_MODEL": _report_model()})
    assert proc.returncode == 0, proc.stderr
    private = tmp_path / "root/opt/polis/service-settings/polis-api.env"
    assert private.stat().st_mode & 0o777 == 0o600
    assert f"{BLOCS_READER}={login}" in private.read_text().splitlines()
    calls = _compose(log)
    assert calls.index("-f - run --rm --no-deps -T polis-api check-blocs-reader") < calls.index("--profile rust-api down")
    expected = {BLOCS_READER: login} if blocs_check == "0" else {}
    if report and report_check == "0":
        expected[API_READER] = published
    assert json.loads((tmp_path / "api-start.json").read_text()) == {"services": {"polis-api": {"environment": expected}}}
    shared = (_box_dir(tmp_path) / ".env").read_text()
    assert BLOCS_READER not in shared
    if blocs_check != "0":
        assert "RUST_API_ROUTES='pca2,delphiTopicReport'\nPOLIS_API_DELPHI_BLOCS_READS=0" in shared
    if report_check != "0":
        assert "RUST_API_ROUTES='pca2,delphiBlocs'\nPOLIS_API_DELPHI_TOPIC_REPORT_READS=0" in shared
    assert "replica.invalid" not in proc.stdout + proc.stderr + str(log)


def test_reader_merge_failure_keeps_the_report_and_starts_the_web_host(tmp_path):
    published = "postgres://published@replica.invalid/db"
    document = f"{API_READER}={published}\n{BLOCS_READER}=postgres://blocs@replica.invalid/db"
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2,delphiBlocs,delphiTopicReport", env_extra=document,
                        fakes={"FAKE_REPORT_READS": "1", "FAKE_BLOCS_READS": "1",
                               "FAKE_REPORT_MODEL": _report_model(), "FAKE_READER_MERGE_FAILURE": "1"})
    assert proc.returncode == 0, proc.stderr
    assert proc.stderr.count("disabling the blocs route") == 1
    assert "disabling the report route" not in proc.stderr
    assert "replica.invalid" not in proc.stdout + proc.stderr + str(log)
    assert UNCHANGED["server"][0] in _compose(log)
    shared = (_box_dir(tmp_path) / ".env").read_text()
    assert "RUST_API_ROUTES='pca2,delphiTopicReport'\nPOLIS_API_DELPHI_BLOCS_READS=0" in shared
    assert json.loads((tmp_path / "api-start.json").read_text()) == {
        "services": {"polis-api": {"environment": {API_READER: published}}}}


@pytest.mark.parametrize("routes,reads", [("pca2", "1"), ("pca2,delphiBlocs", "0")])
def test_mismatched_blocs_switch_withdraws_only_blocs(tmp_path, routes, reads):
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes={"FAKE_BLOCS_READS": reads})
    assert proc.returncode == 0, proc.stderr
    assert "RUST_API_ROUTES='pca2'\nPOLIS_API_DELPHI_BLOCS_READS=0" in (_box_dir(tmp_path) / ".env").read_text()
    assert "up -d --no-deps --no-build --force-recreate polis-api" in _compose(log)


# --- The live vote writer: what the main polis-api needs, only when it is on --
#
# The writer is built only when the env document sets POLIS_API_POST_VOTES=1.
# Then, and only then, the image override gives the main polis-api the
# writer's primary (interpolated by Compose from the box's own DATABASE_URL,
# as docker-compose.yml does for polis-api-shadow) and a bound on its
# priorities cache. With the switch anything else, the override is the one
# the hook wrote before the writer existed: polis-api's image and nothing more.

API_IMAGE_LINES = f"  polis-api:\n    image: {IMAGES['polis-api']}\n"
WRITERS_IMAGE_LINES = f"  polis-api-writers:\n    image: {IMAGES['polis-api']}\n"
WRITER_LINES = ("      - POLIS_API_POST_VOTES_DATABASE_URL=${DATABASE_URL:-}\n"
                "      - POLIS_API_WRITER_PRIORITIES_CACHE_BYTES=67108864\n")
COMMENT_WRITER_LINES = "      - POLIS_API_POST_COMMENTS_DATABASE_URL=${DATABASE_URL:-}\n      - POLIS_API_POST_COMMENTS_CONVERSATIONS=${POLIS_API_POST_COMMENTS_CONVERSATIONS:-}\n"
CHECK_CALL = re.compile(r"-f docker-compose\.yml -f docker-compose\.images\.yml -f \S+/network\.json (-f - )?run --rm --no-deps -T "
                        r"--name polis-vote-writer-check-[0-9]+ polis-api-writers --check-vote-writer")
# What the stand-in check writes to both of its streams, never printed.
CHECK_LOGIN = "postgres://writer:secret@db.invalid/polis"


def _service_block(override, name):
    """The override's lines for one service: its name line to the next service's."""
    lines = override.splitlines(keepends=True)
    start = lines.index(f"  {name}:\n")
    end = next((i for i in range(start + 1, len(lines)) if re.match(r"  \S", lines[i])), len(lines))
    return "".join(lines[start:end])


def _plan_calls(log, writer="VOTES"):
    """Find the jq program by its writer switch, independent of shared definitions."""
    calls = []
    for i, line in enumerate(log):
        if line.startswith("jq -r def switch:"):
            for continuation in log[i + 1:]:
                if not continuation.startswith(" "):
                    break
                if f"($e.POLIS_API_POST_{writer} | switch) as $writer" in continuation:
                    calls.append(i)
                    break
    return calls


def _check_calls(log):
    return [c for c in _calls(log, "docker-compose") if "--check-vote-writer" in c]


def _replaced_nothing(log):
    """No web service was stopped, removed, created or started: the running
    revision is in place. Only the check's own container may be removed."""
    for call in _compose(log):
        words = call.split()
        assert not {"down", "up", "stop", "rm", "restart", "kill", "start", "create"} & set(words), call
    for call in _calls(log, "docker"):
        assert call.split(" ", 1)[0] not in ("stop", "kill", "restart", "start"), call
        if call.startswith("rm"):
            assert call == f"rm -f {1:064x}", call


def _writer_deploy(tmp_path, routes="pca2,postVotes", switch="1", writer_env=None, **kw):
    fakes = dict(kw.pop("fakes", {}))
    if switch is not None:
        fakes["FAKE_POST_VOTES_SWITCH"] = switch
    return _deploy(tmp_path, "server", rust_api_routes=routes, writer_env=writer_env, fakes=fakes, **kw)


@pytest.mark.parametrize("switch", [None, "", "0"])
@pytest.mark.parametrize("routes", ["", "pca2", "pca2,votesShadow,commentsShadow"])
def test_with_the_vote_writer_off_the_main_api_override_is_as_it_was(tmp_path, switch, routes):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=switch)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert _service_block(override, "polis-api") == API_IMAGE_LINES
    assert "POLIS_API_POST_VOTES_DATABASE_URL" not in override
    assert "POLIS_API_WRITER_PRIORITIES_CACHE_BYTES" not in override
    # Off, the candidate image is never run for the writer.
    assert _check_calls(log) == []
    assert "vote writer" not in (proc.stdout + proc.stderr).lower()


# A switch the main polis-api would refuse at startup (observe is the shadow
# role's; anything but unset, empty, 0 or 1 is malformed, a 1 with line feeds
# included) refuses the deploy before anything is pulled, migrated, stopped or
# replaced, whether or not postVotes is selected; the value is never printed.
@pytest.mark.parametrize("switch", ["observe", "true", "yes", " 1", "1 ", "01", "1\n", "1\n\n", "1\n\n\n",
                                    "\n1", "1\r\n"])
@pytest.mark.parametrize("routes", ["pca2,postVotes", "pca2"])
def test_a_malformed_vote_writer_switch_refuses_the_deploy(tmp_path, switch, routes):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=switch)
    assert proc.returncode != 0
    assert "The vote writer's setting POLIS_API_POST_VOTES is malformed" in proc.stderr
    _replaced_nothing(log)
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]
    assert _check_calls(log) == []


# The route and the switch go together: postVotes selected with the writer off
# would send every vote to a process that hands it back; the writer on with
# postVotes not selected would build a writer nginx sends nothing, the case
# with no other route at all included.
@pytest.mark.parametrize("routes,switch", [("postVotes", None), ("pca2,postVotes", ""), (" postVotes ", "0"),
                                           ("postVotes,votesRead", None)])
def test_the_route_without_the_switch_refuses_the_deploy(tmp_path, routes, switch):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=switch)
    assert proc.returncode != 0
    assert "postVotes is selected in RUST_API_ROUTES but POLIS_API_POST_VOTES is not 1" in proc.stderr
    _replaced_nothing(log)
    assert _check_calls(log) == []


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "pca2,commentsShadow", "postVotesX", "PostVotes"])
def test_the_switch_without_the_route_refuses_the_deploy(tmp_path, routes):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch="1")
    assert proc.returncode != 0
    assert "POLIS_API_POST_VOTES is 1 but postVotes is not selected in RUST_API_ROUTES" in proc.stderr
    _replaced_nothing(log)
    assert _check_calls(log) == []
    assert "POLIS_API_POST_VOTES_DATABASE_URL" not in str(log)


# The conversation list, by the writer's own rules: exact, case-sensitive codes
# of 1 to 100 ASCII letters and digits, separated by commas, each named once;
# unset or empty is no conversation and valid. The former hyphenated selector
# is refused alone and in any position.
BAD_LISTS = ["all-conversations", "all-conversations,2demo1", "2demo1,all-conversations",
             "2demo1,all-conversations,7sample", "2demo1,2demo1", "2demo1,", ",2demo1", "2demo1,,7sample",
             ",", "2demo1 ", " 2demo1", "2demo1, 7sample", "2demo1\n", "2de\nmo1", "2de-mo1", "2demo\xe91",
             "x" * 101, "\t"]


@pytest.mark.parametrize("value", BAD_LISTS)
def test_a_malformed_conversation_list_refuses_the_deploy(tmp_path, value):
    proc, log = _writer_deploy(tmp_path, writer_env={"POLIS_API_POST_VOTES_CONVERSATIONS": value})
    assert proc.returncode != 0
    assert "The vote writer's setting POLIS_API_POST_VOTES_CONVERSATIONS is malformed" in proc.stderr
    _replaced_nothing(log)
    assert _check_calls(log) == []
    for code in ("2demo1", "7sample", "all-conversations"):
        assert code not in proc.stdout + proc.stderr


@pytest.mark.parametrize("value", [None, "", "2demo1", "2demo1,7sample", "7sample,2demo1", "2Demo1,2demo1", "x" * 100])
def test_a_valid_conversation_list_is_checked_by_the_candidate_image(tmp_path, value):
    writer_env = {} if value is None else {"POLIS_API_POST_VOTES_CONVERSATIONS": value}
    proc, log = _writer_deploy(tmp_path, writer_env=writer_env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert len(_check_calls(log)) == 1
    if value:
        assert value not in proc.stdout + proc.stderr + "".join(_check_calls(log))


# Its further switches, by the same rules, and what each requires whenever
# the vote writer is selected in RUST_API_ROUTES or composed on.
@pytest.mark.parametrize("writer_env,switch,routes,name", [
    ({"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "true"}, "1", "postVotes", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"),
    ({"POLIS_API_POST_VOTES_FIRST_CONTACT": "yes"}, "1", "postVotes", "POLIS_API_POST_VOTES_FIRST_CONTACT"),
    ({"POLIS_API_POST_VOTES_WAIT": "1 "}, "1", "postVotes", "POLIS_API_POST_VOTES_WAIT"),
    ({"POLIS_API_POST_VOTES_WAIT": "on"}, None, "postVotes", "POLIS_API_POST_VOTES_WAIT"),
    ({"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1"}, None, "postVotes", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"),
    ({"POLIS_API_POST_VOTES_WAIT": "1"}, "0", "postVotes", "POLIS_API_POST_VOTES_WAIT"),
    ({"POLIS_API_POST_VOTES_FIRST_CONTACT": "1"}, "0", "postVotes", "POLIS_API_POST_VOTES_FIRST_CONTACT"),
    ({"POLIS_API_POST_VOTES_WAIT": "on"}, "1", "pca2", "POLIS_API_POST_VOTES_WAIT"),
    ({"POLIS_API_POST_VOTES_FIRST_CONTACT": "1"}, "1", "postVotes", "POLIS_API_POST_VOTES_FIRST_CONTACT"),
    ({"POLIS_API_POST_VOTES_FIRST_CONTACT": "1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "0"}, "1", "postVotes",
     "POLIS_API_POST_VOTES_FIRST_CONTACT"),
    ({"POLIS_API_ROLE": "shadow"}, "1", "postVotes", "POLIS_API_ROLE"),
    ({"POLIS_API_ROLE": "Main"}, "1", "postVotes", "POLIS_API_ROLE"),
])
def test_a_further_switch_the_writer_refuses_refuses_the_deploy(tmp_path, writer_env, switch, routes, name):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=switch, writer_env=writer_env)
    assert proc.returncode != 0
    assert f"The vote writer's setting {name} is malformed or lacks what it requires" in proc.stderr
    _replaced_nothing(log)
    assert _check_calls(log) == []


# With the vote writer off (unset, empty or 0) and postVotes not selected, a
# leftover or malformed writer sub-switch never refuses the deploy (including a
# Node-only box with POLIS_API_START=0 and empty RUST_API_ROUTES).
@pytest.mark.parametrize("routes", ["", "pca2"])
@pytest.mark.parametrize("switch", [None, "", "0"])
@pytest.mark.parametrize("writer_env", [
    {"POLIS_API_POST_VOTES_WAIT": "1"},
    {"POLIS_API_POST_VOTES_WAIT": "on"},
    {"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1"},
    {"POLIS_API_POST_VOTES_FIRST_CONTACT": "1"},
])
def test_dangling_writer_subswitches_proceed_when_writer_is_off(tmp_path, routes, switch, writer_env):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=switch, writer_env=writer_env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _service_block(_override(tmp_path), "polis-api") == API_IMAGE_LINES
    assert _check_calls(log) == []
    assert "--profile rust-api down" in _compose(log)
    assert "up -d server nginx-proxy client-participation-alpha --no-build --force-recreate" in _compose(log)


@pytest.mark.parametrize("writer_env", [
    {"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1", "POLIS_API_POST_VOTES_FIRST_CONTACT": "1",
     "POLIS_API_POST_VOTES_WAIT": "1", "POLIS_API_ROLE": "main"},
    {"POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "0", "POLIS_API_POST_VOTES_FIRST_CONTACT": "",
     "POLIS_API_POST_VOTES_WAIT": "0", "POLIS_API_ROLE": ""},
])
def test_valid_further_switches_go_on_to_the_check(tmp_path, writer_env):
    proc, log = _writer_deploy(tmp_path, writer_env=writer_env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert len(_check_calls(log)) == 1


@pytest.mark.parametrize("routes", ["pca2,postVotes", "postVotes", "pca2,postVotes,commentsShadow"])
def test_with_the_vote_writer_on_the_writers_service_gets_its_primary_and_cache_bound(tmp_path, routes):
    proc, log = _writer_deploy(tmp_path, routes=routes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert _service_block(override, "polis-api") == API_IMAGE_LINES
    assert _service_block(override, "polis-api-writers") == WRITERS_IMAGE_LINES + "    environment:\n" + WRITER_LINES
    # For polis-api-writers alone: polis-api and polis-api-shadow stay untouched.
    assert override.count("POLIS_API_POST_VOTES_DATABASE_URL") == 1
    assert override.count("POLIS_API_WRITER_PRIORITIES_CACHE_BYTES") == 1
    assert "POLIS_API_POST_VOTES" not in _service_block(override, "polis-api")
    assert "POLIS_API_POST_VOTES" not in _service_block(override, "polis-api-shadow")
    # The file names the interpolation, never an address: Compose resolves it.
    assert "postgres://" not in override
    # Read from the new revision's composed settings before anything is
    # pulled, then from the final composed model before anything is replaced.
    plans = _plan_calls(log)
    assert len(plans) == 2
    assert plans[0] < log.index(f"docker pull {IMAGES['migrate']}")
    assert WRITERS_UP in _compose(log)
    assert "postgres://" not in proc.stdout + proc.stderr


def test_with_the_vote_writer_and_the_signing_keys_on_the_main_api_keeps_keys_only(tmp_path):
    proc, log = _writer_deploy(tmp_path, routes="pca2,postVotes,delphiEntitlements",
                               jwks_switches_on="POLIS_API_DELPHI_ENTITLEMENT_WRITES")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    main_block = _service_block(_override(tmp_path), "polis-api")
    writers_block = _service_block(_override(tmp_path), "polis-api-writers")
    assert main_block == API_IMAGE_LINES + JWKS_MOUNT_LINES
    assert writers_block == WRITERS_IMAGE_LINES + "    environment:\n" + WRITER_LINES
    assert main_block.count("environment:") == 1
    assert writers_block.count("environment:") == 1


def test_the_delphi_box_override_never_names_the_vote_writer(tmp_path):
    proc, log = _deploy(tmp_path, "delphi", fakes={"FAKE_POST_VOTES_SWITCH": "1"})
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert "polis-api" not in override
    assert _plan_calls(log) == []
    assert _check_calls(log) == []


# --- The candidate image's vote writer check, before anything is replaced ---
#
# With the writer on, the pulled polis-api image is run once as
# polis-api --check-vote-writer, with the files the main polis-api starts with,
# after everything else the deploy checks and before the web stack is stopped.
# Its answer "ok" lets the deploy go on; a refusal (exit 3), another answer, a
# failure to run, or no answer within the hook's bound refuses the deploy with
# the running revision in place. Only fixed text reaches the deploy log.

def test_the_check_runs_once_before_the_web_stack_is_stopped(tmp_path):
    proc, log = _writer_deploy(tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    (check,) = _check_calls(log)
    assert CHECK_CALL.fullmatch(check), check
    name = check.split("--name ")[1].split()[0]
    model = json.loads((tmp_path / "probe-model.json").read_text())
    assert model["services"]["polis-api-writers"] == {"image": IMAGES["polis-api"], "labels": {"org.pol.is.writer-check-owner": name}}
    assert model["networks"] == {"polis-net": {"name": "polis_polis-net", "external": True}}
    down = log.index(f"docker-compose {COMPOSE_FILES}--profile rust-api down")
    assert log.index(f"docker-compose {check}") < down
    assert log.index("docker run --rm --network host --env-file .env polis-migrate:deploy deploy") < log.index(
        f"docker-compose {check}")
    assert "vote writer check: ok" in proc.stdout
    assert CHECK_LOGIN not in proc.stdout + proc.stderr
    assert "up -d --no-deps --no-build --force-recreate polis-api" in _compose(log)


def test_the_check_is_given_the_report_override_polis_api_starts_with(tmp_path):
    published = "postgres://published@replica.invalid/db"
    proc, log = _writer_deploy(tmp_path, routes="pca2,delphiTopicReport,postVotes",
                               env_extra=f"{API_READER}={published}",
                               fakes={"FAKE_REPORT_READS": "1", "FAKE_REPORT_MODEL": _report_model()})
    assert proc.returncode == 0, proc.stdout + proc.stderr
    (check,) = _check_calls(log)
    assert " -f - run " in check
    assert (tmp_path / "api-check.json").read_text() == (tmp_path / "api-start.json").read_text()
    assert "replica.invalid" not in proc.stdout + proc.stderr


@pytest.mark.parametrize("answer,status,shown", [
    # A missing signing key, as the check names it.
    ("vote writer check: refused: JWT_PRIVATE_KEY", "3", "JWT_PRIVATE_KEY"),
    # A database that refuses the writer's login, or a right, by pool.
    ("vote writer check: refused: append", "3", "append"),
    ("vote writer check: refused: now_as_millis()", "3", "now_as_millis()"),
    ("vote writer check: refused: deadline", "3", "deadline"),
    # Unexpected image output also stays out of both deploy streams.
    ("vote writer check: refused: FakeMarker123", "3", "FakeMarker123"),
    ("vote writer check: refused: fake.host.invalid", "3", "fake.host.invalid"),
    (f"vote writer check: refused: {CHECK_LOGIN}", "3", CHECK_LOGIN),
    ("vote writer check: refused: ", "3", None),
])
def test_a_refusal_by_the_check_refuses_the_deploy(tmp_path, answer, status, shown):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_VOTE_WRITER_CHECK_OUT": answer,
                                                "FAKE_VOTE_WRITER_CHECK_STATUS": status})
    assert proc.returncode != 0
    assert proc.stderr.splitlines().count("The vote writer check refused; refusing service replacement") == 1
    if shown:
        assert shown not in proc.stdout and shown not in proc.stderr
    assert len(_check_calls(log)) == 1
    _replaced_nothing(log)
    assert CHECK_LOGIN not in proc.stdout + proc.stderr


@pytest.mark.parametrize("answer,status,message", [
    ("vote writer check: off\nvote writer check: ok", "0", "did not answer ok"),
    ("x" * 8192 + "\nvote writer check: ok", "0", "did not answer ok"),
    ("vote writer check: off", "0", "did not answer ok"),
    ("vote writer check: ok please", "0", "did not answer ok"),
    ("", "0", "did not answer ok"),
    ("vote writer check: ok", "1", "could not run"),
    ("vote writer check: ok", "125", "could not run"),
    ("vote writer check: refused: append", "2", "could not run"),
])
def test_any_other_answer_refuses_the_deploy(tmp_path, answer, status, message):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_VOTE_WRITER_CHECK_OUT": answer,
                                                "FAKE_VOTE_WRITER_CHECK_STATUS": status})
    assert proc.returncode != 0
    assert f"The vote writer check {message}; refusing service replacement" in proc.stderr
    _replaced_nothing(log)
    assert CHECK_LOGIN not in proc.stdout + proc.stderr


def test_a_check_that_never_ends_refuses_the_deploy_within_its_bound(tmp_path):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_VOTE_WRITER_CHECK_HANG": "1"},
                               hook_rules=[("VOTE_WRITER_CHECK_SECONDS=60", "VOTE_WRITER_CHECK_SECONDS=1", 1)])
    assert proc.returncode != 0
    assert "The vote writer check did not end within 1 seconds; refusing service replacement" in proc.stderr
    (check,) = _check_calls(log)
    name = check.split("--name ")[1].split()[0]
    # Its container is removed; nothing else is.
    calls = _calls(log, "docker")
    assert f"rm -f {1:064x}" in calls
    assert any(f"name=^/{name}$" in c for c in calls)
    _replaced_nothing(log)
    assert CHECK_LOGIN not in proc.stdout + proc.stderr


def test_a_model_that_changes_after_the_plan_refuses_the_deploy(tmp_path):
    # The final composed model plans differently from the env document read
    # first (here: the second read sees the switch off).
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_FINAL_SWITCH": "0", "FAKE_FINAL_ROUTES": ""})
    assert proc.returncode != 0
    assert "The vote writer's composed settings are not the ones the env document gave" in proc.stderr
    _replaced_nothing(log)
    assert _check_calls(log) == []


@pytest.mark.parametrize("routes,nginx_env", [
    ("postVotes\r", None),
    ("postVotes,unknownRoute", None),
    ("postVotes,votesShadows", None),
    ("postVotes", {"RUST_API_UPSTREAM": "bad upstream"}),
    ("postVotes", {"RUST_API_RESOLVER": "bad;resolver"}),
])
def test_the_candidate_renderer_must_accept_every_route(tmp_path, routes, nginx_env):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch="1", nginx_env=nginx_env)
    _replaced_nothing(log)
    assert proc.returncode != 0
    assert "RUST_API_ROUTES failed the candidate nginx render; refusing service replacement" in proc.stderr
    assert "Selection rejected" not in proc.stderr and "unknownRoute" not in proc.stdout + proc.stderr
    assert len(_check_calls(log)) == 1


@pytest.mark.parametrize("routes,nginx_env", [
    ("pca2,unknownRoute", None),
    ("robots,about", None),
    ("pca2", {"RUST_API_UPSTREAM": "bad upstream"}),
    ("pca2", {"RUST_API_RESOLVER": "bad;resolver"}),
])
def test_writer_off_proceeds_on_unknown_route_or_bad_nginx_settings(tmp_path, routes, nginx_env):
    # With the writer off, the hook does not refuse invalid routes, upstreams
    # or resolvers: nginx falls back to Node at startup by its own invariant.
    proc, log = _writer_deploy(tmp_path, routes=routes, switch="0", nginx_env=nginx_env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _service_block(_override(tmp_path), "polis-api") == API_IMAGE_LINES
    assert _check_calls(log) == []
    assert "--profile rust-api down" in _compose(log)
    assert "up -d server nginx-proxy client-participation-alpha --no-build --force-recreate" in _compose(log)


def test_the_rendered_writer_location_must_match_the_plan(tmp_path):
    proc, log = _writer_deploy(tmp_path, routes="postVotes", switch="1",
                               fakes={"FAKE_ALTER_LOCATION": "1"})
    _replaced_nothing(log)
    assert proc.returncode != 0
    assert "RUST_API_ROUTES failed the candidate nginx render" in proc.stderr


@pytest.mark.parametrize("final", ["postVotes,unknownRoute", "postVotes,votesShadow"])
def test_invalid_routes_in_only_the_final_model_refuse_replacement(tmp_path, final):
    proc, log = _writer_deploy(tmp_path, routes="postVotes", fakes={"FAKE_FINAL_ROUTES": final})
    _replaced_nothing(log)
    assert proc.returncode != 0
    assert "RUST_API_ROUTES failed the candidate nginx render" in proc.stderr
    assert "unknownRoute" not in proc.stdout + proc.stderr
    assert len(_check_calls(log)) == 1


def test_the_probe_image_must_be_the_pulled_digest(tmp_path):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_FINAL_IMAGE": "example.invalid/other:latest"})
    _replaced_nothing(log)
    assert proc.returncode != 0
    assert "require the pulled image" in proc.stderr
    assert not _check_calls(log)


def test_only_a_selected_writer_requires_a_capable_image(tmp_path):
    # A truly dormant malformed switch is still refused before any replacement.
    dormant = tmp_path / "dormant"
    dormant.mkdir()
    proc, log = _writer_deploy(dormant, routes="", switch="bad")
    assert proc.returncode != 0
    _replaced_nothing(log)
    older = {"FAKE_CAPABLE": "false"}
    selected = tmp_path / "selected"
    selected.mkdir()
    proc, log = _writer_deploy(selected, fakes=older)
    _replaced_nothing(log)
    assert proc.returncode != 0
    assert "RUST_API_ROUTES and POLIS_API_POST_VOTES require a check-capable image" in proc.stderr
    assert any(c.startswith("image inspect ") and c.endswith(IMAGES["polis-api"]) for c in _calls(log, "docker"))
    assert not _check_calls(log)
    withdrawn = tmp_path / "withdrawn"
    withdrawn.mkdir()
    proc, log = _writer_deploy(withdrawn, routes="votesShadow", switch=None, fakes=older)
    assert proc.returncode == 0
    assert not any(c.startswith("image inspect ") for c in _calls(log, "docker"))
    assert not _check_calls(log)
    assert "--profile rust-api down" in _compose(log)


@pytest.mark.parametrize("network", ["fresh", "existing"])
@pytest.mark.parametrize("failure", ["interruption", "timeout", "fail", "hang"])
def test_an_abnormal_probe_cleans_only_its_own_resources(tmp_path, network, failure):
    fakes = {"FAKE_PROJECT_NET": network, "FAKE_VOTE_WRITER_CHECK_STATUS": "2"}
    if failure == "interruption":
        fakes["FAKE_INTERRUPT"] = "1"
    elif failure == "timeout":
        fakes["FAKE_VOTE_WRITER_CHECK_HANG"] = "1"
    else:
        fakes["FAKE_REMOVAL"] = failure
    rules = [("VOTE_WRITER_CHECK_SECONDS=60", "VOTE_WRITER_CHECK_SECONDS=1", 1)] if failure == "timeout" else []
    proc, log = _writer_deploy(tmp_path, fakes=fakes, hook_rules=rules)
    _replaced_nothing(log)
    assert proc.returncode != 0
    if failure == "interruption":
        assert "The vote writer check was interrupted; refusing service replacement" in proc.stderr
    (check,) = _check_calls(log)
    name = check.split("--name ")[1].split()[0]
    calls = _calls(log, "docker")
    remove = calls.index(f"rm -f {1:064x}")
    assert any(c.startswith("ps ") and f"name=^/{name}$" in c for c in calls[remove + 1:])
    if failure in ("fail", "hang"):
        assert "Could not verify vote writer check cleanup; refusing service replacement" in proc.stderr
    else:
        assert not (tmp_path / "probe").exists()
    removed_networks = [c for c in calls if c.startswith("network rm")]
    assert removed_networks == (["network rm " + BRIDGE_ID] if network == "fresh" else [])
    assert (tmp_path / "owned-net").exists() == (network == "fresh" and failure in ("fail", "hang"))


BRIDGE_ID = "abc123" + "0" * 58
CLEANUP_REFUSAL = "Could not verify vote writer check cleanup; refusing service replacement"
SHORT_DEADLINE = [("VOTE_WRITER_CHECK_SECONDS=60", "VOTE_WRITER_CHECK_SECONDS=2", 1)]


@pytest.mark.parametrize("routes", ["", "pca2", "votesShadow,commentsShadow"])
def test_writer_off_replaces_web_when_the_render_container_is_unavailable(tmp_path, routes):
    proc, log = _writer_deploy(tmp_path, routes=routes, switch=None, fakes={"FAKE_RENDER_UNAVAILABLE": "1"})
    assert proc.returncode == 0
    assert not _check_calls(log)
    assert not any(c.startswith("image inspect ") for c in _calls(log, "docker"))
    assert "--profile rust-api down" in _compose(log)
    assert "up -d server nginx-proxy client-participation-alpha --no-build --force-recreate" in _compose(log)


def test_fresh_bridge_cleanup_preserves_a_network_named_after_its_id_prefix(tmp_path):
    other = tmp_path / BRIDGE_ID[:12]
    other.touch()
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_PROJECT_NET": "fresh"})
    assert proc.returncode == 0
    assert other.exists() and not (tmp_path / "owned-net").exists()
    calls = _calls(log, "docker")
    remove = calls.index("network rm " + BRIDGE_ID)
    name = (tmp_path / "net-name").read_text().strip()
    lookups = [i for i, c in enumerate(calls) if c.startswith("network ls ") and
               all(arg in c.split() for arg in ("--no-trunc", f"name=^{name}$", f"label=org.pol.is.writer-check-owner={name}"))]
    assert any(i < remove for i in lookups) and any(i > remove for i in lookups)


@pytest.mark.parametrize("reply", ["short", "ambiguous", "changed"])
def test_unverified_bridge_id_refuses_without_any_network_removal(tmp_path, reply):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_PROJECT_NET": "fresh", "FAKE_BRIDGE_LIST": reply})
    assert proc.returncode != 0 and CLEANUP_REFUSAL in proc.stderr.splitlines()
    calls = _calls(log, "docker")
    assert not any(c.startswith("network rm ") for c in calls)
    name = (tmp_path / "net-name").read_text().strip()
    assert any(c.startswith("network ls ") and "--no-trunc" in c.split() and
               f"name=^{name}$" in c.split() and f"label=org.pol.is.writer-check-owner={name}" in c.split()
               for c in calls)
    _replaced_nothing(log)


def test_a_bridge_still_present_after_removal_refuses_replacement(tmp_path):
    proc, log = _writer_deploy(tmp_path, fakes={"FAKE_PROJECT_NET": "fresh", "FAKE_KEEP_BRIDGE": "1"})
    assert proc.returncode != 0 and CLEANUP_REFUSAL in proc.stderr.splitlines()
    _replaced_nothing(log)


@pytest.mark.parametrize("resource", ["container", "bridge"])
@pytest.mark.parametrize("visibility", ["delayed", "unknown"])
def test_canceled_create_needs_a_reconciled_daemon_result(tmp_path, resource, visibility):
    proc, log = _writer_deploy(tmp_path, hook_rules=SHORT_DEADLINE, fakes={
        "FAKE_PROJECT_NET": "fresh" if resource == "bridge" else "existing",
        "FAKE_PENDING": resource, "FAKE_VISIBILITY": visibility})
    assert proc.returncode != 0
    _replaced_nothing(log)
    if visibility == "delayed":
        assert "The vote writer check was interrupted; refusing service replacement" in proc.stderr.splitlines()
        command = f"rm -f {1:064x}" if resource == "container" else "network rm " + BRIDGE_ID
        assert command in _calls(log, "docker")
        assert not any((tmp_path / marker).exists() for marker in ("probe", "owned-net", "create-pending"))
    else:
        assert CLEANUP_REFUSAL in proc.stderr.splitlines()
        assert not any(c.startswith(("rm -f ", "network rm ")) for c in _calls(log, "docker"))


@pytest.mark.parametrize("visibility", ["delayed", "unknown"])
def test_client_error_after_container_submission(tmp_path, visibility):
    proc, log = _writer_deploy(tmp_path, hook_rules=SHORT_DEADLINE, fakes={
        "FAKE_PROJECT_NET": "existing", "FAKE_PENDING": "container",
        "FAKE_CLIENT_LOST_RESULT": "1", "FAKE_VISIBILITY": visibility})
    assert proc.returncode != 0
    _replaced_nothing(log)
    (check,) = _check_calls(log)
    name = check.split("--name ")[1].split()[0]
    lookup = f"ps -aq --no-trunc --filter name=^/{name}$ --filter label=org.pol.is.writer-check-owner={name}"
    calls = _calls(log, "docker")
    assert not any(c.startswith("network rm ") for c in calls)
    if visibility == "delayed":
        assert proc.stderr.splitlines() == ["The vote writer check could not run; refusing service replacement"]
        remove = calls.index(f"rm -f {1:064x}")
        assert calls[:remove].count(lookup) >= 2 and lookup in calls[remove + 1:]
        assert not any((tmp_path / marker).exists() for marker in ("probe", "create-pending"))
    else:
        assert proc.stderr.splitlines() == [CLEANUP_REFUSAL]
        assert calls.count(lookup) >= 2 and (tmp_path / "create-pending").exists()
        assert not any(c.startswith("rm -f ") for c in calls)


def test_hanging_cleanup_shares_the_probe_deadline(tmp_path):
    proc, log = _writer_deploy(tmp_path, hook_rules=SHORT_DEADLINE, fakes={
        "FAKE_TIME_CHECK": "1", "FAKE_VOTE_WRITER_CHECK_HANG": "1", "FAKE_REMOVAL": "hang"})
    elapsed = time.monotonic() - float((tmp_path / "start").read_text())
    with pytest.raises(ProcessLookupError):
        os.kill(int((tmp_path / "removing.pid").read_text()), 0)
    assert elapsed < 2.5  # Includes the shell's exit and harness collection.
    assert proc.returncode != 0 and CLEANUP_REFUSAL in proc.stderr.splitlines()
    _replaced_nothing(log)


def test_term_as_the_hook_restores_its_traps_refuses_replacement(tmp_path):
    restore = "trap - HUP INT TERM"
    proc, log = _writer_deploy(tmp_path, hook_rules=[(restore, 'kill -TERM "$$"\n  ' + restore, 1)])
    assert proc.returncode != 0
    _replaced_nothing(log)


def test_invalid_probe_arguments_have_a_fixed_diagnostic(tmp_path):
    proc, log = _writer_deploy(tmp_path, hook_rules=[
        ("VOTE_WRITER_CHECK_SECONDS=60", "VOTE_WRITER_CHECK_SECONDS=invalid", 1)])
    assert proc.returncode != 0 and proc.stderr.splitlines() == ["Invalid vote writer check arguments"]
    _replaced_nothing(log)


# --- The hook's own output names no secret identifier and no database host ---
SENTINEL = "zz-sentinel-7f3a"


@pytest.mark.parametrize("failure", [None, "db-secret", "migration"])
def test_the_hook_prints_no_secret_identifier_or_database_host(tmp_path, failure):
    fakes = {"FAKE_SSM_VALUE": SENTINEL}
    kw = {}
    if failure == "db-secret":
        fakes["FAKE_DB_SECRET_EMPTY"] = "1"
    if failure == "migration":
        kw["migration_failure"] = "run"
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2", fakes=fakes, **kw)
    assert (proc.returncode == 0) == (failure is None), proc.stdout + proc.stderr
    if failure:
        _replaced_nothing(log)
    assert SENTINEL not in proc.stdout
    assert SENTINEL not in proc.stderr
    if failure == "db-secret":
        assert "Could not retrieve DB Secret" in proc.stdout


# --- Writers' service off-state and comment writer plan (after_install.sh) ---

@pytest.mark.parametrize("vote_switch", [None, "", "0"])
@pytest.mark.parametrize("comment_switch", [None, "", "0"])
@pytest.mark.parametrize("routes", ["", "pca2", "pca2,votesShadow,commentsShadow"])
def test_both_writers_off_omits_writers_service_from_override_and_startup(
    tmp_path, vote_switch, comment_switch, routes
):
    fakes = {}
    if vote_switch is not None:
        fakes["FAKE_POST_VOTES_SWITCH"] = vote_switch
    if comment_switch is not None:
        fakes["FAKE_POST_COMMENTS_SWITCH"] = comment_switch
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=fakes)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert "polis-api-writers:" not in override
    assert "POLIS_API_POST_VOTES_DATABASE_URL" not in override
    assert "POLIS_API_POST_COMMENTS_DATABASE_URL" not in override
    assert "POLIS_API_WRITER_PRIORITIES_CACHE_BYTES" not in override
    assert WRITERS_UP not in _compose(log)
    assert _check_calls(log) == []
    assert len(_plan_calls(log, "COMMENTS")) == 2


@pytest.mark.parametrize("switch", ["observe", "true", "yes", " 1", "1 ", "01", "1\n"])
@pytest.mark.parametrize("routes", ["pca2,postComments", "pca2"])
def test_a_malformed_comment_writer_switch_refuses_before_replacement(tmp_path, switch, routes):
    proc, log = _deploy(
        tmp_path, "server", rust_api_routes=routes,
        fakes={"FAKE_POST_COMMENTS_SWITCH": switch},
    )
    assert proc.returncode != 0
    assert "The comment writer's setting POLIS_API_POST_COMMENTS is malformed" in proc.stderr
    _replaced_nothing(log)
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]


@pytest.mark.parametrize("value", BAD_LISTS)
def test_a_malformed_comment_list_refuses_before_pull(tmp_path, value):
    proc, log = _deploy(
        tmp_path, "server", rust_api_routes="postComments",
        writer_env={"POLIS_API_POST_COMMENTS": "1", "POLIS_API_POST_COMMENTS_CONVERSATIONS": value},
    )
    assert proc.returncode != 0
    assert "The comment writer's setting POLIS_API_POST_COMMENTS_CONVERSATIONS is malformed" in proc.stderr
    _replaced_nothing(log)
    assert not [c for c in _calls(log, "docker") if c.startswith(("pull", "run"))]
    for code in ("2demo1", "7sample", "all-conversations"):
        assert code not in proc.stdout + proc.stderr


@pytest.mark.parametrize("routes,switch", [
    ("postComments", None), ("pca2,postComments", ""), (" postComments ", "0"),
])
def test_post_comments_route_without_switch_refuses_before_replacement(tmp_path, routes, switch):
    fakes = {} if switch is None else {"FAKE_POST_COMMENTS_SWITCH": switch}
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, fakes=fakes)
    assert proc.returncode != 0
    assert "postComments is selected in RUST_API_ROUTES but POLIS_API_POST_COMMENTS is not 1" in proc.stderr
    _replaced_nothing(log)


@pytest.mark.parametrize("routes", ["", " , ", "pca2", "pca2,votesShadow", "postCommentsX", "PostComments"])
def test_post_comments_switch_without_route_refuses_before_replacement(tmp_path, routes):
    proc, log = _deploy(
        tmp_path, "server", rust_api_routes=routes,
        fakes={"FAKE_POST_COMMENTS_SWITCH": "1"},
    )
    assert proc.returncode != 0
    assert "POLIS_API_POST_COMMENTS is 1 but postComments is not selected in RUST_API_ROUTES" in proc.stderr
    _replaced_nothing(log)
    assert "POLIS_API_POST_COMMENTS_DATABASE_URL" not in str(log)


@pytest.mark.parametrize("main_env,expected", [
    ({"POLIS_API_POST_VOTES": "1"}, "The vote writer's setting POLIS_API_POST_VOTES is malformed"),
    ({"POLIS_API_POST_COMMENTS": "1"}, "The comment writer's setting POLIS_API_POST_COMMENTS is malformed"),
])
def test_writer_enabled_on_main_polis_api_refuses_before_replacement(tmp_path, main_env, expected):
    proc, log = _deploy(tmp_path, "server", rust_api_routes="pca2", main_writer_env=main_env)
    assert proc.returncode != 0
    assert expected in proc.stderr
    _replaced_nothing(log)


def test_comment_writer_on_alone_starts_writers_service_with_comment_url_only(tmp_path):
    proc, log = _deploy(
        tmp_path, "server", rust_api_routes="pca2,postComments",
        fakes={"FAKE_POST_COMMENTS_SWITCH": "1"},
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert _service_block(override, "polis-api") == API_IMAGE_LINES
    assert _service_block(override, "polis-api-writers") == (
        WRITERS_IMAGE_LINES + "    environment:\n" + COMMENT_WRITER_LINES
    )
    assert "POLIS_API_POST_VOTES_DATABASE_URL" not in override
    assert WRITERS_UP in _compose(log)
    assert _check_calls(log) == []


def test_both_writers_on_share_one_writers_service_override_block(tmp_path):
    proc, log = _deploy(
        tmp_path, "server", rust_api_routes="pca2,postVotes,postComments",
        fakes={"FAKE_POST_VOTES_SWITCH": "1", "FAKE_POST_COMMENTS_SWITCH": "1"},
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    override = _override(tmp_path)
    assert _service_block(override, "polis-api") == API_IMAGE_LINES
    assert _service_block(override, "polis-api-writers") == (
        WRITERS_IMAGE_LINES + "    environment:\n" + WRITER_LINES + COMMENT_WRITER_LINES
    )
    assert WRITERS_UP in _compose(log)
    assert len(_check_calls(log)) == 1


def _generated_files(root):
    return {str(p.relative_to(root)): p.read_bytes() for p in root.rglob("*") if p.is_file()}


def _service_starts(log):
    return [c for c in _calls(log, "docker-compose") if "up -d " in c]


def _scores_model(record):
    from io import StringIO
    from dotenv import dotenv_values
    from test_compose_math_env import _environment

    values = dotenv_values(stream=StringIO(record), interpolate=False)
    env = _environment("docker-compose.yml", "scores-worker", values)
    env["POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES"] = values.get("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "")
    return json.dumps({"services": {"scores-worker": {"environment": env}}})


def test_failed_deploy_keeps_the_old_writers_password_mount(tmp_path):
    proc, log = _deploy(tmp_path, "server", previous_password=b"previous",
                        pull_failure_ref=IMAGES["migrate"])
    assert proc.returncode != 0
    assert "--profile rust-api down" not in _compose(log)
    settings = _box_dir(tmp_path).parent / "service-settings"
    assert (settings / "routing-password").read_bytes() == b"previous"
    assert not (settings / "routing-password.new").exists()


def test_password_cleanup_failure_does_not_fail_service_replacement(tmp_path, monkeypatch):
    monkeypatch.setitem(FAKES, "sudo", '''#!/bin/bash
if [[ "$1" == rm && "${!#}" == */routing-password* ]]; then
  echo "cleanup ${!#}" >> "$FAKE_LOG"
  exit 1
fi
exec "$@"
''')
    proc, log = _deploy(tmp_path, "server", previous_password=b"previous")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert _service_starts(log) == [COMPOSE_FILES + c for c in UNCHANGED["server"]]
    password = _box_dir(tmp_path).parent / "service-settings/routing-password"
    assert _calls(log, "cleanup") == [f"{password}.new", str(password)]
    assert log.index(f"cleanup {password}") > log.index(f"docker-compose {COMPOSE_FILES}{UNCHANGED['server'][0]}")


@pytest.mark.parametrize("case", [
    "off", "shadow", "scores", "scores-unpaired", "export", "spaces", "repeated", "quoted",
])
def test_deployment_files_and_service_starts_match_edge(tmp_path, case):
    # Use the same bundle and command fakes for both hooks, even in archives.
    edge = _find("delphi/tests/fixtures/after_install.768006e5a.sh.txt")
    assert edge is not None
    role = "server" if case in ("off", "shadow") else "delphi"
    routes = "votesShadow" if case == "shadow" else ""
    queue = "POLIS_MATH_QUEUE_DATABASE_URL"
    url = "postgres://math@db.invalid/test"
    rule = '{"rule":"divisive-gic/1"}'
    lines = ["POLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test",
             f"{queue}={url}"]
    shadow = {}
    if case in ("shadow", "scores"):
        shadow["POLIS_API_ROUTING_WEIGHTS_DATABASE_URL"] = _SCORES_LOGIN
        lines.extend([SCORES_WORKER_ON, f"POLIS_JOBS_ROUTING_RULES={rule}",
                      f"POLIS_API_ROUTING_WEIGHTS_DATABASE_URL={_SCORES_LOGIN}",
                      "RUST_API_ROUTES=votesShadow"])
    elif case == "scores-unpaired":
        lines.extend([SCORES_WORKER_ON, 'POLIS_JOBS_ROUTING_RULES={"rule":"stored-weights/1","params":{},"terms":[]}'])
    elif case != "off":
        lines[1] = {
            "export": f"export {queue}={url}",
            "spaces": f" {queue} = {url}",
            "repeated": f"{queue}=postgres://old@db.invalid/test\n{queue}={url}",
            "quoted": f'{queue}="{url}"',
        }[case]
        lines.extend([MATH_WORKER_ON, f"POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE={rule}"])

    record = "\n".join(lines)
    fakes = {"FAKE_SCORES_MODEL": _scores_model(record)} if case.startswith("scores") else {}

    def run(path, hook):
        proc, log = _deploy(path, role, hook_path=hook, env_extra=record,
                            rust_api_routes=routes, shadow_env=shadow, fakes=fakes)
        assert proc.returncode == 0, proc.stdout + proc.stderr
        inputs = [p.read_bytes() for p in sorted(path.glob("compose-*.stdin"))]
        return _generated_files(path / "root"), _service_starts(log), inputs

    files, starts, inputs = run(tmp_path / "current", HOOK_PATH)
    edge_files, expected_starts, edge_inputs = run(tmp_path / "edge", edge)
    assert files == edge_files
    assert edge_inputs == []
    expected_inputs = []
    if case.startswith("scores"):
        # Compose resolves both candidates on a config read, even for an
        # unpaired rule. That read supplies no settings to a running service.
        config = COMPOSE_FILES + "-f - --profile scores-worker config --format json"
        shadow_env = (b"services:\n  scores-worker:\n    environment:\n"
                      b"      - POLIS_JOBS_ROUTING_SHADOW_ENV=${POLIS_JOBS_ROUTING_SHADOW_ENV:-}\n")
        limit = b"      - POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES=${POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES}\n"
        expected_inputs.append(config.encode() + b"\n" + shadow_env + limit)
        plain = COMPOSE_FILES + SCORES_WORKER_UP
        assert expected_starts.count(plain) == 1
        if case == "scores":
            # Only the paired worker gets the shadow environment. This
            # record omits the byte limit, so keep the worker's default.
            paired = COMPOSE_FILES + "-f - " + SCORES_WORKER_UP
            expected_starts[expected_starts.index(plain)] = paired
            expected_inputs.append(paired.encode() + b"\n" + shadow_env)
    assert starts == expected_starts
    assert inputs == expected_inputs


# Pin all files produced by the hook, including the ordinary report split,
# so these tests work in release archives without a Git history.
def _deployment_files(role, record, writer, workers):
    shared = ("PUBLIC_SERVICE_URL=https://example.invalid\n" + record + "\n"
              "\nDATABASE_URL=postgres://value:value@value:value/value?sslmode=require\n")
    if role == "delphi":
        shared += ("\nINSTANCE_SIZE=default\nDELPHI_MAX_WORKERS=2\nDELPHI_WORKER_MEMORY=1g\n"
                   "DELPHI_CONTAINER_MEMORY=4g\nDELPHI_CONTAINER_CPUS=1\n"
                   "\nMATH_POLLER_SOURCE_COMMIT=0123456789abcdef0123456789abcdef01234567\n"
                   "MATH_POLLER_INSTANCE_ID=i-0123456789abcdef0\n")
    images = "services:\n"
    for name in ROLE_IMAGES[role]:
        images += f"  {name}:\n    image: {IMAGES[name]}\n"
        if name == "nginx-proxy" and writer:
            images += "    environment:\n"
            for suffix in ("CONVERSATIONS", "IDENTITY_NO_WRITE", "FIRST_CONTACT", "WAIT"):
                key = f"POLIS_API_POST_VOTES_{suffix}"
                images += f"      - {key}=${{{key}:-}}\n"
    if writer:
        images += (f"  polis-api-writers:\n    image: {IMAGES['polis-api']}\n    environment:\n"
                   "      - POLIS_API_POST_VOTES_DATABASE_URL=${DATABASE_URL:-}\n"
                   "      - POLIS_API_WRITER_PRIORITIES_CACHE_BYTES=67108864\n")
    if role == "server":
        images += f"  polis-api-shadow:\n    image: {IMAGES['polis-api']}\n"
    for service in workers:
        images += f"  {service}:\n    image: {IMAGES['delphi']}\n"
    return {"polis/.env": shared.encode(), "polis/docker-compose.images.yml": images.encode(),
            "service-settings/polis-api.env": b"", "service-settings/delphi-derived-worker.env": b"",
            "service-settings/worker-scope": b"0", "deployed-images.txt": _manifest().encode()}


_PAIRED_RULE = (
    '{"rule":"divisive-gic/1","params":{"h":8,"a":1.0,"p":0.25,"o":0.5,"w":1.0,"m":49.0,"d":20,'
    '"alpha":0.5,"kappa":20.0,"e":1.0,"c":3.0,"b":0.15,"l":0.6,"s":1.0,"form":"rate",'
    '"combine":"geomean","usual_rate":"current","k":10,"source_policy":"delphi-shadow",'
    '"model":"ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384",'
    '"early":"spread"},"terms":[]}'
)


@pytest.mark.parametrize("case", [
    "off", "shadow", "scores", "export", "repeated", "quoted", "missing", "different",
    "votes", "both", "get-off", "withdrawn", "clear", "directory", "nonempty", "recreated",
    "scores-export", "scores-quoted", "scores-default", "scores-overridden", "scores-policy",
])
def test_paired_routing_preserves_deployment_files_and_service_starts(tmp_path, monkeypatch, case):
    import yaml
    from dotenv import dotenv_values
    from test_compose_math_env import _environment, _math_worker_wrong, _scores_worker_wrong

    # Use the existing command fakes and simulate chown. Real jq reads
    # the resolved model, prepares the override and extracts the password.
    marker = "fixture-only-reader"
    if case != "missing":
        monkeypatch.setitem(FAKES, "aws", FAKES["aws"].replace(
            '"dbname":"d"', f'"dbname":"d","routing_weights_password":"{marker}"'))
    monkeypatch.setitem(FAKES, "chown", RECORD)
    if case == "recreated":
        # Recreate the bind source just before rename. Inspect it before
        # post-start cleanup can hide a file moved into the directory.
        monkeypatch.setitem(FAKES, "sudo", '''#!/bin/bash
if [[ "$1" == mv && "${!#}" == */routing-password ]]; then
  mkdir "${!#}" || exit 1
  "$@"
  status=$?
  ls -A "${!#}" > "$HOME/directory-contents"
  exit "$status"
fi
exec "$@"
''')
    vote = "POLIS_API_POST_VOTES_STORED_WEIGHTS"
    get = "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS"
    url = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL"
    queue = "POLIS_MATH_QUEUE_DATABASE_URL"
    math = "postgres://math@db.invalid/test"
    next_url = "POLIS_API_NEXT_COMMENT_DATABASE_URL=postgres://next@db.invalid/test"
    rule = _PAIRED_RULE
    scores = [SCORES_WORKER_ON, "POLIS_ROUTING_QUEUE_ENV=scores", "POLIS_JOBS_ROUTING_CONVERSATIONS=1",
              f"POLIS_JOBS_ROUTING_RULES={rule}",
              "POLIS_JOBS_ROUTING_SHADOW_ENV=shadow-test", "POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES=4096"]
    workers = []
    routes = ""
    lines = [next_url, f"{queue}={math}"]
    shadow, writer, main = {}, {}, {}
    if case.startswith("scores") or case in ("export", "repeated", "quoted"):
        workers.append("math-worker")
        lines.extend([MATH_WORKER_ON, "POLIS_JOBS_MATH_CONVERSATIONS=1", "MATH_ENV=python",
                      "POLIS_JOBS_CA_FILE=/etc/polis/rds-ca.pem", "POLIS_JOBS_HOST_ALLOWLIST=db.invalid"])
        if case.startswith("scores"):
            workers.append("scores-worker")
            if case == "scores-export":
                scores[3] = "export " + scores[3]
                scores[-1] = "export " + scores[-1]
            elif case == "scores-quoted":
                scores[3] = f"POLIS_JOBS_ROUTING_RULES='{rule}'"
            elif case == "scores-policy":
                scores[3] += "\tbase-counts:lag-0"
            elif case == "scores-default":
                scores.pop()
            elif case == "scores-overridden":
                scores.append('POLIS_JOBS_ROUTING_RULES={"rule":"uniform"}')
            lines.extend(scores)
        else:
            lines.append(f"{vote}_RULE={rule}")
            lines[1] = {"export": f"export {queue}={math}", "quoted": f'{queue}="{math}"',
                        "repeated": f"{queue}=postgres://old@db.invalid/test\n{queue}={math}"}[case]
    elif case == "shadow":
        routes = "votesShadow"
        shadow[url] = _SCORES_LOGIN
        lines.extend([*scores, f"{url}={shadow[url]}"])
    elif case not in ("off", "clear"):
        routes = "postVotes,nextComment" if case in ("both", "different", "get-off") else "postVotes"
        shadow[url] = _SCORES_LOGIN if case == "withdrawn" else "postgres://reader@db.invalid/test"
        writer = {vote: "1", vote + "_RULE": rule, vote + "_CONVERSATIONS": "2example00"}
        if "nextComment" in routes:
            writer.update({get: "1", get + "_RULE": rule.replace('"h":8', '"h":9') if case == "different" else rule,
                           get + "_CONVERSATIONS": "2example00"})
            main["POLIS_API_NEXT_COMMENT_READS"] = "0" if case == "get-off" else "1"
        main.update(writer)
        lines.extend(["POLIS_API_POST_VOTES=1", "POLIS_API_POST_VOTES_CONVERSATIONS=2example00",
                      f"{url}={shadow[url]}", *(f"{k}={v}" for k, v in main.items())])
    if routes:
        lines.append(f"RUST_API_ROUTES={routes}")
    role = "delphi" if workers else "server"
    record = "\n".join(lines)
    root = _box_dir(tmp_path).parent
    settings = root / "service-settings"
    fakes = _writer_on(routes)
    if "scores-worker" in workers:
        fakes["FAKE_SCORES_MODEL"] = _scores_model(record)
    previous = {"directory": "dir", "nonempty": "nonempty", "recreated": "dir"}
    proc, log = _deploy(tmp_path, role, env_extra=record, rust_api_routes=routes,
                        writer_env=writer, main_writer_env=main, shadow_env=shadow, fakes=fakes,
                        previous_password=previous.get(case, b"previous"),
                        previous_env=(f"{vote}_RULE={rule}\n" + "\n".join(scores)).encode() if case == "clear" else None)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert marker not in proc.stdout + proc.stderr + "\n".join(log)
    assert _SCORES_LOGIN not in proc.stdout + proc.stderr + "\n".join(log)
    expected = _deployment_files(role, record, bool(writer), workers)
    if case == "withdrawn":
        assert not _calls(log, "chown")
        assert not any("routing_weights_password" in call for call in _calls(log, "jq"))
    withdrawn = case in ("withdrawn", "nonempty", "recreated")
    if case == "recreated":
        assert (tmp_path / "directory-contents").read_bytes() == b""
    if case in ("nonempty", "recreated"):
        assert _calls(log, "chown") == [f"65534 {settings}/routing-password.new"]
        assert settings.stat().st_mode & 0o777 == 0o700
        assert not (settings / "routing-password").exists()
        assert not (settings / "routing-password.new").exists()
        assert all(marker.encode() not in data for data in _generated_files(tmp_path / "root").values())
    if writer and case != "missing" and not withdrawn:
        expected["service-settings/routing-password"] = (marker + "\n").encode()
        assert settings.stat().st_mode & 0o777 == 0o700
        assert (settings / "routing-password").stat().st_mode & 0o777 == 0o400
        assert _calls(log, "chown") == [f"65534 {settings}/routing-password.new"]
    assert _generated_files(root) == expected
    starts = list(UNCHANGED[role])
    if writer:
        starts.extend(["-f - " + POLIS_API_UP, "-f - " + WRITERS_UP])
    elif case == "shadow":
        starts.extend([POLIS_API_UP, SHADOW_UP])
    for name in workers:
        prefix = "-f - " if name == "scores-worker" and case != "scores-overridden" else ""
        starts.append(f"{prefix}up -d {name} --no-build --force-recreate")
    assert _service_starts(log) == [COMPOSE_FILES + c for c in starts]

    shared = dotenv_values(root / "polis/.env", interpolate=False)
    if workers:
        assert _math_worker_wrong(shared) == ""
        for name in workers:
            assert _environment("docker-compose.yml", name, shared)["QUEUE_DATABASE_URL"] == math
        if "scores-worker" in workers:
            assert _scores_worker_wrong(shared) == ""
            start = tmp_path / "scores-start.yml"
            if case == "scores-overridden":
                assert not start.exists()
            else:
                inputs = ["POLIS_JOBS_ROUTING_SHADOW_ENV=${POLIS_JOBS_ROUTING_SHADOW_ENV:-}"]
                if case != "scores-default":
                    inputs.append("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES=${POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES}")
                assert yaml.safe_load(start.read_text()) == {"services": {"scores-worker": {"environment": inputs}}}
    if case == "shadow":
        assert _environment("docker-compose.yml", "polis-api-shadow", shared)[url] == _SCORES_LOGIN
        assert not (tmp_path / "api-start.json").exists()
    if writer:
        override = (tmp_path / "writer-start.json").read_bytes()
        assert override == (tmp_path / "api-start.json").read_bytes() == (tmp_path / "api-check.json").read_bytes()
        assert marker.encode() not in override and _SCORES_LOGIN.encode() not in override
        supplied = json.loads(override)["services"]
        if withdrawn:
            assert set(supplied) == {"polis-api", "polis-api-writers"}
        mounted = set() if case == "missing" or withdrawn else {"polis-api-writers"}
        if case == "both":
            mounted.add("polis-api")
        assert {name for name, s in supplied.items() if "volumes" in s} == mounted
        for name, service in supplied.items():
            env = service["environment"]
            assert ("POLIS_API_ROUTING_READER_WITHDRAWN" in env) == withdrawn
            if withdrawn:
                assert env["POLIS_API_ROUTING_READER_WITHDRAWN"] == "1"
                assert "POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE" not in env
            assert (url in env) == (name in mounted)
            if name in mounted:
                assert service["volumes"] == [f"{settings}/routing-password:/run/secrets/routing-weights:ro"]
                assert env[url] == f"${{{url}:-}}"
                assert env["POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE"] == "/run/secrets/routing-weights"


_STORED_RULE = '{"rule":"stored-weights/1","params":{},"terms":[]}'
_STORED_JOB = {
    "POLIS_JOBS_ROUTING_WORKER": "1",
    "POLIS_JOBS_ROUTING_CONVERSATIONS": "1",
    "POLIS_JOBS_ROUTING_RULES": _STORED_RULE,
    "POLIS_ROUTING_QUEUE_ENV": "scores",
    "POLIS_MATH_QUEUE_ENV": "math",
    "MATH_ENV": "python",
    "POLIS_JOBS_CA_FILE": "/etc/polis/rds-ca.pem",
    "POLIS_JOBS_HOST_ALLOWLIST": "db.invalid",
    "POLIS_MATH_QUEUE_DATABASE_URL": "postgres://math@db.invalid/test",
}


def test_stored_job_alone_checks_the_composed_scope_and_labels(tmp_path):
    from test_compose_math_env import _scores_worker_wrong

    record = "\n".join(f"{k}={v}" for k, v in _STORED_JOB.items())
    model = _scores_model(record)
    assert _scores_worker_wrong(_STORED_JOB) == ""
    for key, value, name in [
        ("POLIS_ROUTING_QUEUE_ENV", "math", "QUEUE_ENV"),
        ("MATH_ENV", "other", "POLIS_JOBS_ROUTING_MATH_ENV"),
        ("POLIS_JOBS_ROUTING_CONVERSATIONS", "", "POLIS_JOBS_ROUTING_CONVERSATIONS"),
    ]:
        assert _scores_worker_wrong({**_STORED_JOB, key: value}) == f"scores-worker.{name}"
    proc, log = _deploy(tmp_path, "delphi", env_extra=record, fakes={"FAKE_SCORES_MODEL": model})
    assert proc.returncode == 0, proc.stderr
    assert SCORES_WORKER_CONFIG in _calls(log, "docker-compose")
    assert _service_starts(log) == [COMPOSE_FILES + s for s in [*UNCHANGED["delphi"], SCORES_WORKER_UP]]
    assert _generated_files(_box_dir(tmp_path).parent) == _deployment_files("delphi", record, False, ["scores-worker"])
    assert not (tmp_path / "scores-start.yml").exists()


@pytest.fixture
def stored_writer_commands(monkeypatch):
    monkeypatch.setitem(FAKES, "chown", RECORD)
    if sys.platform == "darwin":
        # The command fakes run on a restricted PATH. Use the same atomic
        # replacement as the Rust test of the password mount.
        monkeypatch.setitem(FAKES, "sha256sum", '#!/bin/sh\nexec shasum -a 256\n')
        monkeypatch.setitem(FAKES, "mv", '''#!/bin/sh
if [ "$1" = -fT ]; then
  exec python3 -I -c 'import os, sys; os.replace(*sys.argv[1:])' "$2" "$3"
fi
exec /bin/mv "$@"
''')
        # The renderer reopens /dev/stdout, unavailable in a restricted
        # macOS process. Supply the vote locations from the same bundle.
        monkeypatch.setitem(FAKES, "bash", '''#!/bin/bash
case "$*" in
  *"render-rust-api.sh --locations") exec cat "$HOME/file-server/nginx/rust-api/postVotes.location.conf.template" ;;
  *) exec /bin/bash "$@" ;;
esac
''')


@pytest.mark.parametrize("role", ["server", "delphi"])
def test_stored_weights_off_preserves_every_default_file(tmp_path, role, stored_writer_commands):
    edge = _find("delphi/tests/fixtures/after_install.768006e5a.sh.txt")
    assert edge is not None

    def run(path, hook):
        proc, log = _deploy(path, role, hook_path=hook)
        assert proc.returncode == 0, proc.stderr
        assert not list(path.glob("compose-*.stdin"))
        return _generated_files(path / "root"), _service_starts(log)

    assert run(tmp_path / "current", HOOK_PATH) == run(tmp_path / "edge", edge)


@pytest.mark.parametrize("case", [
    "job", "writer", "both", "missing", "withdrawn", "different", "other", "disabled", "clear",
])
def test_stored_reader_follows_the_vote_selector_only(tmp_path, monkeypatch, stored_writer_commands, case):
    from test_compose_math_env import _environment, _interpolate

    vote = "POLIS_API_POST_VOTES_STORED_WEIGHTS"
    url = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL"
    routes = "postVotes,nextComment" if case == "both" else "postVotes"
    values = {
        **_STORED_JOB,
        "RUST_API_ROUTES": routes,
        "POLIS_API_POST_VOTES": "1",
        "POLIS_API_POST_VOTES_CONVERSATIONS": "2example00",
        url: _SCORES_LOGIN if case == "withdrawn" else "postgres://reader@db.invalid/test",
        "POLIS_API_ROUTING_PLAN_CACHE_BYTES": "67108864",
        "POLIS_API_ROUTING_MAX_STALE_SECS": "30",
    }
    if case not in ("job", "clear"):
        values.update({vote: "1", vote + "_RULE": _STORED_RULE, vote + "_CONVERSATIONS": "2example00"})
    if case == "both":
        key = "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS"
        values.update({"POLIS_API_NEXT_COMMENT_READS": "1", key: "1",
                       key + "_RULE": _STORED_RULE, key + "_CONVERSATIONS": "2example00"})
    if case == "different":
        values[vote + "_RULE"] = _STORED_RULE.replace("{}", "{ }")
    if case == "other":
        values[vote + "_RULE"] = _STORED_RULE.replace("stored-weights", "uniform")
    if case == "disabled":
        values[vote] = "0"
    if case == "clear":
        values = {key: values[key] for key in ("RUST_API_ROUTES", "POLIS_API_POST_VOTES",
                                                "POLIS_API_POST_VOTES_CONVERSATIONS")}
    marker = "fixture-only-reader"
    if case != "missing":
        monkeypatch.setitem(FAKES, "aws", FAKES["aws"].replace(
            '"dbname":"d"', f'"dbname":"d","routing_weights_password":"{marker}"'))
    record = "\n".join(f"{k}={v}" for k, v in values.items())

    def env(service):
        return _environment("docker-compose.yml", service, values)

    writer = env("polis-api-writers")
    main = {**values, **env("polis-api")}
    assert not main[url] and not main["POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE"]
    assert url not in writer
    proc, log = _deploy(tmp_path, "server", rust_api_routes=routes, env_extra=record,
                        fakes={"FAKE_SCORES_MODEL": _scores_model(record)},
                        writer_env=writer, main_writer_env=main, shadow_env=env("polis-api-shadow"),
                        previous_password=b"previous", previous_env=f"{vote}=1\n{vote}_RULE={_STORED_RULE}\n".encode())
    assert proc.returncode == 0, proc.stderr
    assert marker not in proc.stdout + proc.stderr + "\n".join(log)
    root = _box_dir(tmp_path).parent
    expected = _deployment_files("server", record, True, [])
    override = tmp_path / "writer-start.json"
    if case in ("writer", "both"):
        expected["service-settings/routing-password"] = (marker + "\n").encode()
    assert _generated_files(root) == expected
    if case in ("job", "disabled", "clear"):
        assert not override.exists() and not _calls(log, "chown")
        assert WRITERS_UP in _compose(log)
        return
    assert override.read_bytes() == (tmp_path / "api-check.json").read_bytes()
    services = json.loads(override.read_bytes())["services"]
    service = services["polis-api-writers"]
    settings = {k: _interpolate(v, values) for k, v in service["environment"].items()}
    assert settings["POLIS_JOBS_ROUTING_RULES"] == _STORED_RULE
    assert (settings["POLIS_JOBS_ROUTING_RULES"] == writer[vote + "_RULE"]) == (case not in ("different", "other"))
    assert "POLIS_MATH_QUEUE_DATABASE_URL" not in settings
    if case not in ("writer", "both"):
        assert all("volumes" not in s and url not in s["environment"] for s in services.values())
        assert not _calls(log, "chown")
        assert ("POLIS_API_ROUTING_READER_WITHDRAWN" in settings) == (case == "withdrawn")
        return
    assert set(services) == {"polis-api-writers"}
    password = root / "service-settings/routing-password"
    assert password.stat().st_mode & 0o777 == 0o400
    assert service["volumes"] == [f"{password}:/run/secrets/routing-weights:ro"]
    assert settings[url] == values[url]
    assert settings["POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE"] == "/run/secrets/routing-weights"
    assert settings["POLIS_API_ROUTING_WEIGHTS_ENV"] == values["POLIS_ROUTING_QUEUE_ENV"]
    for key in ("POLIS_API_ROUTING_PLAN_CACHE_BYTES", "POLIS_API_ROUTING_MAX_STALE_SECS"):
        assert settings[key] == values[key]


@pytest.mark.parametrize("enabled,job", [
    pytest.param("1", _PAIRED_RULE, id="paired"),
    pytest.param("1", _STORED_RULE + "\n" + _PAIRED_RULE, id="mixed"),
    pytest.param("1", _STORED_RULE.replace("stored-weights", "uniform"), id="uniform"),
    pytest.param(None, None, id="absent"),
    pytest.param("0", _STORED_RULE, id="disabled"),
    pytest.param("1", _STORED_RULE + "\n", id="trailing-newline"),
])
def test_stored_writer_requires_one_matching_scores_job(tmp_path, monkeypatch, stored_writer_commands, enabled, job):
    from test_compose_math_env import _environment, _interpolate

    vote = "POLIS_API_POST_VOTES_STORED_WEIGHTS"
    rules = "POLIS_JOBS_ROUTING_RULES"
    worker = "POLIS_JOBS_ROUTING_WORKER"
    values = {
        "RUST_API_ROUTES": "postVotes",
        "POLIS_API_POST_VOTES": "1",
        "POLIS_API_POST_VOTES_CONVERSATIONS": "2example00",
        vote: "1", vote + "_RULE": _STORED_RULE, vote + "_CONVERSATIONS": "2example00",
        "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL": "postgres://reader@db.invalid/test",
    }
    if enabled is not None:
        values.update(_STORED_JOB)
        values[worker] = enabled
    record = "\n".join(f"{k}={v}" for k, v in values.items())
    if job is not None:
        # The earlier canonical assignment must not win over the resolved job.
        record += f"\n{rules}={json.dumps(job)}"
        values[rules] = job
    marker = "fixture-only-reader"
    monkeypatch.setitem(FAKES, "aws", FAKES["aws"].replace(
        '"dbname":"d"', f'"dbname":"d","routing_weights_password":"{marker}"'))

    def env(service):
        return _environment("docker-compose.yml", service, values)

    model = _scores_model(record)
    assert json.loads(model)["services"]["scores-worker"]["environment"][rules] == (job or "")
    proc, log = _deploy(tmp_path, "server", rust_api_routes="postVotes", env_extra=record,
                        fakes={"FAKE_SCORES_MODEL": model},
                        writer_env=env("polis-api-writers"), main_writer_env={**values, **env("polis-api")},
                        shadow_env=env("polis-api-shadow"), previous_password=b"previous")
    assert proc.returncode == 0, proc.stderr
    assert "-f docker-compose.yml --profile scores-worker config --format json" in _calls(log, "docker-compose")
    assert marker not in proc.stdout + proc.stderr + "\n".join(log)
    assert not _calls(log, "chown")
    assert not any("routing_weights_password" in call for call in _calls(log, "jq"))
    assert _generated_files(_box_dir(tmp_path).parent) == _deployment_files("server", record, True, [])
    starts = [*UNCHANGED["server"], "-f - " + POLIS_API_UP, "-f - " + WRITERS_UP]
    assert _service_starts(log) == [COMPOSE_FILES + start for start in starts]
    override = (tmp_path / "writer-start.json").read_bytes()
    assert override == (tmp_path / "api-check.json").read_bytes()
    services = json.loads(override)["services"]
    assert set(services) == {"polis-api-writers"}
    writer = services["polis-api-writers"]
    assert "volumes" not in writer
    settings = {k: _interpolate(v, values) for k, v in writer["environment"].items()}
    assert not any(k.startswith("POLIS_API_ROUTING_") for k in settings)
    assert settings[worker] == (enabled or "")
    assert settings[rules] == (job or "")


@pytest.mark.parametrize("status", [0, 1, 124], ids=["empty", "failed", "timeout"])
def test_stored_writer_without_a_scores_render(tmp_path, monkeypatch, stored_writer_commands, status):
    from test_compose_math_env import _environment, _interpolate

    vote = "POLIS_API_POST_VOTES_STORED_WEIGHTS"
    values = {
        **_STORED_JOB,
        "RUST_API_ROUTES": "postVotes",
        "POLIS_API_POST_VOTES": "1",
        "POLIS_API_POST_VOTES_CONVERSATIONS": "2example00",
        vote: "1", vote + "_RULE": _STORED_RULE, vote + "_CONVERSATIONS": "2example00",
        "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL": "postgres://reader@db.invalid/test",
    }
    record = "\n".join(f"{k}={v}" for k, v in values.items())
    # Even a matching model printed before failure or timeout must not grant access.
    model = _scores_model(record) if status else ""
    monkeypatch.setitem(FAKES, "timeout", RECORD + 'printf %s "$FAKE_SCORES_MODEL"\n' + f"exit {status}\n")
    marker = "fixture-only-reader"
    monkeypatch.setitem(FAKES, "aws", FAKES["aws"].replace(
        '"dbname":"d"', f'"dbname":"d","routing_weights_password":"{marker}"'))

    def env(service):
        return _environment("docker-compose.yml", service, values)

    proc, log = _deploy(tmp_path, "server", rust_api_routes="postVotes", env_extra=record,
                        fakes={"FAKE_SCORES_MODEL": model},
                        writer_env=env("polis-api-writers"), main_writer_env={**values, **env("polis-api")},
                        shadow_env=env("polis-api-shadow"), previous_password=b"previous")
    assert proc.returncode == 0, proc.stderr
    command = "-k 5 10 sudo docker-compose -f docker-compose.yml --profile scores-worker config --format json"
    assert command in _calls(log, "timeout")
    assert marker not in proc.stdout + proc.stderr + "\n".join(log)
    assert not _calls(log, "chown")
    assert not any("routing_weights_password" in call for call in _calls(log, "jq"))
    assert _generated_files(_box_dir(tmp_path).parent) == _deployment_files("server", record, True, [])
    starts = [*UNCHANGED["server"], "-f - " + POLIS_API_UP, "-f - " + WRITERS_UP]
    assert _service_starts(log) == [COMPOSE_FILES + start for start in starts]
    override = (tmp_path / "writer-start.json").read_bytes()
    assert override == (tmp_path / "api-check.json").read_bytes()
    services = json.loads(override)["services"]
    assert set(services) == {"polis-api-writers"}
    writer = services["polis-api-writers"]
    assert "volumes" not in writer
    settings = {k: _interpolate(v, values) for k, v in writer["environment"].items()}
    assert not any(k.startswith("POLIS_API_ROUTING_") for k in settings)
    assert settings["POLIS_JOBS_ROUTING_WORKER"] == "1"
    assert settings["POLIS_JOBS_ROUTING_RULES"] == _STORED_RULE
