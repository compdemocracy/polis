"""The main polis-api's live vote writer settings, resolved by Compose itself.

The live vote writer is built in the main polis-api only when the env document
sets POLIS_API_POST_VOTES=1. docker-compose.yml gives that service none of the
writer's own settings, so with the switch off its composed configuration is
what it was before the writer existed. The web deploy (scripts/after_install.sh)
writes them into the image override for that service alone, and only when the
switch is 1: the writer's primary, interpolated from the box's own DATABASE_URL
as docker-compose.yml does for polis-api-shadow, and a bound on the writer's
priorities cache. delphi/tests/test_after_install_hook.py checks when the hook
writes them; this resolves the lines it writes with Compose, and checks that
the cache bound fits the container. `config` needs no Docker daemon.
"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
API = "polis-api"
SHADOW = "polis-api-shadow"
READS_SHADOW = "polis-api-shadow-reads"
WRITER_URL = "POLIS_API_POST_VOTES_DATABASE_URL"
CACHE = "POLIS_API_WRITER_PRIORITIES_CACHE_BYTES"
SWITCHES = ("POLIS_API_POST_VOTES", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE",
            "POLIS_API_POST_VOTES_FIRST_CONTACT", "POLIS_API_POST_VOTES_WAIT")
# Made-up addresses: what the deploy appends to the project .env, and one the
# env document must not carry (the settings script refuses it there).
BOX_DATABASE_URL = "postgres://box:generated@db.invalid:5432/polis?sslmode=require"
DOCUMENT_WRITER_URL = "postgres://other@elsewhere.invalid/db"
MIB = 1024 * 1024


def hook_writer_lines():
    """The environment lines the hook writes for the main polis-api with the writer on."""
    hook = (ROOT / "scripts/after_install.sh").read_text()
    (line,) = [line for line in hook.splitlines() if line.startswith("VOTE_WRITER_ENVIRONMENT='")]
    value = line.split("'", 2)[1]
    assert line == f"VOTE_WRITER_ENVIRONMENT='{value}'", "one single-quoted value on one line"
    return value.replace("\\n", "\n")


def pca_cache_default():
    """polis-api's PCA cache bound when POLIS_API_PCA_CACHE_BYTES is unset (pca.rs)."""
    source = (ROOT / "queue-rs/polis-api/src/pca.rs").read_text()
    (expression,) = re.findall(r"pub const DEFAULT_CACHE_BYTES: usize = ([0-9 *]+);", source)
    product = 1
    for factor in expression.split("*"):
        product *= int(factor)
    return product


def memory_bytes(value):
    """A composed mem_limit, as `config --format json` gives it."""
    if isinstance(value, int):
        return value
    match = re.fullmatch(r"([0-9]+)([kmg]?)b?", str(value).strip().lower())
    assert match, value
    return int(match.group(1)) * {"": 1, "k": 1024, "m": MIB, "g": 1024 * MIB}[match.group(2)]


class VoteWriterCompose(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.project = Path(temp.name)
        shutil.copy(ROOT / "docker-compose.yml", self.project)
        # As on a box: the env document, then the DATABASE_URL the deploy appends.
        document = [line for line in (ROOT / "example.env").read_text().splitlines()
                    if not line.startswith("DATABASE_URL=")]
        self.env = "\n".join(document) + f"\nDATABASE_URL={BOX_DATABASE_URL}\n"

    def compose(self, extra="", override=None):
        (self.project / ".env").write_text(self.env + extra)
        env = {k: v for k, v in os.environ.items() if k.startswith("DOCKER_") or k in ("PATH", "HOME")}
        env["COMPOSE_PROJECT_NAME"] = "vote-writer-compose-test"
        files = ["-f", "docker-compose.yml"]
        if override is not None:
            (self.project / "docker-compose.images.yml").write_text(override)
            files += ["-f", "docker-compose.images.yml"]
        result = subprocess.run(["docker", "compose", *files, "--profile", "rust-api", "config", "--format", "json"],
                                cwd=self.project, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)["services"]

    def writer_override(self):
        return f"services:\n  {API}:\n    environment:\n" + hook_writer_lines()

    def test_the_compose_file_gives_the_main_api_none_of_the_writer_settings(self):
        for extra in ("", "".join(f"{name}=1\n" for name in SWITCHES)):
            with self.subTest(switches=bool(extra)):
                api = self.compose(extra)[API]["environment"]
                self.assertNotIn(WRITER_URL, api)
                self.assertNotIn(CACHE, api)

    def test_the_writer_switches_reach_the_main_api_from_the_env_document(self):
        services = self.compose("".join(f"{name}=1\n" for name in SWITCHES))
        api = services[API]["environment"]
        self.assertEqual({name: api.get(name) for name in SWITCHES}, dict.fromkeys(SWITCHES, "1"))
        # The shadows keep their own: observe, and off.
        self.assertEqual(services[SHADOW]["environment"]["POLIS_API_POST_VOTES"], "observe")
        self.assertEqual(services[READS_SHADOW]["environment"]["POLIS_API_POST_VOTES"], "")

    def test_the_hook_lines_resolve_the_writer_primary_from_the_box_database_url(self):
        for extra in ("POLIS_API_POST_VOTES=1\n",
                      f"POLIS_API_POST_VOTES=1\n{WRITER_URL}={DOCUMENT_WRITER_URL}\n{CACHE}=999\n"):
            with self.subTest(document_carries_writer_settings=extra.count("\n") > 1):
                services = self.compose(extra, self.writer_override())
                api = services[API]["environment"]
                self.assertEqual(api[WRITER_URL], BOX_DATABASE_URL)
                self.assertEqual(api[WRITER_URL], services[SHADOW]["environment"][WRITER_URL])
                self.assertEqual(api[CACHE], str(128 * MIB))
                self.assertEqual(api["POLIS_API_POST_VOTES"], "1")

    def test_the_writer_cache_bound_fits_the_main_api_container(self):
        services = self.compose("POLIS_API_POST_VOTES=1\n", self.writer_override())
        api, shadow = services[API], services[SHADOW]
        writer = int(api["environment"][CACHE])
        shadow_writer = int(shadow["environment"][CACHE])
        plan = int(shadow["environment"]["POLIS_API_ROUTING_PLAN_CACHE_BYTES"])
        # The main container holds the PCA cache (192 MiB unless the env
        # document says otherwise) and the writer's cache; what is left is at
        # least what the shadow's container leaves beside its own two caches.
        main_headroom = memory_bytes(api["mem_limit"]) - pca_cache_default() - writer
        shadow_headroom = memory_bytes(shadow["mem_limit"]) - shadow_writer - plan
        self.assertEqual(memory_bytes(api["mem_limit"]), 512 * MIB)
        self.assertGreaterEqual(main_headroom, shadow_headroom)
        self.assertGreaterEqual(main_headroom, 192 * MIB)
        # Below the writer's own default (256 MiB), and no smaller than the
        # shadow's: a priority map the shadow's writer admits, this one admits.
        self.assertLess(writer, 256 * MIB)
        self.assertGreaterEqual(writer, shadow_writer)


if __name__ == "__main__":
    unittest.main()
