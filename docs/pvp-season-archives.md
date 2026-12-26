# PvP season archives

The public season list comes from `GET /api/seasonal/cycles`. The current season comes from the configured rollout. Earlier seasons come from enabled rows in the progression database's `season_cycles` table. Rust reads the archive catalog at HTTP service startup. Restart that service after changing the catalog. Display names and dates for Kord Breach and Untar Control (December 26, 2026, Moscow time) live in `lib/seasonal/presentation.ts` and do not activate a season.

| Surface | Season selection |
| --- | --- |
| Player profile | An explicit `cycle` wins. Without one, open the configured latest season even if the player has no saved profile. Keep the picker and normal cache-refresh action available on that empty profile. |
| Leaderboard and home top five | Default to the configured season. Use the same cycle for the table, personal rank, previews, full leaderboard and player links. Each season needs its own saved publication. |
| Comparison | Both players, nickname searches, progress and comparison cohorts use one cycle. The URL takes precedence over a saved comparison. |
| Population | Keep the cycle for averages, distributions, achievement baselines and progress. Dynamic 90-day queries for an archive end at the season boundary. |
| Favorites | Keep the saved player, mode and cycle together. Split comparison tables by cycle. |
| Global search and home showcase | Default to the configured season. A player search inside a seasonal comparison uses the selected cycle. |

Archive reads use saved data. They do not fetch current player stats to fill gaps or publish a new historical leaderboard. The live collector, manual capture, report submission and leaderboard publication remain scoped to the configured season. Arena and AXIS have separate calendars.

The approved second-season display ID is `untar-control-s2`. When explicitly activating the new season, use the matching `SEASONAL_CYCLE_ID=untar-control-s2` and `SEASONAL_STARTS_AT=2026-12-26T00:00:00+03:00` after verifying the upstream contract. The display catalog does not enable collection or create a missing profile.

## Checking a rollover

1. Retain the previous cycle's enabled catalog row, saved profiles, snapshots, nickname index and leaderboard publication. Keep the previous population and achievement publications for their respective views.
2. Verify that the season list contains the expected cycles and excludes disabled and future rows. An open-ended archive stops at the next enabled season's start.
3. Use a player present in both seasons. Switch seasons, sort the leaderboard, open a profile, follow its rank link, and compare two players. Check that the selected cycle persists and the older profile cannot be refreshed from the live feed.
4. Repeat with a player absent from the new season. Check that an unpinned URL opens the newest configured season and offers cache refresh, and an explicitly pinned archive still shows its saved profile.
