#!/bin/sh
# Readiness of the exact staged Rust SSR/asset path, with no Node test/runtime requirement.
set -eu
port=${1:-38080}
case "$port" in ''|*[!0-9]*) echo "expected a local staging port" >&2; exit 2;; esac
[ "$port" -ge 1 ] && [ "$port" -le 65535 ] || exit 2
base="http://127.0.0.1:$port"
get() {
  curl --noproxy '*' --fail --silent --show-error --connect-timeout 2 --max-time 8 "$@"
}
health=$(get "$base/healthz")
printf '%s\n' "$health" | grep -Eq '"service"[[:space:]]*:[[:space:]]*"rust-api"'
page=$(get -H 'Accept-Language: en' "$base/about")
printf '%s\n' "$page" | grep -Fq 'page-frame project-page'
printf '%s\n' "$page" | grep -Eq '<html[^>]+lang="en"'
if printf '%s\n' "$page" | grep -Fq '/_next/'; then
  echo "unexpected Next resources in the staged About document" >&2
  exit 1
fi
package=$(printf '%s\n' "$page" | grep -oE '/_rust/arena/[a-f0-9]{64}/tarkov_ui[.]css' | head -n 1)
[ -n "$package" ] || { echo "missing hashed Rust UI package" >&2; exit 1; }
path=${package%/*}
for name in tarkov_ui.css tarkov_ui.js tarkov_ui_bg.wasm; do
  get -o /dev/null "$base$path/$name"
done
get -o /dev/null "$base/tarkovstats-logo.svg"
printf '%s\n' 'Rust staging is ready: health + localized About + hashed UI package + static logo'
