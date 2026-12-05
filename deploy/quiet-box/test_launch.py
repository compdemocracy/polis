import contextlib
import io
import json
import tarfile
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import launch

COMMIT = "a" * 40


class LauncherTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name)
        self.failed = None
        self.status = "0"
        self.calls = []
        self.capacity = "c7g.2xlarge"
        self.full = False
        self.missing = False
        self.delete_errors = 0
        self.settlement = self.enterContext(patch.object(launch, "settle"))
        self.api = patch.object(launch, "aws", side_effect=self.fake)
        self.api.start()
        self.addCleanup(self.api.stop)
        pause = patch.object(launch.time, "sleep")
        pause.start()
        self.addCleanup(pause.stop)

    def fake(self, service, action, *args):
        key = args[args.index("--key") + 1] if "--key" in args else ""
        call = key if key else action
        self.calls.append(call)
        if action == "invoke":
            self.event = json.loads(args[-2])
            self.request = launch.guard.fleet_request("lt-test", "1", "subnet-test", self.event["kind"],
                self.event["token"], self.event["expires"])
        if self.failed == call:
            raise RuntimeError("injected failure: " + call)

        if action == "describe-stacks":
            outputs = {k: k for k in ("TemplateId", "TemplateVersion", "Subnet", "Bucket", "Broker")}
            return {"Stacks": [{"Outputs": [{"OutputKey": k, "OutputValue": v} for k, v in outputs.items()]}]}
        if action == "invoke":
            if self.full:
                Path(args[-1]).write_text(json.dumps({"errorMessage": "budget exhausted"}))
                return {"FunctionError": "Unhandled"}
            Path(args[-1]).write_text(json.dumps({"FleetId": "fleet-owned"}))
            return {}
        if action == "describe-fleets":
            self.assertEqual(args[-1], "Name=type,Values=request")
            return {"Fleets": [{"FleetId": "unrelated", "Tags": []},
                               {"FleetId": "fleet-owned", "Tags": [] if self.full else self.request["TagSpecifications"][0]["Tags"]}]}
        if action == "describe-fleet-instances":
            return {"ActiveInstances": [{"InstanceId": "i-owned", "InstanceType": self.capacity}]}
        if action == "describe-instances":
            host = {"State": {"Name": "terminated" if self.missing else "running"},
                    "Architecture": "arm64", "PrivateIpAddress": "10.87.0.10", "Placement": {"Tenancy": "default"}}
            return {"Reservations": [{"Instances": [host]}]}
        if action == "get-object":
            if self.missing:
                raise RuntimeError("(NoSuchKey)")
            Path(args[-1]).write_text(self.status if key.endswith("/status") else "test evidence")
        if action == "wait":
            self.assertEqual(args, ("instance-terminated", "--instance-ids", "i-owned"))
            self.assertEqual(self.calls[-2], "delete-fleets")
        if action == "delete-fleets":
            self.assertEqual(args, ("--fleet-ids", "fleet-owned", "--terminate-instances"))
            if self.delete_errors:
                self.delete_errors -= 1
                return {"UnsuccessfulFleetDeletions": [{"Error": "unavailable"}]}
            return {"SuccessfulFleetDeletions": [{"FleetId": "fleet-owned"}]}
        return {}

    def run_series(self):
        launch.launch(COMMIT, "math-load", self.out / "bundle", self.out, "digest")

    def test_dry_run_for_both_series_makes_zero_calls(self):
        for series in ("math-load", "vote-safety"):
            with contextlib.redirect_stdout(io.StringIO()):
                launch.main([COMMIT, series, "--dry-run"])
        self.assertEqual(self.calls, [])

    def test_wrong_bundle_rejected_before_launch(self):
        bundle = self.out / "bundle.tar.gz"
        with tarfile.open(bundle, "w:gz") as tar:
            data = f"{COMMIT} math-load\n".encode()
            info = tarfile.TarInfo("revision")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            launch.main([COMMIT, "vote-safety", "--bundle", str(bundle), "--out", str(self.out / "new")])
        self.assertEqual(self.calls, [])

    def test_success_saves_evidence_and_terminates(self):
        start = datetime.now(timezone.utc)
        self.run_series()
        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])
        self.assertTrue((self.out / "logs.tar.gz").is_file())
        self.settlement.assert_called_once()
        r = self.request
        self.assertEqual(r["Type"], "request")
        self.assertTrue(r["TerminateInstancesWithExpiration"])
        delta = datetime.fromisoformat(r["ValidUntil"]) - start
        self.assertAlmostEqual(delta.total_seconds(), 3 * 3600, delta=2)
        self.assertEqual(r["OnDemandOptions"]["MaxTotalPrice"], "0.29")
        self.assertEqual(r["TargetCapacitySpecification"], {
            "DefaultTargetCapacityType": "on-demand", "TotalTargetCapacity": 1,
            "OnDemandTargetCapacity": 1, "SpotTargetCapacity": 0})

    def test_full_month_rejects_before_upload_or_launch(self):
        self.full = True
        with self.assertRaisesRegex(RuntimeError, "budget exhausted"):
            self.run_series()
        self.assertNotIn("inputs/digest.tar.gz", self.calls)
        self.assertNotIn("create-fleet", self.calls)

    def test_upload_failure_terminates_admitted_fleet(self):
        self.failed = "inputs/digest.tar.gz"
        with self.assertRaisesRegex(RuntimeError, "injected"):
            self.run_series()
        self.assertEqual(self.calls[-1], "delete-fleets")

    def test_lost_launch_response_recovers_only_its_fleet(self):
        self.failed = "invoke"
        with self.assertRaisesRegex(RuntimeError, "injected"):
            self.run_series()
        self.assertEqual(self.calls[-2:], ["describe-fleets", "delete-fleets"])

    def test_every_postlaunch_failure_terminates(self):
        for call in ("describe-fleet-instances", "describe-instances", "inputs/i-owned/request",
                     "results/i-owned/status", "results/i-owned/logs.tar.gz"):
            with self.subTest(call=call), self.assertRaisesRegex(RuntimeError, "injected"):
                self.failed = call
                try:
                    self.run_series()
                finally:
                    if call == "describe-fleet-instances":
                        self.assertEqual(self.calls[-1], "delete-fleets")
                    else:
                        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])

    def test_missing_results_from_dead_host_collects_console_and_terminates(self):
        self.missing = True
        with self.assertRaisesRegex(RuntimeError, "NoSuchKey"):
            self.run_series()
        self.assertTrue((self.out / "console.json").exists())
        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])

    def test_console_failure_cannot_skip_termination(self):
        self.missing = True
        self.failed = "get-console-output"
        with self.assertRaisesRegex(RuntimeError, "console"):
            self.run_series()
        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])

    def test_failed_series_keeps_evidence(self):
        self.status = "1"
        with self.assertRaisesRegex(RuntimeError, "series failed"):
            self.run_series()
        self.assertTrue((self.out / "logs.tar.gz").is_file())
        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])

    def test_wrong_instance_terminates_before_job_submission(self):
        self.capacity = "other"
        with self.assertRaisesRegex(RuntimeError, "unexpected timing host"):
            self.run_series()
        self.assertNotIn("inputs/i-owned/request", self.calls)
        self.assertEqual(self.calls[-1], "delete-fleets")

    def test_terminal_signal_while_waiting_terminates(self):
        with patch.object(launch, "get_result", side_effect=SystemExit(143)), self.assertRaises(SystemExit):
            self.run_series()
        self.assertEqual(self.calls[-2:], ["delete-fleets", "wait"])

    def test_delete_failure_retries_and_surfaces_exhaustion(self):
        self.delete_errors = 3
        with self.assertRaisesRegex(RuntimeError, "fleet deletion failed"):
            self.run_series()
        self.assertEqual(self.calls[-3:], ["delete-fleets"] * 3)
        self.assertTrue(self.request["TerminateInstancesWithExpiration"])


if __name__ == "__main__":
    unittest.main()
