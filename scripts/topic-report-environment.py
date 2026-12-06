"""Separate deployment settings and build the selected service’s report override."""
from io import StringIO
import json
import os
import re
import sys
import tempfile
from pathlib import Path
from urllib.parse import unquote, unquote_plus, urlsplit


API = "polis-api"
WORKER = "delphi-derived-worker"
API_READER = "POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL"
BLOCS_READER = "POLIS_API_DELPHI_BLOCS_DATABASE_URL"
WORKER_READER = "POLIS_TOPIC_REPORT_READ_DATABASE_URL"
TEXT_KEY = "POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY"

SCOPE = "POLIS_JOBS_DERIVED_REPORT_ONLY"
FILE_KEYS = {API: "POLIS_TOPIC_REPORT_API_ENV_FILE", WORKER: "POLIS_TOPIC_REPORT_WORKER_ENV_FILE"}
OWNERS = {API_READER: API, BLOCS_READER: API, WORKER_READER: WORKER, TEXT_KEY: WORKER, SCOPE: WORKER}
# The fetched document also feeds docker run --env-file (one assignment per line).
SETTING_NAME = re.compile(r"^\s*(?:export\s+)?([\w.-]+)(.*)$")


class AmbiguousQuotedSetting(ValueError):
    """The setting name is safe to report. Its value may contain credentials."""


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


def write_private(path, contents):
    # mkstemp creates a new 0600 inode even when replacing an older file.
    fd, temporary = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(contents)
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def separate(document):
    shared, settings = [], {}
    special = set(OWNERS) | set(FILE_KEYS.values()) | {"SERVER_ENV_FILE"}
    # Consume a complete quoted value, including continuation lines. A
    # multiline credential is invalid, but none of it belongs in shared env.
    lines = StringIO(document).readlines()
    index = 0
    while index < len(lines):
        line = lines[index]
        name_line = line.lstrip("\ufeff") if index == 0 else line
        index += 1
        match = SETTING_NAME.fullmatch(name_line.rstrip("\r\n"))
        if not match or match[1] not in special:
            shared.append(line)
            continue
        key, assignment = match.groups()
        assignment = assignment.lstrip()
        value = assignment[1:].lstrip()
        if value and value[0] in ("'", '"'):
            quote = value[0]
            end = re.compile(r"((?:\\.|[^\\" + quote + r"])*)" + quote + r"\s*(?:#.*)?$")
            closing = end.fullmatch(value[1:])
            if closing:
                value = closing[1]
            else:
                while index < len(lines):
                    continuation = lines[index].rstrip("\r\n")
                    following = SETTING_NAME.fullmatch(continuation)
                    # This could be another setting or part of the credential.
                    if following and following[2].lstrip().startswith(("=", ":")):
                        break
                    index += 1
                    closing = end.fullmatch(continuation)
                    if closing:
                        break
                if not closing:
                    raise AmbiguousQuotedSetting(key)
                value = None
        elif key not in (API_READER, BLOCS_READER, WORKER_READER, TEXT_KEY):
            # Scope and paths follow the ordinary unquoted setting syntax.
            value = re.split(r"\s+#", value, maxsplit=1)[0].strip()
        if (key in settings and key in OWNERS) or not assignment.startswith("=") or "\x00" in (value or ""):
            value = None
        settings[key] = value
    return "".join(shared), settings


def split_settings(directory, document):
    directory.mkdir(mode=0o700, exist_ok=True)
    directory.chmod(0o700)
    shared, settings = separate(document)
    # Refuse each feature independently. In particular, a reused blocs
    # login withdraws blocs even when both readers run in the same API.
    invalid = set()
    for service, key in FILE_KEYS.items():
        if key in settings and settings[key] != "":
            print(f"{key} is no longer used on deploy; report credentials for {service} are disabled. "
                  "Put that service's settings in the fetched document",
                  file=sys.stderr)
            invalid.add(API_READER if service == API else WORKER_READER)
    identities = {}
    for key in (API_READER, WORKER_READER, BLOCS_READER):
        try:
            identities[key] = logins(settings.get(key) or "", report=True)
        except ValueError:
            invalid.add(key)
    published = identities.get(API_READER, set())
    capture = identities.get(WORKER_READER, set())
    if published & capture:
        invalid.update((API_READER, WORKER_READER))
    if identities.get(BLOCS_READER, set()) & (published | capture):
        invalid.add(BLOCS_READER)
    if TEXT_KEY in settings and settings[TEXT_KEY] is None:
        invalid.add(WORKER_READER)
    if WORKER_READER in invalid:
        invalid.add(TEXT_KEY)

    for service in (API, WORKER):
        contents = "".join(f"{key}={settings[key]}\n" for key, owner in OWNERS.items()
                           if owner == service and key != SCOPE and key in settings and key not in invalid)
        write_private(directory / (service + ".env"), contents)

    scope = settings.get(SCOPE, "0")
    write_private(directory / "worker-scope", scope if scope in ("0", "1") else "invalid")

    # Keep a supplied web env file's other settings. A replacement host
    # without the file uses the current sanitized deployment document.
    web = Path((settings.get("SERVER_ENV_FILE") or ".env").strip()).resolve()
    separate_web = web != Path(".env").resolve()
    if separate_web and web.is_file():
        web_text, _ = separate(web.read_text(encoding="utf-8"))
        write_private(directory / "web.env", web_text)
        if shared and not shared.endswith("\n"):
            shared += "\n"
        shared += f"SERVER_ENV_FILE={directory / 'web.env'}\n"
    else:
        if separate_web:
            print("SERVER_ENV_FILE is missing; using the fetched settings for web services", file=sys.stderr)
        (directory / "web.env").unlink(missing_ok=True)
    write_private(Path(".env"), shared)


def disable_route(directory, routes, feature):
    selector, switch = {
        "report": ("delphiTopicReport", "POLIS_API_DELPHI_TOPIC_REPORT_READS"),
        "blocs": ("delphiBlocs", "POLIS_API_DELPHI_BLOCS_READS"),
    }[feature]
    # ValidateService and subsequent Compose commands must see the same
    # effective routes as nginx and the API. The source is fetched again on retry.
    remaining = ",".join(r for r in re.split(r"[,\s]+", routes) if r and r != selector)
    for path in (Path(".env"), directory / "web.env"):
        if path.is_file():
            with path.open("a", encoding="utf-8") as f:
                # Route selectors are names. Quote a literal for Compose.
                quoted = remaining.replace("'", "\\'")
                f.write(f"\nRUST_API_ROUTES='{quoted}'\n{switch}=0\n")
    return remaining


def override(model, service, directory, reader):
    services = model["services"]
    allowed = {API_READER, BLOCS_READER} if service == API else {WORKER_READER, TEXT_KEY}

    path = directory / (service + ".env")
    values = {}
    for line in path.read_text(encoding="utf-8").split("\n"):
        if not line.strip() or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        if not sep or key not in allowed or key in values or "\x00" in value:
            raise ValueError("invalid report file")
        values[key] = value

    if service == API:
        values = {reader: values[reader]}
    identity = logins(values[reader], report=True)
    for name in ("server", API, "polis-api-shadow", "polis-api-shadow-reads", WORKER):
        for key, value in services[name]["environment"].items():
            if key in ("DATABASE_URL", "READ_ONLY_DATABASE_URL", "QUEUE_DATABASE_URL",
                       "POLIS_API_DATABASE_PROBE_URL") or (
                    key.startswith("POLIS_API_") and key.endswith("DATABASE_URL") and key != reader):
                if value and identity.intersection(logins(value.replace("$$", "$"))):
                    raise ValueError(reader)
    return {"services": {service: {"environment": {
        key: value.replace("$", "$$") for key, value in values.items()
    }}}}


if __name__ == "__main__":
    action = sys.argv[1]
    try:
        if action == "split":
            split_settings(Path(sys.argv[2]), sys.stdin.read())
        elif action == "worker-image":
            # This begins docker-compose.images.yml. A single scalar pins the
            # requested scope and the worker environment for every Compose run.
            scope = Path(sys.argv[2], "worker-scope").read_text()
            if scope not in ("0", "1", "invalid"):
                raise ValueError("invalid scope file")
            print(f'x-derived-report-only: &report_scope "{scope}"')
            print(f"services:\n  {WORKER}:\n    image: {json.dumps(sys.argv[3])}")
            print(f"    environment:\n      {SCOPE}: *report_scope")
        elif action == "disable":
            print(disable_route(Path(sys.argv[2]), sys.stdin.read(), sys.argv[3]))
        elif action in (API, WORKER, "blocs"):
            reader = {API: API_READER, WORKER: WORKER_READER, "blocs": BLOCS_READER}[action]
            json.dump(override(json.load(sys.stdin), OWNERS[reader], Path(sys.argv[2]), reader), sys.stdout)
        else:
            sys.exit("unknown report settings action")
    except AmbiguousQuotedSetting as key:
        sys.exit(f"Refusing deployment settings: ambiguous quoted value for {key}")
    except (KeyError, OSError, ValueError):
        # Paths, parse errors and values can contain credentials.
        if action in (API, WORKER):
            sys.exit(f"{action} needs its private report settings and a dedicated database login")
        sys.exit("Could not prepare deployment settings")
