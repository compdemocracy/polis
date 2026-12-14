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

def probe(tmp_path, role='server', state='running false none', http=0, missing=False, drain=0, start='0', routes='', rust_http=0, rust_state='running false none', writers_http=0, writers_state='running false none', config_status=0, shadow_http=0, shadow_state='running false none', reads_http=0, reads_state='running false none', hook=None, absent='', derived_leftover=False, derived_inventory_status=0, derived_inventory_failures=0, derived_ids="owned", running_scope="0", requested_scope="0", writer_settings='{"writer":"settings"}', writer_settings_status=0, writer_model=None, running_env='[]', nginx_running_env=None, nginx_pre_route_js_ok=True, live_upstreams=None, live_locations=None, real_writer_jq=False):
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
       case "${@: -1}" in delphi-derived-worker) echo "$DERIVED_IDS";; polis-api) echo rust;; polis-api-writers) echo writers;; nginx-proxy) echo proxy;; polis-api-shadow) echo shadow;; polis-api-shadow-reads) echo reads;; *) echo owned;; esac ;; esac ;;
 exec) case "$*" in *polis-api:5100*) echo rust >> "$CALLS"; echo "$# ${@: -1}" >> "$CALLS.rust"; exit "$RUST_HTTP";;
       *polis-api-writers:5103*) echo writers >> "$CALLS"; echo "$# ${@: -1}" >> "$CALLS.writers"; exit "$WRITERS_HTTP";;
       *polis-api-shadow-reads:5102*) echo reads >> "$CALLS"; echo "${@: -3}" >> "$CALLS.reads"; exit "$READS_HTTP";;
       *polis-api-shadow:5101*) echo shadow >> "$CALLS"; echo "${!#}" >> "$CALLS.comments"; exit "$SHADOW_HTTP";;
       *) echo http >> "$CALLS"; exit "$HTTP_STATUS";; esac ;;
 *) exit 90 ;; esac''',
        # The vote writer's list comparison (jq -se) is run by real jq, on what
        # the fakes print: the composed model (WRITER_MODEL) and the running
        # container's creation environment (RUNNING_ENV). With real_writer_jq,
        # so is the reading of the requested settings.
        'jq':'''if [ "$1" = -se ] || [ "$1" = -Rs ]; then PATH=/usr/bin:/bin exec jq "$@"; fi
if [ "$REAL_WRITER_JQ" = 1 ]; then case "$*" in *POLIS_API_POST_VOTES_CONVERSATIONS*) PATH=/usr/bin:/bin exec jq "$@";; esac; fi
cat >/dev/null
case "$*" in *x-derived-report-only*) echo "$REQUESTED_SCOPE";; *POLIS_API_START*) echo "$START";;
  *POLIS_API_POST_VOTES_CONVERSATIONS*) echo writer >> "$CALLS.jq"; [ "$WRITER_SETTINGS_STATUS" = 0 ] || exit "$WRITER_SETTINGS_STATUS"; echo "$WRITER_SETTINGS";;
  *) echo "$ROUTES";; esac''',
        'docker':'''case "$*" in "exec proxy sh -c "*vote-pre-route.js*) [ "$NGINX_PRE_ROUTE_JS_OK" = 1 ]; exit $?;; "exec proxy cat /etc/nginx/rust-api/upstreams.conf") cat "$LIVE_UPSTREAMS_FILE";; "exec proxy cat /etc/nginx/rust-api/locations.conf") cat "$LIVE_LOCATIONS_FILE";; *"json .Config.Env"*" proxy") echo "$NGINX_RUNNING_ENV";; *"json .Config.Env"*) echo "$RUNNING_ENV";; *POLIS_JOBS_DERIVED_REPORT_ONLY*) echo "$RUNNING_SCOPE";; *' rust') echo "$RUST_STATE";; *' writers') echo "$WRITERS_STATE";; *' shadow') echo "$SHADOW_STATE";; *' reads') echo "$READS_STATE";; *Health*) echo "$STATE";; *) echo 'running false';; esac''',
        'systemctl':'''n=0; [ ! -f "$COUNT" ] || n=$(cat "$COUNT"); n=$((n+1)); echo "$n" > "$COUNT"; [ "$n" -gt "$DRAIN" ]''',
    }
    for name,body in fakes.items():
        f=bin_dir/name;f.write_text('#!/bin/bash\n'+body+'\n');f.chmod(0o755)
    if writer_model is None:
        writer_model = _model({})
    if nginx_running_env is None:
        arr = json.loads(running_env)
        if not any(item.startswith("POLIS_API_POST_VOTES_CONVERSATIONS=") for item in arr):
            arr = arr + ["POLIS_API_POST_VOTES_CONVERSATIONS="]
        nginx_running_env = json.dumps(arr)
    def _env_lookup(arr_json, key, default=""):
        val = default
        for item in json.loads(arr_json):
            if item.startswith(key + "="):
                val = item[len(key) + 1:]
        return val
    if live_upstreams is None:
        lc = _env_lookup(nginx_running_env, "POLIS_API_POST_VOTES_CONVERSATIONS", "")
        li = "1" if _env_lookup(nginx_running_env, "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "") == "1" else "0"
        lf = "1" if _env_lookup(nginx_running_env, "POLIS_API_POST_VOTES_FIRST_CONTACT", "") == "1" else "0"
        live_upstreams = (
            'map $uri $polis_api_vote_target {\n    default "";\n    /api/v3/votes polis-api-writers:5103;\n}\n'
            'js_import polis_vote_pre_route from /etc/nginx/vote-pre-route.js;\n'
            f'map $uri $polis_vote_conversations {{\n    default "{lc}";\n}}\n'
            f'map $uri $polis_vote_identity_no_write {{\n    default "{li}";\n}}\n'
            f'map $uri $polis_vote_first_contact {{\n    default "{lf}";\n}}\n'
        )
    if live_locations is None:
        live_locations = (
            'location = /api/v3/votes {\n'
            '    error_page 419 = @polis_api_vote_pre_route;\n'
            '}\n'
            'location @polis_api_vote_write {\n'
            '    proxy_pass http://$polis_api_vote_target;\n'
            '}\n'
            'location @polis_api_vote_pre_route {\n'
            '    js_content polis_vote_pre_route.route;\n'
            '}\n'
        )
    live_up_file = tmp_path / 'live_upstreams.conf'
    live_up_file.write_text(live_upstreams)
    live_loc_file = tmp_path / 'live_locations.conf'
    live_loc_file.write_text(live_locations)
    env=dict(os.environ,WRITER_MODEL=writer_model,RUNNING_ENV=running_env,NGINX_RUNNING_ENV=nginx_running_env,NGINX_PRE_ROUTE_JS_OK=str(int(nginx_pre_route_js_ok)),LIVE_UPSTREAMS_FILE=str(live_up_file),LIVE_LOCATIONS_FILE=str(live_loc_file),REAL_WRITER_JQ=str(int(real_writer_jq)),WRITER_SETTINGS=writer_settings,WRITER_SETTINGS_STATUS=str(writer_settings_status),REQUESTED_SCOPE=requested_scope,RUNNING_SCOPE=running_scope,DERIVED_IDS=derived_ids,PATH=str(bin_dir)+':/usr/bin:/bin',STATE=state,HTTP_STATUS=str(http),START=start,ROUTES=routes,RUST_HTTP=str(rust_http),RUST_STATE=rust_state,WRITERS_HTTP=str(writers_http),WRITERS_STATE=writers_state,CONFIG_STATUS=str(config_status),SHADOW_HTTP=str(shadow_http),SHADOW_STATE=shadow_state,READS_HTTP=str(reads_http),READS_STATE=reads_state,MISSING=str(int(missing)),ABSENT=absent,DERIVED_LEFTOVER=str(int(derived_leftover)),DERIVED_INVENTORY_STATUS=str(derived_inventory_status),DERIVED_INVENTORY_FAILURES=str(derived_inventory_failures),DRAIN=str(drain),COUNT=str(tmp_path/'count'),CALLS=str(tmp_path/'calls'))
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
    model = {"services": {"polis-api-writers": {"environment": environment}}}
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
    environment = {"POLIS_API_POST_VOTES": "1"}
    if value is not None:
        environment["POLIS_API_POST_VOTES_CONVERSATIONS"] = value
    assert _writer_settings(environment) == {
        "identityNoWrite": False, "firstContact": False, "wait": False,
        "conversations": conversations}


@pytest.mark.parametrize("value", ["all-conversations", "all-conversations,2demo1", "2demo1,all-conversations",
                                   "2demo1,all-conversations,7sample", "2demo1,2demo1", "2demo1,", ",2demo1",
                                   "2demo1,,7sample", ",", " 2demo1", "2demo1 ", "2de-mo1", "2demo1\n", "x" * 101])
def test_a_malformed_list_is_refused_by_name(value):
    environment = {"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_CONVERSATIONS": value}
    assert _writer_settings(environment) == "refused POLIS_API_POST_VOTES_CONVERSATIONS"


# A malformed sub-switch never compares equal to a disabled one: it is refused
# by name, while unset, empty and 0 are off and 1 is on.
@pytest.mark.parametrize("name,key", [("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "identityNoWrite"),
                                      ("POLIS_API_POST_VOTES_FIRST_CONTACT", "firstContact"),
                                      ("POLIS_API_POST_VOTES_WAIT", "wait")])
@pytest.mark.parametrize("value", ["true", "false", "yes", "no", "on", "off", " 0", "0 ", "00", "1\n", "observe"])
def test_a_malformed_sub_switch_is_refused_not_read_as_off(name, key, value):
    environment = {"POLIS_API_POST_VOTES": "1", name: value}
    if name == "POLIS_API_POST_VOTES_FIRST_CONTACT":
        environment["POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"] = "1"
    assert _writer_settings(environment) == f"refused {name}"


@pytest.mark.parametrize("value,on", [(None, False), ("", False), ("0", False), ("1", True)])
def test_a_sub_switch_reads_as_the_writer_reads_it(value, on):
    for name, key in (("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "identityNoWrite"),
                      ("POLIS_API_POST_VOTES_WAIT", "wait")):
        environment = {"POLIS_API_POST_VOTES": "1"}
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


def _model(environment, nginx_environment=None):
    proxy_env = {
        "POLIS_API_POST_VOTES_CONVERSATIONS": environment.get("POLIS_API_POST_VOTES_CONVERSATIONS", ""),
        "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": environment.get("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", ""),
        "POLIS_API_POST_VOTES_FIRST_CONTACT": environment.get("POLIS_API_POST_VOTES_FIRST_CONTACT", ""),
    }
    if nginx_environment is not None:
        proxy_env = nginx_environment
    return json.dumps({"services": {
        "polis-api-writers": {"environment": environment},
        "nginx-proxy": {"environment": proxy_env},
    }})


def _env(value):
    """The running container's creation environment, with the list or without it."""
    base = ["PATH=/usr/local/bin:/usr/bin", "POLIS_API_POST_VOTES=1"]
    return json.dumps(base + ([] if value is None else [f"POLIS_API_POST_VOTES_CONVERSATIONS={value}"]))


# The check's settings refused, the whole validation fails before polling,
# naming the setting, beside a healthy process that reports the switch off.
def test_a_malformed_sub_switch_beside_a_healthy_process_reporting_it_off_fails(tmp_path):
    p = probe(tmp_path, routes='postVotes', real_writer_jq=True,
              writer_model=_model({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_WAIT": "false"}),
              running_env=_env(None))
    assert p.returncode != 0
    assert "The vote writer's requested setting POLIS_API_POST_VOTES_WAIT is malformed" in p.stderr
    assert not (tmp_path/'calls').exists()


def test_a_legitimately_disabled_sub_switch_passes(tmp_path):
    p = probe(tmp_path, routes='postVotes', real_writer_jq=True,
              writer_model=_model({"POLIS_API_POST_VOTES": "1", "POLIS_API_POST_VOTES_WAIT": "0"}),
              running_env=_env(None))
    assert p.returncode == 0, p.stderr
    assert rust_arguments(tmp_path) == ['9 2.0.0'] * 3
    assert writers_arguments(tmp_path) == ['10 {"identityNoWrite":false,"firstContact":false,"wait":false,'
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


@pytest.mark.parametrize("nginx_running,should_pass", [
    (["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1", "POLIS_API_POST_VOTES_FIRST_CONTACT=0"], True),
    (["POLIS_API_POST_VOTES_CONVERSATIONS=7other", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1", "POLIS_API_POST_VOTES_FIRST_CONTACT=0"], False),
    (["POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1", "POLIS_API_POST_VOTES_FIRST_CONTACT=0"], False),
    (["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=0", "POLIS_API_POST_VOTES_FIRST_CONTACT=0"], False),
    (["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1", "POLIS_API_POST_VOTES_FIRST_CONTACT=1"], False),
])
def test_running_nginx_proxy_must_carry_the_same_vote_pre_route_settings(tmp_path, nginx_running, should_pass):
    environment = {
        "POLIS_API_POST_VOTES": "1",
        "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1",
        "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
        "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
    }
    p = probe(
        tmp_path,
        routes='postVotes',
        writer_model=_model(environment),
        running_env=json.dumps([
            "POLIS_API_POST_VOTES_CONVERSATIONS=2demo1",
            "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1",
            "POLIS_API_POST_VOTES_FIRST_CONTACT=0",
        ]),
        nginx_running_env=json.dumps(nginx_running),
    )
    assert (p.returncode == 0) == should_pass, p.stderr


def test_live_nginx_include_skew_direct_419_and_missing_script_fail_validation(tmp_path):
    environment = {
        "POLIS_API_POST_VOTES": "1",
        "POLIS_API_POST_VOTES_CONVERSATIONS": "2demo1",
        "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE": "1",
        "POLIS_API_POST_VOTES_FIRST_CONTACT": "0",
    }
    good_env = json.dumps([
        "POLIS_API_POST_VOTES_CONVERSATIONS=2demo1",
        "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1",
        "POLIS_API_POST_VOTES_FIRST_CONTACT=0",
    ])
    def sub(name):
        d = tmp_path / name
        d.mkdir()
        return d

    # (a) writer-only extra code skew
    p = probe(
        sub("writer_skew"), routes='postVotes', writer_model=_model(environment),
        running_env=json.dumps(["POLIS_API_POST_VOTES_CONVERSATIONS=2demo1,7extra"]),
        nginx_running_env=good_env,
    )
    assert p.returncode != 0
    # (b) proxy-only extra code skew in live rendered upstreams.conf
    skew_up = (
        'map $uri $polis_api_vote_target {\n    default "";\n    /api/v3/votes polis-api-writers:5103;\n}\n'
        'js_import polis_vote_pre_route from /etc/nginx/vote-pre-route.js;\n'
        'map $uri $polis_vote_conversations {\n    default "2demo1,7extra";\n}\n'
        'map $uri $polis_vote_identity_no_write {\n    default "1";\n}\n'
        'map $uri $polis_vote_first_contact {\n    default "0";\n}\n'
    )
    p = probe(
        sub("proxy_skew"), routes='postVotes', writer_model=_model(environment),
        running_env=good_env, nginx_running_env=good_env, live_upstreams=skew_up,
    )
    assert p.returncode != 0
    # (c) live locations.conf tampered with direct 419 -> @polis_api_vote_write
    direct_loc = (
        'location = /api/v3/votes {\n'
        '    error_page 419 = @polis_api_vote_write;\n'
        '}\n'
        'location @polis_api_vote_write {\n'
        '    proxy_pass http://$polis_api_vote_target;\n'
        '}\n'
        'location @polis_api_vote_pre_route {\n'
        '    js_content polis_vote_pre_route.route;\n'
        '}\n'
    )
    p = probe(
        sub("direct_419"), routes='postVotes', writer_model=_model(environment),
        running_env=good_env, nginx_running_env=good_env, live_locations=direct_loc,
    )
    assert p.returncode != 0
    # (d) missing /etc/nginx/vote-pre-route.js inside running nginx-proxy
    p = probe(
        sub("missing_js"), routes='postVotes', writer_model=_model(environment),
        running_env=good_env, nginx_running_env=good_env, nginx_pre_route_js_ok=False,
    )
    assert p.returncode != 0
    # (e) live upstreams.conf switch skew (first_contact=1 rendered vs 0 requested)
    fc_skew_up = skew_up.replace('"2demo1,7extra"', '"2demo1"').replace('first_contact {\n    default "0"', 'first_contact {\n    default "1"')
    p = probe(
        sub("fc_skew"), routes='postVotes', writer_model=_model(environment),
        running_env=good_env, nginx_running_env=good_env, live_upstreams=fc_skew_up,
    )
    assert p.returncode != 0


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
