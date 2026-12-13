# Rust migration status

Snapshot: December 13–14 integration and validation checkpoint. **Production is not Node-free.**
This is the migration ledger. Each lane needs separate evidence for
implementation, staged tests, a merge, deployment, and actual traffic/job use.

## Current anchors

- GitHub `main`: `b4dda8ec96d09d2f465855aeb0942e7ef782eb92` (#809).
  [#588](https://github.com/Namsr/tarkov-stats/pull/588) is open/draft,
  `11eb75d08e6ac69a66eb9a4ca57c58ee7a81f629`, 72 commits ahead and 3 behind.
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
| HTML | Main still has 14 Next page entries (including aliases) plus shared layout. The integrated Rust candidate serves the full staged site including the four player modes, localized 404 and the legacy redirects; the intentionally closed public AXIS page stays hidden | Review the native SSR packages in their required order and verify route, resource, cookie and browser navigation behavior in the assembled image before selecting it. Browser TypeScript is not rewritten |
| scheduled work | #665–667 writers and collectors; #780–783/#785/#787–788 native ranking/materialization, samples, progression and profile jobs, retries, deadlines, and #782 scratch backup/restore | Deployed host wrappers in `ops/systemd`, `ops/run-background.sh`, `ops/profile-queue.sh`, `ops/materialize-publications.sh` and `ops/backup-db.sh` still invoke legacy Node code. Schedule only one writer per phase, preserving existing lock ownership and Moscow timing. Verify on a safe restored copy |
| analytics retention | #768 is a standalone native Rust command for raw request/pageview/auth cleanup; check is read-only and `--apply` is bounded and separate from monthly aggregates | Confirm existing schema, required monthly rollups and restore safety. Browser performance has independent seven-day cleanup in the Rust beacon, not in this CLI. Assign exactly one owner for each retention path. Keep off the automatic job chain |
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

## December 13–14 integration and validation checkpoint

Production is still hybrid; the current staged site is not a cutover. The
read-only production check confirmed #791's exact revision serving both
health endpoints. #809 has since merged after the full PR gate; its
normal image build and deployment are separate from that result. When the
opt-in native progression writer is selected, failures leave the previous
publication available instead of falling back to Node. The deployment did
not remove the Next renderer, legacy timers or profile-admission service.

### Prepared in review branches

- The newer browser slices are #792, #798–805: Community, Leaderboard,
  Compare, Home, Player, Population, Account, Support and Admin. These reuse
  the browser widgets. They are separate from the server-aggregation,
  collector and AXIS branches that they consume. No browser TypeScript
  rewrite or new public AXIS page: the old public AXIS URL remains hidden.
- #794 supplies the About Rust document; #795 is its isolated Caddy pilot.
  #806 adds opt-in native brand assets and 404; #807 preserves canonical
  308 redirects and repeated query values. #796 is the no-database native
  admission process. #797 rehearses a route-only staging split, not a
  production config replacement. #808 supplies a whole-site loopback Caddy
  configuration and a positive smoke gate.
- #793 built the separately packaged glibc/ONNX/libvips AXIS runtime without
  Node; when assembling the full image, its build context must include the
  shared project-link data and three native embedded brand files, plus the
  generated browser/WASM manifests. A local whole-site tar test is not
  that OCI integration.
- #811 packages the opt-in native Leaderboard document with #798's
  browser asset, using the native APIs in #773 as its base. Other native
  document slices still need their own reviewed integration. #812 adds
  the opt-in bounded cohort worker contract check before readiness.
- #768 is an explicit native raw-retention command, not a Node dependency.
  Check is read-only and apply is bounded; do not install it as an automatic
  task. #810 builds the opt-in v2 backup/restore with the three *publication*
  SQLite files in addition to the five legacy databases. A missing file
  fails closed and legacy restore cannot mistake v2 for a five-file set.
  It does not include operational metrics, separate bot state, or files
  outside those databases; inventory and preserve them separately.

### Actual staging evidence

- Local assembled commit `ae469fd1`: 111 checks through real loopback
  Caddy, 15 document URLs in both languages, protected and hidden routes,
  bundled resources and canonical redirects. The same optimized Rust binary
  served the staged website and its separate admission process. The site
  required a matched worker before readiness. Stopping either Rust service
  produced 502 without Next; a separate, explicit rollback to the previous
  staged package restored service. The relocated runtime used no repository
  tree. Node ran the test harness, never the services.
- The same `ae469fd1` artifacts were then packaged as a local Linux/AMD64
  OCI image over digest-verified Debian trixie-slim. The certificate bundle
  came from Debian's signed package index. Both roles ran as uid/gid 1001
  from that verified image filesystem in isolated namespaces. The 111
  Caddy checks passed again with the same OCR/native-worker/failure
  assertions; an invalid CLI command also exited 2. OCI packaging from
  existing release artifacts was tested, not a source-to-image GitHub
  workflow or a registry deployment.
- The same assembled release passed 12 targeted entry-point checks,
  including OCR intake, the CLI and worker admission. The v2 backup command
  archived and restored all eight synthetic application databases, and
  that assembled release started from the restored copy. Four serving
  responses (player, leaderboard, favorites, AXIS moderation) retained their
  relevant data, including all ten persisted OCR rows. A separate metrics
  rehearsal archived and restored synthetic operational samples and
  compared them through the authenticated endpoint. No production files or
  credentials were used.
- Local CPU-affinity measurements cover only the fixture, not the VPS;
  they do not justify throughput or RAM capacity promises. External Google
  sign-in, a real Turnstile provider, production screenshots and large data
  must each have separate acceptance.

### Remaining release gates

1. Reconcile current main and the still-separate #588 topology before any
   broader merge. A healthy Rust port is not confirmation that the selected
   production upstream or job is Rust. Confirm the slot, route ownership,
   read/write semantics and the time and authority for a staged switch.
2. Build the combined OCI candidate from the reviewed layers, run the proxy
   gate, verify authorization and mock provider contracts, and compare
   production-shaped responses, resource limits and failure/rollback paths.
   Keep the existing deployment and old server available during rehearsal.
3. Inventory the actual independent DB files and job locks before switching
   timers. Verify a recent production-data backup and restore on approved
   storage with adequate space, serving the restored application without
   changing the source. Never create an empty stand-in for an unknown
   publication file. Verify exactly one scheduler/writer per phase.
4. Production route switching, stopping legacy web/worker processes, and
   deleting the old stack still require explicit cutover approval. The
   Discord bot and browser TypeScript are outside that removal; Docker to
   systemd remains a later infrastructure change.
