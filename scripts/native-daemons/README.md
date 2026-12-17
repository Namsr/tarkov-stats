# Native web and admission daemon staging

These are **offline staging templates**, not production units. They add no
installer, enable hook, start dependency, timer, writer, Caddy edit, or
fallback to Node. Keep them out of production. Use a disposable Linux
systemd guest with no NIC, host mounts, real credentials or production data.

Both roles select the **same** explicit `REVISION.SHA256` instance: a
40-character Git commit and a 64-character SHA-256 of its exact native CI
archive. On a trusted staging computer, generate a receipt with:

```sh
python3 -I -B launch.py attest "$release_id" "$locally_verified_ci_archive"
```

Supply the revision and expected archive digest independently; a checksum
found beside an untrusted archive is not an approval. The command emits a
receipt only after verifying the archive digest, member inventory, source
revision, and every manifest hash. It does not extract or install anything.

In the disposable guest image, fixtures provide these prerequisites:

- Root-controlled `/opt/tarkovstats-native-daemons/launch.py` and the complete
  verified archive extracted to `/opt/tarkovstats-native-daemons/$release_id/`
  with the attested stdout saved as its `RECEIPT`. No symlinks, hardlinked
  files, or group/world-writable ancestors. Never replace a running release
  directory in place; use a new instance for a new archive.
- Distinct local system accounts/groups `ts-stage-web` and
  `ts-stage-admission`. Only web can access the synthetic, private
  `/var/lib/tarkovstats-native-daemons/web` state directory. The release
  mounts read-only; admission has no access to that data tree.
- Separate root-owned, mode-0600 credential sources
  `/etc/tarkovstats-native-daemons/web.env` and
  `/etc/tarkovstats-native-daemons/admission.env` inside a root-only directory.
  `LoadCredential` exposes each file only to its unit; the release contains no
  secrets. Format is literal `KEY=value` (no shell quoting, expansion, or
  duplicate keys; blank lines and comments beginning with `#` allowed). Rust
  presently consumes the keys via its process environment; keep the units in
  separate identities as a result.
- Web settings for synthetic SQLite/JSON locations under the private web
  directory, Rust-only page/API selectors, and fixture credentials. The
  launcher forces the loopback listener, release-matched cohort worker and
  startup cohort contract regardless of any stale values in the credential.
  For the fixture leave admin SSR, its write-side ban repair, OCR, and
  background publication off.
- Admission-only settings: `PROFILE_ADMISSION_PROXY_KEY`,
  `PROFILE_CHALLENGE_SIGNING_KEY`, `PROFILE_CHALLENGE_HOSTS`,
  `TURNSTILE_SITE_KEY`, and `TURNSTILE_SECRET_KEY` as specified in the backend
  README. Only the separate staging Caddy identity gets the derived proxy tag.
  Listener addresses are fixed at web `127.0.0.1:38081`, admission
  `127.0.0.1:38082`. Caddy for the fixture is the existing loopback-only
  `ops/Caddyfile.rust-site-staging`, on `127.0.0.1:38080`.

Before exec, each unit verifies the attested manifest and whole staged
inventory; the root staging owner is the trust boundary. The Python entry
point is replaced by the Rust executable in the same PID. Web needs
`/usr/bin/nice` for its native cohort process (coreutils); neither role
starts Node. systemd owns
lifecycle and restart limits, not a wrapper process. `Type=exec` alone is
**not** readiness: probe the listeners and Caddy, including the existing
whole-site staging script, after start. Explicit stop stays stopped and
neither role requires or restarts the other. Guest-only boot wiring can
request both identities from the same test target; no such boot wiring
ships in either template.

## Before a live candidate can be evaluated

- The checked-in Compose Caddy reaches `web:3000` and
  `profile-challenge:3119` over a Docker network. A container's loopback
  cannot reach host loopback. Choose and rehearse the actual replacement
  ingress boundary (e.g., tested host-native Caddy, retaining the real TLS
  state). From the actual proxy namespace, verify both backend sockets,
  correct header replacement, host/IP handling, both domain policies and
  private endpoint behavior without adding a public Rust bind or a Next
  upstream. A green fixture proves none of those production details.
- Provide an independently verified, coherent restore of real state,
  preflight the native read/write contracts and ownership of each SQLite
  file plus WAL/SHM and side-state, and prove writer fencing, reboot ordering
  and bounded rollback. Establish native admin/repair, OCR, OAuth, challenge
  verification and actual external egress separately; the offline test
  never turns them on with real data or credentials.
- Define deployment and durable boot admission explicitly after those
  prerequisites pass. Fresh fixture boot is not a retained live restart or
  proof that a production path should be enabled.
