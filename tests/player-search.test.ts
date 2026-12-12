/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- Node's direct TypeScript runner requires explicit .ts imports.
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { groupPlayerSearchResults, selectPlayerSearchProfile } from "../lib/player-search.ts";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const directory = mkdtempSync(join(tmpdir(), "tarkov-player-search-"));
process.env.SQLITE_PATH = join(directory, "players.db");
process.env.PROGRESSION_SQLITE_PATH = join(directory, "progression.db");
// The route records a request event on every branch. Point the analytics store
// at the temp directory so it does not reach for the container's /data path.
process.env.ADMIN_ANALYTICS_SQLITE_PATH = join(directory, "admin-analytics.db");
process.env.OBSERVABILITY_SAMPLE_RATE = "0";

const { GET } = await import("../app/api/player/search/route.ts");
const { NextRequest } = await import("next/server");

function search(name, ip) {
  const params = new URLSearchParams({ name, mode: "regular" });
  return GET(new NextRequest(`http://local/api/player/search?${params}`, {
    headers: { "x-real-ip": ip },
  }));
}

test("multi-mode search groups one AID and ranks exact matches before prefixes", () => {
  const results = groupPlayerSearchResults([
    { aid: 8, name: "AlphaTwo", mode: "regular", cycleId: "persistent" },
    { aid: 7, name: "Alpha", mode: "pve", cycleId: "persistent" },
    { aid: 7, name: "AlphaArena", mode: "arena", cycleId: "persistent" },
    { aid: 7, name: "Alpha", mode: "seasonal", cycleId: "current" },
  ], "alpha", 12);
  assert.equal(results.length, 2);
  assert.equal(results[0].aid, 7);
  assert.equal(results[0].name, "Alpha");
  assert.deepEqual(results[0].profiles.map((profile) => profile.mode), [
    "pve", "seasonal", "arena",
  ]);
  assert.equal(results[1].aid, 8);
});

test("whole-row profile selection prefers the newest profile even under a different nickname", () => {
  const profiles = [
    { mode: "regular", cycleId: "persistent", name: "Other", updatedAt: 500 },
    { mode: "pve", cycleId: "persistent", name: "Nick", updatedAt: 100 },
    { mode: "arena", cycleId: "persistent", name: "Nick", updatedAt: 300 },
  ] as const;

  assert.equal(
    selectPlayerSearchProfile(profiles, "nick")?.mode,
    "regular",
  );
  assert.equal(
    selectPlayerSearchProfile(profiles.slice(1), "nick")?.mode,
    "arena",
  );
  assert.equal(
    selectPlayerSearchProfile(profiles, "missing")?.mode,
    "regular",
  );
  assert.equal(
    selectPlayerSearchProfile([
      { mode: "regular", cycleId: "persistent", name: "Same", updatedAt: null },
      { mode: "pve", cycleId: "persistent", name: "Same", updatedAt: null },
    ], "same")?.mode,
    "regular",
  );
});

test("search API reads all four indexes and rejects incomplete searches", async () => {
  const [route, db, seasonal, component] = await Promise.all([
    readFile("app/api/player/search/route.ts", "utf8"),
    readFile("lib/db.ts", "utf8"),
    readFile("lib/seasonal/search-index.ts", "utf8"),
    readFile("components/SearchBar.tsx", "utf8"),
  ]);
  assert.match(route, /SEARCH_MODES = \["regular", "pve", "arena", "seasonal"\]/);
  assert.match(route, /Promise\.allSettled/);
  assert.match(route, /available\.length === 0/);
  assert.match(route, /groupPlayerSearchResults/);
  assert.match(db, /arena_player_index/);
  assert.match(seasonal, /seasonal_player_index_meta/);
  assert.match(component, /\["all", \.\.\.GAME_MODES\]/);
  assert.match(component, /\{profiles\.map/);
  assert.match(component, /profileHref\(aid, selectedProfile\)/);
  assert.match(component, /search-unit__result-hitarea/);
  assert.match(component, /aria-label=\{t\("search\.openProfile"/);
  assert.match(component, /aria-current=\{isSelected \? "page"/);
  assert.match(component, /onClick=\{\(\) => openProfile\(player\.aid, profile\)\}/);
  assert.match(component, /search-unit__result-hitarea[\s\S]*search-unit__result-name/);
  assert.doesNotMatch(component, /role="link"/);
});

test("every player search response is no-store, so a shared cache cannot replay a 429 or 503", async (context) => {
  // The index tables exist but carry no `synced_at`, so the store reports
  // itself unavailable and the route takes its 503 branch.
  const unavailable = await search("Alpha", "198.51.100.11");
  assert.equal(unavailable.status, 503);
  assert.deepEqual(await unavailable.json(), { error: "Player nickname index is not ready" });
  assert.equal(unavailable.headers.get("cache-control"), "no-store");

  const invalid = await search("not a nickname", "198.51.100.12");
  assert.equal(invalid.status, 400);
  assert.equal(invalid.headers.get("cache-control"), "no-store");

  // Mark the regular index synced so the success path is reachable too.
  const db = new DatabaseSync(process.env.SQLITE_PATH);
  db.exec("INSERT INTO player_index (aid, nickname, nickname_lower, synced_at) VALUES (7, 'Alpha', 'alpha', 1)");
  db.exec("INSERT INTO player_index_meta (key, value) VALUES ('synced_at', '1')");
  db.close();

  const found = await search("Alpha", "198.51.100.13");
  assert.equal(found.status, 200);
  assert.equal(found.headers.get("cache-control"), "no-store");
  assert.deepEqual(
    (await found.json()).map((player) => ({ aid: player.aid, name: player.name })),
    [{ aid: 7, name: "Alpha" }],
  );

  // The search bucket allows 120 requests a minute, so the 121st is the
  // rate-limited one. It used to ship the empty limiter header bag, leaving a
  // shared cache free to store and replay that 429 for every other visitor.
  context.mock.method(Date, "now", () => 1_800_000_000_000);
  let rateLimited = null;
  for (let attempt = 0; attempt <= 120; attempt += 1) {
    const response = await search("invalid nickname", "198.51.100.14");
    assert.equal(response.status, attempt < 120 ? 400 : 429);
    if (response.status === 429) rateLimited = response;
  }
  assert.ok(rateLimited, "the 121st request from one IP must be rate limited");
  assert.deepEqual(await rateLimited.json(), { error: "Rate limit exceeded" });
  assert.equal(rateLimited.headers.get("cache-control"), "no-store");

  // The limiter has nothing left to merge, so the directive stays single-sourced.
  const route = await readFile("app/api/player/search/route.ts", "utf8");
  assert.match(route, /const noStore = \{ \.\.\.headers, "Cache-Control": "no-store" \}/);
  assert.equal((route.match(/"Cache-Control"/g) ?? []).length, 1);
  assert.doesNotMatch(route, /\{ status: \d+, headers \}/);
  assert.doesNotMatch(route, /NextResponse\.json\(results, \{ headers \}\)/);
});

test("saved nickname results hide on blur and reopen before recent history", async () => {
  const [component, styles] = await Promise.all([
    readFile("components/SearchBar.tsx", "utf8"),
    readFile("app/globals.css", "utf8"),
  ]);

  assert.match(component, /const \[resultsOpen, setResultsOpen\] = useState\(false\)/);
  assert.match(component, /setResults\(found\);\s*setResultsOpen\(false\);\s*setRecentOpen\(false\);/);
  assert.match(component, /const found = \(await response\.json\(\)\)[\s\S]*searchRequestRef\.current !== controller/);
  assert.match(component, /pendingResultsOpenRef\.current = !searchDismissedRef\.current/);
  assert.match(component, /requestAnimationFrame\([\s\S]*setResultsOpen\(true\)/);
  assert.match(component, /cancelAnimationFrame/);
  assert.match(component, /if \(results\.length > 0 && searchedNickname === query\.trim\(\)\) \{[\s\S]*setRecentOpen\(false\);[\s\S]*setResultsOpen\(true\);/);
  assert.match(component, /setResultsOpen\(false\);\s*setRecentOpen\(true\);/);
  assert.match(component, /const showResults = resultsOpen && results\.length > 0 && searchedNickname === query\.trim\(\)/);
  assert.match(component, /\{results\.length > 0 && \(\s*<div[\s\S]*className="search-unit__results"/);
  assert.match(component, /className="search-unit__results"[\s\S]*data-open=\{showResults\}[\s\S]*aria-hidden=\{!showResults\}[\s\S]*inert=\{!showResults\}/);
  // `aria-controls` points at this element while results are shown, so it has to
  // carry the popup role the input advertises with `aria-haspopup="dialog"`.
  assert.match(component, /id=\{resultListId\}[\s\S]*inert=\{!showResults\}[\s\S]*role="dialog"\s*\n\s*aria-label=\{t\("search\.resultsHeading"\)\}/);
  assert.match(component, /if \(!loading && !recentOpen && !modeMenuOpen && !resultsOpen && !pendingResultsOpenRef\.current\) return/);
  assert.match(component, /searchFormRef\.current\?\.contains\(target\) \|\| resultsRef\.current\?\.contains\(target\)/);
  assert.match(component, /function closeOnFocusOut\(event: FocusEvent\) \{\s*if \(!isSearchTarget\(event\.relatedTarget\)\) closePanels\(\);/);
  assert.match(component, /document\.addEventListener\("focusout", closeOnFocusOut, true\)/);
  assert.match(component, /window\.addEventListener\("blur", closePanels\)/);
  assert.match(component, /ref=\{searchFormRef\} className="search-unit__form"/);
  assert.match(component, /ref=\{resultsRef\}[\s\S]*className="search-unit__results"/);
  assert.doesNotMatch(component, /searchUnitRef/);
  assert.match(component, /suppressNextInputPanelRef/);
  assert.match(component, /const suppressPointerInputPanelRef = useRef\(false\)/);
  assert.match(component, /onPointerDown=\{handleInputPointerDown\}/);
  assert.match(component, /onPointerUp=\{handleInputPointerUp\}/);
  assert.match(component, /onPointerCancel=\{handleInputPointerCancel\}/);
  assert.match(component, /onClick=\{handleInputClick\}/);
  assert.match(component, /if \(suppressPointerInputPanelRef\.current\) return/);
  assert.match(component, /closeSearchPanels\(\);\s*inputRef\.current\?\.focus\(\)/);
  assert.match(component, /id=\{resultListId\}[\s\S]*event\.key !== "Escape"[\s\S]*closePanelsAndFocusInput\(\)/);
  assert.match(styles, /\.search-unit__results\s*\{[\s\S]*grid-template-rows: 0fr[\s\S]*opacity: 0[\s\S]*transform: translateY\(-8px\)[\s\S]*opacity 180ms ease-in/);
  assert.match(styles, /\.search-unit__results\[data-open="true"\][\s\S]*grid-template-rows: 1fr[\s\S]*opacity: 1[\s\S]*transform: translateY\(0\)[\s\S]*opacity 240ms ease-out/);
  assert.match(styles, /@media \(prefers-reduced-motion: reduce\)[\s\S]*\.search-unit__results[\s\S]*transition-duration: \.01ms/);
});

test("search and recent profile lists stay bounded without truncating rows", async () => {
  const [component, styles] = await Promise.all([
    readFile("components/SearchBar.tsx", "utf8"),
    readFile("app/globals.css", "utf8"),
  ]);

  assert.match(component, /className="search-unit__recent-list space-y-1"[\s\S]*recentMatches\.map/);
  assert.match(component, /className="search-unit__results-list space-y-1"[\s\S]*results\.map/);
  assert.match(styles, /\.search-unit__recent-list\s*\{[\s\S]*max-height: min\(256px, 50svh\)[\s\S]*overflow-y: auto[\s\S]*overscroll-behavior: contain/);
  assert.match(styles, /\.search-unit__results-list\s*\{[\s\S]*max-height: min\(276px, 50svh\)[\s\S]*overflow-y: auto[\s\S]*overscroll-behavior: contain/);
});

test("fixed search mode scopes numeric, nickname, and recent selections without changing defaults", async () => {
  const source = await readFile("components/SearchBar.tsx", "utf8");

  assert.match(source, /onSelect\?: \(aid: number, profile: PlayerSearchProfileResult\) => void/);
  assert.match(source, /fixedMode\?: GameMode/);
  assert.match(source, /cycleId\?: string/);
  assert.match(source, /const effectiveSearchMode: SearchMode = fixedMode \?\? searchMode/);
  assert.match(source, /const selectedMode = fixedMode \?\? \(/);
  assert.match(source, /const selectedCycleId = selectedMode === "seasonal" && fixedMode[\s\S]*cycleId\?\.trim\(\)/);
  assert.match(source, /onSelect\(player\.aid, \{[\s\S]*mode: selectedMode,[\s\S]*cycleId: selectedCycleId/);
  assert.match(source, /onSelect\(Number\(entry\.aid\), \{[\s\S]*mode,[\s\S]*cycleId:/);
  assert.match(source, /searchNickname\(clean, effectiveSearchMode\)/);
  assert.match(source, /router\.push\(profileHref\(aid, selectedProfile\)\)/);
  assert.match(source, /router\.push\(getRecentPlayerHref\(entry\)\)/);
  assert.match(source, /!fixedMode && \(/);
});

test("fixed search filters recent and nickname profiles by the selected mode and cycle", async () => {
  const source = await readFile("components/SearchBar.tsx", "utf8");

  assert.match(source, /filterRecentPlayers\(recentPlayers, query\)\.filter\(\(entry\) => \{[\s\S]*const mode = fixedMode \?\? effectiveSearchMode[\s\S]*recentEntryMode\(entry\) !== mode[\s\S]*entry\.cycle === cycleId/);
  assert.match(source, /player\.profiles\.filter\(\(profile\) => profile\.mode === fixedMode/);
  assert.match(source, /profile\.cycleId === cycleId/);
  assert.match(source, /function scopedProfile\([\s\S]*if \(!fixedMode\) return profile[\s\S]*mode: fixedMode[\s\S]*cycleId: fixedMode === "seasonal"/);
});

test("search selection action is localized separately from profile navigation", async () => {
  const [component, dictionary] = await Promise.all([
    readFile("components/SearchBar.tsx", "utf8"),
    readFile("lib/i18n/messages.json", "utf8"),
  ]);

  assert.match(component, /loading \? t\("common\.loading"\) : t\(onSelect \? "search\.select" : landing \? "home\.search" : "search\.view"\)/);
  assert.match(dictionary, /"search\.select": "Select"/);
  assert.match(dictionary, /"search\.select": "Выбрать"/);
});

test("saving profiles makes every persistent mode searchable without a completed index sync", async () => {
  const { getStore, getPlayerIndexStore } = await import("../lib/db.ts");
  const { parseProfileStats } = await import("../lib/tarkov-api.ts");
  for (const [index, mode] of ["regular", "pve", "arena"].entries()) {
    const aid = 500 + index;
    const makeStats = (nickname, updated) => parseProfileStats({
      aid, updated, info: { nickname, side: "Usec", experience: 0 },
      pmcStats: { eft: { totalInGameTime: 3600, overAllCounters: { Items: [] } } },
    });
    const store = await getStore(mode);
    await store.upsert(aid, makeStats(`Saved_${mode}`, 1_800_000_000_000), []);
    // An older response must not roll the nickname back in either table.
    await store.upsert(aid, makeStats(`Old_${mode}`, 1_700_000_000_000), []);
    const playerIndex = await getPlayerIndexStore(mode);
    assert.equal(await playerIndex.isReady(), true);
    assert.deepEqual((await playerIndex.search(`Saved_${mode}`, 12)).map((row) => row.aid), [aid]);
    assert.deepEqual(await playerIndex.search(`Old_${mode}`, 12), []);
  }
});

test("all-mode search includes a newer profile whose nickname differs from the query", async () => {
  const { getStore } = await import("../lib/db.ts");
  const { parseProfileStats } = await import("../lib/tarkov-api.ts");
  const aid = 600;
  for (const [mode, nickname, updated] of [
    ["regular", "Original", 1_700_000_000_000],
    ["pve", "Changed", 1_800_000_000_000],
  ]) {
    await (await getStore(mode)).upsert(aid, parseProfileStats({
      aid, updated, info: { nickname, side: "Usec", experience: 0 },
      pmcStats: { eft: { totalInGameTime: 3600, overAllCounters: { Items: [] } } },
    }), []);
  }
  const response = await GET(new NextRequest("http://local/api/player/search?name=Original&mode=all", {
    headers: { "x-real-ip": "198.51.100.30" },
  }));
  assert.equal(response.status, 200);
  const [player] = await response.json();
  assert.equal(player.aid, aid);
  assert.deepEqual(player.profiles.map((profile) => profile.mode), ["regular", "pve"]);
  assert.equal(selectPlayerSearchProfile(player.profiles, "Original").mode, "pve");
});

test("persistent searches fall back to the previous directory without reviving excluded players", async () => {
  const { getPlayerIndexStore } = await import("../lib/db.ts");
  const db = new DatabaseSync(process.env.SQLITE_PATH);
  try {
    for (const [index, mode] of ["regular", "pve", "arena"].entries()) {
      const table = mode === "regular" ? "player_index" : `${mode}_player_index`;
      const playerIndex = await getPlayerIndexStore(mode);
      db.exec(`ALTER TABLE ${table} RENAME TO ${table}_audit_original`);
      try {
        db.exec(`CREATE TABLE ${table}_previous AS SELECT * FROM ${table}_audit_original`);
        db.exec(`CREATE TABLE ${table} AS SELECT * FROM ${table}_audit_original`);
        db.exec(`ALTER TABLE ${table} RENAME COLUMN nickname_lower TO broken_column`);
        db.prepare(`DELETE FROM ${table} WHERE aid = ?`).run(500 + index);
        assert.equal(await playerIndex.isReady(), true);
        assert.deepEqual((await playerIndex.search(`Saved_${mode}`, 12)).map((row) => row.aid), [500 + index]);
        assert.deepEqual((await playerIndex.byIds([500 + index])).map((row) => row.aid), [500 + index]);
        db.prepare("INSERT INTO excluded_players (aid, reason, created_at) VALUES (?, 'test', 1)").run(500 + index);
        assert.deepEqual(await playerIndex.search(`Saved_${mode}`, 12), []);
        // A missing primary table also uses the persisted fallback.
        db.exec(`DROP TABLE ${table}`);
        assert.equal(await playerIndex.isReady(), true);
        assert.deepEqual(await playerIndex.byIds([500 + index]), []);
      } finally {
        db.exec(`DROP TABLE IF EXISTS ${table}; DROP TABLE IF EXISTS ${table}_previous;
          ALTER TABLE ${table}_audit_original RENAME TO ${table}`);
        db.prepare("DELETE FROM excluded_players WHERE aid = ?").run(500 + index);
      }
    }
    db.exec("ALTER TABLE arena_player_index RENAME TO arena_player_index_audit_original");
    try {
      const incomplete = await GET(new NextRequest("http://local/api/player/search?name=Missing&mode=all", {
        headers: { "x-real-ip": "198.51.100.31" },
      }));
      assert.equal(incomplete.status, 503, "without any snapshot we must not claim a complete negative result");
    } finally { db.exec("ALTER TABLE arena_player_index_audit_original RENAME TO arena_player_index"); }
  } finally { db.close(); }
});

test("Seasonal profiles enter the directory and fallback stays within the requested cycle", async () => {
  const { createSqliteSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const { getSeasonalPlayerIndexStore } = await import("../lib/seasonal/search-index.ts");
  const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  try {
    const store = createSqliteSeasonalStore(db);
    const profile = {
      mode: "seasonal", cycleId: "search-test", aid: 700, nickname: "SeasonNick",
      profileUpdatedAt: 1_800_000_000_000, lastAccessAt: 1_800_000_000_000,
      lifetimePvpHours: null,
      counters: { experience: 0, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 },
    };
    await store.upsertProfile(profile);
    await store.upsertProfile({ ...profile, nickname: "OldSeasonNick", profileUpdatedAt: 1_700_000_000_000 });
    const index = await getSeasonalPlayerIndexStore(profile.cycleId);
    assert.equal(await index.isReady(), true);
    assert.deepEqual((await index.search("SeasonNick", 12)).map((row) => row.aid), [700]);
    assert.deepEqual(await index.search("OldSeasonNick", 12), []);
    db.exec("ALTER TABLE seasonal_player_index RENAME TO seasonal_player_index_audit_original");
    try {
      db.exec("CREATE TABLE seasonal_player_index_previous AS SELECT * FROM seasonal_player_index_audit_original");
      db.exec("CREATE TABLE seasonal_player_index AS SELECT * FROM seasonal_player_index_audit_original");
      db.exec("ALTER TABLE seasonal_player_index RENAME COLUMN nickname_lower TO broken_column");
      db.exec("DELETE FROM seasonal_player_index WHERE aid = 700");
      db.exec("INSERT INTO seasonal_player_index (cycle_id, aid, nickname, broken_column, synced_at) VALUES ('search-test', 701, 'Other', 'other', 1)");
      assert.deepEqual((await index.search("SeasonNick", 12)).map((row) => row.aid), [700]);
      assert.deepEqual((await index.byIds([700])).map((row) => row.aid), [700]);
      const otherCycle = await getSeasonalPlayerIndexStore("other-cycle");
      assert.equal(await otherCycle.isReady(), false);
      db.prepare("INSERT INTO excluded_players (aid, reason, created_at) VALUES (?, 'test', 1)").run(700);
      assert.deepEqual(await index.search("SeasonNick", 12), []);
    } finally {
      db.exec(`DROP TABLE seasonal_player_index; DROP TABLE seasonal_player_index_previous;
        ALTER TABLE seasonal_player_index_audit_original RENAME TO seasonal_player_index`);
      db.prepare("DELETE FROM excluded_players WHERE aid = ?").run(700);
    }
  } finally { db.close(); }
});

test("saving a direct-link profile restores the empty persistent directory before adding or renaming accounts", async () => {
  const { getStore, getPlayerIndexStore } = await import("../lib/db.ts");
  const { parseProfileStats } = await import("../lib/tarkov-api.ts");
  const db = new DatabaseSync(process.env.SQLITE_PATH);
  try {
    for (const [index, mode] of ["regular", "pve", "arena"].entries()) {
      const table = mode === "regular" ? "player_index" : `${mode}_player_index`;
      const store = await getStore(mode);
      const playerIndex = await getPlayerIndexStore(mode);
      db.exec(`CREATE TABLE ${table}_previous AS SELECT * FROM ${table}`);
      try {
        db.exec(`DELETE FROM ${table}`);
        assert.deepEqual((await playerIndex.search(`Saved_${mode}`, 12)).map((row) => row.aid), [500 + index]);
        const stats = (aid, nickname) => parseProfileStats({
          aid, updated: 1_900_000_000_000, info: { nickname, side: "Usec", experience: 0 },
          pmcStats: { eft: { totalInGameTime: 3600, overAllCounters: { Items: [] } } },
        });
        await store.upsert(800 + index, stats(800 + index, `New_${mode}`), []);
        assert.deepEqual((await playerIndex.search(`Saved_${mode}`, 12)).map((row) => row.aid), [500 + index]);
        assert.deepEqual((await playerIndex.byIds([500 + index, 800 + index])).map((row) => row.aid).sort((a, b) => a - b), [500 + index, 800 + index]);
        await store.upsert(500 + index, stats(500 + index, `Renamed_${mode}`), []);
        assert.deepEqual(await playerIndex.search(`Saved_${mode}`, 12), [], "the reserve must not resurrect an old nickname");
        assert.deepEqual((await playerIndex.search(`Renamed_${mode}`, 12)).map((row) => row.aid), [500 + index]);
        db.prepare("INSERT INTO excluded_players (aid, reason, created_at) VALUES (?, 'test', 1)").run(500 + index);
        assert.deepEqual(await playerIndex.byIds([500 + index]), []);
      } finally {
        db.exec(`DELETE FROM ${table}; INSERT INTO ${table} SELECT * FROM ${table}_previous; DROP TABLE ${table}_previous`);
        db.prepare("DELETE FROM excluded_players WHERE aid = ?").run(500 + index);
      }
    }
  } finally { db.close(); }
});

test("saving a Seasonal profile restores only its cycle from the reserve", async () => {
  const { createSqliteSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const { getSeasonalPlayerIndexStore } = await import("../lib/seasonal/search-index.ts");
  const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  try {
    const store = createSqliteSeasonalStore(db);
    const profile = {
      mode: "seasonal", cycleId: "recovery-test", aid: 900, nickname: "ReserveNick",
      profileUpdatedAt: 1_800_000_000_000, lastAccessAt: 1_800_000_000_000,
      lifetimePvpHours: null,
      counters: { experience: 0, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 },
    };
    await store.upsertProfile(profile);
    await store.upsertProfile({ ...profile, cycleId: "another-cycle", aid: 902, nickname: "AnotherNick" });
    db.exec("CREATE TABLE seasonal_player_index_previous AS SELECT * FROM seasonal_player_index");
    try {
      db.exec("DELETE FROM seasonal_player_index");
      const index = await getSeasonalPlayerIndexStore(profile.cycleId);
      assert.deepEqual((await index.search("ReserveNick", 12)).map((row) => row.aid), [900]);
      await store.upsertProfile({ ...profile, aid: 901, nickname: "NewNick" });
      assert.deepEqual((await index.search("ReserveNick", 12)).map((row) => row.aid), [900]);
      assert.deepEqual((await index.byIds([900, 901])).map((row) => row.aid).sort((a, b) => a - b), [900, 901]);
      assert.equal(db.prepare("SELECT 1 FROM seasonal_player_index WHERE cycle_id = 'another-cycle'").get(), undefined);
      await store.upsertProfile({ ...profile, nickname: "RenamedNick", profileUpdatedAt: 1_900_000_000_000 });
      assert.deepEqual(await index.search("ReserveNick", 12), []);
      assert.deepEqual((await index.search("RenamedNick", 12)).map((row) => row.aid), [900]);
      db.exec("INSERT INTO excluded_players (aid, reason, created_at) VALUES (900, 'test', 1)");
      assert.deepEqual(await index.byIds([900]), []);
    } finally {
      db.exec("DELETE FROM seasonal_player_index; INSERT INTO seasonal_player_index SELECT * FROM seasonal_player_index_previous; DROP TABLE seasonal_player_index_previous; DELETE FROM excluded_players WHERE aid = 900");
    }
  } finally { db.close(); }
});

test("native nickname reads preserve the real GET, mode hydration and legacy fallback", async t => {
  const prior = { ...process.env };
  const { ComputeWorker } = await import("../lib/compute-worker.ts");
  const calls = t.mock.method(ComputeWorker.prototype, "computeObserved");
  const db = new DatabaseSync(process.env.SQLITE_PATH);
  t.after(() => {
    db.close();
    for (const instance of new Set(calls.mock.calls.map(call => call.this))) instance.stop();
    for (const key of Object.keys(process.env)) if (!(key in prior)) delete process.env[key];
    Object.assign(process.env, prior);
  });
  process.env.SEASONAL_ENABLED = "false";
  for (const [mode, table] of [["regular", "player_index"], ["pve", "pve_player_index"], ["arena", "arena_player_index"]]) {
    const suffix = mode === "regular" ? "" : "mode, ";
    const prefix = mode === "regular" ? "" : `'${mode}', `;
    const insert = db.prepare(`INSERT INTO ${table} (${suffix} aid,nickname,nickname_lower,synced_at) VALUES (${prefix} ?,?,?,1)`);
    for (let aid = 100; aid < 124; aid++) {
      const name = aid === 100 ? (mode === "regular" ? "Raven" : "ChangedName") : "Raven_" + aid;
      insert.run(aid, name, name.toLowerCase());
    }
  }
  db.exec("INSERT INTO excluded_players (aid,reason,created_at) VALUES (101,'fixture',1)");
  const query = async (mode, name, backend) => {
    process.env.PLAYER_INDEX_BACKEND = backend;
    const params = new URLSearchParams({ mode, name });
    const result = await GET(new NextRequest(`http://local/api/player/search?${params}`, { headers: { "x-real-ip": "198.51.100.26" } }));
    return [result.status, result.headers.get("cache-control"), await result.json()];
  };
  for (const mode of ["all", "regular", "pve", "arena"]) for (const name of [" RaVeN ", "raven_", "unmatched"]) {
    const expected = await query(mode, name, "typescript");
    const count = calls.mock.callCount();
    assert.deepEqual(await query(mode, name, "rust"), expected);
    assert.ok(calls.mock.callCount() > count);
    for (const call of calls.mock.calls.slice(count)) assert.ok(call.this.nativeChildren.has(call.this.child));
    if (mode === "all" && name === " RaVeN ") {
      assert.equal(expected[2].length, 12);
      assert.equal(expected[2][0].aid, 100);
      assert.ok(expected[2][0].profiles.some(profile => profile.name === "ChangedName"));
      assert.ok(!expected[2].some(player => player.aid === 101));
    }
  }
  // With the current index empty, the real previous index must remain visible.
  db.exec("CREATE TABLE arena_player_index_previous AS SELECT * FROM arena_player_index");
  db.exec("DELETE FROM arena_player_index");
  const previous = await query("arena", "Raven", "typescript");
  assert.ok(previous[2].length);
  const start = calls.mock.callCount();
  assert.deepEqual(await query("arena", "Raven", "rust"), previous);
  const reserve = calls.mock.calls.slice(start);
  assert.equal(reserve.length, 2);
  for (const call of reserve) {
    const rows = await call.result;
    assert.ok(Array.isArray(rows) && rows.length === 12, "Rust, not a TS retry, returned the reserve");
    assert.ok(!rows.some(row => row.aid === 101));
  }
});

test("native Seasonal nickname lookup isolates cycles and falls back to the current cycle reserve", async t => {
  const { createSqliteSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const { ComputeWorker } = await import("../lib/compute-worker.ts");
  const calls = t.mock.method(ComputeWorker.prototype, "computeObserved");
  const prior = { ...process.env };
  const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  t.after(() => {
    db.close();
    for (const instance of new Set(calls.mock.calls.map(call => call.this))) instance.stop();
    for (const key of Object.keys(process.env)) if (!(key in prior)) delete process.env[key];
    Object.assign(process.env, prior);
  });
  const store = createSqliteSeasonalStore(db);
  const current = "index-native-current";
  const previous = "index-native-previous";
  const updated = Date.now();
  const profile = { mode: "seasonal", profileUpdatedAt: updated, lastAccessAt: updated,
    lifetimePvpHours: 50, counters: { experience: 1000, pmcRaids: 4, scavRaids: 0,
      pmcSurvived: 1, pmcDeaths: 1, pmcKills: 1, killedPmc: 0 } };
  for (const [aid, cycleId, nickname] of [[900, current, "CycleNick"], [901, current, "CycleNick2"],
    [901, previous, "CycleNick"], [902, previous, "CycleNick"]]) {
    await store.upsertProfile({ ...profile, aid, cycleId, nickname });
  }
  db.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(901,'synthetic',1)");
  Object.assign(process.env, { SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: current,
    SEASONAL_STARTS_AT: "2020-01-01", SEASONAL_ENDS_AT: "", SEASONAL_COLLECTION_SOURCE: "operator",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json" });
  async function read(backend) {
    process.env.SEASONAL_PLAYER_INDEX_BACKEND = backend;
    const result = await GET(new NextRequest("http://local/api/player/search?mode=seasonal&name=cyCLeNiCK",
      { headers: { "x-real-ip": "198.51.100.28" } }));
    return [result.status, await result.json()];
  }
  const expected = await read("typescript");
  assert.equal(expected[0], 200);
  assert.deepEqual(expected[1].map(row => row.aid), [900]);
  assert.equal(expected[1][0].profiles[0].cycleId, current);
  assert.deepEqual(await read("rust"), expected);
  const native = calls.mock.calls.filter(call => call.arguments[0][0].mode === "seasonal");
  assert.equal(native.length, 2);
  for (const call of native) assert.deepEqual((await call.result).map(row => row.aid), [900]);

  const players = new DatabaseSync(process.env.SQLITE_PATH);
  try {
    players.prepare("INSERT INTO player_index(aid,nickname,nickname_lower,synced_at) VALUES(900,'PersistentAlias','persistentalias',1)").run();
  } finally { players.close(); }
  const all = async (backend, name) => {
    process.env.SEASONAL_PLAYER_INDEX_BACKEND = process.env.PLAYER_INDEX_BACKEND = backend;
    const response = await GET(new NextRequest("http://local/api/player/search?mode=all&name=" + name,
      { headers: { "x-real-ip": "198.51.100.29" } }));
    assert.equal(response.status, 200);
    return response.json();
  };
  const expectedAll = await all("typescript", "CycleNick");
  const start = calls.mock.callCount();
  assert.deepEqual(await all("rust", "CycleNick"), expectedAll);
  assert.ok(expectedAll[0].profiles.some(row => row.name === "PersistentAlias"));
  assert.deepEqual(calls.mock.calls.slice(start).map(call => call.arguments[0][0].kind),
    ["nickname_index_batch", "nickname_index_batch"], "one query and one hydration frame cover all four modes");
  db.exec("CREATE TABLE seasonal_player_index_previous AS SELECT * FROM seasonal_player_index");
  db.prepare("DELETE FROM seasonal_player_index WHERE cycle_id=?").run(current);
  const reserveStart = calls.mock.callCount();
  assert.deepEqual(await read("rust"), expected);
  const reserve = calls.mock.calls.slice(reserveStart);
  assert.equal(reserve.length, 2);
  for (const call of reserve) assert.deepEqual((await call.result).map(row => row.aid), [900]);
  // The TS store can still answer. An unavailable native read must not retry
  // there or silently return a partial result after a successful first phase.
  calls.mock.mockImplementationOnce(async () => null);
  assert.deepEqual(await read("rust"), [503, { error: "Player nickname index is not ready" }]);
  calls.mock.mockImplementationOnce(async () => [{ aid: 900, name: "CycleNick", updatedAt: updated }]);
  calls.mock.mockImplementationOnce(async () => null, calls.mock.callCount() + 1);
  assert.deepEqual(await read("rust"), [503, { error: "Player nickname index is not ready" }]);
  assert.deepEqual(await read("typescript"), expected);
  process.env.SEASONAL_ENABLED = "false";
  assert.deepEqual(await read("rust"), [503, { error: "Player nickname index is not ready" }]);
});

test("Axum search matches the real GET without Node workers or partial all-mode lists", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { getPlayerIndexStore } = await import("../lib/db.ts");
  const { createSqliteSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const prior = { ...process.env };
  await getPlayerIndexStore("regular");
  const db = new DatabaseSync(process.env.SQLITE_PATH);
  const progression = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  t.after(() => {
    db.close(); progression.close();
    for (const key of Object.keys(process.env)) if (!(key in prior)) delete process.env[key];
    Object.assign(process.env, prior);
  });
  const cycleId = "search-http";
  Object.assign(process.env, { SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycleId,
    SEASONAL_STARTS_AT: "2020-01-01", SEASONAL_ENDS_AT: "", SEASONAL_COLLECTION_SOURCE: "operator",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
    PLAYER_INDEX_BACKEND: "typescript", SEASONAL_PLAYER_INDEX_BACKEND: "typescript" });
  const store = createSqliteSeasonalStore(progression);
  const profile = { mode: "seasonal", cycleId, aid: 8001, nickname: "AxAlias",
    profileUpdatedAt: 1800000000000, lastAccessAt: 1800000000000, lifetimePvpHours: null,
    counters: { experience: 0, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 } };
  await store.upsertProfile(profile);
  await store.upsertProfile({ ...profile, cycleId: "another-http-cycle", aid: 8019, nickname: "Ax" });
  for (const [mode, table] of [["regular", "player_index"], ["pve", "pve_player_index"], ["arena", "arena_player_index"]]) {
    const suffix = mode === "regular" ? "" : "mode, ";
    const prefix = mode === "regular" ? "" : `'${mode}', `;
    const insert = db.prepare(`INSERT INTO ${table} (${suffix} aid,nickname,nickname_lower,synced_at) VALUES (${prefix} ?,?,?,1)`);
    const names = [mode === "regular" ? "AX" : "Changed", "Ax_1", "ax-1", "AX9", "axBan", "AX", "AxA", "Axb"];
    for (const [i, name] of names.entries()) insert.run(8001 + i, name, name.toLowerCase());
  }
  db.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(8005,'fixture',1)");
  const server = await startRustBackend({ PLAYER_SEARCH_API_UPSTREAM: "web:3001",
    RUST_COHORT_BIN: join(directory, "no-worker"), ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "axum-analytics.db"),
    AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "axum-average.db") });
  t.after(() => server.stop());
  const request = async (q, ip = "198.51.100.40") =>
    fetch(server.base + "/api/player/search?" + q, { headers: { "x-real-ip": ip } });
  async function compare(q) {
    const reference = await GET(new NextRequest("http://local/api/player/search?" + q,
      { headers: { "x-real-ip": "198.51.100.40" } }));
    const response = await request(q);
    assert.equal(response.status, reference.status, q);
    assert.equal(response.headers.get("cache-control"), "no-store");
    const result = await response.json();
    assert.deepEqual(result, await reference.json(), q);
    return result;
  }
  const exact = await compare("name=%20aX%20");
  assert.deepEqual(exact.map(row => row.aid), [8001, 8006, 8002, 8003, 8004, 8007, 8008]);
  assert.equal(exact[0].profiles.length, 4);
  assert.equal(selectPlayerSearchProfile(exact[0].profiles, "ax").name, "AxAlias");
  for (const mode of ["regular", "pve", "arena", "seasonal", "all"]) {
    for (const name of ["ax", "ax_", "AX-1", "AxAlias", "absent"]) await compare("mode=" + mode + "&name=" + name);
  }
  for (const q of ["", "name=ax&%6eame=ax", "name=ax&mode=pve&mode=arena", "name=ax&mode=", "name=%21", "name=1234567890123456"]) {
    await compare(q);
  }
  db.exec("ALTER TABLE pve_player_index RENAME TO pve_player_index_previous");
  assert.deepEqual(await compare("name=ax"), exact);
  db.exec("DROP TABLE pve_player_index_previous");
  assert.deepEqual(await compare("name=ax"), { error: "Player nickname index is not ready" });
  assert.equal((await compare("mode=seasonal&name=ax")).length, 1);
  for (let i = 0; i <= 120; i++) {
    const response = await request("name=!", "198.51.100.41");
    assert.equal(response.status, i === 120 ? 429 : 400);
    assert.equal(response.headers.get("cache-control"), "no-store");
    await response.arrayBuffer();
  }
});

test("Axum search refreshes tombstones and never keeps serving a replaced directory", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { renameSync } = await import("node:fs");
  const path = join(directory, "search-before.db");
  function seed(file, aid) {
    const db = new DatabaseSync(file);
    try {
      db.exec("CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
      db.prepare("INSERT INTO player_index VALUES(?, 'Sample', 'sample')").run(aid);
    } finally { db.close(); }
  }
  seed(path, 1);
  const server = await startRustBackend({ PLAYER_SEARCH_API_UPSTREAM: "web:3001", SQLITE_PATH: path,
    ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "replace-analytics.db"),
    AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "replace-average.db") });
  t.after(() => server.stop());
  async function ids() {
    const response = await fetch(server.base + "/api/player/search?mode=regular&name=sample");
    assert.equal(response.status, 200);
    return (await response.json()).map(row => row.aid);
  }
  assert.deepEqual(await ids(), [1]);
  const writer = new DatabaseSync(path);
  try { writer.exec("INSERT INTO excluded_players VALUES (1)"); } finally { writer.close(); }
  assert.deepEqual(await ids(), []);
  // Windows SQLite may lock an open database against filesystem replacement.
  if (process.platform === "win32") return;
  const replacement = join(directory, "search-after.db");
  seed(replacement, 2);
  renameSync(replacement, path);
  assert.deepEqual(await ids(), [2]);
  const burst = await Promise.all(Array.from({ length: 16 }, ids));
  for (const result of burst) assert.deepEqual(result, [2]);
});
