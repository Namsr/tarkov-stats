#!/bin/bash
set -euo pipefail
umask 077
export PATH=/usr/bin:/bin LC_ALL=C
hold() { printf '%s\n' STAGE5_KVM_HOLD; exit 75; }
[[ $# == 0 ]] || hold
dir=$(dirname -- "$(realpath -e -- "${BASH_SOURCE[0]}")")
src="$dir/stage5-kvm-preflight.c"
[[ -f "$src" && ! -L "$src" && $(stat -c%s -- "$src") -lt 4096 ]] || hold
printf '%s  %s\n' 1ab4bdbe5f8512ebba4d62acf3c81da6a67e2d67c0252ce8d8c8016e857aa0c3 "$src" | sha256sum --strict -c >/dev/null 2>&1 || hold
tmp=$(mktemp -d /tmp/ts-stage5-kvm-XXXXXXXXXX) || hold
cleanup() { rm -f -- "$tmp/smoke"; rmdir -- "$tmp"; }
trap cleanup EXIT
timeout --foreground --kill-after=1s 10s /usr/bin/cc -std=c17 -Wall -Wextra -Werror -O2 "$src" -o "$tmp/smoke" >/dev/null 2>&1 || hold
out=$(timeout --foreground --kill-after=1s 5s "$tmp/smoke" 2>/dev/null) || hold
[[ "$out" == STAGE5_KVM_HLT_OK ]] || hold
printf '%s\n' STAGE5_KVM_HLT_OK
