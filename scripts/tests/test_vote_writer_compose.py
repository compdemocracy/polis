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
WRITERS = "polis-api-writers"
SHADOW = "polis-api-shadow"
READS_SHADOW = "polis-api-shadow-reads"
WRITER_URL = "POLIS_API_POST_VOTES_DATABASE_URL"
COMMENT_URL = "POLIS_API_POST_COMMENTS_DATABASE_URL"
CACHE = "POLIS_API_WRITER_PRIORITIES_CACHE_BYTES"
SWITCHES = ("POLIS_API_POST_VOTES", "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE",
            "POLIS_API_POST_VOTES_FIRST_CONTACT", "POLIS_API_POST_VOTES_WAIT")
COMMENT_SWITCHES = ("POLIS_API_POST_COMMENTS", "POLIS_API_POST_COMMENTS_SEEDS",
                    "POLIS_API_POST_COMMENTS_IDENTITY_NO_WRITE",
                    "POLIS_API_POST_COMMENTS_FIRST_CONTACT",
                    "POLIS_API_POST_COMMENTS_WAIT",
                    "POLIS_API_POST_COMMENTS_MODERATION_EMAIL")
# Made-up addresses: what the deploy appends to the project .env, and one the
# env document must not carry (the settings script refuses it there).
BOX_DATABASE_URL = "postgres://box:generated@db.invalid:5432/polis?sslmode=require"
DOCUMENT_WRITER_URL = "postgres://other@elsewhere.invalid/db"
MIB = 1024 * 1024


def hook_env_lines(var_name):
    """The environment lines the hook writes for polis-api-writers when a writer is on."""
    hook = (ROOT / "scripts/after_install.sh").read_text()
    (line,) = [line for line in hook.splitlines() if line.startswith(f"{var_name}='")]
    value = line.split("'", 2)[1]
    assert line == f"{var_name}='{value}'", "one single-quoted value on one line"
    return value.replace("\\n", "\n")


def hook_writer_lines():
    return hook_env_lines("VOTE_WRITER_ENVIRONMENT")


def hook_comment_lines():
    return hook_env_lines("COMMENT_WRITER_ENVIRONMENT")


def readiness_switches():
    """Every non-writer switch named in validate_service.sh's polis_api_ready() table."""
    script = (ROOT / "scripts/validate_service.sh").read_text()
    section = script.split("polis_api_ready() {", 1)[1].split("writers_ready() {", 1)[0]
    table = section.split("const switchFor = new Map([", 1)[1].split("]);", 1)[0]
    names = sorted(set(re.findall(r'\["[^"]+",\s*"(POLIS_API_[A-Z0-9_]+)"\]', table)))
    assert len(names) >= 60, f"expected >= 60 switches in polis_api_ready(), found {len(names)}"
    return names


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

    def writer_override(self, votes=True, comments=False):
        lines = ""
        if votes:
            lines += hook_writer_lines()
        if comments:
            lines += hook_comment_lines()
        return f"services:\n  {WRITERS}:\n    environment:\n" + lines

    def test_the_compose_file_gives_the_writers_service_none_of_the_writer_db_settings(self):
        all_switches = (*SWITCHES, *COMMENT_SWITCHES)
        for extra in ("", "".join(f"{name}=1\n" for name in all_switches)):
            with self.subTest(switches=bool(extra)):
                writers = self.compose(extra)[WRITERS]["environment"]
                self.assertNotIn(WRITER_URL, writers)
                self.assertNotIn(COMMENT_URL, writers)
                self.assertNotIn(CACHE, writers)

    def test_the_writer_switches_reach_only_polis_api_writers_and_never_main_api(self):
        all_switches = (*SWITCHES, *COMMENT_SWITCHES)
        services = self.compose("".join(f"{name}=1\n" for name in all_switches))
        writers = services[WRITERS]["environment"]
        main_api = services[API]["environment"]
        self.assertEqual({name: writers.get(name) for name in all_switches}, dict.fromkeys(all_switches, "1"))
        for name in all_switches:
            self.assertEqual(main_api.get(name, ""), "")
        self.assertEqual(services[SHADOW]["environment"]["POLIS_API_POST_VOTES"], "observe")
        self.assertEqual(services[READS_SHADOW]["environment"]["POLIS_API_POST_VOTES"], "")

    def test_the_comment_list_reaches_only_the_writer_before_the_override(self):
        name = "POLIS_API_POST_COMMENTS_CONVERSATIONS"
        for value in ("2demo1,7sample", "bad/code!"):
            services = self.compose(f"POLIS_API_POST_COMMENTS=1\n{name}={value}\n")
            self.assertEqual(services[WRITERS]["environment"][name], value)
            self.assertEqual(services[API]["environment"][name], "")
        for switch in ("", "0", "1"):
            services = self.compose(f"POLIS_API_POST_COMMENTS={switch}\n")
            self.assertEqual(services[WRITERS]["environment"]["POLIS_API_POST_COMMENTS"], switch)
            for service in (WRITERS, API):
                self.assertNotIn(name, services[service]["environment"])

    def test_the_hook_lines_resolve_both_writer_primaries_from_the_box_database_url(self):
        for extra in (
            "POLIS_API_POST_VOTES=1\nPOLIS_API_POST_COMMENTS=1\n",
            f"POLIS_API_POST_VOTES=1\nPOLIS_API_POST_COMMENTS=1\n{WRITER_URL}={DOCUMENT_WRITER_URL}\n{COMMENT_URL}={DOCUMENT_WRITER_URL}\n{CACHE}=999\n",
        ):
            with self.subTest(document_carries_writer_settings=extra.count("\n") > 2):
                services = self.compose(extra, self.writer_override(votes=True, comments=True))
                writers = services[WRITERS]["environment"]
                self.assertEqual(writers[WRITER_URL], BOX_DATABASE_URL)
                self.assertEqual(writers[COMMENT_URL], BOX_DATABASE_URL)
                self.assertEqual(writers[WRITER_URL], services[SHADOW]["environment"][WRITER_URL])
                self.assertEqual(writers[CACHE], str(64 * MIB))
                self.assertEqual(writers["POLIS_API_POST_VOTES"], "1")
                self.assertEqual(writers["POLIS_API_POST_COMMENTS"], "1")

    def test_writers_service_never_inherits_any_non_writer_readiness_switch(self):
        # Pull the canonical non-writer switch list directly from validate_service.sh
        # so adding a future read or administrative route never leaves this test stale.
        non_writer = sorted(
            set(readiness_switches())
            | {
                "POLIS_API_DELPHI_TOPIC_MAP_DERIVED_READS",
                "POLIS_API_PARTICIPANT_READS",
                "POLIS_API_POST_TREEVITE_WAVES",
                "POLIS_API_TREEVITE_WRITE",
                "POLIS_API_TOPIC_SELECTION_WRITES",
                "POLIS_API_MODERATION_COMMENTS_READS",
                "POLIS_API_PARTICIPANT_COMMENTS_READS",
                "POLIS_API_FUTURE_UNLISTED_READS",
            }
        )
        all_set = "".join(f"{name}=1\n" for name in non_writer)
        # Verify both .env and a separate SERVER_ENV_FILE cannot leak any switch.
        alt = self.project / "alt.env"
        alt.write_text(all_set)
        extra = (
            all_set
            + "POLIS_API_POST_VOTES=1\n"
            + "POLIS_API_POST_VOTES_CONVERSATIONS=2demo1\n"
            + "POLIS_API_POST_COMMENTS=1\n"
            + "MATH_ENV=python\n"
            + "TOPICAL_COMMENT_RATIO=0\n"
            + "SHOULD_USE_TRANSLATION_API=false\n"
            + "POLIS_JWT_ISSUER=test-issuer\n"
            + "POLIS_JWT_AUDIENCE=test-audience\n"
            + "JWT_PUBLIC_KEY=test-pub-key\n"
            + f"SERVER_ENV_FILE={alt}\n"
        )
        services = self.compose(extra)
        writers_svc = services[WRITERS]
        writers = writers_svc["environment"]
        self.assertNotIn("env_file", writers_svc)
        leaked = {name: writers[name] for name in non_writer if writers.get(name, "") != ""}
        self.assertEqual(leaked, {}, f"non-writer switches leaked into {WRITERS}: {leaked}")
        # Required writer switches and runtime settings still arrive cleanly.
        self.assertEqual(writers["POLIS_API_POST_VOTES"], "1")
        self.assertEqual(writers["POLIS_API_POST_VOTES_CONVERSATIONS"], "2demo1")
        self.assertEqual(writers["POLIS_API_POST_COMMENTS"], "1")
        self.assertEqual(writers["MATH_ENV"], "python")
        self.assertEqual(writers["ADMIN_UIDS"], "[]")
        self.assertEqual(writers["POLIS_API_REVOCATION_DATABASE_URL"], BOX_DATABASE_URL)
        self.assertEqual(writers["POLIS_JWT_ISSUER"], "test-issuer")
        self.assertEqual(writers["POLIS_JWT_AUDIENCE"], "test-audience")
        self.assertEqual(writers["JWT_PUBLIC_KEY"], "test-pub-key")

    def test_the_writer_cache_bound_fits_the_dedicated_writers_container(self):
        services = self.compose(
            "POLIS_API_POST_VOTES=1\nPOLIS_API_POST_COMMENTS=1\n",
            self.writer_override(votes=True, comments=True),
        )
        writers, shadow = services[WRITERS], services[SHADOW]
        writer = int(writers["environment"][CACHE])
        shadow_writer = int(shadow["environment"][CACHE])
        pca_cap = int(writers["environment"]["POLIS_API_PCA_CACHE_BYTES"])
        headroom = memory_bytes(writers["mem_limit"]) - writer - pca_cap
        self.assertEqual(memory_bytes(writers["mem_limit"]), 256 * MIB)
        self.assertEqual(writer, 64 * MIB)
        self.assertGreaterEqual(headroom, 191 * MIB)
        self.assertLess(writer, 256 * MIB)
        self.assertLessEqual(writer, shadow_writer)


if __name__ == "__main__":
    unittest.main()
