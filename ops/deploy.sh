#!/bin/sh
# Run under the existing deployment flock. Install separately after review.
set -eu
APP=/opt/tarkovstats-auto
cd "$APP"
compose() { docker compose -p tarkovstats -f "$APP/docker-compose.vps.yml" "$@"; }
container() { compose ps -q web; }
admission_container() { compose ps -q profile-challenge; }
admission_healthy() {
  admission_cid=$(admission_container)
  [ -n "$admission_cid" ] || return 1
  admission_status=$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{end}}' "$admission_cid" 2>/dev/null) || return 1
  [ "$admission_status" = healthy ]
}
wait_admission() {
  admission_attempt=0
  while [ "$admission_attempt" -lt 15 ]; do
    if admission_healthy; then return 0; fi
    admission_attempt=$((admission_attempt + 1))
    sleep 2
  done
  return 1
}
# Caddy restarts from its bind mount, not the last JSON submitted to admin.
# Never write the operator's mount or accept a runtime-only route change.
startup_matches_checkout() {
  startup_hash=$(compose exec -T caddy sha256sum /etc/caddy/Caddyfile) || return 1
  checkout_hash=$(sha256sum < ops/Caddyfile) || return 1
  [ "${startup_hash%% *}" = "${checkout_hash%% *}" ]
}
# Compare active routes with the checkout Caddyfile, allowing only the
# all-native dial substitution. Never log the proxy configuration.
native_target() {
  (
    compose exec -T caddy caddy adapt --config - --adapter caddyfile < ops/Caddyfile 2>/dev/null || exit 1
    compose exec -T caddy wget -Y off -q -T 5 -O - http://127.0.0.1:2019/config/apps/http/servers/ || exit 1
    printf '\nOK\n'
  ) | python3 -c '
import json, sys
try:
    raw = sys.stdin.read(16777217).strip()
    if len(raw) >= 16777216 or not raw.endswith("\nOK"):
        sys.exit(1)
    expected, end = json.JSONDecoder().raw_decode(raw)
    active = json.loads(raw[end:-3])
    def routes(servers):
        return {key: {k: server.get(k) for k in ("listen", "routes", "errors")}
                for key, server in servers.items()}
    wanted = routes(expected["apps"]["http"]["servers"])
    live = routes(active)
    targets = set()
    def visit(node):
        if isinstance(node, list):
            for item in node:
                visit(item)
        elif isinstance(node, dict):
            if node.get("handler") == "reverse_proxy":
                upstream, = node["upstreams"]
                dial = upstream["dial"]
                if dial not in ("web:3000", "web:3001", "profile-challenge:3119"):
                    sys.exit(1)
                targets.add(dial)
                if dial == "web:3001":
                    upstream["dial"] = "rust-api:3001"
            for value in node.values():
                visit(value)
    same = wanted == live
    visit(wanted)
    if "web:3000" not in targets or (not same and wanted != live):
        sys.exit(1)
    print("none" if "web:3001" not in targets else "web" if same else "split")
except Exception:
    sys.exit(1)'
}

healthy() {
  health_target=${1:-}
  if [ -z "$health_target" ]; then health_target=$(native_target) || return 2; fi
  health_cid=$(container) || return 1
  [ -n "$health_cid" ] || return 1
  health_ip=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}' "$health_cid" | awk 'NF { print; exit }')
  [ -n "$health_ip" ] || return 1
  health_status=$(curl --silent --show-error --noproxy '*' --connect-timeout 2 --max-time 5 \
    --header 'Host: tarkovstats.ru' --output /dev/null --write-out '%{http_code}' \
    "http://$health_ip:3000/healthz") || return 1
  [ "$health_status" = 200 ] || return 1
  if [ "$health_target" = split ]; then
    # Probe from the actual proxy network. Ignore the unused web:3001 port.
    split_headers=$(compose exec -T caddy wget -Y off -T 5 -S -O /dev/null \
      --header "Host: tarkovstats.ru" http://rust-api:3001/healthz 2>&1) || return 2
    [ "$(printf '%s\n' "$split_headers" | awk '$1 ~ /^HTTP\// {print $2}')" = 200 ] || return 2
  elif [ "$health_target" = web ]; then
    health_rust_status=$(curl --silent --show-error --noproxy '*' --connect-timeout 2 --max-time 5 \
      --header 'Host: tarkovstats.ru' --output /dev/null --write-out '%{http_code}' \
      "http://$health_ip:3001/healthz") || return 1
    [ "$health_rust_status" = 200 ] || return 1
  else
    [ "$health_target" = none ] || return 2
  fi
}

# Never discard operator edits. Untracked secrets and local compose are retained.
git diff --quiet || { logger -t tarkovstats-deploy "deploy deferred: working tree dirty"; exit 0; }
git diff --cached --quiet || { logger -t tarkovstats-deploy "deploy deferred: index dirty"; exit 0; }
if ! git fetch --prune origin; then logger -t tarkovstats-deploy "git fetch failed, deferred"; exit 0; fi
previous=$(git rev-parse HEAD)
remote=$(git rev-parse origin/main)
# Older checkouts have no admission service. When the compose file defines it,
# it must be running before the Caddyfile that routes profile reads is loaded.
admission_service=
if compose config --services 2>/dev/null | grep -qx profile-challenge; then
  admission_service=profile-challenge
fi
cid=$(container)
deployed=
previous_image=
if [ -n "$cid" ]; then
  deployed=$(docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cid")
  previous_image=$(docker inspect --format '{{.Image}}' "$cid")
fi
# The updater must not apply only half of a web/Caddy routing change.
if ! interpolation=$(compose config --environment); then
  logger -t tarkovstats-deploy "deploy deferred: cannot inspect routing configuration"
  exit 75
fi
proxy_cid=$(compose ps -q caddy) || exit 75
[ -n "$proxy_cid" ] || exit 75
desired_native=false
desired_showcase=false
desired_home_coverage=false
desired_leaderboard=false
desired_search=false
desired_ui=false
desired_arena_cohort=false
desired_arena_batch=false
desired_player_risk=false
desired_baseline=false
desired_population=false
desired_timeline=false
desired_axis=false
desired_rust=false
desired_seasonal_population=false
for selector in SEASONAL_API_UPSTREAM HOME_SHOWCASE_API_UPSTREAM PLAYER_SEARCH_API_UPSTREAM LEADERBOARD_API_UPSTREAM HOME_COVERAGE_API_UPSTREAM ARENA_UI_UPSTREAM ARENA_COHORT_API_UPSTREAM ARENA_BATCH_API_UPSTREAM PLAYER_RISK_API_UPSTREAM BASELINE_API_UPSTREAM PERSISTENT_POPULATION_API_UPSTREAM SEASONAL_POPULATION_API_UPSTREAM PROGRESSION_TIMELINE_API_UPSTREAM AXIS_STATISTICS_API_UPSTREAM; do
  desired_api=$(printf '%s\n' "$interpolation" | sed -n "s/^$selector=//p")
  if [ "$selector" = AXIS_STATISTICS_API_UPSTREAM ]; then
    desired_api=${desired_api:-web:3001}
  else
    desired_api=${desired_api:-web:3000}
  fi
  case "$desired_api" in
    web:3000|web:3001) ;;
    *) logger -t tarkovstats-deploy "deploy deferred: invalid $selector selector"; exit 75 ;;
  esac
  # Compare exact, named values and defaults in both running containers before
  # either readiness/recovery or an update. Do not print their environments.
  for routing_cid in "$cid" "$proxy_cid"; do
    [ -n "$routing_cid" ] || continue
    running_value=$(docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "$routing_cid") || exit 75
    running_value=$(printf '%s\n' "$running_value" | sed -n "s/^$selector=//p")
    if [ "$selector" = AXIS_STATISTICS_API_UPSTREAM ]; then
      running_value=${running_value:-web:3001}
    else
      running_value=${running_value:-web:3000}
    fi
    if [ "$running_value" != "$desired_api" ]; then
      logger -t tarkovstats-deploy "deploy deferred: $selector requires coordinated web and Caddy recreation"
      exit 75
    fi
  done
  if [ "$desired_api" = web:3001 ]; then
    desired_rust=true
    case "$selector" in AXIS_STATISTICS_API_UPSTREAM) desired_axis=true;; PLAYER_SEARCH_API_UPSTREAM) desired_search=true;; LEADERBOARD_API_UPSTREAM) desired_leaderboard=true;; SEASONAL_API_UPSTREAM) desired_native=true;; HOME_SHOWCASE_API_UPSTREAM) desired_showcase=true;; HOME_COVERAGE_API_UPSTREAM) desired_home_coverage=true;; ARENA_UI_UPSTREAM) desired_ui=true;; ARENA_COHORT_API_UPSTREAM) desired_arena_cohort=true;; ARENA_BATCH_API_UPSTREAM) desired_arena_batch=true;; PLAYER_RISK_API_UPSTREAM) desired_player_risk=true;; BASELINE_API_UPSTREAM) desired_baseline=true;; PERSISTENT_POPULATION_API_UPSTREAM) desired_population=true;; SEASONAL_POPULATION_API_UPSTREAM) desired_seasonal_population=true;; PROGRESSION_TIMELINE_API_UPSTREAM) desired_timeline=true;; esac
  fi
done
unset interpolation
image_supports_routing() {
  if [ "$desired_native" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-http"}}' "$1")" = seasonal-v1 ] || return 1
  fi
  if [ "$desired_showcase" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-home-showcase"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_home_coverage" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-home-coverage"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_leaderboard" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-leaderboard-reads"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_search" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-player-search"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_ui" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-arena-ui"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_baseline" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-baseline-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_player_risk" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-player-risk-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_arena_cohort" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-arena-cohort-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_arena_batch" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-arena-batch-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_population" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-population-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_seasonal_population" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-seasonal-population-api"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_axis" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-axis-statistics"}}' "$1")" = v1 ] || return 1
  fi
  if [ "$desired_timeline" = true ]; then
    [ "$(docker image inspect --format '{{index .Config.Labels "org.tarkovstats.rust-progression-timeline"}}' "$1")" = v1 ] || return 1
  fi
  return 0
}
state=/var/lib/tarkovstats-deploy
mkdir -p "$state"
chmod 700 "$state"
# Checkout HEAD can advance even when a build is killed. Only the running
# container's immutable build label proves which revision was deployed.
if [ "$deployed" = "$remote" ]; then
  if healthy; then
    rm -f "$state/unhealthy"
    exit 0
  elif [ "$?" -eq 2 ]; then
    logger -t tarkovstats-deploy "proxy configuration or external listener unhealthy; web restart deferred"
    exit 75
  fi
  # Confirm persistent application failure independently of Caddy. Restart the
  # existing image at most once per 15 minutes; never rebuild unchanged code.
  misses=0
  if [ -f "$state/unhealthy" ]; then
    read -r misses < "$state/unhealthy" || true
    case "${misses:-}" in
      ''|*[!0-9]*) misses=0 ;;
    esac
  fi
  misses=$((misses + 1))
  printf '%s\n' "$misses" > "$state/unhealthy"
  if [ "$misses" -lt 3 ]; then
    logger -t tarkovstats-deploy "health probe failed on deployed $remote; skipping rebuild ($misses/3)"
    exit 0
  fi
  # Restarting HTTP-only web cannot interrupt collectors in separate containers.
  # Keep the old guard until the operator installs the isolation configuration.
  if ! docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "$cid" |
      grep -qx 'WEB_BACKGROUND_WORKERS=false'; then
    exec 9>/run/tarkovstats-data-sync.lock
    if ! flock -n 9; then
      logger -t tarkovstats-deploy "web recovery deferred: profile sync or backup active"
      exit 75
    fi
  fi
  last_restart=0
  if [ -f "$state/restarted_at" ]; then
    read -r last_restart < "$state/restarted_at" || true
    case "${last_restart:-}" in
      ''|*[!0-9]*) last_restart=0 ;;
    esac
  fi
  now=$(date +%s)
  if [ "$(( now - last_restart ))" -lt 900 ]; then
    logger -t tarkovstats-deploy "web recovery deferred: restart cooldown on $remote"
    exit 0
  fi
  printf '%s\n' "$now" > "$state/restarted_at"
  rm -f "$state/unhealthy"
  logger -t tarkovstats-deploy "health probe failed $misses times on deployed $remote; restarting existing image"
  compose restart -t 10 web
  exit 0
fi
# This updater can only roll back web. Do not overwrite a split configuration
# with the unmodified Caddyfile or change a container it does not own.
if ! startup_matches_checkout; then
  logger -t tarkovstats-deploy "deploy deferred: Caddy startup file differs from checkout or is unreadable"
  exit 75
fi
proxy_target=$(native_target) || proxy_target=unknown
case "$proxy_target:$desired_rust" in
  web:true|none:false) ;;
  *) logger -t tarkovstats-deploy "deploy deferred: split or unverified proxy requires coordinated rollout"; exit 75 ;;
esac
if [ "$desired_rust" = true ]; then
  # All requested listeners/routes must remain usable after an image rollback.
  if [ -z "$previous_image" ] || ! image_supports_routing "$previous_image"; then
    logger -t tarkovstats-deploy "deploy deferred: Rust routing requires a compatible running rollback image"
    exit 75
  fi
fi
exec 9>/run/tarkovstats-data-sync.lock
if ! flock -n 9; then
  logger -t tarkovstats-deploy "deploy deferred: profile sync or backup active"
  exit 75
fi
if [ -f "$state/retry" ]; then
  read -r failed_revision retry_after < "$state/retry" || true
  case "${retry_after:-}" in
    ''|*[!0-9]*) ;;
    *) if [ "${failed_revision:-}" = "$remote" ] && [ "$(date +%s)" -lt "$retry_after" ]; then exit 0; fi;;
  esac
fi
success=0
tagging=0
starting=0
proxy_reloaded=0
download_dir=
candidate="tarkovstats-web:$remote"
rollback() {
  status=$?
  trap - EXIT HUP INT TERM
  if [ "$success" -ne 1 ]; then
    # A one-minute timer must not repeatedly retry a broken image/deployment.
    if printf '%s %s\n' "$remote" "$(( $(date +%s) + 900 ))" > "$state/retry.tmp"; then
      mv "$state/retry.tmp" "$state/retry" || true
    fi
    git reset --hard "$previous" || true
    if [ "$tagging" -eq 1 ] && [ -n "$previous_image" ]; then
      if ! docker image tag "$previous_image" tarkovstats-web; then
        logger -t tarkovstats-deploy "rollback image tag failed; operator intervention required"
      elif [ "$starting" -eq 1 ] && ! compose up -d --no-build web; then
        logger -t tarkovstats-deploy "web rollback failed; operator intervention required"
      fi
    fi
    if [ "$proxy_reloaded" -eq 1 ]; then
      if [ "$(git rev-parse HEAD)" != "$previous" ] ||
          ! compose exec -T caddy caddy reload --config - --adapter caddyfile < ops/Caddyfile; then
        logger -t tarkovstats-deploy "proxy rollback failed; operator intervention required"
      fi
    fi
    if ! startup_matches_checkout; then
      logger -t tarkovstats-deploy "Caddy startup file not restored; operator intervention required"
    fi
    logger -t tarkovstats-deploy "deploy failed status=$status target=$remote; attempted previous checkout/image restoration"
  elif [ "$starting" -eq 1 ]; then
    # Successful deployments no longer need untagged images from older builds.
    # Preserve the last running image for a later manual rollback first.
    if [ -z "$previous_image" ] || docker image tag "$previous_image" tarkovstats-web-previous; then
      docker image prune -f --filter until=24h >/dev/null || true
    else
      logger -t tarkovstats-deploy "skipped image prune: could not retain previous image"
    fi
  fi
  # Only the latest/previous tags are retained; never prune the last good image.
  docker image rm "$candidate" >/dev/null 2>&1 || true
  if [ -n "$download_dir" ]; then
    rm -f "$download_dir/web.tar.gz" "$download_dir/web.tar.gz.sha256"
    rmdir "$download_dir" || true
  fi
  exit "$status"
}
trap rollback EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Publish the release only after both assets upload. A missing release means
# CI is still building; keep the running container and checkout, retry next tick.
umask 077
download_dir=$(mktemp -d "$state/image.XXXXXX")
asset_url="https://github.com/Namsr/tarkov-stats/releases/download/container-$remote"
if ! curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --connect-timeout 10 --max-time 30 --output "$download_dir/web.tar.gz.sha256" \
  "$asset_url/web.tar.gz.sha256"; then
  success=1
  logger -t tarkovstats-deploy "deploy deferred: ready image unavailable for $remote"
  exit 0
fi
# Reject arbitrary checksum filenames rather than letting them read host files.
checksum=$(cat "$download_dir/web.tar.gz.sha256")
[ "$(printf '%s\n' "$checksum" | wc -l)" -eq 1 ]
printf '%s\n' "$checksum" | LC_ALL=C grep -Eq '^[a-f0-9]{64}  web\.tar\.gz$'
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --connect-timeout 10 --max-time 300 --output "$download_dir/web.tar.gz" \
  "$asset_url/web.tar.gz"
(cd "$download_dir" && sha256sum --check web.tar.gz.sha256)
docker image load --input "$download_dir/web.tar.gz"
image_revision=$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$candidate")
[ "$image_revision" = "$remote" ]
image_supports_routing "$candidate"
# Download staging needs umask 077, but a checkout written under it gets 0600.
# The admission script is bind-mounted and must stay readable for the container
# user, so restore a normal umask before git writes the checkout. The rollback
# reset later in this script writes under the same umask.
umask 022
git merge --ff-only origin/main
# A separate bind mount (or stale inode) may not follow the checkout.
# Restore the checkout without starting the new web or reloading Caddy.
if ! startup_matches_checkout; then
  logger -t tarkovstats-deploy "deploy deferred: changed Caddy startup file requires coordinated rollout"
  exit 75
fi
# The merge only rewrites changed paths. Heal a file that still carries a
# private mode from an earlier deploy, so a restart does not loop on EACCES.
if [ -f "$APP/ops/profile-challenge.mjs" ]; then
  chmod 0644 "$APP/ops/profile-challenge.mjs"
fi
tagging=1
docker image tag "$candidate" tarkovstats-web:latest
starting=1
compose up -d --no-build web
if [ -n "$admission_service" ]; then
  # The admission container runs the bind-mounted script, so a new web image
  # does not require recreating it. Create it only when it is missing.
  compose up -d --no-recreate "$admission_service"
fi
attempt=0
while [ "$attempt" -lt 30 ]; do
  cid=$(container)
  actual=$(docker inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cid" 2>/dev/null || true)
  if [ "$actual" = "$remote" ] && healthy "$proxy_target"; then
    # Bind-mounted Caddyfile changes are not applied by recreating web alone.
    # Reload only after the new Rust listener and the admission service are healthy.
    if ! git diff --quiet "$previous" "$remote" -- ops/Caddyfile; then
      if [ -n "$admission_service" ] && ! wait_admission; then
        logger -t tarkovstats-deploy "deploy deferred: profile admission service is not healthy"
        exit 1
      fi
      proxy_reloaded=1
      compose exec -T caddy caddy reload --config - --adapter caddyfile < ops/Caddyfile
    fi
    # Re-check the active routes against the candidate after reload.
    if ! startup_matches_checkout || ! healthy; then exit 1; fi
    success=1
    rm -f "$state/retry" || true
    logger -t tarkovstats-deploy "deployed $remote"
    exit 0
  fi
  attempt=$((attempt + 1))
  sleep 2
done
exit 1
