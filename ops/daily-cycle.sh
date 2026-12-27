#!/bin/sh
# One daily cycle. Child services own their locks, worker limits and deadlines.
set -eu
umask 077
cycle_day=$(TZ=Europe/Moscow date +%F)
status=0

run_service() {
  printf 'CYCLE_START %s\n' "$1"
  if systemctl start "tarkovstats-$1.service"; then
    printf 'CYCLE_DONE %s\n' "$1"
  else
    status=1
    printf 'CYCLE_FAILED %s\n' "$1" >&2
  fi
}

wait_until() {
  target=$(TZ=Europe/Moscow date -d "$cycle_day $1" +%s)
  printf 'CYCLE_NOT_BEFORE %s %s Europe/Moscow\n' "$cycle_day" "$1"
  while :; do
    remaining=$((target - $(date +%s)))
    [ "$remaining" -gt 0 ] || break
    # Recheck wall time after clock corrections without holding a writer lock.
    [ "$remaining" -le 60 ] || remaining=60
    sleep "$remaining"
  done
}

# The enabled Persistent timer can fire immediately after a reboot. Do not
# let that catch-up reserve a writer lock while the existing site is starting.
# Listing loaded units and requesting loopback health do not start any service.
rust_site_active() {
  units=$(timeout 2s systemctl list-units --type=service --state=running \
    --full --no-legend --no-pager --plain 'tarkovstats-native-runtime@rust-site.service') || return 1
  printf '%s\n' "$units" | awk '
    $1 == "tarkovstats-native-runtime@rust-site.service" &&
    $2 == "loaded" && $3 == "active" && $4 == "running" { live++ }
    END { exit (live != 1) }
  '
}

rust_site_healthy() {
  rust_site_active || return 1
  reply=$(curl -q --silent --show-error --fail --noproxy '*' --max-time 2 \
    --max-filesize 256 --resolve 'tarkovstats.ru:443:127.0.0.1' \
    --write-out '\n%{http_code}' 'https://tarkovstats.ru/healthz' 2>/dev/null) || return 1
  code=${reply##*
}
  body=${reply%
*}
  [ "$code" = 200 ] || return 1
  case "$body" in
    '{"service":"rust-api","status":"ok"}'|'{"status":"ok","service":"rust-api"}')
      rust_site_active ;;
    *) return 1 ;;
  esac
}

# Only the stock native deployment's reviewed drop-in opts into this gate.
# The same installed script is also used by the legacy scheduler.
case "$#" in
  0) require_native=false ;;
  1) [ "$1" = --require-native-site ] || exit 64; require_native=true ;;
  *) exit 64 ;;
esac

if [ "$require_native" = true ]; then
  # For an unready site: 13 two-second sleeps, plus up to three two-second
  # probes per attempt (26–110s configured I/O/sleep budget, plus process
  # overhead; not a wall-clock SLA). Ready sites do not wait. The service has
  # Restart=no, so a deferred exit 75 does not automatically retry this run.
  attempt=0
  while :; do
    if [ "$(TZ=Europe/Moscow date +%F)" != "$cycle_day" ]; then
      printf '%s\n' 'CYCLE_DEFERRED readiness_gate_crossed_cycle_day' >&2
      exit 75
    fi
    if rust_site_healthy; then
      [ "$(TZ=Europe/Moscow date +%F)" = "$cycle_day" ] || {
        printf '%s\n' 'CYCLE_DEFERRED readiness_gate_crossed_cycle_day' >&2
        exit 75
      }
      break
    fi
    attempt=$((attempt + 1))
    if [ "$attempt" -ge 14 ]; then
      printf '%s\n' 'CYCLE_DEFERRED rust_site_not_ready_no_writers_started' >&2
      exit 75
    fi
    sleep 2
  done
fi

# Attempt every index even if one source is unavailable; preserve its old data.
for mode in player seasonal pve arena; do
  run_service "$mode-index-sync"
done

wait_until 02:00:00
# One resumable nightly pass, up to five hours. Errors do not replay the cycle.
run_service profile-queue

wait_until 04:20:00
# Publish saved profiles even when some index/profile jobs left unfinished work.
run_service leaderboard-materialize

wait_until 05:30:00
run_service publications
printf 'CYCLE_SUMMARY status=%s\n' "$status"
exit "$status"
