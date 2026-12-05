#!/usr/bin/env python3
"""Run a selected check group on one disposable box and recover its table rows."""
import argparse
import csv
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

import launch
from control import guard


class SpotUnavailable(RuntimeError):
    pass


def selection(names):
    with Path(__file__).with_name("check-boxes.tsv").open() as src:
        rows = list(csv.DictReader(src, delimiter="\t"))
    chosen = [r for r in rows if r["check"] in names]
    if len(chosen) != len(names) or not chosen:
        raise ValueError("unknown or duplicate check")
    groups = {r["group"] for r in chosen}
    if len(groups) != 1 or [r["check"] for r in chosen] != [r["check"] for r in rows if r["group"] in groups]:
        raise ValueError("select one complete check group, including every ordered browser step")
    if len({(r["market"], r["instance_type"]) for r in chosen}) != 1:
        raise ValueError("inconsistent group shape")
    return chosen


def package(args, rows, tmp):
    stage = tmp / "stage"
    stage.mkdir()
    if subprocess.check_output(["git", "-C", args.repo, "rev-parse", "HEAD"], text=True).strip() != args.commit:
        raise ValueError("worktree HEAD differs from the table revision")
    subprocess.run(["git", "-C", args.repo, "merge-base", "--is-ancestor", args.base, args.commit], check=True)
    subprocess.run(["git", "-C", args.repo, "bundle", "create", stage / "source.bundle", "HEAD"], check=True)
    with (args.data / "checks.tsv").open() as src:
        index = {r[0]: int(r[1]) for r in csv.reader((l for l in src if l.strip() and not l.startswith("#")), delimiter="\t")}
    with Path(__file__).with_name("check-boxes.tsv").open() as src:
        mapped = {r["check"] for r in csv.DictReader(src, delimiter="\t")}
    if set(index) != mapped:
        raise ValueError("box map differs from the installed check catalogue; update it before booking")
    for name in ("start.sh", "check.sh", "lane.sh", "finale.sh", "series.sh", "cleanup.sh", "portlock.sh"):
        shutil.copyfile(args.data / "box" / name, stage / name)
    shutil.copyfile(args.data / "known.tsv", stage / "known.tsv")
    (stage / "run.env").write_text(f"FAN_NAME=table\nFAN_SHA={args.commit}\nFAN_BASE={args.base}\n"
        f"FAN_EVENT={args.event}\nFAN_OS=linux\nFAN_BOX=cloud\nFAN_QUIET_LOAD=3\nCOLLECT_SAMPLES={int(bool(args.qualify_type))}\n")
    lane = "quiet" if rows[0]["market"] == "on-demand" else "1"
    (stage / "plan.tsv").write_text("".join(f"{lane}\t{i}\t{r['check']}\t0\n" for i, r in enumerate(rows, 1)))
    (stage / "index.tsv").write_text("".join(f"{r['check']}\t{index[r['check']]}\n" for r in rows))
    archive = tmp / "inputs.tar.gz"
    with tarfile.open(archive, "w:gz", compresslevel=1) as tar:
        for f in sorted(stage.iterdir()):
            tar.add(f, arcname=f.name)
    if archive.stat().st_size > launch.MAX_BUNDLE_BYTES:
        raise ValueError("check bundle exceeds 2 GiB")
    with archive.open("rb") as src:
        digest = hashlib.file_digest(src, "sha256").hexdigest()
    return archive, digest


def instance_info(instance):
    for attempt in range(6):
        try:
            return launch.aws("ec2", "describe-instances", "--instance-ids", instance)["Reservations"][0]["Instances"][0]
        except RuntimeError as error:
            if "(InvalidInstanceID.NotFound)" not in str(error) or attempt == 5:
                raise
            time.sleep(2 ** attempt)


def run_attempt(outputs, kind, market, archive, digest, commit, dest, stop):
    dest.mkdir()
    token = str(uuid.uuid4())
    expires = datetime.now(timezone.utc) + timedelta(hours=guard.HOURS)
    event = {"token": token, "kind": kind, "lane": "Arm" if kind.split(".")[0].endswith("g") else "X86",
             "market": market, "expires": expires.isoformat()}
    (dest / "fleet-request.json").write_text(json.dumps(event))
    bucket = outputs["Bucket"]
    fleet = instance = None
    try:
        try:
            admitted = launch.admit(outputs, dest, event)
        except RuntimeError as exc:
            if market == "spot" and any(code in str(exc) for code in (
                "(InsufficientInstanceCapacity)", "(MaxSpotInstanceCountExceeded)", "(SpotMaxPriceTooLow)")):
                raise SpotUnavailable(str(exc)) from exc
            raise
        if market == "spot":
            instance = admitted["InstanceId"]
        else:
            fleet = admitted["FleetId"]
            (dest / "fleet-id").write_text(fleet)
            instance = launch.wait_instance(fleet, kind, stop)
        (dest / "instance-id").write_text(instance)
        if stop.exists():
            raise RuntimeError("table stopped")
        host = instance_info(instance)
        (dest / "instance.json").write_text(json.dumps(host))
        if (host["InstanceType"] != kind or host["Architecture"] != ("arm64" if event["lane"] == "Arm" else "x86_64")
                or host.get("InstanceLifecycle", "on-demand") != market or guard.TAG not in host.get("Tags", [])):
            raise RuntimeError("unexpected check host")
        launch.aws("s3api", "put-object", "--bucket", bucket, "--key", f"inputs/{digest}.tar.gz", "--body", archive)
        receipt = dest / "request"
        receipt.write_text(f"{commit} {digest}\n")
        launch.aws("s3api", "put-object", "--bucket", bucket, "--key", f"inputs/{instance}/request", "--body", receipt)
        try:
            launch.get_result(bucket, instance, dest, time.monotonic() + (expires - datetime.now(timezone.utc)).total_seconds(), stop)
        except RuntimeError as exc:
            if market == "spot" and not stop.exists() and instance_info(instance).get("StateReason", {}).get("Code") in (
                    "Server.SpotInstanceTermination", "Server.SpotInstanceShutdown"):
                raise SpotUnavailable("Spot instance interrupted") from exc
            raise
    finally:
        if fleet:
            launch.delete_fleet(fleet)
        elif instance:
            launch.aws("ec2", "terminate-instances", "--instance-ids", instance)
        if instance:
            launch.aws("ec2", "wait", "instance-terminated", "--instance-ids", instance)
        if fleet or instance:
            launch.settle(outputs, dest, event, fleet or instance)
        else:
            try:
                launch.recover_launch(token, market)
            except (RuntimeError, OSError) as error:
                print(f"Could not observe the launch during cleanup: {error}", file=sys.stderr)


def publish(archive, target, names):
    # Only table rows, plain log files and the completion marker can leave the archive.
    with tarfile.open(archive) as tar:
        rows = tar.extractfile("results.tsv").read().decode()
        fields = [line.split("\t") for line in rows.splitlines()]
        if not fields or any(len(r) != 10 or r[0] not in names for r in fields) or {r[0] for r in fields} != set(names):
            raise ValueError("incomplete or unexpected table results")
        done = tar.extractfile("box.done").read().decode().strip()
        datetime.fromisoformat(done.replace("Z", "+00:00"))
        logs = target / "logs"
        logs.mkdir(exist_ok=True)
        for r in fields:
            if r[2] not in ("1", "2"):
                raise ValueError("invalid attempt")
            filename = r[0] + (".rerun" if r[2] == "2" else "") + ".log"
            if r[3] in ("skip", "stopped"):
                continue
            member = tar.getmember("logs/" + filename)
            if not member.isfile():
                raise ValueError("invalid evidence log")
            with (logs / filename).open("wb") as out:
                shutil.copyfileobj(tar.extractfile(member), out)
        write_atomic(target / "results.tsv", rows)
        write_atomic(target / "box.done", done + "\n")


def write_atomic(path, data):
    temp = path.with_suffix(".partial")
    temp.write_text(data)
    temp.replace(path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checks", nargs="+")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--qualify-type", choices=sorted(guard.RATES),
                        help="compare a named instance size on isolated On-Demand capacity")
    for flag in ("repo", "data", "out"):
        parser.add_argument("--" + flag, type=Path)
    parser.add_argument("--commit")
    parser.add_argument("--base")
    parser.add_argument("--event", choices=("push", "pull_request"))
    args = parser.parse_args(argv)
    rows = selection(args.checks)
    kind, market = rows[0]["instance_type"], rows[0]["market"]
    if args.qualify_type:
        arm = lambda t: t.split(".")[0].endswith("g")
        if arm(args.qualify_type) != arm(kind) or (market == "on-demand" and args.qualify_type != kind):
            raise ValueError("qualification must preserve architecture and the fixed timing class")
        kind, market = args.qualify_type, "on-demand"
    print(f"{', '.join(args.checks)}: {kind}, {market}, {guard.HOURS}h, "
          f"${guard.charge(kind, False)/100:.2f} per attempt; {rows[0]['qualification']}", flush=True)
    if args.dry_run:
        return
    if not all((args.repo, args.data, args.out, args.event)) or not all(
            re.fullmatch("[0-9a-f]{40}", sha or "") for sha in (args.commit, args.base)):
        parser.error("expected repo, catalogue directory, output, event, commit and base")
    target = args.out
    target.mkdir(parents=True, exist_ok=True)
    # Exclusive creation prevents two workers publishing the same lane.
    (target / "started").touch(exist_ok=False)
    try:
        with tempfile.TemporaryDirectory() as tmp:
            archive, digest = package(args, rows, Path(tmp))
            stack, = launch.aws("cloudformation", "describe-stacks", "--stack-name", launch.STACK)["Stacks"]
            outputs = {r["OutputKey"]: r["OutputValue"] for r in stack["Outputs"]}
            for attempt in ([market, "on-demand"] if market == "spot" else [market]):
                if (target / "STOP").exists():
                    raise RuntimeError("table stopped")
                dest = target / attempt
                try:
                    run_attempt(outputs, kind, attempt, archive, digest, args.commit, dest, target / "STOP")
                except SpotUnavailable as error:
                    (dest / "interruption").write_text(str(error))
                    continue
                publish(dest / "logs.tar.gz", target, args.checks)
                return
    except Exception as exc:
        # Infrastructure failure must appear as a row for every assigned check.
        now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        write_atomic(target / "results.tsv", "".join(f"{n}\t1\t1\tsetup1\t0\t0\t0\t0\t{now}\t{now}\n" for n in args.checks))
        (target / "error").write_text(str(exc))
        write_atomic(target / "box.done", now + "\n")
        raise


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        sys.exit(f"check lane: {error}")
