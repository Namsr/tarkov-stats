#!/bin/sh
# Keep the original opt-in publications entrypoint; it must never accept another role.
set -eu
[ "${TARKOVSTATS_NATIVE_JOB_ROLE:-}" = averages-progression ] || {
  printf '%s\n' 'explicit native averages-progression role required' >&2
  exit 64
}
exec "$(dirname -- "$0")/run-native-pinned-role.sh" "$@"
