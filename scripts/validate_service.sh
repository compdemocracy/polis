#!/bin/bash
set -euo pipefail
HOOK_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd /opt/polis/polis
role=$(cat /etc/app-info/service_type.txt)
compose() { sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml "$@"; }
# Report each live service once, independently of deployment readiness.
routing_report() {
  local service=$1 answer status=0
  local -a command=(sudo /usr/local/bin/docker-compose -f docker-compose.yml -f docker-compose.images.yml)
  if [ "$service" = scores-worker ]; then
    # Bound config and exec together. Old binaries ignore the check
    # argument, so keep the worker disabled in the check process.
    command=(bash -eo pipefail -c '
      selected=$("$@" --profile scores-worker config --format json |
        jq -r ".services[\"scores-worker\"].environment.POLIS_JOBS_ROUTING_RULES // \"\" | contains(\"divisive-gic\") or contains(\"stored-weights\")")
      if [ "$selected" = false ]; then echo off; exit 0; fi
      [ "$selected" = true ] || exit 1
      exec "$@" exec -T -e POLIS_JOBS_ROUTING_WORKER=0 scores-worker polis-routing-jobs --check-routing-settings 1
    ' bash "${command[@]}")
  else
    command+=(exec -T -e POLIS_API_ROLE=check-routing "$service" /usr/local/bin/polis-api --check-routing-settings)
  fi
  answer=$(timeout -k 5 10 "${command[@]}" </dev/null 2>/dev/null) || status=$?
  if [ "$status" = 0 ] && [ "$service" = scores-worker ] && [ "$answer" = off ]; then return 0; fi
  # A worker can exit nonzero with a named refusal. Never accept a partial
  # answer from a timeout, or an ok line from a failed command.
  if [[ "$status" = 0 && "$answer" = "routing settings ok" ]] ||
     [[ ( "$status" = 0 || ( "$service" = scores-worker && "$status" = 2 ) ) &&
        "$answer" =~ ^routing\ settings\ refused\ [a-z_]+$ ]]; then
    echo "$service: $answer"
  else
    echo "$service: routing settings refused check_unavailable"
  fi
}
routing_validation() {
  if [ "$role" = delphi ]; then
    if grep -qx 'POLIS_JOBS_ROUTING_WORKER=1' .env 2>/dev/null; then
      routing_report scores-worker
    fi
  elif [ "$role" = server ]; then
    local setting='^[[:space:]]*(export[[:space:]]+)?'
    local requested='(_RULE|_CONVERSATIONS)?[[:space:]]*=[[:space:]]*[^0[:space:]]'
    local rule='[[:space:]]*=.*'
    # A stored vote rule never selects a GET check, even if the job differs.
    if grep -Eq "${setting}POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE${rule}stored-weights" .env 2>/dev/null ||
       { grep -Eq "${setting}POLIS_JOBS_ROUTING_RULES${rule}stored-weights" .env 2>/dev/null &&
         grep -Eq "${setting}POLIS_API_POST_VOTES_STORED_WEIGHTS${requested}" .env; }; then
      if [ "$POST_VOTES_SELECTED" = 1 ]; then routing_report polis-api-writers; fi
    elif grep -Eq "${setting}POLIS_API_(POST_VOTES|NEXT_COMMENT)_STORED_WEIGHTS${requested}" .env 2>/dev/null &&
         grep -Eq "${setting}(POLIS_JOBS_ROUTING_RULES|POLIS_API_(POST_VOTES|NEXT_COMMENT)_STORED_WEIGHTS_RULE)${rule}divisive-gic" .env; then
      if [ "$POST_VOTES_SELECTED" = 1 ]; then routing_report polis-api-writers; fi
      if [ "$NEXT_COMMENT_SELECTED" = 1 ]; then routing_report polis-api; fi
    fi
  fi
}
# The Delphi box must run exactly the services that the deploy hook beside this
# script names in its one DELPHI_SERVICES line, so a service taken off that
# line (the math engine's durable stop) is not required here.
DELPHI_SERVICES=""
if [ "$role" = delphi ]; then
  DELPHI_SERVICES_LINES=$(grep -c '^  DELPHI_SERVICES=' "$HOOK_DIR/after_install.sh" || true)
  DELPHI_SERVICES=$(sed -n 's/^  DELPHI_SERVICES=(\([a-z0-9 -]*\))$/\1/p' "$HOOK_DIR/after_install.sh")
  if [ "$DELPHI_SERVICES_LINES" != 1 ] || [ -z "${DELPHI_SERVICES// /}" ]; then
    echo "The deploy hook must name the Delphi box's services in exactly one DELPHI_SERVICES=(...) line" >&2
    exit 1
  fi
fi
# Resolve once. An invalid start setting fails before polling; config is never logged.
POLIS_API_HEALTH_REQUIRED=0
POLIS_API_HEALTH_CHECK=0
RUST_API_ROUTES=""
if [ "$role" = server ]; then
  POLIS_API_START=$(compose --profile rust-api config --format json | jq -r '.services["polis-api"].environment.POLIS_API_START // "0"')
  RUST_API_ROUTES=$(compose --profile rust-api config --format json | jq -r '.services["nginx-proxy"].environment.RUST_API_ROUTES // ""')
  case "$POLIS_API_START" in 0|1) ;; *) echo "Invalid POLIS_API_START" >&2; exit 1 ;; esac
  if [ "$POLIS_API_START" = 1 ] || [ -n "$(printf '%s' "$RUST_API_ROUTES" | tr -d ', \t\n')" ]; then
    POLIS_API_HEALTH_CHECK=1
  fi
  # A warm, unrouted process is observed without making Node deployment fail.
  if [ -n "$(printf '%s' "$RUST_API_ROUTES" | tr -d ', \t\n')" ]; then
    POLIS_API_HEALTH_REQUIRED=1
  fi
fi
# votesShadow: the vote writer's shadow, its own service. commentsShadow: the
# comment shadow, in the same service, which runs when either is selected.
# Split as nginx's renderer splits the list. Each is refused together with
# the route that writes what it observes.
SHADOW_SELECTED=0
VOTES_SHADOW_SELECTED=0
COMMENTS_SHADOW_SELECTED=0
POST_VOTES_SELECTED=0
POST_COMMENTS_SELECTED=0
WRITERS_SELECTED=0
# The read shadows: votesReadShadow, commentsReadShadow and nextCommentShadow,
# in a service of their own (polis-api-shadow-reads), which runs when any of
# them is selected. Each is refused together with the read route that has
# Rust answer that read.
READS_SHADOW_SELECTED=0
VOTES_READ_SHADOW_SELECTED=0
COMMENTS_READ_SHADOW_SELECTED=0
NEXT_COMMENT_SHADOW_SELECTED=0
VOTES_READ_SELECTED=0
COMMENT_READS_SELECTED=0
NEXT_COMMENT_SELECTED=0
set -f
for route in $(printf '%s' "$RUST_API_ROUTES" | tr ',' ' '); do
  case "$route" in
    votesShadow) VOTES_SHADOW_SELECTED=1; SHADOW_SELECTED=1 ;;
    commentsShadow) COMMENTS_SHADOW_SELECTED=1; SHADOW_SELECTED=1 ;;
    votesReadShadow) VOTES_READ_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
    commentsReadShadow) COMMENTS_READ_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
    nextCommentShadow) NEXT_COMMENT_SHADOW_SELECTED=1; READS_SHADOW_SELECTED=1 ;;
    postVotes) POST_VOTES_SELECTED=1; WRITERS_SELECTED=1 ;;
    postComments) POST_COMMENTS_SELECTED=1; WRITERS_SELECTED=1 ;;
    votesRead) VOTES_READ_SELECTED=1 ;;
    comments) COMMENT_READS_SELECTED=1 ;;
    nextComment) NEXT_COMMENT_SELECTED=1 ;;
  esac
done
set +f
if [ "$VOTES_SHADOW_SELECTED" = 1 ] && [ "$POST_VOTES_SELECTED" = 1 ]; then
  echo "votesShadow and postVotes cannot be selected together" >&2
  exit 1
fi
if [ "$COMMENTS_SHADOW_SELECTED" = 1 ] && [ "$POST_COMMENTS_SELECTED" = 1 ]; then
  echo "commentsShadow and postComments cannot be selected together" >&2
  exit 1
fi
if [ "$VOTES_READ_SHADOW_SELECTED" = 1 ] && [ "$VOTES_READ_SELECTED" = 1 ]; then
  echo "votesReadShadow and votesRead cannot be selected together" >&2
  exit 1
fi
if [ "$COMMENTS_READ_SHADOW_SELECTED" = 1 ] && [ "$COMMENT_READS_SELECTED" = 1 ]; then
  echo "commentsReadShadow and comments cannot be selected together" >&2
  exit 1
fi
if [ "$NEXT_COMMENT_SHADOW_SELECTED" = 1 ] && [ "$NEXT_COMMENT_SELECTED" = 1 ]; then
  echo "nextCommentShadow and nextComment cannot be selected together" >&2
  exit 1
fi
# With postVotes selected: what the box's settings ask of the vote writer, read
# from Compose as POLIS_API_START is above, by the rules the writer reads them
# with at startup (queue-rs/polis-api/src/post_votes.rs, configure; the deploy
# hook's VOTE_WRITER_PLAN): POLIS_API_POST_VOTES at exactly 1; its three
# further switches each unset, empty, 0 or 1, first contact only with
# identity; and its conversation list unset or empty (none), or codes of 1 to
# 100 ASCII letters and digits separated by commas, each named once. A value
# outside those rules refuses validation, naming the setting, and is never
# read as off. Never a code: only the switches, the list's mode and its count
# leave jq, and nothing here is logged. The writer's /health must say the
# same, and that its startup check passed; and the running container's own
# list must be the same set of codes (polis_api_list_as_asked). Not selected,
# nothing is read and nothing more is passed to the health check.
# shellcheck disable=SC2016
VOTE_WRITER_CODES='
  def code: length >= 1 and length <= 100
    and (explode | all(.[]; (. >= 48 and . <= 57) or (. >= 65 and . <= 90) or (. >= 97 and . <= 122)));
  def codes: if . == null or . == "" then []
    else split(",") as $c | if all($c[]; code) and ($c | unique | length) == ($c | length) then $c | sort else null end end;'
POST_VOTES_EXPECTED=""
if [ "$POST_VOTES_SELECTED" = 1 ]; then
  POST_VOTES_EXPECTED=$(compose --profile rust-api config --format json | jq -r "$VOTE_WRITER_CODES"'
    def switch: if . == null or . == "" or . == "0" then false elif . == "1" then true else null end;
    def ratio_check:
      if type != "string" or . == "" then null
      elif . == "0" then false
      else
        # Normalize a complete decimal for jq versions requiring JSON number syntax.
        (capture("\\A[ \t-\r]*(?<sign>[+-]?)(?=[0-9]|\\.[0-9])0*(?<whole>[0-9]*)(?:\\.(?<part>[0-9]*))?(?<exp>[eE][+-]?[0-9]+)?[ \t-\r]*\\z") // null) as $m
        | if $m == null then null else
            (if $m.sign == "-" then "-" else "" end)
            + (if $m.whole == "" then "0" else $m.whole end)
            + "." + ($m.part // "") + "0" + ($m.exp // "")
            | try (tonumber + 0) catch null
          end
        | if . != null and isfinite and . >= 0 and . <= 1 then true else null end
      end;
    .services["polis-api-writers"].environment as $e
    | (.services.server?.environment? // null) as $srv
    | ($e.POLIS_API_POST_VOTES_CONVERSATIONS | codes) as $list
    | ($e.POLIS_API_POST_VOTES_IDENTITY_NO_WRITE | switch) as $identity
    | ($e.POLIS_API_POST_VOTES_FIRST_CONTACT | switch) as $first
    | ($e.POLIS_API_POST_VOTES_WAIT | switch) as $wait
    | ($e.TOPICAL_COMMENT_RATIO | ratio_check) as $topics
    | if $e.POLIS_API_POST_VOTES != "1" then "refused POLIS_API_POST_VOTES"
      elif $identity == null then "refused POLIS_API_POST_VOTES_IDENTITY_NO_WRITE"
      elif $first == null or ($first and ($identity | not)) then "refused POLIS_API_POST_VOTES_FIRST_CONTACT"
      elif $wait == null then "refused POLIS_API_POST_VOTES_WAIT"
      elif $list == null then "refused POLIS_API_POST_VOTES_CONVERSATIONS"
      elif $topics == null or $srv.TOPICAL_COMMENT_RATIO != $e.TOPICAL_COMMENT_RATIO then "refused TOPICAL_COMMENT_RATIO"
      else {identityNoWrite: $identity, firstContact: $first, wait: $wait,
            handBackTopicSelections: $topics,
            conversations: (if $list == [] then {mode: "none", count: 0}
              else {mode: "list", count: ($list | length)} end)} | tojson end' 2>/dev/null) || POST_VOTES_EXPECTED=""
  case "$POST_VOTES_EXPECTED" in
    "{"*) ;;
    "refused POLIS_API_"*|"refused TOPICAL_COMMENT_RATIO")
      echo "The vote writer's requested setting ${POST_VOTES_EXPECTED#refused } is malformed or lacks what it requires" >&2
      exit 1 ;;
    *) echo "The vote writer's requested settings could not be read" >&2; exit 1 ;;
  esac
fi
ready_container_ids() {
  local ids id state
  ids=$(compose ps -q "$1") || return 1
  [ -n "$ids" ] || return 1
  for id in $ids; do
    state=$(sudo docker inspect --format '{{.State.Status}} {{.State.Restarting}} {{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' "$id") || return 1
    case "$state" in 'running false healthy'|'running false none') ;; *) return 1 ;; esac
  done
  printf '%s\n' "$ids"
}
containers_ready() {
  local service
  for service in "$@"; do
    ready_container_ids "$service" > /dev/null || return 1
  done
}
# The running main container's conversation list, from the environment it was
# created with (docker inspect's Config.Env, fixed for the container's life),
# must be exactly the set of codes the box's settings ask for now, read by the
# writer's rules (VOTE_WRITER_CODES): order aside, nothing added, removed or
# respelled, and neither side malformed. Both reach one jq on its standard
# input, never as arguments, and jq answers only true or false, which is not
# printed: no code, and nothing computed from the list, leaves it. The
# container is the one polis-api container, whose /health has just matched
# this revision, and it must still be the one afterwards.
writers_list_as_asked() {
  local id after
  id=$(ready_container_ids polis-api-writers) || return 1
  case "$id" in ""|*$'\n'*) return 1 ;; esac
  { compose --profile rust-api config --format json &&
    sudo docker inspect --format '{{json .Config.Env}}' "$id"; } |
    jq -se "$VOTE_WRITER_CODES"'
      "POLIS_API_POST_VOTES_CONVERSATIONS=" as $name
      | (.[0].services["polis-api-writers"].environment.POLIS_API_POST_VOTES_CONVERSATIONS | codes) as $asked
      | ([(.[1] // [])[] | select(startswith($name)) | .[($name | length):]] | last | codes) as $running
      | $asked != null and $running != null and $asked == $running' > /dev/null 2>&1 || return 1
  after=$(ready_container_ids polis-api-writers) || return 1
  [ "$after" = "$id" ]
}
# The running nginx-proxy container's vote classification settings (conversation
# list and the three writer sub-switches) must match what Compose asks of
# polis-api-writers, so classify digests agree and listed votes are never
# silently dropped to Node. Neither list leaves jq.
proxy_vote_settings_as_asked() {
  local id after
  id=$(ready_container_ids nginx-proxy) || return 1
  case "$id" in ""|*$'\n'*) return 1 ;; esac
  { compose --profile rust-api config --format json &&
    sudo docker inspect --format '{{json .Config.Env}}' "$id"; } |
    jq -se "$VOTE_WRITER_CODES"'
      def envval($list; $k):
        ([$list[]? | select(startswith($k + "=")) | .[($k | length) + 1:]] | last);
      def flag:
        if . == null or . == "" or . == "0" then false
        elif . == "1" then true
        else null end;
      (.[0].services["polis-api-writers"].environment // {}) as $asked
      | (.[1] // []) as $proxy
      | ($asked.POLIS_API_POST_VOTES_CONVERSATIONS | codes) as $asked_codes
      | (envval($proxy; "POLIS_API_POST_VOTES_CONVERSATIONS") | codes) as $proxy_codes
      | $asked_codes != null and $proxy_codes != null and $asked_codes == $proxy_codes
      and (["POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "POLIS_API_POST_VOTES_FIRST_CONTACT", "POLIS_API_POST_VOTES_WAIT"]
           | all(. as $k | ($asked[$k] | flag) as $a | (envval($proxy; $k) | flag) as $p | $a != null and $p != null and $a == $p))' > /dev/null 2>&1 || return 1
  after=$(ready_container_ids nginx-proxy) || return 1
  [ "$after" = "$id" ]
}
polis_api_ready() {
    if ! containers_ready polis-api; then
      echo "polis-api health failed (container absent, stopped or restarting)" >&2
      return 1
    fi
    if ! compose exec -T server node -e '
      const expected = process.argv[1];
      fetch("http://polis-api:5100/health", {signal: AbortSignal.timeout(4000)})
        .then(async r => {
          const h = await r.json(), p = h.pools?.common;
          const routes = value => value.split(/[, \t\n]+/).filter(Boolean).sort().join(",");
          const selected = routes(expected).split(",");
          // Each nginx route name in RUST_API_ROUTES, and the one polis-api
          // switch that answers it, written as /health lists it in
          // routing.enabledSwitches (every switch at exactly 1). A selected
          // name needs its switch at 1, and a switch at 1 needs its name
          // selected. Names with no switch (pca2, the shadows) have no line.
          // A switch whose route has no name here is refused at 1, because
          // nginx would send it nothing: the treevite writes and login codes,
          // the treevite wave writes, the topic selection writes, and the
          // moderation and participant comment lists. delphiNarrativeKeys is
          // the name the settings script gives the narrative key routes; the
          // renderer refuses it until nginx has a selector by that name.
          const switchFor = new Map([
            ["adminPage", "POLIS_API_ADMIN_PAGE_READS"],
            ["allConversations", "POLIS_API_ALL_CONVERSATIONS_READS"],
            ["bid", "POLIS_API_BID_READS"],
            ["bidToPid", "POLIS_API_BID_TO_PID_READS"],
            ["collectiveStatement", "POLIS_API_COLLECTIVE_STATEMENT_READS"],
            ["comments", "POLIS_API_COMMENT_READS"],
            ["contexts", "POLIS_API_CONTEXTS_READS"],
            ["conversationPage", "POLIS_API_CONVERSATION_PAGE_READS"],
            ["conversationPreload", "POLIS_API_CONVERSATION_PRELOAD_READS"],
            ["conversationStats", "POLIS_API_CONVERSATION_STATS_READS"],
            ["delphiEntitlements", "POLIS_API_DELPHI_ENTITLEMENT_WRITES"],
            ["delphiLogs", "POLIS_API_DELPHI_LOGS_READS"],
            ["delphiNarrativeKeys", "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES"],
            ["delphiRead", "POLIS_API_DELPHI_READS"],
            ["delphiReports", "POLIS_API_DELPHI_REPORTS_READS"],
            ["delphiResult", "POLIS_API_DELPHI_RESULT_READS"],
            ["delphiRun", "POLIS_API_DELPHI_RUN_READS"],
            ["delphiTopicMap", "POLIS_API_DELPHI_TOPIC_MAP_READS"],
            ["delphiTopicReport", "POLIS_API_DELPHI_TOPIC_REPORT_READS"],
            ["delphiBlocs", "POLIS_API_DELPHI_BLOCS_READS"],
            ["delphiVisualizations", "POLIS_API_DELPHI_VISUALIZATIONS_READS"],
            ["domainWhitelist", "POLIS_API_DOMAIN_WHITELIST_READS"],
            ["einvitesRead", "POLIS_API_EINVITES_READ_READS"],
            ["integratePage", "POLIS_API_INTEGRATE_PAGE_READS"],
            ["legacyConversations", "POLIS_API_LEGACY_CONVERSATIONS_READS"],
            ["locations", "POLIS_API_LOCATIONS_READS"],
            ["metadataAnswers", "POLIS_API_METADATA_ANSWERS_READS"],
            ["metadataChoices", "POLIS_API_METADATA_CHOICES_READS"],
            ["metadataQuery", "POLIS_API_METADATA_QUERY_READS"],
            ["metadataQuestions", "POLIS_API_METADATA_QUESTIONS_READS"],
            ["metadataRead", "POLIS_API_METADATA_READS"],
            ["myInvitesCsv", "POLIS_API_MY_INVITES_CSV_READS"],
            ["nextComment", "POLIS_API_NEXT_COMMENT_READS"],
            ["opsCatchall", "POLIS_API_OPS_CATCHALL_READS"],
            ["opsPage", "POLIS_API_OPS_PAGE_READS"],
            ["opsWhoami", "POLIS_API_OPS_WHOAMI_READS"],
            ["owner-conversations", "POLIS_API_OWNER_LIST"],
            ["participantsRead", "POLIS_API_PARTICIPANTS_READS"],
            ["participationRead", "POLIS_API_PARTICIPATION_READS"],
            ["perfStats", "POLIS_API_PERF_STATS_READS"],
            ["ptptois", "POLIS_API_PTPTOIS_READS"],
            ["recentActivity", "POLIS_API_RECENT_ACTIVITY_READS"],
            ["recentStarted", "POLIS_API_RECENT_STARTED_READS"],
            ["reportComments", "POLIS_API_REPORT_COMMENTS_READS"],
            ["reportExportPg", "POLIS_API_REPORT_EXPORT_READS"],
            ["reportsRead", "POLIS_API_REPORTS_READ_READS"],
            ["robots", "POLIS_API_ROBOTS_READS"],
            ["statementImportance", "POLIS_API_STATEMENT_IMPORTANCE_READS"],
            ["testConnection", "POLIS_API_CONNECTION_READS"],
            ["testDatabase", "POLIS_API_DATABASE_READS"],
            ["topicPrioritize", "POLIS_API_TOPIC_PRIORITIZE_READS"],
            ["topicSelections", "POLIS_API_TOPIC_SELECTIONS_READS"],
            ["topicStats", "POLIS_API_TOPIC_STATS_READS"],
            ["treeviteCsv", "POLIS_API_TREEVITE_CSV_READS"],
            ["treeviteInvites", "POLIS_API_TREEVITE_INVITES_READS"],
            ["treeviteMe", "POLIS_API_TREEVITE_ME_READS"],
            ["treeviteMyInvites", "POLIS_API_TREEVITE_MY_INVITES_READS"],
            ["treeviteWaves", "POLIS_API_TREEVITE_WAVES_READS"],
            ["version", "POLIS_API_VERSION_READS"],
            ["votesFamous", "POLIS_API_VOTES_FAMOUS_READS"],
            ["votesRead", "POLIS_API_VOTES_READS"],
            ["xidReport", "POLIS_API_XID_REPORT_READS"]
          ]);
          const expectedSwitches = [...new Set(selected.filter(name => switchFor.has(name))
            .map(name => switchFor.get(name)))].sort().join(",");
          // Two switches modify handlers rather than select a route, and are
          // optional. Derived reads modify the topic map handler, so only with
          // delphiTopicMap selected. Participant reads load the participant
          // token verifier that the handlers share: the participation reads
          // (the comment list, the next comment, the votes read) and also
          // routes that may already be served, such as pca2 and the moderator
          // check of the topic map. So they are accepted at any selection, but
          // only when /health says the participant keys are loaded.
          const optional = key =>
            (key === "POLIS_API_DELPHI_TOPIC_MAP_DERIVED_READS" && selected.includes("delphiTopicMap")) ||
            (key === "POLIS_API_PARTICIPANT_READS" && h.participantKeysLoaded === true);
          const enabledSwitches = (h.routing?.enabledSwitches ?? ["!"]).filter(key => !optional(key));
          // The vote writer reports itself enabled, with its counters, exactly
          // when its route is selected. Selected, it must also report what the
          // settings of this box ask of it (the fourth argument, from Compose):
          // its three further switches, the mode of its conversation list (none
          // or a list) and its count; and that its startup check passed.
          // Live writers run in polis-api-writers, never in polis-api.
          const writerReady = h.postVotes?.enabled !== true;
          const commentsReady = h.postComments?.enabled !== true;
          if (r.status !== 200 || h.status !== "ok" || h.mathEnv !== "python" ||
              routes(h.routing?.configuredRoutes ?? "!") !== routes(expected) ||
              routes(enabledSwitches.join(",")) !==
                expectedSwitches || !writerReady || !commentsReady ||
              !p?.readOnly || !p.reachable || p.limit !== 8 ||
              p.acquireTimeoutMs !== 2000 || p.statementTimeoutMs !== 3000 ||
              p.maxLifetimeMs !== 300000 || h.version !== process.argv[3] || !h.commit ||
              h.commit !== process.argv[2]) throw Error("Rust health check failed");
          if (routes(expected).split(",").includes("version")) {
            const port = process.env.API_SERVER_PORT || process.env.PORT || "5000";
            const replies = await Promise.all([
              "http://polis-api:5100/api/v3/version",
              "http://127.0.0.1:" + port + "/api/v3/version"
            ].map(async url => {
              const response = await fetch(url, {headers: {"X-Forwarded-Proto": "https"}, signal: AbortSignal.timeout(4000)});
              if (response.status !== 200 || response.headers.get("cache-control") !== "no-store")
                throw Error("Version route health check failed");
              return response.text();
            }));
            if (replies[0] !== replies[1]) throw Error("Version identity mismatch");
          }
        }).then(() => process.exit(0)).catch(() => process.exit(1));
    ' "$RUST_API_ROUTES" "$(sed -n 's/^revision=//p' /opt/polis/deployed-images.txt)" "$(cat VERSION)"; then
      echo "polis-api health failed (HTTP, database or expected configuration check)" >&2
      return 1
    fi
    echo "polis-api health ok"
}
# The unified writers' service /health (polis-api-writers:5103): checks
# postVotes and postComments switches, counters, pool limit=1, and when
# postVotes is selected, its startup check and conversation list.
writers_ready() {
    if ! containers_ready polis-api-writers; then
      echo "polis-api-writers health failed (container absent, stopped or restarting)" >&2
      return 1
    fi
    if ! compose exec -T server node -e '
      const expected = process.argv[1];
      fetch("http://polis-api-writers:5103/health", {signal: AbortSignal.timeout(4000)})
        .then(async r => {
          const h = await r.json(), p = h.pools?.common;
          const routes = value => value.split(/[, \t\n]+/).filter(Boolean).sort().join(",");
          const selected = routes(expected).split(",");
          const switchFor = new Map([
            ["postComments", "POLIS_API_POST_COMMENTS"],
            ["postVotes", "POLIS_API_POST_VOTES"]
          ]);
          const expectedSwitches = [...new Set(selected.filter(name => switchFor.has(name))
            .map(name => switchFor.get(name)))].sort().join(",");
          const optional = key =>
            key === "POLIS_API_PARTICIPANT_READS" && h.participantKeysLoaded === true;
          const enabledSwitches = (h.routing?.enabledSwitches ?? ["!"]).filter(key => !optional(key));
          const writer = h.postVotes;
          const asked = selected.includes("postVotes") ? JSON.parse(process.argv[4]) : null;
          if (asked && writer?.handBackTopicSelections !== asked.handBackTopicSelections)
            console.error("polis-api-writers health mismatch for TOPICAL_COMMENT_RATIO");
          const writerAsAsked = w => w?.startupCheck === "passed" &&
            ["identityNoWrite", "firstContact", "wait"].every(key =>
              typeof asked[key] === "boolean" && w.switches?.[key] === asked[key]) &&
            typeof asked.handBackTopicSelections === "boolean" &&
            w.handBackTopicSelections === asked.handBackTopicSelections &&
            typeof asked.conversations?.mode === "string" &&
            w.conversations?.mode === asked.conversations.mode &&
            ["none", "list"].includes(asked.conversations.mode) &&
            Number.isSafeInteger(asked.conversations.count) &&
            w.conversations.count === asked.conversations.count;
          const writerReady = selected.includes("postVotes") ?
            writer?.enabled === true && ["served", "handedBack",
              "classifyYes", "classifyFallback", "classifyRefused401", "classifyShed",
              "durableAcceptedWithDegradedFollowOn", "unknown", "writerAcquireAlarmHits",
              "inFlight", "notificationsInFlight", "notificationDropped"]
              .every(key => Number.isSafeInteger(writer[key]) && writer[key] >= 0) &&
              writerAsAsked(writer) :
            writer?.enabled !== true;
          const comments = h.postComments;
          const commentsReady = selected.includes("postComments") ?
            comments?.enabled === true && ["served", "handedBack"]
              .every(key => Number.isSafeInteger(comments[key]) && comments[key] >= 0) :
            comments?.enabled !== true;
          if (r.status !== 200 || h.status !== "ok" || h.mathEnv !== "python" ||
              routes(h.routing?.configuredRoutes ?? "!") !== routes(expected) ||
              routes(enabledSwitches.join(",")) !== expectedSwitches ||
              !writerReady || !commentsReady ||
              !p?.readOnly || !p.reachable || p.limit !== 1 ||
              p.acquireTimeoutMs !== 2000 || p.statementTimeoutMs !== 3000 ||
              p.maxLifetimeMs !== 300000 || h.version !== process.argv[3] || !h.commit ||
              h.commit !== process.argv[2]) throw Error("Writers health check failed");
        }).then(() => process.exit(0)).catch(() => process.exit(1));
    ' "$RUST_API_ROUTES" "$(sed -n 's/^revision=//p' /opt/polis/deployed-images.txt)" "$(cat VERSION)" ${POST_VOTES_EXPECTED:+"$POST_VOTES_EXPECTED"}; then
      echo "polis-api-writers health failed (HTTP, database or expected configuration check)" >&2
      return 1
    fi
    if [ -n "$POST_VOTES_EXPECTED" ] && ! writers_list_as_asked; then
      echo "polis-api-writers health failed (POLIS_API_POST_VOTES_CONVERSATIONS is not the list the running vote writer started with)" >&2
      return 1
    fi
    if [ -n "$POST_VOTES_EXPECTED" ] && ! proxy_vote_settings_as_asked; then
      echo "nginx-proxy vote settings failed (POLIS_API_POST_VOTES_* on nginx-proxy do not match polis-api-writers)" >&2
      return 1
    fi
    echo "polis-api-writers health ok"
}
# The shadow's own /health, from the server container: observe mode and never
# enabled (it serves no participant), exactly its two read-only pools and no
# writer, listening, a rate cap of at most 25 copies a second, and the
# release's identity. The main polis-api's checks above are unchanged.
# The comment observer is built exactly when commentsShadow is selected.
# Selected: postComments is never enabled, in observe mode, with exactly its
# two read-only pools, room for 8 observations and 64 waiting read-backs, and
# a cap of at most 6 copies a second (the second look of a read-back is at
# 10 s, so more would not fit the 64). Not selected: /health has no
# postComments at all.
shadow_ready() {
    if ! containers_ready polis-api-shadow; then
      echo "polis-api-shadow health failed (container absent, stopped or restarting)" >&2
      return 1
    fi
    if ! compose exec -T server node -e '
      fetch("http://polis-api-shadow:5101/health", {signal: AbortSignal.timeout(4000)})
        .then(async r => {
          const h = await r.json(), v = h.postVotes, s = h.shadow;
          const pools = v?.pools ?? {};
          const names = Object.keys(pools).sort().join(",");
          const readOnly = p => p?.readOnly === true && p.reachable === true;
          const c = h.postComments, commentPools = c?.pools ?? {};
          const comments = process.argv[3] === "1" ?
            c?.enabled === false && c.mode === "observe" &&
              Object.keys(commentPools).sort().join(",") === "readback,reads" &&
              readOnly(commentPools.reads) && readOnly(commentPools.readback) &&
              c.capacity === 8 && c.readbackCapacity === 64 &&
              Number.isSafeInteger(c.maxPerSecond) && c.maxPerSecond >= 1 && c.maxPerSecond <= 6 :
            !Object.prototype.hasOwnProperty.call(h, "postComments");
          // The read lanes never run in this process: they share its CPU.
          const readLanes = ["getVotes", "getComments", "getNextComment"]
            .some(key => Object.prototype.hasOwnProperty.call(h, key));
          if (r.status !== 200 || h.status !== "ok" || h.role !== "shadow" || readLanes ||
              v?.enabled !== false || v.mode !== "observe" ||
              names !== "readback,reads" || !readOnly(pools.reads) || !readOnly(pools.readback) ||
              s?.listening !== true || !Number.isSafeInteger(s.maxPerSecond) ||
              s.maxPerSecond < 1 || s.maxPerSecond > 25 || !comments ||
              h.version !== process.argv[2] || !h.commit || h.commit !== process.argv[1])
            throw Error("Shadow health check failed");
        }).then(() => process.exit(0)).catch(() => process.exit(1));
    ' "$(sed -n 's/^revision=//p' /opt/polis/deployed-images.txt)" "$(cat VERSION)" "$COMMENTS_SHADOW_SELECTED"; then
      echo "polis-api-shadow health failed (HTTP, role, mode, pools, comment observer or identity check)" >&2
      return 1
    fi
    echo "polis-api-shadow health ok"
}
# The read shadow's own /health, from the server container: the shadow role
# with no observer at all (postVotes off with no pools, no identity or comment
# observer: the read lanes share no process with them), listening, and
# exactly the lanes whose selectors are named, each in observe mode and never
# enabled, with its route's selector, room for 8 copies, a cap of at most 10
# copies a second, and exactly its route's read-only, reachable pools (the
# vote read: reads and auth; the comment list: reads and count; the next
# comment: reads); and the release's identity. The hook's last three
# arguments say, "1" or "0", whether votesReadShadow, commentsReadShadow and
# nextCommentShadow are named.
read_lanes_ready() {
    if ! containers_ready polis-api-shadow-reads; then
      echo "polis-api-shadow-reads health failed (container absent, stopped or restarting)" >&2
      return 1
    fi
    if ! compose exec -T server node -e '
      fetch("http://polis-api-shadow-reads:5102/health", {signal: AbortSignal.timeout(4000)})
        .then(async r => {
          const h = await r.json(), v = h.postVotes, s = h.shadow;
          const has = key => Object.prototype.hasOwnProperty.call(h, key);
          const readOnly = p => p?.readOnly === true && p.reachable === true;
          const lanes = [["getVotes", "votesReadShadow", "auth,reads", process.argv[3]],
                         ["getComments", "commentsReadShadow", "count,reads", process.argv[4]],
                         ["getNextComment", "nextCommentShadow", "reads", process.argv[5]]];
          const lanesReady = lanes.every(([key, selector, pools, named]) => {
            if (named !== "1") return !has(key);
            const l = h[key], p = l?.pools ?? {};
            return l?.enabled === false && l.mode === "observe" && l.selector === selector &&
              l.capacity === 8 && Number.isSafeInteger(l.maxPerSecond) &&
              l.maxPerSecond >= 1 && l.maxPerSecond <= 10 &&
              Object.keys(p).sort().join(",") === pools && Object.values(p).every(readOnly);
          });
          if (r.status !== 200 || h.status !== "ok" || h.role !== "shadow" ||
              v?.enabled !== false || v.mode !== "off" || Object.keys(v.pools ?? {"!": 1}).length !== 0 ||
              has("postComments") || has("postVotesIdentity") || !lanesReady ||
              !lanes.some(([, , , named]) => named === "1") ||
              s?.listening !== true || !Number.isSafeInteger(s.maxPerSecond) ||
              s.maxPerSecond < 1 || s.maxPerSecond > 25 ||
              h.version !== process.argv[2] || !h.commit || h.commit !== process.argv[1])
            throw Error("Read shadow health check failed");
        }).then(() => process.exit(0)).catch(() => process.exit(1));
    ' "$(sed -n 's/^revision=//p' /opt/polis/deployed-images.txt)" "$(cat VERSION)" "$VOTES_READ_SHADOW_SELECTED" "$COMMENTS_READ_SHADOW_SELECTED" "$NEXT_COMMENT_SHADOW_SELECTED"; then
      echo "polis-api-shadow-reads health failed (HTTP, role, observers, lanes, pools or identity check)" >&2
      return 1
    fi
    echo "polis-api-shadow-reads health ok"
}
server_ready() {
  containers_ready server nginx-proxy client-participation-alpha || return 1
  # A running container alone is insufficient: exercise the actual HTTP server
  # and its database route. Abort hung requests as well as rejecting non-200s.
  compose exec -T server node -e '
    Promise.all(["/api/v3/testConnection", "/api/v3/testDatabase"].map(async path => {
      const port = process.env.API_SERVER_PORT || process.env.PORT || "5000";
      const r = await fetch("http://127.0.0.1:" + port + path, {signal: AbortSignal.timeout(4000)});
      if (r.status !== 200 || (await r.json()).status !== "ok") throw Error("health check failed");
    })).then(() => process.exit(0)).catch(() => process.exit(1));
  ' || return 1
  if [ "$POLIS_API_HEALTH_CHECK" = 1 ]; then
    if ! polis_api_ready; then
      [ "$POLIS_API_HEALTH_REQUIRED" = 0 ] || return 1
    fi
  fi
  if [ "$WRITERS_SELECTED" = 1 ]; then
    writers_ready || return 1
  fi
  if [ "$SHADOW_SELECTED" = 1 ]; then
    shadow_ready || return 1
  fi
  if [ "$READS_SHADOW_SELECTED" = 1 ]; then
    read_lanes_ready || return 1
  fi
}
ready() {
  case "$role" in
    server) server_ready ;;
    # Split on purpose: plain service names, checked above.
    delphi) containers_ready $DELPHI_SERVICES ;;
    delphi-large|delphi-worker)
      sudo systemctl is-active --quiet polis-jobs.service &&
      [ "$(sudo docker inspect --format '{{.State.Status}} {{.State.Restarting}}' polis-jobs)" = 'running false' ] ;;
    math) return 0 ;; # Explicitly retired: no service is expected.
    *) echo "Unknown service type: $role" >&2; return 1 ;;
  esac
}
# A selected derived worker is optional. When switched off, even a stopped
# container must be absent: an older release cannot remove this service.
# Silence on a successful off check; fail if absence cannot be established.
derived_worker_report() {
  [ "$role" = delphi ] || return 0
  if ! grep -qx 'POLIS_JOBS_DERIVED_WORKER=1' .env 2>/dev/null; then
    local ids try
    # Retry inventory errors only; a successful inventory is final, including
    # a leftover container. At most two 2-second waits on the Delphi box.
    for try in 1 2 3; do
      if ids=$(compose ps -a -q delphi-derived-worker); then
        break
      fi
      if [ "$try" = 3 ]; then
        echo "Cannot verify delphi-derived-worker removal; do not deploy an older release" >&2
        return 1
      fi
      sleep 2
    done
    if [ -n "$ids" ]; then
      echo "delphi-derived-worker still exists with its switch off; remove it using a release that knows the service before deploying an older release" >&2
      return 1
    fi
    return 0
  fi
  if grep -Eqx 'POLIS_JOBS_TOPIC_REPORT_(NUMBERS|TEXT)=1' .env; then
    local workers
    workers=$(compose ps -q delphi-derived-worker) || return 1
    if [[ "$workers" == *$'\n'* ]]; then
      echo "Multiple delphi-derived-worker containers are consuming the report queue; exactly one is required" >&2
      return 1
    fi
  fi
  local requested ids id actual
  if ids=$(ready_container_ids delphi-derived-worker); then
    requested=$(compose --profile delphi-derived-worker config --format json |
      jq -er '.["x-derived-report-only"] | select(. == "0" or . == "1")') || return 1
    for id in $ids; do
      actual=$(sudo docker inspect --format '{{range .Config.Env}}{{if eq . "POLIS_JOBS_DERIVED_REPORT_ONLY=1"}}1{{else if eq . "POLIS_JOBS_DERIVED_REPORT_ONLY=0"}}0{{end}}{{end}}' "$id") || return 1
      if [ "$actual" != "$requested" ]; then
        echo "Running delphi-derived-worker does not have the requested POLIS_JOBS_DERIVED_REPORT_ONLY" >&2
        return 1
      fi
    done
    echo "delphi-derived-worker running (POLIS_JOBS_DERIVED_WORKER=1)"
  else
    echo "delphi-derived-worker is not running although POLIS_JOBS_DERIVED_WORKER=1 (optional work, so the deploy is not failed; the deploy log says why)" >&2
  fi
}
# Require consecutive successes so a restarting process cannot pass on one poll.
successes=0
attempts=60
# Worker restarts can legitimately drain an in-flight job for 900 seconds.
case "$role" in delphi-large|delphi-worker) attempts=500 ;; esac
for attempt in $(seq 1 "$attempts"); do
  if ready; then
    successes=$((successes + 1))
    if [ "$successes" -ge 3 ]; then
      routing_validation || :
      derived_worker_report
      echo "ValidateService passed for $role"
      exit 0
    fi
  else
    successes=0
  fi
  sleep 2
done
echo "ValidateService failed for $role" >&2
exit 1
