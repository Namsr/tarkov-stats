#!/bin/sh
# Local rehearsal only. Never install this as a VPS writer or systemd unit.
set -eu
fail() { printf '%s\n' "$*" >&2; exit 64; }
[ "$#" -ge 2 ] || fail 'usage: run-native-staging-phase.sh SANDBOX PHASE [ARGS...]'
root=$(realpath -e -- "$1") || fail 'staging sandbox is unavailable'
shift
phase=$1
shift
[ "$root" != / ] && [ -f "$root/.tarkov-native-fixture" ] || fail 'explicit staging fixture marker required'
for directory in "$root/data" "$root/state"; do
  [ -d "$directory" ] && [ ! -L "$directory" ] || fail 'staging directories must be real and precreated'
done
backend=${TARKOVSTATS_STAGING_BACKEND:-}
[ -n "$backend" ] && [ -x "$backend" ] || fail 'provide TARKOVSTATS_STAGING_BACKEND'
worker=${TARKOVSTATS_STAGING_WORKER:-}
[ -n "$worker" ] && [ -x "$worker" ] || fail 'provide TARKOVSTATS_STAGING_WORKER'
data=$root/data
state=$root/state
for file in players progression admin-analytics community-reports bans average-publications leaderboards achievement-tempo; do
  [ ! -L "$data/$file.db" ] || fail 'staging database symlinks are not allowed'
done
for file in data-sync.lock parser-refresh.lock parser-refresh.json; do
  [ ! -L "$state/$file" ] || fail 'staging state symlinks are not allowed'
done
export SQLITE_PATH="$data/players.db" PROGRESSION_SQLITE_PATH="$data/progression.db"
export PROGRESSION_DB_PATH="$data/progression.db" ADMIN_ANALYTICS_SQLITE_PATH="$data/admin-analytics.db"
export REPORTS_SQLITE_PATH="$data/community-reports.db" BANS_SQLITE_PATH="$data/bans.db" AVERAGE_PUBLICATION_SQLITE_PATH="$data/average-publications.db"
export LEADERBOARD_SQLITE_PATH="$data/leaderboards.db" ACHIEVEMENT_TEMPO_SQLITE_PATH="$data/achievement-tempo.db"
export NODE_ENV=production RUST_COHORT_BIN="$worker" SQLITE_TMPDIR="$state"
# Real provider access is not part of this fixture. Local mock providers remain
# usable; run the rehearsal in a network-isolated environment as well.
export HTTP_PROXY=http://127.0.0.1:1 HTTPS_PROXY=http://127.0.0.1:1 ALL_PROXY=http://127.0.0.1:1 NO_PROXY=127.0.0.1,localhost,::1
export http_proxy="$HTTP_PROXY" https_proxy="$HTTPS_PROXY" all_proxy="$ALL_PROXY" no_proxy="$NO_PROXY"
number() { case "$1" in ''|*[!0-9]*) fail 'expected a nonnegative integer';; esac; }
locked() { exec flock -n -E 75 "$state/data-sync.lock" "$backend" "$@"; }

case "$phase" in
  index)
    [ "$#" -eq 1 ] || fail 'index requires one mode'
    case "$1" in regular|pve|arena|seasonal) locked sync-nickname-index "$1";; *) fail 'unsupported index mode';; esac
    ;;
  profiles)
    [ "$#" -eq 1 ] || fail 'profiles requires an absolute deadline in milliseconds'
    number "$1"
    export PROFILE_QUEUE_DEADLINE_MS="$1"
    locked run-native-profile-night "$SQLITE_PATH" "$PROGRESSION_SQLITE_PATH" "$state/parser-refresh.json" "$state/parser-refresh.lock"
    ;;
  publications)
    [ "$#" -eq 0 ] || fail 'publications takes no arguments'
    locked run-native-publications "$SQLITE_PATH" "$PROGRESSION_SQLITE_PATH" "$AVERAGE_PUBLICATION_SQLITE_PATH" "$ACHIEVEMENT_TEMPO_SQLITE_PATH" "$RUST_COHORT_BIN"
    ;;
  ranks)
    [ "$#" -ge 3 ] || fail 'ranks requires scope, cutoff and minimum sample'
    scope=$1; cutoff=$2; sample=$3; shift 3
    number "$cutoff"; number "$sample"
    case "$scope" in
      regular|pve)
        [ "$#" -eq 0 ] || fail 'unexpected standard rank arguments'
        locked refresh-leaderboard-standard "$scope" "$SQLITE_PATH" "$LEADERBOARD_SQLITE_PATH" "$cutoff" "$sample"
        ;;
      seasonal)
        [ "$#" -eq 1 ] && [ -n "$1" ] || fail 'Seasonal ranks require an active cycle ID'
        locked refresh-leaderboard-seasonal "$1" "$PROGRESSION_SQLITE_PATH" "$SQLITE_PATH" "$LEADERBOARD_SQLITE_PATH" "$cutoff" "$sample"
        ;;
      arena)
        [ "$#" -eq 3 ] || fail 'Arena ranks require last-hero sample, ARP season and confirmation'
        number "$1"
        [ -n "$2" ] || fail 'Arena ARP season is empty'
        case "$3" in true|false) :;; *) fail 'ARP confirmation must be true or false';; esac
        locked refresh-leaderboard-arena "$SQLITE_PATH" "$LEADERBOARD_SQLITE_PATH" "$cutoff" "$sample" "$1" "$2" "$3"
        ;;
      *) fail 'unsupported rank scope';;
    esac
    ;;
  home-coverage)
    [ "$#" -eq 0 ] || fail 'home coverage takes no arguments'
    locked sample-home-coverage --once
    ;;
  axis)
    [ "$#" -eq 2 ] || fail 'AXIS requires loopback archive and standings fixtures'
    locked run-axis-worker --once --archive-url "$1" --standings-url "$2"
    ;;
  admission)
    [ "$#" -eq 0 ] || fail 'admission takes no arguments'
    export PROFILE_ADMISSION_BIND=127.0.0.1:0
    export TURNSTILE_SITE_KEY=stage-fixture-site-key TURNSTILE_SECRET_KEY=stage-fixture-secret-key
    export PROFILE_CHALLENGE_HOSTS=tarkovstats.online,tarkovstats.ru
    PROFILE_CHALLENGE_SIGNING_KEY=$(printf '%064x' 1)
    PROFILE_ADMISSION_PROXY_KEY=$(printf '%064x' 2)
    export PROFILE_CHALLENGE_SIGNING_KEY PROFILE_ADMISSION_PROXY_KEY
    exec "$backend" serve-profile-admission
    ;;
  backup)
    [ "$#" -eq 1 ] || fail 'backup requires a new staging backup directory name'
    case "$1" in *[!a-zA-Z0-9-]*) fail 'invalid backup name';; esac
    case "$1" in backup-?*) :;; *) fail 'backup name must start with backup-';; esac
    locked archive-sqlite-backup-set --with-publications "$data" "$state/$1"
    ;;
  *) fail 'unsupported native staging phase';;
esac
