# TarkovStats APP v2 telemetry: operator checklist (not enabled by a merge)

> Frozen historical v2 proposal. Do not deploy or enable it for 0.6.2. The current write-only v3 candidate and separate release gates are in [APP v3](app-v3/README.md).

APP earns access to the community statistics by explicitly opting into pseudonymous
sharing. Google sign-in is a separate, optional account connection. The APP's own
journal continues to be local; changing the sharing switch does not remove it.
The public TarkovStats profile, rating, and nightly scan are not updated by this
unverified, client-reported sample.

## Before first public ingestion

- Verify an isolated Rust APP compatibility/loopback test and Windows APP
  consent, offline, retry, revision, delete, and account-handoff tests. No real
  player journals should be used for testing. Do not release v2 until the
  backend and the APP wire contracts match.
- Set APP_TELEMETRY_DB to an absolute, dedicated database path on a local mount,
  writable only by the native web service user. The existing production sandbox
  binds the players data directory to /data; provision a distinct file such as
  /data/app-telemetry.db (never substitute a profile database). The default
  without this environment variable is disabled.
- Set APP_TELEMETRY_RESERVE_BYTES after measuring the current site/Night/backup
  peak. The default ingest reserve is 5 GiB. Never disable the reserve merely to
  admit a backlog. Maintain separate operator alerting on available filesystem
  space, SQLite/WAL size, rejected requests and write backlog. Do not publish
  request bodies, authorization headers, secrets, installation identifiers or
  individual reports in logs.
- The APP stores normalized facts indefinitely, with no automatic age expiry.
  The actual capacity is finite. At the reserve limit ingest returns a temporary
  failure and the client's unconfirmed revisions stay locally queued. Plan the
  next storage expansion from measured cardinality and bytes per raid on the
  actual schema, including counter/index overhead, WAL, backup workspace and
  existing service reserve. At 50,000 raids/day the year contains 18.25 million
  new raids; do not assume the previous compact illustrative simulation is a
  guarantee of physical deployed size. A reproducible model from the implemented
  DDL (50k synthetic raids / 5k installations) measured 371.8 / 425.4 / 582.3
  bytes per raid with zero, five and twenty detail rows respectively; about
  6.32 / 7.23 / 9.90 GiB/year before WAL and backups. Run
  python -B scripts/app-telemetry-size.py --raids 50000 independently.
- Treat installation counts/ranks as a non-verified, self-selected sample; one
  participant can have several installations and attacker-controlled clients can
  send false reports. Do not expose/report any individual except the requesting
  installation's own rank/counters. Withhold small-cohort results. Public
  pseudonym/rank display would require separate consent and abuse review.
  For internal audience counts, distinguish enrolled non-revoked installations
  from distinct installations with accepted contributions on a UTC day; do not
  count package download events as actual users.
- Keep the APP ingress and SQLite writer limits independent of Night and the
  profile database. Run realistic 50k/day, burst and offline-backlog synthetic
  trials, check site time budgets and nightly runtime, and validate the low-space
  failure and emergency deletion path. Start with a small voluntary pilot.
- The server-side weapon codes are a pinned, deliberately closed dictionary.
  Unknown OCR values remain unknown; they never become arbitrary strings from the
  client. The catalog does not claim support for every current/future weapon.
  Add public game item labels to both APP/backend dictionaries with explicit
  compatibility tests. Keep all v1 ordinal dictionaries immutable: do not sort or
  remove v1 entries; use an explicit new storage/codebook version when changing
  semantics. Older compressed facts must remain decodable.

## Backups and recovery

The native site backup set has a fixed inventory and does not discover this new
database automatically. Before enabling APP ingestion, extend the verified
off-host backup workflow (PC/independent storage) or add a separately verified
APP backup. Do not change the existing production backup job or retention
without separate authorization.

For a separate APP snapshot, the existing Linux Rust backend exposes the
single-database online archive command; substitute the actual authorized
absolute paths (fresh destination). It snapshots SQLite coherently rather than
copying a live main file without its WAL:

    tarkov-backend archive-sqlite-backup /absolute/app-telemetry.db /private/new-app.db.gz RESERVE_BYTES

Check the archive, transfer using the already-authorized secure backup transport,
validate hashes, restore to a fresh private scratch destination, and run
verify-sqlite-backup on the restored SQLite file. Before treating it as restorable
also verify the APP schema marker, aggregate equality and the absence of
superseded/revoked installations. Keep deletion tombstones/revocation replay
independent of an old database snapshot: restore must not resurrect previously
deleted contributions or credentials. If the tombstone source is missing, keep
ingestion disabled and do not serve historical private statistics until repaired.
A snapshot stored only on the same VPS is not a disaster recovery backup.
Retain approved backup versions independently of the indefinite live telemetry
retention; no automatic deletion of live stats.

Backups include pseudonymous data and verification hashes and are private.
Never publish them, private logs, or raw input. A user-requested deletion must
remove that installation's contributions and corresponding aggregates, revoke its
token, and prevent later recovery from resurrecting them. Retain the minimum
revocation metadata required to prevent replay, never the secret.

## Auth

APP authentication routes are OFF unless APP_DESKTOP_AUTH_ENABLED=1 is
explicitly configured; ordinary website Google auth is unchanged. Before enabling
verify the public origin and the configured client-IP header is overwritten by
the reverse proxy (never trust an Internet-supplied forwarding header).
APP authentication uses the existing website Google browser login plus an
independent, PKCE-protected one-time handoff with confirmation. The APP token
has only app.profile.read; it is not a Google credential, web login cookie,
admin token or telemetry bearer. The current APP session store is bounded and
ephemeral on the backend, expires in 24 hours, and may require a browser login
after server restart; no Gmail, Drive or game login permission is requested.
The client stores its own scoped credential with Windows-user DPAPI; Google login
alone never changes telemetry consent or claims ownership of an AID. Future
verified profile linking and external-provider credentials remain separate.

These checks are a release gate, not evidence that the actual VPS has already
been configured. No service changes, deploys or site data reads are required to
review the PR.