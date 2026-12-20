import assert from "node:assert/strict";
import test from "node:test";
import { HOME_EXAMPLE_AIDS, homeCohort, homePercentageDifference, homeProfileSide, homeProgressPoints, homeRadarRatio, pickShowcaseAid, showcaseCohortRequest, showcaseMode, showcaseProfileHref, showcaseProfileRequest, showcaseTimelineCycle } from "../lib/home-showcase.ts";
import type { HomeProfile } from "../lib/home-showcase";
import type { ProgressionTimelineResponse } from "../types/seasonal";
import { homeProgressionTimeline, validHomeProgressionTimeline } from "../lib/home-progression.ts";

test("homepage comparison reports signed percentages without inventing a zero baseline", () => {
  assert.equal(homePercentageDifference(67, 33), 103);
  assert.equal(homePercentageDifference(23, 26), -11.5);
  assert.equal(homePercentageDifference(0, 0), 0);
  assert.equal(homePercentageDifference(0, 4), -100);
  assert.equal(homePercentageDifference(4, 0), null);
  assert.equal(homePercentageDifference(null, 4), null);
  assert.equal(homePercentageDifference(Infinity, 4), null);
  assert.equal(homePercentageDifference(-1, 4), null);
});

test("homepage radar keeps cohort averages at half radius and missing metrics absent", () => {
  assert.equal(homeRadarRatio(4, 4), .5);
  assert.equal(homeRadarRatio(0, 4), 0);
  assert.equal(homeRadarRatio(4, 0), null);
  assert.equal(homeRadarRatio(null, 4), null);
  assert.equal(homeRadarRatio(4, null), null);
  assert.equal(homeRadarRatio(-1, 4), null);
  assert.equal(homeRadarRatio(4, -1), null);
  assert.ok(homeRadarRatio(8, 4)! > .5);
  assert.ok(homeRadarRatio(2, 4)! < .5);
  assert.ok(homeRadarRatio(1e10, 1)! < 1);
});

test("homepage progression uses current-series levels and excludes unknown values", () => {
  const timeline = { metrics: { xp: { player: [
    { pmcRaids: 900, level: 70, value: 3e7, seriesId: 1, observedAt: 1000 },
    { pmcRaids: 0, level: 1, value: 0, seriesId: 2, observedAt: 2000 },
    { pmcRaids: 8, level: null, value: 100, seriesId: 2, observedAt: 3000 },
    { pmcRaids: 16, level: 4, value: 500, seriesId: 2, observedAt: 4000 },
  ] }, pvp_kd: { player: [
    { pmcRaids: 16, value: 2.4, seriesId: 2, observedAt: 4000 },
  ] } } } as ProgressionTimelineResponse;
  assert.deepEqual(homeProgressPoints(timeline, "level"), [
    { raids: 0, value: 1, at: 2000 }, { raids: 16, value: 4, at: 4000 },
  ]);
  assert.deepEqual(homeProgressPoints(timeline, "pvp_kd"), [{ raids: 16, value: 2.4, at: 4000 }]);
  assert.deepEqual(homeProgressPoints(timeline, "survival"), []);
});

test("compact home history preserves every plotted point and only the median coordinates", () => {
  const point = { pmcRaids: 16, level: 4, value: 500, seriesId: 2, observedAt: 4000 };
  const series = { player: [{ ...point, seriesId: 1 }, point, { ...point, pmcRaids: 24, level: 5 }],
    nearby: [point], overall: [point], n: 100, confidence: 1, freshnessAt: 4000 };
  const timeline = { identity: { aid: 42, mode: "regular", cycleId: "persistent" },
    metrics: { xp: series, pvp_kd: series, survival: series, ai_kd: series },
    risk: { unused: true }, longTerm: { unused: true } } as unknown as ProgressionTimelineResponse;
  const original = structuredClone(timeline);
  const compact = homeProgressionTimeline(timeline);
  assert.deepEqual(timeline, original);
  assert.deepEqual(Object.keys(compact).sort(), ["identity", "metrics"]);
  assert.deepEqual(Object.keys(compact.metrics).sort(), ["pvp_kd", "survival", "xp"]);
  assert.deepEqual(Object.keys(compact.metrics.xp!), ["player", "overall"]);
  assert.deepEqual(compact.metrics.xp!.overall, [{ pmcRaids: 16, value: 500 }]);
  assert.equal(compact.metrics.xp!.player.length, 2);
  for (const metric of ["level", "pvp_kd", "survival"] as const) {
    assert.deepEqual(homeProgressPoints(compact, metric), homeProgressPoints(timeline, metric));
  }
  assert.ok(validHomeProgressionTimeline(JSON.parse(JSON.stringify(compact)), timeline.identity));
  assert.deepEqual(homeProgressionTimeline({ ...timeline, metrics: {} }).metrics, {});
});

test("compact home history rejects foreign identities and malformed series", () => {
  const identity = { aid: 42, mode: "regular", cycleId: "persistent" };
  const valid = { identity, metrics: { xp: { player: [] } } };
  assert.equal(validHomeProgressionTimeline(valid, identity), true);
  for (const identityPatch of [{ aid: 43 }, { mode: "pve" }, { cycleId: "other" }]) {
    assert.equal(validHomeProgressionTimeline({ ...valid, identity: { ...identity, ...identityPatch } }, identity), false);
  }
  for (const metrics of [null, [], { xp: null }, { xp: { player: {} } }, { ai_kd: { player: [] } },
    { xp: { player: [null] } }, { xp: { player: [{ pmcRaids: "16", value: 3 }] } },
    { xp: { player: [{ pmcRaids: 16, value: Infinity }] } }]) {
    assert.equal(validHomeProgressionTimeline({ identity, metrics }, identity), false);
  }
  assert.equal(validHomeProgressionTimeline(null, identity), false);
});

test("pickShowcaseAid uses configured aids and falls back to example aids", () => {
  const examples: number[] = [...HOME_EXAMPLE_AIDS];
  assert.ok(examples.includes(pickShowcaseAid(null)));
  assert.ok(examples.includes(pickShowcaseAid({ groupId: null, groupName: null, mode: "regular", aids: [], items: [], seasonalCycleId: null, updatedAt: null })));
  assert.equal(pickShowcaseAid({ groupId: 1, groupName: "g", mode: "regular", aids: [12345], items: [], seasonalCycleId: null, updatedAt: null }), 12345);
  assert.equal(
    pickShowcaseAid({ groupId: 1, groupName: "g", mode: "regular", aids: [0, -5, Number.NaN, 777], items: [], seasonalCycleId: null, updatedAt: null }),
    777,
  );
  assert.ok(examples.includes(
    pickShowcaseAid({ groupId: 1, groupName: "g", mode: "regular", aids: [0, -2, 1.5, Number.NaN], items: [], seasonalCycleId: null, updatedAt: null }),
  ));
});

test("showcaseMode falls back to regular for missing, invalid and legacy configs", () => {
  assert.equal(showcaseMode(null), "regular");
  assert.equal(showcaseMode(undefined), "regular");
  assert.equal(showcaseMode({ mode: "regular" }), "regular");
  assert.equal(showcaseMode({ mode: "pve" }), "pve");
  assert.equal(showcaseMode({ mode: "seasonal" }), "seasonal");
});

test("showcaseProfileHref builds the route for each mode and keeps the cycle for seasonal", () => {
  assert.equal(showcaseProfileHref("regular", 42, null), "/player/regular/42");
  assert.equal(showcaseProfileHref("pve", 42, null), "/player/pve/42");
  assert.equal(showcaseProfileHref("arena", 42, null), "/player/arena/42");
  assert.equal(showcaseProfileHref("seasonal", 42, "cycle-1"), "/player/pvp-season/42?cycle=cycle-1");
  assert.equal(showcaseProfileHref("seasonal", 42, null), "/player/pvp-season/42");
});

test("showcaseTimelineCycle and showcaseCohortRequest encode the section capabilities", () => {
  assert.equal(showcaseTimelineCycle("regular", null), "persistent");
  assert.equal(showcaseTimelineCycle("pve", null), "persistent");
  assert.equal(showcaseTimelineCycle("arena", null), null);
  assert.equal(showcaseTimelineCycle("seasonal", "cycle-1"), "cycle-1");
  assert.equal(showcaseTimelineCycle("seasonal", null), null);
  assert.equal(
    showcaseCohortRequest("regular", 42, null),
    "/api/average/cohort?aid=42&cycle=persistent&mode=regular&statistic=median&period=90d",
  );
  assert.equal(
    showcaseCohortRequest("pve", 42, null),
    "/api/average/cohort?aid=42&cycle=persistent&mode=pve&statistic=median&period=90d",
  );
  // Arena cohorts carry match metrics, not the six raid axes of this radar.
  assert.equal(showcaseCohortRequest("arena", 42, null), null);
  // Seasonal keeps its own route and needs the active cycle.
  assert.equal(
    showcaseCohortRequest("seasonal", 42, "cycle-1"),
    "/api/seasonal/cohort?aid=42&cycle=cycle-1&mode=seasonal&statistic=median&period=90d",
  );
  assert.equal(showcaseCohortRequest("seasonal", 42, null), null);
});

test("showcaseProfileRequest names one URL per aid and mode so a retry can target it", () => {
  assert.equal(
    showcaseProfileRequest("regular", 42, null),
    "/api/player/profile?aid=42&mode=regular&allowStaleRisk=1",
  );
  assert.equal(
    showcaseProfileRequest("pve", 42, null),
    "/api/player/profile?aid=42&mode=pve&allowStaleRisk=1",
  );
  // The stale-risk hint is deliberate: the showcase card may render a cached
  // risk verdict while the rest of the card is still loading.
  assert.equal(
    showcaseProfileRequest("arena", 42, null),
    "/api/player/profile?aid=42&mode=arena&allowStaleRisk=1",
  );
  // A seasonal URL carries its cycle, and a different cycle is a different URL,
  // so a retry for one cycle never forces the next one.
  assert.equal(
    showcaseProfileRequest("seasonal", 42, "cycle-1"),
    "/api/player/profile?aid=42&mode=seasonal&allowStaleRisk=1&cycle=cycle-1",
  );
  assert.notEqual(
    showcaseProfileRequest("seasonal", 42, "cycle-1"),
    showcaseProfileRequest("seasonal", 42, "cycle-2"),
  );
  assert.notEqual(
    showcaseProfileRequest("regular", 42, null),
    showcaseProfileRequest("pve", 42, null),
  );
});

test("homeCohort keeps radar averages and rejects foreign payloads", () => {
  assert.equal(homeCohort(null), null);
  assert.equal(homeCohort({}), null);
  // Arena cohorts key metrics per match: they must not crash the radar block.
  assert.equal(homeCohort({ quality: "sufficient", metrics: { kd_ratio: { value: 1.1, count: 34648 } } }), null);
  assert.equal(homeCohort({ quality: "sufficient", averages: {} }), null);
  const persistent = {
    quality: "sufficient",
    strategy: "matched",
    averages: {
      kd_ratio: { value: 8.9, count: 60 },
      pmc_kd_ratio: { value: 1.37, count: 60 },
      kills_per_raid: { value: 3.69, count: 60 },
      pmc_survival_rate: { value: 44.6, count: 60 },
      longest_win_streak: { value: 17.7, count: 60 },
      level: { value: null, count: 0 },
      unknown_metric: { value: 1, count: 1 },
    },
  };
  const parsed = homeCohort(persistent);
  assert.equal(parsed?.quality, "sufficient");
  assert.equal(parsed?.strategy, "matched");
  assert.deepEqual(parsed?.averages.kd_ratio, { value: 8.9, count: 60 });
  assert.deepEqual(parsed?.averages.level, { value: null, count: 0 });
  assert.ok(!Object.keys(parsed?.averages ?? {}).includes("unknown_metric"));
  // Non-finite values and counts degrade instead of leaking into the radar.
  const dirty = homeCohort({ quality: "unavailable", averages: { kd_ratio: { value: Number.NaN, count: "x" } } });
  assert.deepEqual(dirty?.averages.kd_ratio, { value: null, count: 0 });
  const population = homeCohort({
    quality: "sufficient",
    strategy: "population",
    averages: { kd_ratio: { value: 0, count: 1 } },
  });
  assert.equal(population?.strategy, "population");
  assert.deepEqual(population?.averages.kd_ratio, { value: 0, count: 1 });
  const negative = homeCohort({ quality: "sufficient", averages: { kd_ratio: { value: -1, count: 20 } } });
  assert.deepEqual(negative?.averages.kd_ratio, { value: null, count: 20 });
});

test("homeCohort rejects another player, mode or cycle before stripping identity", () => {
  const identity = { aid: 42, mode: "seasonal" as const, cycleId: "s1" };
  const body = { identity, quality: "sufficient", averages: { kd_ratio: { value: 2, count: 30 } } };
  assert.deepEqual(homeCohort(body, identity), homeCohort(body));
  assert.equal(homeCohort({ ...body, identity: undefined }, identity), null);
  for (const other of [{ ...identity, aid: 43 }, { ...identity, mode: "regular" }, { ...identity, cycleId: "s2" }]) {
    assert.equal(homeCohort({ ...body, identity: other }, identity), null);
  }
});

test("homeProfileSide reads the faction from every mode payload shape", () => {
  const payload = (value: unknown) => value as unknown as HomeProfile;
  assert.equal(homeProfileSide(null), "");
  assert.equal(homeProfileSide(undefined), "");
  assert.equal(homeProfileSide(payload({})), "");
  // PVP and PvE parse the faction into the stats snapshot.
  assert.equal(homeProfileSide(payload({ stats: { side: "Usec" } })), "Usec");
  // Seasonal sends no stats snapshot and keeps the faction on the profile DTO.
  assert.equal(homeProfileSide(payload({ profile: { side: "Bear" } })), "Bear");
  // The raw upstream profile (nested info) is the last resort.
  assert.equal(homeProfileSide(payload({ profile: { info: { side: "Usec" } } })), "Usec");
  // Arena exposes no faction: the label stays empty instead of guessing one.
  assert.equal(homeProfileSide(payload({ arena: { nickname: "Arena" } })), "");
  // A parsed snapshot wins when a payload carries several shapes.
  assert.equal(homeProfileSide(payload({ stats: { side: "Bear" }, profile: { side: "Usec" } })), "Bear");
  // The parsers emit "Unknown" when the upstream faction is missing.
  assert.equal(homeProfileSide(payload({ stats: { side: "Unknown" } })), "");
  assert.equal(homeProfileSide(payload({ profile: { side: "PMC" } })), "");
  assert.equal(homeProfileSide(payload({ stats: { side: "Unknown" }, profile: { side: "Usec" } })), "Usec");
  assert.equal(homeProfileSide(payload({ stats: { side: " " }, profile: { info: { side: " Bear " } } })), "Bear");
});
