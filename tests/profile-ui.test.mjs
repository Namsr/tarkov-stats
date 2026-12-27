import assert from "node:assert/strict";
import { access, readFile } from "node:fs/promises";
import { createRequire, stripTypeScriptTypes } from "node:module";
import test from "node:test";

test("the Regular profile overview retains known zeroes and safely omits missing snapshot values", async () => {
  const { regularProfileCards, regularProfileOverview } = await import("../lib/regular-profile-overview.ts");
  const overview = regularProfileOverview({
    nickname: "StoredPlayer",
    pvpStatsKnown: false,
    pmcKdRatio: 12,
    regularRiskInputs: { survived: null },
    pmcSurvivalRate: 55,
    pmcRaids: 0,
    hoursPlayed: 1234,
  });
  assert.deepEqual(overview, { nickname: "StoredPlayer", pmcKdRatio: null, pmcSurvivalRate: null, pmcRaids: 0, hoursPlayed: 1234 });
  assert.deepEqual(regularProfileCards(overview, (key) => key, "en").map(({ value, suffix }) => [value, suffix]), [
    ["common.notAvailable", undefined], ["common.notAvailable", undefined], [0, undefined], ["1,234", undefined],
  ]);
  const legacy = regularProfileOverview({ nickname: "Legacy", pmcKdRatio: 0, pmcSurvivalRate: 0 });
  assert.deepEqual(regularProfileCards(legacy, (key) => key, "ru").map(({ value, suffix }) => [value, suffix]), [
    [0, undefined], [0, "%"], ["common.notAvailable", undefined], ["common.notAvailable", undefined],
  ]);
});

// Cut one declaration out of a source file so an assertion about it cannot be
// satisfied by unrelated code further down. An unbounded gap between an anchor
// and the claim only proves the two tokens co-occur somewhere in the file in
// that order, which is how a matches() comparing the wrong field passed its own
// test. Same slice-then-assert shape tests/stored-first-profile.test.mjs uses;
// the two indexOf asserts are what stop a missing anchor from silently slicing
// the last character of the file.
function sliceDeclaration(source, start, end) {
  const from = source.indexOf(start);
  assert.ok(from >= 0, `no declaration starts with ${JSON.stringify(start)}`);
  const to = source.indexOf(end, from);
  assert.ok(to > from, `${JSON.stringify(end)} is missing after ${JSON.stringify(start)}`);
  return source.slice(from, to);
}

test("sparse Regular and PvE profile cards keep missing counts distinct from zero", async () => {
  const source = await readFile("components/RegularPlayer.tsx", "utf8");
  const messages = JSON.parse(await readFile("lib/i18n/messages.json", "utf8"));
  const helper = source.includes("function formatStoredCount(")
    ? sliceDeclaration(source, "function formatStoredCount(", "function LegacyPlayer(") : "";
  const raid = sliceDeclaration(source, "  const raidStats:", "  // MissingInAction");
  const progression = sliceDeclaration(source, "  const progressionStats:", "  const skills:");
  const overview = sliceDeclaration(source, "    const regularOverviewCards", "    const regularStatistics");
  const visibility = sliceDeclaration(source, "  const pvpStatsKnown", "  const raidStats:");
  const { profileCards, regularProfileCards, regularProfileOverview, profileNumber } = await import("../lib/regular-profile-overview.ts");
  const render = Function("stats", "mode", "lang", "t", "regularProfileCards", "regularProfileOverview", "profileCards", "profileNumber",
    stripTypeScriptTypes(helper + visibility + raid + progression + overview) +
      "\nreturn [...raidStats, ...progressionStats, ...regularOverviewCards];");
  const counters = {
    totalKills: "player.totalKills", killedPmc: "player.pmcKills", deaths: "player.deaths",
    experience: "player.experience", hoursPlayed: "metric.hours",
  };
  for (const lang of ["en", "ru"]) {
    const t = (key) => messages[lang][key];
    const valueFor = (cards, field) => cards.find(({ label }) => label === t(counters[field]))?.value;
    for (const mode of ["regular", "pve"]) {
      const shown = Object.keys(counters);
      const renderCards = (stats) => render(stats, mode, lang, t, regularProfileCards, regularProfileOverview, profileCards, profileNumber);
      const raidValue = (stats, key) => renderCards(stats).find(card => card.label === t(key))?.value;
      const raids = { totalKills: 2557, killedPmc: 254, survivedRaids: 234, pmcKdRatio: 1.012, kdRatio: 10.187 };
      assert.equal(raidValue(raids, "player.nonPmcKills"), (2303).toLocaleString());
      assert.equal(raidValue(raids, "player.survivedRaids"), "234");
      assert.equal(raidValue(raids, "player.kdAll"), (10.19).toLocaleString(lang));
      assert.equal(raidValue(raids, "player.pmcKd"), (1.01).toLocaleString(lang));
      assert.equal(raidValue({ ...raids, killedPmc: 2557 }, "player.nonPmcKills"), "0");
      for (const changes of [{ killedPmc: null }, { killedPmc: 3000 }, { pvpStatsKnown: false }]) {
        assert.equal(raidValue({ ...raids, ...changes }, "player.nonPmcKills"), t("common.notAvailable"));
      }
      for (const absent of [{}, ...[null, NaN, Infinity, "1234"].map((value) =>
        Object.fromEntries(shown.map((field) => [field, value])))]) {
        const cards = renderCards({ nickname: "StoredPlayer", ...absent });
        for (const field of shown) assert.equal(valueFor(cards, field), t("common.notAvailable"), field);
      }
      const zeros = renderCards(Object.fromEntries(shown.map((key) => [key, 0])));
      for (const field of shown) assert.equal(valueFor(zeros, field), field === "hoursPlayed" ? 0 : (0).toLocaleString(), field);
      const value = 12345.6;
      const present = Object.fromEntries(shown.map((key) => [key, value]));
      const formatted = renderCards(present);
      for (const field of shown) assert.equal(valueFor(formatted, field),
        field === "hoursPlayed" ? value.toLocaleString(lang, { maximumFractionDigits: 0 }) : value.toLocaleString(), field);
      const unknownPvp = renderCards({ ...present, pvpStatsKnown: false });
      assert.equal(valueFor(unknownPvp, "killedPmc"), t("common.notAvailable"));
      assert.equal(valueFor(unknownPvp, "totalKills"), value.toLocaleString());
    }
  }
});

test("regular risk polling skips stale scores, verifies identity, and stops after unmount", async () => {
  const source = await readFile("components/RegularPlayer.tsx", "utf8");
  const ts = createRequire(import.meta.url)("typescript");
  const declaration = sliceDeclaration(source, "async function pollRegularRisk(", "interface Props");
  const compiled = ts.transpileModule(declaration, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const identity = { aid: 42, mode: "regular", cycleId: "persistent" };
  for (const [responses, current, expected, calls] of [
    [[{ identity, risk: null }, { identity, risk: { score: 80, profileUpdatedAt: 99 } }, { identity, risk: { score: 70, profileUpdatedAt: 100 } }], true, [70], 3],
    [[{ identity: { ...identity, aid: 43 }, risk: { score: 90, profileUpdatedAt: 100 } }], true, [], 1],
    [[{ identity, risk: { score: 90, profileUpdatedAt: 100 } }], false, [], 0],
  ]) {
    let fetched = 0;
    const poll = new Function("fetch", "setTimeout", `${compiled}; return pollRegularRisk;`)(
      async (_url, options) => {
        assert.equal(options.cache, "no-store");
        return { ok: true, json: async () => responses[fetched++] };
      },
      (fn) => fn(),
    );
    const scores = [];
    await poll({ aid: 42, profileUpdatedAt: 100, isCurrent: () => current, onRisk: (risk) => scores.push(risk.score) });
    assert.deepEqual(scores, expected);
    assert.equal(fetched, calls);
  }
});

test("regular polling starts immediately, waits for slower jobs and skips only fresh matching risk", async () => {
  const source = await readFile("components/RegularPlayer.tsx", "utf8");
  const ts = createRequire(import.meta.url)("typescript");
  const compiled = ts.transpileModule(sliceDeclaration(source, "async function pollRegularRisk(", "interface Props"), { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const delays = [];
  let requests = 0;
  const poll = new Function("fetch", "setTimeout", `${compiled}; return pollRegularRisk;`)(
    async () => ({ ok: true, json: async () => {
      requests++;
      return { identity: { aid: 42, mode: "regular", cycleId: "persistent" }, risk: requests === 6 ? { score: 50, profileUpdatedAt: 100 } : null };
    } }),
    (fn, delay) => { delays.push(delay); fn(); },
  );
  const scores = [];
  await poll({ aid: 42, profileUpdatedAt: 100, isCurrent: () => true, onRisk: (risk) => scores.push(risk.score) });
  assert.deepEqual(delays, [0, 500, 1000, 2000, 4000, 8000]);
  assert.deepEqual(scores, [50]);
  const start = source.indexOf('    if ((mode !== "regular" && mode !== "pve") || !stats) return;');
  const end = source.indexOf("  const refreshProfile =", start);
  assert.ok(start > 0 && end > start);
  const effect = ts.transpileModule(`function effect() { ${source.slice(start, end).split("  }, [aid, mode, stats, serverRisk]);")[0]} }`, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const fresh = { aid: 42, mode: "regular", cycleId: "persistent", profileUpdatedAt: 100, freshnessAt: Date.now() };
  for (const [risk, expected] of [[fresh, 0], [{ ...fresh, aid: undefined }, 0], [null, 1], [{ ...fresh, aid: 43 }, 1], [{ ...fresh, profileUpdatedAt: 99 }, 1], [{ ...fresh, freshnessAt: Date.now() - 6 * 60 * 60 * 1000 }, 1]]) {
    let calls = 0;
    const run = new Function("mode", "stats", "serverRisk", "aid", "pollRegularRisk", "setServerRisk", `${effect}; return effect;`)("regular", { profileUpdatedAt: 100 }, risk, "42", () => { calls++; }, () => {});
    const cleanup = run();
    cleanup?.();
    assert.equal(calls, expected);
  }
});

test("regular gauge keeps the statistical server score and exposes its evidence", async () => {
  const [source, profile] = await Promise.all([
    readFile("components/CheaterScore.tsx", "utf8"),
    readFile("components/RegularPlayer.tsx", "utf8"),
  ]);
  assert.match(source, /if \(!stats \|\| mode === "regular"\)/);
  assert.match(source, /value\.availability === "partial"/);
  assert.match(source, /<details[\s\S]*?<summary[\s\S]*?focus-visible:outline/);
  assert.match(source, /cheater\.ownerP20/);
  assert.match(source, /cheater\.window/);
  assert.match(profile, /mode === "regular" \? serverRisk : serverRisk \?\? progressionRisk/);
});

test("public risk preserves evidence and represents unavailable internal zero as no score", async () => {
  const source = await readFile("lib/player-profile-view.ts", "utf8");
  const ts = createRequire(import.meta.url)("typescript");
  const declaration = sliceDeclaration(source, "export function toPublicRiskView(", "export function buildSeasonalProfileViewModel(");
  const compiled = ts.transpileModule(declaration, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } }).outputText;
  const exports = {};
  new Function("exports", compiled)(exports);
  const input = { score: 0, tier: "low", availability: "unavailable", profileUpdatedAt: 100, evaluatedAt: 200, factors: [] };
  const empty = exports.toPublicRiskView(input, { aid: 42, mode: "regular", cycleId: "persistent" });
  assert.equal(empty.score, null);
  assert.equal(empty.tier, null);
  assert.equal(empty.available, false);
  const factor = { key: "ach_early", achievementId: "kappa", points: 85, value: 100, cohortMean: 2000, cohortN: 40, ownerHoursP20: 1000, hoursMultiplier: 2.8 };
  const partial = exports.toPublicRiskView({ ...input, score: 85, tier: "severe", availability: "partial", factors: [factor] }, { aid: 42, mode: "regular", cycleId: "persistent" });
  assert.equal(partial.score, 85);
  assert.equal(partial.available, true);
  assert.equal(partial.availability, "partial");
  for (const [key, value] of Object.entries(factor)) assert.equal(partial.factors[0][key], value);
  assert.equal(partial.profileUpdatedAt, 100);
});

test("cached persistent profiles must match the requested account, mode, and cycle", async () => {
  const source = await readFile("components/RegularPlayer.tsx", "utf8");
  const declaration = sliceDeclaration(source, "function matchesCachedProfileIdentity(", "function viewModelAchievementItems(");
  const ts = createRequire(import.meta.url)("typescript");
  const compiled = ts.transpileModule(declaration, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const matches = new Function(`${compiled}; return matchesCachedProfileIdentity;`)();

  for (const mode of ["regular", "pve"]) {
    const response = { identity: { aid: 1265971, mode, cycleId: "persistent" } };
    assert.equal(matches(response, "1265971", mode), true);
    assert.equal(matches({ identity: { ...response.identity, aid: 1265972 } }, "1265971", mode), false);
    assert.equal(matches({ identity: { ...response.identity, mode: mode === "pve" ? "regular" : "pve" } }, "1265971", mode), false);
    assert.equal(matches({ identity: { ...response.identity, cycleId: "another-cycle" } }, "1265971", mode), false);
    assert.equal(matches({}, "1265971", mode), false);
    assert.equal(matches(undefined, "1265971", mode), false);
  }
  assert.match(source, /const initialResponse = matchesCachedProfileIdentity\(cachedResponse, aid, mode\)/);
  assert.match(source, /const cached = matchesCachedProfileIdentity\(cachedResponse, aid, mode\)/);
});

test("favorites are global by AID while mode widgets project the preferred link into their current identity", async () => {
  const context = await readFile("lib/favorites/context.tsx", "utf8");
  const route = await readFile("app/api/favorites/route.ts", "utf8");
  const store = await readFile("lib/db.ts", "utf8");
  const schema = await readFile("lib/favorites-schema.ts", "utf8");
  const panel = await readFile("components/ProgressionPanel.tsx", "utf8");
  const radar = await readFile("components/PlayerRadarComparison.tsx", "utf8");

  // matches() is the only thing that decides which favourite a mutation touched,
  // so the AID comparison is asserted inside matches() and nowhere else.
  const matches = sliceDeclaration(
    context,
    "function matches(favorite: Favorite, aid: number): boolean {",
    "export function FavoritesProvider",
  );
  assert.match(matches, /return favorite\.aid === aid;/);
  assert.doesNotMatch(context, /favorite\.mode === id\.mode|favorite\.cycleId === id\.cycleId/);
  assert.match(context, /body: JSON\.stringify\(\{ aid, nickname, mode: id\.mode, cycle: id\.cycleId \}\)/);
  assert.ok((context.match(/if \(!res\.ok\) throw new Error\(\)/g) ?? []).length >= 4);
  assert.ok((context.match(/await refresh\(\)/g) ?? []).length >= 4);

  // The identity parsed from the request body has to be the one that reaches the
  // store, and both live in POST. The old gap was satisfied by a route that
  // pinned every account as regular/persistent.
  const post = sliceDeclaration(route, "export async function POST(", "export async function DELETE(");
  assert.match(post, /const identity = parseIdentity\(body\.mode, body\.cycle\);/);
  assert.match(post, /store\.add\(\s*g\.sub,\s*aid,[\s\S]{0,200}identity\s*\)/);
  assert.match(route, /store\.remove\(g\.sub, aid\)/);
  assert.ok((route.match(/Storage unavailable/g) ?? []).length >= 3);
  assert.match(route, /store\.setMain\(g\.sub, aid\)/);
  assert.match(route, /store\.setNote\(g\.sub, aid, clean\(body\.note, NOTE_MAX\)\)/);
  assert.doesNotMatch(route, /store\.(?:remove|setMain|setNote)\(g\.sub, aid,[^)]*identity/);

  // The per-user cap is a condition on the INSERT itself, not a count that lives
  // somewhere below it. The gap is capped at 400; the real distance is 231.
  const insertSql = sliceDeclaration(
    schema,
    "export const FAVORITE_INSERT_SQL",
    "export const FAVORITE_SET_MAIN_SQL",
  );
  assert.match(insertSql, /INSERT OR IGNORE INTO favorites[\s\S]{0,400}COUNT\(DISTINCT aid\)/);
  assert.match(schema, /SET is_main = CASE WHEN aid = \? THEN 1 ELSE 0 END/);
  assert.match(schema, /throw new Error\("Favorite insert was ignored unexpectedly"\)/);
  assert.equal((store.match(/prepare\(FAVORITE_INSERT_SQL\)/g) ?? []).length, 1);
  assert.equal((store.match(/prepare\(FAVORITE_SET_MAIN_SQL\)/g) ?? []).length, 1);
  assert.match(store, /favoriteInsertResult\(inserted\.changes/);
  assert.equal((store.match(/DELETE FROM favorites WHERE user_sub = \? AND aid = \?/g) ?? []).length, 1);
  assert.equal((store.match(/UPDATE favorites SET note = \? WHERE user_sub = \? AND aid = \?/g) ?? []).length, 1);
  assert.equal((store.match(/UPDATE favorites SET nickname = \? WHERE user_sub = \? AND aid = \?/g) ?? []).length, 1);

  for (const source of [panel, radar]) {
    assert.match(source, /favorites\.filter\(\(favorite\) => favorite\.aid !== aid\)/);
    assert.doesNotMatch(source, /favorite\.mode === mode && favorite\.cycleId === cycleId/);
  }
  assert.match(panel, /mode,\s*cycle: cycleId,\s*aid: String\(favorite\.aid\)/);
  assert.match(radar, /aid: String\(effectiveFavoriteAid\),\s*mode,\s*cycle: cycleId/);
  assert.match(radar, /const nextStats = payload\.comparisonStats \?\? payload\.stats/);
  assert.doesNotMatch(radar, /payload\.viewModel\?\.comparison \?\? payload\.stats/);
});

test("the favourites identity assertion rejects a matches() that compares the wrong field", async () => {
  const source = await readFile("lib/favorites/context.tsx", "utf8");
  const matches = sliceDeclaration(
    source,
    "function matches(favorite: Favorite, aid: number): boolean {",
    "export function FavoritesProvider",
  );
  // The real source satisfies the check, so a throw below is the mutation's doing.
  assert.match(matches, /return favorite\.aid === aid;/);

  // In-memory mutation only; nothing under lib/ or app/ is written. matches() now
  // identifies a favourite by nickname, and the decoy `favorite.aid === aid` sits
  // in an unrelated helper inside the same slice.
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const original = [
    "function matches(favorite: Favorite, aid: number): boolean {",
    "  return favorite.aid === aid;",
    "}",
  ].join(eol);
  const mutated = [
    "function matches(favorite: Favorite, aid: number): boolean {",
    "  return favorite.nickname === String(aid);",
    "}",
    "",
    "const sameAid = (favorite: Favorite, aid: number) => favorite.aid === aid;",
  ].join(eol);
  const buggy = source.replace(original, mutated);
  assert.notEqual(buggy, source, "the mutation must apply to the real source");

  const buggyMatches = sliceDeclaration(
    buggy,
    "function matches(favorite: Favorite, aid: number): boolean {",
    "export function FavoritesProvider",
  );
  assert.throws(() => {
    assert.match(buggyMatches, /return favorite\.aid === aid;/);
  });
  // The unbounded form the file used to carry still accepts that same mutant,
  // which is why it was replaced rather than tightened in place.
  assert.match(buggy, /function matches\(favorite: Favorite, aid: number\)[\s\S]*favorite\.aid === aid/);
});

test("every favorites response is no-store, so the CDN cannot replay a 401 or 503 to the next visitor", async () => {
  const route = await readFile("app/api/favorites/route.ts", "utf8");

  // The limiter stopped emitting headers of its own, so spreading `headers`
  // contributed nothing and every error branch shipped with no directive.
  assert.match(route, /const noStore = \{ "Cache-Control": "no-store" \}/);
  // Merged once in guard(), which is what the 14 mutation branches echo.
  assert.match(route, /return \{ ok: true, sub: user\.sub, headers: \{ \.\.\.headers, \.\.\.noStore \} \}/);
  // guard()'s own two rejections, plus GET's rate-limit/store/identity failures.
  assert.match(route, /status: 429, headers: \{ \.\.\.headers, \.\.\.noStore \}/);
  assert.match(route, /status: 401, headers: \{ \.\.\.headers, \.\.\.noStore \}/);
  assert.match(route, /status: 503, headers: \{ \.\.\.headers, \.\.\.noStore \}/);
  assert.match(route, /status: 400, headers: \{ \.\.\.headers, \.\.\.noStore \}/);
  // A new response must merge no-store or reuse g.headers, never the raw bag.
  assert.doesNotMatch(route, /\{ status: \d+, headers \}/);
  assert.doesNotMatch(route, /\{ headers \}\)/);
  assert.doesNotMatch(route, /NextResponse\.json\([^)]*\{ headers: headers \}/);
  // Keep the directive single-sourced rather than re-spelled at a return site.
  assert.equal((route.match(/"Cache-Control"/g) ?? []).length, 1);
  assert.doesNotMatch(route, /NextResponse\.json\([\s\S]{0,200}"Cache-Control"/);
});

test("seasonal profiles poll the risk-only endpoint after background evaluation", async () => {
  const [source, route] = await Promise.all([
    readFile("components/SeasonalPlayer.tsx", "utf8"),
    readFile("app/api/player/risk/route.ts", "utf8"),
  ]);
  assert.match(source, /const initialRisk = body\.viewModel\?\.risk \?\? body\.risk \?\? null/);
  assert.match(source, /const riskPollGeneration = useRef\(0\)/);
  assert.match(source, /const pollGeneration = \+\+riskPollGeneration\.current/);
  assert.equal((source.match(/void pollSeasonalRisk\(\{/g) ?? []).length, 2);
  assert.match(source, /riskPollGeneration\.current === pollGeneration/);
  // The bump has to happen inside the success path. Retiring the mount poll
  // before the request went out killed a poll that could still fill the risk
  // section, because a failed refresh never reaches the spawn site.
  const refresh = source.slice(source.indexOf("const refreshProfile = useCallback("));
  assert.ok(
    refresh.indexOf("setServerRisk(nextRisk);") < refresh.indexOf("const pollGeneration = ++riskPollGeneration.current"),
    "the mount poll must be retired after the refresh has written its risk",
  );
  assert.equal((refresh.match(/const pollGeneration = \+\+riskPollGeneration\.current/g) ?? []).length, 1);
  assert.match(source, /\/api\/player\/risk\?\$\{params\}/);
  assert.match(source, /cache: "no-store"/);
  assert.match(source, /if \(!body\.risk\) continue;/);
  assert.match(route, /getRateLimitHeaders\(getClientIp\(request\), \{ bucket: "player-risk", max: 30 \}\)/);
  assert.match(route, /respond\(\{ error: "Rate limit exceeded" \}, 429\)/);
  assert.match(route, /readRiskEvaluation\(\{ aid, mode, cycleId \}\)/);
  assert.match(route, /scoreVersion !== riskScoreVersion\(mode, cycleId\)/);
});

test("all empty profiles keep navigation and present one relevant recovery action", async () => {
  const empty = await readFile("components/ProfileEmpty.tsx", "utf8");
  for (const file of ["RegularPlayer", "SeasonalPlayer", "ArenaPlayer"]) {
    const source = await readFile(`components/${file}.tsx`, "utf8");
    assert.match(source, /<ProfileEmpty[^>]*error=\{error\}[^>]*onCheck=\{refreshProfile\}/);
  }
  assert.match(empty, /<ProfileModeSwitch current=\{mode\}/);
  assert.match(empty, /missing && !error/);
  assert.match(empty, /mode === "seasonal" \? \(\s*<RefreshButton[^>]* missing onCheck=\{onCheck\}/);
  assert.match(empty, /direct=\{!unavailable\} retry=\{!unavailable\} missing=\{unavailable\}/);
  assert.match(empty, /role=\{unavailable \? "status" : "alert"\}/);
  assert.doesNotMatch(empty, /StatCard|ProfileMetrics|FavoriteButton|CheaterReportButton|ProfileCompareButton/);
});

test("the player widget recognizes an identified Regular 404 on load and refresh", async () => {
  const component = await readFile("components/RegularPlayer.tsx", "utf8");
  const branches = component.match(/isUncachedRegularProfile\(status, data\.identity, Number\(aid\), mode\)/g);
  assert.equal(branches?.length, 2, "both profile load and refresh must distinguish the native 404 from an error");
});

test("ordinary profile failures retain the generic error UI", async () => {
  const [source, route] = await Promise.all([
    readFile("components/RegularPlayer.tsx", "utf8"),
    readFile("app/api/player/profile/route.ts", "utf8"),
  ]);
  // Reproducer: the route returns a server-authored English message on a 503,
  // so the client must use its translated generic error instead of `data.error`.
  assert.match(route, /error: "Failed to load player profile"[\s\S]*?status: 503/);
  assert.match(source, /const unavailable = data\.code === "mode_profile_unavailable"/);
  // Anchored on the load effect's own `unavailable` branch: `refreshProfile` throws
  // the same shape, so an unanchored match would pass against either code path.
  assert.match(
    source,
    /const unavailable = data\.code === "mode_profile_unavailable"[\s\S]*?throw new Error\(status === 429 \? translate\.current\("player\.rateLimited"\) : translate\.current\("player\.loadError"\)\)/,
  );
  assert.doesNotMatch(source, /data\.error\s*\?\?/);
  assert.match(source, /setError\(message === translate\.current\("player\.rateLimited"\)[\s\S]*?translate\.current\("player\.loadError"\)\)/);
  assert.match(source, /modeUnavailable \|\| !stats[\s\S]*?<ProfileEmpty/);
});

test("a language switch does not re-request the profile or discard a refresh", async () => {
  const [regular, seasonal, panel, radar] = await Promise.all([
    readFile("components/RegularPlayer.tsx", "utf8"),
    readFile("components/SeasonalPlayer.tsx", "utf8"),
    readFile("components/ProgressionPanel.tsx", "utf8"),
    readFile("components/PlayerRadarComparison.tsx", "utf8"),
  ]);

  // `t` is memoized on `lang`, so it changes identity on every EN/RU toggle. With it
  // in the dependency array the load effect re-ran, which bumps requestGeneration —
  // and an in-flight «Обновить» (wait=1, so it can run for seconds) then resolved to
  // "unchanged" for a result that had been thrown away.
  assert.doesNotMatch(regular, /\}, \[aid, mode, profileRequestUrl, t\]\);/);
  assert.match(regular, /\}, \[aid, mode, profileRequestUrl\]\);/);
  // The translator is read through a ref so the error strings stay current.
  assert.match(regular, /const translate = useRef\(t\);/);
  assert.match(regular, /useEffect\(\(\) => \{\s*\n\s*translate\.current = t;\s*\n\s*\}, \[t\]\);/);
  assert.equal((regular.match(/translate\.current\("player\.loadError"\)/g) ?? []).length, 3);
  // Only the load effect changes. `refreshProfile` is a useCallback, so a new `t`
  // just gives the button a new callback and re-runs nothing.
  assert.equal((regular.match(/\bt\("player\.loadError"\)/g) ?? []).length, 4);

  // Same defect on a seasonal profile, where the array also carried a `lang` the body
  // never read. `refreshProfile` keeps its own generation check, so the callback here
  // only needs the plain `t` to stay a useCallback.
  assert.doesNotMatch(seasonal, /\}, \[aid, cycleId, lang, profileRequestUrl, t\]\);/);
  assert.match(seasonal, /\}, \[aid, cycleId, profileRequestUrl\]\);/);
  assert.match(seasonal, /const translate = useRef\(t\);/);
  assert.match(seasonal, /useEffect\(\(\) => \{\s*\n\s*translate\.current = t;\s*\n\s*\}, \[t\]\);/);
  assert.equal((seasonal.match(/translate\.current\("player\.loadError"\)/g) ?? []).length, 3);
  assert.match(seasonal, /error instanceof PlayerProfileResponseError \? new Error\(t\("player\.loadError"\)\) : error/);

  // The timeline parameters carry no language, so the fetch must not re-run for one.
  assert.doesNotMatch(panel, /\}, \[aid, attempt, cycleId, forceRefresh, mode, onRiskChange, profileUpdatedAt, refreshRevision, t\]\);/);
  assert.match(panel, /\}, \[aid, attempt, cycleId, forceRefresh, mode, onRiskChange, profileUpdatedAt, refreshRevision\]\);/);
  assert.match(panel, /const translate = useRef\(t\);/);

  // The favorite comparison in the same panel had the identical defect and was
  // missed: this effect aborts the in-flight request on entry, so `t` in its array
  // cancelled a running comparison and re-requested it with identical parameters.
  // Sliced on the effect's own markers so the render body's legitimate `t` calls
  // cannot satisfy or break the bare-`t` check in either direction.
  assert.doesNotMatch(panel, /\}, \[cycleId, eligibleFavorites, mode, secondaryAttempt, selectedAid, t\]\);/);
  assert.match(panel, /\}, \[cycleId, eligibleFavorites, mode, secondaryAttempt, selectedAid\]\);/);
  const compare = panel.slice(
    panel.indexOf("const favorite = eligibleFavorites.find((item) =>"),
    panel.indexOf("void loadSecondary();"),
  );
  assert.ok(compare.length > 0, "the favorite comparison effect must be present");
  assert.doesNotMatch(compare, /\bt\(/);
  assert.match(compare, /translate\.current\("progression\.compare\.playerId", \{ aid: favorite\.aid \}\)/);
  assert.match(compare, /throw new Error\(translate\.current\("progression\.compare\.error"\)\);/);
  // Both load effects now read the translator through the ref: two sites each.
  assert.equal((panel.match(/translate\.current\(/g) ?? []).length, 3);

  // PlayerRadarComparison mounts on both profile pages, so the same defect there
  // was the remaining half of the report: every EN/RU toggle re-ran a fetch that
  // the route answers with `max-age=60`, so it was a cached re-parse at best.
  assert.doesNotMatch(radar, /\}, \[aid, cohortAttempt, cohortRequestId, cycleId, demo, hoursCenter, mode, period, raidsCenter, statistic, t\]\);/);
  assert.match(radar, /\}, \[aid, cohortAttempt, cohortRequestId, cycleId, demo, hoursCenter, mode, period, raidsCenter, statistic\]\);/);
  // The favorite effect answered from the 5-minute response cache, so no request
  // went out — but it blanks the loaded favorite and flips favoriteLoading on
  // first, which is what made the comparison card flash "loading" on a toggle.
  assert.doesNotMatch(radar, /\}, \[authStatus, cycleId, demo, effectiveFavoriteAid, favoriteRequestId, mode, showFavorite, t\]\);/);
  assert.match(radar, /\}, \[authStatus, cycleId, demo, effectiveFavoriteAid, favoriteRequestId, mode, showFavorite\]\);/);
  assert.match(radar, /const translate = useRef\(t\);/);
  assert.match(radar, /useEffect\(\(\) => \{\s*\n\s*translate\.current = t;\s*\n\s*\}, \[t\]\);/);
  // The checks below anchor on multi-line declarations, and sliceDeclaration
  // takes string anchors, so a CRLF checkout would never match a "\n" needle.
  const radarSource = radar.replace(/\r\n/g, "\n");
  // The declaration has to precede both effects, not merely sit somewhere in the
  // component: moving it into either effect body puts it after a reader that could
  // run first. Only the declaration is pinned. Where the updater effect sits is
  // deliberately not asserted — `useRef(t)` seeds the current language, and every
  // read happens in an async callback, so moving the updater below both fetches
  // changes nothing and would only make this test brittle.
  const refPos = radarSource.indexOf("const translate = useRef(t);");
  const cohortStart = radarSource.indexOf("useEffect(() => {\n    if (demo) return;");
  const favoriteStart = radarSource.indexOf("useEffect(() => {\n    if (\n      demo ||");
  assert.ok(cohortStart >= 0, "the cohort effect must start at its own useEffect");
  assert.ok(favoriteStart >= 0, "the favorite effect must start at its own useEffect");
  assert.ok(refPos >= 0 && refPos < cohortStart, "the translator ref must precede the cohort effect");
  assert.ok(refPos < favoriteStart, "the translator ref must precede the favorite effect");
  // Sliced from each effect's own opening `useEffect(() => {`, not from a line
  // inside the body: slicing at `if (demo) return;` left the preamble outside and
  // a `t("…")` reintroduced there would have passed the bare-`t` check. The render
  // tree's many `t` calls stay out for the same reason.
  const cohortEffect = sliceDeclaration(radarSource, "useEffect(() => {\n    if (demo) return;", "function changeStatistic(");
  assert.doesNotMatch(cohortEffect, /\bt\(/);
  assert.equal((cohortEffect.match(/throw new Error\(translate\.current\("radar\.error\.cohort"\)\);/g) ?? []).length, 1);
  // Dropping `t` from the array stopped the effect from re-running, so nothing
  // clears the error any more: it has to be a flag the render body translates.
  assert.match(cohortEffect, /setCohortError\(true\);/);
  assert.doesNotMatch(cohortEffect, /setCohortError\("|setCohortError\(translate/);
  const favoriteEffect = sliceDeclaration(radarSource, "useEffect(() => {\n    if (\n      demo ||", "const cohort = demo");
  assert.ok(favoriteEffect.length > 0, "the favorite profile effect must be present");
  assert.doesNotMatch(favoriteEffect, /\bt\(/);
  // Transport messages are not dictionary strings. Every failure must resolve
  // through the favorite error key so a language change updates the displayed text.
  assert.match(favoriteEffect, /\.catch\(\(\) => \{[\s\S]*?setFavoriteError\(\{\s*\n\s*key: "radar\.error\.favorite",\s*\n\s*message: null,\s*\n\s*\}\);/);
  assert.doesNotMatch(favoriteEffect, /message:\s*error\.message/);
  assert.doesNotMatch(favoriteEffect, /setFavoriteError\("|setFavoriteError\(translate/);
  // The identity guard still fails closed. HTTP errors and network failures both
  // drop raw messages and let the render resolve `t(favoriteError.key)`.
  assert.doesNotMatch(favoriteEffect, /throw new Error\(/);
  assert.match(favoriteEffect, /throw new PlayerProfileResponseError\(\);/);
  // The guard is fail-closed on identity: an unrecognised payload or a foreign aid
  // must still drop the card rather than render someone else's numbers.
  assert.match(favoriteEffect, /!ok \|\| !nextStats \|\| !identityMatches/);
  // Both error paths must end at a live `t(...)` in the render body, or a language
  // switch leaves a message stranded in the language it was created in.
  const notice = sliceDeclaration(radarSource, 'cohortLoading || cohortError || (useFavorite && (favoriteLoading || favoriteError))', "useFavorite && favoriteStats && !favoriteStatsKnown");
  assert.doesNotMatch(notice, /\{cohortError \|\|/);
  assert.match(notice, /\? t\("radar\.error\.cohort"\)/);
  assert.match(notice, /favoriteError\.message \?\? t\(favoriteError\.key\)/);
  // The remaining `translate.current` call is the cohort identity guard's throw,
  // whose text is never read: its `.catch` drops it for the flag the render
  // translates. The favorite effect must translate nothing — anything it threw
  // would be pinned into `message` at the moment of failure.
  assert.equal((radarSource.match(/translate\.current\(/g) ?? []).length, 1);
  assert.equal((cohortEffect.match(/translate\.current\(/g) ?? []).length, 1);
  assert.equal((favoriteEffect.match(/translate\.current\(/g) ?? []).length, 0);
});

test("the Seasonal reset keeps the header nickname without a render-phase side effect", async () => {
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");

  // React updater functions must be pure: a nested setState runs during the render
  // phase, and React may invoke the updater for a render it throws away.
  assert.doesNotMatch(seasonal, /setProfile\(\(current\) => \{[\s\S]*?setDisplayNickname/);
  assert.match(seasonal, /if \(profile\?\.nickname\) setDisplayNickname\(profile\.nickname\);\s*\n\s*setProfile\(null\);/);
});

test("profile actions share a top edge and helper copy sits underneath", async () => {
  const regular = await readFile("components/RegularPlayer.tsx", "utf8");
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  const header = await readFile("components/ProfileHeader.tsx", "utf8");
  const styles = await readFile("app/globals.css", "utf8");
  const refresh = await readFile("components/RefreshButton.tsx", "utf8");
  const favorite = await readFile("components/FavoriteButton.tsx", "utf8");
  const report = await readFile("components/CheaterReportButton.tsx", "utf8");

  const actions = await readFile("components/ProfileActions.tsx", "utf8");
  assert.match(regular, /actions=\{<ProfilePrimaryActions/);
  assert.match(actions, /className="profile-actions"/);
  assert.match(styles, /\.profile-header__top \{[^}]*grid-template-columns: minmax\(0, 1fr\) minmax\(420px, 520px\)/);
  assert.match(styles, /\.profile-action__button \{[^}]*height: 48px !important;[^}]*display: flex;[^}]*align-items: center;[^}]*justify-content: center/);
  assert.match(styles, /html \{ scroll-behavior: smooth; \}/);
  assert.match(styles, /@media \(prefers-reduced-motion: reduce\) \{\s*html \{ scroll-behavior: auto; \}/);
  assert.match(header, /<h1 className="page-title break-words">/);
  assert.match(header, /profile-header__controls[\s\S]*profile-header__actions/);
  assert.doesNotMatch(styles, /\.profile-header__mode \{[^}]*border/);
  assert.match(shell, /<ProfileSectionNav[\s\S]*?<ProfileHeader/);
  assert.match(regular, /<ProfileShell[\s\S]*?overviewCards=\{regularOverviewCards\}/);
  assert.match(seasonal, /<ProfileShell[\s\S]*?overviewCards=\{/);
  assert.match(refresh, /profile-action__button !text-sm/);
  assert.equal((favorite.match(/profile-action__button/g) ?? []).length, 2);
  assert.match(favorite, /className="disabled-control-hint"[\s\S]*tabIndex=\{0\}[\s\S]*aria-describedby=\{authHintId\}/);
  assert.match(favorite, /role="tooltip" className="disabled-control-tooltip"/);
  assert.doesNotMatch(favorite, /profile-action__status">\s*\{t\("fav\.authRequired"\)\}/);
  assert.match(report, /className="ghost-button profile-action__button/);
  assert.match(report, /className="report-count">\(\{count\}\)/);
  assert.match(report, /className="disabled-control-hint"[\s\S]*tabIndex=\{0\}[\s\S]*aria-describedby=\{authHintId\}/);
  assert.match(report, /role="tooltip" className="disabled-control-tooltip"/);
  assert.doesNotMatch(report, /signedOut && <span className="profile-action__status"/);
});

test("favorite limit message owns its dismiss timer", async () => {
  const favorite = await readFile("components/FavoriteButton.tsx", "utf8");

  // The status line used to schedule a bare setTimeout from the click handler:
  // the timer was retained after unmount (a post-unmount setState is a no-op on
  // React 19), and a second limit hit inside the window raced the first timer
  // and took the newer message away early.
  assert.match(
    favorite,
    /useEffect\(\(\) => \{\s*if \(!msg\) return;[\s\S]*?window\.setTimeout\(\(\) => setMsg\(""\), 3000\);\s*return \(\) => window\.clearTimeout\(timeout\);/,
  );
  assert.doesNotMatch(favorite, /setMsg\("fav\.limit"[^\n]*\n[^\n]*setTimeout/);
  // Identical copy on every hit means msg alone cannot restart the timer, so the
  // effect needs the per-hit counter as a dependency and the handler must bump it.
  assert.match(favorite, /\[msg, msgSeq\]\);[\s\S]*?setMsgSeq\(\(n\) => n \+ 1\);/);
});

test("profile omits empty skills anchors and keeps achievements full width", async () => {
  const skills = await readFile("components/ProfileSkills.tsx", "utf8");
  const regular = await readFile("components/RegularPlayer.tsx", "utf8");
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");
  const achievements = await readFile("components/ProfileAchievements.tsx", "utf8");

  assert.match(skills, /export function hasVisibleSkills\(skills: readonly unknown\[\] \| null \| undefined\)/);
  assert.match(skills, /normalizeProfileSkill\(skill\) !== null/);
  assert.match(regular, /hasVisibleSkills\(regularSkillItems\)\s*\?\s*<ProfileSkills/);
  assert.match(seasonal, /hasVisibleSkills\(skillItems\)\s*\?\s*<ProfileSkills/);
  assert.match(achievements, /className="achievement-table-wrap"/);
  assert.doesNotMatch(achievements, /<aside>[\s\S]*<EarlyUnlocks/);
});

test("early unlocks keep a zero-hour anchor out of the panel", async () => {
  const earlyUnlocks = await readFile("components/EarlyUnlocks.tsx", "utf8");

  // A published 0 means the owner pool has no playtime data, not that owners
  // unlocked unusually early. The floor stays and the reason is recorded next to
  // it; the panel only runs for players with hours > 0, so a 0 anchor could never
  // clear the z threshold anyway.
  assert.match(earlyUnlocks, /const MIN_EARLY_HOURS = 200;/);
  assert.match(earlyUnlocks, /a\.earlyHours >= MIN_EARLY_HOURS &&/);
  assert.doesNotMatch(earlyUnlocks, /a\.earlyHours >= 200/);
  assert.match(earlyUnlocks, /z: \(playerHours - a\.earlyHours\) \/ a\.stdHours/);
});

test("profile achievements use sortable desktop columns and readable mobile cards", async () => {
  const achievements = await readFile("components/ProfileAchievements.tsx", "utf8");
  const collapsible = await readFile("components/ProfileCollapsible.tsx", "utf8");
  const styles = await readFile("app/globals.css", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  assert.match(achievements, /<table className="achievement-table">/);
  assert.match(achievements, /achievement\.col\.description/);
  assert.match(achievements, /aria-sort=\{sortAriaValue/);
  assert.match(achievements, /import Image from "next\/image"/);
  assert.match(achievements, /<Image[\s\S]*?alt=""/);
  assert.match(achievements, /width=\{56\}[\s\S]*?height=\{56\}/);
  assert.match(achievements, /loading="lazy"/);
  assert.match(achievements, /referrerPolicy="no-referrer"/);
  assert.match(achievements, /achievement\.samplePrimary/);
  assert.match(achievements, /achievement\.bsgLine/);
  assert.match(achievements, /useState<AchievementSortKey>\(variant === "average" \? "percent" : "date"\)/);
  assert.match(achievements, /useState<AchievementSortDirection>\("desc"\)/);
  assert.match(achievements, /key: "percent"/);
  assert.match(achievements, /achievement-table__number-header/);
  assert.match(achievements, /<div className="achievement-cards" role="list">/);
  assert.match(achievements, /const ACHIEVEMENT_PREVIEW_COUNT = 3/);
  assert.match(collapsible, /aria-expanded=\{expanded\}/);
  assert.match(achievements, /controls=\{collapseId\}/);
  assert.match(achievements, /profile-collapsible__preview-tail/);
  assert.match(achievements, /achievement\.expand/);
  assert.match(collapsible, /content\.scrollHeight/);
  assert.match(collapsible, /row\.inert = hidden/);
  assert.match(collapsible, /positions\[previewRows\]/);
  assert.match(collapsible, /observer\.observe\(content\)/);
  assert.doesNotMatch(collapsible, /observer\.observe\(node\)/);
  assert.match(styles, /\.achievement-table-wrap \{[^}]*overflow-x: auto/);
  assert.match(styles, /\.achievement-table thead th\.achievement-table__number-header \{ text-align: right; \}/);
  assert.match(styles, /\.achievement-table__number-header \.achievement-table__sort \{ width: 100%; justify-content: flex-end; text-align: right; \}/);
  assert.match(styles, /@media \(max-width: 767px\)[\s\S]*\.achievement-table-wrap \{ display: none; \}/);
  assert.match(styles, /@media \(max-width: 767px\)[\s\S]*\.achievement-cards \{ display: grid/);
  assert.match(styles, /\.achievement-collapsible__content \{[^}]*--profile-collapsible-collapsed-height: 360px;/);
  assert.match(styles, /\.achievement-collapsible__content \{[^}]*overflow-anchor: none;/);
  assert.match(styles, /\.achievement-collapsible__content \.profile-collapsible__inner \{ overflow-anchor: none; \}/);
  assert.match(styles, /\.achievement-collapsible__content \{[^}]*transition: max-height 760ms/);
  assert.match(styles, /\.achievement-collapsible__content\.is-collapsed \{[^}]*transition: max-height 920ms/);
  assert.doesNotMatch(styles, /\.mastering-collapsible__content \{[^}]*transition:/);
  assert.match(styles, /@media \(max-width: 767px\)[\s\S]*\.mastering-collapsible__content \{ --profile-collapsible-collapsed-height: 640px; \}/);
  assert.match(styles, /\.profile-collapsible__content\.is-collapsed::after \{[^}]*height: 64px/);
  assert.match(styles, /\.profile-collapsible__content\.is-collapsed::after/);
  assert.match(styles, /@media \(prefers-reduced-motion: reduce\)[\s\S]*profile-collapsible__content/);
  assert.match(styles, /@media \(prefers-reduced-motion: reduce\)[\s\S]*\.achievement-collapsible__content\.is-collapsed \{ transition-duration: \.01ms; \}/);
  assert.match(dictionary, /"achievement\.col\.name": "Name"/);
  assert.match(dictionary, /"achievement\.col\.name": "Название"/);
  assert.match(dictionary, /"achievement\.sortBy":/);
});

test("average profiles always reuse the responsive profile achievements section", async () => {
  const page = await readFile("components/AveragePage.tsx", "utf8");
  const breakdown = await readFile("components/AchievementBreakdown.tsx", "utf8");
  const achievements = await readFile("components/ProfileAchievements.tsx", "utf8");
  const route = await readFile("app/api/average/achievements/route.ts", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  assert.doesNotMatch(page, /showAch|openBreakdown|average\.showAchBreakdown/);
  assert.match(page, /mode !== "arena" && \([\s\S]*<AchievementBreakdown[\s\S]*mode=\{mode\}[\s\S]*cycleId=\{cycleId\}/);
  assert.doesNotMatch(page, /<AchievementBreakdown[\s\S]*open=|<AchievementBreakdown[\s\S]*onToggle=/);
  assert.match(page, /function renderMetric[\s\S]*<StatCard/);
  assert.doesNotMatch(page, /metric\.key !== "achv_count"|title=\{t\("average\.showAchBreakdown"\)\}/);

  assert.match(breakdown, /type AchievementMode = Extract<GameMode, "regular" \| "pve" \| "seasonal">/);
  assert.match(breakdown, /<ProfileAchievements[\s\S]*variant="average"/);
  assert.match(breakdown, /setAttempt\(\(value\) => value \+ 1\)/);
  assert.match(breakdown, /role="alert"/);
  assert.doesNotMatch(breakdown, /query|filterPlaceholder|<input|onToggle|aria-expanded/);

  assert.match(achievements, /variant\?: "profile" \| "average"/);
  assert.match(achievements, /const AVERAGE_COLUMNS[\s\S]*key: "hours"[\s\S]*achievement\.col\.unlockTime/);
  assert.match(achievements, /variant === "average" && \(normalized\.owners \?\? 0\) <= 0/);
  assert.match(achievements, /variant === "average" && <th scope="col">/);
  assert.match(achievements, /formatHours\(achievement\.unlockHours/);

  assert.match(route, /nameRu: m\?\.nameRu \?\? null/);
  assert.match(route, /description: m\?\.descriptionEn \?\? null/);
  assert.match(route, /descriptionRu: m\?\.descriptionRu \?\? null/);
  assert.match(route, /imageUrl: m\?\.imageUrl \?\? null/);
  assert.match(route, /unlockHours: r\.unlockHours/);
  assert.match(dictionary, /"achievement\.col\.unlockTime": "Unlock time"/);
  assert.match(dictionary, /"achievement\.col\.unlockTime": "Время получения"/);
  assert.match(dictionary, /"achv\.retry": "Try again"/);
  assert.match(dictionary, /"achv\.retry": "Повторить"/);
});

test("achievement icon host is allowed by the production CSP", async () => {
  const config = await readFile("next.config.ts", "utf8");
  assert.match(config, /img-src 'self' blob: data: https:\/\/lh3\.googleusercontent\.com https:\/\/assets\.tarkov\.dev/);
  assert.match(config, /remotePatterns:[\s\S]*?protocol: "https"[\s\S]*?hostname: "assets\.tarkov\.dev"[\s\S]*?pathname: "\/\*\*"/);
});

test("achievement icons bypass the image optimizer and load from the asset CDN", async () => {
  // Домен стоит DNS-only, без Cloudflare перед приложением, поэтому каждый
  // /_next/image — полный круг до origin, и на холодном кэше иконка ехала
  // ~0.6 с. Официальный webp уже меньше выхода оптимизатора, так что он давал
  // нулевую пользу. assets.tarkov.dev отдаёт эти файлы с edge-кэша и уже
  // разрешён img-src (см. тест выше), как и иконки навыков в ProfileSkills.
  const source = await readFile("components/ProfileAchievements.tsx", "utf8");
  const icon = source.slice(source.indexOf("function AchievementIcon"), source.indexOf("function AchievementPercentage"));
  assert.match(icon, /unoptimized/);
  const skills = await readFile("components/ProfileSkills.tsx", "utf8");
  assert.match(skills, /assets\.tarkov\.dev\/skill-.*unoptimized/);
});

test("image remote pattern accepts a query string so upstream cache-busters do not 400", async () => {
  // Проверяем семантику через сам матчер Next, а не текст конфига: `search` в
  // RemotePattern сравнивается с `url.search` на ТОЧНОЕ равенство, поэтому
  // `search: ""` оставлял бы оптимизатору только ссылки без query. Ассет с
  // cache-buster — это 400 на /_next/image, а иконка в UI просто исчезает.
  const require = createRequire(import.meta.url);
  const { matchRemotePattern } = require("next/dist/shared/lib/match-remote-pattern.js");
  const { default: nextConfig } = await import("../next.config.ts");
  const [pattern] = nextConfig.images.remotePatterns;

  for (const asset of [
    "https://assets.tarkov.dev/achievement-6512ea46f7a078264a4376e4-icon.webp",
    "https://assets.tarkov.dev/achievement-6512ea46f7a078264a4376e4-icon.webp?v=2",
  ]) {
    assert.equal(
      matchRemotePattern(pattern, new URL(asset)),
      true,
      `remote pattern must accept ${asset}`,
    );
  }
  // Нестандартный порт и чужой хост по-прежнему отвергаются.
  assert.equal(matchRemotePattern(pattern, new URL("https://assets.tarkov.dev:8443/a.webp")), false);
  assert.equal(matchRemotePattern(pattern, new URL("https://example.invalid/a.webp")), false);
});

test("profile mode switch stays below profile actions and is available before profile data", async () => {
  const route = await readFile("app/player/[[...segments]]/page.tsx", "utf8");
  const modes = await readFile("components/ProfileModeSwitch.tsx", "utf8");
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  const header = await readFile("components/ProfileHeader.tsx", "utf8");
  const styles = await readFile("app/globals.css", "utf8");

  assert.doesNotMatch(route, /profile-route-modebar|const modeSwitch/);
  const pageBody = route.slice(route.indexOf("export default async function"));
  assert.doesNotMatch(pageBody, /await getPlayerLevels/);
  assert.match(shell, /profile-header__actions[\s\S]*profile-header__mode[\s\S]*<ProfileModeSwitch/);
  assert.match(header, /profile-header__actions[\s\S]*profile-header__mode[\s\S]*<ProfileModeSwitch/);
  assert.match(shell, /seasonalCycleId=\{mode === "seasonal" \? cycleId : undefined\}/);
  assert.match(header, /seasonalCycleId=\{seasonalCycleId\}/);
  assert.match(modes, /const activeSeasonalCycleId = seasonalCycleForNavigation\(current, seasonalCycleId, searchParams\.get\("cycle"\)\)/);
  assert.doesNotMatch(modes, /latestSeasonalCycleId/);
  assert.match(modes, /if \(mode === "seasonal"\) \{\s*params\.delete\("cycle"\)/);
  assert.match(modes, /if \(activeSeasonalCycleId\) params\.set\("cycle", activeSeasonalCycleId\)/);
  assert.doesNotMatch(shell, /seasonalCycleId=\{cycleId\}/);
  assert.match(shell, /ProfileShellLoading[\s\S]*<ProfileModeSwitch current=\{mode\}/);
  assert.match(modes, /prefetch/);
  assert.match(modes, /scroll=\{false\}/);
  assert.match(modes, /"aria-current": mode === current \? "page" as const : undefined/);
  assert.match(modes, /"aria-busy": pending \|\| undefined/);
  assert.match(modes, /const pathname = usePathname\(\)/);
  assert.match(modes, /pendingNavigation\.fromMode === current &&[\s\S]*pendingNavigation\.pathname === pathname/);
  assert.match(modes, /window\.setTimeout\(\(\) => setPendingNavigation\(null\), PENDING_TIMEOUT_MS\)/);
  assert.match(modes, /const onNavigate = \(\) => \{[\s\S]*warmProfile\(mode\)[\s\S]*window\.dispatchEvent\(new Event\("profile-mode-navigate"\)\)/);
  assert.match(modes, /onNavigate=\{onNavigate\}/);
  assert.match(modes, /warmPlayerProfileResponse\(`\/api\/player\/profile\?\$\{params\}`(?:,\s*controller\.signal)?\)/);
  assert.doesNotMatch(modes, /event\.preventDefault\(\)[\s\S]*router\.push\(target/);
  assert.equal((modes.match(/profile-mode-navigate/g) ?? []).length, 1);
  assert.match(styles, /\.profile-header__mode \.mode-switch/);
  assert.doesNotMatch(styles, /\.profile-route-modebar/);
});

test("profile mode switching is available during loading and capture is post-response", async () => {
  const regular = await readFile("components/RegularPlayer.tsx", "utf8");
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");
  const radar = await readFile("components/PlayerRadarComparison.tsx", "utf8");
  const backfill = await readFile("scripts/backfill-admin-risk.mjs", "utf8");
  const route = await readFile("app/api/player/profile/route.ts", "utf8");

  assert.match(regular, /const forceRefresh = isReload\(\)/);
  assert.match(regular, /getCachedPlayerProfileResponse<RegularProfileResponse>\(profileRequestUrl\)/);
  assert.match(regular, /loadPlayerProfileResponse<RegularProfileResponse>/);
  assert.match(regular, /const \[loading, setLoading\] = useState\(!initialResponse\?\.stats\)/);
  assert.match(seasonal, /getCachedPlayerProfileResponse<SeasonalProfileResponse>\(profileRequestUrl\)/);
  assert.match(seasonal, /loadPlayerProfileResponse<SeasonalProfileResponse>\(force \? .*refresh=1.* : profileRequestUrl, \{ force \}\)/);
  assert.match(seasonal, /const \[loading, setLoading\] = useState\(!initialProfile\)/);
  const initialSeasonalLoad = sliceDeclaration(
    seasonal,
    "loadPlayerProfileResponse<SeasonalProfileResponse>",
    ".then((nextProfile)",
  );
  const regularLoader = sliceDeclaration(regular, "    loadPlayerProfileResponse<RegularProfileResponse>", "      .catch((err)");
  assert.doesNotMatch(regularLoader, /(?:res|response)\.json\(\)/);
  assert.doesNotMatch(initialSeasonalLoad, /(?:res|response)\.json\(\)/);
  assert.doesNotMatch(seasonal, /new AbortController\(\)/);
  assert.match(regular, /forceRefresh=\{forceProgressionRefresh\}/);
  const progression = await readFile("components/ProgressionPanel.tsx", "utf8");
  assert.match(progression, /forceRefresh: forceRefresh \|\| refreshRevision > 0/);
  assert.match(progression, /const timelineCache = new Map<string, ProgressionTimelineResponse>\(\)/);
  assert.match(progression, /`\$\{mode\}\\0\$\{cycleId\}\\0\$\{aid\}`/);
  assert.match(progression, /const cached = timelineCache\.get\(cacheKey\) \?\? null/);
  assert.match(progression, /setData\(cached\)[\s\S]*void loadTimeline\(\)/);
  assert.match(progression, /startTransition\(\(\) => \{\s*if \(controller\.signal\.aborted\) return;\s*setData\(result\)/);
  assert.match(progression, /window\.addEventListener\("profile-mode-navigate", abortForNavigation/);
  assert.match(progression, /data\?\.comparison\.status === "warming"/);
  assert.match(regular, /if \(loading\) \{\s*return <ProfileShellLoading mode=\{mode\} aid=\{Number\(aid\)\}/);
  assert.match(route, /"Cache-Control": "public, max-age=60, stale-while-revalidate=300"/);
  assert.ok((route.match(/\{ headers: profileHeaders \}/g) ?? []).length >= 2);
  assert.match(route, /const regularSnapshot = makePlayerSnapshot/);
  assert.match(route, /after\(async \(\) => \{\s*await persistRegularProfileSnapshot\(regularSnapshot, \{ strict: true \}\)/);
  const regularRoute = sliceDeclaration(
    route,
    "    const regularSnapshot = makePlayerSnapshot",
    "  } catch {",
  );
  assert.match(regularRoute, /after\(async \(\) => \{\s*await persistRegularProfileSnapshot/);
  const pveBranch = route.slice(route.indexOf('if (mode === "pve") {'));
  assert.match(pveBranch, /after\(\(\) => persistRegularProfileSnapshot\(pveSnapshot, \{/);
  assert.match(pveBranch, /mode: "pve"/);
  assert.match(pveBranch, /pve profile capture after response failed/);
  assert.match(pveBranch, /\{ inserted: false, status: "queued" \}/);
  assert.doesNotMatch(pveBranch, /await persistRegularProfileSnapshot\(pveSnapshot/);
  assert.match(route, /const riskIsFresh = storedRisk &&[\s\S]*Date\.now\(\) - storedRisk\.evaluatedAt < 5 \* 60 \* 60 \* 1000/);
  assert.match(regularRoute, /await persistRegularProfileSnapshot[\s\S]*if \(!riskIsFresh\) \{\s*await evaluateRegularRiskInBackground/);
  assert.doesNotMatch(regularRoute, /setTimeout/);
  assert.match(route, /const currentStoredRisk = seasonalRiskMatchesIdentity\(storedRisk, \{ aid, cycleId \}\)[\s\S]*seasonalRiskIsCurrent = result\.ok && currentStoredRisk !== null/);
  assert.match(route, /const seasonalRiskIsFresh = seasonalRiskIsCurrent && currentStoredRisk !== null &&[\s\S]*currentStoredRisk\.scoreVersion === riskScoreVersion\("seasonal", cycleId\)[\s\S]*currentStoredRisk\.profileUpdatedAt >= result\.profile\.profileUpdatedAt[\s\S]*Date\.now\(\) - currentStoredRisk\.evaluatedAt < 5 \* 60 \* 60 \* 1000/);
  assert.match(route, /const publicRisk = seasonalRiskIsCurrent && currentStoredRisk !== null &&[\s\S]*currentStoredRisk\.scoreVersion === riskScoreVersion\("seasonal", cycleId\)/);
  assert.match(route, /const publicRisk = storedRisk\?\.scoreVersion === riskScoreVersion\("pve", cycleId\)/);
  assert.match(route, /const riskIsFresh = storedRisk &&[\s\S]*?storedRisk\.scoreVersion === riskScoreVersion\("regular", cycleId\)/);
  assert.match(route, /const publicRisk = riskIsFresh\s*\? toPublicRiskView\(storedRisk, \{ aid, mode: "regular", cycleId \}\)/);
  assert.match(route, /const publicRiskView = riskIsFresh\s*\? toPublicRiskView\(storedRisk, \{ aid, mode: "regular", cycleId \}\)/);
  assert.match(route, /risk = null;\s*scheduleArenaRiskRefresh\(\)/);
  assert.match(radar, /strategy: input\.strategy === "population" \? "population" : "matched"/);
  assert.match(radar, /comparisonCohortMetricValue\(cohort\.strategy, average \?\? \{ value: null, count: 0 \}\)/);
  assert.match(backfill, /scoreVersion: riskScoreVersion\(mode, cycleId\)/);
  assert.match(backfill, /scoreVersion: riskScoreVersion\("seasonal", cycleId\)/);
  assert.match(route, /if \(!archived && result\.ok && !seasonalRiskIsFresh\) \{[\s\S]*after\(async \(\) => \{[\s\S]*setTimeout\(resolve, 1_000\)[\s\S]*await evaluateSeasonalRiskInBackground/);
  assert.ok(route.indexOf("const storedRisk = result.ok") < route.indexOf("if (!archived && result.ok && !seasonalRiskIsFresh)"));
  assert.match(route, /const \[baseline, metadata, masteryReferences\] = await Promise\.all\(\[[\s\S]*getAchievements\("seasonal", \{ staleOnly: archived \}\)\.catch/);
  assert.doesNotMatch(route, /getCachedAchievements\("seasonal"\)/);
  assert.match(route, /metadata\.get\(achievement\.id\)/);
  assert.match(route, /buildWeaponMasteryRows\(viewModel\.mastering\.items, masteryReferences\)/);
  assert.match(seasonal, /masteryFromViewModel/);
  assert.match(seasonal, /<ProfileMastering items=\{masteryItems\}/);
});

test("profile navigation exposes the shell immediately and overlaps regular API work", async () => {
  const route = await readFile("app/player/[[...segments]]/page.tsx", "utf8");
  const loading = await readFile("app/player/loading.tsx", "utf8");
  const search = await readFile("components/SearchBar.tsx", "utf8");

  assert.doesNotMatch(route, /getProgressionStore/);
  assert.match(route, /mode === "arena" \? null : await readLatestRegularSnapshot\(parsedAid, mode\)/);

  assert.match(loading, /usePathname/);
  assert.match(loading, /useSearchParams/);
  assert.match(loading, /parsePlayerId/);
  assert.match(loading, /<RegularPlayer[\s\S]*aid=\{String\(aid\)\}/);
  assert.match(loading, /<SeasonalPlayer[\s\S]*cycleId=\{cycleId\}/);
  assert.match(loading, /levelBands=\{cumulativeLevelBands\(PLAYER_LEVELS_V2026_07_22\)\}/);
  assert.match(loading, /<ProfileShellLoading mode=\{mode\} aid=\{aid\} \/>/);
  assert.match(search, /const profileParams = new URLSearchParams\(\{ aid: String\(player\.aid\), mode: selectedMode \}\)/);
  assert.match(search, /warmPlayerProfileResponse\(`\/api\/player\/profile\?\$\{profileParams\}`\)/);
  assert.match(search, /selectedMode === "regular" \|\| selectedMode === "pve"/);
  assert.match(search, /const timelineParams = new URLSearchParams\(\{ mode: selectedMode, cycle: "persistent", aid: String\(player\.aid\) \}\)/);
  assert.match(search, /import \{ loadAverageJson \} from "@\/lib\/client-average-request"/);
  assert.match(search, /loadAverageJson\(`\/api\/progression\/timeline\?\$\{timelineParams\}`\)/);
  assert.doesNotMatch(search, /fetch\(`\/api\/progression\/timeline\?/);
  assert.match(search, /router\.push\(href\)/);
});

test("search keeps its mode picker inline and dismisses the animated history outside", async () => {
  const search = await readFile("components/SearchBar.tsx", "utf8");
  const styles = await readFile("app/globals.css", "utf8");

  assert.match(search, /className="search-unit__field"[\s\S]*className="search-unit__mode-trigger"/);
  assert.match(search, /aria-haspopup="listbox"[\s\S]*data-open=\{modeMenuOpen\}/);
  assert.doesNotMatch(search, /aria-pressed=\{searchMode === mode\}/);
  assert.match(search, /document\.addEventListener\("pointerdown", closeOutside, true\)/);
  assert.match(search, /document\.addEventListener\("focusin", closeOutside, true\)/);
  assert.match(search, /className="search-unit__history"[\s\S]*data-open=\{showRecent\}[\s\S]*inert=\{!showRecent\}/);
  assert.match(search, /profiles\.map[\s\S]*search-unit__result-mode[\s\S]*search-unit__result-id/);
  assert.match(styles, /\.search-unit__history \{[^}]*position: absolute/s);
  assert.match(styles, /\.search-unit__mode-menu,[\s\S]*transform: translateY\(-8px\)/);
  assert.match(styles, /prefers-reduced-motion: reduce[\s\S]*\.search-unit__history/);
});

test("visitor help is hidden from home without deleting its implementation", async () => {
  const home = await readFile("components/HomePage.tsx", "utf8");
  assert.doesNotMatch(home, /CommunityHelper/);
  await access("components/CommunityHelper.tsx");
  await access("app/api/community/ban-reviews/claim/route.ts");
});

test("ban review request results are dropped after unmount", async () => {
  const review = await readFile("components/CommunityBanReview.tsx", "utf8");

  assert.match(review, /const mounted = useRef\(true\);/);
  assert.match(review, /useEffect\(\(\) => \{\s*mounted\.current = true;\s*return \(\) => \{ mounted\.current = false; \};\s*\}, \[\]\);/);
  for (const [setter, expected] of [["setCandidates", 2], ["setError", 3], ["setLoading", 1], ["setVoting", 1]]) {
    assert.equal(
      (review.match(new RegExp(`if \\(mounted\\.current\\) ${setter}\\(`, "g")) ?? []).length,
      expected,
      `${setter} must be guarded after each await`,
    );
  }
});

test("a successful ban-review claim clears the stale load error", async () => {
  const review = await readFile("components/CommunityBanReview.tsx", "utf8");

  // `claim` is keyed on `t`, so the header EN/RU toggle re-claims the queue.
  // A claim that failed once must clear its own banner once a later one
  // succeeds, otherwise the alert stacks on the list it just loaded -- and
  // with an empty queue there is no vote left to clear it.
  const claim = review.slice(
    review.indexOf("const claim = useCallback"),
    review.indexOf("useEffect(() => { void claim(); }, [claim]);"),
  );
  assert.match(claim, /setCandidates\(body\.candidates \?\? \[\]\);[\s\S]{0,200}if \(mounted\.current\) setError\(""\);/);
  // The clear waits for the response, guarded like every other post-await
  // setter. Hoisting it into the preamble (where `vote` can put its clear,
  // because it runs before its await) would blank a claim still in flight.
  assert.doesNotMatch(claim.slice(0, claim.indexOf("await fetch(")), /setError\(""\)/);
});

test("community helper rearms its mounted ref when its effect is set up again", async () => {
  const helper = await readFile("components/CommunityHelper.tsx", "utf8");

  assert.match(helper, /const mounted = useRef\(true\);/);
  assert.match(helper, /useEffect\(\(\) => \{\s*mounted\.current = true;\s*return \(\) => \{ mounted\.current = false; \};\s*\}, \[\]\);/);
  // Late request settlement and effect replay are exercised in ui-recovery.test.mjs.
});

test("the FAQ dialog takes focus, traps Tab behind an inert page, and gives it back", async () => {
  const faq = await readFile("components/FaqWidget.tsx", "utf8");

  // Moving focus in is what keeps the keyboard off the trigger behind the backdrop,
  // and inverting the body siblings is what keeps Tab off the page as well. The
  // wrapper holds the overlay and the trigger as one body child, so the rest of the
  // page is exactly what is left over. The gaps are \s* only, so the match cannot
  // run out of this effect and into the Escape one; keyed on [open] so the cleanup
  // covers the button, backdrop and Escape close paths, and runs on unmount too. The
  // open also clears the flag the navigating closes leave behind.
  assert.match(
    faq,
    /useEffect\(\(\) => \{\s*if \(!open\) return;\s*navigatingRef\.current = false;\s*const siblings = Array\.from\(document\.body\.children\)\.filter\(\s*\(el\): el is HTMLElement => el instanceof HTMLElement && el !== rootRef\.current,\s*\);\s*for \(const el of siblings\) el\.inert = true;\s*dialogRef\.current\?\.focus\(\);\s*return \(\) => \{\s*for \(const el of siblings\) el\.inert = false;\s*\};\s*\}, \[open\]\);/,
  );
  assert.match(faq, /<div ref=\{rootRef\}>/);
  assert.doesNotMatch(faq, /return \(\) => \{ triggerRef\.current\?\.focus\(\); \};/);
  // The gaps are the dialog's own attributes, so the match cannot slide onto the
  // trigger: a dialog without `tabIndex={-1}` cannot take focus at all, and the focus
  // call in the effect would no-op on it. Inerting the page is also what makes
  // `aria-modal` honest, rather than a claim about a background still tabbable.
  assert.match(
    faq,
    /<div\s+ref=\{dialogRef\}\s+role="dialog"\s+aria-modal="true"\s+aria-label=\{t\("faq\.title"\)\}\s+tabIndex=\{-1\}/,
  );
  assert.match(faq, /<button\s+ref=\{triggerRef\}/);
  // Focus returns from the backdrop's animation end, not from the open -> closing
  // step, because the backdrop keeps covering the trigger until that fires. The three
  // answer links close the dialog and soft-navigate, and the widget is in the root
  // layout, so that end can land on the destination page: the flag keeps the router's
  // own focus handling in charge there.
  assert.match(
    faq,
    /onAnimationEnd=\{\(event\) => \{\s*if \(event\.target === event\.currentTarget && dialogState === "closing"\) \{\s*setDialogState\("closed"\);\s*if \(!navigatingRef\.current\) triggerRef\.current\?\.focus\(\);\s*\}\s*\}\}/,
  );
  assert.match(faq, /function closeFaqAndNavigate\(\) \{\s*navigatingRef\.current = true;\s*closeFaq\(\);\s*\}/);
  assert.equal((faq.match(/onClick=\{closeFaqAndNavigate\}/g) ?? []).length, 3);
});

test("average statistic switch keeps URL state and masks stale portrait values", async () => {
  const source = await readFile("components/AveragePage.tsx", "utf8");
  const header = await readFile("components/AveragePageHeader.tsx", "utf8");
  const styles = await readFile("app/globals.css", "utf8");
  const segmented = await readFile("components/SegmentedRadio.tsx", "utf8");

  assert.match(source, /searchParams\.get\("statistic"\) === "median"/);
  assert.match(source, /new URLSearchParams\(searchParams\.toString\(\)\)/);
  assert.match(source, /params\.delete\("statistic"\)/);
  assert.match(source, /router\.replace\([\s\S]*?\{ scroll: false \}\)/);
  assert.match(source, /new URLSearchParams\(\{ dimension, metric: yMetric, statistic, period \}\)/);
  assert.match(source, /if \(mode !== "seasonal"\) params\.set\("mode", mode\);/);
  assert.match(source, /\.then\(\(json\) => \{\s*if \(controller\.signal\.aborted\) return;\s*setData\(json\)/);
  assert.match(source, /data\?\.statistic === statistic &&[\s\S]*?data\.period === period &&[\s\S]*?data\.dimension === dimension &&[\s\S]*?data\.metric === yMetric/);
  assert.match(source, /const terminalError = Boolean\(error\) && !loading && currentData === null/);
  assert.match(source, /\{terminalError \? null : !currentData \? \(/);
  assert.match(source, /\{!terminalError && \(\s*<div ref=\{chartRef\}/);
  assert.match(header, /name="average-statistic"/);
  assert.match(header, /className="average-hero"/);
  assert.match(header, /<ProfileModeSwitch[\s\S]*?page="average"/);
  assert.match(header, /className="average-toolbar" aria-label=\{t\("average\.settings"\)\}/);
  assert.match(styles, /\.average-hero \.mode-switch \{[^}]*grid-template-columns: repeat\(4, minmax\(0, 1fr\)\)/);
  assert.match(segmented, /<fieldset className=\{`segmented-control/);
  assert.match(segmented, /type="radio"/);
  assert.match(segmented, /checked=\{value === option\.value\}/);
});

test("active navigation links go back only for an unmodified click at their destination", async () => {
  const { activeLinkAction } = await import("../lib/active-link.ts");
  const helper = await readFile("lib/active-link.ts", "utf8");
  const header = await readFile("components/SiteHeader.tsx", "utf8");
  const compare = await readFile("components/AverageNavButton.tsx", "utf8");
  const averagePage = await readFile("components/AveragePage.tsx", "utf8");
  const modes = await readFile("components/ProfileModeSwitch.tsx", "utf8");

  const primary = {
    button: 0,
    metaKey: false,
    ctrlKey: false,
    shiftKey: false,
    altKey: false,
  };
  assert.equal(activeLinkAction(primary, true, 2), "back");
  assert.equal(activeLinkAction(primary, true, 1), "fallback");
  assert.equal(activeLinkAction(primary, false, 2), null);
  for (const modifier of ["metaKey", "ctrlKey", "shiftKey", "altKey"]) {
    assert.equal(activeLinkAction({ ...primary, [modifier]: true }, true, 2), null);
  }
  assert.equal(activeLinkAction({ ...primary, button: 1 }, true, 2), null);
  // A click while a navigation is still in flight must not be read as a click
  // on the current page: `usePathname()` keeps the old route until the new one
  // commits, and hijacking that click into router.back() drops the destination.
  assert.equal(activeLinkAction(primary, true, 2, true), null);

  // The modifier/primary-button guard is now one predicate; assert all four
  // modifiers still live in it and that both call sites use it.
  assert.match(
    helper,
    /function isPrimaryClick\([\s\S]*?event\.button === 0[\s\S]*?!event\.metaKey[\s\S]*?!event\.ctrlKey[\s\S]*?!event\.shiftKey[\s\S]*?!event\.altKey/,
  );
  assert.match(helper, /activeLinkAction\([\s\S]*?!isPrimaryClick\(event\)/);
  assert.doesNotMatch(helper, /document\.referrer/);
  assert.match(helper, /activeLinkAction\(event, atDestination, window\.history\.length, pending\)/);
  // The pending flag must be read before this click marks itself, otherwise the
  // back affordance suppresses its own click. Only a click the router would
  // navigate on may mark it at all.
  assert.match(helper, /const startsNavigation = isPrimaryClick\(event\);/);
  assert.match(
    helper,
    /const pending = isNavigationPending\(\);\s*if \(startsNavigation\) markNavigationPending\(\);/,
  );
  assert.match(helper, /router\.back\(\)/);
  assert.match(helper, /router\.replace\(fallback\)/);
  assert.match(header, /handleActiveLinkClick\(event, pathname === item\.href, router\)/);
  assert.match(compare, /const active = pathname === "\/compare" \|\| pathname === "\/compare\/"/);
  assert.match(compare, /href="\/compare"/);
  assert.match(compare, /t\("nav\.compare"\)/);
  assert.match(compare, /handleActiveLinkClick\(event, active, router\)/);
  assert.match(modes, /onNavigate=\{onNavigate\}/);
  assert.match(modes, /prefetch/);
  assert.match(modes, /onBeforeNavigate\?\.\(mode\)/);
  assert.match(averagePage, /averageRequestRef\.current\?\.abort\(\)/);
  assert.match(averagePage, /onBeforeNavigate=\{cancelAverageRequests\}/);
  assert.match(averagePage, /progressionRequestRef\.current\?\.abort\(\)/);
  assert.match(averagePage, /requestRef=\{progressionRequestRef\}/);
  assert.match(modes, /handleActiveLinkClick\(event, mode === current, router\)/);
  assert.match(modes, /"aria-current": mode === current \? "page" as const : undefined/);
});

test("actual average and progression effects keep each request identity and selected range", async t => {
  const page = await readFile("components/AveragePage.tsx", "utf8");
  const progression = await readFile("components/RegularAverageProgression.tsx", "utf8");
  // The anchors contain literal newlines. Normalize at extraction, not in the
  // request assertions, so a Windows checkout exercises the same effect bodies.
  function sliceEffect(source, start, end) {
    return sliceDeclaration(source.replace(/\r\n/g, "\n"), start, end);
  }
  function runEffects(source, inputs) {
    const calls = [];
    const cleanups = [];
    const ref = { current: null };
    const noop = () => {};
    const harness = {
      ...inputs,
      averageRequestRef: ref,
      requestRef: ref,
      t: key => key,
      setLoading: noop, setError: noop, setData: noop, setBaseline: noop,
      queueMicrotask: work => work(),
      useEffect: effect => cleanups.push(effect()),
      loadAverageJson: (url, options) => {
        assert.ok(options.signal instanceof AbortSignal);
        assert.equal(options.signal.aborted, false);
        assert.equal(options.retryUnavailable, true);
        calls.push(new URL(url, "http://local"));
        return new Promise(() => {});
      },
    };
    Function(...Object.keys(harness), stripTypeScriptTypes(source))(...Object.values(harness));
    for (const cleanup of cleanups) if (cleanup) cleanup();
    assert.equal(ref.current, null);
    return calls;
  }
  for (const [name, newline] of [["LF", "\n"], ["CRLF", "\r\n"]]) {
    await t.test(name, () => {
      const asCheckout = source => source.replace(/\r?\n/g, newline);
      const averageEffects = sliceEffect(asCheckout(page),
        '  useEffect(() => {\n    const controller = new AbortController();\n    averageRequestRef.current = controller;',
        "  function cancelAverageRequests()");
      const progressionEffect = sliceEffect(asCheckout(progression), "  useEffect(() => {", "  const currentData");
      for (const mode of ["regular", "pve", "seasonal"]) {
        const cycleId = mode === "seasonal" ? "cycle-s1" : "persistent";
        for (const period of ["all", "90d"]) {
          const inputs = { mode, cycleId, period, statistic: "median", dimension: "hours",
            yMetric: "kd_ratio", requestedRange: { min: 40, max: 80 } };
          const requests = runEffects(averageEffects, inputs);
          assert.equal(requests.length, 2, mode);
          for (const [index, url] of requests.entries()) {
            assert.equal(url.pathname, mode === "seasonal" ? "/api/seasonal/average" : "/api/average");
            assert.deepEqual(Object.fromEntries(url.searchParams), {
              dimension: "hours", metric: "kd_ratio", statistic: "median", period,
              ...(mode === "seasonal" ? { cycle: cycleId } : { mode }),
              ...(index === 0 ? { min: "40", max: "80" } : {}),
            });
          }
        }
        const [url] = runEffects(progressionEffect, { mode, cycleId });
        assert.equal(url.pathname, "/api/progression/average");
        assert.deepEqual(Object.fromEntries(url.searchParams), mode === "regular" ? {} : { mode, cycle: cycleId });
      }
    });
  }
});

test("regular average period switch keeps URL state and masks stale responses", async () => {
  const source = await readFile("components/AveragePage.tsx", "utf8");
  const header = await readFile("components/AveragePageHeader.tsx", "utf8");

  assert.match(source, /const urlPeriod: AveragePeriod = searchParams\.get\("period"\) === "90d"/);
  assert.match(source, /data\?\.mode === mode &&/);
  assert.match(source, /mode !== "seasonal" \|\| data\.cycleId === cycleId/);
  assert.match(source, /const \[selectedPeriod, setSelectedPeriod\] = useState<AveragePeriod>\(urlPeriod\)/);
  assert.match(source, /params\.set\("period", next\)/);
  assert.match(source, /params\.delete\("period"\)/);
  assert.match(source, /setSelectedPeriod\(next\);\s*setSelection\(null\);\s*setRequestedRange\(null\);\s*setData\(null\);/);
  assert.match(source, /new URLSearchParams\(\{ dimension, metric: yMetric, statistic, period \}\)/);
  assert.match(source, /if \(mode !== "seasonal"\) params\.set\("mode", mode\);/);
  assert.doesNotMatch(source, /setSelection\(\(current\)/);
  assert.match(source, /data\?\.statistic === statistic &&[\s\S]*?data\.period === period/);
  assert.match(source, /<AveragePageHeader[\s\S]*?period=\{period\}/);
  assert.match(header, /name="average-period"/);
});

test("radar statistic switch identifies requests by method", async () => {
  const source = await readFile("components/PlayerRadarComparison.tsx", "utf8");

  assert.match(source, /searchParams\.get\("statistic"\) === "median"/);
  assert.match(source, /statistic,\s*period,\s*\}\);/);
  assert.match(source, /const cohortRequestId = `\$\{aid\}:\$\{mode\}:\$\{cycleId\}:\$\{hoursCenter\}:\$\{raidsCenter\}:/);
  assert.match(source, /requestId: `\$\{sourceAid\}:\$\{mode\}:\$\{cycleId\}:\$\{hoursCenter\}:\$\{raidsCenter\}:/);
  assert.match(source, /normalized\.requestId === cohortRequestId/);
  assert.match(source, /favoriteProfile\?\.requestId === favoriteRequestId \? favoriteProfile\.stats : null/);
  assert.match(source, /params\.delete\("statistic"\)/);
  assert.match(source, /router\.replace\([\s\S]*?\{ scroll: false \}\)/);
  assert.match(source, /select value=\{statistic\} onChange=/);
});

test("all profile radar period switch identifies requests by freshness", async () => {
  const source = await readFile("components/PlayerRadarComparison.tsx", "utf8");

  assert.match(source, /mode !== "arena" && searchParams\.get\("period"\) === "90d"/);
  assert.match(source, /const \[selectedPeriod, setSelectedPeriod\] = useState<AveragePeriod>\(urlPeriod\)/);
  assert.match(source, /setSelectedPeriod\(next\)/);
  assert.match(source, /if \(!controller\.signal\.aborted && normalized\.requestId === cohortRequestId\) \{\s*setRemoteCohort\(normalized\)/);
  assert.match(source, /period,\s*\}\);/);
  assert.match(source, /requestId: `\$\{sourceAid\}:\$\{mode\}:\$\{cycleId\}:\$\{hoursCenter\}:\$\{raidsCenter\}:\$\{input\.statistic \?\? statistic\}:\$\{input\.period \?\? period\}`/);
  assert.match(source, /normalized\.requestId === cohortRequestId/);
  assert.match(source, /params\.delete\("period"\)/);
  assert.match(source, /select value=\{period\} onChange=/);
});

test("radar keeps raw player values independent from baseline availability", async () => {
  const source = await readFile("components/PlayerRadarComparison.tsx", "utf8");
  const radar = await readFile("components/ProfileRadar.tsx", "utf8");
  assert.match(source, /finiteNonNegativeMetricValue\(metric\.get\(stats\)\)/);
  assert.match(source, /a: playerValues\?\.\[metric\.key\] \?\? null/);
  assert.match(source, /cohort\?\.quality === "sufficient" && cohort.twoDimensional/);
  assert.match(source, /comparisonCohortMetricValue\(cohort\.strategy, average \?\? \{ value: null, count: 0 \}\)/);
  assert.match(radar, /value\(metric.a, metric\)/);
  assert.match(radar, /points.every\(\(p\) => p != null\)/);
  assert.match(radar, /homePercentageDifference\(metric.a, metric.b\)/);
  assert.match(radar, /radar.baselineUnavailable/);
});

test("profile refresh checks automatically after returning without requiring F5", async () => {
  const button = await readFile("components/RefreshButton.tsx", "utf8");
  const profile = await readFile("components/RegularPlayer.tsx", "utf8");

  // Returning from tarkov.dev still checks without an F5, but the trigger is page
  // visibility: a background tab never hides this one, so a ctrl/cmd or middle click
  // must not leave a pending flag that fires on the next unrelated focus.
  assert.match(button, /document\.addEventListener\("visibilitychange", handleVisible\)/);
  assert.match(button, /document\.visibilityState !== "visible" \|\| !awaitingReturn\.current/);
  assert.match(button, /event\.button !== 0 \|\| event\.metaKey \|\| event\.ctrlKey \|\| event\.shiftKey \|\| event\.altKey/);
  assert.match(button, /awaitingReturn\.current = true/);
  assert.doesNotMatch(button, /window\.addEventListener\("focus"/);
  assert.match(button, /if \(!onCheck\) return/);
  assert.match(button, /if \(!onCheck \|\| checking\.current\) return/);
  assert.match(button, /player\.refreshCheckAgain/);
  assert.match(button, /onCheck && \(status !== "idle" \|\| seasonalCache\)/);
  assert.match(button, /aria-live="polite"/);
  // The button's own check carries wait=1: it must return the real post-refresh
  // profile, because its result decides «Данные профиля обновлены» vs
  // «Новых данных пока нет».
  assert.match(profile, /new URLSearchParams\(\{ aid, mode, refresh: "1", wait: "1" \}\)/);
  assert.match(profile, /setStats\(data\.stats\)/);
  assert.match(profile, /JSON\.stringify\(data\.stats\) !== JSON\.stringify\(previousStats\)/);
  assert.match(profile, /requestGeneration\.current \+= 1/);
  assert.match(profile, /if \(generation !== requestGeneration\.current\) return "unchanged"/);
  assert.match(profile, /if \(refreshPromise\.current === request\) refreshPromise\.current = null/);
  const actions = await readFile("components/ProfileActions.tsx", "utf8");
  const empty = await readFile("components/ProfileEmpty.tsx", "utf8");
  assert.match(profile, /<ProfileActivity[\s\S]*updatedAt=\{profileUpdatedAt\} onCheck=\{refreshProfile\}/);
  assert.match(actions, /<RefreshButton key=\{`\$\{mode\}:\$\{aid\}`\}[\s\S]*onCheck=\{onCheck\}/);
  assert.match(actions, /"profile.updatedShort"/);
  assert.match(profile, /<ProfileEmpty[\s\S]*onCheck=\{refreshProfile\}/);
  assert.match(empty, /<RefreshButton[\s\S]*onCheck=\{onCheck\}/);
});

test("Seasonal missing profiles keep the shell and refresh after returning", async () => {
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  assert.match(seasonal, /body\.code === "mode_profile_unavailable"/);
  assert.match(seasonal, /const unknownValue = t\("common\.unknown"\)/);
  assert.match(shell, /Array\.from\(\{ length: 4 \}\)/);
  assert.match(seasonal, /<ProfileEmpty[\s\S]*?missing[\s\S]*?onCheck=\{refreshProfile\}/);
  assert.match(seasonal, /refresh: "1"/);
  assert.match(seasonal, /<ProfileActivity[\s\S]*updatedAt=\{profile.profileUpdatedAt\}/);
  assert.match(seasonal, /setProgressionRefreshRevision\(\(current\) => current \+ 1\)/);
  assert.match(dictionary, /"player\.refreshStaleHint": "This profile was last updated more than three days ago\./);
  assert.match(dictionary, /"player\.refreshStaleHint": "Профиль не обновлялся больше трёх дней\./);
});

test("seasonal PMC K/D fallback uses PMC-vs-PMC kills", async () => {
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");

  assert.match(
    seasonal,
    /const pmcKdRatio = existing\?\.pmcKdRatio \?\? \(counters\.pmcDeaths > 0 \? counters\.killedPmc \/ counters\.pmcDeaths : null\);/,
  );
});

test("seasonal PMC kills card counts PMC targets, not all kills while playing PMC", async () => {
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");

  assert.match(
    seasonal,
    /<StatCard label=\{t\("player\.pmcKills"\)\} value=\{format\(profile\.counters\.killedPmc\)\} \/>/,
  );
});

test("profile freshness becomes stale only after three full days", async () => {
  const { PROFILE_STALE_MS, isProfileStale } = await import("../lib/profile-refresh-policy.ts");
  const now = 1_800_000_000_000;

  assert.equal(PROFILE_STALE_MS, 3 * 24 * 60 * 60 * 1000);
  assert.equal(isProfileStale(now - PROFILE_STALE_MS + 1, now), false);
  assert.equal(isProfileStale(now - PROFILE_STALE_MS, now), true);
  assert.equal(isProfileStale(now - PROFILE_STALE_MS - 1, now), true);
  assert.equal(isProfileStale(null, now), false);
});

test("profile skills reject unknown counters and preserve level boundaries", async () => {
  const { normalizeProfileSkill } = await import("../lib/profile-skills.ts");
  for (const value of [null, {}, { Id: "BotReload", Progress: 300 }, { Id: "Strength", Progress: true }, { Id: "Strength", Progress: -1 }, { Id: "Strength", Progress: Infinity }]) {
    assert.equal(normalizeProfileSkill(value), null);
  }
  assert.deepEqual(normalizeProfileSkill({ Id: "Strength", Progress: 5075.5 }), { id: "Strength", progress: 5075.5, level: 50, percent: 75.5, elite: false });
  assert.deepEqual(normalizeProfileSkill({ id: "Strength", progress: 5200 }), { id: "Strength", progress: 5200, level: 51, percent: 100, elite: true });
});

test("profile history preserves reset boundaries and gaps, and deduplicates date labels", async () => {
  const { profileProgressionSegments, profileProgressionTime, profileChartTicks } = await import("../lib/profile-progression.ts");
  const points = [
    { seriesId: "old", pmcRaids: 100, value: 3, level: 20 },
    { seriesId: "new", pmcRaids: 1, value: 2, level: 1 },
    { seriesId: "new", pmcRaids: 2, value: NaN, level: null },
    { seriesId: "new", pmcRaids: 3, value: 4, level: 2 },
  ];
  assert.deepEqual(profileProgressionSegments(points, "kd", true).map((s) => s.map((p) => p.value)), [[3], [2], [4]]);
  assert.deepEqual(profileProgressionSegments(points, "level", false).map((s) => s.map((p) => p.value)), [[2], [4]]);
  const sameLevel = [20892392, 21494344].map((value, i) => ({ seriesId: "current", pmcRaids: 2808 + 9*i, level: 62, value }));
  assert.deepEqual(profileProgressionSegments(sameLevel, "level", false)[0].map(p => p.value), [20892392, 21494344]);
  assert.equal(profileProgressionTime({ date: "2026-09-01" }), Date.parse("2026-09-01T00:00:00+03:00"));
  assert.equal(profileProgressionTime({ date: "invalid" }), null);
  assert.equal(profileProgressionTime({ observedAt: 1234, date: "invalid" }), 1234);
  assert.deepEqual(profileChartTicks([1, 1, 1.1, 2, Infinity], (n) => n.toFixed(0)), [{ value: 1, label: "1" }, { value: 2, label: "2" }]);
});

test("unknown regular PvP stats are not rendered or scored as zero", async () => {
  const profile = await readFile("components/RegularPlayer.tsx", "utf8");
  const radar = await readFile("components/PlayerRadarComparison.tsx", "utf8");
  const score = await readFile("components/CheaterScore.tsx", "utf8");

  assert.match(profile, /const pvpStatsKnown = stats\.pvpStatsKnown !== false/);
  assert.match(profile, /profileNumber\(pvpStatsKnown \? stats\.pmcKdRatio : null, lang, 2, t\("common\.notAvailable"\)\)/);
  assert.match(profile, /pvpStatsKnown \? formatStoredCount\(stats\.killedPmc, t\("common\.notAvailable"\)\) : t\("common\.notAvailable"\)/);
  assert.match(profile, /regularProfileCards\(regularProfileOverview\(stats\), t, lang\)/);
  // The overview formatter decides whether to include a unit.
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  assert.match(shell, /\{item\.value\}\{item\.suffix && <span>\{item\.suffix\}<\/span>\}/);
  assert.doesNotMatch(shell, /common\.notAvailable/);
  assert.match(radar, /playerValues = demo[\s\S]*?playerStatsKnown \? valuesFromStats\(stats\) : null/);
  assert.match(radar, /favoriteStats && favoriteStatsKnown/);
  assert.match(radar, /radar\.incompletePvp\.player/);
  assert.match(radar, /radar\.incompletePvp\.favorite/);
  assert.match(score, /statsKnown === false/);
  assert.match(score, /cheater\.incompletePvp/);
});

test("an unknown seasonal PMC survival rate is never rendered as a percentage", async () => {
  const seasonal = await readFile("components/SeasonalPlayer.tsx", "utf8");
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  const card = await readFile("components/StatCard.tsx", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  // The seasonal placeholder is `?` in both languages, so the defect reads `?%`
  // either way. The sibling regular fix guards a different key, `common.notAvailable`.
  assert.match(dictionary, /"common\.unknown": "\?"/);
  assert.equal((dictionary.match(/"common\.unknown": "\?"/g) ?? []).length, 2);

  assert.match(seasonal, /profileCards\("seasonal"/);
  const { profileCards } = await import("../lib/regular-profile-overview.ts");
  for (const mode of ["regular", "pve", "seasonal"]) {
    const cards = value => profileCards(mode, [2.4, value, 0, null], key => key, "ru");
    assert.equal(cards(null)[1].suffix, undefined);
    assert.equal(cards(NaN)[1].suffix, undefined);
    assert.equal(cards(0)[1].suffix, "%");
    assert.equal(cards(0)[0].value, "2,4");
    assert.equal(cards(0)[3].label, "metric.hours");
  }
  assert.match(shell, /\{item\.value\}\{item\.suffix && <span>\{item\.suffix\}<\/span>\}/);
  assert.match(card, /\{suffix && <span className="metric-card__suffix ml-1">\{suffix\}<\/span>\}/);
  assert.doesNotMatch(`${shell}\n${card}`, /common\.unknown|unknownValue/);
});

test("regular PvP progression precedes the single risk card and radar", async () => {
  const profile = await readFile("components/RegularPlayer.tsx", "utf8");
  const panel = await readFile("components/ProgressionPanel.tsx", "utf8");
  const chart = await readFile("components/ProgressionTimelineChart.tsx", "utf8");
  const score = await readFile("components/CheaterScore.tsx", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  const progression = profile.indexOf("<ProgressionPanel");
  const cheatingRisk = profile.indexOf("<CheaterScore");
  const radar = profile.indexOf("<PlayerRadarComparison");
  assert.ok(progression > 0 && cheatingRisk > progression && radar > cheatingRisk);
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  assert.match(profile, /progression=\{<ProgressionPanel/);
  assert.match(profile, /risk=\{<div className="profile-risk">[\s\S]*<CheaterScore compact/);
  assert.match(shell, /id="progression"[\s\S]*?id="risk"[\s\S]*?id="comparison"[\s\S]*?id="statistics"[\s\S]*?id="skills"/);
  assert.doesNotMatch(score, /section-kicker">\{t\("cheater\.heading"\)\}/);
  assert.match(profile, /<ProgressionPanel[\s\S]*?mode=\{mode\}[\s\S]*?cycleId="persistent"/);
  assert.match(profile, /<ProgressionPanel[\s\S]*?profileUpdatedAt=\{profileUpdatedAt\}/);
  assert.match(profile, /refreshRevision=\{progressionRefreshRevision\}/);
  assert.match(profile, /setProgressionRefreshRevision\(\(current\) => current \+ 1\)/);
  assert.match(profile, /risk=\{mode === "regular" \? serverRisk : serverRisk \?\? progressionRisk\}/);

  assert.match(panel, /loadAverageJson<unknown>\(`\/api\/progression\/timeline\?\$\{params\}`/);
  for (const parameter of [
    "mode,",
    "cycle: cycleId",
    "aid: String(aid)",
  ]) {
    assert.ok(panel.includes(parameter), `missing progression parameter: ${parameter}`);
  }
  assert.doesNotMatch(panel, /dimension|center: String/);
  assert.match(panel, /ProgressionTimelineChart/);
  assert.match(panel, /ProgressionTimelineResponse/);
  assert.match(panel, /setData\(result\)/);
  assert.match(panel, /timelineHasPoints,[\s\S]*?from "@\/lib\/progression-timeline-response"/);
  assert.match(panel, /\[aid, attempt, cycleId, forceRefresh, mode, onRiskChange, profileUpdatedAt, refreshRevision\]/);
  assert.doesNotMatch(panel, /params\.(?:set|append)\("revision"/);
  assert.match(panel, /role="status"/);
  assert.match(panel, /history\.ready \? "progression\.ready" : "progression\.collecting"/);
  assert.match(panel, /result\.history\?\.ready && validRisk\(result\.risk\) \? result\.risk : null/);
  assert.match(panel, /if \(controller\.signal\.aborted\) return/);
  assert.match(panel, /useFavorites/);
  assert.match(panel, /favorites\.filter\(\(favorite\) => favorite\.aid !== aid\)/);
  assert.match(panel, /const \[selection, setSelection\] = useState<ComparisonSelection>/);
  assert.match(panel, /selection\.ownerKey === mainIdentityKey \? selection\.aid : ""/);
  assert.match(panel, /const cacheKey = `\$\{mode\}\\0\$\{cycleId\}\\0\$\{favorite\.aid\}`/);
  assert.match(panel, /new AbortController\(\)/);
  assert.match(panel, /secondaryGeneration/);
  assert.match(panel, /secondaryController\.current\?\.abort\(\)/);
  assert.match(panel, /generation !== secondaryGeneration\.current/);
  assert.match(panel, /const activeSecondary = selectedFavorite && secondaryCandidate && validTimelineResponse/);
  assert.match(panel, /onChange=\{\(event\) => selectComparison\(event\.target\.value\)\}/);
  assert.match(panel, /validTimelineResponse\(result, \{ aid: favorite\.aid, mode, cycleId \}\)/);
  assert.match(panel, /if \(!validTimelineResponse\(result/);
  const timelineResponse = await readFile("lib/progression-timeline-response.ts", "utf8");
  assert.match(timelineResponse, /timeline\.identity\.aid === expected\.aid/);
  assert.match(timelineResponse, /timeline\.identity\.mode === expected\.mode/);
  assert.match(timelineResponse, /timeline\.identity\.cycleId === expected\.cycleId/);
  assert.match(panel, /timelineHasPlayerHistory,[\s\S]*?from "@\/lib\/progression-timeline-response"/);
  assert.match(timelineResponse, /timeline\.metrics\.xp, timeline\.metrics\.pvp_kd, timeline\.metrics\.ai_kd, timeline\.metrics\.survival/);
  assert.match(panel, /progression\.compare\.(?:authRequired|noFavorites|noEligible|historyLoading|noHistory|error)/);
  assert.match(panel, /profile-select/);
  assert.match(panel, /role="status"/);
  assert.match(chart, /cumulativeLevelBands/);
  assert.match(chart, /clipPath/);
  assert.match(chart, /data-metric=\{value\}/);
  assert.match(chart, /aria-pressed=\{metric === value\}/);
  assert.match(chart, /profileProgressionSegments\(source, metric, allHistory\)/);
  assert.match(chart, /comparison\?\.timeline.metrics\[key\]\?\.player/);
  assert.match(chart, /profileProgressionSegments\(comparisonSource, metric, allHistory\)/);
  assert.match(chart, /data.identity.mode === "pve" \? "ai_kd" : "pvp_kd"/);
  assert.match(chart, /const showOverall = overall && axis === "raids" && average.length > 0/);
  assert.match(chart, /profileChartTicks/);
  assert.match(chart, /profileProgressionTime/);
  assert.match(chart, /role="status"/);
  assert.match(chart, /onPointerMove/);
  assert.match(chart, /onFocus/);
  assert.match(chart, /event.key === "Escape"/);
  assert.match(chart, /ChartCrosshair/);
  assert.doesNotMatch(chart, /profile-chart-tooltip/);
  assert.doesNotMatch(chart, /<title>/);
  assert.match(dictionary, /"progression\.series\.overall": "Median PvP player"/);
  assert.match(dictionary, /"progression\.series\.overall": "Медианный игрок PvP"/);
  assert.match(dictionary, /"progression\.pointTipRange":/);
  assert.match(dictionary, /"progression\.timeline\.metric\.aiKd": "PvE K\/D"/);
  assert.match(dictionary, /"progression\.timeline\.axisPmcRaids":/);
  assert.match(dictionary, /"progression\.compare\.label":/);
  assert.match(dictionary, /"progression\.compare\.label":.*Сравнить прогрессию/);
  assert.match(dictionary, /"progression\.timeline\.axisDays":/);
  assert.doesNotMatch(dictionary, /"progression\.timeline\.snapshotMarker":/);
  assert.doesNotMatch(`${panel}\n${chart}`, /observationDay|Observation day|День наблюдения/);
  assert.doesNotMatch(panel, /seasonal-risk data-panel/);

  assert.match(score, /risk\?: RiskInput \| null/);
  assert.match(score, /const normalized = normalizeRisk\(risk \?\? legacyRisk\)/);
  assert.match(score, /statsKnown === false/);
});

test("progression APIs require a public active or archived season", async () => {
  const legacy = await readFile("app/api/seasonal/progression/route.ts", "utf8");
  assert.match(legacy, /!await resolvePublicSeason\(input\.cycleId\)/);
  // `/api/progression` used to be the third gate; `/api/progression/timeline` is the
  // route the profile UI actually calls, so it has to hold the same line.
  const timeline = await readFile("app/api/progression/timeline/route.ts", "utf8");
  assert.match(timeline, /!await resolvePublicSeason\(input\.cycleId\)/);
});

test("profile charts reserve space and keep point inspection accessible", async () => {
  const styles = await readFile("components/profile.css", "utf8");
  const chart = await readFile("components/ProgressionTimelineChart.tsx", "utf8");
  assert.match(chart, /className="profile-line-chart" style=\{\{ height \}\}/);
  assert.match(chart, /className="profile-chart-hit"/);
  assert.match(chart, /onPointerLeave/);
  assert.match(chart, /tabIndex=\{0\}/);
  assert.match(chart, /aria-label=\{pointLabel\(item\)\}/);
  assert.doesNotMatch(chart, /tooltipRef/);
  assert.match(styles, /profile-chart-tooltip/);
  assert.match(styles, /prefers-reduced-motion/);
  assert.doesNotMatch(styles, /cursor: (?:plus|zoom-in)/);
});

test("progression uses revision-aware five-hour bundle and timeline caches", async () => {
  const cache = await readFile("lib/seasonal/progression-cache.ts", "utf8");
  const flight = await readFile("lib/seasonal/progression-flight.ts", "utf8");
  const database = await readFile("lib/seasonal/progression-db.ts", "utf8");
  const legacy = await readFile("app/api/seasonal/progression/route.ts", "utf8");

  assert.match(cache, /unstable_cache\(/);
  assert.match(cache, /PROGRESSION_CACHE_TTL_SECONDS = 18_000/);
  assert.match(cache, /\["progression-bundle-v5"\]/);
  assert.match(cache, /\["progression-timeline-v3"\]/);
  assert.match(cache, /async \(\s*mode: ProgressionMode,\s*cycleId: string,\s*aid: number,\s*_personalRevision: number,\s*_populationGeneration: number,/);
  assert.doesNotMatch(cache, /kind: ProgressionKind/);
  assert.match(cache, /throw new UncacheableProgressionResult\("unavailable"\)/);
  assert.match(cache, /throw new UncacheableProgressionResult\("not-found"\)/);
  const { statisticsCacheHeaders } = await import("../lib/average-dynamic-cache.ts");
  assert.equal(statisticsCacheHeaders({ stale: false, generatedAt: 1 })["Cache-Control"], "no-store");
  assert.match(cache, /getLatestProgressionRevision\(\{ mode, cycleId, aid \}\)/);
  assert.match(cache, /`\$\{progressionFlightKey\(mode, cycleId, aid\)\}\\0\$\{revision \?\? "none"\}`/);
  assert.match(cache, /loadProgressionBundle\(mode, cycleId, aid, revision\)/);
  assert.match(cache, /getCachedProgressionTimeline/);
  assert.match(cache, /getProgressionTimelineRevisions\(\{ mode, cycleId, aid \}\)/);
  assert.match(cache, /loadProgressionTimeline\(mode, cycleId, aid, personalRevision, populationGeneration\)/);
  assert.match(cache, /\\0timeline\\0\$\{personalRevision\}\\0\$\{populationGeneration\}/);
  assert.match(flight, /load\(\)\.finally/);
  assert.match(flight, /inFlight\.delete\(key\)/);

  assert.match(database, /getProgressionBundleQuery/);
  assert.match(database, /getLatestProgressionRevision/);
  assert.match(database, /SELECT generation AS revision FROM progression_materializations/);
  assert.match(database, /PROGRESSION_KINDS\.map/);
  assert.match(database, /mergeProgressionBundle/);
  assert.equal(
    (database.match(/await details\(/g) ?? []).length,
    2,
    "shared details should run once for the bundle and once for the timeline",
  );
  assert.match(legacy, /getCachedProgressionBundle\(input\.mode, input\.cycleId, input\.aid\)/);
  assert.match(legacy, /result\.bundle\[input\.kind\]/);
  assert.match(legacy, /function errorResponse\(error: string, status: number\)/);
  assert.match(legacy, /\{ status, headers: \{ "Cache-Control": "no-store" \} \}/);
  assert.doesNotMatch(legacy, /NextResponse\.json\(\{ error:/);
  assert.match(legacy, /statisticsCacheHeaders\(\{ stale: result\.stale/);
  assert.doesNotMatch(legacy, /searchParams[\s\S]*?revision/);
});

test("regular average mounts median raid progression and cumulative tooltips include XP level", async () => {
  const canonical = await readFile("app/average/[mode]/page.tsx", "utf8");
  const average = await readFile("components/AveragePage.tsx", "utf8");
  const progression = await readFile("components/RegularAverageProgression.tsx", "utf8");
  const chart = await readFile("components/SeasonalProgressionChart.tsx", "utf8");
  const route = await readFile("app/api/progression/average/route.ts", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  assert.match(canonical, /PLAYER_LEVELS_V2026_07_22/);
  assert.match(canonical, /levelBands=\{levelBands\}/);
  assert.doesNotMatch(canonical, /await getPlayerLevels\(\)/);
  assert.match(average, /const showAverageProgression = mode === "regular" \|\| mode === "pve" \|\| mode === "seasonal";/);
  assert.match(average, /\{showAverageProgression && levelBands\.length > 0 && \(/);
  assert.match(average, /<RegularAverageProgression$/m);
  assert.match(average, /levelBands=\{levelBands\}/);
  assert.ok(
    average.indexOf("<RegularAverageProgression") > average.indexOf("<AverageSelectionCompare"),
    "regular progression should render after the selection comparison",
  );
  assert.match(average, /<AverageSelectionCompare[\s\S]*?selection=\{averages\}/);
  assert.match(progression, /loadAverageJson<ProgressionAverageResponse>\(`\/api\/progression\/average/);
  assert.match(progression, /<AverageMetricOverlay mode=\{mode\} cycleId=\{cycleId\} \/>/);
  assert.match(progression, /data\?\.mode === mode/);
  assert.doesNotMatch(progression, /setData\(null\)/);
  assert.match(progression, /onUpdate: \(next\) => \{ setData\(next\); setError\(""\); \}/);
  assert.equal((progression.match(/averageOnly/g) ?? []).length, 1);
  assert.match(progression, /mode = "regular"/);
  assert.match(progression, /if \(mode !== "regular"\) \{\s*params\.set\("mode", mode\);\s*params\.set\("cycle", cycleId\);/);
  assert.match(chart, /levelAtExperience\(point\.value, levelBands\)/);
  assert.match(chart, /seasonal\.levelBand", \{ level: levelAtExperience\(value, levelBands\)/);
  assert.match(chart, /progression\.xpLevelValue/);
  assert.match(chart, /aria-label=\{label\}/);
  assert.match(chart, /function moscowTimestamp\(timestamp: number, lang: string\)/);
  assert.match(chart, /point\.periodStartAt == null \? null : moscowTimestamp\(point\.periodStartAt, lang\)/);
  assert.doesNotMatch(chart, /point\.periodStartAt[\s\S]*toISOString\(\)\.slice/);
  assert.match(route, /getPublishedProgressionAverage\(mode, "persistent"\)/);
  assert.match(route, /AVERAGE_CACHE_CONTROL/);
  assert.doesNotMatch(route, /loadDynamicAverage\(|computeCohortInBackground/);
  assert.match(dictionary, /"progression\.xpLevelValue": "XP \{xp\} · Level \{level\}"/);
  assert.match(dictionary, /"progression\.xpLevelValue": "опыт: \{xp\} · уровень \{level\}"/);
});
test("average dashboard publishes standard variants outside the web process and keeps HTTP warming manual", async () => {
  const cache = await readFile("lib/average-cache.ts", "utf8");
  const average = await readFile("app/api/average/route.ts", "utf8");
  const seasonal = await readFile("app/api/seasonal/average/route.ts", "utf8");
  const progression = await readFile("app/api/progression/average/route.ts", "utf8");
  const page = await readFile("components/AveragePage.tsx", "utf8");
  const warmer = await readFile("scripts/warm-average-cache.mjs", "utf8");
  const dockerfile = await readFile("Dockerfile", "utf8");
  const startup = await readFile("scripts/start-web.mjs", "utf8");
  const supervisor = await readFile("scripts/supervise-worker.mjs", "utf8");
  const materializer = await readFile("scripts/materialize-average-publications.mjs", "utf8");
  const publication = await readFile("lib/average-publication.ts", "utf8");
  const client = await readFile("lib/client-average-request.ts", "utf8");

  assert.match(cache, /30 \* 60/);
  assert.match(cache, /s-maxage=\$\{AVERAGE_CACHE_TTL_SECONDS\}/);
  assert.match(average, /fallbackKey: dynamicKey/);
  assert.match(average, /if \(!isGameMode\(rawMode\) \|\| rawMode === "seasonal"\)/);
  assert.match(average, /computeAverageInBackground\(\s*rawMode,/);
  assert.match(seasonal, /fallbackKey: dynamicKey/);
  assert.match(progression, /getPublishedProgressionAverage\(mode, "persistent"\)/);
  assert.match(page, /showAverageProgression = mode === "regular" \|\| mode === "pve" \|\| mode === "seasonal"/);
  assert.match(page, /showAverageProgression && levelBands\.length > 0/);
  assert.match(page, /const identity = `\$\{props\.mode \?\? "regular"\}:\$\{props\.cycleId \?\? "persistent"\}`/);
  assert.match(page, /<AveragePageContent key=\{identity\}/);
  for (const mode of ["regular", "pve", "arena"]) assert.match(warmer, new RegExp(`"${mode}"`));
  assert.match(warmer, /SEASONAL_CYCLE_ID/);
  assert.match(warmer, /api\/progression\/average\?mode=pve/);
  assert.match(warmer, /api\/average\/achievements\?mode=regular/);
  assert.match(warmer, /api\/average\/achievements\?mode=pve/);
  assert.match(warmer, /api\/average\/achievements\?mode=seasonal&cycle=/);
  assert.match(dockerfile, /warm-average-cache\.mjs/);
  assert.match(dockerfile, /start-web\.mjs/);
  assert.doesNotMatch(startup, /warm-average-cache\.mjs/);
  assert.doesNotMatch(startup, /AVERAGE_WARM_BASE_URL/);
  assert.match(startup, /materialize-average-publications\.mjs/);
  assert.match(startup, /superviseWorker\("average"/);
  assert.match(supervisor, /priority\(child\.pid, 19\)/);
  assert.doesNotMatch(materializer, /fetch\(|\/api\/average/);
  assert.match(materializer, /arenaProfileSyncActive/);
  assert.match(materializer, /arena_profile_sync_lease/);
  assert.match(materializer, /SQLITE_PATH/);
  assert.match(publication, /BEGIN IMMEDIATE/);
  assert.match(publication, /LIMIT 2/);
  assert.match(average, /readAveragePublication/);
  assert.match(seasonal, /readAveragePublication/);
  assert.match(client, /activePrefetches < 2/);
  assert.match(client, /slow-2g/);
});

test("Seasonal averages refresh on publication generation and keep JSON responses uncached", async () => {
  const cache = await readFile("lib/average-cache.ts", "utf8");
  const seasonal = await readFile("app/api/seasonal/average/route.ts", "utf8");
  const sync = await readFile("app/api/operator/seasonal/profile-sync/route.ts", "utf8");

  assert.match(cache, /export const SEASONAL_AVERAGE_CACHE_TAG = "average-seasonal-dashboard-v2"/);
  assert.match(seasonal, /JSON\.stringify\(\[dynamicKey, published\?\.generation \?\? 0\]\)/);
  assert.match(seasonal, /if \(!lookup\.available\) throw new SeasonalAverageUnavailableError\(\)/);
  assert.doesNotMatch(seasonal, /return \{ status: "unavailable" as const \}/);
  // The cross-section SQL is synchronous node:sqlite, so it has to leave the
  // HTTP process: a DatabaseSync scan cannot be interrupted by the route's
  // timeout, it only stalls the event loop for its whole duration.
  assert.match(seasonal, /computeCohortInBackground\(\{\s*kind: "seasonal_average"/);
  assert.doesNotMatch(seasonal, /getSeasonalAverageCrossSectionQuery/);
  assert.match(seasonal, /"Cache-Control": "no-store"/);
  assert.match(sync, /import \{ revalidateTag \} from "next\/cache"/);
  assert.match(sync, /if \(result\.capture\.inserted === true\) \{\s*revalidateTag\(SEASONAL_AVERAGE_CACHE_TAG, "max"\);\s*await markAveragePublicationDirty\(seasonalPublicationScope\(cycle\.cycleId\)\);\s*\}/s);
  assert.doesNotMatch(sync, /warmAverageCaches|after\(/);
  assert.equal((sync.match(/revalidateTag\(/g) ?? []).length, 1);
  assert.ok(
    sync.indexOf("if (!result.ok)") < sync.indexOf("result.capture.inserted === true"),
    "failed captures must return before tag invalidation",
  );
});

test("PVP Season uses one canonical public route and keeps the internal seasonal identity", async () => {
  const modes = await readFile("types/seasonal.ts", "utf8");
  const averageRoute = await readFile("app/average/[mode]/page.tsx", "utf8");
  const playerRoute = await readFile("app/player/[[...segments]]/page.tsx", "utf8");
  const switcher = await readFile("components/ProfileModeSwitch.tsx", "utf8");
  const dictionary = await readFile("lib/i18n/messages.json", "utf8");

  assert.match(modes, /SEASON_ROUTE_MODE = "pvp-season"/);
  assert.match(modes, /function appRouteMode\(mode: GameMode\)/);
  assert.match(modes, /function gameModeFromAppRoute\(value: unknown\)/);
  assert.match(averageRoute, /gameModeFromAppRoute\(routeMode\)/);
  assert.match(playerRoute, /gameModeFromAppRoute\(routeMode\)/);
  assert.match(averageRoute, /if \(!mode\) notFound\(\)/);
  assert.match(playerRoute, /if \(segments\.length < 1 \|\| segments\.length > 2 \|\| !aid \|\| !mode\) notFound\(\)/);
  assert.match(switcher, /const routeMode = appRouteMode\(mode\)/);
  assert.match(dictionary, /"fav\.mode\.seasonal": "PVP-SEASON"/);
  assert.match(dictionary, /"fav\.mode\.seasonal": "PVP-СЕЗОН"/);
});

test("PvE profiles use the persistent shell and mode-scoped UI data", async () => {
  const regular = await readFile("components/RegularPlayer.tsx", "utf8");
  const shell = await readFile("components/ProfileShell.tsx", "utf8");
  const progression = await readFile("components/ProgressionPanel.tsx", "utf8");
  const radar = await readFile("components/PlayerRadarComparison.tsx", "utf8");
  const achievements = await readFile("components/ProfileAchievements.tsx", "utf8");

  assert.match(regular, /function LegacyPlayer\([\s\S]*?mode\?: "regular" \| "pve"/);
  assert.match(regular, /<ProfileShell[\s\S]*?mode=\{mode\}[\s\S]*?overviewCards=\{regularOverviewCards\}/);
  assert.match(regular, /<ProgressionPanel[\s\S]*?mode=\{mode\}[\s\S]*?cycleId="persistent"/);
  assert.match(regular, /<CheaterScore compact risk=\{mode === "regular" \? serverRisk : serverRisk \?\? progressionRisk\} mode=\{mode\}/);
  assert.match(regular, /<PlayerRadarComparison[\s\S]*?stats=\{stats\} mode=\{mode\} cycleId="persistent"/);
  assert.match(regular, /<ProfileAchievements\s+items=\{regularAchievementItems\}/);
  assert.match(regular, /hasVisibleSkills\(regularSkillItems\)/);
  assert.match(shell, /const arena = mode === "arena";/);
  assert.match(shell, /const sectionIds = arena \? .* : SECTION_IDS\.slice\(1\)/);
  assert.match(shell, /\{!arena && \(overviewCards/);
  assert.match(progression, /mode\?: "regular" \| "pve" \| "seasonal"/);
  assert.match(radar, /if \(mode === "arena"\)/);
  assert.doesNotMatch(radar, /if \(mode !== "regular" && mode !== "seasonal"\)/);
  assert.match(achievements, /items: readonly unknown\[\] \| null \| undefined/);
});

test("PvE averages include the persistent progression charts", async () => {
  const page = await readFile("components/AveragePage.tsx", "utf8");
  const route = await readFile("app/average/[mode]/page.tsx", "utf8");
  const averageProgression = await readFile("components/RegularAverageProgression.tsx", "utf8");
  const chart = await readFile("components/SeasonalProgressionChart.tsx", "utf8");

  assert.match(page, /mode === "regular" \|\| mode === "pve" \|\| mode === "seasonal"/);
  assert.match(page, /mode=\{mode === "seasonal" \? "seasonal" : mode === "pve" \? "pve" : "regular"\}/);
  assert.match(route, /if \(mode === "regular" \|\| mode === "pve"\)/);
  assert.match(averageProgression, /mode\?: "regular" \| "pve" \| "seasonal"/);
  assert.match(averageProgression, /if \(mode !== "regular"\)/);
  assert.match(chart, /const persistent = mode !== "seasonal"/);
});

test("the shell renders no section anchor for an empty slot and links only rendered ones", async () => {
  const shell = await readFile("components/ProfileShell.tsx", "utf8");

  assert.match(shell, /function hasSectionContent\(children: ReactNode\): boolean \{\s*return children !== undefined && children !== null && children !== false;/);
  assert.match(shell, /function ProfileShellSection\(\{ id, children \}[\s\S]*?if \(!hasSectionContent\(children\)\) return null;/);
  assert.match(shell, /const sectionIds = baseSectionIds\.filter\(\(id\) =>\s*id === "overview" \|\| hasSectionContent\(sectionContent\[id\]\)/);
  assert.doesNotMatch(shell, /achievements !== undefined && <ProfileShellSection/);
  assert.match(shell, /\{\(hasSectionContent\(risk\) \|\| hasSectionContent\(comparison\)\) && \(\s*<div className="profile-analysis">/);
});

test("an unknown progression survival rate is never rendered as a percentage", async () => {
  const panel = await readFile("components/ProgressionPanel.tsx", "utf8");
  const card = await readFile("components/StatCard.tsx", "utf8");

  // The progression placeholder is the local helper's em dash, not a dictionary value, so
  // the defect reads `—%` in both languages. `number()` emits it for a null, an undefined,
  // and a missing `longTerm`, which is what an empty interval set produces.
  assert.match(
    panel,
    /function number\(value: number \| null \| undefined, digits = 1\): string \{\s*return value == null \|\| !Number\.isFinite\(value\)\s*\? "\u2014"/,
  );

  // The general rule: a value built from `number()` may be that placeholder, so it must
  // not also carry a literal suffix. Asserted over every such card in the file rather than
  // on one line, so a new one cannot reintroduce it.
  const placeholderCards = panel.split("\n").filter((line) => line.includes("value={number("));
  assert.ok(placeholderCards.length >= 4, `expected the progression placeholder cards, found ${placeholderCards.length}`);
  for (const line of placeholderCards) {
    assert.doesNotMatch(line, /suffix="/, `a placeholder value must not carry a literal suffix: ${line.trim()}`);
  }

  // The guard is the same expression the value is computed from, so it cannot drift from
  // the fallback: an absent `longTerm` and a null `survivalRate` both withhold the unit.
  assert.match(
    panel,
    /<StatCard label=\{t\("seasonal\.metric\.survival"\)\} value=\{number\(longTerm\?\.survivalRate\)\} suffix=\{longTerm\?\.survivalRate == null \? undefined : "%"\} \/>/,
  );
  // The siblings in the same block are dimensionless ratios and must stay suffix-free.
  assert.match(panel, /<StatCard label=\{t\("seasonal\.metric\.pvpKd"\)\} value=\{number\(longTerm\?\.pvpKd\)\} \/>/);
  assert.equal(placeholderCards.filter((line) => /suffix[:={]/.test(line)).length, 1, "the survival card is the only suffixed card in the block");

  // The renderer and the helper stay generic: each prints what the caller supplies, and
  // neither learns what a placeholder string means.
  assert.match(card, /\{suffix && <span className="metric-card__suffix ml-1">\{suffix\}<\/span>\}/);
  assert.doesNotMatch(panel, /common\.unknown|common\.notAvailable/);
});

// Exercise the actual component with queued network responses. The hook adapter
// keeps state and effect cleanup per React key so navigation can be tested
// without a browser dependency in the Node-only test suite.
async function reportButtonHarness() {
  const ts = createRequire(import.meta.url)("typescript");
  const runtime = createRequire(import.meta.url)("react/jsx-runtime");
  const source = await readFile("components/CheaterReportButton.tsx", "utf8");
  const compiled = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX } }).outputText;
  const makeInstance = () => ({ slots: [], cursor: 0, active: true });
  const root = makeInstance();
  let child, childKey, current, tree, dirty = false;
  let props = { aid: 7, mode: "regular", cycle: "persistent" };
  let authStatus = "authenticated";
  const requests = [];
  const effects = [];
  const react = {
    useId: () => "auth-hint",
    useState(initial) {
      const owner = current, index = owner.cursor++;
      if (!(index in owner.slots)) owner.slots[index] = typeof initial === "function" ? initial() : initial;
      return [owner.slots[index], (next) => {
        if (!owner.active) return;
        const value = typeof next === "function" ? next(owner.slots[index]) : next;
        if (!Object.is(owner.slots[index], value)) { owner.slots[index] = value; dirty = true; }
      }];
    },
    useEffect(effect, deps) {
      const owner = current, index = owner.cursor++;
      const previous = owner.slots[index];
      if (previous && deps.every((value, i) => Object.is(value, previous.deps[i]))) return;
      const entry = { deps, cleanup: undefined };
      owner.slots[index] = entry;
      effects.push(() => { previous?.cleanup?.(); entry.cleanup = effect(); });
    },
  };
  const exports = {};
  new Function("exports", "require", "fetch", compiled)(exports, (specifier) => {
    if (specifier === "react") return react;
    if (specifier === "react/jsx-runtime") return runtime;
    if (specifier === "@/lib/favorites/context") return { useFavorites: () => ({ authStatus }) };
    if (specifier === "@/lib/i18n/context") return { useI18n: () => ({ t: (key) => key }) };
    throw new Error(specifier);
  }, (url, options = {}) => new Promise((resolve, reject) => requests.push({ url, options, resolve, reject })));
  const dispose = (owner) => { owner.active = false; for (const slot of owner.slots) slot?.cleanup?.(); };
  const render = () => {
    dirty = false;
    current = root; root.cursor = 0;
    tree = exports.default(props);
    if (typeof tree.type === "function") {
      if (!child || childKey !== tree.key) { if (child) dispose(child); child = makeInstance(); childKey = tree.key; }
      current = child; child.cursor = 0;
      tree = tree.type(tree.props);
    }
    while (effects.length) effects.shift()();
  };
  const flush = async () => { for (let n = 0; n < 5; n++) { await new Promise(setImmediate); if (dirty) render(); } };
  const find = (element, type) => {
    if (!element || typeof element !== "object") return;
    if (element.type === type) return element;
    for (const next of [element.props?.children].flat(Infinity)) { const found = find(next, type); if (found) return found; }
  };
  render(); await flush();
  return {
    requests, button: () => find(tree, "button").props,
    async click() { const button = find(tree, "button").props; if (!button.disabled) button.onClick(); await flush(); },
    async answer(request, body, ok = true) { request.resolve({ ok, json: async () => body }); await flush(); },
    async navigate(next, auth = authStatus) { props = { ...props, ...next }; authStatus = auth; render(); await flush(); },
  };
}

test("report button waits for its saved mark and supports removal and re-marking", async () => {
  const ui = await reportButtonHarness();
  assert.equal(ui.button().disabled, true, "the saved mark is not known yet");
  await ui.click();
  assert.equal(ui.requests.length, 1, "no write may race the initial read");
  await ui.answer(ui.requests[0], { count: 3, reportedByMe: true });
  assert.equal(ui.button().disabled, false);
  assert.equal(ui.button()["aria-pressed"], true);
  await ui.click();
  assert.equal(ui.button().disabled, true);
  assert.equal(ui.requests[1].options.method, "DELETE");
  assert.deepEqual(JSON.parse(ui.requests[1].options.body), { aid: 7 });
  await ui.answer(ui.requests[1], { count: 2 });
  assert.equal(ui.button()["aria-pressed"], false);
  await ui.click();
  assert.equal(ui.requests[2].options.method, "POST");
  await ui.answer(ui.requests[2], { count: 3 });
  assert.equal(ui.button()["aria-pressed"], true);
});

test("report read failures retry the read before permitting a write", async () => {
  const ui = await reportButtonHarness();
  await ui.answer(ui.requests[0], { error: "unavailable" }, false);
  assert.equal(ui.button().disabled, false, "a failed read remains retryable");
  await ui.click();
  assert.equal(ui.requests[1].options.method ?? "GET", "GET");
  await ui.answer(ui.requests[1], { count: 1, reportedByMe: true });
  await ui.click();
  assert.equal(ui.requests[2].options.method, "DELETE");
});

test("report navigation isolates pending writes and resets the next profile before its read", async () => {
  const ui = await reportButtonHarness();
  await ui.answer(ui.requests[0], { count: 3, reportedByMe: true });
  await ui.click();
  await ui.navigate({ aid: 8 });
  assert.equal(ui.button().disabled, true, "the new profile must load its own mark");
  await ui.answer(ui.requests[2], { count: 4, reportedByMe: true });
  await ui.answer(ui.requests[1], { count: 2 });
  assert.equal(ui.button()["aria-pressed"], true, "an old DELETE response cannot clear the new profile's mark");
  await ui.click();
  assert.deepEqual(JSON.parse(ui.requests[3].options.body), { aid: 8 });
});

test("report loading ignores stale reads and authentication changes", async () => {
  const ui = await reportButtonHarness();
  await ui.navigate({ aid: 8 });
  await ui.answer(ui.requests[1], { count: 4, reportedByMe: true });
  await ui.answer(ui.requests[0], { count: 0, reportedByMe: false });
  assert.equal(ui.button()["aria-pressed"], true);
  await ui.click();
  await ui.navigate({}, "unauthenticated");
  await ui.answer(ui.requests[2], { count: 3 });
  assert.equal(ui.button().disabled, true);
  await ui.navigate({}, "authenticated");
  assert.equal(ui.button().disabled, true);
  await ui.answer(ui.requests[3], { count: 5, reportedByMe: true });
  assert.equal(ui.button()["aria-pressed"], true);
});

test("report write failures keep the mark and allow retrying the same action", async () => {
  const ui = await reportButtonHarness();
  await ui.answer(ui.requests[0], { count: 3, reportedByMe: true });
  await ui.click();
  await ui.answer(ui.requests[1], { error: "unavailable" }, false);
  assert.equal(ui.button()["aria-pressed"], true);
  assert.equal(ui.button().disabled, false);
  await ui.click();
  assert.equal(ui.requests[2].options.method, "DELETE");
  await ui.answer(ui.requests[2], { count: 2 });
  assert.equal(ui.button()["aria-pressed"], false);
});

test("report actions follow the current game mode while keeping a global mark", async () => {
  const ui = await reportButtonHarness();
  await ui.answer(ui.requests[0], { count: 3, reportedByMe: true });
  for (const mode of ["regular", "pve", "arena", "seasonal"]) {
    const cycle = mode === "seasonal" ? "current-cycle" : "persistent";
    await ui.navigate({ mode, cycle });
    assert.equal(ui.button()["aria-pressed"], true);
    await ui.click();
    const removal = ui.requests.at(-1);
    assert.equal(removal.options.method, "DELETE");
    assert.deepEqual(JSON.parse(removal.options.body), { aid: 7 });
    await ui.answer(removal, { count: 2 });
    await ui.click();
    const addition = ui.requests.at(-1);
    assert.equal(addition.options.method, "POST");
    assert.deepEqual(JSON.parse(addition.options.body), { aid: 7, mode, cycle });
    await ui.answer(addition, { count: 3 });
  }
});


test("the runtime Arena rollout changes only population ingress to document navigation", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript");
  const React = require("react");
  const { renderToStaticMarkup } = require("react-dom/server");
  const originalJsx = require("react/jsx-runtime");
  const native = [], nextLinks = [], before = [], events = [], warms = [], history = [];
  let pathname = "/population/regular";
  let query = "statistic=median&period=90d";
  const runtime = Object.fromEntries(["jsx", "jsxs"].map((name) => [name, (type, props, key) => {
    if (type === "a") native.push(props);
    return originalJsx[name](type, props, key);
  }]));
  runtime.Fragment = originalJsx.Fragment;
  function NextLink(props) {
    nextLinks.push(props);
    return React.createElement("a", { href: props.href, className: props.className,
      "aria-current": props["aria-current"], "aria-busy": props["aria-busy"] }, props.children);
  }
  const router = { back: () => history.push("back"), replace: (url) => history.push(url) };
  const compile = async (path, bindings = {}) => {
    const source = await readFile(path, "utf8");
    const output = ts.transpileModule(source, { compilerOptions: {
      module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true,
    } }).outputText;
    const compiledModule = { exports: {} };
    new Function("require", "module", "exports", output)((name) => {
      if (name in bindings) return bindings[name];
      if (name === "react/jsx-runtime") return runtime;
      if (name.startsWith("@/components/") || name === "next/script") return () => null;
      if (name === "./globals.css") return {};
      return require(name);
    }, compiledModule, compiledModule.exports);
    return compiledModule.exports;
  };
  const bridge = await compile("lib/native-routes-context.tsx");
  const active = await compile("lib/active-link.ts");
  const modes = await compile("types/seasonal.ts");
  const { default: Switcher } = await compile("components/ProfileModeSwitch.tsx", {
    "next/link": NextLink,
    "next/navigation": { usePathname: () => pathname, useRouter: () => router,
      useSearchParams: () => new URLSearchParams(query) },
    "@/lib/i18n/context": { useI18n: () => ({ t: (key) => key }) },
    "@/components/SeasonPicker": { useSeasons: () => [], SeasonPicker: () => null },
    "@/lib/native-routes-context": bridge,
    "@/lib/active-link": active,
    "@/lib/client-profile-request": { warmPlayerProfileResponse: (url) => warms.push(url) },
    "@/types/seasonal": modes,
  });
  const passthrough = ({ children }) => children;
  const { default: RootLayout } = await compile("app/layout.tsx", {
    "next/headers": { headers: async () => new Headers({ host: "localhost" }) },
    "@/lib/i18n/context": { LanguageProvider: passthrough },
    "@/lib/favorites/context": { FavoritesProvider: passthrough },
    "@/lib/native-routes-context": bridge,
    "@/lib/i18n/server": { resolveLang: async () => "en" },
    "@/lib/i18n/dictionary": { messagesFor: () => ({}) },
  });
  const previousEnv = process.env.ARENA_UI_UPSTREAM;
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const previousFetch = globalThis.fetch;
  Object.defineProperty(globalThis, "window", { configurable: true, value: {
    history: { length: 4 }, dispatchEvent: (event) => { events.push(event.type); return true; },
  } });
  globalThis.fetch = async () => ({ ok: true });
  const click = (extra = {}) => ({ button: 0, metaKey: false, ctrlKey: false, shiftKey: false,
    altKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, ...extra });
  async function render(upstream, props = { current: "regular", page: "average" }, layout = true) {
    if (upstream === undefined) delete process.env.ARENA_UI_UPSTREAM;
    else process.env.ARENA_UI_UPSTREAM = upstream;
    native.length = 0; nextLinks.length = 0; before.length = 0; events.length = 0; warms.length = 0;
    active.resetActiveLinkStateForTests();
    const child = React.createElement(Switcher, { ...props, onBeforeNavigate: (mode) => before.push(mode) });
    return renderToStaticMarkup(layout ? await RootLayout({ children: child }) : child);
  }
  try {
    for (const upstream of [undefined, "web:3000", "127.0.0.1:3001"]) {
      const html = await render(upstream);
      assert.equal(native.length, 0, "off keeps every existing Next Link");
      assert.equal(nextLinks.length, 4);
      assert.ok(nextLinks.every((link) => link.prefetch === true && link.scroll === false));
      assert.ok(html.includes('href="/population/arena"'));
      const arena = nextLinks.find((link) => link.href === "/population/arena");
      arena.onClick(click());
      assert.deepEqual(before, [], "onClick alone is not Next navigation");
      arena.onNavigate();
      assert.deepEqual(before, ["arena"]);
    }
    const html = await render("web:3001");
    assert.equal(native.length, 1);
    assert.equal(nextLinks.length, 3);
    const arena = native[0];
    assert.equal(arena.href, "/population/arena", "population links retain their existing query-free URL");
    assert.equal(arena.children, "fav.mode.arena");
    assert.equal(arena.className, "mode-switch__item");
    assert.equal(arena["aria-busy"], undefined);
    assert.equal(arena["aria-current"], undefined);
    assert.equal(arena.prefetch, undefined);
    assert.equal(arena.onNavigate, undefined);
    assert.ok(html.includes('aria-current="page"'));
    assert.ok(!html.includes("web:3001"), "the server serializes a boolean, not its environment");
    const plain = click(); arena.onClick(plain);
    assert.equal(plain.defaultPrevented, false, "the browser owns the document navigation");
    assert.deepEqual(before, ["arena"]);
    assert.deepEqual(events, ["profile-mode-navigate"]);
    assert.deepEqual(warms, [], "population navigation never starts player warmups");
    for (const extra of [{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { altKey: true }, { button: 1 }, { defaultPrevented: true }]) {
      before.length = 0; events.length = 0; active.resetActiveLinkStateForTests();
      arena.onClick(click(extra));
      assert.deepEqual(before, [], "modified/prevented clicks leave cleanup and navigation alone");
      assert.deepEqual(events, []);
    }
    pathname = "/population/arena";
    await render("web:3001", { current: "arena", page: "average" });
    assert.equal(native[0]["aria-current"], "page");
    const activeClick = click(); native[0].onClick(activeClick);
    assert.equal(activeClick.defaultPrevented, true, "an active destination keeps the existing back affordance");
    assert.equal(history.at(-1), "back");
    assert.deepEqual(before, []);
    assert.deepEqual(events, []);
    pathname = "/player/pvp-season/42"; query = "radarDemo=1&cycle=old";
    await render("web:3001", { current: "seasonal", page: "player", aid: 42, seasonalCycleId: "s1" });
    assert.equal(native.length, 0, "Arena profiles remain Next pages");
    assert.equal(nextLinks.find((link) => link.href.startsWith("/player/arena/")).href, "/player/arena/42");
    assert.equal(nextLinks.find((link) => link.href.startsWith("/player/regular/")).href, "/player/regular/42?radarDemo=1");
    assert.equal(nextLinks.find((link) => link.href.startsWith("/player/pvp-season/")).href, "/player/pvp-season/42?radarDemo=1&cycle=s1");
    await render("web:3001", { current: "regular", page: "average" }, false);
    assert.equal(native.length, 0, "a missing provider defaults to the legacy router even with a server env flag");
    assert.equal(nextLinks.length, 4);
    const clientSources = await Promise.all(["lib/native-routes-context.tsx", "components/ProfileModeSwitch.tsx"].map((file) => readFile(file, "utf8")));
    assert.ok(clientSources.every((source) => !source.includes("process.env")));
  } finally {
    if (previousEnv === undefined) delete process.env.ARENA_UI_UPSTREAM; else process.env.ARENA_UI_UPSTREAM = previousEnv;
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow); else delete globalThis.window;
    globalThis.fetch = previousFetch;
  }
});


test("player mode tabs share the compact loading, populated and empty masthead", async () => {
  const [shell, arena, empty, header, modes, css] = await Promise.all(
    ["ProfileShell.tsx","ArenaPlayer.tsx","ProfileEmpty.tsx","ProfileHeader.tsx","ProfileModeSwitch.tsx","profile.css"].map(file => readFile(`components/${file}`, "utf8"))
  );
  for (const source of [shell, arena, empty]) assert.match(source, /page-frame profile-page profile-summary/);
  const loading = shell.slice(shell.indexOf("export function ProfileShellLoading"), shell.indexOf("function ProfileShellLoadingSection"));
  assert.match(loading, /profile-header__bar[\s\S]*<ProfileModeSwitch/);
  assert.match(header, /profile-header__bar[\s\S]*<ProfileModeSwitch/);
  assert.match(arena, /if \(loading && !profile && !legacyBody\) return <ProfileShellLoading mode="arena" aid=\{numericAid\}/);
  assert.match(empty, /profile-header__bar[\s\S]*<ProfileModeSwitch/);
  assert.match(modes, /page === "player" && \(mode === "regular" \|\| mode === "seasonal"\)/);
  assert.match(modes, /mode === current \? currentHash : ""/);
  assert.match(css, /\.profile-summary \.profile-header__top \{ min-height:/);
  assert.match(css, /\.profile-summary \.mode-switch__item,\s*\.profile-summary \.mode-switch__item\[aria-current="page"\] \{ font-weight: 600/);
});

test("compact season picker keeps dates in the list, marks the active archive and uses a static chip for one season", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript");
  const { createElement } = require("react");
  const { renderToStaticMarkup } = require("react-dom/server");
  const compile = async (path, bindings = {}) => {
    const source = await readFile(path, "utf8");
    const { outputText } = ts.transpileModule(source, { compilerOptions: {
      module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022,
      jsx: ts.JsxEmit.ReactJSX,
    } });
    const compiled = { exports: {} };
    new Function("require", "module", "exports", outputText)(
      name => bindings[name] ?? require(name), compiled, compiled.exports,
    );
    return compiled.exports;
  };
  const presentation = await compile("lib/seasonal/presentation.ts");
  const { SeasonPicker } = await compile("components/SeasonPicker.tsx", {
    "@/lib/seasonal/presentation": presentation,
    "@/lib/i18n/context": { useI18n: () => ({ lang: "en" }) },
  });
  const now = Date.now();
  const current = { cycleId: "untar-control-s2", startsAt: now - 100, endsAt: null };
  const archive = { cycleId: "kord-breach-s1", startsAt: now - 200, endsAt: now - 100 };
  const render = (seasons, cycleId) => renderToStaticMarkup(createElement(SeasonPicker, { seasons, cycleId }));

  const html = render([current, archive], archive.cycleId);
  assert.match(html, /<details[^>]*data-theme="ember"/);
  assert.match(html, /<summary[^>]*><strong>Kord Breach<\/strong><svg/);
  assert.match(html, /<button[^>]*aria-current="true"[^>]*>[\s\S]*?<strong>Kord Breach<\/strong>[\s\S]*?Archive[\s\S]*?2026/);
  assert.match(html, /data-theme="frost"[\s\S]*?Untar Control[\s\S]*?Current/);
  assert.doesNotMatch(html, /<select|<option/);
  assert.match(render([current, archive]), /<summary[^>]*><strong>Untar Control<\/strong>/);
  const missing = render([current, archive], "not-in-list");
  assert.doesNotMatch(missing, /aria-current="true"/);
  assert.match(missing, /<summary[^>]*><strong>PvP season<\/strong>/);

  const single = render([archive], archive.cycleId);
  assert.match(single, /class="season-picker season-picker--single" data-theme="ember"/);
  assert.match(single, /<strong>Kord Breach<\/strong>/);
  assert.doesNotMatch(single, /<details|<summary|<button|<select/);
  assert.equal(render([]), "");
});
test("unpinned seasonal player route opens the latest configured season even without a snapshot", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript");
  const source = await readFile("app/player/[[...segments]]/page.tsx", "utf8");
  const { outputText } = ts.transpileModule(source, { compilerOptions: {
    module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022,
    jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true,
  } });
  const calls = [];
  const empty = () => null;
  const config = { current: { cycleId: "untar-control-s2", startsAt: Date.parse("2026-12-26T00:00:00+03:00") } };
  const bindings = {
    "next/server": { connection: async () => {} },
    "next/navigation": { notFound: () => { throw Error("not found"); } },
    "@/components/RegularPlayer": empty,
    "@/components/ModeUnavailable": empty,
    "@/components/ProfileShell": { ProfileShellLoading: empty },
    "@/components/SeasonalPlayer": empty,
    "@/lib/seasonal/public-cycles": {
      configuredPublicCycles: () => config,
      resolvePublicSeason: async (id, context) => {
        assert.equal(context, config);
        calls.push(id);
        return ["untar-control-s2", "kord-breach-s1"].includes(id) ? { cycle: { cycleId: id } } : null;
      },
    },
    "@/lib/seasonal/ui": { cumulativeLevelBands: () => [] },
    "@/lib/tarkov-api": { PLAYER_LEVELS_V2026_07_22: [] },
    "@/lib/player-id": { parsePlayerId: () => 42 },
    "@/types/seasonal": { gameModeFromAppRoute: () => "seasonal" },
    "@/lib/progression-db": { readSeasonalOverview: async () => null },
    "@/lib/regular-profile-overview": { regularProfileOverview: () => null },
  };
  const compiled = { exports: {} };
  new Function("require", "module", "exports", outputText)(
    name => bindings[name] ?? require(name), compiled, compiled.exports,
  );
  for (const [query, expected] of [
    [{}, "untar-control-s2"], [{ cycle: "" }, "untar-control-s2"],
    [{ cycle: "kord-breach-s1" }, "kord-breach-s1"],
  ]) {
    const element = await compiled.exports.default({ params: Promise.resolve({ segments: ["pvp-season", "42"] }), searchParams: Promise.resolve(query) });
    assert.equal(element.props.children.props.cycleId, expected);
    assert.equal(element.props.fallback.props.seasonalCycle, expected);
    assert.equal(calls.at(-1), expected);
  }
  assert.equal(calls.length, 3);
});
