#!/bin/sh
# Run only inside the unprivileged private systemd unit.
set -eu
[ "$#" -eq 5 ]
[ "$(id -u)" -ne 0 ]
node=$1 backend=$2 worker=$3 outer_netns=$4 outer_run_device=$5
[ "$(id -G | wc -w)" -eq 1 ]
[ ! -e /run/systemd/private ]
[ ! -e /run/dbus/system_bus_socket ]
[ ! -e /run/docker.sock ]
[ ! -e /run/containerd/containerd.sock ]
# v255 can create internal bookkeeping inside the private mount.
# Verify the namespace sees a different device than the host /run.
run_device=$(stat -c %d /run)
[ "$run_device" != "$outer_run_device" ]
awk '$5=="/run" {split($0, halves, " - "); split(halves[2], fs, " ");
       good=($4=="/" && $6 ~ /(^|,)ro(,|$)/ && fs[1]=="tmpfs")}
     END {exit !good}' /proc/self/mountinfo
# Only the four listed OS control sockets are within this promise; this
# diagnostic is not a sandbox for arbitrary, untrusted code.
inner_netns=$(readlink /proc/self/ns/net)
[ "$inner_netns" != "$outer_netns" ]
[ "$(awk -F: 'NR > 2 {gsub(/[[:space:]]/, "", $1); print $1}' /proc/self/net/dev)" = lo ]
grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
awk -v path="$PWD" '$5=="/" || path==$5 || index(path,$5"/")==1 {if(length($5)>=n){n=length($5);opts=$6}} END {exit (opts ~ /(^|,)ro(,|$)/ ? 0 : 1)}' /proc/self/mountinfo
[ -x "$node" ]
[ -x "$backend" ]
[ -x "$worker" ]
[ -f public/_rust/arena/manifest.json ]
fixture_stat=$(stat -f -c '%T %S %b' "$PWD/fixture")
set -- $fixture_stat
[ "$#" -eq 3 ]
[ "$1" = tmpfs ]
[ "$(($2 * $3))" -eq 67108864 ]
tmp=$(mktemp -d "$PWD/fixture/tarkov-arena-host.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
env -i PATH=/usr/bin HOME="$tmp" TMPDIR="$tmp" NODE_ENV=production \
  SQLITE_PATH="$tmp/rust-arena-runtime-smoke.db" \
  AVERAGE_PUBLICATION_SQLITE_PATH="$tmp/rust-arena-runtime-cache.db" \
  RUST_API_BIND=127.0.0.1:3001 RUST_COHORT_BIN="$worker" \
  RUST_REQUIRE_COHORT_CONTRACT=true ARENA_UI_UPSTREAM=web:3001 \
  SEASONAL_ENABLED=false AVERAGE_PUBLICATIONS_ENABLED=false "$backend" >"$tmp/backend.log" 2>&1 &
pid=$!
finish() {
  rc=$?
  kill -TERM "$pid" 2>/dev/null || true
  wait "$pid" || true
  if [ "$rc" -ne 0 ]; then printf "%s\n" "Arena fixture or Rust listener failed" >&2; fi
  rm -rf -- "$tmp"
  exit "$rc"
}
trap finish EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
env -i PATH=/usr/bin HOME="$tmp" TMPDIR="$tmp" \
  SQLITE_PATH="$tmp/rust-arena-runtime-smoke.db" \
  RUST_UI_RUNTIME_FIXTURE=true ARENA_UI_UPSTREAM=web:3001 \
  AVERAGE_PUBLICATIONS_ENABLED=false \
  RUST_HTTP_URL=http://127.0.0.1:3001 \
  "$node" --experimental-strip-types --experimental-sqlite scripts/verify-rust-http-runtime.mjs --arena-ui
kill -0 "$pid"
