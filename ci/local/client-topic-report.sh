#!/usr/bin/env bash
. "$(dirname "$0")/runtime.sh"
check_node 24.22.1

# The topic report page: its pinned build tool from the lockfile, its tests on
# the report document's own fixtures, then the build the file-server copies
# (dist/static/topic-report/).
cd client-topic-report
npm ci --ignore-scripts --no-audit --no-fund
npm test
npm run build
