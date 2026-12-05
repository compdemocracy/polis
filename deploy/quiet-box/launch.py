#!/usr/bin/env python3
"""Run one prebuilt arm64 timing series and collect its evidence."""
import argparse
import hashlib
import json
import re
import signal
import subprocess
import sys
import tarfile
import time
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

from control import guard

REGION = "us-east-1"
STACK = "PolisQuietBox"
HOURS = 3
MAX_BUNDLE_BYTES = 2 << 30


def aws(service, action, *args):
    command = ["aws", "--region", REGION, "--no-cli-pager", "--output", "json", service, action, *map(str, args)]
    proc = subprocess.run(command, capture_output=True, text=True, check=False)
    if proc.returncode:
        raise RuntimeError(f"{service} {action}: {proc.stderr.strip()}")
    return json.loads(proc.stdout or "{}")


def admit(outputs, dest, event):
    result = dest / ("settlement.json" if event.get("operation") == "settle" else "admission.json")
    response = aws("lambda", "invoke", "--function-name", outputs["Broker"],
                   "--cli-binary-format", "raw-in-base64-out", "--payload", json.dumps(event), result)
    answer = json.loads(result.read_text())
    if response.get("FunctionError"):
        raise RuntimeError(f"admission refused: {answer.get('errorMessage', 'unknown error')}")
    return answer


def settle(outputs, dest, event, handle):
    try:
        admit(outputs, dest, dict(event, operation="settle", handle=handle))
    except (RuntimeError, OSError, ValueError) as error:
        print(f"Full reservation retained: {error}", file=sys.stderr)


def delete_fleet(fleet_id):
    for attempt in range(3):
        try:
            response = aws("ec2", "delete-fleets", "--fleet-ids", fleet_id, "--terminate-instances")
            if response.get("UnsuccessfulFleetDeletions") or not response["SuccessfulFleetDeletions"]:
                raise RuntimeError(f"fleet deletion failed: {response}")
            return
        except RuntimeError:
            if attempt == 2:
                raise
            time.sleep(2)


def recover_launch(token, market):
    # A lost response may hide an accepted launch. Match only the original
    # request token; its independent provider expiry remains armed throughout.
    for attempt in range(4):
        if market == "spot":
            page = aws("ec2", "describe-instances", "--filters", f"Name=client-token,Values={token}",
                       "Name=tag:Purpose,Values=polis-quiet-timing")
            ids = [i["InstanceId"] for r in page["Reservations"] for i in r["Instances"]
                   if i["State"]["Name"] in ("pending", "running", "stopping", "stopped")]
            if ids:
                aws("ec2", "terminate-instances", "--instance-ids", *ids)
                aws("ec2", "wait", "instance-terminated", "--instance-ids", *ids)
                return
        else:
            tag = {"Key": "TimingRun", "Value": token}
            fleets = aws("ec2", "describe-fleets", "--filters", "Name=type,Values=request")["Fleets"]
            owned = [f["FleetId"] for f in fleets if tag in f.get("Tags", [])]
            if owned:
                for fleet in owned:
                    delete_fleet(fleet)
                return
        if attempt < 3:
            time.sleep(2)


def wait_instance(fleet_id, kind="c7g.2xlarge", stop=None):
    deadline = time.monotonic() + 600
    while time.monotonic() < deadline:
        if stop is not None and stop.exists():
            raise RuntimeError("table stopped")
        instances = aws("ec2", "describe-fleet-instances", "--fleet-id", fleet_id)["ActiveInstances"]
        if instances:
            instance, = instances
            if instance["InstanceType"] != kind or instance.get("SpotInstanceRequestId"):
                raise RuntimeError(f"unexpected timing host: {instance}")
            return instance["InstanceId"]
        time.sleep(5)
    raise RuntimeError("no instance from timing fleet")


def get_result(bucket, instance, dest, deadline, stop=None):
    prefix = f"results/{instance}"
    while time.monotonic() < deadline:
        if stop is not None and stop.exists():
            raise RuntimeError("table stopped")
        try:
            aws("s3api", "get-object", "--bucket", bucket, "--key", f"{prefix}/status", dest / "status")
            break
        except RuntimeError as exc:
            if "(NoSuchKey)" not in str(exc):
                raise
        state = aws("ec2", "describe-instances", "--instance-ids", instance)["Reservations"][0]["Instances"][0]
        if state["State"]["Name"] in ("terminated", "shutting-down", "stopped", "stopping"):
            # S3 status can arrive between the GET and the state read.
            aws("s3api", "get-object", "--bucket", bucket, "--key", f"{prefix}/status", dest / "status")
            break
        time.sleep(15)
    else:
        raise RuntimeError("timing series exceeded fleet deadline")
    partial = dest / "logs.tar.gz.partial"
    aws("s3api", "get-object", "--bucket", bucket, "--key", f"{prefix}/logs.tar.gz", partial)
    partial.rename(dest / "logs.tar.gz")
    status = (dest / "status").read_text().strip()
    if status != "0":
        raise RuntimeError(f"timing series failed ({status}); see {dest / 'logs.tar.gz'}")


def launch(commit, series, bundle, dest, digest):
    stack, = aws("cloudformation", "describe-stacks", "--stack-name", STACK)["Stacks"]
    outputs = {r["OutputKey"]: r["OutputValue"] for r in stack["Outputs"]}
    bucket = outputs["Bucket"]
    token = str(uuid.uuid4())
    receipt = dest / "request"
    receipt.write_text(f"{commit} {series} {digest}\n")
    expires = datetime.now(timezone.utc) + timedelta(hours=HOURS)
    deadline = time.monotonic() + HOURS * 3600
    event = {"kind": "c7g.2xlarge", "market": "on-demand", "lane": "Quiet",
             "token": token, "expires": expires.isoformat()}
    (dest / "fleet-request.json").write_text(json.dumps(event, indent=2))
    fleet_id = instance = None
    try:
        fleet_id = admit(outputs, dest, event)["FleetId"]
        aws("s3api", "put-object", "--bucket", bucket, "--key", f"inputs/{digest}.tar.gz", "--body", bundle)
        (dest / "fleet-id").write_text(fleet_id + "\n")
        print(f"Requested {fleet_id}; EC2 expiry {expires.isoformat()}", flush=True)
        instance = wait_instance(fleet_id)
        (dest / "instance-id").write_text(instance + "\n")
        print(f"Running {series} at {commit} on {instance}; evidence in {dest}", flush=True)
        info = aws("ec2", "describe-instances", "--instance-ids", instance)
        (dest / "instance.json").write_text(json.dumps(info, indent=2))
        host = info["Reservations"][0]["Instances"][0]
        if (host.get("InstanceLifecycle") or host["Architecture"] != "arm64"
                or host["Placement"]["Tenancy"] != "default" or host.get("PublicIpAddress")
                or host["PrivateIpAddress"] != "10.87.0.10"):
            raise RuntimeError("host does not match the private On-Demand arm64 template")
        aws("s3api", "put-object", "--bucket", bucket, "--key", f"inputs/{instance}/request", "--body", receipt)
        get_result(bucket, instance, dest, deadline)
    finally:
        try:
            if instance and not (dest / "logs.tar.gz").exists():
                console = aws("ec2", "get-console-output", "--instance-id", instance, "--latest")
                (dest / "console.json").write_text(json.dumps(console, indent=2))
        finally:
            if fleet_id:
                delete_fleet(fleet_id)
                if instance:
                    aws("ec2", "wait", "instance-terminated", "--instance-ids", instance)
                settle(outputs, dest, event, fleet_id)
            else:
                recover_launch(token, "on-demand")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("commit", help="full Git commit ID")
    parser.add_argument("series", choices=["vote-safety", "math-load"])
    parser.add_argument("--bundle", type=Path, help="archive produced by prepare.sh")
    parser.add_argument("--out", type=Path, help="new local evidence directory")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)
    if not re.fullmatch("[0-9a-f]{40}", args.commit):
        parser.error("expected a full lowercase Git commit ID")
    if args.dry_run:
        print(f"{args.series} at {args.commit}: one c7g.2xlarge On-Demand in {REGION}, "
              f"64 GiB gp3, {HOURS} hours, ${guard.charge('c7g.2xlarge', True)/100:.2f} reservation, $500/UTC month")
        return
    if args.bundle is None or args.out is None:
        parser.error("--bundle and --out required to launch")
    if args.bundle.stat().st_size > MAX_BUNDLE_BYTES:
        parser.error("bundle exceeds 2 GiB")
    with tarfile.open(args.bundle, mode="r|gz") as archive:
        first = archive.next()
        if not first or first.name != "revision" or not first.isfile() or first.size > 128:
            parser.error("expected prepare.sh archive with revision first")
        if archive.extractfile(first).read().decode().strip() != f"{args.commit} {args.series}":
            parser.error("bundle commit or series mismatch")
    digest = hashlib.sha256()
    with args.bundle.open("rb") as src:
        for chunk in iter(lambda: src.read(1 << 20), b""):
            digest.update(chunk)
    args.out.mkdir(parents=True, exist_ok=False)
    launch(args.commit, args.series, args.bundle, args.out, digest.hexdigest())


if __name__ == "__main__":
    def interrupted(signum, _frame):
        raise SystemExit(128 + signum)
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, interrupted)
    try:
        main()
    except (OSError, RuntimeError, tarfile.TarError, KeyboardInterrupt) as error:
        sys.exit(f"quiet box: {error}")
