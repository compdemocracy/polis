"""Regional disposable test capacity. Only the admission function can create fleets."""
import json
import os
import uuid
from datetime import datetime, timedelta, timezone
from decimal import ROUND_CEILING, Decimal

TAG = {"Key": "Purpose", "Value": "polis-quiet-timing"}
CAP = 50000  # USD cents
OVERHEAD = 500  # monthly control plane and artifact headroom
HOURS = 3
# On-Demand hourly price ceilings in USD, also used for Spot.
RATES = {"t4g.micro": ".0084", "t4g.small": ".0168", "t3a.micro": ".0094", "t3a.small": ".0188",
         "c7g.medium": ".0363", "c7g.large": ".0725", "c7g.xlarge": ".145",
         "c7g.2xlarge": ".29", "c7g.4xlarge": ".58", "m7g.large": ".0816",
         "m7g.xlarge": ".1632", "m7g.2xlarge": ".3264",
         "c7i.4xlarge": ".714", "c7i.large": ".08925", "c7i.xlarge": ".1785", "c7i.2xlarge": ".357",
         "m7i.large": ".1008", "m7i.xlarge": ".2016", "m7i.2xlarge": ".4032"}


def cents(amount):
    value = Decimal(str(amount))
    if not value.is_finite() or value < 0:
        raise ValueError("invalid dollar amount")
    return int((value * 100).to_integral_value(rounding=ROUND_CEILING))


def charge(kind, quiet, seconds=HOURS * 3600):
    disk = 64 if quiet else 128
    # gp3 baseline, shortest calendar month. Include bounded archive transfer,
    # storage, requests, and control-plane calls for this attempt.
    hours = Decimal(max(60, min(seconds, HOURS * 3600))) / 3600
    ancillary = Decimal(".25") + (0 if quiet else hours * Decimal(".45"))
    # Check guests shape all outbound traffic to 8 Mbit/s (10.8 GB/3 h).
    # Includes one public IPv4 address and evidence transfer.
    # A burstable comparison can consume both vCPUs' unlimited-mode surplus
    # credits for its entire life. Reserve the higher x86 Linux credit rate.
    credits = Decimal(".10") if kind.startswith("t") else 0
    return cents(hours * (Decimal(RATES[kind]) + credits + disk * Decimal(".08") / (28 * 24)) + ancillary)


def client(service, **credentials):
    import boto3
    return boto3.client(service, **credentials)


def spending():
    budget = client("budgets").describe_budget(AccountId=os.environ["ACCOUNT"],
        BudgetName=os.environ["BUDGET"])["Budget"]
    if budget["BudgetLimit"]["Unit"] != "USD" or cents(budget["BudgetLimit"]["Amount"]) != CAP:
        raise ValueError("unexpected budget limit")
    spent = budget["CalculatedSpend"]["ActualSpend"]
    if spent["Unit"] != "USD":
        raise ValueError("unexpected budget currency")
    return cents(spent["Amount"]), budget["CalculatedSpend"].get("ForecastedSpend")


def update_ledger(s3, month, change):
    key = f"admission/{month}/reservations.json"
    for _ in range(32):
        try:
            obj = s3.get_object(Bucket=os.environ["BUCKET"], Key=key)
            entries = json.load(obj["Body"])
            condition = {"IfMatch": obj["ETag"]}
        except s3.exceptions.NoSuchKey:
            entries = {}
            condition = {"IfNoneMatch": "*"}
        if not change(entries):
            return
        try:
            s3.put_object(Bucket=os.environ["BUCKET"], Key=key, Body=json.dumps(entries), **condition)
            return
        except Exception as exc:
            if getattr(exc, "response", {}).get("ResponseMetadata", {}).get("HTTPStatusCode") not in (409, 412):
                raise
    raise RuntimeError("reservation contention; try again")


def reserve(s3, month, token, cost, spent, specification):
    def book(entries):
        if spent >= CAP:
            raise ValueError("monthly budget exhausted")
        if token in entries:
            if entries[token] != [cost, specification]:
                raise ValueError("reservation token reused for another request")
            return
        # Count outstanding maxima and settled bounds, including already billed runs. This
        # deliberately errs toward early refusal while billing catches up.
        if spent + OVERHEAD + sum(v[0] for v in entries.values()) + cost > CAP:
            raise ValueError("monthly budget exhausted")
        entries[token] = [cost, specification]
        return True
    update_ledger(s3, month, book)


def deadline(event):
    expires = datetime.fromisoformat(event["expires"])
    if expires.tzinfo is None:
        raise ValueError("fleet deadline must include a time zone")
    return expires.astimezone(timezone.utc)


def settle(event):
    token = str(uuid.UUID(event["token"]))
    lane, kind, market = (event[k] for k in ("lane", "kind", "market"))
    expires = deadline(event)
    ec2 = client("ec2")
    if market == "spot":
        page = ec2.describe_instances(InstanceIds=[event["handle"]])
        instance, = [i for r in page["Reservations"] for i in r["Instances"]]
        ended = (instance["State"]["Name"] == "terminated" and instance["ClientToken"] == token
                 and TAG in instance.get("Tags", []))
    else:
        fleet, = ec2.describe_fleets(FleetIds=[event["handle"]])["Fleets"]
        ended = (fleet["FleetState"] == "deleted" and fleet.get("ClientToken") == token
                 and TAG in fleet.get("Tags", []))
    if not ended:
        raise ValueError("termination not yet confirmed for this reservation")
    # The broker admitted at most three hours before the immutable expiry.
    # Round up by a minute and retain fixed archive and API costs.
    start = expires - timedelta(hours=HOURS)
    seconds = int((datetime.now(timezone.utc) - start).total_seconds()) + 61
    cost = charge(kind, lane == "Quiet", seconds)
    spec = [lane, kind, market, expires.isoformat()]
    def close(entries):
        entry = entries.get(token)
        if entry is None or len(entry) == 3:
            return False
        if entry[1] != spec:
            raise ValueError("settlement does not match admission")
        entries[token] = [min(entry[0], cost), spec, "closed"]
        return True
    for month in sorted({start.strftime("%Y-%m"), expires.strftime("%Y-%m")}):
        update_ledger(client("s3"), month, close)
    return {"SettledCents": cost}


def fleet_request(template, version, subnet, kind, token, expires):
    price = format(Decimal(RATES[kind]), "f")
    request = {
        "Type": "request", "ClientToken": token, "ValidUntil": expires,
        "TerminateInstancesWithExpiration": True,
        "TargetCapacitySpecification": {"TotalTargetCapacity": 1, "DefaultTargetCapacityType": "on-demand",
            "SpotTargetCapacity": 0, "OnDemandTargetCapacity": 1},
        "LaunchTemplateConfigs": [{"LaunchTemplateSpecification": {"LaunchTemplateId": template, "Version": version},
            "Overrides": [{"InstanceType": kind, "SubnetId": subnet}]}],
        "TagSpecifications": [{"ResourceType": "fleet", "Tags": [TAG, {"Key": "TimingRun", "Value": token}]}],
    }
    request["OnDemandOptions"] = {"MaxTotalPrice": price}
    return request


def ready(now, expires):
    start = datetime.strptime(os.environ["FIRST_MONTH"], "%Y-%m")
    start_month = start.year * 12 + start.month
    if now.year * 12 + now.month < start_month or expires.year * 12 + expires.month >= start_month + 2:
        raise ValueError("outside the two billing months")
    credentials = {}
    if os.environ.get("TAG_READER"):
        assumed = client("sts").assume_role(RoleArn=os.environ["TAG_READER"], RoleSessionName="check-cost-tag")["Credentials"]
        credentials = {"aws_access_key_id": assumed["AccessKeyId"], "aws_secret_access_key": assumed["SecretAccessKey"],
                           "aws_session_token": assumed["SessionToken"]}
    tags = client("ce", **credentials).list_cost_allocation_tags(TagKeys=[TAG["Key"]], Status="Active")
    if not any(t["TagKey"] == TAG["Key"] and t["Status"] == "Active" for t in tags["CostAllocationTags"]):
        raise ValueError("activate the cost allocation tag before launching")
    subscriptions = client("sns").list_subscriptions_by_topic(TopicArn=os.environ["EMAIL_TOPIC"])
    if not any(s["Protocol"] == "email" and s["Endpoint"] == os.environ["ALERT_EMAIL"]
               and s["SubscriptionArn"].startswith("arn:") for s in subscriptions["Subscriptions"]):
        raise ValueError("confirm the budget email subscription before launching")


def broker(event, _context):
    if event.get("operation") == "settle":
        return settle(event)
    token = str(uuid.UUID(event["token"]))
    kind, market, lane = (event[k] for k in ("kind", "market", "lane"))
    if kind not in RATES or market not in ("spot", "on-demand"):
        raise ValueError("unsupported capacity")
    quiet = lane == "Quiet"
    if quiet:
        if (kind, market) != ("c7g.2xlarge", "on-demand"):
            raise ValueError("timing series requires fixed On-Demand hardware")
    elif lane != ("Arm" if kind.split(".")[0].endswith("g") else "X86"):
        raise ValueError("template architecture mismatch")
    now = datetime.now(timezone.utc)
    expires = deadline(event)
    if not now + timedelta(minutes=10) < expires <= now + timedelta(hours=HOURS):
        raise ValueError("invalid fleet deadline")
    # Do not borrow next month's unreported spend for a run booked this month.
    months = sorted({now.strftime("%Y-%m"), expires.strftime("%Y-%m")})
    ready(now, expires)
    spent, _ = spending()
    spec = [lane, kind, market, expires.isoformat()]
    for month in months:
        reserve(client("s3"), month, token, charge(kind, quiet), spent if month == months[0] else 0, spec)
    if market == "spot":
        # A request fleet cannot tag Spot root volumes. A one-time Spot instance
        # inherits both launch-template tags. Arm its independent expiry first.
        client("scheduler").create_schedule(Name="test-box-" + token, GroupName=os.environ["SCHEDULE_GROUP"],
            ClientToken=token, ScheduleExpression=f"at({expires - timedelta(minutes=1):%Y-%m-%dT%H:%M}:00)",
            FlexibleTimeWindow={"Mode": "OFF"}, ActionAfterCompletion="DELETE", Target={
                "Arn": os.environ["EXPIRY"], "RoleArn": os.environ["EXPIRY_ROLE"],
                "Input": json.dumps({"token": token}), "RetryPolicy": {"MaximumEventAgeInSeconds": 3600}})
        response = client("ec2").run_instances(ClientToken=token, MinCount=1, MaxCount=1,
            LaunchTemplate={"LaunchTemplateId": os.environ[lane], "Version": os.environ[lane + "Version"]},
            InstanceType=kind, InstanceMarketOptions={"MarketType": "spot", "SpotOptions": {
                "SpotInstanceType": "one-time", "MaxPrice": RATES[kind], "InstanceInterruptionBehavior": "terminate"}})
        return {"InstanceId": response["Instances"][0]["InstanceId"]}
    request = fleet_request(os.environ[lane], os.environ[lane + "Version"], os.environ["SUBNET" if quiet else "CHECK_SUBNET"],
                            kind, token, expires)
    return {"FleetId": client("ec2").create_fleet(**request)["FleetId"]}


def pages(call, **kwargs):
    while True:
        result = call(**kwargs)
        yield result
        if not result.get("NextToken"):
            return
        kwargs["NextToken"] = result["NextToken"]


def sweep(ec2):
    errors = []
    for page in pages(ec2.describe_fleets, Filters=[{"Name": "fleet-state", "Values": ["submitted", "active", "modifying"]}]):
        for fleet in page["Fleets"]:
            if TAG in fleet.get("Tags", []):
                try:
                    response = ec2.delete_fleets(FleetIds=[fleet["FleetId"]], TerminateInstances=True)
                    errors.extend(response.get("UnsuccessfulFleetDeletions", []))
                except ec2.exceptions.ClientError as error:
                    errors.append(str(error))
    filters = [{"Name": "tag:" + TAG["Key"], "Values": [TAG["Value"]]},
               {"Name": "instance-state-name", "Values": ["pending", "running", "stopping", "stopped"]}]
    for page in pages(ec2.describe_instances, Filters=filters):
        ids = [i["InstanceId"] for r in page["Reservations"] for i in r["Instances"]]
        if ids:
            try:
                ec2.terminate_instances(InstanceIds=ids)
            except ec2.exceptions.ClientError as error:
                errors.append(str(error))
    if errors:
        raise RuntimeError(f"budget sweep incomplete: {errors}")


def expire(event, _context):
    token = str(uuid.UUID(event["token"]))
    ec2 = client("ec2")
    filters = [{"Name": "client-token", "Values": [token]},
               {"Name": "tag:" + TAG["Key"], "Values": [TAG["Value"]]},
               {"Name": "instance-state-name", "Values": ["pending", "running", "stopping", "stopped"]}]
    for page in pages(ec2.describe_instances, Filters=filters):
        for reservation in page["Reservations"]:
            for instance in reservation["Instances"]:
                ec2.terminate_instances(InstanceIds=[instance["InstanceId"]])


def early_forecast(spent, now):
    # AWS may need five weeks of history for its first forecast. Use reported
    # MTD spend and elapsed calendar days until a native forecast is available.
    from calendar import monthrange
    days = monthrange(now.year, now.month)[1]
    forecast = spent * days / now.day
    for pct in (50, 75, 90):
        if forecast < CAP * pct / 100:
            continue
        key = f"admission/{now:%Y-%m}/pace-{pct}"
        s3 = client("s3")
        try:
            s3.get_object(Bucket=os.environ["BUCKET"], Key=key)["Body"].close()
            continue
        except s3.exceptions.NoSuchKey:
            pass
        client("sns").publish(TopicArn=os.environ["EMAIL_TOPIC"], Subject=f"Polis test boxes | pace forecast {pct}%",
            Message=f"Polis test boxes: the month-to-date spending pace projects at least {pct}% of the $500 monthly budget (${5*pct}). AWS Budgets has no forecast yet.")
        s3.put_object(Bucket=os.environ["BUCKET"], Key=key, Body=b"sent")


def watch(_event, _context):
    fn = client("lambda")
    name = os.environ["BROKER"]
    # Zero concurrency is a persistent service-side disable. Only an operator
    # can rearm it. Continue sweeping even after the billing month rolls over.
    locked = fn.get_function_concurrency(FunctionName=name).get("ReservedConcurrentExecutions") == 0
    if not locked:
        spent, forecast = spending()
        if spent < CAP:
            if forecast is None:
                early_forecast(spent, datetime.now(timezone.utc))
            return
        fn.put_function_concurrency(FunctionName=name, ReservedConcurrentExecutions=0)
    try:
        sweep(client("ec2"))
    finally:
        if not locked:
            client("sns").publish(TopicArn=os.environ["EMAIL_TOPIC"], Subject="Polis test boxes | spending stop",
                Message="Polis test boxes: reported monthly spend reached $500. Launches are disabled. AWS is terminating tagged test capacity in us-east-1.")


def alert(event, _context):
    for record in event["Records"]:
        topic = record["Sns"]["TopicArn"].split(":")[-1]
        mode, pct = topic.rsplit("-", 2)[-2:]
        if mode not in ("actual", "forecast") or pct not in ("50", "75", "90"):
            raise ValueError("unexpected budget notification")
        amount = CAP * int(pct) // 10000
        subject = f"Polis test boxes | {mode} {pct}%"
        message = f"Polis test boxes: {mode} monthly spend reached {pct}% of the $500 budget (${amount})."
        client("sns").publish(TopicArn=os.environ["EMAIL_TOPIC"], Subject=subject, Message=message)
