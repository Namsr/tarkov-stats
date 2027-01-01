# Native ingress rehearsal (disposable guest only)

A bounded systemd oneshot, not an installer or production unit. No install section,
timer, external network, host mounts or real credentials. Do not run on the site.
Use an offline x86-64 Linux guest with systemd as PID 1, Python 3.12+ with SQLite,
system CA roots, coreutils, grep, curl, and /usr/bin/caddy (tested with Debian
2.11.2; 2.6.2 rejects the staging file's persist_config directive).

Before boot, place the template in /etc/systemd/system/ in the guest. Put these trusted,
root-owned files in /opt/tarkovstats-native-smoke/ in the image itself, preserving
paths. No links, group/world writes, or mounts at or below /opt:

- scripts/native-rehearsal/run.py
- scripts/smoke-rust-site-staging.sh
- ops/Caddyfile.rust-site-staging
- tarkovstats-REVISION-linux-x86_64.tar.gz (replace REVISION with the exact source SHA)

In that disposable guest only, supply the independently approved 40-hex source
revision and 64-hex digest of the archive. A checksum delivered next to an
untrusted archive is not authorization.

```sh
systemd-analyze verify /etc/systemd/system/tarkovstats-native-smoke@.service
unit="tarkovstats-native-smoke@${REVISION:?}.${SHA256:?}.service"
systemctl start "$unit"
systemctl show "$unit" -p Result -p ExecMainStatus
```

The service extracts to fresh tmpfs, seeds a minimal synthetic saved Regular
profile (101) and tests the existing staging proxy with Rust HTTP and admission.
It also exercises the browser's same-origin leaderboard card URL for PvP,
PvE, all five Arena submodes and a synthetic Seasonal cycle. The missing
profile must get the Rust JSON error with `no-store`, not a plain 404 caused by
an unmounted route; a mismatched Seasonal cycle must get 400. This checks
routing only, not whether real players have sufficient saved stats or cohorts.
The last two 502s are deliberate: after admission stops, both protected routes
must close while health stays up. Expect Result=success and ExecMainStatus=0.
Discard the guest. No authenticated admin, Turnstile verification, OCR, writer
handoff, real database recovery, traffic switch or lasting service is tested.
Admin SSR stays off because enabling the bans API starts write-side repairs.
