#!/bin/sh
# A positive whole-site probe, not a production or data-restore verification.
set -eu
port=${1:-38080}
player=${2:-}
case "$port" in ''|*[!0-9]*) echo "expected a local staging port" >&2; exit 2;; esac
[ "$port" -ge 1 ] && [ "$port" -le 65535 ] || exit 2
case "$player" in ''|*[!0-9]*) echo "expected a staged fixture player ID" >&2; exit 2;; esac
[ "${#player}" -le 15 ] || exit 2
base="http://127.0.0.1:$port"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
body="$tmp/body"
headers="$tmp/headers"
assets="$tmp/assets"
: >"$assets"
fail() { printf '%s\n' "$*" >&2; exit 1; }
probe() {
  path=$1
  want=$2
  shift 2
  got=$(curl --noproxy '*' --proto '=http' --silent --show-error \
    --connect-timeout 2 --max-time 12 --max-filesize 5242880 -o "$body" -D "$headers" \
    -w '%{http_code}' -H 'Host: tarkovstats.online' "$@" -- "$base$path") || fail "staging probe failed: $path"
  [ "$got" = "$want" ] || fail "staging probe $path returned $got, expected $want"
}
probe /healthz 200
grep -Eq '"service"[[:space:]]*:[[:space:]]*"rust-api"' "$body" || fail "wrong health service"
for lang in ru en; do
  for path in / /about /community /leaderboard /compare /population /population/regular \
    /population/pve /population/arena /population/pvp-season \
    "/player/$player" "/player/regular/$player" "/player/pve/$player" /profile /support; do
    probe "$path" 200 -H "Cookie: lang=$lang" -H 'Accept: text/html'
    grep -Eq "<html[^>]+lang=\"$lang\"" "$body" || fail "missing localized document: $path ($lang)"
    grep -Fq '/_rust/arena/' "$body" || fail "missing Rust assets: $path"
    if grep -Eiq '/_next/|__NEXT_DATA__|self[.]__next_f' "$body"; then
      fail "unexpected Next assets: $path"
    fi
    if grep -Eiq 'https?://[^" <>]+/_rust/' "$body"; then fail "non-local Rust asset: $path"; fi
    grep -Eo '/_rust/(arena|client/[a-z]+)/[0-9a-f]{64}/[a-zA-Z0-9_.-]+[.](js|css|wasm|webp)' "$body" >>"$assets" ||
      fail "no versioned Rust assets: $path"
  done
done
LC_ALL=C sort -u "$assets" >"$tmp/unique-assets"
test -s "$tmp/unique-assets" || fail "no Rust assets to check"
while IFS= read -r asset; do
  probe "$asset" 200
  case "$asset" in
    *.js) mime='(text|application)/javascript' ;;
    *.css) mime='text/css' ;;
    *.wasm) mime='application/wasm' ;;
    *.webp) mime='image/webp' ;;
    *) fail "unexpected asset type: $asset" ;;
  esac
  grep -Eiq "^Content-Type: *$mime([;[:space:]]|$)" "$headers" ||
    fail "wrong asset MIME: $asset"
  test -s "$body" || fail "empty asset: $asset"
  if head -c 1024 "$body" | grep -Eiaq '<!doctype[[:space:]]+html|<html([[:space:]]|>)'; then
    fail "HTML response for asset: $asset"
  fi
done <"$tmp/unique-assets"
# Access control and old routing stay observable from the same listener.
probe /admin 404
probe /axis-league 404 -H 'Accept: text/html'
probe /internal/profile-admission 404
probe "/__profile-check?return=%2Fplayer%2Fregular%2F$player" 200
grep -Fq 'cf-turnstile' "$body" || fail "wrong admission service"
probe '/average/pve?x=1&x=2' 308
tr -d '\r' < "$headers" | grep -qi '^Location: /population/pve?x=1&x=2$' || fail "wrong population redirect"
probe '/average/arena?x=1&x=2' 308
tr -d '\r' < "$headers" | grep -qi '^Location: /population/arena?x=1&x=2$' || fail "wrong Arena redirect"
probe /missing-fixture-page 404 -H 'Accept: text/html'
grep -iq '^X-Robots-Tag: noindex' "$headers" || fail "missing native 404 policy"
probe /api/missing-fixture-route 404 -H 'Accept: application/json'
if grep -Fq '<html' "$body"; then fail "unmatched API was rendered as HTML"; fi
probe "/api/player/profile?mode=regular&aid=$player&cycle=persistent" 200 -H 'Accept: application/json'
if ! grep -Eq '"capture"[[:space:]]*:' "$body"; then fail "missing saved profile contract"; fi
for path in /favicon.ico /icon.svg /tarkovstats-logo.svg /header-icons.svg; do probe "$path" 200; done
printf '%s\n' 'Rust whole-site staging ready: RU/EN pages, protected profiles, native API, redirects and assets'
