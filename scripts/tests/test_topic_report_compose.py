"""Resolve the deployed Compose model with synthetic report credentials."""
import json
import os
from pathlib import Path
import random
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
WORKER = "delphi-derived-worker"
API = "polis-api"
NUMBERS = "POLIS_JOBS_TOPIC_REPORT_NUMBERS"
TEXT = "POLIS_JOBS_TOPIC_REPORT_TEXT"
SCOPE = "POLIS_JOBS_DERIVED_REPORT_ONLY"
CAP = "POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD"
READER = "POLIS_TOPIC_REPORT_READ_DATABASE_URL"
KEY = "POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY"
ROUTE_READER = "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL"
READS = "POLIS_API_DELPHI_TOPIC_REPORT_READS"
BLOCS_READER = "POLIS_API_DELPHI_BLOCS_DATABASE_URL"
BLOCS_READS = "POLIS_API_DELPHI_BLOCS_READS"


class TopicReportCompose(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.project = Path(temp.name)
        shutil.copy(ROOT / "docker-compose.yml", self.project)
        shutil.copy(ROOT / "example.env", self.project / ".env")

    def compose(self, override=None):
        # Resolve the fixture's project files even if the invoking stack has
        # settings for another project. config does not need a Docker daemon.
        env = {k: v for k, v in os.environ.items() if k.startswith("DOCKER_") or k in ("PATH", "HOME")}
        env["COMPOSE_PROJECT_NAME"] = "report-compose-test"
        files = ["-f", "docker-compose.yml"]
        if (self.project / "docker-compose.images.yml").exists():
            files.extend(["-f", "docker-compose.images.yml"])
        if override:
            files.extend(["-f", "-"])
        result = subprocess.run(
            ["docker", "compose", *files, "--profile", "*",
             "config", "--format", "json"], cwd=self.project, env=env,
            capture_output=True, text=True, input=override)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_absent_settings_leave_reports_off(self):
        self.prepare((self.project / ".env").read_text(), worker=True)
        services = self.compose()["services"]
        worker = services[WORKER]["environment"]
        self.assertEqual([worker[k] for k in (NUMBERS, TEXT, CAP)], ["0", "0", "0"])
        self.assertEqual(worker[SCOPE], "0")
        self.assertFalse(services[API]["environment"].get(READS))
        self.assertFalse(services[API]["environment"].get(BLOCS_READS))
        for service in services.values():
            for setting in (READER, KEY, ROUTE_READER, BLOCS_READER):
                self.assertFalse(service.get("environment", {}).get(setting))

    def prepare(self, document, worker=False):
        helper = [sys.executable, str(ROOT / "scripts/topic-report-environment.py")]
        directory = str(self.project / "service-settings")
        result = subprocess.run([*helper, "split", directory], input=document, cwd=self.project,
                                text=True, capture_output=True, check=True)
        if worker:
            header = subprocess.check_output([*helper, "worker-image", directory, "polis/delphi:test"], text=True)
            (self.project / "docker-compose.images.yml").write_text(header)
        return result.stderr

    def test_deploy_scope_in_each_web_env_shape(self):
        program = (ROOT / "scripts/after_install.sh").read_text().split("derived_worker_settings_wrong() {", 1)[1]
        program = program.split("jq -r '", 1)[1].split("'\n", 1)[0]
        document = (self.project / ".env").read_text() + (
            "\nPOLIS_JOBS_DERIVED_WORKER=1\nQUEUE_DATABASE_URL=postgres://queue@db.invalid/polis\n"
            "DELPHI_SHADOW_ENV=shadow-test\nPOLIS_JOBS_CA_FILE=/c\nPOLIS_JOBS_HOST_ALLOWLIST=db.invalid\n")
        for scope, web in (("1", None), (None, None), ("1", "present"), ("1", "missing"), ("wrong", None)):
            with self.subTest(scope=scope, web=web):
                source = document + (f"{SCOPE}={scope}\n" if scope is not None else "")
                if web:
                    source += f"SERVER_ENV_FILE={web}.env # web services\n"
                if web == "present":
                    (self.project / "present.env").write_text(f"WEB_ONLY=yes\n{SCOPE}=1\n{KEY}=stale\n")
                self.prepare(source, worker=True)
                model = self.compose()
                expected = "invalid" if scope == "wrong" else scope or "0"
                self.assertEqual(model["x-derived-report-only"], expected)
                self.assertEqual({name: svc["environment"][SCOPE] for name, svc in model["services"].items()
                                  if SCOPE in svc.get("environment", {})}, {WORKER: expected})
                self.assertFalse(any(KEY in svc.get("environment", {}) for svc in model["services"].values()))
                server = model["services"]["server"]["environment"]
                self.assertEqual(server.get("WEB_ONLY"), "yes" if web == "present" else None)
                wrong = subprocess.check_output(["jq", "-r", program], input=json.dumps(model), text=True)
                self.assertEqual(wrong.strip(), f"{WORKER}.{SCOPE}" if scope == "wrong" else "")

    def projection(self, model, target):
        return subprocess.run([sys.executable, str(ROOT / "scripts/topic-report-environment.py"),
                               target, str(self.project / "service-settings")],
                              input=json.dumps(model), capture_output=True, text=True)

    def test_disabling_one_route_reaches_nginx_api_and_validation(self):
        for feature, switch, remaining, other_switch in (
            ("report", READS, "nextComment,pca2,delphiBlocs", BLOCS_READS),
            ("blocs", BLOCS_READS, "delphiTopicReport,nextComment,pca2", READS),
        ):
            for separate in (False, True):
                with self.subTest(feature=feature, separate=separate):
                    routes = "delphiTopicReport,nextComment,pca2,delphiBlocs"
                    document = f"RUST_API_ROUTES={routes}\n{READS}=1\n{BLOCS_READS}=1\n"
                    if separate:
                        (self.project / "web-source.env").write_text(document)
                        document += "SERVER_ENV_FILE=web-source.env\n"
                    self.prepare(document)
                    before = self.compose()["services"]
                    self.assertEqual(before["nginx-proxy"]["environment"]["RUST_API_ROUTES"], routes)
                    self.assertEqual(before[API]["environment"][switch], "1")
                    result = subprocess.run([sys.executable, str(ROOT / "scripts/topic-report-environment.py"),
                                             "disable", str(self.project / "service-settings"), feature],
                                            input=routes, cwd=self.project, capture_output=True, text=True, check=True)
                    self.assertEqual(result.stdout.strip(), remaining)
                    after = self.compose()["services"]
                    self.assertEqual(after[API]["environment"][switch], "0")
                    self.assertEqual(after[API]["environment"][other_switch], "1")
                    for service in (API, "nginx-proxy"):
                        self.assertEqual(after[service]["environment"]["RUST_API_ROUTES"], remaining)

    def test_fresh_web_host_projects_blocs_reader_only_into_the_main_api(self):
        document = (self.project / ".env").read_text()
        login = "postgres://blocs:test-$literal@replica.invalid/db"
        for separate in (False, True):
            with self.subTest(separate=separate):
                settings = f"{BLOCS_READS}=1\nRUST_API_ROUTES=delphiBlocs\n"
                if separate:
                    (self.project / "server.env").write_text(f"{BLOCS_READER}=stale\n" + settings)
                    settings += "SERVER_ENV_FILE=server.env\n"
                self.prepare(document + f"\n{BLOCS_READER}={login}\n" + settings)
                model = self.compose()
                result = self.projection(model, "blocs")
                self.assertEqual(result.returncode, 0, result.stderr)
                projected = self.compose(result.stdout)["services"]
                self.assertEqual({name: svc["environment"][BLOCS_READER].replace("$$", "$")
                                  for name, svc in projected.items() if svc.get("environment", {}).get(BLOCS_READER)},
                                 {API: login})
                self.prepare(document)
                self.assertNotIn(BLOCS_READER, (self.project / "service-settings/polis-api.env").read_text())
                self.assertNotEqual(self.projection(self.compose(), "blocs").returncode, 0)

    def test_selected_worker_and_api_get_their_own_credentials(self):
        reader = "postgres://capture@reader.invalid/example"
        route = "postgres://published@reader.invalid/example"
        key = "generated-$literal"
        document = (self.project / ".env").read_text() + (
            f"\n{READER}={reader}\n{KEY}={key}\n{ROUTE_READER}={route}\n{SCOPE}=1\n"
            f"POLIS_JOBS_DERIVED_WORKER=1\n{NUMBERS}=1\n{TEXT}=1\n{CAP}=42\n"
            f"{READS}=1\nRUST_API_ROUTES=delphiTopicReport\n"
            "POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV=shadow-report\n")
        self.prepare(document, worker=True)
        model = self.compose()
        services = model["services"]
        for target, expected in ((WORKER, {READER: reader, KEY: key}), (API, {ROUTE_READER: route})):
            result = self.projection(model, target)
            self.assertEqual(result.returncode, 0, result.stderr)
            projected = self.compose(result.stdout)["services"]
            for setting in (READER, KEY, ROUTE_READER, SCOPE):
                supplied = {name: svc["environment"][setting].replace("$$", "$")
                            for name, svc in projected.items() if svc.get("environment", {}).get(setting)}
                wanted = {target: expected[setting]} if setting in expected else {}
                self.assertEqual(supplied, {WORKER: "1"} if setting == SCOPE else wanted)
        self.assertEqual([name for name, service in services.items()
                          if service.get("command") == ["polis-topic-map", "derived-worker"]], [WORKER])
        worker = services[WORKER]["environment"]
        self.assertEqual([worker[k] for k in (NUMBERS, TEXT, CAP)], ["1", "1", "42"])
        self.assertEqual(services[API]["environment"][READS], "1")
        self.assertEqual(services[API]["environment"]["POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV"], "shadow-report")
        self.assertEqual(services["nginx-proxy"]["environment"]["RUST_API_ROUTES"], "delphiTopicReport")

    def test_private_files_cannot_change_other_settings_or_reuse_web_logins(self):
        shared_path = self.project / ".env"
        directory = self.project / "service-settings"
        directory.mkdir()
        with shared_path.open("a") as shared:
            shared.write("\nREAD_ONLY_DATABASE_URL=postgres://common@db.invalid/db\n"
                         "POLIS_API_DATABASE_URL=postgres://main@db.invalid/db\n"
                         "QUEUE_DATABASE_URL=postgres://queue@db.invalid/db\n"
                         "POLIS_API_POST_VOTES_DATABASE_URL=postgres://voter@db.invalid/db\n"
                         "POLIS_API_DB_PASSWORD_FILE=/private/common-password\n")
        model = self.compose()
        for service, name in ((API, ROUTE_READER), (WORKER, READER)):
            private = directory / (service + ".env")
            for login, extra in (("com%6don", ""), ("main", ""), ("queue", ""), ("voter", ""),
                                 ("published", "POLIS_API_POST_VOTES=1\n"),
                                 ("published", f"{name}=duplicate\n")):
                with self.subTest(service=service, login=login, extra=extra):
                    private.write_text(f"{name}=postgres://{login}@replica.invalid/db\n{extra}")
                    result = self.projection(model, service)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, "")
                    self.assertNotIn("replica.invalid", result.stderr)
            private.write_text(f"{name}=postgres://dedicated@replica.invalid/db\n")
            self.assertEqual(self.projection(model, service).returncode, 0)

    def test_redeploy_discards_removed_credentials_and_refuses_old_file_selectors(self):
        document = (self.project / ".env").read_text()
        credentials = f"{ROUTE_READER}=postgres://published@db.invalid/db\n"
        self.prepare(document + "\n" + credentials)
        self.assertEqual(self.projection(self.compose(), API).returncode, 0)
        for extra in ("", "POLIS_TOPIC_REPORT_API_ENV_FILE=/old/api.env\n" + credentials):
            with self.subTest(extra=bool(extra)):
                diagnostic = self.prepare(document + "\n" + extra)
                self.assertEqual("no longer used" in diagnostic, bool(extra))
                self.assertNotIn("published@", diagnostic)
                self.assertNotEqual(self.projection(self.compose(), API).returncode, 0)
                self.assertEqual((self.project / "service-settings/polis-api.env").read_text(), "")

    def test_malformed_scoped_assignments_never_enter_shared_env(self):
        for entry in (f"{KEY} private-test-value", f"export {KEY}: private-test-value", f"{KEY}='private-test-value\ncontinued-secret'",
                      f"{KEY}=private-test-value\n{KEY}=duplicate", f"{KEY}='private-test-value"):
            with self.subTest(entry=entry):
                self.prepare(f"{READER}=postgres://capture@db.invalid/db\n{entry}\n"
                             f"{ROUTE_READER}=postgres://published@db.invalid/db\nUNRELATED=kept\n")
                shared = (self.project / ".env").read_text()
                self.assertIn("UNRELATED=kept", shared)
                for excluded in (KEY, "private-test-value", "continued-secret", "duplicate"):
                    self.assertNotIn(excluded, shared)
                self.assertEqual(self.projection(self.compose(), API).returncode, 0)
                self.assertNotEqual(self.projection(self.compose(), WORKER).returncode, 0)

    def test_unterminated_provider_key_preserves_shared_settings(self):
        shared = ('DATABASE_SSL=true\nMATH_ENV=python\nJWT_PRIVATE_KEY="-----BEGIN TEST KEY-----\n'
                  'xyz\n-----END TEST KEY-----"\nOTHER=kept\n')
        self.prepare(f'{KEY}="generated-unterminated\n' + shared)
        self.assertEqual((self.project / ".env").read_bytes(), shared.encode())
        self.assertEqual((self.project / f"service-settings/{WORKER}.env").read_bytes(), b"")

    def test_unterminated_value_before_another_scoped_assignment(self):
        separate = runpy.run_path(str(ROOT / "scripts/topic-report-environment.py"))["separate"]
        keys = (ROUTE_READER, READER, KEY, SCOPE, BLOCS_READER)
        for index, key in enumerate(keys):
            following = keys[(index + 1) % len(keys)]
            for quote in ("'", '"'):
                with self.subTest(key=key, quote=quote):
                    tail = f"AFTER={quote}first\nlast{quote}"
                    document = f"FIRST=kept\n{key}={quote}broken\n export {following} = 1\n{tail}"
                    shared, settings = separate(document)
                    self.assertEqual(settings, {key: None, following: "1"})
                    self.assertEqual(shared, "FIRST=kept\n" + tail)
                    shared, settings = separate(f"FIRST=kept\n{key}={quote}broken")
                    self.assertEqual((shared, settings), ("FIRST=kept\n", {key: None}))

    def test_generated_documents_preserve_shared_lines(self):
        separate = runpy.run_path(str(ROOT / "scripts/topic-report-environment.py"))["separate"]
        rng = random.Random(0)
        for case in range(4000):
            lines, expected = [], []
            for index in range(rng.randrange(12)):
                key = rng.choice((ROUTE_READER, READER, KEY, SCOPE, BLOCS_READER))
                quote = rng.choice(("'", '"'))
                prefix = rng.choice(("", "  ", "\texport "))
                separator = rng.choice(("=", " = ", ": "))
                shared, block = rng.choice((
                    (True, [f"{prefix}OTHER_{index}{separator}kept # ends in {quote}"]),
                    (True, [f"{prefix}OTHER_{index}{separator}{quote}first", "body", f"last{quote} # end"]),
                    (True, [f"# comment {index}", ""]),
                    (False, [f"{prefix}{key}{separator}value"]),
                    (False, [f"{prefix}{key}{separator}{quote}unfinished"]),
                    (False, [f"{prefix}{key}{separator}{quote}first", "private body", f"last{quote}"]),
                ))
                for line in block:
                    if not lines and rng.choice((True, False)):
                        line = "\ufeff" + line
                    lines.append(line + rng.choice(("\n", "\r\n")))
                    if shared:
                        expected.append(lines[-1])
            if lines and rng.choice((True, False)):
                lines[-1] = lines[-1].rstrip("\r\n")
                if shared:
                    expected[-1] = lines[-1]
            document = "".join(lines)
            self.assertEqual(separate(document)[0], "".join(expected), (case, document))

    def test_report_readers_cannot_share_a_login(self):
        self.prepare(f"{ROUTE_READER}=postgres://%72eader@primary.invalid/db\n"
                     f"{READER}=postgres://reader@replica.invalid/db\n")
        for service in (API, WORKER):
            self.assertNotEqual(self.projection(self.compose(), service).returncode, 0)


if __name__ == "__main__":
    unittest.main()
