"""Actual validation shell control flow, deterministic command-level failure probes."""
import json
import os
import subprocess
from pathlib import Path
import pytest

def _validate_service_path():
    # The container flattens delphi/tests to /app/tests. Use the same explicit
    # checkout root as the other hook tests; never silently skip a missing hook.
    override = os.environ.get("POLIS_CHECKOUT_DIR")
    candidates = [Path(override)] if override else Path(__file__).resolve().parents
    for root in candidates:
        path = root / "scripts/validate_service.sh"
        if path.is_file():
            return path
    raise FileNotFoundError(
        "scripts/validate_service.sh not found; run scripts/test-deploy-hooks.sh "
        "or set POLIS_CHECKOUT_DIR to the checkout root"
    )


VALIDATE_SERVICE_PATH = _validate_service_path()

def probe(tmp_path, role='server', state='running false none', http=0, missing=False, drain=0, start='0', routes='', rust_http=0, rust_state='running false none', writers_http=0, writers_state='running false none', config_status=0, shadow_http=0, shadow_state='running false none', reads_http=0, reads_state='running false none', hook=None, absent='', derived_leftover=False, derived_inventory_status=0, derived_inventory_failures=0, derived_ids="owned", running_scope="0", requested_scope="0", writer_settings='{"writer":"settings"}', writer_settings_status=0, writer_model='{}', running_env='[]', proxy_env=None, real_writer_jq=False):
    bin_dir=tmp_path/'bin';bin_dir.mkdir()
    (tmp_path/'service_type.txt').write_text(role)
    (tmp_path/'VERSION').write_text('2.0.0\n')
    (tmp_path/'deployed-images.txt').write_text('revision=' + 'a'*40 + '\n')
    # The deploy hook beside the script: the real one unless a test gives its text.
    (tmp_path/'after_install.sh').write_text(
        (VALIDATE_SERVICE_PATH.parent/'after_install.sh').read_text() if hook is None else hook)
    source=VALIDATE_SERVICE_PATH.read_text()
    source=source.replace('/opt/polis/deployed-images.txt',str(tmp_path/'deployed-images.txt'))
    source=source.replace('/opt/polis/polis',str(tmp_path)).replace('/etc/app-info/service_type.txt',str(tmp_path/'service_type.txt')).replace('/usr/local/bin/docker-compose','docker-compose')
    script=tmp_path/'validate.sh';script.write_text(source)
    fakes={
        'sudo':'exec "$@"',
        'timeout':'''[ "$1 $2 $3" = "-k 5 10" ] || exit 2
shift 3
exec "$@"''',
        'sleep':'echo "$*" >> "$CALLS.sleep"',
        'docker-compose':'''shift 4
case "$*" in *"config --format json"*) [ "$CONFIG_STATUS" != 0 ] || printf '%s\\n' "$WRITER_MODEL"; exit "$CONFIG_STATUS";; esac
case "$1" in
 ps) echo "${@: -1}" >> "$CALLS.ps"
     if [ "$*" = 'ps -a -q delphi-derived-worker' ]; then
       echo "$*" >> "$CALLS.inventory"
       n=$(wc -l < "$CALLS.inventory")
       [ "$n" -gt "$DERIVED_INVENTORY_FAILURES" ] || exit 1
       [ "$DERIVED_INVENTORY_STATUS" = 0 ] || exit "$DERIVED_INVENTORY_STATUS"
       [ "$DERIVED_LEFTOVER" = 0 ] || printf 'old-worker\nold-worker-two\n'
       exit 0
     fi
     [ "$MISSING" = 1 ] || case " $ABSENT " in *" ${@: -1} "*) ;; *)
       case "${@: -1}" in delphi-derived-worker) echo "$DERIVED_IDS";; polis-api) echo rust;; polis-api-writers) echo writers;; polis-api-shadow) echo shadow;; polis-api-shadow-reads) echo reads;; *) echo owned;; esac ;; esac ;;
 exec) case "$*" in
       "exec -T -e POLIS_JOBS_ROUTING_WORKER=0 scores-worker polis-routing-jobs --check-routing-settings 1")
         echo scores-worker >> "$CALLS.check"; echo "routing settings ok";;
       *polis-api:5100*) echo rust >> "$CALLS"; echo "$# ${@: -1}" >> "$CALLS.rust"; exit "$RUST_HTTP";;
       *polis-api-writers:5103*) echo writers >> "$CALLS"; echo "$# ${@: -1}" >> "$CALLS.writers"; exit "$WRITERS_HTTP";;
       *polis-api-shadow-reads:5102*) echo reads >> "$CALLS"; echo "${@: -3}" >> "$CALLS.reads"; exit "$READS_HTTP";;
       *polis-api-shadow:5101*) echo shadow >> "$CALLS"; echo "${!#}" >> "$CALLS.comments"; exit "$SHADOW_HTTP";;
       *) echo http >> "$CALLS"; exit "$HTTP_STATUS";; esac ;;
 *) exit 90 ;; esac''',
        # The vote writer's list comparison (jq -se) is run by real jq, on what
        # the fakes print: the composed model (WRITER_MODEL) and the running
        # container's creation environment (RUNNING_ENV). With real_writer_jq,
        # so is the reading of the requested settings.
        'jq':'''if [ "$1" = -se ]; then PATH=/usr/bin:/bin exec jq "$@"; fi
case "$*" in *POLIS_JOBS_ROUTING_RULES*) PATH=/usr/bin:/bin exec jq "$@";; esac
if [ "$REAL_WRITER_JQ" = 1 ]; then case "$*" in *POLIS_API_POST_VOTES_CONVERSATIONS*) PATH=/usr/bin:/bin exec jq "$@";; esac; fi
cat >/dev/null
case "$*" in *x-derived-report-only*) echo "$REQUESTED_SCOPE";; *POLIS_API_START*) echo "$START";;
  *POLIS_API_POST_VOTES_CONVERSATIONS*) echo writer >> "$CALLS.jq"; [ "$WRITER_SETTINGS_STATUS" = 0 ] || exit "$WRITER_SETTINGS_STATUS"; echo "$WRITER_SETTINGS";;
  *) echo "$ROUTES";; esac''',
        'docker':'''case "$*" in *"json .Config.Env"*" owned") echo "$PROXY_ENV";; *"json .Config.Env"*) echo "$RUNNING_ENV";; *POLIS_JOBS_DERIVED_REPORT_ONLY*) echo "$RUNNING_SCOPE";; *' rust') echo "$RUST_STATE";; *' writers') echo "$WRITERS_STATE";; *' shadow') echo "$SHADOW_STATE";; *' reads') echo "$READS_STATE";; *Health*) echo "$STATE";; *) echo 'running false';; esac''',
        'systemctl':'''n=0; [ ! -f "$COUNT" ] || n=$(cat "$COUNT"); n=$((n+1)); echo "$n" > "$COUNT"; [ "$n" -gt "$DRAIN" ]''',
    }
    for name,body in fakes.items():
        f=bin_dir/name;f.write_text('#!/bin/bash\n'+body+'\n');f.chmod(0o755)
    env=dict(os.environ,WRITER_MODEL=writer_model,RUNNING_ENV=running_env,PROXY_ENV=running_env if proxy_env is None else proxy_env,REAL_WRITER_JQ=str(int(real_writer_jq)),WRITER_SETTINGS=writer_settings,WRITER_SETTINGS_STATUS=str(writer_settings_status),REQUESTED_SCOPE=requested_scope,RUNNING_SCOPE=running_scope,DERIVED_IDS=derived_ids,PATH=str(bin_dir)+':/usr/bin:/bin',STATE=state,HTTP_STATUS=str(http),START=start,ROUTES=routes,RUST_HTTP=str(rust_http),RUST_STATE=rust_state,WRITERS_HTTP=str(writers_http),WRITERS_STATE=writers_state,CONFIG_STATUS=str(config_status),SHADOW_HTTP=str(shadow_http),SHADOW_STATE=shadow_state,READS_HTTP=str(reads_http),READS_STATE=reads_state,MISSING=str(int(missing)),ABSENT=absent,DERIVED_LEFTOVER=str(int(derived_leftover)),DERIVED_INVENTORY_STATUS=str(derived_inventory_status),DERIVED_INVENTORY_FAILURES=str(derived_inventory_failures),DRAIN=str(drain),COUNT=str(tmp_path/'count'),CALLS=str(tmp_path/'calls'))
    return subprocess.run(['bash',str(script)],env=env,text=True,capture_output=True,timeout=30)

def test_healthy_server_requires_three_http_successes(tmp_path):
    p=probe(tmp_path);assert p.returncode==0,p.stderr
    assert (tmp_path/'calls').read_text().splitlines()==['http']*3

@pytest.mark.parametrize('kw',[{'http':1},{'missing':True},{'state':'exited false none'},{'state':'running true none'},{'state':'running false unhealthy'}])
def test_unhealthy_server_fails_even_when_other_checks_pass(tmp_path,kw):
    p=probe(tmp_path,**kw);assert p.returncode!=0
    assert 'ValidateService failed' in p.stderr

@pytest.mark.parametrize('role',['delphi-large','delphi-worker'])
def test_worker_drain_can_outlast_server_validation_window(tmp_path,role):
    p=probe(tmp_path,role=role,drain=80);assert p.returncode==0,p.stderr
    assert int((tmp_path/'count').read_text())==83

def test_unknown_role_fails(tmp_path):
    assert probe(tmp_path,role='unknown').returncode!=0

def test_retired_math_role_needs_no_containers(tmp_path):
    assert probe(tmp_path,role='math',missing=True).returncode==0


# The Delphi box requires exactly the services the deploy hook beside this
# script names in DELPHI_SERVICES: taking math-python off that line (its
# durable stop) must not fail the deployment, which CodeDeploy would roll back
# to the previous revision, starting math-python again.
def _hook_naming(services):
    return f'#!/bin/bash\n  # DELPHI_SERVICES=(not this comment)\n  DELPHI_SERVICES=({services})\n'


def test_the_delphi_box_requires_the_services_the_real_hook_names(tmp_path):
    p = probe(tmp_path, role='delphi')
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls.ps').read_text().split() == ['delphi', 'math-python'] * 3 + ['delphi-derived-worker']


@pytest.mark.parametrize("case", ["export", "quoted", "overridden", "unavailable"])
def test_scores_check_uses_the_composed_rules(tmp_path, case):
    from dotenv import dotenv_values

    key = "POLIS_JOBS_ROUTING_RULES"
    rule = '{"rule":"divisive-gic/1"}'
    lines = {
        "export": f"export {key}={rule}",
        "quoted": f"{key}='{rule}'",
        "overridden": f'{key}={rule}\n{key}={{"rule":"uniform"}}',
        "unavailable": f"{key}={rule}",
    }
    record = tmp_path / ".env"
    record.write_text(f"POLIS_JOBS_ROUTING_WORKER=1\n{lines[case]}\n")
    env = dotenv_values(record, interpolate=False)
    model = {"services": {"scores-worker": {"environment": env}}}
    p = probe(tmp_path, role="delphi", writer_model=json.dumps(model),
              config_status=int(case == "unavailable"))
    assert p.returncode == 0, p.stderr
    checks = tmp_path / "calls.check"
    reports = [line for line in p.stdout.splitlines() if ": routing settings" in line]
    if case in ("export", "quoted"):
        assert checks.read_text().splitlines() == ["scores-worker"]
        assert reports == ["scores-worker: routing settings ok"]
    else:
        assert not checks.exists()
        assert reports == ([] if case == "overridden" else
                           ["scores-worker: routing settings refused check_unavailable"])


@pytest.mark.parametrize("case", ["job", "overridden", "unavailable"])
def test_stored_scores_check_reads_the_selected_worker_once(tmp_path, case):
    from dotenv import dotenv_values

    key = "POLIS_JOBS_ROUTING_RULES"
    rule = '{"rule":"stored-weights/1","params":{},"terms":[]}'
    other = rule.replace("stored-weights", "uniform")
    lines = {
        "job": f"export {key}='{rule}'",
        "overridden": f"{key}={rule}\n{key}={other}",
        "unavailable": f"{key}={rule}",
    }
    record = tmp_path / ".env"
    record.write_text(f"POLIS_JOBS_ROUTING_WORKER=1\n{lines[case]}\n")
    model = {"services": {"scores-worker": {"environment": dotenv_values(record, interpolate=False)}}}
    p = probe(tmp_path, role="delphi", writer_model=json.dumps(model),
              config_status=int(case == "unavailable"))
    assert p.returncode == 0, p.stderr
    checks = tmp_path / "calls.check"
    reports = [line for line in p.stdout.splitlines() if ": routing settings" in line]
    if case == "job":
        assert checks.read_text().splitlines() == ["scores-worker"]
        assert reports == ["scores-worker: routing settings ok"]
    else:
        assert not checks.exists()
        assert reports == ([] if case == "overridden" else
                           ["scores-worker: routing settings refused check_unavailable"])


@pytest.mark.parametrize("case,expected", [
    ("job", ""), ("off", ""), ("get_only", ""), ("votes", "ok"),
    ("missing", "refused routing_reader_password_missing"),
    ("different", "refused scores_rule_or_policy_differs"),
    ("mixed", "refused scores_rule_or_policy_differs"),
    ("mixed_worker", "refused one_routing_rule_required"),
    ("timeout", "refused check_unavailable"),
])
def test_stored_validation_reports_the_selected_service_once(tmp_path, case, expected):
    # Run the hook's selection and reporting together, replacing only the
    # bounded container command. A matching GET selection must stay out.
    rule = '{"rule":"stored-weights/1","params":{},"terms":[]}'
    job = rule.replace("stored-weights", "uniform") if case == "different" else rule
    if case in ("mixed", "mixed_worker"):
        job = json.dumps(rule + '\n{"rule":"divisive-gic/1"}')
    lines = ["POLIS_JOBS_ROUTING_WORKER=1", f"POLIS_JOBS_ROUTING_RULES={job}"]
    if case == "off":
        lines = []
    elif case not in ("job", "mixed_worker"):
        for reply in ("POST_VOTES", "NEXT_COMMENT"):
            if case == "get_only" and reply == "POST_VOTES":
                continue
            key = f"POLIS_API_{reply}_STORED_WEIGHTS"
            lines.extend([f"{key}=1", f"{key}_RULE={rule}", f"{key}_CONVERSATIONS=2example00"])
    (tmp_path / ".env").write_text("\n".join(lines) + "\n")
    body = VALIDATE_SERVICE_PATH.read_text().split("routing_report() {", 1)[1].split("# The Delphi box", 1)[0]
    script = '''set -euo pipefail
timeout() {
  echo "$*" >> calls
  echo "$ANSWER"
  return "$STATUS"
}
routing_report() {''' + body + '''
POST_VOTES_SELECTED=1
NEXT_COMMENT_SELECTED=1
routing_validation || :
'''
    answer = "ok" if case == "timeout" else expected
    status = {"mixed_worker": 2, "timeout": 124}.get(case, 0)
    worker = case == "mixed_worker"
    service = "scores-worker" if worker else "polis-api-writers"
    p = subprocess.run(["bash", "-c", script], cwd=tmp_path, text=True, capture_output=True,
                       env=dict(os.environ, ANSWER=f"routing settings {answer}", STATUS=str(status),
                                role="delphi" if worker else "server"))
    assert p.returncode == 0 and not p.stderr
    if not expected:
        assert p.stdout == "" and not (tmp_path / "calls").exists()
    else:
        assert p.stdout == f"{service}: routing settings {expected}\n"
        call = (tmp_path / "calls").read_text()
        assert call.startswith("-k 5 10 ")
        assert call.count("--check-routing-settings") == 1
        if worker:
            assert "POLIS_JOBS_ROUTING_WORKER=0 scores-worker polis-routing-jobs --check-routing-settings 1" in call
        else:
            assert call.endswith("exec -T -e POLIS_API_ROLE=check-routing polis-api-writers "
                                 "/usr/local/bin/polis-api --check-routing-settings\n")


# The free-only Delphi shadow is optional work and never named in
# DELPHI_SERVICES: a shadow that failed to start (or is switched off) leaves
# the Delphi box's validation as it was.
def test_the_delphi_box_never_requires_the_delphi_shadow(tmp_path):
    p = probe(tmp_path, role='delphi', absent='delphi-shadow delphi-shadow-scheduler')
    assert p.returncode == 0, p.stderr
    assert not {'delphi-shadow', 'delphi-shadow-scheduler'} & set((tmp_path/'calls.ps').read_text().split())


def test_the_delphi_box_fails_when_a_named_service_has_no_container(tmp_path):
    p = probe(tmp_path, role='delphi', absent='math-python')
    assert p.returncode != 0
    assert 'ValidateService failed' in p.stderr


def test_a_service_taken_off_the_list_is_not_required(tmp_path):
    p = probe(tmp_path, role='delphi', hook=_hook_naming('delphi'), absent='math-python')
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls.ps').read_text().split() == ['delphi'] * 3 + ['delphi-derived-worker']


@pytest.mark.parametrize('hook', ['#!/bin/bash\n', _hook_naming(''), _hook_naming('delphi') * 2,
                                  '  DELPHI_SERVICES=("$X")\n'])
def test_the_delphi_box_fails_without_exactly_one_plain_service_line(tmp_path, hook):
    p = probe(tmp_path, role='delphi', hook=hook)
    assert p.returncode != 0
    assert 'exactly one DELPHI_SERVICES=(...) line' in p.stderr
    assert not (tmp_path/'calls.ps').exists()


@pytest.mark.parametrize("start,routes", [("1", ""), ("0", "pca2")])
def test_healthy_warm_or_selected_rust_is_probed_three_times(tmp_path, start, routes):
    p = probe(tmp_path, start=start, routes=routes)
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls').read_text().splitlines() == ['http', 'rust'] * 3
    assert p.stdout.count('polis-api health ok') == 3


@pytest.mark.parametrize("kw", [dict(rust_http=1), dict(rust_state='running true none'),
                              dict(rust_state='exited false none')])
@pytest.mark.parametrize("routes", ["", " , ", "pca2"])
def test_rust_failure_only_rejects_validation_when_a_route_is_selected(tmp_path, kw, routes):
    p = probe(tmp_path, start='1', routes=routes, **kw)
    assert (p.returncode != 0) == (routes == "pca2")
    assert 'polis-api health failed' in p.stderr
    if routes != "pca2":
        assert 'ValidateService passed' in p.stdout
        assert (tmp_path/'calls').read_text().splitlines().count('http') == 3


@pytest.mark.parametrize("kw", [dict(start='true'), dict(config_status=1)])
def test_invalid_or_unreadable_config_cannot_skip_health(tmp_path, kw):
    assert probe(tmp_path, **kw).returncode != 0


# The vote shadow (votesShadow) is its own service, polis-api-shadow. Selected,
# its health is required on every poll, after the main polis-api's.
@pytest.mark.parametrize("routes", ["votesShadow", "pca2,votesShadow", " pca2 votesShadow "])
def test_selected_shadow_is_probed_three_times_and_required(tmp_path, routes):
    p = probe(tmp_path, routes=routes)
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls').read_text().splitlines() == ['http', 'rust', 'shadow'] * 3
    assert p.stdout.count('polis-api-shadow health ok') == 3


@pytest.mark.parametrize("kw", [dict(shadow_http=1), dict(shadow_state='running true none'),
                                dict(shadow_state='exited false none')])
def test_shadow_failure_rejects_validation(tmp_path, kw):
    p = probe(tmp_path, routes='pca2,votesShadow', **kw)
    assert p.returncode != 0
    assert 'polis-api-shadow health failed' in p.stderr
    assert 'ValidateService failed' in p.stderr


@pytest.mark.parametrize("routes", ["", "pca2", "votesShadows", "votesRead"])
def test_unselected_shadow_is_not_probed(tmp_path, routes):
    p = probe(tmp_path, start='1', routes=routes, shadow_http=1)
    assert p.returncode == 0, p.stderr
    assert 'shadow' not in (tmp_path/'calls').read_text().splitlines()


@pytest.mark.parametrize("routes", ["postVotes,votesShadow", "votesShadow postVotes"])
def test_shadow_with_the_live_vote_writer_is_refused_before_polling(tmp_path, routes):
    p = probe(tmp_path, routes=routes)
    assert p.returncode != 0
    assert 'votesShadow and postVotes' in p.stderr
    assert not (tmp_path/'calls').exists()


# The comment shadow (commentsShadow) runs in the same service. The shadow's
# health is required when either shadow is selected, and its predicate is
# told, as its last argument, whether the comment observer must be built
# ("1") or must not be ("0").
def comment_arguments(tmp_path):
    path = tmp_path/'calls.comments'
    return path.read_text().splitlines() if path.exists() else []


@pytest.mark.parametrize("routes,probed,comments", [
    ("", False, None), ("pca2", False, None), ("version", False, None), ("pca2,version", False, None),
    ("pca2,comments", False, None), ("votesRead", False, None),
    ("votesShadow", True, "0"), ("pca2,votesShadow", True, "0"), (" pca2 votesShadow ", True, "0"),
    ("pca2,version,votesShadow", True, "0"), ("votesRead,votesShadow", True, "0"),
    ("commentsShadow", True, "1"), ("pca2,commentsShadow", True, "1"), (" pca2 commentsShadow ", True, "1"),
    ("pca2,comments,commentsShadow", True, "1"),
    ("pca2,votesShadow,commentsShadow", True, "1"), ("commentsShadow,votesShadow", True, "1"),
    ("pca2 votesShadow commentsShadow", True, "1"), ("pca2,commentsShadow,commentsShadow", True, "1"),
    ("commentsShadow,postVotes", True, "1"), ("votesShadow,postComments", True, "0"),
    ("commentsShadows", False, None), ("xcommentsShadow", False, None), ("commentsshadow", False, None),
    ("CommentsShadow", False, None), ("pca2,commentShadow", False, None),
])
def test_the_shadow_is_probed_for_either_shadow_and_told_which(tmp_path, routes, probed, comments):
    # A selected route also makes the main polis-api's health required, as before.
    words = routes.replace(',', ' ').split()
    named = bool(words)
    writers = 'postVotes' in words or 'postComments' in words
    p = probe(tmp_path, routes=routes)
    assert p.returncode == 0, p.stderr
    expected = ['http'] + (['rust'] if named else []) + (['writers'] if writers else []) + (['shadow'] if probed else [])
    assert (tmp_path/'calls').read_text().splitlines() == expected * 3
    assert p.stdout.count('polis-api-shadow health ok') == (3 if probed else 0)
    assert comment_arguments(tmp_path) == ([comments] * 3 if probed else [])


@pytest.mark.parametrize("routes", ["commentsShadow", "pca2,votesShadow,commentsShadow"])
@pytest.mark.parametrize("kw", [dict(shadow_http=1), dict(shadow_state='running true none'),
                                dict(shadow_state='exited false none')])
def test_comment_shadow_failure_rejects_validation(tmp_path, routes, kw):
    p = probe(tmp_path, routes=routes, **kw)
    assert p.returncode != 0
    assert 'polis-api-shadow health failed' in p.stderr
    assert 'ValidateService failed' in p.stderr


@pytest.mark.parametrize("routes", ["postComments,commentsShadow", "commentsShadow postComments",
                                    "pca2,votesShadow, postComments ,commentsShadow"])
def test_comment_shadow_with_a_live_comment_route_is_refused_before_polling(tmp_path, routes):
    p = probe(tmp_path, routes=routes)
    assert p.returncode != 0
    assert 'commentsShadow and postComments' in p.stderr
    assert not (tmp_path/'calls').exists()


# With postVotes selected, the deploy check reads from Compose what the box's
# settings ask of the vote writer (its switches, its conversation list's mode
# and count) and hands it to polis-api's health check as a fourth argument, on
# every poll. Not selected, it reads nothing more and the health check is
# called with its three arguments, exactly as before.
def rust_arguments(tmp_path):
    path = tmp_path/'calls.rust'
    return path.read_text().splitlines() if path.exists() else []


def writers_arguments(tmp_path):
    path = tmp_path/'calls.writers'
    return path.read_text().splitlines() if path.exists() else []


@pytest.mark.parametrize("routes", ["postVotes", "pca2,postVotes", " pca2 postVotes ",
                                    "postVotes,commentsShadow", "postVotes,postVotes"])
def test_the_vote_writer_is_told_what_the_settings_ask(tmp_path, routes):
    settings = '{"identityNoWrite":false,"firstContact":false,"wait":false,"conversations":{"mode":"list","count":2}}'
    p = probe(tmp_path, routes=routes, writer_settings=settings)
    assert p.returncode == 0, p.stderr
    # polis-api gets its 3 args (version last); polis-api-writers gets the 4th settings arg.
    assert rust_arguments(tmp_path) == ['9 2.0.0'] * 3
    assert writers_arguments(tmp_path) == [f'10 {settings}'] * 3
    assert (tmp_path/'calls.jq').read_text().splitlines() == ['writer']


@pytest.mark.parametrize("routes", ["", "pca2", "votesShadow", "postComments", "postVotesX",
                                    "xpostVotes", "PostVotes", "votesRead,comments"])
def test_without_the_vote_writer_nothing_more_is_read_or_passed(tmp_path, routes):
    p = probe(tmp_path, start='1', routes=routes, writer_settings_status=1)
    assert p.returncode == 0, p.stderr
    assert not (tmp_path/'calls.jq').exists()
    # The health check's last argument is the version, as before.
    assert rust_arguments(tmp_path) == ['9 2.0.0'] * 3


# The settings the deploy check passes, as its own jq program reads them from
# the composed model, run by real jq: the writer's own rules, so a value the
# writer refuses is refused here, naming the setting, never read as off. The
# list has no mode for every conversation: the spelling an earlier draft
# reserved for it is malformed, alone or in any position.
def _program(source, start):
    return source.split(start, 1)[1].split("'", 1)[0]


def _writer_settings(environment):
    source = VALIDATE_SERVICE_PATH.read_text()
    program = (_program(source, "VOTE_WRITER_CODES='")
               + _program(source, 'POST_VOTES_EXPECTED=$(compose --profile rust-api config --format json | jq -r "$VOTE_WRITER_CODES"' + "'"))
    model = json.loads(_model(environment))
    done = subprocess.run(["jq", "-r", program], input=json.dumps(model),
                          capture_output=True, text=True, check=True)
    out = done.stdout.strip()
    return json.loads(out) if out.startswith("{") else out


@pytest.mark.parametrize("value, conversations", [
    (None, {"mode": "none", "count": 0}),
    ("", {"mode": "none", "count": 0}),
    ("2demo1", {"mode": "list", "count": 1}),
    ("2demo1,7samplecode", {"mode": "list", "count": 2}),
])
def test_the_settings_passed_name_no_mode_for_every_conversation(value, conversations):
    environment = {"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0"}
    if value is not None:
        environment["POLIS_API_POST_VOTES_CONVERSATIONS"] = value
    assert _writer_settings(environment) == {
        "identityNoWrite": False, "firstContact": False, "wait": False,
        "handBackTopicSelections": False,
        "conversations": conversations}


@pytest.mark.parametrize("value", ["all-conversations", "all-conversations,2demo1", "2demo1,all-conversations",
                                   "2demo1,all-conversations,7sample", "2demo1,2demo1", "2demo1,", ",2demo1",
                                   "2demo1,,7sample", ",", " 2demo1", "2demo1 ", "2de-mo1", "2demo1\n", "x" * 101])
def test_a_malformed_list_is_refused_by_name(value):
    environment = {"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0", "POLIS_API_POST_VOTES_CONVERSATIONS": value}
    assert _writer_settings(environment) == "refused POLIS_API_POST_VOTES_CONVERSATIONS"


# A malformed sub-switch never compares equal to a disabled one: it is refused
# by name, while unset, empty and 0 are off and 1 is on.
@pytest.mark.parametrize("name,key", [("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "identityNoWrite"),
                                      ("POLIS_API_POST_VOTES_FIRST_CONTACT", "firstContact"),
                                      ("POLIS_API_POST_VOTES_WAIT", "wait")])
@pytest.mark.parametrize("value", ["true", "false", "yes", "no", "on", "off", " 0", "0 ", "00", "1\n", "observe"])
def test_a_malformed_sub_switch_is_refused_not_read_as_off(name, key, value):
    environment = {"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0", name: value}
    if name == "POLIS_API_POST_VOTES_FIRST_CONTACT":
        environment["POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"] = "1"
    assert _writer_settings(environment) == f"refused {name}"


@pytest.mark.parametrize("value,on", [(None, False), ("", False), ("0", False), ("1", True)])
def test_a_sub_switch_reads_as_the_writer_reads_it(value, on):
    for name, key in (("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "identityNoWrite"),
                      ("POLIS_API_POST_VOTES_WAIT", "wait")):
        environment = {"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0"}
        if value is not None:
            environment[name] = value
        assert _writer_settings(environment)[key] is on


@pytest.mark.parametrize("environment,name", [
    ({"POLIS_API_POST_VOTES": "0"}, "POLIS_API_POST_VOTES"),
    ({}, "POLIS_API_POST_VOTES"),
    ({"POLIS_API_POST_VOTES": "1\n"}, "POLIS_API_POST_VOTES"),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_FIRST_CONTACT": "1"}, "POLIS_API_POST_VOTES_FIRST_CONTACT"),
])
def test_the_writer_and_first_contact_need_what_they_need(environment, name):
    assert _writer_settings(environment) == f"refused {name}"


def _model(environment):
    return json.dumps({"services": {
        "polis-api-writers": {"environment": environment},
        "server": {"environment": {"TOPICAL_COMMENT_RATIO": environment.get("TOPICAL_COMMENT_RATIO")}},
    }})


def _env(value):
    """The running container's creation environment, with the list or without it."""
    base = ["PATH=/usr/local/bin:/usr/bin", "POLIS_API_POST_VOTES=1"]
    return json.dumps(base + ([] if value is None else [f"POLIS_API_POST_VOTES_CONVERSATIONS={value}"]))


# The check's settings refused, the whole validation fails before polling,
# naming the setting, beside a healthy process that reports the switch off.
def test_a_malformed_sub_switch_beside_a_healthy_process_reporting_it_off_fails(tmp_path):
    p = probe(tmp_path, routes='postVotes', real_writer_jq=True,
              writer_model=_model({"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0", "POLIS_API_POST_VOTES_WAIT": "false"}),
              running_env=_env(None))
    assert p.returncode != 0
    assert "The vote writer's requested setting POLIS_API_POST_VOTES_WAIT is malformed" in p.stderr
    assert not (tmp_path/'calls').exists()


def test_a_legitimately_disabled_sub_switch_passes(tmp_path):
    p = probe(tmp_path, routes='postVotes', real_writer_jq=True,
              writer_model=_model({"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0", "POLIS_API_POST_VOTES_WAIT": "0"}),
              running_env=_env(None))
    assert p.returncode == 0, p.stderr
    assert rust_arguments(tmp_path) == ['9 2.0.0'] * 3
    assert writers_arguments(tmp_path) == ['10 {"identityNoWrite":false,"firstContact":false,"wait":false,'
                                           '"handBackTopicSelections":false,'
                                           '"conversations":{"mode":"none","count":0}}'] * 3


# The running container's own list, from the environment it was created with,
# against the requested one: the same set of codes, exactly, or validation
# fails, naming only the setting. Neither list reaches an argument or a line.
@pytest.mark.parametrize("asked,running,same", [
    ("2demo1", "7sample", False),                    # different lists of equal length
    ("2demo1,7sample", "2demo1,8sample", False),
    ("2demo1,7sample", "7sample,2demo1", True),      # reordered equal sets
    ("2demo1,7sample", "2demo1,7sample", True),
    ("2demo1", "2Demo1", False),                     # case-sensitive
    ("2demo1", "2demo1,7sample", False),
    ("2demo1,7sample", "2demo1", False),
    ("2demo1,2demo1", "2demo1", False),              # duplicates
    ("2demo1", "2demo1,2demo1", False),
    ("all-conversations", "all-conversations", False),  # the former selector, in each position
    ("all-conversations,2demo1", "all-conversations,2demo1", False),
    ("2demo1,all-conversations", "2demo1,all-conversations", False),
    ("2demo1,all-conversations,7sample", "2demo1,all-conversations,7sample", False),
    ("all-conversations", "2demo1", False),
    ("2demo1", "all-conversations", False),
    (None, None, True),
    ("", None, True),
    (None, "", True),
    (None, "2demo1", False),
    ("2demo1", None, False),
    ("2demo1 ", "2demo1", False),
])
def test_the_running_list_must_be_the_requested_set(tmp_path, asked, running, same):
    environment = {"POLIS_API_POST_VOTES": "1"}
    if asked is not None:
        environment["POLIS_API_POST_VOTES_CONVERSATIONS"] = asked
    p = probe(tmp_path, routes='postVotes', writer_model=_model(environment), running_env=_env(running))
    assert (p.returncode == 0) == same, p.stderr
    if not same:
        assert ("POLIS_API_POST_VOTES_CONVERSATIONS is not the list the running vote writer started with"
                in p.stderr)
        assert 'ValidateService failed' in p.stderr
    for code in ("2demo1", "7sample", "8sample", "2Demo1", "all-conversations"):
        assert code not in p.stdout + p.stderr
        assert code not in "".join(rust_arguments(tmp_path))
        assert code not in "".join(writers_arguments(tmp_path))


@pytest.mark.parametrize("asked_env,proxy_env_extra,same", [
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1"}, ["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1"], True),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1"}, ["POLIS_API_POST_VOTES_CONVERSATIONS=7sample"], False),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1"}, [], False),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1", "POLIS_API_POST_VOTES_WAIT": "1"},
     ["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1", "POLIS_API_POST_VOTES_WAIT=1"], True),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1", "POLIS_API_POST_VOTES_WAIT": "1"},
     ["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1"], False),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1"},
     ["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=0"], False),
    ({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1", "POLIS_API_POST_VOTES_FIRST_CONTACT": "1"},
     ["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1"], False),
])
def test_proxy_vote_settings_must_match_writers_service(tmp_path, asked_env, proxy_env_extra, same):
    writer_running = json.dumps(["PATH=/usr/bin", *[f"{k}={v}" for k, v in asked_env.items()]])
    proxy_running = json.dumps(["PATH=/usr/bin", *proxy_env_extra])
    p = probe(tmp_path, routes='postVotes', writer_model=_model(asked_env),
              running_env=writer_running, proxy_env=proxy_running)
    assert (p.returncode == 0) == same, p.stderr
    if not same:
        assert "POLIS_API_POST_VOTES_* on nginx-proxy do not match polis-api-writers" in p.stderr
    for code in ("2demo1", "7sample"):
        assert code not in p.stdout + p.stderr


def test_the_list_is_compared_only_with_the_vote_writer_selected(tmp_path):
    p = probe(tmp_path, start='1', routes='pca2', writer_settings_status=1,
              writer_model=_model({"POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1"}), running_env=_env("7sample"))
    assert p.returncode == 0, p.stderr


def test_settings_that_cannot_be_read_fail_before_polling(tmp_path):
    p = probe(tmp_path, routes='postVotes', writer_settings_status=1)
    assert p.returncode != 0
    assert not (tmp_path/'calls').exists()


def test_both_refusals_name_the_vote_pair_first(tmp_path):
    p = probe(tmp_path, routes='votesShadow,postVotes,commentsShadow,postComments')
    assert p.returncode != 0
    assert 'votesShadow and postVotes' in p.stderr
    assert not (tmp_path/'calls').exists()


# The read shadows (votesReadShadow, commentsReadShadow, nextCommentShadow) run
# in a service of their own, polis-api-shadow-reads. Selected, its health is
# required on every poll, after the write shadows' service's when that is
# selected too, and its predicate is told, as its last three arguments,
# which lanes must be built ("1") and which must not ("0").
def read_arguments(tmp_path):
    path = tmp_path/'calls.reads'
    return path.read_text().splitlines() if path.exists() else []


@pytest.mark.parametrize("routes,write,lanes", [
    ("votesReadShadow", False, "1 0 0"), ("commentsReadShadow", False, "0 1 0"), ("nextCommentShadow", False, "0 0 1"),
    (" pca2 nextCommentShadow ", False, "0 0 1"), ("votesReadShadow,votesReadShadow", False, "1 0 0"),
    ("votesReadShadow,commentsReadShadow,nextCommentShadow", False, "1 1 1"),
    ("pca2,votesShadow,commentsShadow,votesReadShadow,commentsReadShadow,nextCommentShadow", True, "1 1 1"),
    ("votesShadow,nextCommentShadow", True, "0 0 1"), ("postVotes,votesReadShadow", False, "1 0 0"),
    ("comments,votesReadShadow", False, "1 0 0"), ("votesRead,commentsReadShadow", False, "0 1 0"),
])
def test_the_read_shadow_is_probed_three_times_and_told_which_lanes(tmp_path, routes, write, lanes):
    words = routes.replace(',', ' ').split()
    writers = 'postVotes' in words or 'postComments' in words
    p = probe(tmp_path, routes=routes)
    assert p.returncode == 0, p.stderr
    expected = ['http', 'rust'] + (['writers'] if writers else []) + (['shadow'] if write else []) + ['reads']
    assert (tmp_path/'calls').read_text().splitlines() == expected * 3
    assert p.stdout.count('polis-api-shadow-reads health ok') == 3
    assert read_arguments(tmp_path) == [lanes] * 3


@pytest.mark.parametrize("routes", ["", "pca2", "votesShadow", "pca2,votesShadow,commentsShadow", "votesRead",
                                    "comments", "nextComment", "votesreadshadow", "VotesReadShadow",
                                    "nextCommentShadows", "readShadow", "commentReadShadow"])
def test_unselected_read_shadow_is_not_probed(tmp_path, routes):
    p = probe(tmp_path, start='1', routes=routes, reads_http=1)
    assert p.returncode == 0, p.stderr
    assert 'reads' not in (tmp_path/'calls').read_text().splitlines()
    assert read_arguments(tmp_path) == []


@pytest.mark.parametrize("routes", ["nextCommentShadow", "pca2,votesShadow,votesReadShadow"])
@pytest.mark.parametrize("kw", [dict(reads_http=1), dict(reads_state='running true none'),
                                dict(reads_state='exited false none')])
def test_read_shadow_failure_rejects_validation(tmp_path, routes, kw):
    p = probe(tmp_path, routes=routes, **kw)
    assert p.returncode != 0
    assert 'polis-api-shadow-reads health failed' in p.stderr
    assert 'ValidateService failed' in p.stderr


@pytest.mark.parametrize("routes,message", [
    ("votesRead,votesReadShadow", "votesReadShadow and votesRead"),
    ("comments commentsReadShadow", "commentsReadShadow and comments"),
    ("pca2, nextComment ,nextCommentShadow", "nextCommentShadow and nextComment"),
])
def test_read_shadow_with_its_read_route_is_refused_before_polling(tmp_path, routes, message):
    p = probe(tmp_path, routes=routes)
    assert p.returncode != 0
    assert f'{message} cannot be selected together' in p.stderr
    assert not (tmp_path/'calls').exists()


# A selected derived worker remains optional. Switched off, its container
# must be absent, including stopped containers, before a downgrade is safe.
@pytest.mark.parametrize('line', [None, 'POLIS_JOBS_DERIVED_WORKER=0', 'POLIS_JOBS_DERIVED_WORKER=true',
                                  '# POLIS_JOBS_DERIVED_WORKER=1'])
def test_the_derived_worker_switched_off_checks_absence_silently(tmp_path, line):
    if line is not None:
        (tmp_path/'.env').write_text(line + '\n')
    p = probe(tmp_path, role='delphi')
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls.ps').read_text().split() == ['delphi', 'math-python'] * 3 + ['delphi-derived-worker']
    assert 'derived' not in p.stdout + p.stderr


@pytest.mark.parametrize('absent,running', [('', True), ('delphi-derived-worker', False)])
def test_the_derived_worker_switched_on_is_reported_and_never_required(tmp_path, absent, running):
    (tmp_path/'.env').write_text('POLIS_JOBS_DERIVED_WORKER=1\n')
    p = probe(tmp_path, role='delphi', absent=absent)
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls.ps').read_text().split() == ['delphi', 'math-python'] * 3 + ['delphi-derived-worker']
    if running:
        assert 'delphi-derived-worker running (POLIS_JOBS_DERIVED_WORKER=1)' in p.stdout
    else:
        assert 'delphi-derived-worker is not running although POLIS_JOBS_DERIVED_WORKER=1' in p.stderr


def test_the_derived_worker_line_on_a_web_box_says_nothing(tmp_path):
    (tmp_path/'.env').write_text('POLIS_JOBS_DERIVED_WORKER=1\n')
    p = probe(tmp_path, role='server')
    assert p.returncode == 0, p.stderr
    assert 'derived' not in p.stdout + p.stderr


@pytest.mark.parametrize('line', [None, 'POLIS_JOBS_DERIVED_WORKER=0',
                                  'POLIS_JOBS_DERIVED_WORKER=true',
                                  '# POLIS_JOBS_DERIVED_WORKER=1'])
@pytest.mark.parametrize('kw,message', [
    ({'derived_leftover': True}, 'still exists with its switch off'),
    ({'derived_inventory_status': 1}, 'Cannot verify delphi-derived-worker removal'),
])
def test_worker_off_requires_successful_inventory_and_no_container(tmp_path, line, kw, message):
    if line is not None:
        (tmp_path/'.env').write_text(line + '\n')
    p = probe(tmp_path, role='delphi', **kw)
    assert p.returncode != 0
    assert message in p.stderr
    assert 'older release' in p.stderr
    assert 'ValidateService passed' not in p.stdout
    tries = 3 if kw.get('derived_inventory_status') else 1
    assert (tmp_path/'calls.inventory').read_text().splitlines() == [
        'ps -a -q delphi-derived-worker'] * tries
    # Two readiness waits, then only the waits between failed inventories.
    assert (tmp_path/'calls.sleep').read_text().splitlines() == ['2'] * (2 + tries - 1)


@pytest.mark.parametrize('role', ['server', 'math', 'delphi-large', 'delphi-worker'])
def test_other_roles_do_not_check_derived_container_absence(tmp_path, role):
    p = probe(tmp_path, role=role, derived_leftover=True, derived_inventory_status=1)
    assert p.returncode == 0, p.stderr
    assert not (tmp_path/'calls.inventory').exists()
    assert 'derived' not in p.stdout + p.stderr


@pytest.mark.parametrize('failures', [1, 2])
@pytest.mark.parametrize('leftover', [False, True])
def test_worker_inventory_recovers_without_hiding_a_leftover(tmp_path, failures, leftover):
    p = probe(tmp_path, role='delphi', derived_inventory_failures=failures,
              derived_leftover=leftover)
    assert (p.returncode != 0) == leftover, p.stderr
    assert (tmp_path/'calls.inventory').read_text().splitlines() == [
        'ps -a -q delphi-derived-worker'] * (failures + 1)
    assert (tmp_path/'calls.sleep').read_text().splitlines() == ['2'] * (2 + failures)
    assert 'Cannot verify' not in p.stderr
    if leftover:
        assert 'still exists with its switch off' in p.stderr
        assert 'ValidateService passed' not in p.stdout
    else:
        assert 'ValidateService passed for delphi' in p.stdout
        assert 'derived' not in p.stdout + p.stderr


def test_worker_inventory_does_not_try_a_fourth_time(tmp_path):
    # The fourth inventory would succeed; the third failure must still stop.
    p = probe(tmp_path, role='delphi', derived_inventory_failures=3)
    assert p.returncode != 0
    assert 'Cannot verify delphi-derived-worker removal' in p.stderr
    assert 'ValidateService passed' not in p.stdout
    assert (tmp_path/'calls.inventory').read_text().splitlines() == [
        'ps -a -q delphi-derived-worker'] * 3
    assert (tmp_path/'calls.sleep').read_text().splitlines() == ['2'] * 4

@pytest.mark.parametrize("ids,accepted", [("one", True), ("one\ntwo", False)])
def test_selected_report_jobs_have_only_one_local_consumer(tmp_path, ids, accepted):
    (tmp_path / ".env").write_text("POLIS_JOBS_DERIVED_WORKER=1\nPOLIS_JOBS_TOPIC_REPORT_TEXT=1\n")
    proc = probe(tmp_path, role="delphi", derived_ids=ids)
    assert (proc.returncode == 0) == accepted
    assert ("Multiple delphi-derived-worker" in proc.stderr) != accepted

@pytest.mark.parametrize("requested,actual,valid", [("1", "1", True), ("1", "0", False), ("0", "1", False), ("1", "", False)])
def test_running_worker_has_the_requested_report_scope(tmp_path, requested, actual, valid):
    (tmp_path / ".env").write_text(f"POLIS_JOBS_DERIVED_WORKER=1\nPOLIS_JOBS_DERIVED_REPORT_ONLY={requested}\n")
    proc = probe(tmp_path, role="delphi", running_scope=actual, requested_scope=requested)
    assert (proc.returncode == 0) == valid
    if not valid:
        assert "POLIS_JOBS_DERIVED_REPORT_ONLY" in proc.stderr


# --- Writers' service off-state and selection checks (validate_service.sh) ---

@pytest.mark.parametrize("routes", [
    "",
    "pca2",
    "pca2,votesShadow,commentsShadow",
    "pca2,votesShadow,commentsShadow,delphiTopicMap,commentsReadShadow,nextCommentShadow",
])
def test_server_ready_skips_writers_service_when_no_writer_selected(tmp_path, routes):
    # With no writer selected, polis-api-writers is neither queried nor required,
    # even when the container is absent and its health probe would fail.
    p = probe(tmp_path, start='1', routes=routes, absent='polis-api-writers', writers_http=1)
    assert p.returncode == 0, p.stderr
    assert 'polis-api-writers' not in (tmp_path/'calls.ps').read_text().splitlines()
    assert 'writers' not in (tmp_path/'calls').read_text().splitlines()
    assert writers_arguments(tmp_path) == []


@pytest.mark.parametrize("routes,has_votes", [
    ("postComments", False),
    ("pca2,postComments", False),
    ("postVotes,postComments", True),
])
def test_server_ready_requires_writers_service_when_any_writer_selected(tmp_path, routes, has_votes):
    settings = '{"identityNoWrite":false,"firstContact":false,"wait":false,"conversations":{"mode":"none","count":0}}'
    p = probe(tmp_path, routes=routes, writer_settings=settings)
    assert p.returncode == 0, p.stderr
    assert (tmp_path/'calls').read_text().splitlines().count('writers') == 3
    if has_votes:
        assert writers_arguments(tmp_path) == [f'10 {settings}'] * 3
    else:
        assert writers_arguments(tmp_path) == ['9 2.0.0'] * 3
        assert not (tmp_path/'calls.jq').exists()


@pytest.mark.parametrize("routes", ["postVotes", "postComments", "postVotes,postComments"])
def test_server_ready_fails_when_selected_writers_service_is_absent(tmp_path, routes):
    p = probe(tmp_path, routes=routes, absent='polis-api-writers')
    assert p.returncode != 0
    assert 'polis-api-writers health failed' in p.stderr
    assert 'ValidateService failed' in p.stderr


@pytest.mark.parametrize("ratio,expect", json.loads(
    (VALIDATE_SERVICE_PATH.parents[1] / "queue-rs/polis-api/tests/topical_ratios.json").read_text()
))
def test_topical_ratio_sets_expected_topic_handback_check(ratio, expect):
    env = {"POLIS_API_POST_VOTES": "1"}
    if ratio is not None:
        env["TOPICAL_COMMENT_RATIO"] = ratio
    got = _writer_settings(env)
    if expect is None:
        assert got == "refused TOPICAL_COMMENT_RATIO"
    else:
        assert got["handBackTopicSelections"] is expect


@pytest.mark.parametrize("server", [None, {}, {"environment": {}},
                                    {"environment": {"TOPICAL_COMMENT_RATIO": "0.36"}}])
def test_topical_ratio_mismatch_between_server_and_writer_is_refused(server):
    source = VALIDATE_SERVICE_PATH.read_text()
    program = (_program(source, "VOTE_WRITER_CODES='")
               + _program(source, 'POST_VOTES_EXPECTED=$(compose --profile rust-api config --format json | jq -r "$VOTE_WRITER_CODES"' + "'"))
    model = {
        "services": {
            "polis-api-writers": {"environment": {"POLIS_API_POST_VOTES": "1", "TOPICAL_COMMENT_RATIO": "0"}},
        }
    }
    if server is not None:
        model["services"]["server"] = server
    done = subprocess.run(["jq", "-r", program], input=json.dumps(model),
                          capture_output=True, text=True, check=True)
    assert done.stdout.strip() == "refused TOPICAL_COMMENT_RATIO"
