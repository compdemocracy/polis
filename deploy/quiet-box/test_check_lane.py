import contextlib
import io
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import check_lane as lane


class CheckLaneTest(unittest.TestCase):
    def setUp(self):
        self.out = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(lane.launch, "settle"))
        self.api = self.enterContext(patch.object(lane.launch, "aws"))

    def test_dry_run_and_full_browser_group(self):
        chain = ["test-images"] + [f"e2e-{n}" for n in range(1, 7)] + ["e2e-combine"]
        with contextlib.redirect_stdout(io.StringIO()):
            lane.main(["--dry-run", *chain])
            lane.main(["--dry-run", "tls-api"])
        self.assertEqual([r["check"] for r in lane.selection(list(reversed(chain)))], chain)
        with self.assertRaisesRegex(ValueError, "complete"):
            lane.selection(["e2e-1"])
        self.api.assert_not_called()

    def invoke(self, names):
        args = [*names, "--out", str(self.out), "--data", ".", "--repo", ".", "--commit", "a" * 40,
                "--base", "b" * 40, "--event", "pull_request"]
        self.enterContext(patch.object(lane, "package", return_value=(self.out / "in", "digest")))
        self.api.return_value = {"Stacks": [{"Outputs": []}]}
        lane.main(args)

    def test_spot_capacity_refusal_restarts_once_with_a_new_admission(self):
        attempts = self.enterContext(patch.object(lane, "run_attempt"))
        def run(_outputs, _kind, market, _archive, _digest, _commit, dest, _stop):
            dest.mkdir()
            if market == "spot":
                raise lane.SpotUnavailable("capacity")
        attempts.side_effect = run
        publish = self.enterContext(patch.object(lane, "publish"))
        self.invoke(["coordinator"])
        self.assertEqual([c.args[2] for c in attempts.call_args_list], ["spot", "on-demand"])
        self.assertTrue((self.out / "spot/interruption").exists())
        publish.assert_called_once()

    def test_refusal_or_test_failure_cannot_trigger_fallback(self):
        attempts = self.enterContext(patch.object(lane, "run_attempt", side_effect=RuntimeError("admission refused")))
        with self.assertRaisesRegex(RuntimeError, "refused"):
            self.invoke(["coordinator"])
        self.assertEqual(attempts.call_count, 1)
        self.assertIn("setup1", (self.out / "results.tsv").read_text())
        self.assertTrue((self.out / "box.done").is_file())

    def test_stop_prevents_admission(self):
        (self.out / "STOP").touch()
        attempts = self.enterContext(patch.object(lane, "run_attempt"))
        with self.assertRaisesRegex(RuntimeError, "stopped"):
            self.invoke(["coordinator"])
        attempts.assert_not_called()

    def test_failed_check_publishes_original_result_and_log(self):
        when = "2026-01-02T00:00:00Z"
        row = f"lint\t1\t1\t1\t4\t1\t2\t0\t{when}\t{when}\n"
        archive = self.out / "evidence.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            for name, data in [("results.tsv", row), ("logs/lint.log", "assertion failed"), ("box.done", when)]:
                data = data.encode()
                member = tarfile.TarInfo(name)
                member.size = len(data)
                tar.addfile(member, io.BytesIO(data))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            lane.publish(archive, self.out, ["lint", "coordinator"])
        self.assertFalse((self.out / "box.done").exists())
        lane.publish(archive, self.out, ["lint"])
        self.assertEqual((self.out / "results.tsv").read_text(), row)
        self.assertEqual((self.out / "logs/lint.log").read_text(), "assertion failed")

    def test_spot_interruption_is_retried_only_after_termination(self):
        self.enterContext(patch.object(lane.launch, "admit", return_value={"InstanceId": "i-test"}))
        host = {"InstanceType": "c7i.large", "Architecture": "x86_64", "InstanceLifecycle": "spot",
                "Tags": [lane.guard.TAG]}
        self.enterContext(patch.object(lane, "instance_info", side_effect=[
            host, dict(host, StateReason={"Code": "Server.SpotInstanceTermination"})]))
        self.enterContext(patch.object(lane.launch, "get_result", side_effect=RuntimeError("status missing")))
        with self.assertRaises(lane.SpotUnavailable):
            lane.run_attempt({"Bucket": "test"}, "c7i.large", "spot", self.out / "bundle", "digest",
                             "a" * 40, self.out / "spot", self.out / "STOP")
        self.assertEqual(self.api.call_args_list[-2].args, ("ec2", "terminate-instances", "--instance-ids", "i-test"))
        self.assertEqual(self.api.call_args_list[-1].args, ("ec2", "wait", "instance-terminated", "--instance-ids", "i-test"))

    def test_check_fleet_cleanup_on_failed_artifact_upload(self):
        self.enterContext(patch.object(lane.launch, "admit", return_value={"FleetId": "fleet-test"}))
        self.enterContext(patch.object(lane.launch, "wait_instance", return_value="i-test"))
        self.enterContext(patch.object(lane, "instance_info", return_value={
            "InstanceType": "c7g.large", "Architecture": "arm64", "Tags": [lane.guard.TAG]}))
        remove = self.enterContext(patch.object(lane.launch, "delete_fleet"))
        self.api.side_effect = [RuntimeError("upload"), {}]
        with self.assertRaisesRegex(RuntimeError, "upload"):
            lane.run_attempt({"Bucket": "test"}, "c7g.large", "on-demand", self.out / "bundle", "digest",
                             "a" * 40, self.out / "on-demand", self.out / "STOP")
        remove.assert_called_once_with("fleet-test")
        self.assertEqual(self.api.call_args_list[-1].args, ("ec2", "wait", "instance-terminated", "--instance-ids", "i-test"))

    def test_lost_spot_response_recovers_only_original_token(self):
        self.enterContext(patch.object(lane.launch, "admit", side_effect=RuntimeError("lost response")))
        self.api.side_effect = [{"Reservations": [{"Instances": [{"InstanceId": "i-owned", "State": {"Name": "running"}}]}]}, {}, {}]
        with self.assertRaisesRegex(RuntimeError, "lost response"):
            lane.run_attempt({"Bucket": "test"}, "c7g.large", "spot", self.out / "bundle", "digest",
                             "a" * 40, self.out / "spot", self.out / "STOP")
        token_filter = self.api.call_args_list[0].args[3]
        self.assertRegex(token_filter, "^Name=client-token,Values=[a-f0-9-]{36}$")
        self.assertEqual(self.api.call_args_list[-1].args, ("ec2", "wait", "instance-terminated", "--instance-ids", "i-owned"))
