"""Resolve the deployed Compose model with synthetic report credentials."""
import json
import os
from pathlib import Path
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
        files = ["-f", "docker-compose.yml"] + (["-f", "-"] if override else [])
        result = subprocess.run(
            ["docker", "compose", *files, "--profile", "*",
             "config", "--format", "json"], cwd=self.project, env=env,
            capture_output=True, text=True, input=override)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_absent_settings_leave_reports_off(self):
        services = self.compose()["services"]
        worker = services[WORKER]["environment"]
        self.assertEqual([worker[k] for k in (NUMBERS, TEXT, CAP)], ["0", "0", "0"])
        self.assertEqual(worker[SCOPE], "0")
        self.assertFalse(services[API]["environment"].get(READS))
        for service in services.values():
            for setting in (READER, KEY, ROUTE_READER):
                self.assertFalse(service.get("environment", {}).get(setting))

    def test_report_scope_reaches_only_the_derived_worker(self):
        shared = self.project / ".env"
        shutil.copy(shared, self.project / "web.env")
        with shared.open("a") as project:
            project.write(f"\nSERVER_ENV_FILE=web.env\n{SCOPE}=1\n")
        model = self.compose()
        self.assertEqual(model["x-derived-report-only"], "1")
        self.assertEqual({name: service["environment"][SCOPE]
                          for name, service in model["services"].items()
                          if SCOPE in service.get("environment", {})}, {WORKER: "1"})

    def projection(self, model, target):
        return subprocess.run([sys.executable, str(ROOT / "scripts/topic-report-environment.py"), target],
                              input=json.dumps(model), capture_output=True, text=True)

    def test_unselected_report_files_are_never_opened(self):
        with (self.project / ".env").open("a") as shared:
            shared.write(f"\nRUST_API_ROUTES=pca2\nPOLIS_JOBS_DERIVED_WORKER=1\n"
                         f"POLIS_TOPIC_REPORT_API_ENV_FILE={self.project}\n"
                         f"POLIS_TOPIC_REPORT_WORKER_ENV_FILE={self.project}\n")
        services = self.compose()["services"]
        self.assertEqual(services["nginx-proxy"]["environment"]["RUST_API_ROUTES"], "pca2")
        self.assertFalse(services[API]["environment"].get(ROUTE_READER))
        self.assertFalse(services[WORKER]["environment"].get(READER))

    def test_selected_worker_and_api_get_their_own_credentials(self):
        reader = "postgres://capture@reader.invalid/example"
        route = "postgres://published@reader.invalid/example"
        key = "generated-$literal"
        (self.project / "worker.env").write_text(f"{READER}={reader}\n{KEY}={key}\n")
        (self.project / "api.env").write_text(f"{ROUTE_READER}={route}\n")
        with (self.project / ".env").open("a") as shared:
            shared.write(f"\nPOLIS_TOPIC_REPORT_WORKER_ENV_FILE={self.project}/worker.env\n"
                         f"POLIS_TOPIC_REPORT_API_ENV_FILE={self.project}/api.env\n"
                         f"POLIS_JOBS_DERIVED_WORKER=1\n{NUMBERS}=1\n{TEXT}=1\n{CAP}=42\n"
                         f"{READS}=1\nRUST_API_ROUTES=delphiTopicReport\n"
                         "POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV=shadow-report\n")
        model = self.compose()
        services = model["services"]
        for target, expected in ((WORKER, {READER: reader, KEY: key}), (API, {ROUTE_READER: route})):
            result = self.projection(model, target)
            self.assertEqual(result.returncode, 0, result.stderr)
            projected = self.compose(result.stdout)["services"]
            for setting, value in expected.items():
                supplied = {name: service["environment"][setting] for name, service in projected.items()
                            if service.get("environment", {}).get(setting)}
                # Compose quotes dollars in its serialized model for re-interpolation.
                self.assertEqual({k: v.replace("$$", "$") for k, v in supplied.items()}, {target: value})
        self.assertEqual([name for name, service in services.items()
                          if service.get("command") == ["polis-topic-map", "derived-worker"]], [WORKER])
        worker = services[WORKER]["environment"]
        self.assertEqual([worker[k] for k in (NUMBERS, TEXT, CAP)], ["1", "1", "42"])
        self.assertEqual(services[API]["environment"][READS], "1")
        self.assertEqual(services[API]["environment"]["POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV"], "shadow-report")
        self.assertEqual(services["nginx-proxy"]["environment"]["RUST_API_ROUTES"], "delphiTopicReport")

    def test_private_files_cannot_change_other_settings_or_reuse_web_logins(self):
        shared_path = self.project / ".env"
        private = self.project / "reader.env"
        with shared_path.open("a") as shared:
            shared.write(f"\nPOLIS_TOPIC_REPORT_API_ENV_FILE={private}\n"
                         f"POLIS_TOPIC_REPORT_WORKER_ENV_FILE={private}\n"
                         "READ_ONLY_DATABASE_URL=postgres://common@db.invalid/db\n"
                         "POLIS_API_DATABASE_URL=postgres://main@db.invalid/db\n"
                         "QUEUE_DATABASE_URL=postgres://queue@db.invalid/db\n"
                         "POLIS_API_POST_VOTES_DATABASE_URL=postgres://voter@db.invalid/db\n"
                         "POLIS_API_DB_PASSWORD_FILE=/private/common-password\n")
        model = self.compose()
        for service, name in ((API, ROUTE_READER), (WORKER, READER)):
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

    def test_removing_route_settings_discards_previous_reader(self):
        shared = self.project / ".env"
        original = shared.read_text()
        private = self.project / "api.env"
        private.write_text(f"{ROUTE_READER}=postgres://published@db.invalid/db\n")
        shared.write_text(original + f"\nRUST_API_ROUTES=pca2,delphiTopicReport\n{READS}=1\n"
                          f"POLIS_TOPIC_REPORT_API_ENV_FILE={private}\n")
        (self.project / "web.env").write_text(f"{READS}=1\n")
        with shared.open("a") as project:
            project.write("SERVER_ENV_FILE=web.env\n")
        result = self.projection(self.compose(), API)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.compose(result.stdout)["services"][API]["environment"][ROUTE_READER])
        private.unlink()
        shared.write_text(original + "\nRUST_API_ROUTES=pca2\n")
        withdrawn = self.compose()["services"]
        self.assertEqual(withdrawn["nginx-proxy"]["environment"]["RUST_API_ROUTES"], "pca2")
        self.assertFalse(withdrawn[API]["environment"].get(READS))
        self.assertFalse(withdrawn[API]["environment"].get(ROUTE_READER))


if __name__ == "__main__":
    unittest.main()
