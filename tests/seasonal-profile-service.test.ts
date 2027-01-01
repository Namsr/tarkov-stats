/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- node:sqlite types are not present in the project's Node 20 type package.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

import { readArchivedSeasonalProfile, resolveSeasonalProfile } from "../lib/seasonal/profile-service.ts";
import { buildSeasonalComparisonStats } from "../lib/profile-comparison.ts";
import { createSqliteSeasonalStore } from "../lib/seasonal/storage.ts";
import { LEGACY_IDENTITY, normalizeCycleId } from "../types/seasonal.ts";
import { loadSeasonalCycleConfig } from "../lib/seasonal/config.ts";
import { validateSeasonalProfile } from "../lib/seasonal-upstream.ts";

const env = {
  SEASONAL_ENABLED: "true",
  SEASONAL_CYCLE_ID: "season-2026-01",
  SEASONAL_STARTS_AT: "2026-07-01T00:00:00Z",
  SEASONAL_ENDS_AT: "2026-08-01T00:00:00Z",
  SEASONAL_UPSTREAM_CONTRACT: "game_mode",
};

test("archived reads use only the selected saved player and never capture", async () => {
  const identity = { aid: 42, mode: "seasonal", cycleId: "s1" };
  const profile = { ...identity, nickname: "archived" };
  const result = await readArchivedSeasonalProfile(identity, async () => ({
    getProfile: async input => { assert.deepEqual(input, identity); return profile; },
  }));
  assert.deepEqual(result, { ok: true, profile, capture: { inserted: false, status: "stored" } });
  assert.equal((await readArchivedSeasonalProfile(identity, async () => ({ getProfile: async () => null }))).status, 404);
  assert.equal((await readArchivedSeasonalProfile(identity, async () => null)).status, 503);
});

async function fixture(): Promise<unknown> {
  return JSON.parse(await readFile(new URL("./fixtures/seasonal-game-mode.json", import.meta.url), "utf8"));
}

const cycleDependencies = {
  loadCycle: () => loadSeasonalCycleConfig(env),
  validatePayload: (payload: unknown, cycle: ReturnType<typeof loadSeasonalCycleConfig>) =>
    validateSeasonalProfile(payload, {
      enabled: cycle!.enabled,
      confirmedContract: cycle!.upstreamContract,
      cycleId: cycle!.cycleId,
      seasonStartsAt: cycle!.startsAt,
      seasonEndsAt: cycle!.endsAt,
    }),
};

test("legacy profile identity remains regular/persistent when mode and cycle are omitted", () => {
  assert.deepEqual(LEGACY_IDENTITY, { mode: "regular", cycleId: "persistent" });
  assert.equal(normalizeCycleId(null, "regular"), "persistent");
  assert.equal(normalizeCycleId("persistent", "pve"), "persistent");
  assert.equal(normalizeCycleId("season-1", "pve"), null);
  assert.equal(normalizeCycleId(null, "arena"), "persistent");
  assert.equal(normalizeCycleId("persistent", "arena"), "persistent");
  assert.equal(normalizeCycleId("season-1", "arena"), null);
  assert.equal(normalizeCycleId(null, "seasonal"), null);
  assert.equal(normalizeCycleId("persistent", "seasonal"), null);
});

test("Seasonal profile fails closed without a confirmed network adapter", async () => {
  const result = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: false },
    { ...cycleDependencies, getStore: async () => null }
  );
  assert.deepEqual(result, {
    ok: false,
    status: 503,
    error: "Seasonal upstream endpoint is not configured",
  });
});

test("JSON collector may use a valid disabled cycle without exposing public Seasonal", async () => {
  const disabledDependencies = {
    ...cycleDependencies,
    loadCycle: () => loadSeasonalCycleConfig({ ...env, SEASONAL_ENABLED: "false" }),
    allowDisabledCycle: true,
    getStore: async () => null,
  };
  const denied = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    { ...disabledDependencies, allowDisabledCycle: false },
  );
  const allowed = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    disabledDependencies,
  );
  assert.equal(!denied.ok && denied.error, "Seasonal profile unavailable");
  assert.equal(!allowed.ok && allowed.error, "Seasonal upstream endpoint is not configured");
});

test("canonical Seasonal pipeline upserts and deduplicates capture by profile timestamp", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const dependencies = {
    ...cycleDependencies,
    fetchPayload: async () => fixture(),
    getStore: async () => store,
    now: () => 1_783_600_000_000,
  };

  const linkedPayload = await fixture();
  const linked = validateSeasonalProfile(linkedPayload, {
    enabled: true,
    confirmedContract: "game_mode",
    cycleId: "season-2026-01",
    seasonStartsAt: loadSeasonalCycleConfig(env)!.startsAt,
    seasonEndsAt: loadSeasonalCycleConfig(env)!.endsAt,
  });
  assert.equal(linked.ok, true);
  if (linked.ok) {
    linked.profile.lifetimePvpHours = 321;
    await store.upsertProfile(linked.profile, 1_783_500_000_000);
  }

  const first = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    dependencies
  );
  const duplicate = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    dependencies
  );

  assert.equal(first.ok && first.capture.status, "baseline");
  assert.equal(first.ok && first.profile.lifetimePvpHours, 321);
  assert.ok(first.ok);
  assert.equal(buildSeasonalComparisonStats(first.profile).killedPmcPerRaid, 8 / 12);
  const serializedProfile = JSON.parse(JSON.stringify(first.profile));
  assert.equal(buildSeasonalComparisonStats(serializedProfile).killedPmcPerRaid, 8 / 12);
  assert.equal(duplicate.ok && duplicate.capture.status, "duplicate");
  assert.equal((await store.snapshotHistory({ mode: "seasonal", cycleId: "season-2026-01", aid: 730001 })).length, 1);
});

test("normal profile loads use the latest stored capture without waiting for upstream", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const first = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    { ...cycleDependencies, fetchPayload: async () => fixture(), getStore: async () => store },
  );
  assert.equal(first.ok, true);

  let upstreamCalls = 0;
  const fallback = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: false },
    {
      ...cycleDependencies,
      fetchPayload: async () => {
        upstreamCalls += 1;
        throw Object.assign(new Error("upstream 404"), { status: 404 });
      },
      getStore: async () => store,
    },
  );

  assert.equal(fallback.ok, true);
  assert.equal(upstreamCalls, 0);
  assert.equal(fallback.ok && fallback.capture.status, "stored");
  assert.equal(fallback.ok && buildSeasonalComparisonStats(fallback.profile).killedPmcPerRaid, 8 / 12);
  assert.equal(fallback.ok && fallback.profile.profileUpdatedAt, first.ok && first.profile.profileUpdatedAt);
  assert.deepEqual(fallback.ok && fallback.profile.seasonalAchievements, [{ id: "first_raid", unlockedAt: 1_783_495_000_000 }]);
});

test("a cached legacy parser row refreshes once even when the exact tuple remains unavailable", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const source = await fixture();
  const parsed = cycleDependencies.validatePayload(source, cycleDependencies.loadCycle());
  assert.equal(parsed.ok, true);
  if (!parsed.ok) return;
  const legacy = { ...parsed.profile, pvpStatsVersion: 0, counters: { ...parsed.profile.counters, pmcKilledPmc: null } };
  await store.upsertProfile(legacy, 1_783_500_000_000);
  await store.captureSnapshot(legacy, 1_783_500_000_000);

  const missing = structuredClone(source);
  missing.profile.pmcStats.eft.overAllCounters.Items = missing.profile.pmcStats.eft.overAllCounters.Items
    .filter((item) => item.Key[0] !== "KilledPmc");
  let upstreamCalls = 0;
  const dependencies = {
    ...cycleDependencies,
    fetchPayload: async () => { upstreamCalls += 1; return missing; },
    getStore: async () => store,
    now: () => 1_783_600_000_000,
  };
  const first = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: false }, dependencies,
  );
  const second = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: false }, dependencies,
  );
  assert.equal(first.ok && first.profile.pvpStatsVersion, 0);
  assert.equal(second.ok && second.profile.pvpStatsParserVersion, 1);
  assert.equal(upstreamCalls, 1);
  assert.equal((await store.getProfile({ mode: "seasonal", cycleId: "season-2026-01", aid: 730001 }))
    ?.pvpStatsParserVersion, 1);
});

test("normal profile loads repair a banned stored profile without an upstream fetch", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  db.exec("INSERT INTO excluded_players VALUES (730001, 'admin_manual', 1)");
  const linked = validateSeasonalProfile(await fixture(), {
    enabled: true,
    confirmedContract: "game_mode",
    cycleId: "season-2026-01",
    seasonStartsAt: loadSeasonalCycleConfig(env)!.startsAt,
    seasonEndsAt: loadSeasonalCycleConfig(env)!.endsAt,
  });
  assert.equal(linked.ok, true);
  if (!linked.ok) return;
  await store.upsertProfile(linked.profile, 1_783_600_000_000);

  let upstreamCalls = 0;
  const repaired = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: false },
    {
      ...cycleDependencies,
      fetchPayload: async () => {
        upstreamCalls += 1;
        throw new Error("upstream must not be needed");
      },
      getStore: async () => store,
      now: () => 1_783_600_000_100,
    },
  );

  assert.equal(repaired.ok, true);
  assert.equal(upstreamCalls, 0);
  assert.equal(repaired.ok && repaired.capture.status, "baseline");
  assert.equal((await store.snapshotHistory({ mode: "seasonal", cycleId: "season-2026-01", aid: 730001 })).length, 1);
  assert.equal((await store.getProfile({ mode: "seasonal", cycleId: "season-2026-01", aid: 730001 })).confirmedBanned, true);
  db.close();
});

test("forced refresh keeps a stored Seasonal snapshot when the upstream payload is temporarily invalid", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const first = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    { ...cycleDependencies, fetchPayload: async () => fixture(), getStore: async () => store },
  );
  assert.equal(first.ok, true);

  const fallback = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    {
      ...cycleDependencies,
      fetchPayload: async () => ({ invalid: true }),
      validatePayload: () => ({ ok: false, code: "invalid_payload" }),
      getStore: async () => store,
    },
  );

  assert.equal(fallback.ok && fallback.refreshFailed, true);
  assert.equal(fallback.ok, true);
  assert.equal(fallback.ok && fallback.capture.status, "stored");
  assert.equal(fallback.ok && fallback.profile.profileUpdatedAt, first.ok && first.profile.profileUpdatedAt);
});

test("expected-version captures do not treat a stored profile as a confirmed upstream response", async (t) => {
  let DatabaseSync: typeof import("node:sqlite").DatabaseSync;
  try {
    ({ DatabaseSync } = await import("node:sqlite"));
  } catch {
    t.skip("node:sqlite unavailable");
    return;
  }
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true },
    { ...cycleDependencies, fetchPayload: async () => fixture(), getStore: async () => store },
  );
  const result = await resolveSeasonalProfile(
    { aid: 730001, cycleId: "season-2026-01", force: true, expectedUpdatedAt: 1_783_501_200_000 },
    {
      ...cycleDependencies,
      fetchPayload: async () => { throw Object.assign(new Error("upstream 404"), { status: 404 }); },
      getStore: async () => store,
    },
  );
  assert.equal(result.ok, false);
  assert.equal(!result.ok && result.status, 404);
});

test("canonical Seasonal pipeline rejects an upstream aid mismatch before persistence", async () => {
  let writes = 0;
  const result = await resolveSeasonalProfile(
    { aid: 999, cycleId: "season-2026-01", force: true },
    {
      ...cycleDependencies,
      fetchPayload: async () => fixture(),
      getStore: async () => {
        writes += 1;
        return null;
      },
    }
  );
  assert.equal(result.ok, false);
  assert.equal(!result.ok && result.status, 502);
  assert.equal(writes, 0);
});

test("native Seasonal profile capture matches real SQLite writes and rolls back the whole capture", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary) return t.skip("RUST_BACKEND_TEST_BINARY not provided");
  const {DatabaseSync}=await import("node:sqlite");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const scratch=await mkdtemp(join(tmpdir(),"native-seasonal-storage-"));
  const file=join(scratch,"native.db");
  const reference=new DatabaseSync(":memory:"), rust=new DatabaseSync(file);
  const ts=createSqliteSeasonalStore(reference);
  createSqliteSeasonalStore(rust);
  const original=await fixture();
  const options={
    enabled:true,cycleId:original.cycleId,confirmedContract:"game_mode",
    seasonStartsAt:1_783_000_000_000,seasonEndsAt:1_784_000_000_000,
  };
  const cycle={mode:"seasonal",cycleId:options.cycleId,startsAt:options.seasonStartsAt,
    endsAt:options.seasonEndsAt,enabled:true,upstreamContract:"game_mode",collectionSource:"json_feed"};
  const run=(profile,capturedAt,overrides={})=>JSON.parse(execFileSync(binary,["capture-seasonal-profile",file],{
    input:JSON.stringify({profile,options,capturedAt,aid:profile.aid,expectedUpdatedAt:profile.profile.updated,...overrides}),
    encoding:"utf8",timeout:8000,env:{...process.env,PATH:""},
  }));
  function rows(db,table){
    const result=db.prepare("SELECT * FROM "+table).all().map(row=>({...row}));
    for(const row of result) {
      for(const key of ["common_skills","weapon_mastery","achievements"]) {
        if(typeof row[key]==="string") row[key]=JSON.parse(row[key]);
      }
    }
    return result;
  }
  const compare=()=>{
    for(const table of ["player_profiles","seasonal_player_index","progression_snapshots","progression_intervals","progression_personal_revisions"]){
      const actual=rows(rust,table), expected=rows(reference,table);
      assert.deepEqual(actual,expected,table);
    }
  };
  try{
    const captured=original.profile.updated+1000;
    assert.equal(run(original,captured).code,"cycle_unavailable");
    for(const db of [reference,rust]){
      upsertSqliteSeasonCycle(db,cycle);
      db.exec("CREATE TABLE seasonal_player_index_previous AS SELECT * FROM seasonal_player_index WHERE 0");
      db.prepare("INSERT INTO seasonal_player_index_previous VALUES(?,999,'Reserve','reserve',1)").run(cycle.cycleId);
    }
    assert.equal(run(original,captured,{aid:999}).code,"account_mismatch");
    assert.equal(run(original,captured,{options:{...options,seasonEndsAt:null}}).code,"cycle_changed");
    assert.equal(run(original,captured,{expectedUpdatedAt:original.profile.updated+1}).code,"version_mismatch");
    assert.equal(rows(rust,"player_profiles").length,0);
    const write=async(payload,at)=>{
      const parsed=validateSeasonalProfile(payload,options);
      assert.equal(parsed.ok,true);
      await ts.upsertProfile(parsed.profile,at);
      const expected=await ts.captureSnapshot(parsed.profile,at);
      const native=run(payload,at);
      assert.deepEqual(native.capture,{inserted:expected.inserted,status:expected.status});
      compare();
    };
    await write(original,captured);
    assert.equal(rust.prepare("SELECT nickname FROM progression_snapshots WHERE aid=?").get(original.aid).nickname,original.profile.info.nickname);
    rust.prepare("UPDATE progression_snapshots SET nickname=NULL WHERE aid=?").run(original.aid);
    await write(original,captured+1);
    assert.equal(rust.prepare("SELECT nickname FROM progression_snapshots WHERE aid=?").get(original.aid).nickname,original.profile.info.nickname,"exact duplicate fills an absent nickname only");
    const second=structuredClone(original);
    const priorNickname=rust.prepare("SELECT nickname FROM player_profiles WHERE aid=?").get(original.aid).nickname;
    second.profile.info.nickname="RenamedSeason";
    second.profile.updated+=12_345;
    second.profile.info.experience+=1000;
    second.profile.pmcStats.eft.overAllCounters.Items.find(({Key})=>Key.includes("Sessions")).Value+=1;
    second.profile.skills.Mastering=[{Id:"mastery-1",Progress:13.5}];
    await write(second,captured+20_000);
    assert.deepEqual(rust.prepare("SELECT nickname FROM progression_snapshots WHERE aid=? ORDER BY profile_updated_at").all(original.aid).map(row=>row.nickname),[priorNickname,"RenamedSeason"]);
    assert.deepEqual(rust.prepare("SELECT nickname FROM nickname_history WHERE mode='seasonal' AND cycle_id=? AND aid=?").all(cycle.cycleId,original.aid).map(row=>row.nickname),[priorNickname]);
    const backfill=structuredClone(second);
    delete backfill.profile.achievements;
    delete backfill.profile.skills.Mastering;
    backfill.profile.pmcStats.eft.overAllCounters.Items=backfill.profile.pmcStats.eft.overAllCounters.Items.filter(({Key})=>!Key.includes("KilledPmc"));
    await write(backfill,captured+21_000);
    await write(original,captured+22_000);
    const reset=structuredClone(original);
    reset.profile.updated=second.profile.updated+60_000;
    reset.profile.info.experience=0;
    reset.profile.pmcStats.eft.overAllCounters.Items=[];
    reset.profile.scavStats.eft.overAllCounters.Items=[];
    await write(reset,captured+100_000);
    const perks=["69c41a86383fc5c9ad03f3d5","6a578b8c5372fb646802e5fa"];
    const {encodeStorageJson} = await import("../lib/storage-json.ts");
    for (const db of [reference,rust]) {
      const row = db.prepare("SELECT id,stats_json FROM progression_snapshots WHERE aid=? ORDER BY profile_updated_at DESC LIMIT 1").get(original.aid);
      const encoded=encodeStorageJson(JSON.stringify({...JSON.parse(row.stats_json),selectedSeasonalPerkIds:perks,padding:"test".repeat(900)}));
      assert.ok(JSON.parse(encoded).__tarkovstats_storage);
      assert.equal(JSON.parse(encoded).selectedSeasonalPerkIds,undefined,"v1 envelope deliberately omits the array projection");
      db.prepare("UPDATE progression_snapshots SET stats_json=? WHERE id=?").run(encoded,row.id);
    }
    const beforeReplay=JSON.parse(execFileSync(binary,["read-seasonal-profile",file,cycle.cycleId,String(original.aid)],{encoding:"utf8",timeout:8000,env:{...process.env,PATH:""}}));
    assert.deepEqual(beforeReplay.selectedSeasonalPerkIds,perks);
    const stored=rust.prepare("SELECT id,stats_json FROM progression_snapshots WHERE aid=? ORDER BY profile_updated_at DESC LIMIT 1").get(original.aid);
    const invalid=JSON.parse(stored.stats_json);
    invalid.__tarkovstats_storage.sha256="0".repeat(64);
    rust.prepare("UPDATE progression_snapshots SET stats_json=? WHERE id=?").run(JSON.stringify(invalid),stored.id);
    assert.throws(()=>run(reset,captured+100_500),/Invalid Seasonal metadata envelope/);
    assert.equal(rust.prepare("SELECT stats_json FROM progression_snapshots WHERE id=?").get(stored.id).stats_json,JSON.stringify(invalid));
    rust.prepare("UPDATE progression_snapshots SET stats_json=? WHERE id=?").run(stored.stats_json,stored.id);
    // Reference DB underwent the same two metadata transitions: revisions must
    // agree when the actual successful replay is compared.
    reference.prepare("UPDATE progression_snapshots SET stats_json=? WHERE id=?").run(JSON.stringify(invalid),stored.id);
    reference.prepare("UPDATE progression_snapshots SET stats_json=? WHERE id=?").run(stored.stats_json,stored.id);
    const noPerks=structuredClone(reset);
    delete noPerks.profile.selectedSeasonalPerkIds;
    await write(noPerks,captured+101_000);
    for(const db of [reference,rust]) {
      const row=db.prepare("SELECT stats_json FROM progression_snapshots WHERE aid=? ORDER BY profile_updated_at DESC LIMIT 1").get(original.aid);
      assert.deepEqual(JSON.parse(row.stats_json).selectedSeasonalPerkIds,perks);
    }
    assert.deepEqual(rust.prepare("SELECT nickname FROM nickname_history WHERE mode='seasonal' AND cycle_id=? AND aid=? ORDER BY nickname").all(cycle.cycleId,original.aid).map(row=>row.nickname),[priorNickname,"RenamedSeason"].sort());
    const banned=structuredClone(original);
    banned.aid=1234;
    for(const db of [reference,rust]) db.exec("INSERT INTO excluded_players VALUES(1234,'test',1)");
    await write(banned,captured+110_000);
    assert.equal(rust.prepare("SELECT confirmed_banned FROM player_profiles WHERE aid=1234").get().confirmed_banned,1);
    assert.equal(rust.prepare("SELECT COUNT(*) AS n FROM seasonal_player_index WHERE aid=1234").get().n,0);
    const broken=structuredClone(original);
    broken.aid=4567;
    rust.exec("CREATE TRIGGER artificial_capture_failure BEFORE INSERT ON progression_snapshots WHEN NEW.aid=4567 BEGIN SELECT RAISE(ABORT,'simulated snapshot failure'); END");
    assert.throws(()=>run(broken,captured+120_000),/simulated snapshot failure/);
    compare();
  } finally{
    rust.close();reference.close();removeClosedFixture(t, scratch);
  }
});

test("native stored Seasonal reader matches legacy and current portrait projections",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary)return t.skip("full Rust executable required");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp}=await import("node:fs/promises");
  const {existsSync}=await import("node:fs");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-stored-profile-")),path=join(dir,"progression.db");
  const db=new DatabaseSync(path),store=createSqliteSeasonalStore(db);
  const payload=await fixture(), active="season-2026-01", archive="archive-cycle";
  const at=payload.profile.updated+1234,options={enabled:true,confirmedContract:"game_mode",cycleId:active,
    seasonStartsAt:1_783_000_000_000,seasonEndsAt:1_784_000_000_000};
  const run=(cycle,aid=payload.aid,file=path)=>JSON.parse(execFileSync(binary,["read-seasonal-profile",file,cycle,String(aid)],{
     timeout:8000,encoding:"utf8",env:{...process.env,PATH:""},
  }));
  const safeVersion=()=>db.prepare("PRAGMA data_version").get().data_version;
  const compare=async(cycle,aid=payload.aid)=>{
    const before=safeVersion();
    const expected=await store.getProfile({mode:"seasonal",cycleId:cycle,aid});
    assert.deepEqual(run(cycle,aid),expected);
    assert.equal(safeVersion(),before);
  };
  try{
    for(const cycleId of [active,archive]) upsertSqliteSeasonCycle(db,{
      mode:"seasonal",cycleId,startsAt:options.seasonStartsAt,endsAt:options.seasonEndsAt,enabled:true,upstreamContract:"game_mode",
    });
    assert.equal(run(active),null);
    const raw=structuredClone(payload);
    raw.profile.info.side="Usec";
    raw.profile.skills.Mastering=[{Id:"mk",Progress:25}];
    const v=validateSeasonalProfile(raw,options);
    assert.equal(v.ok,true);
    await store.upsertProfile(v.profile,at);
    await compare(active); // current fields only before the first matching snapshot
    await store.captureSnapshot(v.profile,at);
    await compare(active); // native writer-compatible "unlockedAt" and skills/mastery
    const partial = { ...v.profile, aid: 12345, pvpStatsVersion: 0,
      counters: { ...v.profile.counters, pmcDeaths: 5, pmcKilledPmc: null, killedPmc: 0 },
      seasonalStats: { ...v.profile.seasonalStats, pmcKdRatio: null } };
    await store.upsertProfile(partial,at);
    await store.captureSnapshot(partial,at);
    await compare(active,partial.aid);
    assert.equal(run(active,partial.aid).seasonalStats.pmcKdRatio,null);
    const archiveProfile={...v.profile,cycleId:archive,nickname:"archive only"};
    await store.upsertProfile(archiveProfile,at);
    await store.captureSnapshot(archiveProfile,at);
    await compare(archive);
    const rewrite=db.prepare("UPDATE progression_snapshots SET achievements=?,common_skills=?,weapon_mastery=?,total_raids=12,survived=7,deaths=5,run_through=NULL,achv_count=NULL,prestige=0 WHERE mode='seasonal' AND cycle_id=?");
    rewrite.run(JSON.stringify(["6842c27a38482d35ac0bd847","old","old",{id:"old",unlockedAt:"1783500000000"}]),
      JSON.stringify([{Id:"Skill",Progress:0,More:{v:1}}]),JSON.stringify([{id:"one",progress:"10.5"},{invalid:true}]),active);
    db.prepare("UPDATE player_profiles SET linked_pvp_achievements=?,linked_pvp_profile_updated_at=?,linked_pvp_achievement_count=NULL,confirmed_banned=1 WHERE cycle_id=?").run('["a",1,"b"]',at,active);
    await compare(active);
    await compare(archive);
    rewrite.run("{broken","[3]","not-json",active);
    await compare(active);
    db.prepare("UPDATE player_profiles SET profile_updated_at=profile_updated_at+1000 WHERE cycle_id=?").run(active);
    await compare(active);
    await compare(active,9090);
    const unavailable=join(dir,"missing.db");
    assert.throws(()=>run(active,payload.aid,unavailable),/Seasonal stored profile read failed/);
    assert.equal(existsSync(unavailable),false);
  }finally{db.close();removeClosedFixture(t, dir);}
});

test("Rust renders the stored Seasonal portrait and comparison metrics exactly like the view layer",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary)return t.skip("full Rust executable required");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join,resolve}=await import("node:path");
  const {pathToFileURL}=await import("node:url");
  const {registerHooks}=await import("node:module");
  const handle=registerHooks({resolve(specifier,context,next){
    if(specifier.startsWith("@/"))return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
    return next(specifier,context);
  }});
  const {buildSeasonalProfileViewModel}=await import("../lib/player-profile-view.ts");
  const {upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {DatabaseSync}=await import("node:sqlite");
  const dir=await mkdtemp(join(tmpdir(),"native-render-seasonal-")),file=join(dir,"progression.db");
  const db=new DatabaseSync(file),store=createSqliteSeasonalStore(db);
  const payload=await fixture(), cycle=cycleDependencies.loadCycle();
  const at=payload.profile.updated+1000;
  const run=(aid=payload.aid)=>JSON.parse(execFileSync(binary,["render-seasonal-profile",file,cycle.cycleId,String(aid)],{
    timeout:8000,encoding:"utf8",env:{...process.env,PATH:""},
  }));
  const oracle=async(aid=payload.aid)=>{
    const profile=await store.getProfile({mode:"seasonal",cycleId:cycle.cycleId,aid});
    if(!profile){assert.equal(run(aid),null);return;}
    assert.deepEqual(run(aid),{comparisonStats:buildSeasonalComparisonStats(profile),viewModel:buildSeasonalProfileViewModel({profile},null)});
  };
  try{
    upsertSqliteSeasonCycle(db,cycle);
    await oracle();
    payload.profile.skills.Mastering=[{Id:"m4",Progress:450}];
    payload.profile.skills.Common.push({Id:"Strength",Progress:0,LastAccess:1_783_490_000,PointsEarnedDuringSession:0},
      {id:"Alt",progress:5,lastAccess:1_783_490_010,pointsEarnedDuringSession:7},
      {Id:"Invalid",Progress:"5",LastAccess:null});
    const checked=cycleDependencies.validatePayload(payload,cycle);
    assert.equal(checked.ok,true);
    await store.upsertProfile(checked.profile,at);
    await oracle();
    await store.captureSnapshot(checked.profile,at);
    await oracle();
    db.prepare("UPDATE progression_snapshots SET deaths=NULL,total_kills=NULL,run_through=NULL,achievements='[]' WHERE aid=?").run(payload.aid);
    db.prepare("UPDATE player_profiles SET pvp_stats_version=0,pmc_killed_pmc=NULL WHERE aid=?").run(payload.aid);
    await oracle();
    db.prepare("UPDATE player_profiles SET profile_updated_at=profile_updated_at+1,pmc_deaths=0,pmc_raids=0 WHERE aid=?").run(payload.aid);
    await oracle();
    await oracle(4050);
  }finally{
    handle.deregister();db.close();removeClosedFixture(t, dir);
  }
});

test("native enriched Seasonal portrait uses only validated local references and published sample counts",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary)return t.skip("full Rust executable required");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp,writeFile}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-enrich-")),file=join(dir,"progression.db");
  const db=new DatabaseSync(file),store=createSqliteSeasonalStore(db);
  const payload=await fixture(),cycle=cycleDependencies.loadCycle();
  const now=payload.profile.updated+1000, path=join(dir,"achievements-seasonal.json"), mastery=join(dir,"weapon-mastery.json");
  const run=()=>JSON.parse(execFileSync(binary,["render-seasonal-enriched",file,dir,cycle.cycleId,String(payload.aid)],{
    timeout:8000,encoding:"utf8",env:{...process.env,PATH:""},
  }));
  const baseline=(eligibleN,rows)=>JSON.stringify({version:1,metrics:{},riskBaselines:[],
    achievementBaseline:{eligibleN,achievements:rows}});
  const entries=[
    {id:"first_raid",name:"First",nameEn:"First EN",nameRu:"Первый",descriptionEn:"first desc",descriptionRu:"первый",
      imageUrl:"https://assets.tarkov.dev/first.png",side:"Any",rarity:"rare",playersCompletedPercent:12,adjustedPlayersCompletedPercent:0},
    {id:"unsafe",name:"Second",nameEn:"Second EN",nameRu:null,descriptionEn:null,descriptionRu:null,
      imageUrl:"https://unrelated.invalid/bad.png",side:"Any",rarity:"legendary",playersCompletedPercent:40,adjustedPlayersCompletedPercent:38},
  ];
  try {
    upsertSqliteSeasonCycle(db,cycle);
    assert.equal(run(),null);
    payload.profile.achievements={first_raid:1_783_495_000,unsafe:1_783_496_000};
    payload.profile.skills.Mastering=[{Id:"one",Progress:33},{Id:"unknown",Progress:8}];
    const validated=cycleDependencies.validatePayload(payload,cycle);
    assert.equal(validated.ok,true);
    await store.upsertProfile(validated.profile,now);
    await store.captureSnapshot(validated.profile,now);
    const without=run();
    assert.equal(without.viewModel.seasonalAchievements[0].name,"first_raid");
    assert.equal(without.viewModel.seasonalAchievements[0].percentage,null);
    assert.deepEqual(without.viewModel.mastering.items,[]);
    await writeFile(path,JSON.stringify({version:2,mode:"seasonal",cycleId:cycle.cycleId,savedAt:now,entries}));
    await writeFile(mastery,JSON.stringify({version:1,savedAt:now,entries:[{id:"One",weapons:["m4"],level2:11,level3:33}]}));
    db.prepare("INSERT INTO progression_population_generations VALUES('seasonal',?,1,?,?)").run(cycle.cycleId,now,
      baseline(50,[{id:"first_raid",owners:10,samplePct:20},{id:"unsafe",owners:25,samplePct:50}]));
    db.prepare("INSERT INTO progression_population_current VALUES('seasonal',?,1,?)").run(cycle.cycleId,now);
    const first=run();
    const items=first.viewModel.seasonalAchievements;
    assert.deepEqual(first.comparisonStats,without.comparisonStats);
    assert.deepEqual(items,first.viewModel.skills.achievements);
    assert.deepEqual(items,first.viewModel.achievements.items);
    assert.deepEqual(first.viewModel.mastering.items,[{id:"one",progress:33,weapon:"One",level:3}]);
    assert.deepEqual(items.map(x=>[x.id,x.name,x.nameRu,x.description,x.imageUrl,x.owners,x.eligibleN,x.percentage,x.officialPercentage]),[
      ["first_raid","First EN","Первый","first desc","https://assets.tarkov.dev/first.png",10,50,20,0],
      ["unsafe","Second EN",null,null,null,25,50,50,38],
    ]);
    db.prepare("UPDATE progression_population_generations SET payload=?").run(baseline(20,[{id:"first_raid",owners:10,samplePct:50}]));
    const small=run().viewModel.seasonalAchievements[0];
    assert.equal(small.owners,10);
    assert.equal(small.eligibleN,20);
    assert.equal(small.percentage,null);
    await writeFile(path,"x".repeat(2*1024*1024+1));
    await writeFile(mastery,JSON.stringify({version:1,savedAt:now,entries:[{id:"One",weapons:["x"],level2:12,level3:5}]}));
    const invalid=run().viewModel;
    assert.equal(invalid.seasonalAchievements[0].name,"first_raid");
    assert.equal(invalid.seasonalAchievements[0].officialPercentage,null);
    assert.deepEqual(invalid.mastering.items,[]);
  }finally{db.close();removeClosedFixture(t, dir);}
});
