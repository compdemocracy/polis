#!/usr/bin/env bash
# Standalone host runner for deploy-hook and Compose tests.
# Needs no Docker daemon, database, or Delphi image build: only Python 3.12,
# pytest, PyYAML, and jq. Used by python-ci.yml's deploy-hooks job so edits to
# docker-compose.yml, nginx templates, or deploy scripts finish in seconds
# without triggering the full Delphi math and poller suite.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

inputs=(
  VERSION
  scripts/after_install.sh
  scripts/before_install.sh
  scripts/application_stop.sh
  scripts/validate_service.sh
  scripts/topic-report-environment.py
  scripts/check-shadow-graph.py
  scripts/vote-writer-probe.py
  file-server/nginx/render-rust-api.sh
  file-server/nginx/rust-api/.
  deploy/build-images.sh
  deploy/build-on-box.sh
  docker-compose.yml
  docker-compose.derived.yml
  docker-compose.dev.yml
  docker-compose.test.yml
  delphi/Dockerfile
  delphi/.dockerignore
  delphi/embedding-model.lock.json
)

tests=(
  delphi/tests/test_after_install_hook.py
  delphi/tests/test_before_install_hook.py
  delphi/tests/test_validate_service_hook.py
  delphi/tests/test_compose_math_env.py
  delphi/tests/test_compose_delphi_shadow.py
  delphi/tests/test_build_images.py
  delphi/tests/test_shadow_graph_compose.py
)

# Fail before running anything if any required checkout input is absent.
for rel in "${inputs[@]}" "${tests[@]}"; do
  if [ ! -f "$rel" ] && ! [[ "$rel" == */. && -d "$rel" ]]; then
    echo "Missing deploy-hook test input: $rel" >&2
    exit 1
  fi
done

if ! command -v jq > /dev/null 2>&1; then
  echo "jq is missing; deploy-hook jq tests would be skipped" >&2
  exit 1
fi

python3 scripts/tests/test_topic_report_compose.py
python3 scripts/tests/test_vote_writer_compose.py

POLIS_CHECKOUT_DIR="$ROOT" \
PYTHONPATH="$ROOT/delphi${PYTHONPATH:+:$PYTHONPATH}" \
  python3 -m pytest --noconftest -o addopts= \
    $(python3 -c "import importlib.util; print('-n auto' if importlib.util.find_spec('xdist') else '')") \
    -q "${tests[@]}"
