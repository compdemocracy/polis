"""Resolve the deployed Compose model with synthetic report credentials."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
WORKER = "delphi-derived-worker"
API = "polis-api"
NUMBERS = "POLIS_JOBS_TOPIC_REPORT_NUMBERS"
TEXT = "POLIS_JOBS_TOPIC_REPORT_TEXT"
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

    def compose(self):
        # Resolve the fixture's project files even if the invoking stack has
        # settings for another project. config does not need a Docker daemon.
        env = {k: v for k, v in os.environ.items() if k.startswith("DOCKER_") or k in ("PATH", "HOME")}
        env["COMPOSE_PROJECT_NAME"] = "report-compose-test"
        result = subprocess.run(
            ["docker", "compose", "-f", "docker-compose.yml", "--profile", "*",
             "config", "--format", "json"], cwd=self.project, env=env,
            capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)["services"]

    def test_absent_settings_leave_reports_off(self):
        services = self.compose()
        worker = services[WORKER]["environment"]
        self.assertEqual([worker[k] for k in (NUMBERS, TEXT, CAP)], ["0", "0", "0"])
        self.assertFalse(services[API]["environment"].get(READS))
        for service in services.values():
            for setting in (READER, KEY, ROUTE_READER):
                self.assertFalse(service.get("environment", {}).get(setting))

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
        services = self.compose()
        for setting, value, target in ((READER, reader, WORKER), (KEY, key, WORKER),
                                       (ROUTE_READER, route, API)):
            supplied = {name: service["environment"][setting] for name, service in services.items()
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


if __name__ == "__main__":
    unittest.main()
