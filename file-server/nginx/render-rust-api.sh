#!/bin/sh
set -eu
export API_SERVER_PORT=${API_SERVER_PORT:-5000}
# Rust API routes. RUST_API_ROUTES is a comma-separated list of routes that
# polis-api serves instead of Node ("pca2", "owner-conversations", "comments" and "nextComment"). Unset or empty, both
# include files below stay empty and API/page requests keep their Node routes. No value of these settings can take the proxy down:
# a name that is not a known route, an upstream or resolver that is not a
# plain host[:port] list, or a rendered configuration that nginx -t refuses
# is reported loudly and every route stays on Node. A route named twice is
# rendered once. votesRead and postVotes share /api/v3/votes: with both
# selected, the postVotes location answers that path for every method and
# votesRead adds only /api/v3/votes/me.
# A shadow name (votesShadow) selects no Rust route: POST /api/v3/votes stays
# Node's, and nginx's mirror sends a copy to the shadow service
# (polis-api-shadow), which writes nothing. With votesRead selected too, the
# POST diversion is inserted first in votesRead's location; otherwise the
# shadow renders that path's location itself. Without a shadow nothing
# rendered changes. A shadow is refused together with the route that writes
# what it observes (votesShadow with postVotes). Only a POST a shadow is sent a
# copy of (a declared body of 1 to 9999 bytes, not chunked) is diverted to
# the shadow's mirroring location; every other request to the path, any other
# POST included, is proxied exactly as with no shadow selected.
# commentsShadow does the same for POST /api/v3/comments, whose read route is
# comments, and its copies have a rate of their own: at most
# COMMENTS_SHADOW_RATE a second on this box and COMMENTS_SHADOW_BURST more at
# once. A copy over that is dropped in the copy's own location; the request
# is never limited. Both shadows may be selected together. postComments
# sends POST /api/v3/comments to polis-api's comment handler as postVotes
# sends the vote, and hands a comment back to Node only when nothing can have
# been stored. It shares /api/v3/comments with comments as postVotes shares
# /api/v3/votes with votesRead: with both selected, the postComments location
# answers that path for every method. It is refused together with
# commentsShadow, as postVotes is with votesShadow.
# The read shadows (votesReadShadow, commentsReadShadow, nextCommentShadow)
# do the same for GET /api/v3/votes, GET /api/v3/comments and GET
# /api/v3/nextComment: Node answers every read, and a GET with no body (no
# Content-Length, no Transfer-Encoding) is also copied to the read shadow
# service (polis-api-shadow-reads), at most READ_SHADOW_RATE copies a second
# on this box for each, with no burst. Each is refused
# together with the read route that serves the path from Rust (votesRead,
# comments, nextComment). With a write shadow on the same path, or postVotes,
# the GET diversion is inserted first in that location; otherwise the read
# shadow renders the path's location itself. With no read shadow named
# nothing rendered changes.
COMMENTS_SHADOW_RATE=2
COMMENTS_SHADOW_BURST=4
READ_SHADOW_RATE=4
templates=/etc/nginx/rust-api-templates/
if [ "$1" = --locations ] || [ "$1" = --bundle-dir ]; then
  # Release-hook bundle mode: read templates from this bundle and use Python
  # for variable expansion so deploy-host checks need no host gettext package.
  templates="$(dirname "$0")/rust-api/"
  if [ "$1" = --locations ]; then
    locations=/dev/stdout
    upstreams=/dev/null
  else
    mkdir -p "$2"
    locations="$2/locations.conf"
    upstreams="$2/upstreams.conf"
  fi
  envsubst() {
    python3 -c 'import os, re, sys
names = set(re.findall(r"\w+", sys.argv[1]))
def expand(match):
    name = match[1] or match[2]
    return os.environ.get(name, "") if name in names else match[0]
sys.stdout.write(re.sub(r"\$\{(\w+)\}|\$(\w+)", expand, sys.stdin.read()))' "$1"
  }
else
  mkdir -p "$1"
  locations="$1/locations.conf"
  upstreams="$1/upstreams.conf"
fi
: >"$upstreams"
: >"$locations"
RUST_API_MAP_ENTRIES=""
RUST_API_VOTE_MAP_ENTRIES=""
rust_api_locations=""
rust_api_shadows=""
rust_api_read_shadows=""
rust_api_unknown=""
export RUST_API_UPSTREAM=${RUST_API_UPSTREAM:-polis-api:5100}
if [ -z "${RUST_API_WRITERS_UPSTREAM:-}" ]; then
  RUST_API_WRITERS_UPSTREAM="polis-api-writers:5103"
fi
export RUST_API_WRITERS_UPSTREAM
set -f
for route in $(printf '%s' "${RUST_API_ROUTES:-}" | tr ',' ' '); do
  case "$route" in
    pca2)
      case " $rust_api_locations " in *" pca2 "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/math/pca2 ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} pca2"
      ;;
    owner-conversations)
      case " $rust_api_locations " in *" owner-conversations "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/owner/conversations ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} owner-conversations"
      ;;
    reportComments)
      case " $rust_api_locations " in *" reportComments "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/comments/report ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} reportComments"
      ;;
    comments)
      case " $rust_api_locations " in *" comments "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/comments ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} comments"
      ;;
    nextComment)
      case " $rust_api_locations " in *" nextComment "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/nextComment ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} nextComment"
      ;;
    treeviteMyInvites)
      case " $rust_api_locations " in *" treeviteMyInvites "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/myInvites ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} treeviteMyInvites"
      ;;
    robots)
      case " $rust_api_locations " in *" robots "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /robots.txt ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} robots"
      ;;
    domainWhitelist)
      case " $rust_api_locations " in *" domainWhitelist "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/domainWhitelist ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} domainWhitelist"
      ;;
    metadataAnswers)
      case " $rust_api_locations " in *" metadataAnswers "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/metadata/answers ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} metadataAnswers"
      ;;
    conversationPage)
      case " $rust_api_locations " in *" conversationPage "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/[0-9][0-9A-Za-z]+ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} conversationPage"
      ;;
    participantsRead)
      case " $rust_api_locations " in *" participantsRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/participants ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} participantsRead"
      ;;
    ptptois)
      case " $rust_api_locations " in *" ptptois "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/ptptois ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} ptptois"
      ;;
    myInvitesCsv)
      case " $rust_api_locations " in *" myInvitesCsv "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/myInvites/csv ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} myInvitesCsv"
      ;;
    bid)
      case " $rust_api_locations " in *" bid "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/bid ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} bid"
      ;;
    locations)
      case " $rust_api_locations " in *" locations "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/locations ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} locations"
      ;;
    votesFamous)
      case " $rust_api_locations " in *" votesFamous "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/votes/famous ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} votesFamous"
      ;;
    votesRead)
      case " $rust_api_locations " in *" votesRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/votes ${RUST_API_UPSTREAM};
    /api/v3/votes/me ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} votesRead"
      ;;
    postVotes)
      case " $rust_api_locations " in *" postVotes "*) continue ;; esac
      RUST_API_VOTE_MAP_ENTRIES="    /api/v3/votes ${RUST_API_WRITERS_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} postVotes"
      ;;
    postComments)
      case " $rust_api_locations " in *" postComments "*) continue ;; esac
      rust_api_locations="${rust_api_locations} postComments"
      ;;
    votesShadow)
      case " $rust_api_shadows " in *" votesShadow "*) continue ;; esac
      rust_api_shadows="${rust_api_shadows} votesShadow"
      ;;
    commentsShadow)
      case " $rust_api_shadows " in *" commentsShadow "*) continue ;; esac
      rust_api_shadows="${rust_api_shadows} commentsShadow"
      ;;
    votesReadShadow)
      case " $rust_api_read_shadows " in *" votesReadShadow "*) continue ;; esac
      rust_api_read_shadows="${rust_api_read_shadows} votesReadShadow"
      ;;
    commentsReadShadow)
      case " $rust_api_read_shadows " in *" commentsReadShadow "*) continue ;; esac
      rust_api_read_shadows="${rust_api_read_shadows} commentsReadShadow"
      ;;
    nextCommentShadow)
      case " $rust_api_read_shadows " in *" nextCommentShadow "*) continue ;; esac
      rust_api_read_shadows="${rust_api_read_shadows} nextCommentShadow"
      ;;
    metadataRead)
      case " $rust_api_locations " in *" metadataRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/metadata ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} metadataRead"
      ;;
    recentActivity)
      case " $rust_api_locations " in *" recentActivity "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/conversations/recent_activity ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} recentActivity"
      ;;
    allConversations)
      case " $rust_api_locations " in *" allConversations "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/all_conversations ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} allConversations"
      ;;
    reportsRead)
      case " $rust_api_locations " in *" reportsRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/reports ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} reportsRead"
      ;;
    bidToPid)
      case " $rust_api_locations " in *" bidToPid "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/bidToPid ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} bidToPid"
      ;;
    conversationStats)
      case " $rust_api_locations " in *" conversationStats "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/conversationStats ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} conversationStats"
      ;;
    statementImportance)
      case " $rust_api_locations " in *" statementImportance "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/statements/importance ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} statementImportance"
      ;;
    topicSelections)
      case " $rust_api_locations " in *" topicSelections "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/topicAgenda/selections ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} topicSelections"
      ;;
    einvitesRead)
      case " $rust_api_locations " in *" einvitesRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/einvites ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} einvitesRead"
      ;;
    adminPage)
      case " $rust_api_locations " in *" adminPage "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/m/[0-9][0-9A-Za-z]+ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} adminPage"
      ;;
    integratePage)
      case " $rust_api_locations " in *" integratePage "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/integrate ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} integratePage"
      ;;
    delphiRead)
      case " $rust_api_locations " in *" delphiRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiRead"
      ;;
    delphiReports)
      case " $rust_api_locations " in *" delphiReports "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/reports ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiReports"
      ;;
    delphiVisualizations)
      case " $rust_api_locations " in *" delphiVisualizations "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/visualizations ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiVisualizations"
      ;;
    topicStats)
      case " $rust_api_locations " in *" topicStats "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/topicStats ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} topicStats"
      ;;
    delphiLogs)
      case " $rust_api_locations " in *" delphiLogs "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/logs ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiLogs"
      ;;
    delphiRun)
      case " $rust_api_locations " in *" delphiRun "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/run ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiRun"
      ;;
    delphiResult)
      case " $rust_api_locations " in *" delphiResult "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/api/v3/delphi/runs/[^/]+$ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiResult"
      ;;
    delphiTopicMap)
      case " $rust_api_locations " in *" delphiTopicMap "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/topicMap ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiTopicMap"
      ;;
    delphiTopicReport)
      case " $rust_api_locations " in *" delphiTopicReport "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/topicReport ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiTopicReport"
      ;;
    delphiBlocs)
      case " $rust_api_locations " in *" delphiBlocs "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/blocs ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiBlocs"
      ;;
    collectiveStatement)
      case " $rust_api_locations " in *" collectiveStatement "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/collectiveStatement ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} collectiveStatement"
      ;;
    opsWhoami)
      case " $rust_api_locations " in *" opsWhoami "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/ops/whoami ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} opsWhoami"
      ;;
    opsPage)
      case " $rust_api_locations " in *" opsPage "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/api/v3/ops/page/ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} opsPage"
      ;;
    opsCatchall)
      case " $rust_api_locations " in *" opsCatchall "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/api/v3/ops(?:$|/(?!whoami(?:/|$)|page(?:/|$))) ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} opsCatchall"
      ;;
    xidReport)
      case " $rust_api_locations " in *" xidReport "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/api/v3/xid/[^/]+$ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} xidReport"
      ;;
    topicPrioritize)
      case " $rust_api_locations " in *" topicPrioritize "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/participation/topicPrioritize ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} topicPrioritize"
      ;;
    legacyConversations)
      case " $rust_api_locations " in *" legacyConversations "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/conversations ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} legacyConversations"
      ;;
    treeviteMe)
      case " $rust_api_locations " in *" treeviteMe "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/me ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} treeviteMe"
      ;;
    delphiEntitlements)
      case " $rust_api_locations " in *" delphiEntitlements "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/delphi/entitlements ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} delphiEntitlements"
      ;;
    recentStarted)
      case " $rust_api_locations " in *" recentStarted "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/conversations/recently_started ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} recentStarted"
      ;;
    metadataChoices)
      case " $rust_api_locations " in *" metadataChoices "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/metadata/choices ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} metadataChoices"
      ;;
    treeviteInvites)
      case " $rust_api_locations " in *" treeviteInvites "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/invites ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} treeviteInvites"
      ;;
    treeviteCsv)
      case " $rust_api_locations " in *" treeviteCsv "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/invites/csv ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} treeviteCsv"
      ;;
    conversationPreload)
      case " $rust_api_locations " in *" conversationPreload "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/conversations/preload ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} conversationPreload"
      ;;
    participationRead)
      case " $rust_api_locations " in *" participationRead "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/participation ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} participationRead"
      ;;
    treeviteWaves)
      case " $rust_api_locations " in *" treeviteWaves "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/treevite/waves ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} treeviteWaves"
      ;;
    metadataQuestions)
      case " $rust_api_locations " in *" metadataQuestions "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/metadata/questions ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} metadataQuestions"
      ;;
    contexts)
      case " $rust_api_locations " in *" contexts "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/contexts ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} contexts"
      ;;
    testDatabase)
      case " $rust_api_locations " in *" testDatabase "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/testDatabase ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} testDatabase"
      ;;
    version)
      case " $rust_api_locations " in *" version "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/version ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} version"
      ;;
    testConnection)
      case " $rust_api_locations " in *" testConnection "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/testConnection ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} testConnection"
      ;;
    reportExportPg)
      case " $rust_api_locations " in *" reportExportPg "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    ~^/api/v3/reportExport/[^/]+/(?:format[.]json|summary[.]csv|comments[.]csv|votes[.]csv|participant-votes[.]csv|participant-importance[.]csv|comment-groups[.]csv)$ ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} reportExportPg"
      ;;
    metadataQuery)
      case " $rust_api_locations " in *" metadataQuery "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /api/v3/query_participants_by_metadata ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} metadataQuery"
      ;;
    perfStats)
      case " $rust_api_locations " in *" perfStats "*) continue ;; esac
      RUST_API_MAP_ENTRIES="${RUST_API_MAP_ENTRIES}    /perfStats_9182738127 ${RUST_API_UPSTREAM};
"
      rust_api_locations="${rust_api_locations} perfStats"
      ;;
    *)
      rust_api_unknown="${rust_api_unknown} ${route}"
      ;;
  esac
done
export RUST_API_RESOLVER=${RUST_API_RESOLVER:-127.0.0.11}
rust_api_conflict=""
case "$rust_api_shadows:$rust_api_locations " in
  *" votesShadow"*:*" postVotes "*) rust_api_conflict="votesShadow and postVotes" ;;
esac
rust_api_comment_conflict=""
case "$rust_api_shadows:$rust_api_locations " in
  *" commentsShadow"*:*" postComments "*) rust_api_comment_conflict="commentsShadow and postComments" ;;
esac
# A read shadow observes the reads Node answers, so it is refused together
# with the read route that would have Rust answer them.
rust_api_read_conflict=""
for shadow in $rust_api_read_shadows; do
  case "$shadow" in
    votesReadShadow) shadow_read=votesRead ;;
    commentsReadShadow) shadow_read=comments ;;
    nextCommentShadow) shadow_read=nextComment ;;
  esac
  case " $rust_api_locations " in
    *" $shadow_read "*) rust_api_read_conflict="${rust_api_read_conflict:+$rust_api_read_conflict, }$shadow and $shadow_read" ;;
  esac
done
if [ -n "$rust_api_unknown" ]; then
  echo "ERROR RUST_API_ROUTES: unknown route(s):${rust_api_unknown} (known: pca2 owner-conversations comments reportComments nextComment reportExportPg metadataQuery testConnection perfStats testDatabase contexts domainWhitelist metadataQuestions metadataAnswers conversationPage locations bid myInvitesCsv participantsRead ptptois votesRead votesFamous postVotes postComments votesShadow commentsShadow votesReadShadow commentsReadShadow nextCommentShadow metadataRead metadataChoices recentStarted recentActivity treeviteWaves treeviteInvites treeviteCsv conversationPreload participationRead allConversations reportsRead bidToPid conversationStats statementImportance topicSelections treeviteMyInvites treeviteMe topicPrioritize xidReport opsCatchall opsPage opsWhoami collectiveStatement topicStats delphiLogs delphiRun delphiResult delphiTopicMap delphiTopicReport delphiBlocs delphiVisualizations delphiReports delphiRead integratePage adminPage einvitesRead legacyConversations robots delphiEntitlements). Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_conflict" ]; then
  echo "ERROR RUST_API_ROUTES: ${rust_api_conflict} cannot be selected together (the shadow observes the votes Node answers). Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_comment_conflict" ]; then
  echo "ERROR RUST_API_ROUTES: ${rust_api_comment_conflict} cannot be selected together (the shadow observes the comments Node answers). Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_read_conflict" ]; then
  echo "ERROR RUST_API_ROUTES: ${rust_api_read_conflict} cannot be selected together (a read shadow observes the reads Node answers). Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_locations$rust_api_shadows$rust_api_read_shadows" ] &&
  ! echo "$RUST_API_UPSTREAM" | grep -Eqx '[A-Za-z0-9._-]+:[0-9]{1,5}'; then
  echo "ERROR RUST_API_UPSTREAM: '${RUST_API_UPSTREAM}' is not host:port. Selection rejected." >&2
  exit 1
elif case " $rust_api_locations " in *" postVotes "*|*" postComments "*) true ;; *) false ;; esac &&
  ! echo "$RUST_API_WRITERS_UPSTREAM" | grep -Eqx '[A-Za-z0-9._-]+:[0-9]{1,5}'; then
  echo "ERROR RUST_API_WRITERS_UPSTREAM: '${RUST_API_WRITERS_UPSTREAM}' is not host:port. Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_locations$rust_api_shadows$rust_api_read_shadows" ] &&
  ! echo "$RUST_API_RESOLVER" | grep -Eqx '[][A-Za-z0-9.:_-]+( [][A-Za-z0-9.:_=-]+)*'; then
  echo "ERROR RUST_API_RESOLVER: '${RUST_API_RESOLVER}' is not a list of resolver addresses. Selection rejected." >&2
  exit 1
elif [ -n "$rust_api_locations$rust_api_shadows$rust_api_read_shadows" ]; then
  rust_api_vote_pre_route=0
  case " $rust_api_locations " in
    *" postVotes "*)
      # Unset POLIS_API_POST_VOTES_CONVERSATIONS means empty (mode none, zero
      # conversations routed to polis-api-writers), matching Rust's
      # Conversations::parse(None) and preventing any unset-list bypass.
      POLIS_API_POST_VOTES_CONVERSATIONS="${POLIS_API_POST_VOTES_CONVERSATIONS:-}"
      if [ -n "$POLIS_API_POST_VOTES_CONVERSATIONS" ] && ! awk '
        BEGIN {
          v = ENVIRON["POLIS_API_POST_VOTES_CONVERSATIONS"]
          if (index(v, "\n") || index(v, "\r")) exit 1
          n = split(v, a, ",")
          for (i = 1; i <= n; i++) {
            c = a[i]
            if (length(c) < 1 || length(c) > 100 || c !~ /^[A-Za-z0-9]+$/ || seen[c]++) exit 1
          }
        }'; then
        echo "ERROR POLIS_API_POST_VOTES_CONVERSATIONS: must be empty or unique ASCII alphanumeric conversation codes separated by commas. Selection rejected." >&2
        exit 1
      fi
      case "${POLIS_API_POST_VOTES_IDENTITY_NO_WRITE:-}" in
        ""|0) POLIS_API_POST_VOTES_IDENTITY_NO_WRITE_NORM=0 ;;
        1) POLIS_API_POST_VOTES_IDENTITY_NO_WRITE_NORM=1 ;;
        *)
          echo "ERROR POLIS_API_POST_VOTES_IDENTITY_NO_WRITE: must be empty, 0 or 1. Selection rejected." >&2
          exit 1 ;;
      esac
      case "${POLIS_API_POST_VOTES_FIRST_CONTACT:-}" in
        ""|0) POLIS_API_POST_VOTES_FIRST_CONTACT_NORM=0 ;;
        1)
          if [ "$POLIS_API_POST_VOTES_IDENTITY_NO_WRITE_NORM" != 1 ]; then
            echo "ERROR POLIS_API_POST_VOTES_FIRST_CONTACT: requires POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1. Selection rejected." >&2
            exit 1
          fi
          POLIS_API_POST_VOTES_FIRST_CONTACT_NORM=1 ;;
        *)
          echo "ERROR POLIS_API_POST_VOTES_FIRST_CONTACT: must be empty, 0 or 1. Selection rejected." >&2
          exit 1 ;;
      esac
      export POLIS_API_POST_VOTES_CONVERSATIONS POLIS_API_POST_VOTES_IDENTITY_NO_WRITE_NORM POLIS_API_POST_VOTES_FIRST_CONTACT_NORM
      rust_api_vote_pre_route=1
      ;;
  esac
  export RUST_API_MAP_ENTRIES RUST_API_VOTE_MAP_ENTRIES
  envsubst '${RUST_API_RESOLVER} ${RUST_API_MAP_ENTRIES} ${RUST_API_VOTE_MAP_ENTRIES}' \
    <"${templates}upstreams.conf.template" >"$upstreams"
  if [ -n "$rust_api_shadows$rust_api_read_shadows" ]; then
    cat "${templates}shadow-http.conf.template" >>"$upstreams"
  fi
  if [ -n "$rust_api_read_shadows" ]; then
    cat "${templates}shadow-read-http.conf.template" >>"$upstreams"
  fi
  # The topic map's rate zone, used by its location alone.
  case " $rust_api_locations " in
    *" delphiTopicMap "*)
      cat "${templates}delphiTopicMap-rate.conf.template" >>"$upstreams" ;;
  esac
  # The topic report's, the same.
  case " $rust_api_locations " in
    *" delphiTopicReport "*)
      cat "${templates}delphiTopicReport-rate.conf.template" >>"$upstreams" ;;
  esac
  # The topic report's, the same.
  case " $rust_api_locations " in
    *" delphiBlocs "*)
      cat "${templates}delphiBlocs-rate.conf.template" >>"$upstreams" ;;
  esac
  # In-process pre-router for postVotes when the conversation list is set.
  if [ "$rust_api_vote_pre_route" = 1 ]; then
    envsubst '${POLIS_API_POST_VOTES_CONVERSATIONS} ${POLIS_API_POST_VOTES_IDENTITY_NO_WRITE_NORM} ${POLIS_API_POST_VOTES_FIRST_CONTACT_NORM}' \
      <"${templates}postVotes-pre-route-http.conf.template" >>"$upstreams"
  fi
  # Where a comment write goes, used by the postComments location alone.
  case " $rust_api_locations " in
    *" postComments "*)
      envsubst '${RUST_API_WRITERS_UPSTREAM}' \
        <"${templates}postComments-target.conf.template" >>"$upstreams" ;;
  esac
  # A read route's own location, with its shadow's diversion first (a POST
  # the shadow is sent a copy of, and no other request): name, path, template.
  shadow_diverted() {
    awk -v post="    error_page 420 = @polis_shadow_$1;\n    if (\$polis_shadow_copyable = 1) {\n        return 420;\n    }" \
      -v open="location = $2 {" '{ print } $0 == open { print post }' "$3"
  }
  # The location that answers a path, from standard input, with the GET
  # diversion of the read shadow on that path inserted first (a GET the read
  # shadow is sent a copy of, and no other request); unchanged when no read
  # shadow is named for the path. Argument: the path.
  read_shadow_first() {
    case "$1" in
      /api/v3/votes) read_shadow=votesReadShadow ;;
      /api/v3/comments) read_shadow=commentsReadShadow ;;
      *) cat; return ;;
    esac
    case " $rust_api_read_shadows " in
      *" $read_shadow "*)
        awk -v get="    error_page 421 = @polis_shadow_$read_shadow;\n    if (\$polis_shadow_read_copyable = 1) {\n        return 421;\n    }" \
          -v open="location = $1 {" '{ print } $0 == open { print get }' ;;
      *) cat ;;
    esac
  }
  for route in $rust_api_locations; do
    case "$route:$rust_api_locations :$rust_api_shadows " in
      votesRead:*" postVotes "*) ;;
      comments:*" postComments "*) ;;
      votesRead:*:*" votesShadow "*)
        shadow_diverted votesShadow /api/v3/votes \
          "${templates}votesRead.location.conf.template" >>"$locations" ;;
      comments:*:*" commentsShadow "*)
        shadow_diverted commentsShadow /api/v3/comments \
          "${templates}comments.location.conf.template" >>"$locations" ;;
      postVotes:*)
        awk '
          /^[[:space:]]*error_page[[:space:]]+419[[:space:]]*=[[:space:]]*@polis_api_vote_write[[:space:]]*;[[:space:]]*$/ {
            sub(/@polis_api_vote_write/, "@polis_api_vote_pre_route")
            replaced++
          }
          { print }
          END { if (replaced != 1) exit 1 }
        ' "${templates}postVotes.location.conf.template" |
          read_shadow_first /api/v3/votes >>"$locations"
        cat "${templates}postVotes-pre-route.conf.template" >>"$locations" ;;
      postComments:*)
        read_shadow_first /api/v3/comments \
          <"${templates}postComments.location.conf.template" >>"$locations" ;;
      *) cat "${templates}${route}.location.conf.template" >>"$locations" ;;
    esac
    if [ "$route" = votesRead ]; then
      cat "${templates}votesRead-me.conf.template" >>"$locations"
    fi
  done
  for shadow in $rust_api_shadows; do
    # A shadow with a rate has its copies limited by a zone of its own.
    case "$shadow" in
      votesShadow) SHADOW_PATH=/api/v3/votes shadow_read=votesRead SHADOW_RATE="" SHADOW_BURST="" ;;
      commentsShadow)
        SHADOW_PATH=/api/v3/comments shadow_read=comments
        SHADOW_RATE=$COMMENTS_SHADOW_RATE SHADOW_BURST=$COMMENTS_SHADOW_BURST ;;
    esac
    SHADOW_NAME=$shadow
    export SHADOW_NAME SHADOW_PATH SHADOW_RATE SHADOW_BURST
    case " $rust_api_locations " in
      *" $shadow_read "*) ;;
      *) envsubst '${SHADOW_NAME} ${SHADOW_PATH}' \
           <"${templates}shadow-path.conf.template" |
           read_shadow_first "$SHADOW_PATH" >>"$locations" ;;
    esac
    if [ -z "$SHADOW_RATE" ]; then
      envsubst '${SHADOW_NAME} ${SHADOW_PATH}' \
        <"${templates}shadow-mirror.conf.template" >>"$locations"
    else
      envsubst '${SHADOW_NAME} ${SHADOW_PATH} ${SHADOW_RATE} ${SHADOW_BURST}' \
        <"${templates}shadow-rate.conf.template" >>"$upstreams"
      # The limit is the first thing in the copy's location after the line
      # that names the shadow, which is the zone's key.
      envsubst '${SHADOW_NAME} ${SHADOW_PATH}' \
        <"${templates}shadow-mirror.conf.template" |
        awk -v limit="    # A copy over the rate of this shadow ends here with 429 (the zone is in upstreams.conf).\n    limit_req zone=polis_shadow_${SHADOW_NAME} burst=${SHADOW_BURST} nodelay;\n    limit_req_status 429;\n    limit_req_log_level info;" \
          -v at="    set \$polis_shadow_name ${SHADOW_NAME};" \
          '{ print } $0 == at { print limit }' >>"$locations"
    fi
  done
  for shadow in $rust_api_read_shadows; do
    # The selections that already answer the path and carry its GET
    # diversion (read_shadow_first above); without one the read shadow
    # renders the path's location itself.
    case "$shadow" in
      votesReadShadow) SHADOW_PATH=/api/v3/votes shadow_hosts="postVotes votesShadow" ;;
      commentsReadShadow) SHADOW_PATH=/api/v3/comments shadow_hosts="commentsShadow postComments" ;;
      nextCommentShadow) SHADOW_PATH=/api/v3/nextComment shadow_hosts="" ;;
    esac
    SHADOW_NAME=$shadow SHADOW_RATE=$READ_SHADOW_RATE
    export SHADOW_NAME SHADOW_PATH SHADOW_RATE
    hosted=0
    for host in $shadow_hosts; do
      case " $rust_api_locations $rust_api_shadows " in *" $host "*) hosted=1 ;; esac
    done
    if [ "$hosted" = 0 ]; then
      envsubst '${SHADOW_NAME} ${SHADOW_PATH}' \
        <"${templates}shadow-read-path.conf.template" >>"$locations"
    fi
    envsubst '${SHADOW_NAME} ${SHADOW_PATH} ${SHADOW_RATE}' \
      <"${templates}shadow-read-rate.conf.template" >>"$upstreams"
    envsubst '${SHADOW_NAME} ${SHADOW_PATH} ${SHADOW_RATE}' \
      <"${templates}shadow-read-mirror.conf.template" >>"$locations"
  done
  envsubst '${API_SERVER_PORT}' \
    <"${templates}node.location.conf.template" >>"$locations"
fi
[ -z "$rust_api_unknown" ] || exit 1
