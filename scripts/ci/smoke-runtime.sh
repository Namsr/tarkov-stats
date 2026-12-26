#!/usr/bin/env bash
set -euo pipefail
run() {
  bash scripts/ci/isolated.sh "$RUNNER_TEMP/comparison" "$1" /bin/bash scripts/probe.sh "$2"
}
if [[ ${1:-} == http ]]; then
  run smoke http
  run smoke arena
else
  run smoke api
  run smoke web
  run workers workers
fi
