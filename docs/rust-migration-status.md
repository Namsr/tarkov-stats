# Rust migration status

Snapshot: 2026-12-13, status audit only. **Production is not Node-free.**
This is the migration ledger. Each lane needs separate evidence for
implementation, staged tests, a merge, deployment, and actual traffic/job use.

## Current anchors

- GitHub `main`: `ed434cff560d4ad47b9988a472a9d4749f86ab39`.
  [#588](https://github.com/Namsr/tarkov-stats/pull/588) is open/draft,
  `11eb75d08e6ac69a66eb9a4ca57c58ee7a81f629`, 72 commits ahead and 0 behind.
  Its PR workflow succeeded at that SHA. This does not authorize or validate
  deploying the resulting image on the current split VPS configuration.
- #663–667 and #769–788 are open drafts on their intended parents. The newer
  groups cover #668–767 once each. #768 is outside those groups. Do not merge
  an original PR as well as a group that replaces it. #519 search is already
  in #588; #583 must not be added again. Legacy experiments outside the group
  graph are not implicit dependencies or eligible for automatic closure.
- A read-only release check confirmed production is hybrid: the web renderer
  is still Next, a separate Axum process handles selected reads, and some
  background work still requires Node. Do not equate container startup, a
  health response, or a declared selector with actual route or job ownership.
  Keep exact operational inventory, paths and capacity observations in
  the private release checklist, not this public ledger.
- Current site admission still uses Node. The Discord bot may stay in Node as a
  separate service but its API client must work after the cutover. Production
  backup/restore and proxy rollback checks remain release gates.

## What is actually left

| Lane | Built or tested off production | Remaining gate |
|---|---|---|
| public/internal API | #588 and #663–667 establish base Axum endpoints; #773–779 add profiles, rankings, cohorts, favorites statistics and Seasonal helper; #776/#784/#786 cover admin, health, traffic, moderation and payments | Standalone route mapping, method/status/schema parity, real host routing, auth/registration, absence/error/rate limits, browser and private acceptance |
| AXIS | #769–772 cover background, history, player access, OCR and browser/bot/moderator intake; real ONNX/libvips tested on synthetic screenshots | A glibc runtime image with both OCR features, time/memory limits, pinned binary/model/assets, actual authenticated browser and bot intake; keep separate Discord process |
| HTML | Main has 14 Next page entries (including `/average` and `/population` aliases), plus shared layout. Rust Arena HTML is an opt-in pilot; Rust home showcase is an API rather than home HTML | Start shared SSR shell with `/about`; preserve /community, leaderboard/compare, all four profile modes, home, profile, admin, support and AXIS. Preserve request-time metadata, redirect/locale/cookies, fonts, assets, no-JS content and 404/500; verify browser navigation and mobile. No rewrite of browser TS just for its own sake |
| scheduled work | #665–667 writers and collectors; #780–783/#785/#787–788 native ranking/materialization, samples, progression and profile jobs, retries, deadlines, and #782 scratch backup/restore | Deployed host wrappers in `ops/systemd`, `ops/run-background.sh`, `ops/profile-queue.sh`, `ops/materialize-publications.sh` and `ops/backup-db.sh` still invoke legacy Node code. Schedule only one writer per phase, preserving existing lock ownership and Moscow timing. Verify on a safe restored copy |
| analytics retention | #768 standalone candidate: raw request/pageview/auth cleanup with explicit `--apply`, bounded batch, separate from monthly aggregates | Confirm existing schema, required monthly rollups and restore safety. Browser performance has independent seven-day cleanup in the Rust beacon, not in this CLI. Assign exactly one owner for each retention path. Keep off the automatic job chain |
| admission | Deployed site admission/challenge process is Node, used even when API calculations are Rust | Native service or reviewed safe replacement with exactly the admission behavior and timeouts; do not bypass the guard as a migration shortcut |
| runtime / deployment | #588 adds opt-in Alpine API-only image. Older combined Rust-only probe (local tree `5504247`) found routes at 77 unique HTTP addresses corresponding to 88 Next method/path pairs plus 93 focused integrations and 102 Rust tests | OPTIONS discovery is **not** per-method parity or proof of full site. No Caddy, Compose, glibc OCR packaging, restored production-sized DB or VPS resource proof on that run. Require separate staging config, readiness, no fallback, a rollback, and real measurements before going live |

## Review order and production guard

1. **Hold the broad #588 merge for topology review.** It changes Caddy, Compose,
   deployment/health checks, the web image and opt-in publisher logic.
   The split service topology and the checked-in in-web compatibility topology
   must not be interchanged implicitly. Prove the deployed topology and
   selected routes are preserved, or split off a no-activation candidate; a
   green image workflow does not compare the checked-in defaults against the
   actual host. The VPS auto-deploy timer reacts to main; inspect the actual
   pull/build/reload behavior for safe merges and check health after each.
2. Merge only reviewed, safe commits, one at a time with required checks.
   Start at #588 (or a reviewed safe split), then #663 → #664 → #665 → #666
   → #667. Rebase the single child-group commit onto current main after each
   squash; simply changing GitHub's base does not remove replaced ancestors.
3. Main public API chain: #773 → #774 → #775 → #777 → #778. #779 is a side lane
   from #774. From #664 review #769 → #770 → #771 → #772 and #776. #784 and
   #786 depend on #666. Shared test registry/router/Cargo.lock conflicts
   require union and verification, not choosing either branch wholesale.
4. Ops chain from #778: #780 → #781 → #782; #783 is a sibling from #780.
   #785 and #787 follow #783 independently; #788 follows #787. Arena and
   averages share the source-file identity guard: preserve `pub(crate)` when
   both land. Re-run the per-lane fixtures and recovery tests on the final
   integrated state. Keep #768 independent and not scheduled by default.
5. Build a Node-free **staging** image from a matched Rust/glibc toolchain,
   both native binaries and reviewed assets. Next and build-only Node tools
   must not appear in the runtime image. Exercise real proxy and fallback
   semantics, permissions, model initialization and representative user flows.
   Separately prove backup → restore, measure under the deployment resource budget, and
   record an independently executable rollback. Do not rebuild on VPS.
6. Only after explicit production authorization, stage proxy/worker changes,
   compare real traffic and publication revisions, then prove no web process
   uses Next/Node before deleting old code. Docker → systemd is independent.

Update this ledger on every integration wave. Keep the old implementation and
data intact before verified rollback and agreed final cutover.


### First rollout and rollback gate

Do not rely on merging the code to replace the systemd-installed deploy
wrapper. Updating that wrapper and recreating Caddy from the reviewed checkout
need a separate coordinated operation. The existing main image does not carry
the AXIS capability label. With native AXIS selected, the wrapper must defer
rather than assume that image is a compatible fallback.

Before enabling automatic deploys again, stage and verify a separately retained
rollback image and matching Caddy configuration. In an isolated Compose rehearsal,
check both AXIS URL forms on both domains; stop the chosen Rust peer and require
502 with no Next traffic; restore the known-good image and proxy config and
check both again. Confirm Caddy starts with the same config after recreation.
The web-only wrapper intentionally defers a split rollout instead of trying to
roll back a service it does not own.
