import assert from "node:assert/strict";
import test from "node:test";
import {
  buildOverlayCycle,
  DEFAULT_OVERLAY_CONFIG,
  formatOverlayRank,
  makeOverlayCard,
  MAX_OVERLAY_CARDS,
  normalizeOverlayConfig,
  normalizeOverlayRank,
  overlayDataPath,
  overlayLeaderboardSorts,
  overlayMetricKey,
  overlayPath,
  overlayTargetForPlayer,
  resolveOverlayPlayer,
  parseOverlayConfig,
} from "../lib/obs-overlay.ts";

test("defaults to exactly one ranking card and always ends with the ten-second logo", () => {
  assert.deepEqual(normalizeOverlayConfig(undefined), DEFAULT_OVERLAY_CONFIG);
  assert.deepEqual(DEFAULT_OVERLAY_CONFIG.cards, [makeOverlayCard()]);
  assert.deepEqual(buildOverlayCycle(DEFAULT_OVERLAY_CONFIG), [
    { id: "rank", durationSeconds: 9 }, { id: "brand", durationSeconds: 10 },
  ]);
  assert.deepEqual(buildOverlayCycle(normalizeOverlayConfig({ cards: [] })), [{ id: "brand", durationSeconds: 10 }]);
});

test("empty or multiple favorites don't silently choose a player; one favorite or a known prior choice works", () => {
  assert.equal(resolveOverlayPlayer(null, []), null);
  assert.deepEqual(resolveOverlayPlayer(null, [8]), { aid: 8 });
  assert.equal(resolveOverlayPlayer(null, [8, 23]), null);
  assert.deepEqual(resolveOverlayPlayer({ aid: 23 }, [8, 23]), { aid: 23 });
  assert.equal(resolveOverlayPlayer({ aid: 99 }, [8, 23]), null);
});

test("card-scoped PvP, PvE, Arena and seasonal ranks round trip independently", () => {
  const config = normalizeOverlayConfig({
    locale: "ru",
    player: { aid: 12345, cycleId: "season-1.0", token: "secret" },
    cards: [
      { id: "pvp", mode: "regular", sort: "kd", display: "place" },
      { id: "pve", mode: "pve", sort: "kills", display: "percentile", durationSeconds: 5 },
      { id: "blast", mode: "arena", arenaMode: "blastGang", sort: "primary" },
      { id: "season", mode: "seasonal", sort: "hours" },
    ],
  });
  const url = new URL(overlayPath(config), "http://localhost:3000");
  assert.equal(url.pathname, "/obs-overlay");
  assert.equal(url.search.includes("secret"), false);
  assert.deepEqual(parseOverlayConfig(url.searchParams.get("config")), config);
  assert.equal(Object.hasOwn(config, "mode"), false);
  assert.equal(Object.hasOwn(config, "target"), false);
  assert.deepEqual(config.player, { aid: 12345 });
  assert(config.cards.every((card) => !Object.hasOwn(card, "target")));
  assert.deepEqual(buildOverlayCycle(config).map(({ id }) => id), ["pvp", "pve", "blast", "season", "brand"]);
  assert.deepEqual(buildOverlayCycle(config, new Set(["pve", "season"])), [
    { id: "pve", durationSeconds: 5 }, { id: "season", durationSeconds: 9 }, { id: "brand", durationSeconds: 10 },
  ]);
  const [pvp, pve, blast, season] = config.cards;
  const path = (card) => overlayDataPath(overlayTargetForPlayer(config.player, card.mode), { sort: card.sort, arenaMode: card.arenaMode });
  assert.match(path(pvp), /mode=regular&sort=kd$/);
  assert.match(path(pve), /mode=pve&sort=kills$/);
  assert.match(path(blast), /mode=arena&arenaMode=blastGang$/);
  assert.match(path(season), /mode=seasonal&sort=hours$/);
});

test("old single-target configuration preserves its rank source and drops goal and all other card types", () => {
  const config = normalizeOverlayConfig({
    locale: "ru",
    target: { aid: 123, mode: "arena" },
    arenaMode: "checkpoint",
    goalRank: 100,
    cards: [
      { id: "goal", enabled: true, durationSeconds: 10 },
      { id: "rank", display: "percentile", enabled: true, durationSeconds: 7, sort: "killsPerMatch" },
      { id: "kd", enabled: true, durationSeconds: 9 },
      { id: "achievementTop", enabled: true, durationSeconds: 9, achievementId: "b".repeat(24) },
    ],
  });
  assert.equal(Object.hasOwn(config, "goalRank"), false);
  assert.deepEqual(config.player, { aid: 123 });
  assert.deepEqual(config.cards, [{
    id: "rank", mode: "arena", arenaMode: "checkpoint",
    durationSeconds: 7, display: "percentile", sort: "killsPerMatch",
  }]);
  assert.deepEqual(parseOverlayConfig("no JSON"), DEFAULT_OVERLAY_CONFIG);
  assert.deepEqual(parseOverlayConfig(" ".repeat(3_001)), DEFAULT_OVERLAY_CONFIG);
});

test("limits the queue, rejects duplicate IDs and invalid targets, validates each rank choice", () => {
  const config = normalizeOverlayConfig({
    cards: [
      { id: "brand", mode: "pve" },
      { id: "test", mode: "a-different-game" },
      { id: "x", mode: "pve", target: { aid: 7, mode: "arena" }, sort: "score", durationSeconds: -2 },
      { id: "x", mode: "arena", sort: "hours" },
      { id: "y", mode: "arena", arenaMode: "lastHero", sort: "primary", durationSeconds: 999 },
      ...Array.from({ length: 10 }, (_, i) => ({ id: "extra-" + i, mode: "regular" })),
    ],
    appearance: { preset: "strip", accentColor: "#C9A255", textColor: "var(--invalid)", radius: 99 },
  });
  assert.equal(config.cards.length, MAX_OVERLAY_CARDS);
  assert.equal(config.player, null);
  assert.deepEqual(config.cards[0], makeOverlayCard({ id: "x", mode: "pve", durationSeconds: 1 }));
  assert.deepEqual(config.cards[1], makeOverlayCard({ id: "y", mode: "arena", arenaMode: "lastHero", durationSeconds: 60, sort: "killsPerMatch" }));
  assert.equal(config.appearance.preset, "strip");
  assert.equal(config.appearance.accentColor, "#c9a255");
  assert.equal(config.appearance.textColor, DEFAULT_OVERLAY_CONFIG.appearance.textColor);
  assert.equal(config.appearance.radius, 32);
  assert.equal(overlayMetricKey("primary", "arena"), "leaderboard.column.bestArp");
  assert.equal(overlayMetricKey("primary", "pve"), "leaderboard.pills.score");
  assert.equal(overlayMetricKey("killsPerMatch", "seasonal"), "leaderboard.pills.perRaid");
  assert.equal(overlayMetricKey("killsPerMatch", "arena"), "leaderboard.pills.perMatch");
  assert.deepEqual(overlayLeaderboardSorts("seasonal"), ["primary", "kd", "killsPerMatch", "kills", "hours"]);
});

test("old cards with mixed identities pick the first account and never mix accounts in the output", () => {
  const migrated = normalizeOverlayConfig({
    cards: [
      { id: "rank", mode: "regular", target: { aid: 8, mode: "regular" } },
      { id: "rank-2", mode: "pve", target: { aid: 23, mode: "pve" } },
      { id: "rank-3", mode: "seasonal", target: { aid: 8, mode: "seasonal", cycleId: "cycle-1" } },
    ],
  });
  assert.deepEqual(migrated.player, { aid: 8 });
  assert.deepEqual(migrated.cards.map(({mode}) => overlayTargetForPlayer(migrated.player,mode)), [
    { aid: 8, mode: "regular" }, { aid: 8, mode: "pve" }, { aid: 8, mode: "seasonal" }
  ]);
  assert.equal(normalizeOverlayConfig({ ...migrated, player: null }).player, null);
});

test("requires a real rank denominator and formats top-percent without rounding to zero", () => {
  assert.equal(normalizeOverlayRank(0, 100), null);
  assert.equal(normalizeOverlayRank(101, 100), null);
  assert.equal(normalizeOverlayRank(1, null), null);
  assert.equal(formatOverlayRank({ place: 418, population: 10_000 }, "percentile", "en"), "Top 4.18%");
  assert.equal(formatOverlayRank({ place: 251, population: 25_000 }, "percentile", "en"), "Top 1.01%");
  assert.equal(formatOverlayRank({ place: 1, population: 10_000 }, "percentile", "en"), "Top 0.01%");
  assert.equal(formatOverlayRank({ place: 1, population: 100_000 }, "percentile", "ru"), "\u0422\u043e\u043f <0,01%");
  assert.equal(formatOverlayRank({ place: 235, population: 1_000 }, "place", "en"), "#235");
});

test("value-only cards, ordered blank intervals and logo duration survive copying the OBS link", () => {
  const config = normalizeOverlayConfig({
    player: { aid: 123 },
    cards: [
      { id: "kd", mode: "regular", sort: "kd", display: "none", durationSeconds: 600 },
      { id: "pause", mode: "pause", durationSeconds: 600, sort: "kd", target: { aid: 10 } },
      { id: "hours", mode: "pve", sort: "hours", durationSeconds: 15 },
    ],
    brandDurationSeconds: 75,
  });
  assert.equal(config.cards[0].display, "none");
  assert.deepEqual(config.cards[1], { id: "pause", mode: "pause", durationSeconds: 600 });
  assert.deepEqual(buildOverlayCycle(config, new Set(["kd"])), [
    { id: "kd", durationSeconds: 60 },
    { id: "pause", durationSeconds: 600 },
    { id: "brand", durationSeconds: 75 },
  ]);
  assert.deepEqual(buildOverlayCycle(config, new Set()), [
    { id: "pause", durationSeconds: 600 }, { id: "brand", durationSeconds: 75 },
  ]);
  const url = new URL(overlayPath(config), "http://localhost:3000");
  assert.deepEqual(parseOverlayConfig(url.searchParams.get("config")), config);
});

test("blank and brand times are bounded independently; existing links still show the logo for 10 seconds", () => {
  assert.equal(normalizeOverlayConfig({ brandDurationSeconds: 1 }).brandDurationSeconds, 10);
  assert.equal(normalizeOverlayConfig({ brandDurationSeconds: 601 }).brandDurationSeconds, 600);
  assert.equal(normalizeOverlayConfig({ brandDurationSeconds: "600" }).brandDurationSeconds, 10);
  const config = parseOverlayConfig(JSON.stringify({
    cards: [
      { id: "a", mode: "pause", durationSeconds: 0 },
      { id: "b", mode: "pause", durationSeconds: 999 },
      { id: "old", mode: "regular", display: "place" },
    ],
  }));
  assert.deepEqual(buildOverlayCycle(config), [
    { id: "a", durationSeconds: 1 }, { id: "b", durationSeconds: 600 },
    { id: "old", durationSeconds: 9 }, { id: "brand", durationSeconds: 10 },
  ]);
});
