#!/bin/bash
set -eo pipefail

# The commit this CodeDeploy revision was built from. The deploy workflow writes
# it into the bundle (scripts/deploy-revision.txt) before zipping. Resolve it
# before any cd: CodeDeploy runs this file from the revision's own archive.
HOOK_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY_REVISION="$(cat "$HOOK_DIR/deploy-revision.txt" 2>/dev/null || true)"

# MINIMAL CHANGE: Ensure parent directory exists before trying to cd into it
sudo mkdir -p /opt/polis

cd /opt/polis
sudo yum install -y git
GIT_REPO_URL="https://github.com/compdemocracy/polis.git"
GIT_BRANCH="stable"

if [ ! -d "polis" ]; then
  echo "Cloning public repository from $GIT_REPO_URL, branch: $GIT_BRANCH (HTTPS - Public Repo)"
  # MINIMAL CHANGE: Add sudo to the clone command
  sudo git clone --depth 1 -b "$GIT_BRANCH" "$GIT_REPO_URL" polis
else
  echo "Polis directory already exists, skipping cloning, pulling instead"
  # No change needed here if 'else' block is entered, as subsequent commands already use sudo
fi

cd polis
sudo git config --global --add safe.directory /opt/polis/polis
sudo git config pull.rebase true
# Check out exactly this deployment's commit, never whatever the branch is at
# hook time: with ONE_AT_A_TIME, a promotion merged mid-rollout would otherwise
# reach the remaining boxes (and its migrations would be applied below) without
# a deployment of its own. The commit must be on the branch, so a bundle built
# from another branch cannot deploy, and a redeploy of an earlier bundle (a
# CodeDeploy rollback) checks out that earlier commit.
if ! printf '%s\n' "$DEPLOY_REVISION" | grep -Eqx '[0-9a-f]{40}'; then
  echo "Error: this deployment bundle names no source commit (scripts/deploy-revision.txt); refusing to deploy whatever $GIT_BRANCH is now"
  exit 1
fi
if [ "$(sudo git rev-parse --is-shallow-repository)" = "true" ]; then
  sudo git fetch --unshallow origin "$GIT_BRANCH"
fi
sudo git fetch origin "+refs/heads/$GIT_BRANCH:refs/remotes/origin/$GIT_BRANCH"
if ! sudo git merge-base --is-ancestor "$DEPLOY_REVISION" "origin/$GIT_BRANCH"; then
  echo "Error: deployment commit $DEPLOY_REVISION is not on origin/$GIT_BRANCH; refusing to deploy it"
  exit 1
fi
sudo git reset --hard "$DEPLOY_REVISION"
echo "Deploying commit $DEPLOY_REVISION (origin/$GIT_BRANCH is $(sudo git rev-parse "origin/$GIT_BRANCH"))"

# --- Fetch pre-configured .env from SSM Parameter Store ---
PRE_CONFIGURED_ENV=$(aws secretsmanager get-secret-value --secret-id polis-web-app-env-vars --query SecretString --output text --region us-east-1)

# Original check
if [ -z "$PRE_CONFIGURED_ENV" ]; then
  echo "Error: Could not retrieve pre-configured .env from SSM Parameter polis-web-app-env-vars"
  exit 1
fi

echo "Retrieved pre-configured .env from SSM Parameter"

# The fetched document is the record. Split it before the first Compose
# render or migration so the shared env file never contains report credentials.
REPORT_SETTINGS=/opt/polis/service-settings
# Private inputs stay separate even with only one fleet configured.
split_routing_connections() {
  # This directory is private to root. Remove even an interrupted write.
  sudo rm -f "$REPORT_SETTINGS/routing-password.new" || return 1
  PAIRED=0
  ROUTING_ENV=()
  if printf '%s\n' "$PRE_CONFIGURED_ENV" | grep -E '^[[:space:]]*(export[[:space:]]+)?(POLIS_JOBS_ROUTING_RULES|POLIS_API_(POST_VOTES|NEXT_COMMENT)_STORED_WEIGHTS_RULE)[[:space:]]*=.*divisive-gic' >/dev/null; then
    PAIRED=1
    private_names='POLIS_API_ROUTING_WEIGHTS_DATABASE_URL|POLIS_API_NEXT_COMMENT_DATABASE_URL|POLIS_MATH_QUEUE_DATABASE_URL'
    # Refuse alternate web files and nonstandard or duplicate private lines.
    if ! printf '%s\n' "$PRE_CONFIGURED_ENV" | awk -v names="$private_names" '
      /^#/ {next}
      /SERVER_ENV_FILE/ && $0 != "SERVER_ENV_FILE=.env" && $0 != "SERVER_ENV_FILE=" {exit 1}
      $0 ~ names {
        if ($0 !~ ("^(" names ")=postgres(ql)?://[^[:space:]]+$")) exit 1
        split($0, fields, "=")
        if (++seen[fields[1]] > 1) exit 1
      }'; then
      return 2
    fi
    PRIVATE_CONNECTIONS=$(printf '%s\n' "$PRE_CONFIGURED_ENV" | sed -En "/^($private_names)=/p") || return 1
    PRE_CONFIGURED_ENV=$(printf '%s\n' "$PRE_CONFIGURED_ENV" | sed -E "/^($private_names)=/d") || return 1
  fi
  printf '%s\n' "$PRE_CONFIGURED_ENV" | sudo python3 scripts/topic-report-environment.py split "$REPORT_SETTINGS" || return 1
}
split_routing_connections || {
  rc=$?
  # Never pass malformed private lines to the shared file. Preserve the
  # independent worker and GET connections when unambiguous.
  if [ "$rc" != 2 ]; then exit "$rc"; fi
  echo "routing settings refused invalid_private_connections" >&2
  PRIVATE_CONNECTIONS=$(printf '%s\n' "$PRE_CONFIGURED_ENV" | awk -v names="$private_names" '
    $0 ~ ("^(" names ")=postgres(ql)?://[^[:space:]]+$") {
      split($0, fields, "=")
      if (fields[1] != "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL") {
        count[fields[1]]++
        value[fields[1]]=$0
      }
    }
    END {for (name in value) if (count[name] == 1) print value[name]}')
  printf '%s\n' "$PRE_CONFIGURED_ENV" | sed -E "/($private_names)/d" |
    sudo python3 scripts/topic-report-environment.py split "$REPORT_SETTINGS"
}
unset PRE_CONFIGURED_ENV

# --- Database Configuration and Environment Variables from Secrets Manager ---
# Original logic and commands preserved
# 1. Get Secret ARN from SSM Parameter
SECRET_ARN=$(aws ssm get-parameter --name /polis/db-secret-arn --query 'Parameter.Value' --output text --region us-east-1)

if [ -z "$SECRET_ARN" ]; then
  echo "Error: Could not retrieve DB Secret ARN from SSM Parameter /polis/db-secret-arn"
  exit 1
fi

echo "Retrieved the DB Secret ARN from SSM Parameter /polis/db-secret-arn"

# 2. Retrieve Secret Value from Secrets Manager
SECRET_JSON=$(aws secretsmanager get-secret-value --secret-id "$SECRET_ARN" --query 'SecretString' --output text --region us-east-1)

if [ -z "$SECRET_JSON" ]; then
  echo "Error: Could not retrieve DB Secret from Secrets Manager using the ARN in SSM Parameter /polis/db-secret-arn"
  exit 1
fi

# 3. Parse secrets JSON using jq to get dbname, username, password
DB_USERNAME=$(echo "$SECRET_JSON" | jq -r '.username')
DB_PASSWORD=$(echo "$SECRET_JSON" | jq -r '.password')
DB_NAME=$(echo "$SECRET_JSON" | jq -r '.dbname')

# 4. Get DB Host and Port from SSM Parameters
DB_HOST=$(aws ssm get-parameter --name "/polis/db-host" --query 'Parameter.Value' --output text --region us-east-1)
DB_PORT=$(aws ssm get-parameter --name "/polis/db-port" --query 'Parameter.Value' --output text --region us-east-1)


# --- Construct DATABASE_URL using values from Secrets Manager AND SSM Parameters ---
DATABASE_URL="postgres://${DB_USERNAME}:${DB_PASSWORD}@${DB_HOST}:${DB_PORT}/${DB_NAME}?sslmode=require"

echo "Constructed DATABASE_URL from SSM Parameters /polis/db-host and /polis/db-port"

# --- Append DATABASE_URL to the end of .env ---
echo "Appending DATABASE_URL to .env"
printf "\nDATABASE_URL=%s\n" "$DATABASE_URL" | sudo tee -a .env > /dev/null

# Original service detection
SERVICE_FROM_FILE=$(cat /etc/app-info/service_type.txt)
echo "DEBUG: Service type read from /etc/app-info/service_type.txt: [$SERVICE_FROM_FILE]"

case "$SERVICE_FROM_FILE" in
  server|delphi|math|delphi-large|delphi-worker) ;;
  *) echo "Error: Unknown service type: [$SERVICE_FROM_FILE]"; exit 1 ;;
esac

# The two fleets opt in separately. Never reuse a previous password.
WEB_PAIRED=0
SCORES_PAIRED=0
READER_MOUNT=0
if [ "$PAIRED" = 1 ] && [[ "$SERVICE_FROM_FILE" = server || "$SERVICE_FROM_FILE" = delphi ]]; then
  ROUTING_ENV=(--env-file .env --env-file "$REPORT_SETTINGS/routing.env")
  if [ "$SERVICE_FROM_FILE" = server ]; then
    private_pattern='^POLIS_API_NEXT_COMMENT_DATABASE_URL='
    if grep -Eq '^[[:space:]]*(export[[:space:]]+)?POLIS_API_(POST_VOTES|NEXT_COMMENT)_STORED_WEIGHTS(_RULE|_CONVERSATIONS)?[[:space:]]*=[[:space:]]*[^0[:space:]]' .env; then
      WEB_PAIRED=1
      # Rename a fresh inode so the running service keeps its old mount.
      trap 'sudo rm -f "$REPORT_SETTINGS/routing-password.new"' EXIT
      if printf '%s' "$SECRET_JSON" | jq -er '.routing_weights_password | select(type=="string" and length>0)' |
          sudo tee "$REPORT_SETTINGS/routing-password.new" >/dev/null &&
          sudo chmod 0400 "$REPORT_SETTINGS/routing-password.new" &&
          sudo chown 65534 "$REPORT_SETTINGS/routing-password.new" &&
          sudo mv -f "$REPORT_SETTINGS/routing-password.new" "$REPORT_SETTINGS/routing-password"; then
        READER_MOUNT=1
        private_pattern='^POLIS_API_(ROUTING_WEIGHTS|NEXT_COMMENT)_DATABASE_URL='
      else
        sudo rm -f "$REPORT_SETTINGS/routing-password.new"
      fi
      trap - EXIT
    fi
  else
    private_pattern='^POLIS_MATH_QUEUE_DATABASE_URL='
    if grep -Eq '^POLIS_JOBS_ROUTING_RULES=.*divisive-gic' .env; then SCORES_PAIRED=1; fi
  fi
  printf '%s\n' "$PRIVATE_CONNECTIONS" | sed -En "/$private_pattern/p" |
    sudo tee "$REPORT_SETTINGS/routing.env" >/dev/null
  sudo chmod 0600 "$REPORT_SETTINGS/routing.env"
else
  sudo rm -f "$REPORT_SETTINGS/routing.env"
fi
if [ "$READER_MOUNT" = 0 ]; then
  sudo rm -f "$REPORT_SETTINGS/routing-password"
fi
unset PRIVATE_CONNECTIONS

# Check the final Compose model before the web services are replaced.
routing_reader_is_private() {
  if ! printf '%s' "$FINAL_WEB_MODEL" | jq -e '
    .services as $s | $s["polis-api"].environment as $read |
    ($read.POLIS_API_ROUTING_WEIGHTS_DATABASE_URL // "") as $url |
    ($url != "") and all($s | to_entries[];
      .value.environment as $env |
      [.value.volumes[]? | select(.target == "/run/secrets/routing-weights")] as $mount |
      if .key == "polis-api" or .key == "polis-api-writers" then
        ($mount | length) == 1 and $mount[0].read_only == true and
        $env.POLIS_API_ROUTING_WEIGHTS_DATABASE_URL == $url and
        $env.MATH_ENV == $read.MATH_ENV and
        all(["POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE","POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE",
             "POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS","POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_CONVERSATIONS"][];
            ($env[.] // "") == ($read[.] // ""))
      else
        ($mount | length) == 0 and (($env // {}) | all(.[]; . != $url)) and
        ($env.POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE // "") == ""
      end)' >/dev/null 2>&1; then
    return 1
  fi
}

POLIS_API_IMAGE_AVAILABLE=1
JWKS_SWITCHES_ON=""
TOPIC_REPORT_SELECTED=0
BLOCS_SELECTED=0
SHADOW_SELECTED=0
COMMENTS_SHADOW_SELECTED=0
READS_SHADOW_SELECTED=0
VOTES_READ_SHADOW_SELECTED=0
COMMENTS_READ_SHADOW_SELECTED=0
NEXT_COMMENT_SHADOW_SELECTED=0
# Keep the selected service's credentials out of the project environment and
# image override. Preflight and start use the same private snapshot. Other
# services and future deployments use the ordinary Compose files.
REPORT_OVERRIDE=""
BLOCS_OVERRIDE=""
report_environment() {
  "${COMPOSE[@]}" --profile rust-api --profile delphi-derived-worker config --format json |
    sudo python3 scripts/topic-report-environment.py "$1" "$REPORT_SETTINGS"
}

disable_reader() {
  echo "Reader settings or connector refused; disabling the $1 route for this deploy" >&2
  RUST_API_ROUTES_SELECTED=$(printf '%s' "$RUST_API_ROUTES_SELECTED" |
    sudo python3 scripts/topic-report-environment.py disable "$REPORT_SETTINGS" "$1")
  RUST_API_ROUTES_NAMED=$RUST_API_ROUTES_SELECTED
  case "$1" in
    report) TOPIC_REPORT_SELECTED=0; REPORT_OVERRIDE="" ;;
    blocs) BLOCS_SELECTED=0; BLOCS_OVERRIDE="" ;;
  esac
}

# The live vote writer's settings, read from a composed model the way the main
# polis-api reads them at startup (queue-rs/polis-api/src/post_votes.rs,
# configure): POLIS_API_POST_VOTES is unset, empty, 0 or 1 (the main role
# refuses observe and anything else). When the writer is off (unset, empty or
# 0) and postVotes is not selected in RUST_API_ROUTES, its further switches
# are ignored here so a leftover setting cannot refuse a writer-off deploy.
# Whenever postVotes is selected or POLIS_API_POST_VOTES is 1, its three
# further switches are each unset, empty, 0 or 1; the identity switch needs
# the writer, first contact needs identity, waiting needs the writer; the
# writer needs the main role; its conversation list is unset or empty (no
# conversation), or codes of 1 to 100 ASCII letters and digits separated by
# commas, each named once, compared exactly; and the route postVotes
# (RUST_API_ROUTES, split on commas and blanks as nginx splits it) is selected
# exactly when the writer is on. jq prints one fixed word: on, off, "refused"
# and a setting's name, or which of the route and the switch is missing; never
# a value.
# shellcheck disable=SC2016
VOTE_WRITER_PLAN='def switch: if . == null or . == "" or . == "0" then "off" elif . == "1" then "on" else "malformed" end;
  def code: length >= 1 and length <= 100
    and (explode | all(.[]; (. >= 48 and . <= 57) or (. >= 65 and . <= 90) or (. >= 97 and . <= 122)));
  def codes: if . == null or . == "" then []
    else split(",") as $c | if all($c[]; code) and ($c | unique | length) == ($c | length) then $c else null end end;
  (.services["polis-api-writers"].environment // {}) as $e
  | (.services["polis-api"].environment // {}) as $main
  | ([(.services["nginx-proxy"].environment.RUST_API_ROUTES // "") | splits("[,[:space:]]+") | select(. == "postVotes")]
     | length > 0) as $route
  | ($e.POLIS_API_POST_VOTES | switch) as $writer
  | ($main.POLIS_API_POST_VOTES | switch) as $main_writer
  | ($e.POLIS_API_POST_VOTES_IDENTITY_NO_WRITE | switch) as $identity
  | ($e.POLIS_API_POST_VOTES_FIRST_CONTACT | switch) as $first
  | ($e.POLIS_API_POST_VOTES_WAIT | switch) as $wait
  | if $main_writer != "off" then "refused POLIS_API_POST_VOTES"
    elif $writer == "malformed" then "refused POLIS_API_POST_VOTES"
    elif $writer == "off" and ($route | not) then "off"
    elif $identity == "malformed" then "refused POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"
    elif $first == "malformed" then "refused POLIS_API_POST_VOTES_FIRST_CONTACT"
    elif $wait == "malformed" then "refused POLIS_API_POST_VOTES_WAIT"
    elif $identity == "on" and $writer != "on" then "refused POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"
    elif $first == "on" and $identity != "on" then "refused POLIS_API_POST_VOTES_FIRST_CONTACT"
    elif $wait == "on" and $writer != "on" then "refused POLIS_API_POST_VOTES_WAIT"
    elif $writer == "on" and (($e.POLIS_API_ROLE // "") | . != "" and . != "main") then "refused POLIS_API_ROLE"
    elif $writer == "on" and ($e.POLIS_API_POST_VOTES_CONVERSATIONS | codes) == null
      then "refused POLIS_API_POST_VOTES_CONVERSATIONS"
    elif $route and $writer != "on" then "route without switch"
    elif $writer == "on" and ($route | not) then "switch without route"
    else $writer end'
# Whether a plan VOTE_WRITER_PLAN printed refuses the deploy: if so, one fixed
# line naming at most a setting, and 0; for on or off, 1.
vote_writer_refused() {
  case "$1" in
    on|off) return 1 ;;
    "refused POLIS_API_"*) echo "The vote writer's setting ${1#refused } is malformed or lacks what it requires; refusing service replacement" >&2 ;;
    "route without switch") echo "postVotes is selected in RUST_API_ROUTES but POLIS_API_POST_VOTES is not 1; refusing service replacement" >&2 ;;
    "switch without route") echo "POLIS_API_POST_VOTES is 1 but postVotes is not selected in RUST_API_ROUTES; refusing service replacement" >&2 ;;
    *) echo "The vote writer's settings could not be read; refusing service replacement" >&2 ;;
  esac
  return 0
}
# shellcheck disable=SC2016
COMMENT_WRITER_PLAN='def switch: if . == null or . == "" or . == "0" then "off" elif . == "1" then "on" else "malformed" end;
  (.services["polis-api-writers"].environment // {}) as $e
  | (.services["polis-api"].environment // {}) as $main
  | ([(.services["nginx-proxy"].environment.RUST_API_ROUTES // "") | splits("[,[:space:]]+") | select(. == "postComments")]
     | length > 0) as $route
  | ($e.POLIS_API_POST_COMMENTS | switch) as $writer
  | ($main.POLIS_API_POST_COMMENTS | switch) as $main_writer
  | if $main_writer != "off" then "refused POLIS_API_POST_COMMENTS"
    elif $writer == "malformed" then "refused POLIS_API_POST_COMMENTS"
    elif $writer == "off" and ($route | not) then "off"
    elif $writer == "on" and (($e.POLIS_API_ROLE // "") | . != "" and . != "main") then "refused POLIS_API_ROLE"
    elif $route and $writer != "on" then "route without switch"
    elif $writer == "on" and ($route | not) then "switch without route"
    else $writer end'
comment_writer_refused() {
  case "$1" in
    on|off) return 1 ;;
    "refused POLIS_API_"*) echo "The comment writer's setting ${1#refused } is malformed or lacks what it requires; refusing service replacement" >&2 ;;
    "route without switch") echo "postComments is selected in RUST_API_ROUTES but POLIS_API_POST_COMMENTS is not 1; refusing service replacement" >&2 ;;
    "switch without route") echo "POLIS_API_POST_COMMENTS is 1 but postComments is not selected in RUST_API_ROUTES; refusing service replacement" >&2 ;;
    *) echo "The comment writer's settings could not be read; refusing service replacement" >&2 ;;
  esac
  return 0
}

if [ "$SERVICE_FROM_FILE" == "server" ]; then
  # Resolve the new revision's environment before pulling images. The previous
  # image override is not needed here. Never print config: it contains credentials.
  COMPOSE=(sudo /usr/local/bin/docker-compose -f docker-compose.yml)
  WEB_MODEL=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json)
  RUST_API_ROUTES_SELECTED=$(printf '%s\n' "$WEB_MODEL" | jq -r '.services["nginx-proxy"].environment.RUST_API_ROUTES // ""')
  RUST_API_ROUTES_NAMED=$(printf '%s' "$RUST_API_ROUTES_SELECTED" | tr -d ', \t\r\n')
  # votesShadow: nginx copies each vote Node answers to polis-api-shadow.
  # commentsShadow: the same for each comment, to the same service, which
  # runs when either is selected. The list is split on commas and blanks, as
  # nginx's renderer splits it. Each shadow is refused together with the
  # route that writes what it observes.
  VOTES_SHADOW_SELECTED=0
  POST_VOTES_SELECTED=0
  POST_COMMENTS_SELECTED=0
  # The read shadows (votesReadShadow, commentsReadShadow, nextCommentShadow):
  # nginx copies each GET of that read Node answers to polis-api-shadow-reads,
  # a service of its own, which runs when any of them is selected. Each is
  # refused together with the read route that has Rust answer that read.
  VOTES_READ_SELECTED=0
  COMMENT_READS_SELECTED=0
  NEXT_COMMENT_SELECTED=0
  for route in $(printf '%s' "$RUST_API_ROUTES_SELECTED" | tr ',' ' '); do
    case "$route" in
      delphiTopicReport) TOPIC_REPORT_SELECTED=1 ;;
      delphiBlocs) BLOCS_SELECTED=1 ;;
      votesShadow) VOTES_SHADOW_SELECTED=1; SHADOW_SELECTED=1 ;;
      commentsShadow) COMMENTS_SHADOW_SELECTED=1; SHADOW_SELECTED=1 ;;
      votesReadShadow) VOTES_READ_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
      commentsReadShadow) COMMENTS_READ_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
      nextCommentShadow) NEXT_COMMENT_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
      postVotes) POST_VOTES_SELECTED=1 ;;
      postComments) POST_COMMENTS_SELECTED=1 ;;
      votesRead) VOTES_READ_SELECTED=1 ;;
      comments) COMMENT_READS_SELECTED=1 ;;
      nextComment) NEXT_COMMENT_SELECTED=1 ;;
    esac
  done
  if [ "$VOTES_SHADOW_SELECTED" = 1 ] && [ "$POST_VOTES_SELECTED" = 1 ]; then
    echo "votesShadow and postVotes cannot be selected together in RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  if [ "$COMMENTS_SHADOW_SELECTED" = 1 ] && [ "$POST_COMMENTS_SELECTED" = 1 ]; then
    echo "commentsShadow and postComments cannot be selected together in RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  if [ "$VOTES_READ_SHADOW_SELECTED" = 1 ] && [ "$VOTES_READ_SELECTED" = 1 ]; then
    echo "votesReadShadow and votesRead cannot be selected together in RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  if [ "$COMMENTS_READ_SHADOW_SELECTED" = 1 ] && [ "$COMMENT_READS_SELECTED" = 1 ]; then
    echo "commentsReadShadow and comments cannot be selected together in RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  if [ "$NEXT_COMMENT_SHADOW_SELECTED" = 1 ] && [ "$NEXT_COMMENT_SELECTED" = 1 ]; then
    echo "nextCommentShadow and nextComment cannot be selected together in RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  REPORT_READ_SWITCH=$(printf '%s\n' "$WEB_MODEL" | jq -r '.services["polis-api"].environment.POLIS_API_DELPHI_TOPIC_REPORT_READS // ""')
  BLOCS_READ_SWITCH=$(printf '%s\n' "$WEB_MODEL" | jq -r '.services["polis-api"].environment.POLIS_API_DELPHI_BLOCS_READS // ""')
  # The live vote writer, as the env document sets it for the main polis-api
  # (VOTE_WRITER_PLAN). Settings it would refuse at startup, or a route and a
  # switch that disagree, refuse the deploy here, before anything is pulled.
  # Only on builds the writer, and only then does the image override below
  # give polis-api the writer's own settings (VOTE_WRITER_ENVIRONMENT).
  VOTE_WRITER_PLANNED=$(printf '%s\n' "$WEB_MODEL" | jq -r "$VOTE_WRITER_PLAN" 2>/dev/null) || VOTE_WRITER_PLANNED=unreadable
  if vote_writer_refused "$VOTE_WRITER_PLANNED"; then
    exit 1
  fi
  POST_VOTES_SWITCH=false
  if [ "$VOTE_WRITER_PLANNED" = on ]; then
    POST_VOTES_SWITCH=true
  fi
  COMMENT_WRITER_PLANNED=$(printf '%s\n' "$WEB_MODEL" | jq -r "$COMMENT_WRITER_PLAN" 2>/dev/null) || COMMENT_WRITER_PLANNED=unreadable
  if comment_writer_refused "$COMMENT_WRITER_PLANNED"; then
    exit 1
  fi
  POST_COMMENTS_SWITCH=false
  if [ "$COMMENT_WRITER_PLANNED" = on ]; then
    POST_COMMENTS_SWITCH=true
  fi
  WRITERS_SELECTED=0
  if [ "$POST_VOTES_SELECTED" = 1 ] || [ "$POST_COMMENTS_SELECTED" = 1 ]; then
    WRITERS_SELECTED=1
  fi
  unset WEB_MODEL
  if [ "$TOPIC_REPORT_SELECTED" = 1 ]; then
    if [ "$REPORT_READ_SWITCH" != 1 ] || ! REPORT_OVERRIDE=$(report_environment polis-api); then
      disable_reader report
    fi
  elif [ "$REPORT_READ_SWITCH" = 1 ]; then
    disable_reader report
  fi
  if [ "$BLOCS_SELECTED" = 1 ]; then
    if [ "$BLOCS_READ_SWITCH" != 1 ] || ! BLOCS_OVERRIDE=$(report_environment blocs); then
      disable_reader blocs
    fi
  elif [ "$BLOCS_READ_SWITCH" = 1 ]; then
    disable_reader blocs
  fi
  POLIS_API_START=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api"].environment.POLIS_API_START // "0"')
  case "$POLIS_API_START" in
    0|1) ;;
    *) echo "POLIS_API_START must be 0 or 1; refusing service replacement" >&2; exit 1 ;;
  esac
  if [ "$POLIS_API_START" = 1 ] || [ -n "$RUST_API_ROUTES_NAMED" ]; then
    POLIS_API_TRANSPORT=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api"].environment.POLIS_API_DB_TRANSPORT // "tls"')
    if [ "$POLIS_API_TRANSPORT" != tls ]; then
      echo "The web deployment requires verified TLS for polis-api" >&2
      exit 1
    fi
    # The signing keys that verify a signed-in account's OIDC access token, for
    # the main polis-api only, and only when a switch whose routes require them
    # is on (polis-api stops at startup without them). They are the identity
    # tenant's public keys, fetched from the env document's JWKS_URI, the
    # endpoint Node verifies the same tokens against, written beside .env and
    # mounted read-only by the image override below. The env document never
    # names the file: every polis-api process reads that document, and the
    # read shadow service, which has no mount, would stop at startup on a path
    # it cannot read. Every Rust route that is on also recognises signed-in
    # accounts once polis-api holds the keys. With no such switch on, nothing
    # is fetched or mounted and polis-api starts as before. jq prints the
    # names of the switches that are on, never a value.
    JWKS_SWITCHES_ON=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api"].environment as $e | ["POLIS_API_DELPHI_ENTITLEMENT_WRITES", "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES", "POLIS_API_TREEVITE_CODE_WRITES"] | map(select(($e[.] // "") == "1")) | join(" ")')
    if [ -n "$JWKS_SWITCHES_ON" ]; then
      # polis-api also needs the issuer and audience the keys are checked
      # against; jq prints the names of the settings that are empty.
      JWKS_SETTINGS_MISSING=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api"].environment as $e | ["JWKS_URI", "AUTH_ISSUER", "AUTH_AUDIENCE"] | map(select(($e[.] // "") == "")) | join(" ")')
      if [ -n "$JWKS_SETTINGS_MISSING" ]; then
        echo "$JWKS_SWITCHES_ON require the signing keys, and the env document leaves $JWKS_SETTINGS_MISSING empty; refusing service replacement" >&2
        exit 1
      fi
      JWKS_URI_SET=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api"].environment.JWKS_URI // ""')
      # Signing keys polis-api's loader accepts, on purpose a little stricter
      # than the loader (no encryption or symmetric keys): at most 64 KiB, 1 to
      # 32 keys, each with its own nonempty key id and a type it can load.
      jwks_usable() {
        [ "$(printf '%s' "$1" | wc -c)" -le 65536 ] &&
          printf '%s' "$1" | jq -e '(.keys | type) == "array" and (.keys | length) >= 1 and (.keys | length) <= 32 and ([.keys[].kid] | unique | length) == (.keys | length) and all(.keys[]; (.kid | type) == "string" and (.kid | length) > 0 and ((.alg // "RS256") as $a | ["HS256", "HS384", "HS512", "ES256", "ES384", "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "EdDSA"] | any(. == $a)) and ((.kty == "RSA" and (.n | type) == "string" and (.e | type) == "string") or (.kty == "EC" and (.crv as $c | ["P-256", "P-384", "P-521"] | any(. == $c)) and (.x | type) == "string" and (.y | type) == "string") or (.kty == "OKP" and .crv == "Ed25519" and (.x | type) == "string")))' > /dev/null 2>&1
      }
      # Three tries a few seconds apart. If all fail, the keys an earlier
      # deploy wrote on this box are kept when they still load, so a short
      # outage at the identity tenant does not stop a deploy; a box with none
      # refuses, before anything is pulled or replaced.
      JWKS_FETCHED=0
      JWKS_WHY=""
      for JWKS_TRY in 1 2 3; do
        if ! JWKS_BODY=$(curl -fsS --proto '=https' --proto-redir '=https' --max-time 10 --max-filesize 65536 "$JWKS_URI_SET"); then
          JWKS_WHY="fetching JWKS_URI failed"
        elif ! jwks_usable "$JWKS_BODY"; then
          JWKS_WHY="what JWKS_URI answered is not a key set polis-api loads"
        else
          JWKS_FETCHED=1
          break
        fi
        [ "$JWKS_TRY" = 3 ] || sleep $((JWKS_TRY * 2))
      done
      if [ "$JWKS_FETCHED" = 1 ]; then
        printf '%s' "$JWKS_BODY" | sudo tee polis-api-read-jwks.json.new > /dev/null
        sudo chmod 0644 polis-api-read-jwks.json.new
        # A directory Docker made at a missing mount source is replaced too.
        sudo rm -rf polis-api-read-jwks.json
        sudo mv -f polis-api-read-jwks.json.new polis-api-read-jwks.json
        echo "Wrote the signing keys polis-api verifies accounts with, for $JWKS_SWITCHES_ON"
      elif [ -f polis-api-read-jwks.json ] && jwks_usable "$(cat polis-api-read-jwks.json)"; then
        echo "Warning: $JWKS_WHY (3 tries); keeping the signing keys an earlier deploy wrote on this box, for $JWKS_SWITCHES_ON" >&2
      else
        echo "$JWKS_SWITCHES_ON require the signing keys: $JWKS_WHY (3 tries), and this box holds no keys from an earlier deploy that still load; refusing service replacement" >&2
        exit 1
      fi
    fi
  fi
  if [ "$SHADOW_SELECTED" = 1 ]; then
    SHADOW_TRANSPORT=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api-shadow"].environment.POLIS_API_DB_TRANSPORT // "tls"')
    if [ "$SHADOW_TRANSPORT" != tls ]; then
      echo "The web deployment requires verified TLS for polis-api-shadow" >&2
      exit 1
    fi
  fi
  if [ "$READS_SHADOW_SELECTED" = 1 ]; then
    READS_SHADOW_TRANSPORT=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml --profile rust-api config --format json | jq -r '.services["polis-api-shadow-reads"].environment.POLIS_API_DB_TRANSPORT // "tls"')
    if [ "$READS_SHADOW_TRANSPORT" != tls ]; then
      echo "The web deployment requires verified TLS for polis-api-shadow-reads" >&2
      exit 1
    fi
  fi
fi

# Every image this box runs (and the migration runner) was built once, for
# exactly this commit, on the deploy workflow's build box (cdk/buildBox.ts,
# deploy/build-images.sh) and pushed to the registry; the workflow wrote the
# digests into the bundle (scripts/deploy-images.txt) next to this hook. A box
# only pulls, by digest: building here competed with live traffic for CPU and
# filled the 8 GB root disks. Every pull, and every check below, happens before
# the migration and before any service is replaced, so a missing or mismatched
# required image fails the deploy while the healthy revision keeps serving.
ECR_REGISTRY="$(aws sts get-caller-identity --query Account --output text).dkr.ecr.us-east-1.amazonaws.com"
DEPLOY_IMAGES="$HOOK_DIR/deploy-images.txt"
image_ref() { sed -n "s/^$1=//p" "$DEPLOY_IMAGES" 2>/dev/null | head -n 1; }
if [ "$(image_ref revision)" != "$DEPLOY_REVISION" ]; then
  echo "Error: this deployment bundle has no image manifest for commit $DEPLOY_REVISION (scripts/deploy-images.txt); refusing to deploy"
  exit 1
fi
pull_image() {
  local ref
  ref="$(image_ref "$1")"
  case "$ref" in "$ECR_REGISTRY"/*) ;; *) ref="" ;; esac
  if ! printf '%s\n' "$ref" | grep -Eqx '[0-9]{12}\.dkr\.ecr\.us-east-1\.amazonaws\.com/polis(/[a-z-]+)?@sha256:[0-9a-f]{64}'; then
    echo "Error: the image manifest names no digest in this registry for '$1'; refusing to deploy"
    exit 1
  fi
  if [ "$1" = polis-api ] && [ -z "$RUST_API_ROUTES_NAMED" ]; then
    if ! sudo docker pull "$ref"; then
      POLIS_API_IMAGE_AVAILABLE=0
      echo "Could not pull polis-api; no Rust route is selected, so skipping its startup and continuing the Node deployment" >&2
    fi
  else
    sudo docker pull "$ref"
  fi
}
# The web box also pulls polis-api (the Rust read routes) on every deploy; it
# starts when warm startup is enabled or a route is selected. Only a selected
# route makes its image pull required; manifest errors remain fatal.
case "$SERVICE_FROM_FILE" in
  server) ROLE_IMAGES="server nginx-proxy client-participation-alpha polis-api" ;;
  delphi) ROLE_IMAGES="delphi math-python" ;;
  delphi-large|delphi-worker) ROLE_IMAGES="delphi" ;;
  *) ROLE_IMAGES="" ;;
esac
aws ecr get-login-password --region us-east-1 | sudo docker login --username AWS --password-stdin "$ECR_REGISTRY"
for image in migrate $ROLE_IMAGES; do
  pull_image "$image"
done

# Readiness identity (P-072), for every box that runs the math poller or its
# queue child (the Delphi box's math-python; the large box's math_rebuild
# jobs, P-073 r2): the poller logs the source commit and a digest of this
# instance's id in its readiness lines, so the operator's readiness record
# names the holder, and the queue child's version-skew guard compares the
# commit with the one the small poller put on the job.
# Never fatal here: a missing commit makes the collector refuse to build a
# record, and a missing instance id makes the poller itself refuse to start
# (exit 2; the heartbeat alarm then fires) rather than name the holder by
# container hostname.
poller_identity() {
  POLLER_COMMIT=$(sudo git rev-parse HEAD 2>/dev/null || true)
  POLLER_INSTANCE=""
  for attempt in 1 2 3; do
    IMDS_TOKEN=$(curl -s -m 2 -X PUT "http://169.254.169.254/latest/api/token" -H "X-aws-ec2-metadata-token-ttl-seconds: 60" || true)
    POLLER_INSTANCE=$(curl -s -m 2 -H "X-aws-ec2-metadata-token: $IMDS_TOKEN" http://169.254.169.254/latest/meta-data/instance-id || true)
    case "$POLLER_INSTANCE" in i-*) break ;; *) POLLER_INSTANCE=""; sleep 1 ;; esac
  done
  if [ -z "$POLLER_INSTANCE" ]; then
    echo "WARNING: no EC2 instance id from IMDS; the math poller will refuse to start (P-072)"
  fi
  printf "\nMATH_POLLER_SOURCE_COMMIT=%s\nMATH_POLLER_INSTANCE_ID=%s\n" "$POLLER_COMMIT" "$POLLER_INSTANCE" | sudo tee -a .env > /dev/null
}

# client-participation-alpha bakes four public settings (its build args in
# docker-compose.yml) into its bundle at build time. The build box got them
# from the workflow, not from this box's env document, so refuse an image built
# with other values than this box would have built it with.
if [ "$SERVICE_FROM_FILE" == "server" ]; then
  WEB_ARGS_SHA256=$(sudo /usr/local/bin/docker-compose config --format json | jq -cS '.services["client-participation-alpha"].build.args | del(.GIT_HASH, .POLIS_BUILD_DISTANCE, .POLIS_BUILD_TAG, .POLIS_BUILD_SOURCE)' | sha256sum | cut -d' ' -f1)
  if [ "$WEB_ARGS_SHA256" != "$(image_ref web-build-args-sha256)" ]; then
    echo "Error: client-participation-alpha was built with other public settings (PUBLIC_SERVICE_URL, AUTH_NAMESPACE, OIDC_CACHE_KEY_PREFIX, OIDC_CACHE_KEY_ID_TOKEN_SUFFIX) than this box's env document gives it; refusing to deploy"
    exit 1
  fi
fi

# Apply the release schema before stopping/replacing any healthy service.
# All roles use the same database lock; a second box waits, then applies nothing.
sudo docker tag "$(image_ref migrate)" polis-migrate:deploy
sudo docker run --rm --network host --env-file .env polis-migrate:deploy deploy

# The free-only Delphi shadow (docker-compose.yml: delphi-shadow and
# delphi-shadow-scheduler, both profile-gated). Started on the Delphi box only
# when the environment document carries the line DELPHI_SHADOW_ENABLED=1
# exactly; otherwise this file starts nothing of it and writes nothing about
# it. A container of it a previous deploy started is removed on every Delphi
# deploy, after `down`, by the Delphi role's removal of the services it does
# not name in DELPHI_SERVICES (the `down` does not remove it: with -f files
# named, Compose v2.40.0 leaves a profile-gated service's containers
# running). It runs the Delphi image pulled above.
DELPHI_SHADOW_SELECTED=0
if [ "$SERVICE_FROM_FILE" == "delphi" ] && grep -qx 'DELPHI_SHADOW_ENABLED=1' .env 2>/dev/null; then
  DELPHI_SHADOW_SELECTED=1
fi

DELPHI_SHADOW_GRAPH_SELECTED=0
if [ "$DELPHI_SHADOW_SELECTED" = 1 ] && grep -qx 'DELPHI_SHADOW_GRAPH_ENABLED=1' .env 2>/dev/null; then
  DELPHI_SHADOW_GRAPH_SELECTED=1
fi

# Derived topic maps (docs/configuration.md, Derived Topic Maps). The worker
# (delphi-derived-worker, profile-gated) is started on the Delphi box only on
# the exact line POLIS_JOBS_DERIVED_WORKER=1; alone it runs only derived jobs
# already asked for, so it does not need the shadow. The scheduler's backfill
# is composed (docker-compose.derived.yml) only with the shadow and only on
# the exact line DELPHI_SHADOW_DERIVED_BACKFILL=1. Otherwise this file starts
# nothing of either and composes none of their settings. A worker container a
# previous deploy started is removed on every Delphi deploy, as the shadow's
# are, by the Delphi role's removal of the services it does not name.
DELPHI_DERIVED_WORKER_SELECTED=0
if [ "$SERVICE_FROM_FILE" == "delphi" ] && grep -qx 'POLIS_JOBS_DERIVED_WORKER=1' .env 2>/dev/null; then
  DELPHI_DERIVED_WORKER_SELECTED=1
fi
DELPHI_DERIVED_BACKFILL_SELECTED=0
if [ "$DELPHI_SHADOW_SELECTED" = 1 ] && grep -qx 'DELPHI_SHADOW_DERIVED_BACKFILL=1' .env 2>/dev/null; then
  DELPHI_DERIVED_BACKFILL_SELECTED=1
fi

# The math worker (docs/configuration.md, Math Worker; docker-compose.yml:
# math-worker, profile-gated) is started on the Delphi box only, on the exact
# line POLIS_JOBS_MATH_WORKER=1. It needs neither the shadow nor the derived
# worker. Otherwise this file starts nothing of it. A container of it a
# previous deploy started is removed on every Delphi deploy, as the shadow's
# are, by the Delphi role's removal of the services it does not name.
MATH_WORKER_SELECTED=0
if [ "$SERVICE_FROM_FILE" == "delphi" ] && grep -qx 'POLIS_JOBS_MATH_WORKER=1' .env 2>/dev/null; then
  MATH_WORKER_SELECTED=1
fi

# The comment scores worker (docs/configuration.md, Comment Scores Worker;
# docker-compose.yml: scores-worker, profile-gated): the same, on the exact line
# POLIS_JOBS_ROUTING_WORKER=1. It and the math worker share a database login
# and a queue env, and either runs without the other.
SCORES_WORKER_SELECTED=0
if [ "$SERVICE_FROM_FILE" == "delphi" ] && grep -qx 'POLIS_JOBS_ROUTING_WORKER=1' .env 2>/dev/null; then
  SCORES_WORKER_SELECTED=1
fi

# What the main polis-api needs to build the live vote writer, which it builds
# only with POLIS_API_POST_VOTES=1 (read above). The override below gives them
# to that service alone and only then, so with the switch off its composed
# configuration is exactly what it was. The writer's primary is interpolated by
# Compose from the box's own DATABASE_URL (appended to .env above), as
# docker-compose.yml does for polis-api-shadow; it is never in the env
# document, and this file names the interpolation, never an address. The
# writer's priorities cache is bounded to 128 MiB (unbounded by a setting, it
# takes up to 256 MiB): beside the PCA cache's 192 MiB in polis-api's 512 MiB,
# that leaves 192 MiB, the headroom polis-api-shadow runs its own writer cache
# with (384 MiB, less 128 MiB and its 64 MiB routing plan cache), and the same
# bound, so a priority map the shadow's writer admits, this one admits.
# scripts/tests/test_vote_writer_compose.py resolves these lines with Compose.
# shellcheck disable=SC2016
VOTE_WRITER_ENVIRONMENT='      - POLIS_API_POST_VOTES_DATABASE_URL=${DATABASE_URL:-}\n      - POLIS_API_WRITER_PRIORITIES_CACHE_BYTES=67108864\n'
# shellcheck disable=SC2016
COMMENT_WRITER_ENVIRONMENT='      - POLIS_API_POST_COMMENTS_DATABASE_URL=${DATABASE_URL:-}\n'

# These lines are part of the same image override as the writer. The
# password is a private read-only mount, never a Compose value.
routing_environment() {
  # Compare the job's public settings in both processes. Never its login.
  cat <<'SETTINGS'
      - POLIS_JOBS_ROUTING_WORKER=${POLIS_JOBS_ROUTING_WORKER:-}
      - POLIS_JOBS_ROUTING_RULES=${POLIS_JOBS_ROUTING_RULES:-}
      - POLIS_JOBS_ROUTING_CONVERSATIONS=${POLIS_JOBS_ROUTING_CONVERSATIONS:-}
      - POLIS_JOBS_ROUTING_EVERY_UPDATES=${POLIS_JOBS_ROUTING_EVERY_UPDATES:-}
      - POLIS_ROUTING_QUEUE_ENV=${POLIS_ROUTING_QUEUE_ENV:-}
      - POLIS_MATH_QUEUE_ENV=${POLIS_MATH_QUEUE_ENV:-}
      - MATH_PYTHON_ENV=${MATH_PYTHON_ENV:-}
SETTINGS
  if [ "$READER_MOUNT" = 1 ]; then
    cat <<'SETTINGS'
      - POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=${POLIS_API_ROUTING_WEIGHTS_DATABASE_URL:-}
      - POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE=/run/secrets/routing-weights
      - POLIS_API_ROUTING_WEIGHTS_ENV=${POLIS_ROUTING_QUEUE_ENV:-}
      - POLIS_API_ROUTING_PLAN_CACHE_BYTES=${POLIS_API_ROUTING_PLAN_CACHE_BYTES:-}
      - POLIS_API_ROUTING_MAX_STALE_SECS=${POLIS_API_ROUTING_MAX_STALE_SECS:-}
SETTINGS
  fi
}
routing_mount() {
  printf '      - %s/routing-password:/run/secrets/routing-weights:ro\n' "$REPORT_SETTINGS"
}

# Compose runs the pulled digests: this override sets each service's image, and
# every `up` below passes --no-build, so nothing is built on this box.
write_images() {
  if [ -z "$ROLE_IMAGES" ]; then
    echo "services: {}" | sudo tee docker-compose.images.yml > /dev/null
    return
  fi
  {
    if [ "$DELPHI_DERIVED_WORKER_SELECTED" = 1 ]; then
      sudo python3 scripts/topic-report-environment.py worker-image "$REPORT_SETTINGS" "$(image_ref delphi)" || exit 1
    else
      echo "services:"
    fi
    for image in $ROLE_IMAGES; do
      printf '  %s:\n    image: %s\n' "$image" "$(image_ref "$image")"
      # Only a live vote deployment needs matching settings on the proxy.
      if [ "$image" = nginx-proxy ] && [ "${POST_VOTES_SWITCH:-}" = true ]; then
        printf '    environment:\n'
        for setting in CONVERSATIONS IDENTITY_NO_WRITE FIRST_CONTACT WAIT; do
          printf '      - POLIS_API_POST_VOTES_%s=${POLIS_API_POST_VOTES_%s:-}\n' "$setting" "$setting"
        done
      fi
      if [ "$image" = polis-api ] && { [ -n "$JWKS_SWITCHES_ON" ] || [ "$PAIRED" = 1 ]; }; then
        if [ -n "$JWKS_SWITCHES_ON" ] || [ "$READER_MOUNT" = 1 ]; then printf '    volumes:\n'; fi
        if [ -n "$JWKS_SWITCHES_ON" ]; then printf '      - ./polis-api-read-jwks.json:/etc/polis/read-jwks.json:ro\n'; fi
        if [ "$READER_MOUNT" = 1 ]; then routing_mount; fi
        printf '    environment:\n'
        if [ -n "$JWKS_SWITCHES_ON" ]; then printf '      - POLIS_API_READ_JWKS_FILE=/etc/polis/read-jwks.json\n'; fi
        if [ "$PAIRED" = 1 ]; then
          if [ "$WEB_PAIRED" = 1 ]; then routing_environment; fi
          printf '      - POLIS_API_NEXT_COMMENT_DATABASE_URL=${POLIS_API_NEXT_COMMENT_DATABASE_URL:-}\n'
        fi
      fi
    done
    # The unified writers' service runs the pulled polis-api image with primary
    # writer settings written only for the writer(s) switched on. With both off,
    # this override does not name polis-api-writers at all.
    if [ "$SERVICE_FROM_FILE" == "server" ] && { [ "${POST_VOTES_SWITCH:-}" = true ] || [ "${POST_COMMENTS_SWITCH:-}" = true ]; }; then
      printf '  polis-api-writers:\n    image: %s\n    environment:\n' "$(image_ref polis-api)"
      if [ "${POST_VOTES_SWITCH:-}" = true ]; then
        printf '%b' "$VOTE_WRITER_ENVIRONMENT"
      fi
      if [ "${POST_COMMENTS_SWITCH:-}" = true ]; then
        printf '%b' "$COMMENT_WRITER_ENVIRONMENT"
      fi
      if [ "$WEB_PAIRED" = 1 ]; then routing_environment; fi
      if [ "$READER_MOUNT" = 1 ]; then
        printf '    volumes:\n'
        routing_mount
      fi
    fi
    if [ "$DELPHI_SHADOW_SELECTED" = 1 ]; then
      SHADOW_IMAGES="delphi-shadow delphi-shadow-scheduler"
      if [ "$DELPHI_SHADOW_GRAPH_SELECTED" = 1 ]; then SHADOW_IMAGES="$SHADOW_IMAGES delphi-shadow-graph"; fi
      for image in $SHADOW_IMAGES; do
        printf '  %s:\n    image: %s\n' "$image" "$(image_ref delphi)"
      done
    fi
    if [ "$MATH_WORKER_SELECTED" = 1 ]; then
      printf '  math-worker:\n    image: %s\n' "$(image_ref delphi)"
    fi
    if [ "$SCORES_WORKER_SELECTED" = 1 ]; then
      printf '  scores-worker:\n    image: %s\n' "$(image_ref delphi)"
      if [ "$SCORES_PAIRED" = 1 ]; then
        printf '    environment:\n      - POLIS_JOBS_ROUTING_SHADOW_ENV=${POLIS_JOBS_ROUTING_SHADOW_ENV:-}\n'
        if grep -Eq '^POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES=.+' .env; then
          printf '      - POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES=${POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES}\n'
        fi
      fi
    fi
    # The shadow service runs the polis-api image pulled above. Its comment
    # observer's switch is written here and nowhere else, from the route
    # list: observe when commentsShadow is named; otherwise this file says
    # nothing and docker-compose.yml's empty switch (off) stands.
    if [ "$SERVICE_FROM_FILE" == "server" ]; then
      printf '  polis-api-shadow:\n    image: %s\n' "$(image_ref polis-api)"
      if [ "$COMMENTS_SHADOW_SELECTED" = 1 ] || [ "$PAIRED" = 1 ]; then
        printf '    environment:\n'
        if [ "$COMMENTS_SHADOW_SELECTED" = 1 ]; then printf '      - POLIS_API_POST_COMMENTS=observe\n'; fi
        if [ "$PAIRED" = 1 ]; then
          printf '      - POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=\n      - POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE=\n'
        fi
      fi
      # The read shadow service, only when a read shadow is named: the
      # polis-api image, and observe on the switch of each lane whose
      # selector is named. With none named this file says nothing about it.
      if [ "$READS_SHADOW_SELECTED" = 1 ]; then
        printf '  polis-api-shadow-reads:\n    image: %s\n    environment:\n' "$(image_ref polis-api)"
        if [ "$VOTES_READ_SHADOW_SELECTED" = 1 ]; then
          printf '      - POLIS_API_VOTES_READS=observe\n'
        fi
        if [ "$COMMENTS_READ_SHADOW_SELECTED" = 1 ]; then
          printf '      - POLIS_API_COMMENT_READS=observe\n'
        fi
        if [ "$NEXT_COMMENT_SHADOW_SELECTED" = 1 ]; then
          printf '      - POLIS_API_NEXT_COMMENT_READS=observe\n'
        fi
      fi
    fi
  } | sudo tee docker-compose.images.yml > /dev/null
}
write_images
COMPOSE=(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml "${ROUTING_ENV[@]}")
# The Delphi shadow's start: COMPOSE's files, and one more when the graph
# executor is refused (below).
DELPHI_SHADOW_COMPOSE=(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml)

# Validate configuration before replacing any running container. Compose replaces
# only this Compose project below; never remove unrelated containers or prune here.
"${COMPOSE[@]}" config --quiet

report_compose() {
  if [ -n "$REPORT_OVERRIDE" ]; then
    printf '%s\n' "$REPORT_OVERRIDE" | "${COMPOSE[@]}" -f - "$@"
  else
    "${COMPOSE[@]}" "$@"
  fi
}

if [ "$TOPIC_REPORT_SELECTED" = 1 ]; then
  # Construct the same report connector as startup, with the pulled image's CA
  # and the selected environment. This command opens no database connection.
  if ! report_compose run --rm --no-deps -T polis-api check-topic-report-reader >/dev/null 2>&1; then
    disable_reader report
  fi
fi

if [ "$BLOCS_SELECTED" = 1 ]; then
  if ! (
    REPORT_OVERRIDE=$BLOCS_OVERRIDE
    report_compose run --rm --no-deps -T polis-api check-blocs-reader
  ) >/dev/null 2>&1; then
    disable_reader blocs
  elif [ -z "$REPORT_OVERRIDE" ]; then
    REPORT_OVERRIDE=$BLOCS_OVERRIDE
  elif merged=$(printf '%s\n' "$REPORT_OVERRIDE" "$BLOCS_OVERRIDE" | jq -s '.[0] * .[1]' 2>/dev/null); then
    REPORT_OVERRIDE=$merged
  else
    disable_reader blocs
  fi
fi

# The signing keys: no file is left from an earlier deploy when no switch needs
# one, and when one does, what starts must be the main polis-api with the file
# mounted read-only where the path names it (its own settings intact) while
# the read shadow service names no path. jq prints the names of the settings
# that are not so, never a value. Never print config.
if [ -z "$JWKS_SWITCHES_ON" ]; then
  sudo rm -rf polis-api-read-jwks.json polis-api-read-jwks.json.new
else
  JWKS_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r '.services as $s | [(if ($s["polis-api"].environment.POLIS_API_READ_JWKS_FILE // "") == "/etc/polis/read-jwks.json" then empty else "polis-api.POLIS_API_READ_JWKS_FILE" end), (if ($s["polis-api"].environment.POLIS_API_LISTEN // "") == "0.0.0.0:5100" then empty else "polis-api.POLIS_API_LISTEN" end), (if ([($s["polis-api"].volumes // [])[] | select(.target == "/etc/polis/read-jwks.json")] | length == 1 and all(.[]; .type == "bind" and .read_only == true and (.source | endswith("/polis-api-read-jwks.json")))) then empty else "polis-api.volumes" end), (if ($s["polis-api-shadow-reads"].environment.POLIS_API_READ_JWKS_FILE // "") == "" then empty else "polis-api-shadow-reads.POLIS_API_READ_JWKS_FILE" end)] | join(" ")')
  if [ -n "$JWKS_SETTINGS_WRONG" ]; then
    echo "The signing keys' composed settings are not polis-api's alone ($JWKS_SETTINGS_WRONG); refusing service replacement" >&2
    exit 1
  fi
fi

# The shadow service is about to start: the comment observer's switch that the
# composed configuration gives it must be the one the route list calls for,
# observe with commentsShadow and empty without. Never print config.
if [ "$SHADOW_SELECTED" = 1 ]; then
  SHADOW_COMMENTS_SWITCH=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r '.services["polis-api-shadow"].environment.POLIS_API_POST_COMMENTS // ""')
  SHADOW_COMMENTS_EXPECTED=""
  if [ "$COMMENTS_SHADOW_SELECTED" = 1 ]; then
    SHADOW_COMMENTS_EXPECTED=observe
  fi
  if [ "$SHADOW_COMMENTS_SWITCH" != "$SHADOW_COMMENTS_EXPECTED" ]; then
    echo "polis-api-shadow's comment observer switch does not follow RUST_API_ROUTES; refusing service replacement" >&2
    exit 1
  fi
  # And what starts must be the shadow service: the settings docker-compose.yml
  # gives it, which the override above never names, must have survived the
  # composition. A Compose that replaced the service's environment list with
  # the override's one entry would pass the check above, and the service
  # would start as the main role, without the shadow's listener and with the
  # env document's signing key. So the composed service must have the shadow
  # role, the listener nginx sends its copies to, the vote observer's switch
  # at observe, both signing-key settings blank, and the three read lanes'
  # switches empty: the read lanes never run beside the vote and comment
  # observers. jq prints the names of the settings that are not so, never a
  # value. Never print config.
  SHADOW_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r '.services["polis-api-shadow"].environment as $e | [(if ($e.POLIS_API_ROLE // "") == "shadow" then empty else "POLIS_API_ROLE" end), (if ($e.POLIS_API_SHADOW_LISTEN // "") == "0.0.0.0:5101" then empty else "POLIS_API_SHADOW_LISTEN" end), (if ($e.POLIS_API_POST_VOTES // "") == "observe" then empty else "POLIS_API_POST_VOTES" end), (if ($e.JWT_PRIVATE_KEY // "") == "" then empty else "JWT_PRIVATE_KEY" end), (if ($e.JWT_PRIVATE_KEY_PATH // "") == "" then empty else "JWT_PRIVATE_KEY_PATH" end), (if ($e.POLIS_API_VOTES_READS // "") == "" then empty else "POLIS_API_VOTES_READS" end), (if ($e.POLIS_API_COMMENT_READS // "") == "" then empty else "POLIS_API_COMMENT_READS" end), (if ($e.POLIS_API_NEXT_COMMENT_READS // "") == "" then empty else "POLIS_API_NEXT_COMMENT_READS" end)] | join(" ")')
  if [ -n "$SHADOW_SETTINGS_WRONG" ]; then
    echo "polis-api-shadow's composed settings are not the shadow service's ($SHADOW_SETTINGS_WRONG); refusing service replacement" >&2
    exit 1
  fi
fi

# Only a selected live reply may also use the scores login. Comparison
# settings stay on the vote shadow. Print names only.
if [ -n "${RUST_API_ROUTES_NAMED:-}" ]; then
  ROUTING_SETTINGS_ELSEWHERE=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r '[.services | to_entries[] | select((.key | startswith("polis-api")) and .key != "polis-api-shadow") | .key as $name | .value.environment as $e | ("POLIS_API_ROUTING_COMPARE_CONVERSATIONS", "POLIS_API_ROUTING_COMPARE_RULE", "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL", "POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE", "POLIS_API_ROUTING_WEIGHTS_ENV", "POLIS_API_ROUTING_PLAN_CACHE_BYTES") | select(($e[.] // "") != "") | select(startswith("POLIS_API_ROUTING_COMPARE_") or ((($name == "polis-api" or $name == "polis-api-writers") and $e.POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE == "/run/secrets/routing-weights" and any(($e.POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE, $e.POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE, $e.POLIS_JOBS_ROUTING_RULES); (. // "") | contains("divisive-gic"))) | not)) | $name + "." + .] | join(" ")')
  if [ -n "$ROUTING_SETTINGS_ELSEWHERE" ]; then
    echo "The routing comparison's composed settings are not polis-api-shadow's alone ($ROUTING_SETTINGS_ELSEWHERE); refusing service replacement" >&2
    exit 1
  fi
fi

# The read shadow service is about to start: each lane's switch that the
# composed configuration gives it must be the one the route list calls for,
# observe exactly when its selector is named and empty otherwise; and what
# starts must be the read shadow service: the shadow role, the listener nginx
# sends its read copies to, no vote, identity or comment observer (they share
# no process with the read lanes), participant tokens verified, and both
# signing-key settings blank. jq prints the names of the settings that are
# not so, never a value. Never print config.
if [ "$READS_SHADOW_SELECTED" = 1 ]; then
  READS_SHADOW_SWITCHES_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r --arg votes "$VOTES_READ_SHADOW_SELECTED" --arg comments "$COMMENTS_READ_SHADOW_SELECTED" --arg next "$NEXT_COMMENT_SHADOW_SELECTED" '.services["polis-api-shadow-reads"].environment as $e | [["POLIS_API_VOTES_READS", $votes], ["POLIS_API_COMMENT_READS", $comments], ["POLIS_API_NEXT_COMMENT_READS", $next]] | map(select(($e[.[0]] // "") != (if .[1] == "1" then "observe" else "" end)) | .[0]) | join(" ")')
  if [ -n "$READS_SHADOW_SWITCHES_WRONG" ]; then
    echo "polis-api-shadow-reads's read lane switches do not follow RUST_API_ROUTES ($READS_SHADOW_SWITCHES_WRONG); refusing service replacement" >&2
    exit 1
  fi
  READS_SHADOW_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile rust-api config --format json | jq -r '.services["polis-api-shadow-reads"].environment as $e | [(if ($e.POLIS_API_ROLE // "") == "shadow" then empty else "POLIS_API_ROLE" end), (if ($e.POLIS_API_SHADOW_LISTEN // "") == "0.0.0.0:5102" then empty else "POLIS_API_SHADOW_LISTEN" end), (if ($e.POLIS_API_POST_VOTES // "") == "" then empty else "POLIS_API_POST_VOTES" end), (if ($e.POLIS_API_POST_VOTES_IDENTITY // "") == "" then empty else "POLIS_API_POST_VOTES_IDENTITY" end), (if ($e.POLIS_API_POST_COMMENTS // "") == "" then empty else "POLIS_API_POST_COMMENTS" end), (if ($e.POLIS_API_PARTICIPANT_READS // "") == "observe" then empty else "POLIS_API_PARTICIPANT_READS" end), (if ($e.JWT_PRIVATE_KEY // "") == "" then empty else "JWT_PRIVATE_KEY" end), (if ($e.JWT_PRIVATE_KEY_PATH // "") == "" then empty else "JWT_PRIVATE_KEY_PATH" end), (if ($e.POLIS_API_READ_JWKS_FILE // "") == "" then empty else "POLIS_API_READ_JWKS_FILE" end)] | join(" ")')
  if [ -n "$READS_SHADOW_SETTINGS_WRONG" ]; then
    echo "polis-api-shadow-reads's composed settings are not the read shadow service's ($READS_SHADOW_SETTINGS_WRONG); refusing service replacement" >&2
    exit 1
  fi
fi

# The free-only Delphi shadow is about to start: what starts must be the
# shadow, never a second production daemon. polis-jobs claims and publishes
# under whatever env it is given, so the composed configuration (the
# override included) must give the daemon one shadow- env for the jobs it
# claims and the results it writes, must start it through the check that
# refuses any other env (polis-delphi-shadow daemon), and must give the
# scheduler that same env. jq prints the names of the settings that are not
# so, never a value. Refused, the shadow is not started (the Delphi role has
# already removed any container of it a previous deploy started, as on every
# Delphi deploy); the deploy goes on, as it
# does when the shadow's start fails. Never print config.
if [ "$DELPHI_SHADOW_SELECTED" = 1 ]; then
  DELPHI_SHADOW_SETTINGS_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile delphi-shadow config --format json | jq -r '.services as $s | ($s["delphi-shadow"].environment // {}) as $d | ($s["delphi-shadow-scheduler"].environment // {}) as $c | (($d.QUEUE_ENV // "") | test("^shadow-[a-z0-9_-]{1,57}$")) as $shadow | [(if (($c.DELPHI_EMBED_MODEL_BY_ENV // "") == "") then empty elif (try (($c.DELPHI_EMBED_MODEL_BY_ENV | fromjson) | type == "object" and (to_entries | all((.key | test("^[a-z0-9_-]{1,64}$")) and (.value | type == "string" and length > 0)))) catch false) then empty else "delphi-shadow-scheduler.DELPHI_EMBED_MODEL_BY_ENV" end), (if $shadow then empty else "delphi-shadow.QUEUE_ENV" end), (if ($d.DELPHI_RESULT_ENV // "") == ($d.QUEUE_ENV // "") then empty else "delphi-shadow.DELPHI_RESULT_ENV" end), (if ($s["delphi-shadow"].command // []) == ["polis-delphi-shadow", "daemon"] then empty else "delphi-shadow.command" end), (if $shadow and ($c.DELPHI_SHADOW_ENV // "") == ($d.QUEUE_ENV // "") then empty else "delphi-shadow-scheduler.DELPHI_SHADOW_ENV" end), (if ($c.QUEUE_ENV // "") == ($c.DELPHI_SHADOW_ENV // "") then empty else "delphi-shadow-scheduler.QUEUE_ENV" end), (if (($c.DELPHI_SHADOW_GRAPH_CONVERSATIONS // "") | test("^[,[:space:]]*$")) then empty elif (($c.DELPHI_SHADOW_GRAPH_CONVERSATIONS | split(",") | join(" ") | [splits("[[:space:]]+") | select(length > 0)] | all(test("^[A-Za-z0-9]{1,64}$"))) and (($c.DELPHI_SHADOW_GRAPH_ENV // "") | test("^shadow-[a-z0-9_-]{1,57}$")) and ($c.DELPHI_SHADOW_GRAPH_ENV != $c.DELPHI_SHADOW_ENV)) then empty else "delphi-shadow-scheduler.DELPHI_SHADOW_GRAPH_CONVERSATIONS/DELPHI_SHADOW_GRAPH_ENV" end)] | join(" ")') \
    || DELPHI_SHADOW_SETTINGS_WRONG="unreadable"
  if [ -n "$DELPHI_SHADOW_SETTINGS_WRONG" ]; then
    echo "The Delphi shadow's composed settings are not a shadow's ($DELPHI_SHADOW_SETTINGS_WRONG); not starting it" >&2
    DELPHI_SHADOW_SELECTED=0
  fi
fi

# A graph executor has its own profile, local journal and resource ceiling.
# Validate only composed settings; never print the environment document.
# Refused, the executor is not started and the scheduler does no graph work
# for this deploy: its start is given one more Compose file, which composes
# its conversation list blank, so it admits no graph that nothing could
# claim. The full-pipeline shadow, whose own settings were read back above,
# still starts. The composed list is read back first; should it not be
# blank, the shadow is not started at all. One line says which, naming
# settings (the validator prints names only), never a value.
if [ "$DELPHI_SHADOW_SELECTED" = 1 ] && [ "$DELPHI_SHADOW_GRAPH_SELECTED" = 1 ]; then
  if ! DELPHI_SHADOW_GRAPH_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml --profile delphi-shadow --profile delphi-shadow-graph config --format json | python3 scripts/check-shadow-graph.py 2>&1); then
    DELPHI_SHADOW_GRAPH_SELECTED=0
    DELPHI_SHADOW_GRAPH_WRONG=$(printf '%s\n' "$DELPHI_SHADOW_GRAPH_WRONG" | sed -n 's#^graph shadow settings: \([A-Za-z0-9_/. -]*\)$#\1#p' | tail -n 1)
    printf 'services:\n  delphi-shadow-scheduler:\n    environment:\n      - DELPHI_SHADOW_GRAPH_CONVERSATIONS=\n' | sudo tee docker-compose.shadow-graph-off.yml > /dev/null
    DELPHI_SHADOW_COMPOSE+=(-f docker-compose.shadow-graph-off.yml)
    DELPHI_SHADOW_GRAPH_LIST=$("${DELPHI_SHADOW_COMPOSE[@]}" --profile delphi-shadow config --format json | jq -r '.services["delphi-shadow-scheduler"].environment.DELPHI_SHADOW_GRAPH_CONVERSATIONS // ""') \
      || DELPHI_SHADOW_GRAPH_LIST=unreadable
    if [ -n "${DELPHI_SHADOW_GRAPH_LIST//[,[:space:]]/}" ]; then
      echo "Error: the graph executor's composed settings are invalid (${DELPHI_SHADOW_GRAPH_WRONG:-unnamed}) and the scheduler's DELPHI_SHADOW_GRAPH_CONVERSATIONS is not composed blank; not starting the Delphi shadow" >&2
      DELPHI_SHADOW_SELECTED=0
    else
      echo "Error: the graph executor's composed settings are invalid (${DELPHI_SHADOW_GRAPH_WRONG:-unnamed}): not starting it, and the scheduler starts with DELPHI_SHADOW_GRAPH_CONVERSATIONS blank, so no conversation's graph is admitted until a deploy whose graph settings are valid (the full-pipeline shadow still starts)" >&2
    fi
  fi
fi

# The derived worker must be the derived worker, able to log in to the job
# queue, under the shadow's env (where the scheduler asks for its jobs), with
# a separate reader for reports and nothing stored on the box. jq names settings
# that are not so, never a value. Refused, it is not started; the deploy goes
# on, as it does when its start fails. Never print config.
if [ "$SERVICE_FROM_FILE" == "delphi" ] && [ "$DELPHI_DERIVED_WORKER_SELECTED" = 1 ]; then
  derived_worker_settings_wrong() {
    jq -r '.services as $s | ($s["delphi-derived-worker"] // {}) as $w | ($w.environment // {}) as $e | (($s["delphi-shadow-scheduler"].environment // {}).DELPHI_SHADOW_ENV // "") as $shadow |
    def blank: (. // "") | test("^[[:space:]]*$");
    def login: (try capture("^postgres(?:ql)?://(?<user>[^:@/?#]+)(?::[^@/?#]*)?@").user catch null) // null;
    def wrong($key): "delphi-derived-worker." + $key;
    ($e.POLIS_JOBS_TOPIC_REPORT_NUMBERS == "1" or $e.POLIS_JOBS_TOPIC_REPORT_TEXT == "1") as $report |
    .["x-derived-report-only"] as $requested |
    [(if ($requested == "0" or $requested == "1") and $e.POLIS_JOBS_DERIVED_REPORT_ONLY == $requested
         and ($s | to_entries | all(.[]; .key == "delphi-derived-worker" or
             ((.value.environment // {}) | has("POLIS_JOBS_DERIVED_REPORT_ONLY") | not)))
      then empty else wrong("POLIS_JOBS_DERIVED_REPORT_ONLY") end),
     (if ($w.command // []) == ["polis-topic-map", "derived-worker"] then empty else "delphi-derived-worker.command" end),
     (if ($e.POLIS_JOBS_DERIVED_WORKER // "") == "1" then empty else "delphi-derived-worker.POLIS_JOBS_DERIVED_WORKER" end),
     (if (($e.QUEUE_DATABASE_URL // "") | test("^[[:space:]]*$")) then "delphi-derived-worker.QUEUE_DATABASE_URL" else empty end),
     (if (($e.POLIS_JOBS_ENV // "") | test("^shadow-[a-z0-9_-]{1,57}$")) and ($e.POLIS_JOBS_ENV == $shadow) then empty else "delphi-derived-worker.POLIS_JOBS_ENV" end),
     (if ($e.POLIS_JOBS_TRANSPORT // "tls") == "tls" then (if ($e.POLIS_JOBS_CA_FILE // "") == "" then "delphi-derived-worker.POLIS_JOBS_CA_FILE" else empty end) elif ($e.POLIS_JOBS_TRANSPORT == "local" or $e.POLIS_JOBS_TRANSPORT == "loopback") then empty else "delphi-derived-worker.POLIS_JOBS_TRANSPORT" end),
     (if ($e.POLIS_JOBS_TRANSPORT // "tls") == "tls" and (($e.POLIS_JOBS_HOST_ALLOWLIST // "" | gsub("[,[:space:]]"; "")) == "") then "delphi-derived-worker.POLIS_JOBS_HOST_ALLOWLIST" else empty end),
     (if ($e | has("DATABASE_URL")) then "delphi-derived-worker.DATABASE_URL" else empty end),
     (if (($w.volumes // []) | length) == 0 then empty else "delphi-derived-worker.volumes" end),
     (if (($e | keys) - ["POLIS_JOBS_DERIVED_WORKER", "POLIS_JOBS_DERIVED_REPORT_ONLY", "POLIS_JOBS_ENV", "QUEUE_DATABASE_URL",
           "POLIS_JOBS_TRANSPORT", "POLIS_JOBS_CA_FILE", "POLIS_JOBS_HOST_ALLOWLIST",
           "POLIS_JOBS_TOPIC_REPORT_NUMBERS", "POLIS_JOBS_TOPIC_REPORT_TEXT", "POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD",
           "POLIS_TOPIC_REPORT_READ_DATABASE_URL", "POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY", "DATABASE_URL"] | length) > 0
      then wrong("environment") else empty end),
     (if $report then
        ($e.POLIS_TOPIC_REPORT_READ_DATABASE_URL | login) as $reader |
        if ($reader | blank) or
           ([$e.QUEUE_DATABASE_URL, $s.server.environment.DATABASE_URL] |
             any(.[]; login == $reader))
        then wrong("POLIS_TOPIC_REPORT_READ_DATABASE_URL") else empty end
      else empty end),
     (if $report and $e.POLIS_JOBS_TRANSPORT != "tls" then wrong("POLIS_JOBS_TRANSPORT") else empty end),
     (if $e.POLIS_JOBS_TOPIC_REPORT_TEXT == "1" then
        (if ($e.POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY | blank) then wrong("POLIS_TOPIC_REPORT_TEXT_ANTHROPIC_API_KEY") else empty end),
        (if (($e.POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD // "") | test("^[0-9]+$") and (tonumber >= 1 and tonumber <= 50000000))
         then empty else wrong("POLIS_TOPIC_REPORT_TEXT_CAP_MICRO_USD") end)
      else empty end)] | join(" ")'
  }
  check_derived_worker() {
    local model report_jobs
    local profiles=(--profile delphi-shadow --profile delphi-derived-worker)
    model=$("${COMPOSE[@]}" "${profiles[@]}" config --format json) || return 1
    report_jobs=$(printf '%s\n' "$model" | jq -r '.services["delphi-derived-worker"].environment | (.POLIS_JOBS_TOPIC_REPORT_NUMBERS == "1" or .POLIS_JOBS_TOPIC_REPORT_TEXT == "1")') || return 1
    if [ "$report_jobs" = true ]; then
      REPORT_OVERRIDE=$(report_environment delphi-derived-worker) || return 1
      model=$(report_compose "${profiles[@]}" config --format json) || return 1
    fi
    DELPHI_DERIVED_WORKER_WRONG=$(printf '%s\n' "$model" | derived_worker_settings_wrong)
  }
  check_derived_worker || DELPHI_DERIVED_WORKER_WRONG="unreadable"
  if [ -n "$DELPHI_DERIVED_WORKER_WRONG" ]; then
    echo "The derived topic map worker's composed settings cannot work ($DELPHI_DERIVED_WORKER_WRONG); not starting it" >&2
    DELPHI_DERIVED_WORKER_SELECTED=0
  fi
fi

# The math worker must be the math worker: its command, switch, class and
# kinds; a list of conversation ids; the label math-python writes and the
# readers serve; a queue env no other service names and not a shadow- one,
# whose jobs the shadow's storage budget counts; a database login no other
# service uses, over verified TLS; never DATABASE_URL, and nothing on the box.
# Only the comment scores worker may share the database login; each worker has
# its own distinct queue env so routing and math history never collide.
# jq prints the names of the settings that are not so, never a value. Refused,
# it is not started; the deploy goes on, as it does when its start fails. Never
# print config.
if [ "$MATH_WORKER_SELECTED" = 1 ]; then
  MATH_WORKER_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml "${ROUTING_ENV[@]}" --profile math-python --profile delphi-shadow --profile delphi-shadow-graph --profile delphi-derived-worker --profile math-worker config --format json | jq -r '.services as $s | ($s["math-worker"] // {}) as $w | ($w.environment // {}) as $e | def blank: (. // "") | test("^[[:space:]]*$"); def login: (capture("^[[:space:]]*postgres(ql)?://(?<u>[^:@/?#]*)") | .u) // (capture("(^|[[:space:]])user=(?<u>[^[:space:]]+)") | .u) // .; def named(f): [$s | to_entries[] | select(.key != "math-worker" and .key != "scores-worker") | (.value.environment // {}) | f | select(blank | not)]; def named_env(f): [$s | to_entries[] | select(.key != "math-worker") | (.value.environment // {}) | f | select(blank | not)]; def wrong($name; ok): if ok then empty else "math-worker." + $name end; [wrong("command"; ($w.command // []) == ["polis-jobs"]), wrong("POLIS_JOBS_ENABLED"; $e.POLIS_JOBS_ENABLED == "1"), wrong("POLIS_JOBS_MATH_WORKER"; $e.POLIS_JOBS_MATH_WORKER == "1"), wrong("POLIS_JOBS_WORKER_CLASS"; $e.POLIS_JOBS_WORKER_CLASS == "math_compute"), wrong("POLIS_JOBS_MATH_KINDS"; $e.POLIS_JOBS_MATH_KINDS == "math_pca,math_kmeans,math_repness"), wrong("POLIS_JOBS_MATH_CONVERSATIONS"; ($e.POLIS_JOBS_MATH_CONVERSATIONS // "") | split(",") | map(gsub("^[[:space:]]+|[[:space:]]+$"; "") | select(length > 0)) | length > 0 and length <= 1000 and all(.[]; test("^[0-9]{1,10}$") and (tonumber | . > 0 and . <= 2147483647)) and (map(tonumber) | unique | length) == length), wrong("POLIS_JOBS_MATH_ENV"; ($e.POLIS_JOBS_MATH_ENV | blank | not) and $e.POLIS_JOBS_MATH_ENV == $s["math-python"].environment.MATH_ENV and $e.POLIS_JOBS_MATH_ENV == $s["delphi"].environment.MATH_ENV), wrong("QUEUE_ENV"; ($e.QUEUE_ENV // "" | test("^[a-z0-9_-]{1,64}$") and (startswith("shadow-") | not)) and (named_env(.QUEUE_ENV, .POLIS_JOBS_ENV, .DELPHI_RESULT_ENV, .DELPHI_SHADOW_ENV, .DELPHI_SHADOW_GRAPH_ENV, .MATH_CAPACITY_QUEUE_ENV) | all(.[]; . != $e.QUEUE_ENV))), wrong("QUEUE_DATABASE_URL"; ($e.QUEUE_DATABASE_URL | blank | not) and (($e.QUEUE_DATABASE_URL | login) as $own | named(.DATABASE_URL, .QUEUE_DATABASE_URL, .MATH_CAPACITY_QUEUE_DSN) | all(.[]; login != $own))), wrong("POLIS_JOBS_TRANSPORT"; $e.POLIS_JOBS_TRANSPORT == "tls"), wrong("POLIS_JOBS_CA_FILE"; $e.POLIS_JOBS_CA_FILE | blank | not), wrong("POLIS_JOBS_HOST_ALLOWLIST"; ($e.POLIS_JOBS_HOST_ALLOWLIST // "" | gsub("[,[:space:]]"; "")) != ""), wrong("DATABASE_URL"; $e | has("DATABASE_URL") | not), wrong("volumes"; ($w.volumes // []) | length == 0)] | join(" ")') \
    || MATH_WORKER_WRONG="unreadable"
  if [ -n "$MATH_WORKER_WRONG" ]; then
    echo "The math worker's composed settings cannot work ($MATH_WORKER_WRONG); not starting it" >&2
    MATH_WORKER_SELECTED=0
  fi
fi

# The comment scores worker likewise: its command and switch; its own list of
# conversation ids, rules (each line a JSON object that names its rule; whether
# it is a rule the worker has, the worker says) and count of updates; and the
# same label, login, transport and empty box as the math worker, with its own
# explicit queue env distinct from math-worker and every other service.
# A refusal of either leaves the other as it is.
if [ "$SCORES_WORKER_SELECTED" = 1 ]; then
  SCORES_WORKER_WRONG=$(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml "${ROUTING_ENV[@]}" --profile math-python --profile delphi-shadow --profile delphi-shadow-graph --profile delphi-derived-worker --profile math-worker --profile scores-worker config --format json | jq -r '.services as $s | ($s["scores-worker"] // {}) as $w | ($w.environment // {}) as $e | def blank: (. // "") | test("^[[:space:]]*$"); def login: (capture("^[[:space:]]*postgres(ql)?://(?<u>[^:@/?#]*)") | .u) // (capture("(^|[[:space:]])user=(?<u>[^[:space:]]+)") | .u) // .; def named(f): [$s | to_entries[] | select(.key != "scores-worker" and .key != "math-worker") | (.value.environment // {}) | f | select(blank | not)]; def named_env(f): [$s | to_entries[] | select(.key != "scores-worker") | (.value.environment // {}) | f | select(blank | not)]; def wrong($name; ok): if ok then empty else "scores-worker." + $name end; [wrong("command"; ($w.command // []) == ["polis-routing-jobs"]), wrong("POLIS_JOBS_ROUTING_WORKER"; $e.POLIS_JOBS_ROUTING_WORKER == "1"), wrong("POLIS_JOBS_ROUTING_CONVERSATIONS"; ($e.POLIS_JOBS_ROUTING_CONVERSATIONS // "") | split(",") | map(gsub("^[[:space:]]+|[[:space:]]+$"; "")) | length > 0 and length <= 1000 and all(.[]; test("^[0-9]{1,10}$") and (tonumber | . > 0 and . <= 2147483647)) and (map(tonumber) | unique | length) == length), wrong("POLIS_JOBS_ROUTING_RULES"; ($e.POLIS_JOBS_ROUTING_RULES // "") | split("\n") | map(select(blank | not) | split("\t")[0] | (try (fromjson | .rule) catch null) | type == "string") | length > 0 and all), wrong("POLIS_JOBS_ROUTING_EVERY_UPDATES"; $e.POLIS_JOBS_ROUTING_EVERY_UPDATES // "" | test("^[0-9]{1,9}$") and tonumber >= 1), wrong("POLIS_JOBS_ROUTING_MATH_ENV"; ($e.POLIS_JOBS_ROUTING_MATH_ENV | blank | not) and $e.POLIS_JOBS_ROUTING_MATH_ENV == $s["math-python"].environment.MATH_ENV and $e.POLIS_JOBS_ROUTING_MATH_ENV == $s["delphi"].environment.MATH_ENV), wrong("QUEUE_ENV"; ($e.QUEUE_ENV // "" | test("^[a-z0-9_-]{1,64}$") and (startswith("shadow-") | not)) and (named_env(.QUEUE_ENV, .POLIS_JOBS_ENV, .DELPHI_RESULT_ENV, .DELPHI_SHADOW_ENV, .DELPHI_SHADOW_GRAPH_ENV, .MATH_CAPACITY_QUEUE_ENV) | all(.[]; . != $e.QUEUE_ENV))), wrong("QUEUE_DATABASE_URL"; ($e.QUEUE_DATABASE_URL | blank | not) and (($e.QUEUE_DATABASE_URL | login) as $own | named(.DATABASE_URL, .QUEUE_DATABASE_URL, .MATH_CAPACITY_QUEUE_DSN) | all(.[]; login != $own))), wrong("POLIS_JOBS_TRANSPORT"; $e.POLIS_JOBS_TRANSPORT == "tls"), wrong("POLIS_JOBS_CA_FILE"; $e.POLIS_JOBS_CA_FILE | blank | not), wrong("POLIS_JOBS_HOST_ALLOWLIST"; ($e.POLIS_JOBS_HOST_ALLOWLIST // "" | gsub("[,[:space:]]"; "")) != ""), wrong("DATABASE_URL"; $e | has("DATABASE_URL") | not), wrong("volumes"; ($w.volumes // []) | length == 0)] | join(" ")') \
    || SCORES_WORKER_WRONG="unreadable"
  if [ -n "$SCORES_WORKER_WRONG" ]; then
    echo "The comment scores worker's composed settings cannot work ($SCORES_WORKER_WRONG); not starting it" >&2
    SCORES_WORKER_SELECTED=0
  fi
fi

# Check-only commands run on the pulled images without opening a database.
# Require the exact reply too, so an older binary cannot pass by exiting 0.
check_routing() {
  local service=$1 verdict rc=0
  # Older API binaries reject this role before binding or checking a writer.
  local -a args=(-e POLIS_API_ROLE=check-routing "$service" --check-routing-settings)
  if [ "$service" = scores-worker ]; then
    # An older job binary ignores unknown arguments. Keep it disabled and
    # pass the already checked selection to the check command only.
    args=(-e POLIS_JOBS_ROUTING_WORKER=0 "$service" polis-routing-jobs --check-routing-settings "$SCORES_WORKER_SELECTED")
  fi
  verdict=$(timeout 30 "${COMPOSE[@]}" run --rm --no-deps -T "${args[@]}" </dev/null 2>/dev/null) || rc=$?
  case "$verdict" in
    "routing settings ok") if [ "$rc" = 0 ]; then return 0; fi ;;
    "routing settings refused "*) if [[ "$verdict" =~ ^routing\ settings\ refused\ [a-z_]+$ ]]; then echo "$service: $verdict" >&2; return 1; fi ;;
  esac
  echo "Paired routing settings check failed for $service" >&2
  return 1
}
if [ "$SCORES_PAIRED" = 1 ] && [ "$SCORES_WORKER_SELECTED" = 1 ]; then
  if ! check_routing scores-worker; then SCORES_WORKER_SELECTED=0; fi
fi

if [ -f "/etc/app-info/log_group_name.txt" ]; then
  LOG_GROUP_NAME=$(cat "/etc/app-info/log_group_name.txt")
  export AWS_LOG_GROUP_NAME=$LOG_GROUP_NAME
  printf "\nAWS_LOG_GROUP_NAME=%s\n" "$LOG_GROUP_NAME" | sudo tee -a .env > /dev/null
fi

# A queue worker box (service types delphi-large and delphi-worker, written by
# the worker launch templates, cdk/workerClasses.ts) runs ONE thing: the
# polis-jobs daemon of its class, as the systemd unit polis-jobs.service that
# its user data installed (cdk/launchTemplates.ts). The deploy tags the pulled
# Delphi image (it carries the daemon) as the image that unit runs and
# restarts that unit only; it starts no compose service. The restart is queued
# (--no-block): the unit's stop drains the running job (docker stop -t 900),
# which can outlast this hook, and then starts the new image. Refuses, failing
# the deploy, when the box's class or unit is not what the service type says.
worker_daemon() {
  local want_class="$1" have_class=""
  if [ -f /etc/app-info/worker_class.txt ]; then have_class=$(cat /etc/app-info/worker_class.txt); fi
  if [ "$have_class" != "$want_class" ]; then
    echo "Error: service type '$SERVICE_FROM_FILE' runs worker class '$want_class', but /etc/app-info/worker_class.txt says '$have_class'"
    exit 1
  fi
  if [ ! -f /etc/systemd/system/polis-jobs.service ]; then
    echo "Error: service type '$SERVICE_FROM_FILE' runs the polis-jobs daemon, but /etc/systemd/system/polis-jobs.service is missing (the worker launch template installs it)"
    exit 1
  fi
  local jobs_image
  jobs_image=$(sed -n 's/^POLIS_JOBS_IMAGE=//p' /etc/app-info/polis-jobs.env 2>/dev/null | head -n 1)
  if [ -z "$jobs_image" ]; then
    echo "Error: service type '$SERVICE_FROM_FILE' runs the polis-jobs daemon, but /etc/app-info/polis-jobs.env names no POLIS_JOBS_IMAGE (the worker launch template writes it)"
    exit 1
  fi
  echo "Tagging the pulled Delphi image (it carries polis-jobs) as $jobs_image and restarting polis-jobs.service for worker class '$want_class'"
  sudo docker tag "$(image_ref delphi)" "$jobs_image"
  "${COMPOSE[@]}" down
  sudo systemctl restart --no-block polis-jobs.service
}

# The check uses the pulled digest and the same private settings as startup.
VOTE_WRITER_CHECK_SECONDS=60
vote_writer_check() {
  local pid interrupted=0 rc=0 network api_image
  local -a private_file=()
  network=$(printf '%s' "$FINAL_WEB_MODEL" | jq -er '.networks["polis-net"].name') || return 1
  api_image=$(image_ref polis-api)
  if ! printf '%s' "$FINAL_WEB_MODEL" | jq -e --arg image "$api_image" '.services["polis-api-writers"].image == $image' >/dev/null; then
    echo "RUST_API_ROUTES and POLIS_API_POST_VOTES require the pulled image; refusing service replacement" >&2
    return 1
  fi
  if [ -n "$REPORT_OVERRIDE" ]; then private_file=(-f -); fi
  private_file+=("${ROUTING_ENV[@]}")
  # A lifecycle signal can target just the hook PID. Forward it while the
  # helper is running and wait for its bounded cleanup before returning.
  trap 'interrupted=1; if [ -n "$pid" ]; then kill -TERM "$pid" 2>/dev/null || :; fi' HUP INT TERM
  printf '%s\n' "$REPORT_OVERRIDE" | sudo python3 scripts/vote-writer-probe.py \
    "$VOTE_WRITER_CHECK_SECONDS" "$api_image" "$network" /usr/local/bin/docker-compose "${private_file[@]}" &
  pid=$!
  if [ "$interrupted" = 1 ]; then kill -TERM "$pid" 2>/dev/null || :; fi
  wait "$pid" || rc=$?
  if [ "$interrupted" = 1 ]; then
    trap '' HUP INT TERM
    wait "$pid" || :
    rc=1
  fi
  trap - HUP INT TERM
  if [ "$interrupted" = 1 ]; then return 1; fi
  return "$rc"
}

# Check the same renderer and templates shipped in this revision and its nginx
# image. Only the locations stream is needed. Never write the serving includes.
candidate_routes_match() {
  printf '%s' "$FINAL_WEB_MODEL" | jq -j '
    .services["nginx-proxy"].environment |
    [(.RUST_API_ROUTES // ""), (.RUST_API_UPSTREAM // ""), (.RUST_API_WRITERS_UPSTREAM // ""), (.RUST_API_RESOLVER // ""), (.API_SERVER_PORT // ""),
     (.POLIS_API_POST_VOTES_CONVERSATIONS // ""), (.POLIS_API_POST_VOTES_IDENTITY_NO_WRITE // ""), (.POLIS_API_POST_VOTES_FIRST_CONTACT // ""), (.POLIS_API_POST_VOTES_WAIT // "")][] |
    if index("\u0000") then error("invalid environment") else ., "\u0000" end' | (
      for var in RUST_API_ROUTES RUST_API_UPSTREAM RUST_API_WRITERS_UPSTREAM RUST_API_RESOLVER API_SERVER_PORT \
        POLIS_API_POST_VOTES_CONVERSATIONS POLIS_API_POST_VOTES_IDENTITY_NO_WRITE POLIS_API_POST_VOTES_FIRST_CONTACT POLIS_API_POST_VOTES_WAIT; do
        IFS= read -r -d "" "$var" || exit 1
        export "$var"
      done
      bash -eo pipefail "$HOOK_DIR/../file-server/nginx/render-rust-api.sh" --locations |
        awk -v expected_vote="$VOTE_WRITER_COMPOSED" -v expected_comment="$COMMENT_WRITER_COMPOSED" '
          $0 == "location @polis_api_vote_write {" { found_vote=1 }
          $0 == "location @polis_api_vote_handback {" { found_handback=1 }
          $0 == "location @polis_api_comment_write {" { found_comment=1 }
          END {
            vote_ok = (expected_vote == "on") ? (found_vote && found_handback) : (!found_vote && !found_handback)
            comment_ok = ((found_comment ? "on" : "off") == expected_comment)
            exit (!vote_ok || !comment_ok)
          }' || exit 1
      if [ "$VOTE_WRITER_COMPOSED" = on ] && [ -n "$POLIS_API_POST_VOTES_CONVERSATIONS" ]; then
        bash -eo pipefail "$HOOK_DIR/../file-server/nginx/render-rust-api.sh" --upstreams |
          grep -E 'default "[0-9a-f]{64}";' >/dev/null || exit 1
      fi
    )
}
if [ "$SERVICE_FROM_FILE" == "server" ]; then
  FINAL_WEB_MODEL=$(report_compose --profile rust-api config --format json)
  VOTE_WRITER_COMPOSED=$(printf '%s' "$FINAL_WEB_MODEL" | jq -r "$VOTE_WRITER_PLAN" 2>/dev/null) || VOTE_WRITER_COMPOSED=unreadable
  if vote_writer_refused "$VOTE_WRITER_COMPOSED"; then
    exit 1
  fi
  if [ "$VOTE_WRITER_COMPOSED" != "$VOTE_WRITER_PLANNED" ]; then
    echo "The vote writer's composed settings are not the ones the env document gave; refusing service replacement" >&2
    exit 1
  fi
  # Only when the vote writer is composed on (and postVotes is selected):
  # run the candidate writer check and verify the candidate nginx renderer
  # accepts the full route selection and emits the writer location. With the
  # writer off, nginx keeps its documented fallback-to-Node behavior on
  # startup for any invalid route, upstream or resolver.
  COMMENT_WRITER_COMPOSED=$(printf '%s' "$FINAL_WEB_MODEL" | jq -r "$COMMENT_WRITER_PLAN" 2>/dev/null) || COMMENT_WRITER_COMPOSED=unreadable
  if comment_writer_refused "$COMMENT_WRITER_COMPOSED"; then
    exit 1
  fi
  if [ "$COMMENT_WRITER_COMPOSED" != "$COMMENT_WRITER_PLANNED" ]; then
    echo "The comment writer's composed settings are not the ones the env document gave; refusing service replacement" >&2
    exit 1
  fi
  if [ "$READER_MOUNT" = 1 ] && ! routing_reader_is_private; then
    # Withdraw the private inputs before starting any service.
    echo "routing settings refused web_settings_or_reader_isolation" >&2
    READER_MOUNT=0
    sudo sed -i '/^POLIS_API_ROUTING_WEIGHTS_DATABASE_URL=/d' "$REPORT_SETTINGS/routing.env"
    sudo rm -f "$REPORT_SETTINGS/routing-password"
    write_images
    FINAL_WEB_MODEL=$(report_compose --profile rust-api config --format json)
  fi
  if [ "$WEB_PAIRED" = 1 ]; then
    if [ "$NEXT_COMMENT_SELECTED" = 1 ]; then check_routing polis-api || :; fi
    if [ "$POST_VOTES_SELECTED" = 1 ]; then check_routing polis-api-writers || :; fi
  fi
  if [ "$VOTE_WRITER_COMPOSED" = on ]; then
    if ! vote_writer_check; then
      exit 1
    fi
  fi
  if [ "$VOTE_WRITER_COMPOSED" = on ] || [ "$COMMENT_WRITER_COMPOSED" = on ]; then
    if ! candidate_routes_match >/dev/null 2>&1; then
      echo "RUST_API_ROUTES failed the candidate nginx render; refusing service replacement" >&2
      exit 1
    fi
  fi
  unset FINAL_WEB_MODEL
fi

if [ "$SERVICE_FROM_FILE" == "server" ]; then
  echo "Starting the pulled 'server', 'nginx-proxy', and 'client-participation-alpha' images"
  "${COMPOSE[@]}" --profile rust-api down
  "${COMPOSE[@]}" up -d server nginx-proxy client-participation-alpha --no-build --force-recreate
  if [ "$POLIS_API_IMAGE_AVAILABLE" = 1 ] && { [ "$POLIS_API_START" = 1 ] || [ -n "$RUST_API_ROUTES_NAMED" ]; }; then
    # Only a selected route makes Rust startup a requirement of this deploy.
    if ! report_compose up -d --no-deps --no-build --force-recreate polis-api; then
      echo "polis-api start failed" >&2
      if [ -n "$RUST_API_ROUTES_NAMED" ]; then
        exit 1
      fi
      echo "No Rust route is selected; continuing the Node deployment" >&2
    fi
  fi
  # A live writer is selected (postVotes, postComments or both), so the unified
  # writers' service is required for this deploy. With both off, it stays absent.
  if [ "$WRITERS_SELECTED" = 1 ]; then
    if ! "${COMPOSE[@]}" up -d --no-deps --no-build --force-recreate polis-api-writers; then
      echo "polis-api-writers start failed" >&2
      exit 1
    fi
  fi
  # A shadow is selected (votesShadow, commentsShadow or both), so the shadow
  # service's start is a requirement of this deploy. It was removed with the
  # rust-api profile above; with neither selected, it stays removed.
  if [ "$SHADOW_SELECTED" = 1 ]; then
    if ! "${COMPOSE[@]}" up -d --no-deps --no-build --force-recreate polis-api-shadow; then
      echo "polis-api-shadow start failed" >&2
      exit 1
    fi
  fi
  # A read shadow is selected (votesReadShadow, commentsReadShadow,
  # nextCommentShadow, or more than one), so the read shadow service's start
  # is a requirement of this deploy. It was removed with the rust-api profile
  # above; with none selected, it stays removed.
  if [ "$READS_SHADOW_SELECTED" = 1 ]; then
    if ! "${COMPOSE[@]}" up -d --no-deps --no-build --force-recreate polis-api-shadow-reads; then
      echo "polis-api-shadow-reads start failed" >&2
      exit 1
    fi
  fi
elif [ "$SERVICE_FROM_FILE" == "math" ]; then
  # The Clojure math engine is retired; the Python engine (math-python) runs on
  # the Delphi role. A box still tagged `math` (the math-worker ASG until it is
  # scaled to zero) starts nothing. This branch must stay until no such box is
  # left: without it the box would fall through to the catch-all below and
  # start every service, including a second Delphi job poller.
  "${COMPOSE[@]}" down
  echo "Service type 'math' is retired (the Clojure engine was removed); starting no services on this box"
elif [ "$SERVICE_FROM_FILE" == "delphi" ]; then
  echo "Starting docker-compose up for 'delphi' and 'math-python' (math engine) services"
  # The Ollama GPU stack is optional (topic naming defaults to the Anthropic
  # Batch API). Only fetch OLLAMA_HOST if the secret exists; never fail the
  # deploy when it doesn't. Re-enable Ollama with CDK_ENABLE_OLLAMA=true +
  # LLM_PROVIDER=ollama.
  echo "Checking for optional Ollama Service URL for Delphi..."
  OLLAMA_URL=$(aws secretsmanager get-secret-value --secret-id /polis/ollama-service-url --query SecretString --output text --region us-east-1 2>/dev/null || true)

  if [ -n "$OLLAMA_URL" ]; then
    echo "Retrieved Ollama Service URL; appending OLLAMA_HOST to .env for Delphi"
    printf "\nOLLAMA_HOST=%s\n" "$OLLAMA_URL" | sudo tee -a .env > /dev/null
    echo "OLLAMA_HOST appended."
  else
    echo "No Ollama Service URL secret found (/polis/ollama-service-url); skipping OLLAMA_HOST. Delphi will use the Anthropic Batch API for topic naming."
  fi


  if [ -f "/etc/app-info/instance_size.txt" ]; then
    INSTANCE_SIZE=$(cat /etc/app-info/instance_size.txt)
    echo "Instance size detected: $INSTANCE_SIZE"

    if [ "$INSTANCE_SIZE" == "small" ]; then
      echo "Configuring delphi for small instance"
      export INSTANCE_SIZE="small"
      export DELPHI_MAX_WORKERS=3
      export DELPHI_WORKER_MEMORY="2g"
      export DELPHI_CONTAINER_MEMORY="8g"
      export DELPHI_CONTAINER_CPUS="2"
    elif [ "$INSTANCE_SIZE" == "large" ]; then
      echo "Configuring delphi for large instance"
      export INSTANCE_SIZE="large"
      export DELPHI_MAX_WORKERS=8
      export DELPHI_WORKER_MEMORY="8g"
      export DELPHI_CONTAINER_MEMORY="32g"
      export DELPHI_CONTAINER_CPUS="8"
    else
      echo "Unknown instance size: $INSTANCE_SIZE, using default configuration"
      export INSTANCE_SIZE="default"
      export DELPHI_MAX_WORKERS=2
      export DELPHI_WORKER_MEMORY="1g"
      export DELPHI_CONTAINER_MEMORY="4g"
      export DELPHI_CONTAINER_CPUS="1"
    fi

    printf "\nINSTANCE_SIZE=%s\n" "$INSTANCE_SIZE" | sudo tee -a .env > /dev/null
    printf "DELPHI_MAX_WORKERS=%s\n" "$DELPHI_MAX_WORKERS" | sudo tee -a .env > /dev/null
    printf "DELPHI_WORKER_MEMORY=%s\n" "$DELPHI_WORKER_MEMORY" | sudo tee -a .env > /dev/null
    printf "DELPHI_CONTAINER_MEMORY=%s\n" "$DELPHI_CONTAINER_MEMORY" | sudo tee -a .env > /dev/null
    printf "DELPHI_CONTAINER_CPUS=%s\n" "$DELPHI_CONTAINER_CPUS" | sudo tee -a .env > /dev/null
  else
    echo "Instance size file not found, using default configuration"
    export INSTANCE_SIZE="default"
    export DELPHI_MAX_WORKERS=2
    export DELPHI_WORKER_MEMORY="1g"
    export DELPHI_CONTAINER_MEMORY="4g"
    export DELPHI_CONTAINER_CPUS="1"

    printf "\nINSTANCE_SIZE=%s\n" "$INSTANCE_SIZE" | sudo tee -a .env > /dev/null
    printf "DELPHI_MAX_WORKERS=%s\n" "$DELPHI_MAX_WORKERS" | sudo tee -a .env > /dev/null
    printf "DELPHI_WORKER_MEMORY=%s\n" "$DELPHI_WORKER_MEMORY" | sudo tee -a .env > /dev/null
    printf "DELPHI_CONTAINER_MEMORY=%s\n" "$DELPHI_CONTAINER_MEMORY" | sudo tee -a .env > /dev/null
    printf "DELPHI_CONTAINER_CPUS=%s\n" "$DELPHI_CONTAINER_CPUS" | sudo tee -a .env > /dev/null
  fi

  # Python math poller: `math-python` is the math engine. It writes math rows
  # under its own math_env label (`python`), which the server and Delphi serve
  # (the secret's MATH_ENV=python). The retired Clojure engine's `prod` rows are
  # frozen; pointing MATH_ENV back at `prod` would serve stale math, so rolling
  # back the engine means reverting the code change. Naming a
  # profile-gated service on the `up` command line starts it without --profile
  # (Compose v2.40.0 enables named services' profiles: cmd/compose/compose.go
  # `project.WithServicesEnabled(services...)`).
  # The production env secret (polis-web-app-env-vars) must carry these four
  # lines BEFORE this deploys:
  #   MATH_PYTHON_ENV=python   (compose default is also `python`; pinned in the
  #       secret so the poller's write label does not depend on a compose default)
  #   DATABASE_SSL_MODE=require   (compose default is `disable`; the Python
  #       Postgres client rebuilds the URL from its parts and appends this mode,
  #       dropping DATABASE_URL's ?sslmode=require. The secret is shared, so the
  #       delphi service moves from `disable` to `require` too)
  #   DELPHI_POLLER_CONTAINER_MEMORY=6g   (compose default 16g; 6g fit beside
  #       Delphi's 8g DELPHI_CONTAINER_MEMORY on the old 16 GiB c7i.2xlarge. On
  #       the 64 GiB r7i.2xlarge raise it to 48g once that box is up; see
  #       cdk/README.md "Delphi small box: r7i.2xlarge")
  #   MATH_CONV_CACHE_CAP=200   (compose default is also 200; pinned because the
  #       certified bundle's cohort size is this cap plus one)
  # POLL_FROM_DAYS_AGO stays at its default of 10. MATH_POLLER_ALLOW_SERVED_ENV
  # must stay UNSET: it is the override that lets the poller write the `prod`
  # label (the retired engine's frozen rows), and the poller must never write there.
  # Singleton: every Delphi-role box (both launch templates, any ASG scale-out
  # or replacement) runs this line, so the poller admits itself: at startup it
  # takes a Postgres session-level advisory lock keyed on its math_env label
  # (pg_try_advisory_lock(hashtext('polis-math-python:' || label))) on a
  # dedicated connection named math-python:<label>@<hostname>. Other boxes'
  # pollers log `waiting for single-writer lock; holder=...` and retry every
  # 30 s, taking over only once the holder's session is gone. The holder
  # re-checks its lock about every 5 s and exits (code 3) if the check fails;
  # that interval is a scheduling target, not a wall-clock bound or a
  # publication fence. Delphi's report role on every box is unaffected. An
  # ASG max of 1 for the Delphi small group is a later belt-and-braces CDK
  # change, not needed for correctness.
  # Durable stop: remove `math-python` from DELPHI_SERVICES below and redeploy
  # (the hook removes this Compose project's containers before starting the
  # named ones). ValidateService (scripts/validate_service.sh) requires
  # exactly the services that line names, read from this file, so keep it one
  # line of plain names. The tests that pin the Delphi box's services
  # (delphi/tests/test_compose_math_env.py, test_after_install_hook.py) change
  # with it.
  # Removing only the holder's container is a FAILOVER, not a stop: a waiting
  # poller on another Delphi box takes the lock. Fleet-wide emergency stop:
  #   1. Pause anything that runs this hook: no deploy, and suspend Launch on
  #      both Delphi ASGs (AsgDelphiSmall, AsgDelphiLarge) so no new box starts
  #      a poller; list every InService instance in both groups.
  #   2. On every box, via SSM, list the math-python containers by label
  #      (docker ps -a --filter label=com.docker.compose.service=math-python).
  #      The holder is the session holding the advisory lock
  #      hashtext('polis-math-python:python') in pg_locks; its
  #      application_name is math-python:python@<short container id>. Every
  #      other math-python container is a standby. Run the SQL on a Delphi box
  #      (inside its delphi container), never from outside the VPC.
  #   3. `sudo docker rm -f` the standbys' math-python containers first, then
  #      the holder's, so nothing is admitted during the stop.
  #   4. Verify: no math-python container on any box; no holder of that lock
  #      and no session with application_name LIKE 'math-python:python@%'
  #      (not 'math-python:%', which also matches the large class's
  #      math-python:python-large@ queue child); max(modified) from math_ticks
  #      under math_env='python' unchanged between two readings.
  #   5. Make it durable (remove `math-python` from DELPHI_SERVICES and
  #      redeploy), check that deployment succeeded and was not rolled back
  #      (a rollback runs the previous revision, which starts math-python),
  #      repeat step 4, and only then resume deploys or ASG launches.
  poller_identity
  DELPHI_SERVICES=(delphi math-python)
  "${COMPOSE[@]}" down
  # With the -f files named, Compose v2.40.0's `down` leaves the containers of
  # a profile-gated service running (math-python is one), so a service taken
  # off DELPHI_SERVICES would keep running on the previous image. Remove, by
  # name, every service of this project that still has a container and is not
  # in DELPHI_SERVICES; the services in it are left to `up` exactly as before.
  # `ps -a --services` lists those containers; `rm -s -f` with no service
  # named would remove every service's, so it runs only with a name.
  DELPHI_LEFT_RUNNING=$("${COMPOSE[@]}" ps -a --services)
  DELPHI_UNNAMED=()
  for service in $DELPHI_LEFT_RUNNING; do
    case " ${DELPHI_SERVICES[*]} " in
      *" $service "*) ;;
      *) DELPHI_UNNAMED+=("$service") ;;
    esac
  done
  if [ "${#DELPHI_UNNAMED[@]}" -gt 0 ]; then
    echo "Removing containers of services this box no longer runs: ${DELPHI_UNNAMED[*]}"
    if ! "${COMPOSE[@]}" rm -s -f "${DELPHI_UNNAMED[@]}"; then
      # Compose refuses the whole list for one name this release's file does not
      # have: a service a later release added, on a rollback to this one. Remove
      # by the two labels Compose wrote on the containers, this project's name
      # and the exact service name, so nothing but the listed services'
      # containers matches. Stop each first: none is killed without its grace
      # period. Each result is read into a variable, so a command that fails
      # (and a container that still cannot be removed) ends the deploy here.
      DELPHI_PROJECT=$("${COMPOSE[@]}" config --format json | jq -r '.name // empty')
      if [ -z "$DELPHI_PROJECT" ]; then
        echo "The Compose project has no name; cannot remove these containers by label" >&2
        exit 1
      fi
      echo "Compose did not remove them; removing them by their labels (project $DELPHI_PROJECT)"
      for service in "${DELPHI_UNNAMED[@]}"; do
        DELPHI_UNNAMED_IDS=$(sudo docker ps -aq --filter "label=com.docker.compose.project=$DELPHI_PROJECT" --filter "label=com.docker.compose.service=$service")
        for id in $DELPHI_UNNAMED_IDS; do
          sudo docker stop -t 60 "$id" > /dev/null || true
          sudo docker rm -f "$id" > /dev/null
        done
      done
    fi
  fi
  "${COMPOSE[@]}" up -d "${DELPHI_SERVICES[@]}" --no-build --force-recreate
elif [ "$SERVICE_FROM_FILE" == "delphi-large" ]; then
  # The large memory class box (P-073 r2). Its worker is the polis-jobs
  # daemon run as worker class `large`, which starts `math_poller.py --job`
  # for one conversation at a time; it starts no compose service. The
  # readiness identity is written for it (the child's version-skew guard reads
  # MATH_POLLER_SOURCE_COMMIT). No Delphi job poller and no small poller run
  # here: `math-python` is the single writer of the `python` label and runs on
  # the Delphi box.
  echo "Service type 'delphi-large': no compose service to start (the large class runs as queue jobs under the polis-jobs daemon)"
  poller_identity
  worker_daemon large
elif [ "$SERVICE_FROM_FILE" == "delphi-worker" ]; then
  # A Delphi queue worker box: the polis-jobs daemon run as worker class
  # `delphi` (the Delphi stages). It starts no compose service: no Delphi job
  # poller and no math poller run here.
  echo "Service type 'delphi-worker': no compose service to start (the Delphi stages run as queue jobs under the polis-jobs daemon)"
  worker_daemon delphi
else
  echo "Error: Unknown service type: [$SERVICE_FROM_FILE]"
  exit 1
fi

# The free-only Delphi shadow, on the Delphi box only (DELPHI_SHADOW_SELECTED
# is 1 only there, and only for the exact switch line), after the Delphi
# role's own `up` above, which stays the one line that starts the services
# DELPHI_SERVICES names. The shadow's two services are never named there:
# ValidateService requires exactly the named services, so naming them would
# make a shadow that fails to start fail the deploy (and its rollback). The
# Delphi role has already removed any container of them a previous deploy
# started, as it removes every service it does not name. Optional work: its
# start failing never fails the deploy. The condition names the role as well
# (DELPHI_SHADOW_SELECTED is already 0 on every other box) so that the checks
# that read this file by role (file-server/nginx/production_upstreams.py
# among them) see a Delphi-only block, not a start on the web boxes.
# The derived topic map worker, likewise optional and Delphi-only, starts
# before the scheduler, so a map job asked for is one a worker runs.
if [ "$SERVICE_FROM_FILE" == "delphi" ] && [ "$DELPHI_DERIVED_WORKER_SELECTED" = 1 ]; then
  echo "POLIS_JOBS_DERIVED_WORKER=1: starting the derived topic map worker (delphi-derived-worker)"
  if ! report_compose up -d delphi-derived-worker --no-build --force-recreate; then
    echo "The derived topic map worker did not start; the deploy continues without it" >&2
    DELPHI_DERIVED_WORKER_SELECTED=0
  fi
fi
# The scheduler asks for derived map jobs only when a worker will run them:
# with the backfill on and no worker started on this deploy (its line off, or
# refused above), one more Compose file composes the scheduler's admission
# switch 0, so the backfill reads and asks for nothing, and one line says so.
if [ "$DELPHI_DERIVED_BACKFILL_SELECTED" = 1 ]; then
  DELPHI_SHADOW_COMPOSE+=(-f docker-compose.derived.yml)
  if [ "$DELPHI_DERIVED_WORKER_SELECTED" != 1 ]; then
    printf 'services:\n  delphi-shadow-scheduler:\n    environment:\n      - POLIS_JOBS_DERIVED_ADMISSION=0\n' | sudo tee docker-compose.derived-admission-off.yml > /dev/null
    DELPHI_SHADOW_COMPOSE+=(-f docker-compose.derived-admission-off.yml)
    echo "DELPHI_SHADOW_DERIVED_BACKFILL=1 with no derived topic map worker started: the scheduler starts with POLIS_JOBS_DERIVED_ADMISSION=0, so it asks for no map job that nothing would run" >&2
  fi
fi

if [ "$SERVICE_FROM_FILE" == "delphi" ] && [ "$DELPHI_SHADOW_SELECTED" = 1 ]; then
  echo "DELPHI_SHADOW_ENABLED=1: starting the free-only Delphi shadow (delphi-shadow, delphi-shadow-scheduler)"
  if [ "$DELPHI_SHADOW_GRAPH_SELECTED" = 1 ]; then
    "${COMPOSE[@]}" up -d delphi-shadow-graph --no-build --force-recreate \
      || echo "The graph shadow did not start; recovery remains pending" >&2
  fi
  "${DELPHI_SHADOW_COMPOSE[@]}" up -d delphi-shadow delphi-shadow-scheduler --no-build --force-recreate \
    || echo "The Delphi shadow did not start; the deploy continues without it" >&2
fi

# The math worker and the comment scores worker, likewise optional and
# Delphi-only, and each without the other. The Delphi role has already removed
# any container of either a previous deploy started, so an old worker never runs
# beside its new one (two builds of the comment scores worker side by side would
# do each other's work again). `up -d` returns before the worker has
# checked its settings and its login. A refusal there ends its process, which
# Docker starts again, at most about once a minute; a database it cannot reach
# or log in to leaves it running and trying again. So a few seconds later this
# looks at the container, and for the worker's own line that it started
# (written once it has logged in; both programs run one loop, which writes it),
# and says in the deploy log whether it is up. It never fails the deploy.
start_jobs_worker() { # its name in the deploy log, its service, its switch
  local name=$1 service=$2 switch=$3 id state lines
  echo "$switch=1: starting the $name ($service)"
  if "${COMPOSE[@]}" up -d "$service" --no-build --force-recreate; then
    sleep 10
    id=$("${COMPOSE[@]}" ps -a -q "$service") || id=""
    state=$(sudo docker inspect --format '{{.State.Status}}, {{.RestartCount}} restarts, last exit code {{.State.ExitCode}}' "${id:-$service}" 2>/dev/null) || state="its container cannot be read"
    if [ "$state" = "running, 0 restarts, last exit code 0" ]; then
      lines=$(sudo docker logs "$id" 2>&1) || lines=""
      case "$lines" in
        *"polis_jobs math started "*) echo "The $name is up 10 seconds after its start, logged in to its database" ;;
        *) echo "The $name is running 10 seconds after its start but has not logged in to its database; it keeps trying, and its own log line says why; the deploy continues" >&2 ;;
      esac
    else
      echo "The $name is not up 10 seconds after its start ($state); its own log line says why (exit 2: a setting or the login is refused; 3: the database lacks its tables); Docker keeps restarting it, at most about once a minute; the deploy continues" >&2
    fi
  else
    echo "The $name did not start; the deploy continues without it" >&2
  fi
}
if [ "$SERVICE_FROM_FILE" == "delphi" ] && [ "$MATH_WORKER_SELECTED" = 1 ]; then
  start_jobs_worker "math worker" math-worker POLIS_JOBS_MATH_WORKER
fi
if [ "$SERVICE_FROM_FILE" == "delphi" ] && [ "$SCORES_WORKER_SELECTED" = 1 ]; then
  start_jobs_worker "comment scores worker" scores-worker POLIS_JOBS_ROUTING_WORKER
fi

# Free the disk the previous deployment's images held, now replaced. Only the
# digests the previous manifest named, never forced: an image a container still
# uses (a polis-jobs drain in progress) stays.
if [ -f /opt/polis/deployed-images.txt ]; then
  for ref in $(sed -n 's/^[a-z-]*=\(.*@sha256:[0-9a-f]*\)$/\1/p' /opt/polis/deployed-images.txt); do
    grep -qF "=$ref" "$DEPLOY_IMAGES" || sudo docker image rm "$ref" > /dev/null 2>&1 || true
  done
fi
sudo cp "$DEPLOY_IMAGES" /opt/polis/deployed-images.txt
