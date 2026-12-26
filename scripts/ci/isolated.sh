#!/usr/bin/env bash
# Each invocation has a new network namespace, scratch disks and cgroup.
# The transient unit owns the whole process tree, even if its parent times out.
set -euo pipefail
root=$(realpath -e "$1")
profile=$2
shift 2
memory=896 tmp=128 limit=240
mounts=()
case "$profile" in
  cohort) memory=384 ;;
  persistent) tmp=384 limit=720 ;;
  http) ;;
  workers) memory=512 ;;
  smoke|ocr|bot) limit=100 ;;
  *) exit 2 ;;
esac
case "$profile" in
  http|persistent|smoke)
    mounts+=(-p TemporaryFileSystem=/app/.next/cache:rw,nosuid,nodev,noexec,size=32M,uid=65534,gid=65534,mode=0700) ;;
esac
case "$profile" in
  smoke|workers|bot)
    mounts+=(-p TemporaryFileSystem=/data:rw,nosuid,nodev,noexec,size=64M,uid=65534,gid=65534,mode=0700) ;;
esac
node_dir=$(dirname "$(realpath "$(command -v node)")")
exec sudo -n systemd-run --quiet --pipe --wait --collect --service-type=exec \
  --uid=nobody --gid=nogroup --working-directory=/app \
  -p "BindReadOnlyPaths=$root:/app" -p ProtectSystem=strict -p ProtectHome=yes \
  -p "TemporaryFileSystem=/tmp:rw,noexec,nosuid,nodev,size=${tmp}M,mode=1777" \
  -p PrivateNetwork=yes -p PrivateIPC=yes -p PrivateDevices=yes \
  -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p ProtectControlGroups=yes \
  -p "InaccessiblePaths=-/run/docker.sock -/run/containerd" \
  -p "MemoryMax=${memory}M" -p MemorySwapMax=0 -p CPUQuota=50% -p TasksMax=128 \
  -p "RuntimeMaxSec=$limit" -p TimeoutStopSec=15 -p KillMode=control-group \
  --setenv="HOST_NET=$(stat -Lc %i /proc/self/ns/net)" --setenv="HOST_IPC=$(stat -Lc %i /proc/self/ns/ipc)" \
  --setenv=NODE_ENV=production --setenv=NEXT_TELEMETRY_DISABLED=1 \
  --setenv="PATH=$node_dir:/usr/bin:/bin" --setenv=HOME=/tmp \
  --setenv="BENCHMARK_IMAGE_ID=${RUNTIME_DIGEST:-}" --setenv="BENCHMARK_SOURCE_REVISION=$GITHUB_SHA" \
  --setenv="BENCHMARK_PROFILE=$profile" "${mounts[@]}" -- "$@"
