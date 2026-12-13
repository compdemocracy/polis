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


def run(argv, deadline, reap_deadline, *, stdin=None, cleanup=False):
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
                chunk = os.read(child.stdout.fileno(), LIMIT + 1)
                output.extend(chunk[:LIMIT + 1 - len(output)])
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
            try:
                child.wait(timeout=max(0, min(1, reap_deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                raise CleanupError
        child.stdout.close()


def remove_owned(name, label, *, network, pending, expected_id, deadline, reap_deadline):
    def docker(*args):
        return run(["docker", *args], min(deadline, time.monotonic() + CLEANUP_SECONDS),
                   reap_deadline, cleanup=True)

    if network:
        lookup = ["network", "ls", "-q", "--no-trunc", "--filter", f"name=^{name}$"]
        remove = ["network", "rm"]
    else:
        lookup = ["ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$"]
        remove = ["rm", "-f"]
    lookup.extend(["--filter", "label=" + label])
    try:
        while True:
            status, ids = docker(*lookup)
            if status:
                return False
            if ids:
                break
            if not pending:
                return True
            # A client that lost its result may have submitted its create. An empty snapshot
            # cannot resolve that request. Allow time to observe its owned ID.
            time.sleep(max(0, min(0.1, deadline - time.monotonic())))
        if not re.fullmatch(rb"[0-9a-f]{64}\n?", ids):
            return False
        resource_id = ids.strip()
        if expected_id is not None and resource_id != expected_id:
            return False
        try:
            docker(*remove, resource_id.decode("ascii"))
        except TimeoutError:
            pass  # The daemon may have finished the removal. Verify below.
        return docker(*lookup) == (0, b"")
    except (OSError, TimeoutError):
        return False


def probe(seconds, image, project_net, compose):
    end = time.monotonic() + seconds
    deadline = end - min(10, seconds / 2)
    cleanup_deadline = end - min(1, seconds / 8)
    name = "polis-vote-writer-check-" + str(uuid.uuid4().int)
    owner_key = "org.pol.is.writer-check-owner"
    label = owner_key + "=" + name
    owned_network = False
    network_id = None
    launched = False
    container_creation_confirmed = False
    try:
        fmt = '{{eq (index .Config.Labels "' + LABEL + '") "1"}}'
        if run(["docker", "image", "inspect", "--format", fmt, image], deadline, cleanup_deadline) != (0, b"true\n"):
            return "RUST_API_ROUTES and POLIS_API_POST_VOTES require a check-capable image; refusing service replacement"

        # Declare an external network so Compose cannot create or replace the
        # serving network. On first deploy use a disposable bridge of our own.
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", project_net):
            raise ValueError
        status, ids = run(["docker", "network", "ls", "-q", "--filter",
                           "name=^" + re.escape(project_net) + "$"], deadline, cleanup_deadline)
        if status:
            raise RuntimeError
        network = project_net
        if not ids.strip():
            network = name
            owned_network = True
            status, created = run(["docker", "network", "create", "--label", label, network],
                                  deadline, cleanup_deadline)
            if status or not re.fullmatch(rb"[0-9a-f]{64}\n?", created):
                raise RuntimeError
            network_id = created.strip()

        # This file contains only public image and resource identifiers. The
        # private report override reaches Compose on its original stdin.
        with tempfile.TemporaryDirectory() as scratch:
            override = Path(scratch) / "network.json"
            override.write_text(json.dumps({
                "services": {"polis-api-writers": {"image": image, "labels": {owner_key: name}}},
                "networks": {"polis-net": {"name": network, "external": True}},
            }))
            command = compose[:1] + ["-f", "docker-compose.yml", "-f", "docker-compose.images.yml",
                                     "-f", str(override)] + compose[1:]
            launched = True
            status, output = run([*command, "run", "--rm", "--no-deps", "-T", "--name", name,
                                  "polis-api-writers", "--check-vote-writer"], deadline, cleanup_deadline, stdin=sys.stdin.buffer)
            # A failed Compose client can lose the daemon's create response.
            # A complete reply from the check proves its container ran, even
            # if the client subsequently failed. It does not authorize replacement.
            container_creation_confirmed = status == 0 or re.search(
                rb"^vote writer check: (?:off|ok|refused: [^\n]*)\n", output, re.MULTILINE) is not None
        if len(output) > LIMIT:
            raise OverflowError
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
        budgets = {"deadline": cleanup_deadline, "reap_deadline": end}
        clean = not launched or remove_owned(name, label, network=False, pending=not container_creation_confirmed,
                                             expected_id=None, **budgets)
        if owned_network:
            network_clean = remove_owned(name, label, network=True, pending=network_id is None,
                                         expected_id=network_id, **budgets)
            clean = clean and network_clean
        if not clean:
            raise CleanupError


if __name__ == "__main__":
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupt)
    try:
        seconds = int(sys.argv[1]) if len(sys.argv) >= 5 else 0
        if seconds <= 0:
            raise ValueError
        error = probe(seconds, sys.argv[2], sys.argv[3], sys.argv[4:])
    except (ValueError, OverflowError):
        error = "Invalid vote writer check arguments"
    except CleanupError:
        error = "Could not verify vote writer check cleanup; refusing service replacement"
    if interrupted and not error:
        error = "The vote writer check was interrupted; refusing service replacement"
    if error:
        print(error, file=sys.stderr)
        sys.exit(1)
    print("vote writer check: ok")
