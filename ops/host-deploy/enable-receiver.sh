#!/bin/bash
# Owner-authorized one-time registration. The upload key is deliberately unable to run arbitrary commands.
set -euo pipefail
umask 022
test "$(id -u)" = 0
key="$(cat)"
[[ "$key" =~ ^ssh-ed25519\ [A-Za-z0-9+/=]+(\ [A-Za-z0-9_.-]+)?$ ]]
printf '%s\n' "$key" | ssh-keygen -lf /dev/stdin >/dev/null
shell=/usr/local/lib/tarkovstats-web-deploy/receive.py
user=tarkov-release-receiver
home=/var/lib/tarkovstats-web-receiver
queue=/var/spool/tarkovstats-web-release
test -f /usr/local/lib/tarkovstats-web-deploy/receive.py
if ! id "$user" >/dev/null 2>&1; then
  useradd --system --no-create-home --user-group --home-dir "$home" --shell "$shell" "$user"
fi
test "$(getent passwd "$user" | cut -d: -f6-7)" = "$home:$shell"
test "$(id -Gn "$user")" = "$user"
for db in /var/lib/tarkovstats/players/*.db; do
  if runuser -u "$user" -- test -r "$db"; then echo "Receiver could read a production DB; refusing key" >&2; exit 1; fi
done
install -d -m 755 -o root -g root "$home" "$home/.ssh"
install -d -m 700 -o "$user" -g "$user" "$queue"
tmp="$(mktemp "$home/.ssh/new-XXXXXX")"; trap 'rm -f -- "$tmp"' EXIT
printf 'restrict,command="/usr/bin/python3 -I -B /usr/local/lib/tarkovstats-web-deploy/receive.py" %s\n' "$key" >"$tmp"
if [ -e "$home/.ssh/authorized_keys" ] && ! cmp -s "$tmp" "$home/.ssh/authorized_keys"; then
  echo "Existing different key; rotate explicitly" >&2; exit 1
fi
install -o root -g root -m 644 "$tmp" "$home/.ssh/authorized_keys"
