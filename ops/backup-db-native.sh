#!/bin/sh
# Opt-in host wrapper. No timer changes; run only inside an externally enforced writer fence.
set -eu
umask 077
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
required='players bans progression community-reports admin-analytics leaderboards average-publications system-metrics'
die() { printf '%s\n' "$*" >&2; exit 1; }
trusted_dir() {
  [ -d "$1" ] && [ ! -L "$1" ] && [ "$(realpath -e -- "$1")" = "$1" ] &&
    [ "$(stat -c '%u:%a' -- "$1")" = "$(id -u):700" ]
}
inventory() {
  d=$1
  [ -d "$d" ] && [ ! -L "$d" ] || return 1
  marker="$d/.complete-v3"
  [ -f "$marker" ] && [ ! -L "$marker" ] || return 1
  [ ! -e "$d/.complete" ] && [ ! -L "$d/.complete" ] || return 1
  [ ! -e "$d/.complete-v2" ] && [ ! -L "$d/.complete-v2" ] || return 1
  names=$required
  if printf 'tarkovstats-sqlite-backup-v3\nachievement-tempo=present\n' | cmp -s - "$marker"; then
    names="$names achievement-tempo"
  elif printf 'tarkovstats-sqlite-backup-v3\nachievement-tempo=absent\n' | cmp -s - "$marker"; then
    [ ! -e "$d/achievement-tempo.db.gz" ] && [ ! -L "$d/achievement-tempo.db.gz" ] || return 1
  else
    return 1
  fi
  for name in $names; do
    f="$d/$name.db.gz"
    [ -f "$f" ] && [ ! -L "$f" ] && [ -s "$f" ] || return 1
  done
}
case "${1:-}" in
  --check-age)
    [ "$#" -eq 2 ] || exit 64
    trusted_dir "$2" || die 'backup directory must be a canonical owner-only directory'
    latest=0
    now=$(date +%s)
    for set in "$2"/backup-native-*; do
      inventory "$set" || continue
      ts=$(stat -c %Y -- "$set/.complete-v3")
      [ "$ts" -le "$now" ] || continue
      if [ "$ts" -gt "$latest" ]; then latest=$ts; fi
    done
    age=$((now - latest))
    printf 'NATIVE_BACKUP_STATUS latest_completed=%s age_seconds=%s\n' "$latest" "$age"
    [ "$latest" -gt 0 ] && [ "$age" -le 129600 ]
    exit $?
    ;;
  --archive) [ "$#" -eq 6 ] || exit 64;;
  *) exit 64;;
esac
backend=$2 source=$3 backups=$4 receipt=$5 locks=$6
trusted_dir "$backups" && trusted_dir "${receipt%/*}" || die 'backup and fence directories must be canonical and owner-only'
[ -d "$source" ] && [ "$(realpath -e -- "$source")" = "$source" ] || die 'source must be an existing canonical directory'
case "$backups/" in "$source/"*) die 'backups must be outside the live data directory';; esac
[ -f "$backend" ] && [ -x "$backend" ] && [ "$(realpath -e -- "$backend")" = "$backend" ] || die 'exact installed native executable required'
# The lock directory is an operator-controlled existing directory shared with the writer units.
[ -d "$locks" ] && [ "$(realpath -e -- "$locks")" = "$locks" ] || die 'shared lock directory must exist and be canonical'
[ "$(stat -c %u -- "$locks")" = "$(id -u)" ] || die 'shared lock directory must belong to invoking account'
receipt_seen=
verify_fence() {
  [ -f "$receipt" ] && [ ! -L "$receipt" ] &&
    [ "$(stat -c '%u:%a' -- "$receipt")" = "$(id -u):600" ] || die 'missing or unsafe writer fence receipt'
  [ "$(stat -c %s -- "$receipt")" -le 16384 ] || die 'writer fence receipt is oversized'
  observed=$(sha256sum -- "$receipt") || die 'cannot read writer fence receipt'
  [ -z "$receipt_seen" ] || [ "$observed" = "$receipt_seen" ] || die 'writer fence changed during the job'
  receipt_seen=$observed
  read -r expiry < "$receipt" || die 'missing writer fence deadline'
  case "$expiry" in ''|*[!0-9]*) die 'invalid writer fence deadline';; esac
  [ "${#expiry}" -le 11 ] && [ "$expiry" -gt "$(date +%s)" ] || die 'writer fence expired'
  identity=$(stat -c '%d:%i' -- "$source")
  digest=$(sha256sum -- "$backend")
  printf '%s\ntarkovstats-writers-fenced-v1\n%s\n%s\n%s\n' "$expiry" "$source" "$identity" "${digest%% *}" |
    cmp -s - "$receipt" || die 'writer fence receipt does not match chosen source'
  # The executable hash can be expensive. Check the original receipt and the
  # actual clock again afterwards, immediately before the caller can publish.
  [ "$(sha256sum -- "$receipt")" = "$receipt_seen" ] || die 'writer fence changed during the job'
  [ "$expiry" -gt "$(date +%s)" ] || die 'writer fence expired'
}
verify_fence
exec 6>"$backups/.native-backup.lock"
flock -n -E 75 6
# Caller must not already hold these locks. These cover runner jobs, not
# HTTP, AXIS, metrics or other writers: external refusal is still essential.
for lock in data-sync leaderboard background-job; do
  f="$locks/tarkovstats-$lock.lock"
  [ ! -L "$f" ] && { [ ! -e "$f" ] || [ -f "$f" ]; } || die 'unsafe shared lock file'
done
exec 9>"$locks/tarkovstats-data-sync.lock"
flock -n -E 75 9
exec 7>"$locks/tarkovstats-leaderboard.lock"
flock -n -E 75 7
exec 8>"$locks/tarkovstats-background-job.lock"
flock -n -E 75 8
verify_fence

stage=$(mktemp -d "$backups/.native-backup-stage.XXXXXXXX")
stage_id=$(stat -c '%d:%i' -- "$stage")
cleanup() {
  # Only remove the private directory we just created, never a previous set.
  if [ -d "$stage" ] && [ ! -L "$stage" ] &&
      [ "$(stat -c '%d:%i' -- "$stage")" = "$stage_id" ]; then
    rm -rf -- "$stage"
  fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
stamp=$(date -u +%Y%m%dT%H%M%SZ)
set_name="backup-native-$stamp-${stage##*.}"
pending="$stage/$set_name"
remaining=$((expiry - $(date +%s)))
[ "$remaining" -gt 0 ] || die 'writer fence expired before archive'
timeout -k 5s "${remaining}s" "$backend" archive-sqlite-backup-set --cutover-inventory "$source" "$pending"
inventory "$pending" || die 'incomplete v3 archive; previous retained'
for db in $names; do
  remaining=$((expiry - $(date +%s)))
  [ "$remaining" -gt 0 ] || die 'writer fence expired before verification'
  timeout -k 5s "${remaining}s" gzip -t -- "$pending/$db.db.gz"
done
verify_fence
mv -T --no-clobber -- "$pending" "$backups/$set_name"
[ ! -e "$pending" ] || die 'backup destination collision'
sync "$backups"
printf 'NATIVE_BACKUP_COMPLETE %s\n' "$set_name"

# Retention is intentionally manual and independent of archive success.
