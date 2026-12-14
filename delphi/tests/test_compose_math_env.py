"""Every compose stack must hand delphi the math_env its math engine writes.

The report pipeline reads ``math_main`` / ``math_ptptstats`` scoped by
``math_env`` (see ``tests/test_report_math_env.py``). The delphi service has no
``env_file:``, so ``--env-file`` only feeds ``${...}`` interpolation, never the
container environment, and nothing on the report import path calls
``load_dotenv()``: unless the service block lists ``MATH_ENV``, the report
container falls back to the library default in
``polismath/components/config.py`` regardless of what the stack is configured
for. If that resolves to a different env than the one the math engine
(``math-python``) writes under, ``GroupDataProcessor.get_math_main_by_conversation`` finds no row
and silently synthesises groups from raw votes.

Runs without a docker daemon: the compose files are parsed as YAML and their
``${VAR:-default}`` interpolation is evaluated here, which is what
``docker compose config`` would print. The checkout is located by walking up
from this file (``POLIS_CHECKOUT_DIR`` overrides), because the CI job copies
``delphi/tests`` into the delphi image at ``/app/tests``, where the repo root is
not an ancestor. ``scripts/test-deploy-hooks.sh`` copies the compose files,
hooks and Dockerfile into the explicit checkout root in both CI and local runs.
"""

import json
import os
import re
import shutil
import subprocess
from pathlib import Path

import pytest
import yaml

from polismath.components.config import ConfigManager


COMPOSE_FILES = {
    "docker-compose.yml": "prod",
    "docker-compose.test.yml": "dev",
}
PROBE = "probe-math-env"


def _find_checkout():
    """Directory holding both compose files: $POLIS_CHECKOUT_DIR, else the
    nearest ancestor of this file that has them (the checkout root normally,
    /app when CI has copied them in beside /app/tests). None if unavailable."""
    override = os.environ.get("POLIS_CHECKOUT_DIR")
    candidates = [Path(override)] if override else []
    here = Path(__file__).resolve()
    candidates += [here.parent, *here.parents]
    for candidate in candidates:
        if all((candidate / name).is_file() for name in COMPOSE_FILES):
            return candidate
    return None


CHECKOUT = _find_checkout()
requires_checkout = pytest.mark.skipif(
    CHECKOUT is None,
    reason=(
        f"neither {' nor '.join(COMPOSE_FILES)} was found in $POLIS_CHECKOUT_DIR "
        f"({os.environ.get('POLIS_CHECKOUT_DIR') or 'unset'}) nor in any ancestor of "
        f"{Path(__file__).resolve()} — point POLIS_CHECKOUT_DIR at a Polis checkout"
    ),
)

# ${VAR}, ${VAR:-default}, ${VAR-default}, ${VAR:?err}, ${VAR?err} — the forms
# compose interpolates. `:` variants also treat the empty string as unset.
_INTERPOLATION = re.compile(
    r"\$\{(?P<name>[A-Za-z_][A-Za-z0-9_]*)(?:(?P<op>:-|-|:\?|\?)(?P<arg>[^}]*))?\}"
)


def _interpolate(value: str, env: dict) -> str:
    def replace(match):
        raw = env.get(match["name"])
        unset = raw is None or (raw == "" and (match["op"] or "").startswith(":"))
        if not unset:
            return raw
        return match["arg"] if match["op"] in (":-", "-") else ""

    # The routing queue has a nested default while the worker is disabled.
    if value == "${POLIS_ROUTING_QUEUE_ENV:-${POLIS_MATH_QUEUE_ENV:-math-1}}":
        return env.get("POLIS_ROUTING_QUEUE_ENV") or env.get("POLIS_MATH_QUEUE_ENV") or "math-1"
    return _INTERPOLATION.sub(replace, value)


def _environment(compose_file: str, service: str, env: dict | None = None) -> dict:
    document = yaml.safe_load((CHECKOUT / compose_file).read_text())
    assert service in document["services"], f"{compose_file} defines no {service} service"
    entries = document["services"][service].get("environment") or []
    if isinstance(entries, dict):
        pairs = [(key, value or "") for key, value in entries.items()]
    else:
        pairs = [
            (entry.partition("=")[0], entry.partition("=")[2]) if "=" in entry
            else (entry, (env or {})[entry])
            for entry in entries if "=" in entry or entry in (env or {})
        ]
    return {key: _interpolate(value, env or {}) for key, value in pairs}


@requires_checkout
@pytest.mark.parametrize("compose_file", sorted(COMPOSE_FILES))
def test_delphi_receives_math_env(compose_file):
    assert "MATH_ENV" in _environment(compose_file, "delphi"), (
        f"{compose_file}: the delphi service does not set MATH_ENV, so the report "
        "pipeline would read math rows under the library default instead of this "
        "stack's math_env"
    )


@requires_checkout
@pytest.mark.parametrize("compose_file,default", sorted(COMPOSE_FILES.items()))
def test_delphi_resolves_to_the_stack_default(compose_file, default):
    # MATH_ENV unset in the environment and in the env file.
    assert _environment(compose_file, "delphi")["MATH_ENV"] == default


@requires_checkout
@pytest.mark.parametrize("env", [{}, {"MATH_ENV": PROBE}], ids=["unset", "MATH_ENV-set"])
def test_test_stack_delphi_and_math_agree_on_math_env(env):
    delphi = _environment("docker-compose.test.yml", "delphi", env)
    math = _environment("docker-compose.test.yml", "math-python", env)
    assert math["MATH_ENV"] == env.get("MATH_ENV", "dev")
    assert delphi["MATH_ENV"] == math["MATH_ENV"], (
        "docker-compose.test.yml: delphi reads a different math_env than math-python writes"
    )


@requires_checkout
@pytest.mark.parametrize("compose_file", sorted(COMPOSE_FILES))
def test_math_python_has_a_memory_limit(compose_file):
    # The poller refuses to start when the cgroup reports no memory limit.
    block = yaml.safe_load((CHECKOUT / compose_file).read_text())["services"]["math-python"]
    assert block["deploy"]["resources"]["limits"]["memory"]


@requires_checkout
@pytest.mark.parametrize("compose_file", sorted(COMPOSE_FILES))
def test_the_retired_clojure_engine_is_not_wired(compose_file):
    # The Clojure `math` service is retired; its `prod` rows stay in the
    # database, but nothing in a compose stack builds, runs or labels it.
    document = yaml.safe_load((CHECKOUT / compose_file).read_text())
    assert "math" not in document["services"]
    assert "MATH_ENV_CLOJURE" not in (CHECKOUT / compose_file).read_text()


# --- The served label (docker-compose.yml) ------------------------------------
# The shared MATH_ENV sets the label the readers serve (the server via .env,
# delphi here). The writer does not follow it: math-python writes
# MATH_PYTHON_ENV (default python). So moving the readers (MATH_ENV=python, or
# back to the frozen `prod` rows) never moves the writer.


@requires_checkout
@pytest.mark.parametrize("served", ["prod", "python"], ids=["frozen-prod", "python"])
def test_switch_moves_only_the_readers(served):
    env = {"MATH_ENV": served}
    labels = {
        service: _environment("docker-compose.yml", service, env)["MATH_ENV"]
        for service in ("delphi", "math-python")
    }
    assert labels == {"delphi": served, "math-python": "python"}


@requires_checkout
def test_delphi_does_not_follow_the_shadow_poller_env():
    # docker-compose.yml gives math-python its own write label; reports must
    # follow the server's MATH_ENV (the served label), not the writer's.
    env = {"MATH_ENV": PROBE}
    assert _environment("docker-compose.yml", "delphi", env)["MATH_ENV"] == PROBE
    assert _environment("docker-compose.yml", "math-python", env)["MATH_ENV"] == "python"


BLAS_THREAD_VARS = ("OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS")


@requires_checkout
def test_math_poller_pins_blas_threads_but_report_pipeline_does_not():
    # The poller runs single-threaded BLAS so PCA bits do not depend on thread
    # count; the delphi report service shares the image and keeps its threads.
    poller = _environment("docker-compose.yml", "math-python")
    assert {key: poller.get(key) for key in BLAS_THREAD_VARS} == dict.fromkeys(BLAS_THREAD_VARS, "1")
    delphi = _environment("docker-compose.yml", "delphi")
    assert not set(BLAS_THREAD_VARS) & set(delphi)


@requires_checkout
def test_math_python_forwards_the_served_env_override():
    # scripts/math_poller.py refuses MATH_ENV=prod unless
    # MATH_POLLER_ALLOW_SERVED_ENV=1; compose must pass the override through
    # from the stack env, empty (refusing) by default.
    unset = _environment("docker-compose.yml", "math-python")
    assert unset.get("MATH_POLLER_ALLOW_SERVED_ENV") == "", (
        "docker-compose.yml's math-python service must forward "
        "MATH_POLLER_ALLOW_SERVED_ENV with an empty default"
    )
    env = {"MATH_POLLER_ALLOW_SERVED_ENV": "1"}
    forwarded = _environment("docker-compose.yml", "math-python", env)
    assert forwarded["MATH_POLLER_ALLOW_SERVED_ENV"] == "1"


@requires_checkout
def test_library_default_matches_the_deployed_stack(monkeypatch):
    # With MATH_ENV unset, docker-compose.yml resolves to `prod`; the library
    # default must agree so an unwired container still reads the right rows.
    monkeypatch.delenv("MATH_ENV", raising=False)
    monkeypatch.setattr(ConfigManager, "_instance", None)
    assert (
        ConfigManager.get_config().get("math-env")
        == _environment("docker-compose.yml", "delphi")["MATH_ENV"]
    )


def test_library_default_is_prod(monkeypatch):
    # Compose-independent, so it still runs where the checkout is unavailable.
    monkeypatch.delenv("MATH_ENV", raising=False)
    monkeypatch.setattr(ConfigManager, "_instance", None)
    assert ConfigManager.get_config().get("math-env") == "prod"


# --- Production shadow wiring (scripts/after_install.sh, Delphi role) --------
#
# Production boxes do not pass --profile: each CodeDeploy role starts its
# services BY NAME, and Compose enables the profiles of services named on the
# command line. The shadow poller therefore runs exactly where the Delphi
# role's `up` line names it. CI copies the script into the checkout-shaped
# root ($POLIS_CHECKOUT_DIR) beside the projection-gate inputs.

AFTER_INSTALL = Path("scripts") / "after_install.sh"
# The env lines the deploy hook's comment tells operators to put in the
# production secret; every one must be something math-python actually reads.
SHADOW_SECRET_VARS = (
    "MATH_PYTHON_ENV",
    "DATABASE_SSL_MODE",
    "DELPHI_POLLER_CONTAINER_MEMORY",
    "MATH_CONV_CACHE_CAP",
)


def _find_after_install():
    override = os.environ.get("POLIS_CHECKOUT_DIR")
    candidates = [Path(override)] if override else []
    here = Path(__file__).resolve()
    candidates += [here.parent, *here.parents]
    for candidate in candidates:
        if (candidate / AFTER_INSTALL).is_file():
            return candidate / AFTER_INSTALL
    return None


AFTER_INSTALL_PATH = _find_after_install()
requires_after_install = pytest.mark.skipif(
    AFTER_INSTALL_PATH is None,
    reason=f"{AFTER_INSTALL} not found in $POLIS_CHECKOUT_DIR nor any ancestor of this file",
)

_ROLE_BRANCH = re.compile(r'^(?:if|elif) \[ "\$SERVICE_FROM_FILE" == "(?P<role>[a-z-]+)" \]; then$')


# The hook runs compose through one array that carries the image override files
# ("${COMPOSE[@]}"); the bare binary is still recognized.
_COMPOSE_CALLS = ('"${COMPOSE[@]}"', "sudo /usr/local/bin/docker-compose")


def _is_compose(token: str) -> bool:
    return token == '"${COMPOSE[@]}"' or token.endswith("docker-compose")


# A role may name its services in a bash array (`DELPHI_SERVICES=(delphi
# math-python)`) that its `up` line expands as "${DELPHI_SERVICES[@]}".
_ARRAY_ASSIGNMENT = re.compile(r"^(?P<name>[A-Z_]+)=\((?P<items>[a-z0-9 -]*)\)$")
_ARRAY_EXPANSION = re.compile(r'^"\$\{(?P<name>[A-Z_]+)\[@\]\}"$')


def _role_up_lines() -> dict:
    """{role: [compose `up` command tokens, ...]} for each top-level role branch
    of the deploy hook, with the role's array expansions replaced by the
    array's items; comments are ignored."""
    roles, current, arrays = {}, None, {}
    for line in AFTER_INSTALL_PATH.read_text().splitlines():
        match = _ROLE_BRANCH.match(line)
        if match:
            current = match["role"]
            roles[current], arrays = [], {}
            continue
        if line.startswith(("else", "fi")):
            current = None
            continue
        assignment = _ARRAY_ASSIGNMENT.match(line.split("#", 1)[0].strip())
        if current and assignment:
            arrays[assignment["name"]] = assignment["items"].split()
            continue
        code = line.split("#", 1)[0].split()
        command = code[1:] if code[:1] == ["sudo"] else code
        if current and command[:1] and _is_compose(command[0]) and "up" in command:
            expanded = []
            for token in code:
                expansion = _ARRAY_EXPANSION.match(token)
                if expansion and expansion["name"] != "COMPOSE":
                    assert expansion["name"] in arrays, f"the {current} role expands {token} before assigning it"
                    expanded += arrays[expansion["name"]]
                else:
                    expanded.append(token)
            roles[current].append(expanded)
    return roles


def _services_named(tokens: list) -> set:
    after_up = tokens[tokens.index("up") + 1 :]
    return {token for token in after_up if not token.startswith("-")}


@requires_after_install
def test_delphi_role_starts_delphi_and_the_shadow_poller():
    roles = _role_up_lines()
    assert len(roles.get("delphi", [])) == 1, "the delphi role must have exactly one compose up line"
    (line,) = roles["delphi"]
    assert _services_named(line) == {"delphi", "math-python"}
    assert {"-d", "--no-build", "--force-recreate"} <= set(line)
    assert "--build" not in line
    # Images are pulled by digest before this branch; nothing is built on the
    # box, and the old services serve until they are replaced.
    body = _role_bodies()["delphi"]
    assert not [l for l in body if l.startswith(_COMPOSE_CALLS) and " build" in l]
    down = next(i for i, l in enumerate(body) if l.startswith(_COMPOSE_CALLS) and l.split()[-1] == "down")
    up = next(i for i, l in enumerate(body) if l.startswith(tuple(c + " up " for c in _COMPOSE_CALLS)))
    assert down < up


@requires_after_install
def test_only_the_delphi_role_starts_the_shadow_poller():
    # Two pollers on one label would both write every zid.
    roles = _role_up_lines()
    assert {"server", "math", "delphi"} <= set(roles)
    starting = {role for role, lines in roles.items() if any("math-python" in _services_named(l) for l in lines)}
    assert starting == {"delphi"}


@requires_after_install
def test_the_retired_math_role_starts_nothing():
    # A box still tagged `math` must neither start the removed Clojure service
    # nor fall through to the hook's start-everything catch-all.
    roles = _role_up_lines()
    assert roles.get("math") == []


@requires_after_install
def test_deploy_hook_does_not_rely_on_profile_flags():
    # Activation comes from naming the service; a --profile flag would start
    # every service in that profile on whichever role carried it.
    for lines in _role_up_lines().values():
        for line in lines:
            assert not any(token.startswith("--profile") for token in line)


@requires_after_install
@requires_checkout
def test_secret_lines_named_by_the_hook_are_read_by_math_python():
    text = AFTER_INSTALL_PATH.read_text()
    block = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())["services"]["math-python"]
    raw = yaml.safe_dump(block)
    for name in SHADOW_SECRET_VARS:
        assert f"{name}=" in text, f"after_install.sh no longer names {name} for the secret"
        assert "${" + name + ":-" in raw, f"math-python does not read ${{{name}}}"
    # The hook must say the served-label override stays unset.
    assert "MATH_POLLER_ALLOW_SERVED_ENV" in text


@requires_checkout
@pytest.mark.parametrize("env", [{}, {"MATH_ENV": PROBE}, {"MATH_ENV": "prod"}], ids=["unset", "probe", "prod"])
def test_math_python_label_is_python_when_math_python_env_unset(env):
    assert "MATH_PYTHON_ENV" not in env
    assert _environment("docker-compose.yml", "math-python", env)["MATH_ENV"] == "python"


def _math_python_memory() -> str:
    block = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())["services"]["math-python"]
    return block["deploy"]["resources"]["limits"]["memory"]


@requires_checkout
def test_math_python_memory_limit_reads_delphi_poller_container_memory():
    raw = _math_python_memory()
    assert raw == "${DELPHI_POLLER_CONTAINER_MEMORY:-16g}"
    assert _interpolate(raw, {}) == "16g"
    assert _interpolate(raw, {"DELPHI_POLLER_CONTAINER_MEMORY": "6g"}) == "6g"
    # Delphi's own cap is a different variable; setting it must not move the poller's.
    assert _interpolate(raw, {"DELPHI_CONTAINER_MEMORY": "8g"}) == "16g"


# --- Pre-switch backfill (P-070) ---------------------------------------------
# The backfill runs inside math-python, off unless the secret sets
# MATH_BACKFILL=1; switching it on or off is a secret change and a redeploy.


@requires_checkout
def test_math_python_backfill_is_off_by_default_and_its_settings_parse():
    from polismath.poller.backfill import ENV_NAMES, BackfillConfig

    env = _environment("docker-compose.yml", "math-python", {})
    forwarded = {k: v for k, v in env.items() if k.startswith("MATH_BACKFILL")}
    assert set(forwarded) <= set(ENV_NAMES.values())
    config = BackfillConfig.from_env(forwarded)
    assert not config.enabled
    assert config.source_env == "prod" and config.concurrency == 1
    assert config.gate_after_largest == 10 and not config.gate_approved
    # No extra per-job ceiling by default: the shared memory budget decides.
    assert config.memory_ceiling_mb == 0
    # Source-ahead stays unresolved (excluded, counted) until a ruling.
    assert config.source_ahead_ruling == "unresolved" and not config.accept_source_ahead
    ruled = BackfillConfig.from_env(_environment(
        "docker-compose.yml", "math-python",
        {"MATH_BACKFILL_SOURCE_AHEAD_RULING": "accept_input"}))
    assert ruled.accept_source_ahead

    on = BackfillConfig.from_env(
        _environment("docker-compose.yml", "math-python", {"MATH_BACKFILL": "1"})
    )
    assert on.enabled and on.state_path == "/app/backfill-state/state.json"


@requires_checkout
def test_math_python_keeps_backfill_state_on_a_named_volume():
    document = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())
    block = document["services"]["math-python"]
    assert "math-backfill-state:/app/backfill-state" in block.get("volumes", [])
    assert "math-backfill-state" in document["volumes"]
    assert block.get("profiles") == ["math-python"]


@requires_checkout
def test_math_python_forwards_the_shared_memory_admission_settings(monkeypatch):
    """Every compute path in math-python reserves against the cgroup limit
    (the deploy.resources limit) minus a headroom; the settings parse."""
    from polismath.poller.service import PollerConfig

    env = _environment("docker-compose.yml", "math-python", {})
    assert env["MATH_POLLER_MEMORY_HEADROOM"] == "0.15"
    assert env["MATH_CONV_CACHE_MB"] == ""
    for key, value in env.items():
        if key.startswith(("MATH_POLLER_MEM", "MATH_CONV_CACHE")):
            monkeypatch.setenv(key, value)
    cfg = PollerConfig.from_env()
    assert cfg.memory_headroom == 0.15 and cfg.conv_cache_mb is None
    assert (cfg.mem_per_mcell_mb, cfg.mem_per_vote_row_bytes, cfg.mem_safety) == (133, 1000, 1.15)
    assert cfg.mem_job_floor_mb == 64


# --- LLM selection keys (delphi service) --------------------------------------
# The delphi service has no env_file, so a provider/model key the code reads is
# invisible unless the service block lists it: a deployment env document that
# sets LLM_PROVIDER or ANTHROPIC_TOPIC_MODEL would otherwise be silently ignored
# and topic naming would fall back to ANTHROPIC_MODEL.

# key -> value the container sees when the stack leaves it unset. Each default
# must be one the code accepts: TOPIC_BATCH_MAX_WAIT_SECONDS is parsed with
# float() and SENTENCE_TRANSFORMER_MODEL is used as given, so neither may be "".
LLM_SELECTION_DEFAULTS = {
    "LLM_PROVIDER": "anthropic",
    "ANTHROPIC_MODEL": "",
    "ANTHROPIC_TOPIC_MODEL": "",
    "TOPIC_BATCH_MAX_WAIT_SECONDS": "1800",
    "SENTENCE_TRANSFORMER_MODEL": "ibm-granite/granite-embedding-311m-multilingual-r2",
    "OLLAMA_HOST": "",
    "OLLAMA_ENDPOINT": "",
    "OLLAMA_MODEL": "",
}
_LLM_KEY_READ = re.compile(
    r"""(?:environ\.get|getenv|environ\[)\(?\s*["'](?P<key>(?:LLM_|ANTHROPIC_|OLLAMA_)[A-Z_]+|SENTENCE_TRANSFORMER_MODEL|TOPIC_BATCH_[A-Z_]+)["']"""
)
# Read by the code but not a selection knob: the API key is already forwarded
# on its own line and checked below as part of the environment block.
_NOT_SELECTION = {"ANTHROPIC_API_KEY"}


def _llm_keys_read_by_delphi() -> set:
    """Every LLM-selection key some Delphi module reads, found by scanning the
    source beside tests/ (the delphi dir in a checkout, /app in the CI image)."""
    root = Path(__file__).resolve().parent.parent
    keys = set()
    for path in root.rglob("*.py"):
        parts = path.relative_to(root).parts
        # Skip the tests and any installed packages (a local .venv, site-packages).
        if "tests" in parts or "site-packages" in parts or any(p.startswith(".") for p in parts):
            continue
        keys |= {m["key"] for m in _LLM_KEY_READ.finditer(path.read_text(errors="ignore"))}
    return keys - _NOT_SELECTION


def test_every_llm_key_the_code_reads_is_listed_here():
    read = _llm_keys_read_by_delphi()
    assert {"LLM_PROVIDER", "ANTHROPIC_TOPIC_MODEL"} <= read, "source scan found nothing"
    assert read <= set(LLM_SELECTION_DEFAULTS), (
        f"Delphi reads {sorted(read - set(LLM_SELECTION_DEFAULTS))} but this test "
        "(and docker-compose.yml's delphi service) does not forward them"
    )


@requires_checkout
@pytest.mark.parametrize("key", sorted(LLM_SELECTION_DEFAULTS))
def test_delphi_forwards_llm_selection_key(key):
    probe = f"probe-{key.lower()}"
    forwarded = _environment("docker-compose.yml", "delphi", {key: probe})
    assert forwarded.get(key) == probe, (
        f"docker-compose.yml's delphi service does not forward {key}; a value set "
        "in .env or the deployment env document never reaches the container"
    )


@requires_checkout
def test_delphi_llm_selection_defaults_when_unset():
    env = _environment("docker-compose.yml", "delphi", {})
    assert {key: env.get(key) for key in LLM_SELECTION_DEFAULTS} == LLM_SELECTION_DEFAULTS
    assert "ANTHROPIC_API_KEY" in env


# --- Datadog tracer gate (delphi image CMD) -----------------------------------
# The job poller runs under ddtrace-run only when DD_TRACE_ENABLED=true. With no
# Datadog agent listening the tracer only logs failed sends, so the default is
# off; the ddtrace package stays installed so tracing can be switched back on.

DOCKERFILE = (CHECKOUT / "delphi/Dockerfile" if CHECKOUT is not None
              else Path(__file__).resolve().parent.parent / "Dockerfile")
requires_dockerfile = pytest.mark.skipif(
    not DOCKERFILE.is_file(), reason=f"{DOCKERFILE} not found"
)


def _image_cmd() -> list:
    """The final stage's CMD exec form, with Dockerfile line continuations joined."""
    import json

    text = DOCKERFILE.read_text()
    start = text.index('CMD ["bash", "-c"')
    end = text.index('"]', start) + 2
    return json.loads(text[start + len("CMD "):end].replace("\\\n", ""))


def _run_cmd(tmp_path, env: dict) -> list:
    """Run the image CMD with stub `python`/`ddtrace-run` on PATH; return the
    commands the stubs saw."""
    import subprocess

    log = tmp_path / "calls"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name in ("python", "ddtrace-run"):
        stub = bin_dir / name
        stub.write_text(f'#!/bin/sh\necho "{name} $*" >> "{log}"\n')
        stub.chmod(0o755)
    argv = _image_cmd()
    assert argv[:2] == ["bash", "-c"]
    full_env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "AWS_REGION": "us-east-1", **env}
    subprocess.run(argv, env=full_env, cwd=tmp_path, check=True, capture_output=True, timeout=30)
    return [line for line in log.read_text().splitlines() if "job_poller.py" in line]


@requires_dockerfile
@pytest.mark.parametrize(
    "env,traced",
    [({}, False), ({"DD_TRACE_ENABLED": "false"}, False), ({"DD_TRACE_ENABLED": ""}, False),
     ({"DD_TRACE_ENABLED": "true"}, True)],
    ids=["unset", "false", "empty", "true"],
)
def test_job_poller_runs_under_ddtrace_only_when_enabled(tmp_path, env, traced):
    (call,) = _run_cmd(tmp_path, env)
    assert call.startswith("ddtrace-run python ") == traced
    if not traced:
        assert call.startswith("python scripts/job_poller.py")


@requires_checkout
def test_compose_leaves_the_tracer_off_unless_enabled():
    assert _environment("docker-compose.yml", "delphi")["DD_TRACE_ENABLED"] == "false"
    on = _environment("docker-compose.yml", "delphi", {"DD_TRACE_ENABLED": "true"})
    assert on["DD_TRACE_ENABLED"] == "true"


# --- The large memory class (P-073, r2): the forwarding on math-python ---------
# Compose forwards only what a service lists, so a MATH_CAPACITY_* setting the
# code reads but the service does not list is invisible in production. Every
# key is checked against the names the code itself declares. There is no large
# poller service: the large class runs as queue jobs (a child under the
# polis-jobs daemon on the large box), never as a resident poller.

LARGE_LABEL = "python-large"
CAPACITY_KEYS = {
    "MATH_CAPACITY_ROUTING", "MATH_CAPACITY_ROUTE_FRACTION", "MATH_CAPACITY_KEEP_FRACTION",
    "MATH_CAPACITY_RESIZE_S", "MATH_CAPACITY_STATE_PATH", "MATH_CAPACITY_LARGE_BUDGET_MB",
    "MATH_CAPACITY_PROMOTE", "MATH_CAPACITY_RESTAGE", "MATH_CAPACITY_QUEUE_DSN",
    "MATH_CAPACITY_QUEUE_ENV",
}
# Read only by the queue child (its own side of the hand-off), never a
# small-poller setting.
CHILD_ONLY_CAPACITY_KEYS = {"MATH_CAPACITY_PROMOTE_INTO"}
AWS_KEYS = ("AWS_REGION", "AWS_S3_ENDPOINT", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY")


def _capacity_keys_read() -> set:
    """Every MATH_CAPACITY_* name polismath.poller.capacity declares."""
    from polismath.poller import capacity

    keys = {value for name, value in vars(capacity).items()
            if name.endswith("_ENV") and isinstance(value, str) and value.startswith("MATH_CAPACITY_")}
    assert {"MATH_CAPACITY_ROUTING", "MATH_CAPACITY_QUEUE_DSN"} <= keys, "found no settings"
    assert "MATH_CAPACITY_MANIFEST_URI" not in keys, "the manifest is gone (P-073 r2)"
    return keys


def _raw_environment(service: str) -> dict:
    block = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())["services"][service]
    return {e.partition("=")[0]: e.partition("=")[2] for e in block["environment"]}


def _service(service: str) -> dict:
    return yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())["services"][service]


@requires_checkout
def test_math_python_forwards_every_capacity_setting():
    env = _environment("docker-compose.yml", "math-python")
    missing = _capacity_keys_read() - CHILD_ONLY_CAPACITY_KEYS - set(env)
    assert not missing, f"math-python does not forward {sorted(missing)}"
    assert CAPACITY_KEYS <= _capacity_keys_read()


@requires_checkout
@pytest.mark.parametrize("key", sorted(CAPACITY_KEYS))
def test_math_python_passes_each_capacity_value_through(key):
    probe = f"probe-{key.lower()}"
    assert _environment("docker-compose.yml", "math-python", {key: probe})[key] == probe


@requires_checkout
def test_math_python_capacity_defaults_are_off_and_equal_the_code_defaults():
    from polismath.poller.capacity import CapacitySettings

    env = _environment("docker-compose.yml", "math-python", {})
    settings = CapacitySettings.from_env(env)
    assert settings == CapacitySettings()
    assert not settings.routing and not settings.promote and not settings.large
    assert settings.queue_dsn is None and settings.queue_env is None
    assert settings.state_path is None
    assert settings.staged_label == LARGE_LABEL


@requires_checkout
def test_math_python_is_always_the_small_class():
    # A shared env document that names the large class must not turn the
    # small poller (the `python` writer) into a large worker; the CLI refuses
    # MATH_CAPACITY_CLASS=large outright (the large class is a queue child).
    env = _environment("docker-compose.yml", "math-python", {"MATH_CAPACITY_CLASS": "large"})
    assert env["MATH_CAPACITY_CLASS"] == "small"


@requires_checkout
@pytest.mark.parametrize("env", [{}, {"MATH_ENV": "python"}, {"MATH_PYTHON_ENV": PROBE},
                                 {"MATH_CAPACITY_STAGED_LABEL": "python"}],
                         ids=["unset", "served-python", "small-label", "label-is-not-a-knob"])
def test_the_staged_label_is_the_literal_and_never_the_small_one(env):
    small = _environment("docker-compose.yml", "math-python", env)
    assert small["MATH_CAPACITY_STAGED_LABEL"] == LARGE_LABEL
    assert small["MATH_CAPACITY_STAGED_LABEL"] != small["MATH_ENV"]
    assert small["MATH_ENV"] not in ("prod", "")


@requires_checkout
def test_there_is_no_large_poller_service_and_no_manifest():
    document = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())
    assert "math-python-large" not in document["services"]
    assert "math-large-state" not in (document.get("volumes") or {})
    text = (CHECKOUT / "docker-compose.yml").read_text()
    assert "MATH_CAPACITY_MANIFEST_URI" not in text
    # The queue is reached over its own DSN; the broad DATABASE_URL login is
    # never the queue login, and the small poller receives no AWS client
    # settings (the manifest store that needed them is gone).
    raw = _raw_environment("math-python")
    assert raw["MATH_CAPACITY_QUEUE_DSN"] == "${MATH_CAPACITY_QUEUE_DSN:-}"
    assert raw["MATH_CAPACITY_QUEUE_ENV"] == "${MATH_CAPACITY_QUEUE_ENV:-}"
    forwarded = _environment("docker-compose.yml", "math-python",
                             {k: f"probe-{k.lower()}" for k in AWS_KEYS})
    assert not set(AWS_KEYS) & set(forwarded)


# --- The large box's deploy hooks (service type `delphi-large`) ---------------

APPLICATION_STOP = Path("scripts") / "application_stop.sh"
_ROLE_BLOCK = re.compile(r'^(?:if|elif) \[ "\$SERVICE_FROM_FILE" == "(?P<role>[a-z-]+)" \]; then$')


def _role_bodies() -> dict:
    """{role: [code lines]} for each top-level role branch of after_install.sh."""
    roles, current = {}, None
    for line in AFTER_INSTALL_PATH.read_text().splitlines():
        match = _ROLE_BLOCK.match(line)
        if match:
            current = match["role"]
            roles[current] = []
            continue
        if line.startswith(("else", "fi")):
            current = None
            continue
        code = line.split("#", 1)[0].strip()
        if current and code:
            roles[current].append(code)
    return roles


@requires_after_install
def test_the_large_box_starts_no_compose_service():
    # The large box's worker is the polis-jobs daemon (class large), whose
    # service lands with the daemon; until then the branch starts nothing.
    roles = _role_up_lines()
    assert roles.get("delphi-large", []) == []
    assert "delphi-large" in _role_bodies()


@requires_after_install
def test_no_role_starts_a_large_poller():
    roles = _role_up_lines()
    starting = {role for role, lines in roles.items()
                if any("math-python-large" in _services_named(l) for l in lines)}
    assert starting == set()
    # The Delphi box is unchanged.
    (delphi,) = roles["delphi"]
    assert _services_named(delphi) == {"delphi", "math-python"}


@requires_after_install
def test_the_delphi_box_writes_the_readiness_identity_before_starting():
    body = _role_bodies()["delphi"]
    assert "poller_identity" in body
    up = next(i for i, line in enumerate(body) if line.startswith(tuple(c + " up" for c in _COMPOSE_CALLS)))
    assert body.index("poller_identity") < up
    text = AFTER_INSTALL_PATH.read_text()
    assert text.index("poller_identity() {") < text.index('elif [ "$SERVICE_FROM_FILE" == "delphi" ]; then')


@requires_after_install
def test_the_large_box_still_writes_the_readiness_identity():
    # The queue child's version-skew guard reads MATH_POLLER_SOURCE_COMMIT.
    body = _role_bodies()["delphi-large"]
    assert "poller_identity" in body
    assert not any(line.startswith(_COMPOSE_CALLS) for line in body)


def _find_stop_hook():
    if AFTER_INSTALL_PATH is None:
        return None
    path = AFTER_INSTALL_PATH.parent / APPLICATION_STOP.name
    return path if path.is_file() else None


STOP_HOOK = _find_stop_hook()
requires_stop_hook = pytest.mark.skipif(STOP_HOOK is None, reason=f"{APPLICATION_STOP} not found")


@requires_stop_hook
def test_the_stop_hook_defers_shutdown_for_every_role():
    # ApplicationStop is now role-independent; the behavioral hook suite also
    # executes it for every role and rejects any external command invocation.
    text = STOP_HOOK.read_text()
    code = "\n".join(line.split("#", 1)[0] for line in text.splitlines())
    assert not re.search(r"\b(?:docker(?:-compose)?|systemctl)\b", code)
    assert "AfterInstall" in text


@requires_checkout
@pytest.mark.parametrize("env", [{}, {"AWS_ACCESS_KEY_ID": "", "AWS_SECRET_ACCESS_KEY": ""},
                                 {"AWS_ACCESS_KEY_ID": "generated-id", "AWS_SECRET_ACCESS_KEY": "generated-secret"}])
def test_delphi_aws_keys_are_only_passed_through(env):
    resolved = _environment("docker-compose.yml", "delphi", env)
    assert {key: resolved[key] for key in env} == env
    if not env:
        assert "AWS_ACCESS_KEY_ID" not in resolved
        assert "AWS_SECRET_ACCESS_KEY" not in resolved


# --- The math worker (math-worker) --------------------------------------------
# `polis-jobs` as worker class math_compute: PCA, k-means and representativeness,
# each its own job, for a closed list of conversations, off unless one line is
# set. It follows math-python's label and changes nothing about math-python.

MATH_WORKER = "math-worker"
SCORES_WORKER = "scores-worker"
# An environment document with every other job daemon's settings in it, and the
# math worker's own beside them. No value here is a real one.
MATH_WORKER_DOCUMENT = {
    "DATABASE_URL": "postgres://web:not-printed@db.internal:5432/polis?sslmode=require",
    "QUEUE_DATABASE_URL": "postgresql://queue_login:not-printed@db.internal:5432/polis",
    "MATH_CAPACITY_QUEUE_DSN": "postgresql://capacity_login:not-printed@db.internal:5432/polis",
    "MATH_CAPACITY_QUEUE_ENV": "capacity-1",
    "DELPHI_RESULT_ENV": "served-1",
    "POLIS_JOBS_CA_FILE": "/etc/polis/rds-ca.pem",
    "POLIS_JOBS_HOST_ALLOWLIST": "db.internal",
    "MATH_ENV": "python",
    "POLIS_JOBS_MATH_WORKER": "1",
    "POLIS_JOBS_MATH_CONVERSATIONS": "101,202, 303",
    "POLIS_MATH_QUEUE_DATABASE_URL": "postgresql://math_login:not-printed@db.internal:5432/polis",
}


@requires_checkout
def test_the_math_worker_is_off_in_an_environment_without_its_settings():
    worker = _service(MATH_WORKER)
    assert worker["profiles"] == [MATH_WORKER]
    assert worker["command"] == ["polis-jobs"]
    assert worker["image"] == _service("math-python")["image"]
    assert worker["build"] == _service("math-python")["build"]
    # Every other daemon's settings, none of the math worker's own.
    others = {k: v for k, v in MATH_WORKER_DOCUMENT.items() if not k.startswith(("POLIS_JOBS_MATH", "POLIS_MATH"))}
    assert _environment("docker-compose.yml", MATH_WORKER, others) == {
        "POLIS_JOBS_ENABLED": "1", "POLIS_JOBS_MATH_WORKER": "0", "POLIS_JOBS_WORKER_CLASS": "math_compute",
        "POLIS_JOBS_MATH_KINDS": "math_pca,math_kmeans,math_repness", "POLIS_JOBS_MATH_CONVERSATIONS": "",
        "POLIS_JOBS_MATH_ENV": "python", "POLIS_JOBS_MATH_STEP_MAX_SECONDS": "", "POLIS_JOBS_DATABASE_PACE": "",
        "POLIS_JOBS_MATH_KEEP_RESULTS": "", "QUEUE_ENV": "math-1",
        "QUEUE_DATABASE_URL": "", "POLIS_JOBS_TRANSPORT": "tls", "POLIS_JOBS_CA_FILE": "/etc/polis/rds-ca.pem",
        "POLIS_JOBS_HOST_ALLOWLIST": "db.internal"}
    # No env_file: a key that is not listed never reaches it. The largest
    # capture is not listed because the worker refuses an empty value for it.
    assert "env_file" not in worker


@requires_checkout
def test_the_math_worker_on_has_its_own_login_env_list_and_math_pythons_label():
    on = _environment("docker-compose.yml", MATH_WORKER, dict(MATH_WORKER_DOCUMENT, MATH_PYTHON_ENV=PROBE,
                                                              POLIS_MATH_QUEUE_ENV="math-2",
                                                              POLIS_JOBS_MATH_KEEP_RESULTS="1"))
    assert on["POLIS_JOBS_MATH_WORKER"] == "1"
    assert on["POLIS_JOBS_MATH_KEEP_RESULTS"] == "1"
    assert on["POLIS_JOBS_MATH_CONVERSATIONS"] == "101,202, 303"
    assert on["QUEUE_DATABASE_URL"] == MATH_WORKER_DOCUMENT["POLIS_MATH_QUEUE_DATABASE_URL"]
    assert on["QUEUE_ENV"] == "math-2"
    assert on["POLIS_JOBS_MATH_ENV"] == PROBE
    assert _environment("docker-compose.yml", "math-python", {"MATH_PYTHON_ENV": PROBE})["MATH_ENV"] == PROBE
    # The readers' label does not move it.
    assert _environment("docker-compose.yml", MATH_WORKER, {"MATH_ENV": PROBE})["POLIS_JOBS_MATH_ENV"] == "python"


@requires_checkout
def test_no_other_service_names_a_math_worker_setting():
    document = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())
    for name, service in document["services"].items():
        if name != MATH_WORKER:
            text = yaml.safe_dump(service)
            if name == SCORES_WORKER:  # one login and one queue env, two programs
                for shared in ("POLIS_MATH_QUEUE_DATABASE_URL", "POLIS_MATH_QUEUE_ENV"):
                    assert text.count(shared) == 1
                    text = text.replace(shared, "")
            if name == "polis-api-shadow":  # reads the scores under the queue env they are stored under
                assert text.count("POLIS_MATH_QUEUE_ENV") == 1
                text = text.replace("POLIS_MATH_QUEUE_ENV", "")
            assert "POLIS_JOBS_MATH" not in text and "POLIS_MATH" not in text, name


@requires_checkout
def test_the_math_worker_keeps_nothing_on_the_box_and_is_bounded():
    worker = _service(MATH_WORKER)
    assert not {"volumes", "ports", "network_mode", "depends_on"} & set(worker)
    assert worker["read_only"] is True
    assert worker["tmpfs"] == ["/tmp:size=16m,mode=1777"]
    assert worker["cap_drop"] == ["ALL"]
    assert worker["security_opt"] == ["no-new-privileges:true"]
    assert worker["deploy"] == {"resources": {"limits": {"memory": "2g", "cpus": 1}}}
    assert (worker["cpu_shares"], worker["oom_score_adj"]) == (2, 1000)
    assert worker["stop_grace_period"] == "60s"
    # Back after a restart of the box or of Docker, where it exits 0, like the
    # box's other daemons.
    assert worker["restart"] == "unless-stopped" == _service("math-python")["restart"]
    # Its lines go where every container's go: the Docker daemon's own driver.
    assert "logging" not in worker and "logging" not in _service("math-python")


class _Overlay(yaml.SafeLoader):
    """Reads an overlay that uses Compose's !reset tag."""


_Overlay.add_constructor("!reset", lambda loader, node: ("reset", loader.construct_sequence(node)))


@requires_checkout
def test_on_one_machine_the_math_worker_reaches_the_postgres_container_on_loopback():
    path = CHECKOUT / "docker-compose.dev.yml"
    services = yaml.load(path.read_text(), Loader=_Overlay)["services"]
    worker = services[MATH_WORKER]
    # Still behind its profile: `make start` names the profile only when the
    # env file has the switch at 1.
    assert "profiles" not in worker
    assert worker["network_mode"] == "service:postgres" and worker["networks"] == ("reset", [])
    composed = {e.partition("=")[0]: e.partition("=")[2] for e in worker["environment"]}
    assert composed["POLIS_JOBS_TRANSPORT"] == "loopback"
    # The label the overlay's math-python writes.
    writer = {e.partition("=")[0]: e.partition("=")[2] for e in services["math-python"]["environment"]}
    assert composed["POLIS_JOBS_MATH_ENV"] == writer["MATH_ENV"]


def _math_worker_program() -> str:
    """The jq program of the deploy hook's read-back of math-worker."""
    (line,) = [line for line in AFTER_INSTALL_PATH.read_text().splitlines()
               if line.lstrip().startswith("MATH_WORKER_WRONG=$(")]
    assert line.count("'") == 2, "the read-back's jq program is not one single-quoted argument"
    return line.split("'")[1]


def _math_worker_composed(document, changes=None) -> dict:
    """What the hook reads: every service the read-back's profiles compose
    that names a job queue login or env, with this document."""
    names = ("delphi", "math-python", "delphi-shadow", "delphi-shadow-graph", "delphi-shadow-scheduler",
             "delphi-derived-worker", MATH_WORKER)
    if "POLIS_JOBS_ROUTING_WORKER" in document:
        names += (SCORES_WORKER,)
    services = {name: {"environment": _environment("docker-compose.yml", name, document)} for name in names}
    # The server takes the whole document (env_file).
    services["server"] = {"environment": dict(document)}
    services[MATH_WORKER]["command"] = _service(MATH_WORKER)["command"]
    for key, value in (changes or {}).items():
        if key in ("command", "volumes"):
            services[MATH_WORKER][key] = value
        else:
            services[MATH_WORKER]["environment"][key] = value
    return {"services": services}


def _math_worker_wrong(document, changes=None) -> str:
    proc = subprocess.run(["jq", "-r", _math_worker_program()], text=True, capture_output=True,
                          input=json.dumps(_math_worker_composed(document, changes)))
    assert proc.returncode == 0, proc.stderr
    # Names only: no value of any setting.
    assert not re.search(r"not-printed|db\.internal|login|101|202", proc.stdout + proc.stderr)
    assert proc.stdout.endswith("\n")
    return proc.stdout[:-1]


requires_jq = pytest.mark.skipif(shutil.which("jq") is None, reason="runs the hook's jq program with the real jq")


@requires_checkout
@requires_after_install
@requires_jq
@pytest.mark.parametrize("extra", [
    {}, {"POLIS_MATH_QUEUE_ENV": "math-2"}, {"POLIS_JOBS_MATH_STEP_MAX_SECONDS": "math_pca=60"},
    {"POLIS_JOBS_MATH_KEEP_RESULTS": "1"},
    {"POLIS_JOBS_MATH_CONVERSATIONS": "101"}, {"POLIS_JOBS_MATH_CONVERSATIONS": " 101 ,202,"},
    {"POLIS_JOBS_MATH_CONVERSATIONS": "2147483647"}, {"MATH_PYTHON_ENV": PROBE, "MATH_ENV": PROBE},
    # With none of the other daemons set up at all.
    {"QUEUE_DATABASE_URL": "", "MATH_CAPACITY_QUEUE_DSN": "", "DELPHI_RESULT_ENV": "", "MATH_CAPACITY_QUEUE_ENV": ""},
])
def test_the_hooks_math_worker_read_back_passes_settings_that_can_work(extra):
    assert _math_worker_wrong({**MATH_WORKER_DOCUMENT, **extra}) == ""


@requires_checkout
@requires_after_install
@requires_jq
@pytest.mark.parametrize("extra,changes,named", [
    ({}, {"command": ["polis-delphi-shadow", "daemon"]}, "command"),
    ({}, {"command": None}, "command"),
    ({}, {"POLIS_JOBS_ENABLED": "0"}, "POLIS_JOBS_ENABLED"),
    ({"POLIS_JOBS_MATH_WORKER": "0"}, None, "POLIS_JOBS_MATH_WORKER"),
    ({"POLIS_JOBS_MATH_WORKER": "true"}, None, "POLIS_JOBS_MATH_WORKER"),
    ({}, {"POLIS_JOBS_WORKER_CLASS": "delphi"}, "POLIS_JOBS_WORKER_CLASS"),
    ({}, {"POLIS_JOBS_MATH_KINDS": "math_pca"}, "POLIS_JOBS_MATH_KINDS"),
    *[({"POLIS_JOBS_MATH_CONVERSATIONS": bad}, None, "POLIS_JOBS_MATH_CONVERSATIONS") for bad in (
        "", " , ", "2demo", "101 202", "101,0", "-5", "101,202,101", "101,0101", "2147483648", "1.5", "1e3",
        ",".join(str(n) for n in range(1, 1002)))],
    # The label is math-python's and the readers': one of them moved alone.
    ({"MATH_ENV": "prod"}, None, "POLIS_JOBS_MATH_ENV"),
    ({"MATH_ENV": ""}, None, "POLIS_JOBS_MATH_ENV"),
    ({"MATH_PYTHON_ENV": PROBE}, None, "POLIS_JOBS_MATH_ENV"),
    ({}, {"POLIS_JOBS_MATH_ENV": "prod"}, "POLIS_JOBS_MATH_ENV"),
    # An env of another service, or one the shadow's storage budget counts.
    *[({"POLIS_MATH_QUEUE_ENV": bad}, None, "QUEUE_ENV") for bad in (
        "routing-x", "served-1", "capacity-1", "shadow-delphi-1", "shadow-graph-1", "shadow-math-1", "Math 1", "m" * 65)],
    # No login, or one another service has (whatever the rest of the URL says).
    *[({"POLIS_MATH_QUEUE_DATABASE_URL": bad}, None, "QUEUE_DATABASE_URL") for bad in (
        "", "  ", MATH_WORKER_DOCUMENT["QUEUE_DATABASE_URL"], MATH_WORKER_DOCUMENT["DATABASE_URL"],
        "postgres://queue_login:another@db.internal/polis?sslmode=require", "postgresql://web@db.internal/polis",
        "postgresql://capacity_login@db.internal/polis", "host=db.internal user=queue_login dbname=polis")],
    ({"MATH_CAPACITY_QUEUE_DSN": "host=db.internal user=math_login password=not-printed dbname=polis"}, None,
     "QUEUE_DATABASE_URL"),
    ({"POLIS_JOBS_TRANSPORT": "loopback"}, None, "POLIS_JOBS_TRANSPORT"),
    ({"POLIS_JOBS_TRANSPORT": "local"}, None, "POLIS_JOBS_TRANSPORT"),
    ({"POLIS_JOBS_CA_FILE": ""}, None, "POLIS_JOBS_CA_FILE"),
    ({"POLIS_JOBS_HOST_ALLOWLIST": " , "}, None, "POLIS_JOBS_HOST_ALLOWLIST"),
    ({}, {"DATABASE_URL": MATH_WORKER_DOCUMENT["DATABASE_URL"]}, "DATABASE_URL"),
    ({}, {"volumes": [{"type": "volume", "source": "x", "target": "/var/lib/x"}]}, "volumes"),
])
def test_the_hooks_math_worker_read_back_names_each_wrong_setting_and_no_value(extra, changes, named):
    assert _math_worker_wrong({**MATH_WORKER_DOCUMENT, **extra}, changes) == f"{MATH_WORKER}.{named}"


@requires_checkout
@requires_after_install
@requires_jq
def test_the_hooks_math_worker_read_back_names_several_and_survives_a_missing_service():
    document = {**MATH_WORKER_DOCUMENT, "POLIS_JOBS_MATH_CONVERSATIONS": "", "POLIS_MATH_QUEUE_DATABASE_URL": ""}
    assert _math_worker_wrong(document) == (
        f"{MATH_WORKER}.POLIS_JOBS_MATH_CONVERSATIONS {MATH_WORKER}.QUEUE_DATABASE_URL")
    proc = subprocess.run(["jq", "-r", _math_worker_program()], input='{"services": {}}', text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert f"{MATH_WORKER}.command" in proc.stdout.split()
    assert f"{MATH_WORKER}.QUEUE_DATABASE_URL" in proc.stdout.split()


# --- The comment scores worker (scores-worker) --------------------------------
# `polis-routing-jobs`: the math worker's loop with one job of its own, a
# process of its own, off unless its own line is set. It has the math worker's
# login and queue env (one login, two programs) and its own list and rules.

STORED_WEIGHTS = '{"rule":"stored-weights/1","params":{},"terms":[]}'
SCORES_WORKER_DOCUMENT = {
    "POLIS_ROUTING_QUEUE_ENV": "routing-1",
    **{k: v for k, v in MATH_WORKER_DOCUMENT.items() if not k.startswith("POLIS_JOBS_MATH")},
    "POLIS_JOBS_ROUTING_WORKER": "1",
    "POLIS_JOBS_ROUTING_CONVERSATIONS": "101, 303",
    "POLIS_JOBS_ROUTING_RULES": STORED_WEIGHTS,
}


@requires_checkout
def test_the_scores_worker_is_off_in_an_environment_without_its_settings():
    worker = _service(SCORES_WORKER)
    assert worker["profiles"] == [SCORES_WORKER]
    assert worker["command"] == ["polis-routing-jobs"]
    assert worker["image"] == _service("math-python")["image"]
    assert worker["build"] == _service("math-python")["build"]
    # Every other daemon's settings, the math worker's own included: the switch,
    # the list and the rules are its own, the login and the queue env are shared.
    assert _environment("docker-compose.yml", SCORES_WORKER, MATH_WORKER_DOCUMENT) == {
        "POLIS_JOBS_ROUTING_WORKER": "0", "POLIS_JOBS_ROUTING_CONVERSATIONS": "", "POLIS_JOBS_ROUTING_RULES": "",
        "POLIS_JOBS_ROUTING_EVERY_UPDATES": "1", "POLIS_JOBS_ROUTING_MATH_ENV": "python", "POLIS_JOBS_DATABASE_PACE": "",
        "QUEUE_ENV": "math-1",
        "QUEUE_DATABASE_URL": MATH_WORKER_DOCUMENT["POLIS_MATH_QUEUE_DATABASE_URL"], "POLIS_JOBS_TRANSPORT": "tls",
        "POLIS_JOBS_CA_FILE": "/etc/polis/rds-ca.pem", "POLIS_JOBS_HOST_ALLOWLIST": "db.internal"}
    # No env_file: a key that is not listed never reaches it. The largest
    # capture is not listed because the program refuses an empty value for it.
    assert "env_file" not in worker


@requires_checkout
@pytest.mark.parametrize("overrides,expected", [
    ({}, "math-1"), ({"POLIS_MATH_QUEUE_ENV": "math-2"}, "math-2"),
    ({"POLIS_MATH_QUEUE_ENV":"math-2", "POLIS_ROUTING_QUEUE_ENV":"routing-2"}, "routing-2"),
])
def test_scores_and_shadow_share_scope(overrides, expected):
    assert _environment("docker-compose.yml", SCORES_WORKER, overrides)["QUEUE_ENV"] == expected
    assert _environment("docker-compose.yml", "polis-api-shadow", overrides)["POLIS_API_ROUTING_WEIGHTS_ENV"] == expected


@requires_checkout
def test_the_scores_worker_and_the_math_worker_share_login_and_label_only():
    document = dict(SCORES_WORKER_DOCUMENT, MATH_PYTHON_ENV=PROBE, POLIS_MATH_QUEUE_ENV="math-2", POLIS_ROUTING_QUEUE_ENV="routing-2")
    scores, math = (_environment("docker-compose.yml", name, document) for name in (SCORES_WORKER, MATH_WORKER))
    assert scores["POLIS_JOBS_ROUTING_WORKER"] == "1" and math["POLIS_JOBS_MATH_WORKER"] == "0"
    assert scores["POLIS_JOBS_ROUTING_CONVERSATIONS"] == "101, 303" and math["POLIS_JOBS_MATH_CONVERSATIONS"] == ""
    assert scores["POLIS_JOBS_ROUTING_RULES"] == STORED_WEIGHTS
    for shared in ("QUEUE_DATABASE_URL", "POLIS_JOBS_TRANSPORT", "POLIS_JOBS_CA_FILE",
                   "POLIS_JOBS_HOST_ALLOWLIST"):
        assert scores[shared] == math[shared] != "", shared
    assert scores["QUEUE_ENV"] == "routing-2" and math["QUEUE_ENV"] == "math-2" and scores["QUEUE_ENV"] != math["QUEUE_ENV"]
    assert scores["POLIS_JOBS_ROUTING_MATH_ENV"] == math["POLIS_JOBS_MATH_ENV"] == PROBE
    # The readers' label does not move it.
    assert _environment("docker-compose.yml", SCORES_WORKER, {"MATH_ENV": PROBE})["POLIS_JOBS_ROUTING_MATH_ENV"] == "python"


@requires_checkout
def test_no_other_service_names_a_scores_worker_setting():
    document = yaml.safe_load((CHECKOUT / "docker-compose.yml").read_text())
    for name, service in document["services"].items():
        assert (name == SCORES_WORKER) == ("POLIS_JOBS_ROUTING" in yaml.safe_dump(service)), name


@requires_checkout
def test_the_scores_worker_is_hardened_as_the_math_worker_with_its_own_memory():
    scores, math = _service(SCORES_WORKER), _service(MATH_WORKER)
    own = ("command", "environment", "deploy", "profiles")
    assert {k: v for k, v in scores.items() if k not in own} == {k: v for k, v in math.items() if k not in own}
    assert scores["deploy"] == {"resources": {"limits": {"memory": "512m", "cpus": 1}}}
    path = CHECKOUT / "docker-compose.dev.yml"
    overlay = yaml.load(path.read_text(), Loader=_Overlay)["services"]
    assert {k: v for k, v in overlay[SCORES_WORKER].items() if k != "environment"} == {
        k: v for k, v in overlay[MATH_WORKER].items() if k != "environment"}
    assert [e.replace("POLIS_JOBS_MATH_ENV", "POLIS_JOBS_ROUTING_MATH_ENV") for e in overlay[MATH_WORKER]["environment"]
            ] == overlay[SCORES_WORKER]["environment"]


@requires_checkout
def test_the_image_holds_the_scores_worker_and_its_build_runs_it_once():
    dockerfile = (CHECKOUT / "delphi/Dockerfile").read_text()
    # Built by a command of its own, so that its features reach no other program's build.
    assert "&& cargo build --release --locked -p polis-math-routing --bin polis-routing-jobs \\\n" in dockerfile
    assert dockerfile.count("polis-math-routing --bin") == 1 and "&& /polis-routing-jobs --version\n" in dockerfile
    assert "COPY --from=polis-jobs /polis-routing-jobs /usr/local/bin/polis-routing-jobs" in dockerfile


def _scores_worker_program() -> str:
    """The jq program of the deploy hook's read-back of scores-worker."""
    (line,) = [line for line in AFTER_INSTALL_PATH.read_text().splitlines()
               if line.lstrip().startswith("SCORES_WORKER_WRONG=$(")]
    assert line.count("'") == 2, "the read-back's jq program is not one single-quoted argument"
    # Both workers' profiles are composed, so each is there to be compared with.
    assert "--profile math-worker --profile scores-worker config" in line
    return line.split("'")[1]


def _scores_worker_wrong(document, changes=None) -> str:
    composed = _math_worker_composed(document)
    composed["services"][SCORES_WORKER]["command"] = _service(SCORES_WORKER)["command"]
    for key, value in (changes or {}).items():
        target = composed["services"][SCORES_WORKER]
        (target if key in ("command", "volumes") else target["environment"])[key] = value
    proc = subprocess.run(["jq", "-r", _scores_worker_program()], text=True, capture_output=True, input=json.dumps(composed))
    assert proc.returncode == 0, proc.stderr
    # Names only: no value of any setting.
    assert not re.search(r"not-printed|db\.internal|login|101|303|stored-weights", proc.stdout + proc.stderr)
    assert proc.stdout.endswith("\n")
    return proc.stdout[:-1]


@requires_checkout
@requires_after_install
@requires_jq
@pytest.mark.parametrize("extra", [
    {}, {"POLIS_MATH_QUEUE_ENV": "math-2"}, {"POLIS_JOBS_ROUTING_EVERY_UPDATES": "20"},
    {"POLIS_JOBS_ROUTING_CONVERSATIONS": "2147483647"}, {"MATH_PYTHON_ENV": PROBE, "MATH_ENV": PROBE},
    # A rule with its count policy; two rules.
    {"POLIS_JOBS_ROUTING_RULES": STORED_WEIGHTS + "\tbase-counts:lag-0"},
    {"POLIS_JOBS_ROUTING_RULES": STORED_WEIGHTS + "\n" + STORED_WEIGHTS.replace("stored-weights", "uniform") + "\n"},
    # The math worker on as well, on its own list.
    {"POLIS_JOBS_MATH_WORKER": "1", "POLIS_JOBS_MATH_CONVERSATIONS": "101,202"},
    # Both on, or this one alone, with none of the other daemons set up at all.
    {"QUEUE_DATABASE_URL": "", "MATH_CAPACITY_QUEUE_DSN": "", "DELPHI_RESULT_ENV": "", "MATH_CAPACITY_QUEUE_ENV": ""},
])
def test_the_hooks_scores_worker_read_back_passes_settings_that_can_work(extra):
    document = {**SCORES_WORKER_DOCUMENT, **extra}
    assert _scores_worker_wrong(document) == ""
    # The math worker's read-back, with this worker composed beside it.
    both = {**document, "POLIS_JOBS_MATH_WORKER": "1", "POLIS_JOBS_MATH_CONVERSATIONS": "101,202"}
    assert _math_worker_wrong(both) == ""


@requires_checkout
@requires_after_install
@requires_jq
@pytest.mark.parametrize("extra,changes,named", [
    ({}, {"command": ["polis-jobs"]}, "command"),
    ({}, {"command": None}, "command"),
    ({"POLIS_JOBS_ROUTING_WORKER": "0"}, None, "POLIS_JOBS_ROUTING_WORKER"),
    ({"POLIS_JOBS_ROUTING_WORKER": "true"}, None, "POLIS_JOBS_ROUTING_WORKER"),
    # The program refuses an empty entry, which the math worker passes over.
    *[({"POLIS_JOBS_ROUTING_CONVERSATIONS": bad}, None, "POLIS_JOBS_ROUTING_CONVERSATIONS") for bad in (
        "", " , ", "101,303,", "2demo", "101 303", "101,0", "-5", "101,303,101", "101,0101", "2147483648", "1.5",
        ",".join(str(n) for n in range(1, 1002)))],
    # No rule, a rule's name alone, one whose quotes were lost, a second line that is none.
    *[({"POLIS_JOBS_ROUTING_RULES": bad}, None, "POLIS_JOBS_ROUTING_RULES") for bad in (
        "", " \n ", "stored-weights/1", "{rule:stored-weights/1,params:{},terms:[]}", "{}", '{"rule":1}', "[1]", "7",
        STORED_WEIGHTS + "\nstored-weights/1")],
    *[({"POLIS_JOBS_ROUTING_EVERY_UPDATES": bad}, None, "POLIS_JOBS_ROUTING_EVERY_UPDATES") for bad in (
        "0", "-1", "1.5", " ", "many", "4294967296")],
    ({"MATH_ENV": "prod"}, None, "POLIS_JOBS_ROUTING_MATH_ENV"),
    ({"MATH_ENV": ""}, None, "POLIS_JOBS_ROUTING_MATH_ENV"),
    ({"MATH_PYTHON_ENV": PROBE}, None, "POLIS_JOBS_ROUTING_MATH_ENV"),
    *[({"POLIS_ROUTING_QUEUE_ENV": bad}, None, "QUEUE_ENV") for bad in (
        "", "routing-", "dedicated", "math-1", "served-1", "capacity-1", "shadow-math-1", "Math 1", "m" * 65)],
    # The math worker alone may have its login.
    *[({"POLIS_MATH_QUEUE_DATABASE_URL": bad}, None, "QUEUE_DATABASE_URL") for bad in (
        "", "  ", MATH_WORKER_DOCUMENT["QUEUE_DATABASE_URL"], MATH_WORKER_DOCUMENT["DATABASE_URL"],
        "postgres://queue_login:another@db.internal/polis?sslmode=require", "postgresql://capacity_login@db.internal/polis",
        "host=db.internal user=queue_login dbname=polis")],
    ({"POLIS_JOBS_TRANSPORT": "loopback"}, None, "POLIS_JOBS_TRANSPORT"),
    ({"POLIS_JOBS_CA_FILE": ""}, None, "POLIS_JOBS_CA_FILE"),
    ({"POLIS_JOBS_HOST_ALLOWLIST": " , "}, None, "POLIS_JOBS_HOST_ALLOWLIST"),
    ({}, {"DATABASE_URL": MATH_WORKER_DOCUMENT["DATABASE_URL"]}, "DATABASE_URL"),
    ({}, {"volumes": [{"type": "volume", "source": "x", "target": "/var/lib/x"}]}, "volumes"),
])
def test_the_hooks_scores_worker_read_back_names_each_wrong_setting_and_no_value(extra, changes, named):
    assert _scores_worker_wrong({**SCORES_WORKER_DOCUMENT, **extra}, changes) == f"{SCORES_WORKER}.{named}"


@requires_checkout
@requires_after_install
@requires_jq
@pytest.mark.parametrize("worker", [MATH_WORKER, SCORES_WORKER])
def test_neither_worker_may_share_its_environment_with_another_service(worker):
    # The same login and env on any third service is still refused, for both.
    document = {**SCORES_WORKER_DOCUMENT, "POLIS_JOBS_MATH_WORKER": "1", "POLIS_JOBS_MATH_CONVERSATIONS": "101"}
    composed = _math_worker_composed(document)
    composed["services"][SCORES_WORKER]["command"] = _service(SCORES_WORKER)["command"]
    program = {MATH_WORKER: _math_worker_program, SCORES_WORKER: _scores_worker_program}[worker]()
    for key, value in (("QUEUE_DATABASE_URL", "postgresql://math_login@db.internal/polis"), ("QUEUE_ENV", "math-1" if worker == MATH_WORKER else "routing-1")):
        other = {"services": {**composed["services"], "scores-worker-2": {"environment": {key: value}}}}
        proc = subprocess.run(["jq", "-r", program], text=True, capture_output=True, input=json.dumps(other))
        assert (proc.returncode, proc.stdout) == (0, f"{worker}.{key}\n")


@requires_checkout
@requires_after_install
@requires_jq
def test_the_hooks_scores_worker_read_back_names_several_and_survives_a_missing_service():
    document = {**SCORES_WORKER_DOCUMENT, "POLIS_JOBS_ROUTING_RULES": "", "POLIS_MATH_QUEUE_DATABASE_URL": ""}
    assert _scores_worker_wrong(document) == f"{SCORES_WORKER}.POLIS_JOBS_ROUTING_RULES {SCORES_WORKER}.QUEUE_DATABASE_URL"
    proc = subprocess.run(["jq", "-r", _scores_worker_program()], input='{"services": {}}', text=True, capture_output=True)
    assert proc.returncode == 0, proc.stderr
    assert {f"{SCORES_WORKER}.command", f"{SCORES_WORKER}.QUEUE_DATABASE_URL"} <= set(proc.stdout.split())
