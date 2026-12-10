"""Run the candidate writer check beside the serving stack, before replacement."""
import json
import os
import re
import select
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path


LIMIT = 4096
CLEANUP_SECONDS = 5
LABEL = "org.pol.is.check-vote-writer"
interrupted = False


class CleanupError(Exception):
    """The daemon could not confirm that the check was cleaned up."""


def interrupt(_signum, _frame):
    global interrupted
    interrupted = True


def run(argv, deadline, *, stdin=None, cleanup=False):
    """Bound the entire client process group and retain at most LIMIT bytes."""
    if interrupted and not cleanup:
        raise InterruptedError
    if time.monotonic() >= deadline:
        raise TimeoutError
    child = subprocess.Popen(argv, stdin=stdin if stdin is not None else subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, start_new_session=True)
    output = bytearray()
    complete = False
    try:
        while True:
            if interrupted and not cleanup:
                raise InterruptedError
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError
            if select.select([child.stdout], [], [], min(remaining, 0.1))[0]:
                chunk = os.read(child.stdout.fileno(), LIMIT + 1 - len(output))
                output.extend(chunk)
                if len(output) > LIMIT:
                    raise OverflowError
                if not chunk:
                    if child.poll() is not None:
                        complete = True
                        return child.returncode, bytes(output)
                    time.sleep(min(remaining, 0.05))
    finally:
        if not complete:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait(timeout=1)
        child.stdout.close()


def docker_cleanup(*args):
    try:
        return run(["docker", *args], time.monotonic() + CLEANUP_SECONDS, cleanup=True)
    except (OSError, TimeoutError, OverflowError, subprocess.TimeoutExpired):
        return 1, b""


def remove_probe(name, label):
    lookup = ("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$", "--filter", "label=" + label)
    status, ids = docker_cleanup(*lookup)
    if status:
        status, ids = docker_cleanup(*lookup)
    if status or not ids:
        return status == 0
    if not re.fullmatch(rb"[0-9a-f]{64}\n?", ids):
        return False
    docker_cleanup("rm", "-f", ids.strip().decode())
    return docker_cleanup(*lookup) == (0, b"")


def probe(seconds, image, project_net, compose):
    deadline = time.monotonic() + seconds
    name = "polis-vote-writer-check-" + str(uuid.uuid4().int)
    owner_key = "org.pol.is.writer-check-owner"
    label = owner_key + "=" + name
    owned_network = False
    launched = False
    try:
        fmt = '{{eq (index .Config.Labels "' + LABEL + '") "1"}}'
        if run(["docker", "image", "inspect", "--format", fmt, image], deadline) != (0, b"true\n"):
            return "RUST_API_ROUTES and POLIS_API_POST_VOTES require a check-capable image; refusing service replacement"

        # Declare an external network so Compose cannot create or replace the
        # serving network. On first deploy use a disposable bridge of our own.
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", project_net):
            raise ValueError
        status, ids = run(["docker", "network", "ls", "-q", "--filter",
                           "name=^" + re.escape(project_net) + "$"], deadline)
        if status:
            raise RuntimeError
        network = project_net
        if not ids.strip():
            network = name
            owned_network = True
            if run(["docker", "network", "create", "--label", label, network], deadline)[0]:
                raise RuntimeError

        # This file contains only public image and resource identifiers. The
        # private report override reaches Compose on its original stdin.
        with tempfile.TemporaryDirectory() as scratch:
            override = Path(scratch) / "network.json"
            override.write_text(json.dumps({
                "services": {"polis-api": {"image": image, "labels": {owner_key: name}}},
                "networks": {"polis-net": {"name": network, "external": True}},
            }))
            command = compose[:1] + ["-f", "docker-compose.yml", "-f", "docker-compose.images.yml",
                                     "-f", str(override)] + compose[1:]
            launched = True
            status, output = run([*command, "run", "--rm", "--no-deps", "-T", "--name", name,
                                  "polis-api", "--check-vote-writer"], deadline, stdin=sys.stdin.buffer)
        if status == 3:
            return "The vote writer check refused; refusing service replacement"
        if status:
            raise RuntimeError
        replies = [line for line in output.split(b"\n") if line.startswith(b"vote writer check:")]
        if replies != [b"vote writer check: ok"]:
            raise OverflowError
        return None
    except InterruptedError:
        return "The vote writer check was interrupted; refusing service replacement"
    except TimeoutError:
        return f"The vote writer check did not end within {seconds} seconds; refusing service replacement"
    except OverflowError:
        return "The vote writer check did not answer ok; refusing service replacement"
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired):
        return "The vote writer check could not run; refusing service replacement"
    finally:
        # Match both the unique label and name. Remove by immutable ID.
        clean = not launched or remove_probe(name, label)
        if owned_network:
            rc, ids = docker_cleanup("network", "ls", "-q", "--filter", "label=" + label)
            clean = clean and rc == 0
            if rc == 0 and ids.strip():
                # An ID identifies this bridge even if the name is reused.
                # Docker refuses removal while any endpoint is attached.
                if not re.fullmatch(rb"[0-9a-f]+\n?", ids) or docker_cleanup("network", "rm", ids.strip().decode())[0]:
                    clean = False
        if not clean:
            raise CleanupError


if __name__ == "__main__":
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupt)
    try:
        error = probe(int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4:])
    except CleanupError:
        error = "Could not verify vote writer check cleanup; refusing service replacement"
    if interrupted and not error:
        error = "The vote writer check was interrupted; refusing service replacement"
    if error:
        print(error, file=sys.stderr)
        sys.exit(1)
    print("vote writer check: ok")
