# TarkovStats APP v2 telemetry: operator checklist (not enabled by a merge)

APP earns access to the community statistics by explicitly opting into pseudonymous
sharing. Google sign-in is a separate, optional account connection. The APP's own
journal continues to be local; changing the sharing switch does not remove it.
The public TarkovStats profile, rating, and nightly scan are not updated by this
unverified, client-reported sample.

## Before first public ingestion

- Verify an isolated Rust APP compatibility/loopback test and Windows APP
  consent, offline, retry, revision, withdrawal and deletion of own contribution, and account-handoff tests. No real
  player journals should be used for testing. Do not release v2 until the
  backend and the APP wire contracts match.
- Follow the [dedicated storage and recovery runbook](app-storage/README.md).
  Both APP_TELEMETRY_ENABLED=1 and an absolute APP_TELEMETRY_DB are required;
  a configured DB path alone never opens routes. Pre-provision a separate
  file with the explicit initializer. Never point it at site profile data.
  Allow 12 GiB per year at 50,000 raids/day plus WAL, headroom and backups.
  Track actual growth and expand in advance. Keep the 5 GiB default reserve.
- Sharing requires explicit disclosure of indefinite retention. Turning sharing
  off stops future uploads. A participant may separately request deletion of
  their entire contribution. This removes their individual facts and all
  associated statistical contributions and revokes their credential. No age TTL.
  Keep tokens, identifiers, private payloads and backup sets out of public logs.
- Treat installation counts/ranks as a non-verified, self-selected sample; one
  participant can have several installations and attacker-controlled clients can
  send false reports. Do not expose/report any individual except the requesting
  installation's own rank/counters. Withhold small-cohort results. Public
  pseudonym/rank display would require separate consent and abuse review.
  For internal audience counts, distinguish enrolled non-revoked installations
  from distinct installations with accepted contributions on a UTC day; do not
  count package download events as actual users.
  The five-installation suppression is not an anonymity guarantee: Sybil
  registrations and overlapping map/role/party filters can expose small cells
  through differencing. Before real shared aggregate traffic, approve explicit
  anti-abuse/privacy controls and test overlapping filter and Sybil attempts;
  keep ingestion and aggregate routes disabled meanwhile.
- Keep the APP ingress and SQLite writer limits independent of Night and the
  profile database. Run realistic 50k/day, burst and offline-backlog synthetic
  trials, check site time budgets and nightly runtime, and validate the low-space
  failure and offline recovery path. Start with a small voluntary pilot.
- The server-side weapon codes are a pinned, deliberately closed dictionary.
  Unknown OCR values remain unknown; they never become arbitrary strings from the
  client. The catalog does not claim support for every current/future weapon.
  Add public game item labels to both APP/backend dictionaries with explicit
  compatibility tests. Keep all v1 ordinal dictionaries immutable: do not sort or
  remove v1 entries; use an explicit new storage/codebook version when changing
  semantics. Older compressed facts must remain decodable.

## Local release checks for APP telemetry

These are functional guardrails for unverified desktop reports. A valid
installation credential establishes continuity for one installation. It cannot
establish unique players, actual game outcomes or correct OCR within range.
Keep this sample separate from official profile statistics and risk scoring.

- The registration handler shares the APP auth source parser. Require the
  trusted reverse proxy to overwrite TRUSTED_IP_HEADER (default X-Real-IP)
  and restrict direct backend access. Verify this in staging before rollout.
  The per-process window allows eight registration requests per IPv4 address
  or IPv6 /64 per minute, including retries. Missing or invalid sources share
  one bucket. Large shared networks may see delays. Source keys stay in the
  in-memory limiter until the next window reset. Watch 429s during the pilot.
- The per-minute ceilings are 600 registration requests, 120 requests per
  installation and 30,000 overall per process. Daily SQLite quotas cover
  20,000 new registrations, 5,000 changed reports per installation and
  1,000,000 across all installations per UTC receive day. These are safety
  ceilings, not measured throughput. There is also a 512 raid limit per
  installation per raid day. No quotas certify a real player.
- Concurrent admission covers body reading, decoding and SQLite work.
  At most 32 slots, 512 KiB per POST, 25 seconds to read the body and
  two seconds waiting for the database gate. Confirm proxy limits and
  response codes with the native web sandbox before pilot traffic.
- Exact retries do not consume daily revision quota. A stale revision
  cannot replace a newer one. A conflicting equal revision rejects the
  whole transaction. Quota errors also roll back the entire batch.
  Desktop handles HTTP 413 through single-record isolation and respects
  daily 429 Retry-After with jitter while the process remains running.
- New and updated reports use the original fingerprint for retry checks.
  Implausible OCR counts within the accepted wire format become unknown
  before archival and projection. This includes kill totals below an
  observed row index. Multiple hits per shot remain valid. Invalid schema,
  private fields and out-of-contract values still reject the packet.
  Existing archives are unchanged. Recheck normalization and backups when
  expanding OCR limits or codebooks.

Run cargo test --locked --offline app_ in rust/backend, the APP storage
tests in the recovery runbook, and cargo test --locked --offline sync::
in the companion desktop checkout. These checks use synthetic data.

## Backups and recovery

The native site backup has a fixed inventory. Use the separate
[APP snapshot, monitoring and restore procedure](app-storage/README.md).
Require a successful off-host restore drill before public ingestion.
An operator credential block preserves historical statistics (status 1).
Authenticated withdrawal removes the contribution and records a tombstone
(status 2). A later restore must replay all confirmed withdrawals/blocks
from an independently verified authoritative source before opening routes.
Ordinary copy verification is not authorization to reopen from a stale backup.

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