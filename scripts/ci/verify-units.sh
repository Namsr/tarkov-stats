#!/usr/bin/env bash
set -euo pipefail
systemd-analyze verify ops/host-deploy/tarkovstats-host-web-deploy.{service,timer}

# Check legacy unit syntax without requiring a container engine on the runner.
# This fixture is only visible to the offline verifier. Never start or install it.
units=$(mktemp -d)
printf '[Service]\nExecStart=/bin/false\n' > "$units/docker.service"
SYSTEMD_UNIT_PATH="$units:" systemd-analyze verify \
  ops/systemd/tarkovstats-{publications.service,background.slice,backup.service,backup.timer} \
  ops/systemd/tarkovstats-profile-{queue.service,catchup.service,catchup.timer}
