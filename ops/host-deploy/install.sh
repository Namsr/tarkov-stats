#!/bin/bash
# Called over existing administrative access, from the reviewed checkout. No credentials in this package.
set -euo pipefail
umask 022
case "${1:-}" in ""|--prepare-only) ;; *) echo "usage: install.sh [--prepare-only]"; exit 2;; esac
src=$(cd -- "$(dirname -- "$0")" && pwd)
base=/opt/tarkovstats-host/web-releases
lib=/usr/local/lib/tarkovstats-web-deploy
queue=/var/spool/tarkovstats-web-release
test "$(id -u)" = 0
test -x /opt/tarkovstats-host/app/tarkov-backend
test -e /run/lock/tarkovstats-deploy.lock
exec 8</run/lock/tarkovstats-deploy.lock
flock -xn 8 || { echo "Night or another deployment is active; installation deferred" >&2; exit 75; }
# Refuse to overwrite unknown existing bind mounts. Preserve original mount/users, never touch /data.
web_rw=/var/lib/tarkovstats/players:/data:rbind
release_mount=$base/current:/app:rbind
web_ro=$release_mount
app_dropin=/etc/systemd/system/tarkovstats-host-web.service.d/90-app-v3-storage.conf
if [ -f "$app_dropin" ]; then
  # Only the explicitly provisioned dedicated v3 volume is permitted.
  web_rw="$web_rw -/srv/tarkov-app-v3/live:/app-v3-data:rbind"
  if [ -f /run/systemd/system/tarkovstats-host-web.service.d/99-app-v3-volatile-activation.conf ]; then
    launcher=/opt/tarkovstats-host/app-v3-volatile-launch.py
    approval=/run/tarkovstats-app-v3-launch
    web_ro="$release_mount -$launcher:$launcher:rbind -$approval:$approval:rbind -/run/tarkovstats-app-v3-live/verified.json:$approval/source-verified.json:rbind"
  fi
fi
for unit in tarkovstats-host-web.service tarkovstats-host-admission.service; do
  mounts=$(systemctl show -p BindReadOnlyPaths --value "$unit")
  expected_ro=$release_mount
  if [ "$unit" = tarkovstats-host-web.service ]; then expected_ro=$web_ro; fi
  if [ "$mounts" != "$expected_ro" ] && { [ "$expected_ro" != "$release_mount" ] || [ "$mounts" != /opt/tarkovstats-host/app:/app:rbind ]; }; then
    echo "Unexpected mount: $unit"; exit 1
  fi
  rw=$(systemctl show -p BindPaths --value "$unit")
  if [ "$unit" = tarkovstats-host-web.service ]; then test "$rw" = "$web_rw"; else test -z "$rw"; fi
  systemctl is-active --quiet "$unit"
done
test "$(stat -c '%u:%a' /opt/tarkovstats-host)" = '0:755'
install -d -o root -g root -m 755 "$base" "$lib"
test ! -L "$base"
if [ ! -e "$base/current" ]; then ln -s /opt/tarkovstats-host/app "$base/current"; fi
test -L "$base/current"
install -m 644 "$src/host.py" "$lib/host.py"
install -m 755 "$src/receive.py" "$lib/receive.py"
if [ ! -d "$queue" ]; then install -d -m 0700 "$queue"; fi
# Verify baseline using read-only probes before creating either service override.
python3 -I -B -c "import runpy; m=runpy.run_path('$lib/host.py'); m['verify'](m['BASE'].joinpath('current').resolve(strict=True))"
for unit in tarkovstats-host-web.service tarkovstats-host-admission.service; do
  target=/etc/systemd/system/"$unit".d/82-native-web-release.conf
  install -d -m 755 "$(dirname "$target")"
  # systemd resets BOTH read-only and writable binds on an empty BindReadOnlyPaths=.
  printf '%s\n' '[Service]' 'BindReadOnlyPaths=' "BindReadOnlyPaths=$base/current:/app" > "$target"
  if [ "$unit" = tarkovstats-host-web.service ]; then
    printf '%s\n' 'BindPaths=/var/lib/tarkovstats/players:/data' >> "$target"
  fi
done
install -m 644 "$src/tarkovstats-host-web-deploy.service" /etc/systemd/system/
install -m 644 "$src/tarkovstats-host-web-deploy.timer" /etc/systemd/system/
systemctl daemon-reload
test "$(systemctl show -p BindPaths --value tarkovstats-host-web.service)" = "$web_rw"
test "$(systemctl show -p BindReadOnlyPaths --value tarkovstats-host-web.service)" = "$web_ro"
if [ "${1:-}" = --prepare-only ]; then
  systemctl disable --now tarkovstats-host-web-deploy.timer
  echo "Prepared only: web-deploy timer is intentionally inactive."
else
  systemctl enable --now tarkovstats-host-web-deploy.timer
fi
echo "Installed local promote/rollback timer; no website restart; no SSH account created."
