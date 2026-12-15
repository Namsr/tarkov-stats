#!/bin/sh
# Standalone opt-in launcher. Do not put this behind the legacy unit's flock:
# this launcher acquires BOTH existing locks itself, in the same order.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
umask 077
fail() { printf '%s\n' "$*" >&2; exit 64; }
[ "$#" -eq 0 ] || fail 'native job role takes no arguments'
role=${TARKOVSTATS_NATIVE_JOB_ROLE:-}
network=none
network_name=none
tmpfs_size=64m
max_budget=10800
case "$role" in
  averages-progression)
    image=${TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:-}
    revision=${TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION:-}
    volume=${TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:-}
    budget=${TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:-10800}
    ;;
  index-regular|index-pve|index-arena|index-seasonal|profiles-nightly|rank-all|rank-regular|rank-pve|rank-seasonal|rank-arena)
    image=${TARKOVSTATS_NATIVE_IMAGE_ID:-}
    revision=${TARKOVSTATS_NATIVE_REVISION:-}
    volume=${TARKOVSTATS_NATIVE_VOLUME:-}
    case "$role" in
      index-*) max_budget=3600;;
      profiles-nightly) max_budget=18000; tmpfs_size=160m;;
    esac
    budget=${TARKOVSTATS_NATIVE_JOB_TIMEOUT_SECONDS:-$max_budget}
    case "$role" in
      index-*|profiles-nightly)
        network=${TARKOVSTATS_NATIVE_COLLECTION_NETWORK_ID:-}
        printf '%s\n' "$network" | grep -Eq '^[0-9a-f]{64}$' || fail 'exact collector bridge network ID required'
        ;;
    esac
    ;;
  *) fail 'explicit supported native job role required';;
esac
[ "${#image}" -eq 71 ] && printf '%s\n' "$image" | grep -Eq '^sha256:[0-9a-f]{64}$' || fail 'exact locally loaded OCI image ID required'
[ "${#revision}" -eq 40 ] && printf '%s\n' "$revision" | grep -Eq '^[0-9a-f]{40}$' || fail 'exact tested source revision required'
case "$volume" in
  ''|[!A-Za-z0-9]*|*[!A-Za-z0-9_.-]*) fail 'existing native data volume name required';;
esac
[ "${#volume}" -ge 2 ] || fail 'existing native data volume name required'
volume_digest=${TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256:-}
printf '%s\n' "$volume_digest" | grep -Eq '^[0-9a-f]{64}$' || fail 'reviewed local data-volume identity digest required'
case "$budget" in ''|0*|*[!0-9]*) fail 'invalid native job timeout';; esac
[ "${#budget}" -le 5 ] && [ "$budget" -ge 1 ] && [ "$budget" -le "$max_budget" ] ||
  fail 'native role timeout exceeds its bound'

slice=tarkovstats-background.slice
ctl() { timeout --kill-after=3s 10s "$@"; }
exec 9>/run/tarkovstats-data-sync.lock
flock -w 7200 -E 75 9
case "$role" in
  index-seasonal)
    exec 7>/run/tarkovstats-seasonal-sync.lock
    flock -w 3600 -E 75 7
    ;;
  rank-*)
    exec 7>/run/tarkovstats-leaderboard.lock
    flock -w 3600 -E 75 7
    ;;
esac
exec 8>/run/tarkovstats-background-job.lock
flock -n -E 75 8
authority=/run/tarkovstats-native-writes/ready
verify_authority() {
  authority_dir=${authority%/*}
  [ "$(id -u)" = 0 ] || fail 'native writer launcher requires root-owned authority'
  uid=0
  expected="$image $revision $volume"
  [ -d "$authority_dir" ] && [ ! -L "$authority_dir" ] &&
    [ "$(stat -c '%u:%a' -- "$authority_dir")" = "$uid:700" ] &&
    [ -f "$authority" ] && [ ! -L "$authority" ] &&
    [ "$(stat -c '%u:%a' -- "$authority")" = "$uid:600" ] &&
    [ "$(stat -c '%s' -- "$authority")" -eq "$((${#expected} + 1))" ] &&
    [ "$(cat -- "$authority")" = "$expected" ] ||
    fail 'native writer authority missing, unsafe, or for a different immutable release'
}
verify_authority
verify_importer() {
  importer=$(ctl docker --host unix:///var/run/docker.sock container ls --all --filter 'name=^/tarkovstats-public-profile-importer$' --format '{{.ID}}') ||
    fail 'cannot verify importer exclusion under the writer lock'
  [ -z "$importer" ] || exit 75
}
verify_importer
remaining_jobs=$(ctl docker --host unix:///var/run/docker.sock container ls --all \
  --filter 'label=org.tarkovstats.native-job-owner' --format '{{.ID}}') ||
  fail 'cannot verify previous native writer cleanup'
[ -z "$remaining_jobs" ] || {
  printf '%s\n' 'an earlier native writer remains; do not start another role' >&2
  exit 75
}

# Do not validate mutable host resources before a potentially two-hour wait.
[ "$(ctl docker --host unix:///var/run/docker.sock image inspect --format '{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}}' "$image")" = "$image $revision [\"/app/tarkov-backend\"]" ] ||
  fail 'local OCI image is not the pinned native role and revision'
volume_signature() {
  ctl docker --host unix:///var/run/docker.sock volume inspect --format '{{.Name}}|{{.Driver}}|{{.Mountpoint}}|{{.CreatedAt}}' "$volume"
}
volume_stamp=$(volume_signature) || fail 'native data volume is unavailable'
case "$volume_stamp" in "$volume|local|/"*) :;; *) fail 'expected an existing local data volume';; esac
observed_digest=$(printf '%s' "$volume_stamp" | sha256sum)
[ "${observed_digest%% *}" = "$volume_digest" ] || fail 'native data volume differs from the reviewed identity'
network_signature() {
  ctl docker --host unix:///var/run/docker.sock network inspect --format '{{.Id}}|{{.Driver}}|{{.Internal}}|{{.Scope}}|{{.Name}}' "$1"
}
if [ "$network" != none ]; then
  network_stamp=$(network_signature "$network") || fail 'native collector network is unavailable'
  network_name=${network_stamp##*|}
  case "$network_name" in
    ''|bridge|host|none|[!A-Za-z0-9]*|*[!A-Za-z0-9_.-]*) fail 'explicit user-defined collector bridge required';;
  esac
  [ "$network_stamp" = "$network|bridge|false|local|$network_name" ] ||
    fail 'collector must use an existing explicitly selected local egress bridge'
fi
systemctl is-active --quiet "$slice"
[ "$(systemctl show --property=MemoryMax --value "$slice")" = 536870912 ]
[ "$(systemctl show --property=MemorySwapMax --value "$slice")" = 268435456 ]

# An existing container with this private role name is never stopped unless
# this invocation created it. This also fences retries after a Docker failure.
job=tarkovstats-native-$role-job
work=$(mktemp -d "${TMPDIR:-/tmp}/tarkov-native-job.XXXXXXXX")
owner=${work##*.}
# An empty dedicated client config prevents the daemon-local job from
# inheriting Docker user proxy credentials or client context.
DOCKER_CONFIG=$work
export DOCKER_CONFIG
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
        printf '%s\n' 'native job container cleanup failed; operator intervention required' >&2
        status=1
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
# Only these role-specific commands, fixed SQLite paths and allowlisted
# environment names can reach the pinned Rust binary.
set -- --env NODE_ENV=production --env RUST_COHORT_BIN=/app/tarkov-cohort-worker \
  --env SQLITE_PATH=/data/players.db --env PROGRESSION_SQLITE_PATH=/data/progression.db \
  --env SEASONAL_ENABLED --env SEASONAL_CYCLE_ID --env SEASONAL_STARTS_AT --env SEASONAL_ENDS_AT \
  --env SEASONAL_COLLECTION_SOURCE --env SEASONAL_UPSTREAM_CONTRACT --env SEASONAL_PROFILE_URL_TEMPLATE \
  --env SEASONAL_PROFILE_UPDATED_URL --env SEASONAL_PROFILE_INDEX_URL
number() {
  case "$1" in ''|*[!0-9]*) return 1;; esac
  [ "${#1}" -le "$2" ]
}
scope_id() {
  case "$1" in ''|*[!a-zA-Z0-9._-]*) return 1;; esac
  [ "${#1}" -le 128 ]
}
case "$role" in
  averages-progression)
    set -- "$@" --env SEASONAL_UPSTREAM_FIXTURE_CONFIRMED "$image" run-native-publications --without-tempo \
      /data/players.db /data/progression.db /data/average-publications.db /app/tarkov-cohort-worker
    ;;
  index-*)
    index=${role#index-}
    case "$index" in
      regular) source=PLAYER_INDEX_URL;;
      pve) source=PVE_PLAYER_INDEX_URL;;
      arena) source=ARENA_PLAYER_INDEX_URL;;
      seasonal)
        source=SEASONAL_PROFILE_INDEX_URL
        set -- "$@" --env SEASONAL_UPSTREAM_FIXTURE_CONFIRMED
        ;;
    esac
    set -- "$@" --env "$source" "$image" sync-nickname-index "$index"
    ;;
  profiles-nightly)
    # Calculate after writer lock acquisition; a late queue cannot reuse a
    # stale deadline or claim the morning backup/publication window.
    now=$(date +%s)
    end=$(TZ=Europe/Moscow date -d 'today 07:00:00' +%s)
    remaining=$((end - now))
    [ "$remaining" -gt 0 ] || exit 75
    if [ "$budget" -gt "$remaining" ]; then budget=$remaining; fi
    deadline=$(((now + budget) * 1000))
    set -- "$@" --env "PROFILE_QUEUE_DEADLINE_MS=$deadline" \
      --env ARENA_PROFILE_SYNC_DB_BUSY_TIMEOUT_MS --env ARENA_PROFILE_SYNC_LEASE_MS \
      --env ARENA_PROFILE_SYNC_MAX_COMPLETED --env ARENA_PROFILE_SYNC_MAX_RETRIES --env ARENA_PROFILE_SYNC_TIMEOUT_MS \
      --env PLAYER_INDEX_URL --env PVE_PLAYER_INDEX_URL --env ARENA_PLAYER_INDEX_URL \
      --env REGULAR_PROFILE_SYNC_LEASE_MS --env PVE_PROFILE_SYNC_LEASE_MS \
      --env SEASONAL_FEED_MAX_RUN_MS --env SEASONAL_FEED_RPS --env SEASONAL_UPSTREAM_FIXTURE_CONFIRMED \
      "$image" run-native-profile-night /data/players.db /data/progression.db \
      /data/native-parser-refresh.json /data/native-parser-refresh.lock
    ;;
  rank-all)
    # These settings are effective values from the reviewed legacy policy;
    # neither guessed thresholds nor a silently omitted Seasonal scope pass.
    set -- "$@" --env TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS \
      --env TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS --env TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE \
      --env TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE --env TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE \
      --env TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE --env TARKOVSTATS_NATIVE_ARENA_ARP_SEASON \
      --env TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED --env TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY \
      --env TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE \
      --env "NATIVE_RANK_DEADLINE_MS=$(( ($(date +%s) + budget) * 1000 ))" \
      "$image" run-native-ranks /data/players.db /data/progression.db /data/leaderboards.db
    ;;
  rank-*)
    cutoff=${TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:-}; minimum=${TARKOVSTATS_NATIVE_RANK_MIN_SAMPLE:-}
    number "$cutoff" 15 && number "$minimum" 9 || fail 'explicit effective rank cutoff and minimum required'
    case "$role" in
      rank-regular|rank-pve)
        set -- "$@" "$image" refresh-leaderboard-standard "${role#rank-}" /data/players.db /data/leaderboards.db "$cutoff" "$minimum"
        ;;
      rank-seasonal)
        cycle=${SEASONAL_CYCLE_ID:-}
        scope_id "$cycle" || fail 'explicit active Seasonal cycle required'
        set -- "$@" "$image" refresh-leaderboard-seasonal "$cycle" /data/progression.db /data/players.db /data/leaderboards.db "$cutoff" "$minimum"
        ;;
      rank-arena)
        last=${TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE:-}
        season=${TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:-}
        confirmed=${TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED:-}
        number "$last" 9 && scope_id "$season" || fail 'explicit Arena last-hero sample and ARP season required'
        case "$confirmed" in true|false) :;; *) fail 'explicit Arena ARP confirmation required';; esac
        set -- "$@" "$image" refresh-leaderboard-arena /data/players.db /data/leaderboards.db "$cutoff" "$minimum" "$last" "$season" "$confirmed"
        ;;
    esac
    ;;
esac
attempted=true
container=$(ctl docker --host unix:///var/run/docker.sock create --name "$job" --label "org.tarkovstats.native-job-owner=$owner" \
  --pull never --network "$network_name" --restart no --user 1001:1001 \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --cgroup-parent "$slice" --memory 512m --memory-swap 768m --cpus 0.5 --cpu-shares 128 --pids-limit 128 \
  --tmpfs /tmp:rw,noexec,nosuid,nodev,size="$tmpfs_size",mode=1777 \
  --mount "type=volume,source=$volume,target=/data,volume-nocopy" \
  --entrypoint /app/tarkov-backend "$@")
[ "${#container}" -eq 64 ] && printf '%s\n' "$container" | grep -Eq '^[0-9a-f]{64}$' || { container=; fail 'invalid native publication container identity'; }
# Docker create can provision a missing named volume even with pull disabled.
# Verify the resolved /data mount and re-read the original volume identity
# before allowing a writer to start.
mount=$(ctl docker --host unix:///var/run/docker.sock container inspect --format '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Type}} {{.Name}} {{.RW}}{{end}}{{end}}' "$container")
[ "$mount" = "volume $volume true" ] && [ "$(volume_signature)" = "$volume_stamp" ] ||
  fail 'native publication data volume changed during container preparation'
if [ "$network" != none ]; then
  effective_network=$(ctl docker --host unix:///var/run/docker.sock container inspect --format '{{.HostConfig.NetworkMode}}' "$container")
  case "$effective_network" in "$network_name"|"$network") :;; *) fail 'unexpected effective collector network';; esac
  [ "$(network_signature "$network_name")" = "$network_stamp" ] ||
    fail 'native collector network changed during preparation'
fi
# Revalidate the actual desired authority directly before start as well.
verify_authority
verify_importer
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
  *) printf '%s\n' 'native job did not complete successfully' >&2; exit 1;;
esac
