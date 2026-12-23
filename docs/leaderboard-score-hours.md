# Leaderboard performance score with hours

The existing performance score retains its three normalized components: total kills (40%), smoothed K/D (30%), and kills per raid or match (30%). Its logarithmic normalization, mode-specific reference cohort and 20-match smoothing remain unchanged.

The final score is the existing composite multiplied by `hours / (hours + 10)`. This is a confidence adjustment, not a separate rating or a 0–100 scale. The score can exceed 100. Ten hours is the half-strength point; three hours retain 23.08%, one hundred hours retain 90.91%, and seven hundred hours retain 98.59% of the original composite. Increasing hours never lowers the score, and its marginal effect decreases.

All eight scopes calculate this composite: regular PvP, PvE, seasonal PvP, and the five Arena modes. Each keeps its existing reference cohort. The normal minimum sample and activity requirements still apply. Missing, negative or non-finite hours make the composite unavailable; explicit zero hours yields zero points. Arena uses overall Arena hours and counters from the selected Arena mode. Seasonal PvP uses lifetime PvP hours, as before.

The new `score` order is independent of the primary order. PvP, PvE, seasonal PvP and performance-based Arena primary orders use the adjusted composite. BlastGang keeps its primary Best ARP order; Last Hero keeps its primary kills-per-match order. Both also expose the composite score as a separate selectable top. In BlastGang the Score column follows Best ARP, on desktop and in mobile cards.

Raw K/D sorting remains numeric, independent of hours. Zero-death players use their displayed kill count for this order, so 370 sorts ahead of 353 instead of being resolved by account ID. K/D is not the composite score.

## Public-data check, 2026-09-10

Two public PvP top-500 windows (primary and K/D) yielded 676 unique players, including 23 with fewer than ten hours. These are overlapping, top-heavy samples rather than a representative population. Applying only the hours adjustment to their published scores gives:

| Account | Hours | Published score | With hours adjustment |
| --- | --- | --- | --- |
| 10493246 | 703.2 | 418.19 | 412.33 |
| 8008486 | 2018.1 | 377.51 | 375.65 |
| 7584112 | 1001.9 | 373.87 | 370.18 |
| 14790032 | 3.0 | 228.29 | 52.68 |
| 14836465 | 9.4 | 252.00 | 122.10 |

These figures isolate the multiplier, not the exact full-rebuild outcome: rebuilding can update reference values and the published generation may predate the current repository formula. Ten hours is a product setting illustrating the intended strong reduction for new accounts, not a statistically optimal estimate. A high K/D can still contribute a high score; ranking cannot validate implausible upstream counters or establish cheating.

Formula version 3 and metric version 4 force a full rebuild on the next materialization, including reference formulas for BlastGang and Last Hero. Focused requests do not insert freshly calculated values into an older metric generation. Source activity checks, live exclusions, atomic publication and stable account-ID tie-breaking remain in place.

### Standalone personal-rank route

The Axum `GET /api/leaderboard/rank` implementation covers Regular PvP,
PvE, Seasonal PvP, and all Arena modes in both periods. It reads a single publication and applies current
exclusions before returning a position. If the selected player's saved
profile has changed, it runs the same native scorer as the publication and
inserts the player into the published order without modifying the database.
Fresh rows from an older or differently scored publication get an explicit
503 until the compatible Rust writer publishes again. Previously published
matching rows remain readable. The before-PvE Arena period uses the same
historical snapshot rules and can recover Best ARP from verified archived
payloads when not stored directly. The standalone `GET /api/leaderboard?aid=...`
uses the same subject and score, and joins the published top rows and up to
100 neighboring rows for any supported sort or direction. It never writes
the placement into SQLite. Routing and deployment remain unchanged.

### Native leaderboard hover previews

With `RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED=true` the standalone backend
serves `GET /api/leaderboard/preview?mode=arena&aid=...`. It reads the saved
normalized Arena profile, uses the native matched-player and population
comparison jobs, and calculates the same per-mode TSR as the current card.
The dedicated preview lane requires the native cohort executable. It never
fetches the upstream profile or invokes Node for a failed calculation.
With the separate `RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED=true`
flag the same endpoint also serves `mode=pvp-season` for the configured cycle.
It reads the last saved Seasonal profile and shares the native Seasonal
comparison cache, preserving exact PMC stats only for profiles that have
them. `RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED=true` covers Regular
and PvE, including compressed progression snapshots and PvE's saved-profile
alternative. It recovers up to eight recent snapshots, never refreshes from
upstream, and computes matching groups in the native worker. The site proxy
is unchanged. A standalone Rust site with both `RUST_SITE_ENTRY_ENABLED=true`
and `RUST_LEADERBOARD_SSR_ENABLED=true` serves all three card scopes by default,
so its browser can load the cards it displays. API-only pilots remain opt-in;
an explicit per-scope `false` disables that scope even on the standalone site.
