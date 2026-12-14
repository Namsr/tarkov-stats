#!/bin/sh
# Standalone opt-in launcher. Do not put this behind the legacy unit's flock:
# this launcher acquires BOTH existing locks itself, in the same order.
set -eu
fail() { printf '%s\n' "$*" >&2; exit 64; }
[ "$#" -eq 0 ] || fail 'native publications role takes no arguments'
[ "${TARKOVSTATS_NATIVE_JOB_ROLE:-}" = averages-progression ] ||
  fail 'explicit native averages-progression role required'
image=${TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:-}
revision=${TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION:-}
volume=${TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:-}
budget=${TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:-10800}
[ "${#image}" -eq 71 ] && printf '%s\n' "$image" | grep -Eq '^sha256:[0-9a-f]{64}$' || fail 'exact locally loaded OCI image ID required'
[ "${#revision}" -eq 40 ] && printf '%s\n' "$revision" | grep -Eq '^[0-9a-f]{40}$' || fail 'exact tested source revision required'
case "$volume" in
  ''|[!A-Za-z0-9]*|*[!A-Za-z0-9_.-]*) fail 'existing native data volume name required';;
esac
[ "${#volume}" -ge 2 ] || fail 'existing native data volume name required'
case "$budget" in ''|*[!0-9]*) fail 'invalid native publications timeout';; esac
[ "${#budget}" -le 5 ] && [ "$budget" -ge 1 ] && [ "$budget" -le 10800 ] ||
  fail 'native publications timeout must be 1..10800 seconds'

slice=tarkovstats-background.slice
ctl() { timeout --kill-after=3s 10s "$@"; }
exec 9>/run/tarkovstats-data-sync.lock
flock -w 7200 -E 75 9
exec 8>/run/tarkovstats-background-job.lock
flock -n -E 75 8

# Do not validate mutable host resources before a potentially two-hour wait.
[ "$(ctl docker --host unix:///var/run/docker.sock image inspect --format '{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}}' "$image")" = "$image $revision [\"/app/tarkov-backend\"]" ] ||
  fail 'local OCI image is not the pinned native role and revision'
volume_signature() {
  ctl docker --host unix:///var/run/docker.sock volume inspect --format '{{.Name}}|{{.Driver}}|{{.Mountpoint}}|{{.CreatedAt}}' "$volume"
}
volume_stamp=$(volume_signature) || fail 'native data volume is unavailable'
case "$volume_stamp" in "$volume|local|/"*) :;; *) fail 'expected an existing local data volume';; esac
systemctl is-active --quiet "$slice"
[ "$(systemctl show --property=MemoryMax --value "$slice")" = 536870912 ]
[ "$(systemctl show --property=MemorySwapMax --value "$slice")" = 268435456 ]

# An existing container with this private role name is never stopped unless
# this invocation created it. This also fences retries after a Docker failure.
job=tarkovstats-native-averages-progression-job
work=$(mktemp -d "${TMPDIR:-/tmp}/tarkov-native-publications.XXXXXXXX")
owner=${work##*.}
attempted=false
attached=
container=
cleanup() {
  status=$?
  trap - EXIT HUP INT TERM
  if [ "$attempted" = true ]; then
    if [ -z "$container" ]; then
      identity=$(ctl docker --host unix:///var/run/docker.sock container inspect --format '{{.Id}} {{index .Config.Labels "org.tarkovstats.native-job-owner"}}' "$job" 2>/dev/null) || identity=
      case "$identity" in *" $owner") container=${identity% *};; esac
    fi
    if [ -n "$container" ]; then
      # Signal the Rust binary, wait for its child cleanup, then force-remove
      # only our container if graceful stop could not finish.
      timeout --kill-after=3s 30s docker --host unix:///var/run/docker.sock stop -t 25 "$container" >/dev/null 2>&1 || true
      if ! ctl docker --host unix:///var/run/docker.sock rm -f "$container" >/dev/null 2>&1; then
        printf '%s\n' 'native publications container cleanup failed; operator intervention required' >&2
        [ "$status" -ne 0 ] || status=1
      fi
    fi
  fi
  if [ -n "$attached" ]; then
    kill "$attached" 2>/dev/null || true
    wait "$attached" 2>/dev/null || true
  fi
  rmdir "$work" || true
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
attempted=true
container=$(ctl docker --host unix:///var/run/docker.sock create --name "$job" --label "org.tarkovstats.native-job-owner=$owner" \
  --pull never --network none --restart no --user 1001:1001 \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --cgroup-parent "$slice" --memory 512m --memory-swap 768m --cpus 0.5 --pids-limit 128 \
  --tmpfs /tmp:rw,noexec,nosuid,nodev,size=64m \
  --mount "type=volume,source=$volume,target=/data,volume-nocopy" \
  --env NODE_ENV=production --env RUST_COHORT_BIN=/app/tarkov-cohort-worker \
  --env SEASONAL_ENABLED --env SEASONAL_CYCLE_ID --env SEASONAL_STARTS_AT --env SEASONAL_ENDS_AT \
  --env SEASONAL_COLLECTION_SOURCE --env SEASONAL_UPSTREAM_CONTRACT --env SEASONAL_PROFILE_URL_TEMPLATE \
  --env SEASONAL_PROFILE_UPDATED_URL --env SEASONAL_PROFILE_INDEX_URL --env SEASONAL_UPSTREAM_FIXTURE_CONFIRMED \
  --entrypoint /app/tarkov-backend "$image" run-native-publications --without-tempo \
  /data/players.db /data/progression.db /data/average-publications.db /app/tarkov-cohort-worker)
[ "${#container}" -eq 64 ] && printf '%s\n' "$container" | grep -Eq '^[0-9a-f]{64}$' || { container=; fail 'invalid native publication container identity'; }
# Docker create can provision a missing named volume even with pull disabled.
# Verify the resolved /data mount and re-read the original volume identity
# before allowing a writer to start.
mount=$(ctl docker --host unix:///var/run/docker.sock container inspect --format '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Type}} {{.Name}} {{.RW}}{{end}}{{end}}' "$container")
[ "$mount" = "volume $volume true" ] && [ "$(volume_signature)" = "$volume_stamp" ] ||
  fail 'native publication data volume changed during container preparation'
timeout --kill-after=5s "${budget}s" docker --host unix:///var/run/docker.sock start --attach "$container" &
attached=$!
status=0
wait "$attached" || status=$?
attached=
[ "$status" -eq 0 ] || exit "$status"
# Make successful completion contingent on the actual exited container.
# No logs, phase payload or health probe can substitute for its exit status.
exit_info=$(ctl docker --host unix:///var/run/docker.sock container inspect --format '{{.State.Running}} {{.State.ExitCode}}' "$container")
case "$exit_info" in
  'false 0') exit 0;;
  'false 75') exit 75;;
  *) printf '%s\n' 'native publications did not complete successfully' >&2; exit 1;;
esac
