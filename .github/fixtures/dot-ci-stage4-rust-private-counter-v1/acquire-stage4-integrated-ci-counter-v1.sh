#!/bin/bash
set -Eeuo pipefail
umask 077
export PATH="$PATH:/usr/bin:/usr/sbin:/bin" LC_ALL=C
unset SSH_AUTH_SOCK
phase=entry
trap 'rc=$?; printf "STAGE4_CI_HOLD:%s:%s\n" "$phase" "$rc" >&2' ERR
[[ $# == 1 && $1 == --one-draft-stage4-integrated-night ]]
[[ "${RUNNER_ENVIRONMENT:-}" == github-hosted && "${GITHUB_REPOSITORY:-}" == Namsr/tarkov-stats
   && "${GITHUB_ACTIONS:-}" == true && "${GITHUB_EVENT_NAME:-}" == pull_request && "${GITHUB_RUN_ATTEMPT:-}" == 1
   && "${GITHUB_HEAD_REF:-}" == dot-ci-stage4-rust-private-counter-v1
   && "${GITHUB_BASE_REF:-}" == dot-ci-systemd-base-744343a9 && "${GITHUB_REF:-}" =~ ^refs/pull/[0-9]+/merge$ ]]
source=$(realpath -e -- "$(dirname -- "$0")")
printf '%s  %s\n' 26ef4d9b0375c90efc0196c2a2a9136db306da4cbb366502de1e6cc93ebfd105 "$source/offline-nightly-pid1-host-debt-v1.sh" 4736adf9f5ad7809e69edd0dda1cdd5ee03a4213094aecae59de6e921a22878b "$source/offline-nightly-pid1-integrated-debt-v1.py" \
 e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23 "$source/offline-nightly-held-writer-v3.py" ae3c9c8d26338252c17d0b2caad651c419a298f92e0d870047fa41929146072c "$source/offline-nightly-pid1-synthetic-media-counter-v1.mjs" | sha256sum --strict -c >/dev/null
root=$(mktemp -d -- /tmp/ts-stage4-ci-XXXXXXXXXX)
root_identity=$(stat --format=%d:%i -- "$root")
cleanup() {
 local rc=$?
 trap - EXIT INT TERM
 cd -- /
 if [[ $root =~ ^/tmp/ts-stage4-ci-[A-Za-z0-9]{10}$ && -d $root && ! -L $root &&
       $(stat --format=%d:%i -- "$root") == "$root_identity" ]]; then
   rm -rf --one-file-system -- "$root" || rc=75
 else
   rc=75
 fi
 return "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -m 0700 "$root/db" "$root/media"
phase=exact_noble_image
code=$(curl -q --proto '=https' --tlsv1.2 --fail --silent --show-error --connect-timeout 8 --max-time 100 --max-filesize 2147483648 \
       --output "$root/noble.qcow2" --write-out '%{http_code}' \
       'https://cloud-images.ubuntu.com/noble/20261215/noble-server-cloudimg-amd64.img')
[[ $code == 200 && -s $root/noble.qcow2 ]]
printf '%s  %s\n' 8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757 "$root/noble.qcow2" | sha256sum --strict -c >/dev/null
chmod 0400 "$root/noble.qcow2"
phase=runner_tools
sudo timeout --kill-after=5s 110s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 update
sudo timeout --kill-after=5s 135s apt-get -o Acquire::Retries=0 -o Acquire::https::Timeout=15 -o Acquire::http::Timeout=15 \
 --yes --no-install-recommends install qemu-system-x86 qemu-utils cloud-image-utils
phase=exact_rust_candidate_build
rustup toolchain install 1.98.1 --profile minimal
CARGO_PROFILE_DEV_DEBUG=0 cargo +1.98.1 build --locked --manifest-path rust/backend/Cargo.toml
cargo +1.98.1 build --release --locked --manifest-path rust/cohort-worker/Cargo.toml
backend=$(realpath -e -- rust/backend/target/debug/tarkov-backend)
worker=$(realpath -e -- rust/cohort-worker/target/release/tarkov-cohort-worker)
phase=locked_fixture_npm_deps
npm ci
phase=synthetic_source_media
node=$(realpath -e -- "$(command -v node)")
[[ "$node" == /opt/hostedtoolcache/node/24* ]]
sudo /usr/bin/timeout --kill-after=5s 75s /usr/bin/unshare --net /bin/bash -c '
 set -euo pipefail
 [[ $(/usr/sbin/ip -j link show | /usr/bin/python3 -I -B -c "import json,sys; print(\",\".join(x[\"ifname\"] for x in json.load(sys.stdin)))") == lo ]]
 test -z "$(/usr/sbin/ip route show default)"
 exec /usr/bin/setpriv --reuid="$1" --regid="$2" --clear-groups /usr/bin/env -i PATH=/usr/bin:/bin LC_ALL=C \
  RUST_BACKEND_BIN="$3" RUST_COHORT_BIN="$4" "$5" "$6" --emit-synthetic-stage4-db-media "$7"
' first "$(id -u)" "$(id -g)" "$backend" "$worker" "$node" "$source/offline-nightly-pid1-synthetic-media-counter-v1.mjs" "$root/db"
phase=frozen_guest_media
install -m 0555 -- "$backend" "$root/media/tarkov-backend"
install -m 0555 -- "$worker" "$root/media/tarkov-cohort-worker"
install -m 0444 -- "$source/offline-nightly-pid1-integrated-debt-v1.py" "$root/media/guest.py"
install -m 0444 -- "$source/offline-nightly-held-writer-v3.py" "$root/media/held-night-writer.py"
for n in players.db progression.db averages.db cycle; do install -m 0444 -- "$root/db/$n" "$root/media/$n"; done
(cd "$root/media"; sha256sum averages.db cycle guest.py held-night-writer.py players.db progression.db tarkov-backend tarkov-cohort-worker >SHA256SUMS)
pin=$(sha256sum -- "$root/media/SHA256SUMS" | cut -d' ' -f1)
phase=real_pid1_integrated_rust
/usr/bin/timeout --kill-after=10s 470s /bin/bash "$source/offline-nightly-pid1-host-debt-v1.sh" \
  --one-nicless-integrated-rust-night "$root/noble.qcow2" "$root/media" "$pin"
phase=cleanup
cleanup
printf 'STAGE4_CI_NICLESS_REAL_PID1_RUST_COMPLETE\n'
