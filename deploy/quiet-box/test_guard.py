import json
import os
import unittest
import uuid
from datetime import datetime, timedelta, timezone
from io import StringIO
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

from control import guard


class Absent(Exception):
    pass


class Conflict(Exception):
    def __init__(self):
        super().__init__("conditional write failed")
        self.response = {"ResponseMetadata": {"HTTPStatusCode": 412}}


class Storage:
    exceptions = SimpleNamespace(NoSuchKey=Absent)

    def __init__(self):
        self.entries = {}
        self.compete = False

    def get_object(self, Bucket, Key):
        if Key not in self.entries:
            raise Absent
        data = self.entries[Key]
        return {"Body": StringIO(data), "ETag": str(len(data))}

    def put_object(self, Bucket, Key, Body, **condition):
        if self.compete:
            self.compete = False
            self.entries[Key] = json.dumps({"other": [49390, []]})
            raise Conflict
        assert condition == ({"IfMatch": str(len(self.entries[Key]))} if Key in self.entries else {"IfNoneMatch": "*"})
        self.entries[Key] = Body


class GuardTest(unittest.TestCase):
    def setUp(self):
        self.clients = {s: MagicMock() for s in ("ec2", "budgets", "lambda", "sns", "ce", "scheduler")}
        self.clients["s3"] = Storage()
        self.enterContext(patch.object(guard, "client", side_effect=self.clients.__getitem__))
        self.enterContext(patch.dict(os.environ, {"BUCKET": "test", "ACCOUNT": "test", "BUDGET": "budget",
            "EMAIL_TOPIC": "email", "BROKER": "broker", "SUBNET": "subnet", "Quiet": "lt", "QuietVersion": "1"}))
        self.enterContext(patch.dict(os.environ, {"FIRST_MONTH": datetime.now(timezone.utc).strftime("%Y-%m"),
            "ALERT_EMAIL": "operator@example.invalid", "Arm": "lt-arm", "ArmVersion": "1", "X86": "lt-x86",
            "X86Version": "1", "CHECK_SUBNET": "check", "EXPIRY": "expire", "EXPIRY_ROLE": "role", "SCHEDULE_GROUP": "group"}))
        self.clients["ce"].list_cost_allocation_tags.return_value = {"CostAllocationTags": [{"TagKey": "Purpose", "Status": "Active"}]}
        self.clients["sns"].list_subscriptions_by_topic.return_value = {"Subscriptions": [
            {"Protocol": "email", "Endpoint": "operator@example.invalid", "SubscriptionArn": "arn:confirmed"}]}
        self.budget = {"BudgetLimit": {"Unit": "USD", "Amount": "500"},
            "CalculatedSpend": {"ForecastedSpend": {"Amount": "100", "Unit": "USD"}, "ActualSpend": {"Amount": "0", "Unit": "USD"}}}
        self.clients["budgets"].describe_budget.return_value = {"Budget": self.budget}

    def test_equality_admits_one_cent_over_refused(self):
        for spent, ok in ((49385, True), (49386, False)):
            with self.subTest(spent=spent):
                args = (Storage(), "month", "test", 115, spent, [])
                if ok:
                    guard.reserve(*args)
                else:
                    with self.assertRaisesRegex(ValueError, "exhausted"):
                        guard.reserve(*args)

    def test_concurrent_launch_rereads_winner(self):
        store = Storage()
        store.compete = True
        with self.assertRaisesRegex(ValueError, "exhausted"):
            guard.reserve(store, "month", "loser", 111, 0, [])
        self.assertNotIn("loser", next(iter(store.entries.values())))

    def test_retry_idempotency(self):
        args = (self.clients["s3"], "month", "one", 125, 0)
        guard.reserve(*args, ["x"])
        guard.reserve(*args, ["x"])
        with self.assertRaisesRegex(ValueError, "reused"):
            guard.reserve(*args, ["y"])

    def test_lifetime_and_rollover(self):
        now = datetime(2027, 1, 31, 23, tzinfo=timezone.utc)
        event = {"token": str(uuid.uuid4()), "kind": "c7g.2xlarge", "lane": "Quiet", "market": "on-demand",
                     "expires": (now + timedelta(hours=3)).isoformat()}
        with patch.dict(os.environ, {"FIRST_MONTH": "2027-01"}), patch.object(guard, "datetime", wraps=datetime) as clock:
            clock.now.return_value = now
            guard.broker(event, None)
            self.assertEqual(len(self.clients["s3"].entries), 2)
            request = self.clients["ec2"].create_fleet.call_args.kwargs
            self.assertEqual(request["ValidUntil"], now + timedelta(hours=3))
            self.assertTrue(request["TerminateInstancesWithExpiration"])
            self.assertIn(guard.TAG, request["TagSpecifications"][0]["Tags"])
            event["expires"] = (now + timedelta(hours=4)).isoformat()
            with self.assertRaisesRegex(ValueError, "deadline"):
                guard.broker(event, None)
        self.assertEqual(self.clients["ec2"].create_fleet.call_count, 1)

    def test_unavailable_cost_refuses_launch(self):
        self.budget.pop("CalculatedSpend")
        event = {"token": str(uuid.uuid4()), "kind": "c7g.2xlarge", "lane": "Quiet", "market": "on-demand",
                     "expires": (datetime.now(timezone.utc) + timedelta(hours=2)).isoformat()}
        with self.assertRaises(KeyError):
            guard.broker(event, None)
        self.clients["ec2"].create_fleet.assert_not_called()

    def test_stop_exactly_at_cap_and_keep_sweeping_after_rollover(self):
        fn, ec2 = self.clients["lambda"], self.clients["ec2"]
        fn.get_function_concurrency.return_value = {}
        self.budget["CalculatedSpend"]["ActualSpend"]["Amount"] = "499.99"
        guard.watch({}, None)
        fn.put_function_concurrency.assert_not_called()
        self.budget["CalculatedSpend"]["ActualSpend"]["Amount"] = "500"
        ec2.describe_fleets.side_effect = [{"Fleets": [{"FleetId": "unrelated"}], "NextToken": "next"},
            {"Fleets": [{"FleetId": "ours", "Tags": [guard.TAG]}]}, {"Fleets": []}]
        ec2.delete_fleets.return_value = {}
        ec2.describe_instances.return_value = {"Reservations": [{"Instances": [{"InstanceId": "i-test"}]}]}
        guard.watch({}, None)
        fn.put_function_concurrency.assert_called_once_with(FunctionName="broker", ReservedConcurrentExecutions=0)
        ec2.delete_fleets.assert_called_once_with(FleetIds=["ours"], TerminateInstances=True)
        ec2.terminate_instances.assert_called_once_with(InstanceIds=["i-test"])
        self.assertIn({"Name": "tag:Purpose", "Values": ["polis-quiet-timing"]},
                      ec2.describe_instances.call_args.kwargs["Filters"])
        fn.get_function_concurrency.return_value = {"ReservedConcurrentExecutions": 0}
        self.clients["budgets"].describe_budget.side_effect = AssertionError("billing unavailable")
        guard.watch({}, None)
        self.assertEqual(ec2.terminate_instances.call_count, 2)

    def test_six_alert_bodies(self):
        for mode in ("actual", "forecast"):
            for pct, amount in ((50, 250), (75, 375), (90, 450)):
                guard.alert({"Records": [{"Sns": {"TopicArn": f"arn:test:boxes-{mode}-{pct}"}}]}, None)
                self.clients["sns"].publish.assert_called_with(TopicArn="email",
                    Subject=f"Polis test boxes | {mode} {pct}%",
                    Message=f"Polis test boxes: {mode} monthly spend reached {pct}% of the $500 budget (${amount}).")

    def event(self):
        return {"token": str(uuid.uuid4()), "kind": "c7i.large", "lane": "X86", "market": "spot",
                    "expires": (datetime.now(timezone.utc) + timedelta(hours=3)).isoformat()}

    def test_spot_arms_expiry_before_launch_and_selects_native_template(self):
        api = self.clients["ec2"]
        def run(**kwargs):
            self.assertTrue(self.clients["scheduler"].create_schedule.called)
            self.assertEqual(kwargs["LaunchTemplate"]["LaunchTemplateId"], "lt-x86")
            self.assertEqual((kwargs["MinCount"], kwargs["MaxCount"]), (1, 1))
            self.assertEqual(kwargs["InstanceMarketOptions"]["SpotOptions"]["SpotInstanceType"], "one-time")
            return {"Instances": [{"InstanceId": "spot"}]}
        api.run_instances.side_effect = run
        event = self.event()
        self.assertEqual(guard.broker(event, None), {"InstanceId": "spot"})
        schedule = self.clients["scheduler"].create_schedule.call_args.kwargs
        self.assertEqual(schedule["Target"]["Input"], json.dumps({"token": event["token"]}))
        self.assertEqual(schedule["ActionAfterCompletion"], "DELETE")
        api.describe_instances.return_value = {"Reservations": [{"Instances": [{"InstanceId": "spot"}]}]}
        guard.expire({"token": event["token"]}, None)
        api.terminate_instances.assert_called_once_with(InstanceIds=["spot"])
        self.assertIn({"Name": "client-token", "Values": [event["token"]]}, api.describe_instances.call_args.kwargs["Filters"])

    def test_failed_expiry_schedule_prevents_spot_start(self):
        self.clients["scheduler"].create_schedule.side_effect = RuntimeError("schedule unavailable")
        with self.assertRaisesRegex(RuntimeError, "schedule unavailable"):
            guard.broker(self.event(), None)
        self.clients["ec2"].run_instances.assert_not_called()

    def test_activation_subscription_and_campaign_are_required(self):
        event = self.event()
        with patch.dict(os.environ, {"FIRST_MONTH": "2000-01"}), self.assertRaisesRegex(ValueError, "billing months"):
            guard.broker(event, None)
        self.clients["sns"].list_subscriptions_by_topic.return_value = {"Subscriptions": []}
        with self.assertRaisesRegex(ValueError, "confirm"):
            guard.broker(event, None)
        self.clients["ce"].list_cost_allocation_tags.return_value = {"CostAllocationTags": []}
        with self.assertRaisesRegex(ValueError, "activate"):
            guard.broker(event, None)
        self.clients["ec2"].run_instances.assert_not_called()

    def test_forecast_thresholds_before_aws_has_history(self):
        store = MagicMock()
        store.exceptions = SimpleNamespace(NoSuchKey=Absent)
        store.get_object.side_effect = Absent
        self.clients["s3"] = store
        guard.early_forecast(8000, datetime(2027, 4, 6, tzinfo=timezone.utc))
        messages = [c.kwargs["Subject"] for c in self.clients["sns"].publish.call_args_list]
        self.assertEqual(messages, ["Polis test boxes | pace forecast 50%", "Polis test boxes | pace forecast 75%"])
        store.get_object.side_effect = None
        guard.early_forecast(8000, datetime(2027, 4, 6, tzinfo=timezone.utc))
        self.assertEqual(self.clients["sns"].publish.call_count, 2)

    def test_only_verified_terminal_capacity_returns_unused_reservation(self):
        now = datetime(2027, 2, 1, 0, 1, tzinfo=timezone.utc)
        expires = now + timedelta(hours=2, minutes=50)
        token = str(uuid.uuid4())
        spec = ["X86", "c7i.xlarge", "spot", expires.isoformat()]
        store = self.clients["s3"]
        for month in ("2027-01", "2027-02"):
            guard.reserve(store, month, token, 219, 0, spec)
        event = {"token": token, "kind": "c7i.xlarge", "lane": "X86", "market": "spot", "expires": expires.isoformat(),
                     "handle": "i-test", "operation": "settle"}
        instance = {"State": {"Name": "running"}, "ClientToken": token, "Tags": [guard.TAG]}
        self.clients["ec2"].describe_instances.return_value = {"Reservations": [{"Instances": [instance]}]}
        with patch.object(guard, "datetime", wraps=datetime) as clock:
            clock.now.return_value = now
            with self.assertRaisesRegex(ValueError, "termination"):
                guard.broker(event, None)
            instance["State"]["Name"] = "terminated"
            with self.assertRaisesRegex(ValueError, "termination"):
                guard.broker(dict(event, token=str(uuid.uuid4())), None)
            result = guard.broker(event, None)
            self.assertLess(result["SettledCents"], 219)
            for entry in store.entries.values():
                self.assertEqual(json.loads(entry)[token], [result["SettledCents"], spec, "closed"])
            guard.broker(event, None)
            with self.assertRaisesRegex(ValueError, "reused"):
                guard.reserve(store, "2027-02", token, 219, 0, spec)

    def test_offset_deadline_is_scheduled_and_reserved_in_utc(self):
        now = datetime(2027, 1, 31, 22, tzinfo=timezone.utc)
        deadline = (now + timedelta(hours=3)).astimezone(timezone(timedelta(hours=-8)))
        event = dict(self.event(), expires=deadline.isoformat())
        self.clients["ec2"].run_instances.return_value = {"Instances": [{"InstanceId": "i-test"}]}
        with patch.dict(os.environ, {"FIRST_MONTH": "2027-01"}), patch.object(guard, "datetime", wraps=datetime) as clock:
            clock.now.return_value = now
            guard.broker(event, None)
        self.assertEqual(self.clients["scheduler"].create_schedule.call_args.kwargs["ScheduleExpression"],
                         "at(2027-02-01T00:59:00)")
        self.assertEqual(len(self.clients["s3"].entries), 2)
