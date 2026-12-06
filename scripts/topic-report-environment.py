"""Build a private Compose override for the selected report service only."""
import json
from pathlib import Path
import sys
from urllib.parse import unquote, unquote_plus, urlsplit


API = "polis-api"
WORKER = "delphi-derived-worker"
API_READER = "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL"
WORKER_READER = "POLIS_TOPIC_REPORT_READ_DATABASE_URL"
TEXT_KEY = "POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY"


def logins(url, *, report=False):
    # Web clients can take the user from the authority or the query. Reserve
    # both names. Report URLs always name one login and cannot set a role.
    parsed = urlsplit(url)
    if (not url.startswith(("postgres://", "postgresql://")) or "#" in url
            or any(c.isspace() for c in url) or not parsed.hostname):
        raise ValueError("invalid database URL")
    users = set()
    if parsed.username:
        if parsed.netloc.count("@") != 1:
            raise ValueError("ambiguous database login")
        users.add(unquote(parsed.username, errors="strict"))
    for pair in parsed.query.split("&"):
        key, _, value = pair.partition("=")
        key = unquote(key)
        if report and key in ("user", "options"):
            raise ValueError("ambiguous report login")
        if key == "user":
            # Node's URLSearchParams and the Rust PostgreSQL parser differ
            # on literal plus signs in query values.
            users.update((unquote(value, errors="strict"), unquote_plus(value, errors="strict")))
    if not users or "" in users:
        raise ValueError("database URL needs an explicit login")
    return users


def override(model, service):
    services = model["services"]
    reader = API_READER if service == API else WORKER_READER
    allowed = {reader} if service == API else {reader, TEXT_KEY}

    # Compose escapes dollars in its serialized model for re-interpolation.
    path = Path(model["x-topic-report-files"][service].replace("$$", "$"))
    if not path.is_absolute() or not path.is_file():
        raise ValueError("missing report file")
    values = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        if not sep or key not in allowed or key in values or "\x00" in value:
            raise ValueError("invalid report file")
        values[key] = value

    identity = logins(values[reader], report=True)
    for name in ("server", API, "polis-api-shadow", "polis-api-shadow-reads", WORKER):
        for key, value in services[name]["environment"].items():
            if key in ("DATABASE_URL", "READ_ONLY_DATABASE_URL", "QUEUE_DATABASE_URL",
                       "POLIS_API_DATABASE_PROBE_URL") or (
                    key.startswith("POLIS_API_") and key.endswith("DATABASE_URL") and key != API_READER):
                if value and identity.intersection(logins(value.replace("$$", "$"))):
                    raise ValueError(reader)
    return {"services": {service: {"environment": {
        key: value.replace("$", "$$") for key, value in values.items()
    }}}}


if __name__ == "__main__":
    service, = sys.argv[1:]
    if service not in (API, WORKER):
        sys.exit("unknown report service")
    try:
        json.dump(override(json.load(sys.stdin), service), sys.stdout)
    except (KeyError, OSError, ValueError):
        # Paths, parse errors and values can contain credentials.
        sys.exit(f"{service} needs its private report file and a dedicated database login")
