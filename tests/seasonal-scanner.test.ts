/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- node:sqlite types are not present in the project's Node 20 type package.
import assert from "node:assert/strict";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { DatabaseSync } from "node:sqlite";

import { createSqliteSeasonalStore } from "../lib/seasonal/storage.ts";
import {
  SEASONAL_PANEL_BUILD_WINDOW_MS,
  allocateSeasonalPanelForAge,
  createSqliteScannerLifecycle,
  seasonalCandidateOrderParameters,
} from "../lib/seasonal/scanner.ts";

const minute = 60_000;

// Preserve the independent exact-integer cursor oracle for the native comparison.
function seasonalCandidateOrderKey(cycleId: string, aid: number): number {
  const { multiplier, offset } = seasonalCandidateOrderParameters(cycleId);
  return Number((BigInt(aid) * BigInt(multiplier) + BigInt(offset)) & 2147483647n);
}

test("claims by priority inside one mode/cycle scope", async () => {
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const base = { mode: "seasonal", cycleId: "cycle-a", kind: "profile", now: 1_000 } as const;
  await store.enqueueTask({ ...base, aid: 4, priority: 4 });
  await store.enqueueTask({ ...base, aid: 2, priority: 2 });
  await store.enqueueTask({ ...base, aid: 1, priority: 1 });
  await store.enqueueTask({ ...base, cycleId: "cycle-b", aid: 99, priority: 1 });

  const claimed = await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "operator", owner: "scanner-a", limit: 3, now: 1_000,
  });

  assert.deepEqual(claimed.map((task) => task.aid), [1, 2, 4]);
  assert.ok(claimed.every((task) => task.cycleId === "cycle-a"));
  assert.ok(claimed.every((task) => task.leasedUntil === 1_000 + 5 * minute));
});

test("does not double-claim a live lease and reclaims it after five minutes", async () => {
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  await store.enqueueTask({
    mode: "seasonal", cycleId: "cycle-a", aid: 42, kind: "profile", priority: 1, now: 10_000,
  });

  const first = await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "helper", owner: "helper-a", limit: 1, now: 10_000,
  });
  assert.equal(first.length, 1);
  assert.equal((await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "operator", owner: "operator-a", limit: 1,
    now: 10_000 + 5 * minute - 1,
  })).length, 0);

  const reclaimed = await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "operator", owner: "operator-a", limit: 1,
    now: 10_000 + 5 * minute,
  });
  assert.equal(reclaimed[0].leaseOwner, "operator-a");
  assert.equal(reclaimed[0].attempts, 2);
});

test("keeps ban checks operator-only in the common queue", async () => {
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  await store.enqueueTask({
    mode: "seasonal", cycleId: "cycle-a", aid: 7, kind: "ban_check", priority: 1, now: 5_000,
  });

  assert.equal((await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "helper", owner: "helper-a", limit: 1, now: 5_000,
  })).length, 0);
  const operatorClaim = await store.claimTasks({
    mode: "seasonal", cycleId: "cycle-a", actor: "operator", owner: "operator-a", limit: 1, now: 5_000,
  });
  assert.equal(operatorClaim[0].kind, "ban_check");
});

test("deduplicates queued work and promotes it to the highest priority", async () => {
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  const task = { mode: "seasonal", cycleId: "cycle-a", aid: 8, kind: "profile" } as const;
  await store.enqueueTask({ ...task, priority: 4, availableAt: 20_000, now: 1_000 });
  const promoted = await store.enqueueTask({ ...task, priority: 2, availableAt: 10_000, now: 2_000 });

  assert.equal(promoted.priority, 2);
  assert.equal(promoted.availableAt, 10_000);
});

test("rejects non-Seasonal tasks from the longitudinal queue", async () => {
  const store = createSqliteSeasonalStore(new DatabaseSync(":memory:"));
  await assert.rejects(() => store.enqueueTask({
    mode: "regular", cycleId: "persistent", aid: 1,
    kind: "profile", priority: 1,
  }), /seasonal queue/);
});

test("allocates 2,000 panel seats across all eight lifetime bands", () => {
  const allocation = allocateSeasonalPanelForAge(Array(8).fill(1_000), SEASONAL_PANEL_BUILD_WINDOW_MS);
  assert.deepEqual(allocation, Array(8).fill(250));
  assert.equal(allocation.reduce((sum, value) => sum + value, 0), 2_000);
});

test("redistributes unavailable minimum seats without exceeding population", () => {
  const population = [50, 1_000, 1_000, 1_000, 1_000, 1_000, 1_000, 1_000];
  const allocation = allocateSeasonalPanelForAge(population, SEASONAL_PANEL_BUILD_WINDOW_MS);
  assert.equal(allocation[0], 50);
  assert.ok(allocation.slice(1).every((value) => value >= 150));
  assert.ok(allocation.every((value, index) => value <= population[index]));
  assert.equal(allocation.reduce((sum, value) => sum + value, 0), 2_000);
});

test("reserves unavailable minimum seats until the 72-hour panel deadline", () => {
  const population = [50, 1_000, 1_000, 1_000, 1_000, 1_000, 1_000, 1_000];
  const before = allocateSeasonalPanelForAge(population, 72 * 60 * minute - 1);
  const after = allocateSeasonalPanelForAge(population, 72 * 60 * minute);
  assert.equal(before.reduce((sum, value) => sum + value, 0), 1_900);
  assert.equal(after.reduce((sum, value) => sum + value, 0), 2_000);
});

test("uses a stable cycle-specific order when the public index has no activity fields", () => {
  const first = [11, 12, 13, 14].map((aid) => [aid, seasonalCandidateOrderKey("cycle-a", aid)]);
  const repeat = [11, 12, 13, 14].map((aid) => [aid, seasonalCandidateOrderKey("cycle-a", aid)]);
  const other = [11, 12, 13, 14].map((aid) => [aid, seasonalCandidateOrderKey("cycle-b", aid)]);
  assert.deepEqual(first, repeat);
  assert.notDeepEqual(first, other);
  assert.equal(new Set(first.map((entry) => entry[1])).size, first.length);
});

test("capture lifecycle builds the panel and unlocks community progression after two changed intervals", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  const lifecycle = createSqliteScannerLifecycle(db);
  const cycle = { mode: "seasonal", cycleId: "c1", startsAt: 1_000, endsAt: null,
    enabled: true, upstreamContract: "game_mode" } as const;
  const baseline = { mode: "seasonal", cycleId: "c1", aid: 7, nickname: "P",
    profileUpdatedAt: 2_000, lastAccessAt: 2_000, lifetimePvpHours: null,
    counters: { experience: 10, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1,
      pmcDeaths: 0, pmcKills: 1, killedPmc: 1 } } as const;
  await store.upsertProfile(baseline, 2_000);
  const first = await store.captureSnapshot(baseline, 2_000);
  lifecycle.recordCapture(cycle, baseline, first, 125, 2_000);
  lifecycle.enqueueAfterProfileOpen(cycle, baseline.aid, 2_000);
  const firstRow = { ...db.prepare(`SELECT lifetime_pvp_hours, progression_eligible, snapshot_count
    FROM player_profiles WHERE mode = 'seasonal' AND cycle_id = 'c1' AND aid = 7`).get() };
  assert.deepEqual(firstRow, { lifetime_pvp_hours: 125, progression_eligible: 0, snapshot_count: 1 });
  assert.equal(db.prepare("SELECT priority FROM scan_tasks WHERE aid = 7 AND kind = 'profile'").get().priority, 3);
  assert.equal(db.prepare("SELECT lifetime_band FROM scan_members WHERE aid = 7").get().lifetime_band, 2);

  const unchanged = { ...baseline, profileUpdatedAt: 3_000 };
  await store.upsertProfile(unchanged, 3_000);
  const duplicateCounters = await store.captureSnapshot(unchanged, 3_000);
  lifecycle.recordCapture(cycle, unchanged, duplicateCounters, 999, 3_000);
  assert.equal(db.prepare(`SELECT progression_eligible FROM player_profiles
    WHERE mode = 'seasonal' AND cycle_id = 'c1' AND aid = 7`).get().progression_eligible, 0);

  const progressed = { ...baseline, profileUpdatedAt: 4_000,
    counters: { ...baseline.counters, experience: 20, pmcRaids: 2 } };
  await store.upsertProfile(progressed, 4_000);
  const second = await store.captureSnapshot(progressed, 4_000);
  lifecycle.recordCapture(cycle, progressed, second, 999, 4_000);
  const secondRow = { ...db.prepare(`SELECT lifetime_pvp_hours, progression_eligible, snapshot_count
    FROM player_profiles WHERE mode = 'seasonal' AND cycle_id = 'c1' AND aid = 7`).get() };
  assert.deepEqual(secondRow, { lifetime_pvp_hours: 125, progression_eligible: 0, snapshot_count: 3 });

  const progressedAgain = { ...progressed, profileUpdatedAt: 5_000,
    counters: { ...progressed.counters, experience: 30, pmcRaids: 3 } };
  await store.upsertProfile(progressedAgain, 5_000);
  const third = await store.captureSnapshot(progressedAgain, 5_000);
  lifecycle.recordCapture(cycle, progressedAgain, third, 999, 5_000);
  const thirdRow = { ...db.prepare(`SELECT lifetime_pvp_hours, progression_eligible, snapshot_count
    FROM player_profiles WHERE mode = 'seasonal' AND cycle_id = 'c1' AND aid = 7`).get() };
  assert.deepEqual(thirdRow, { lifetime_pvp_hours: 125, progression_eligible: 1, snapshot_count: 4 });
});

test("daily Seasonal requeue assigns the four lifecycle priorities once per Moscow date", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  const lifecycle = createSqliteScannerLifecycle(db);
  const start = Date.parse("2026-01-01T00:00:00+03:00");
  const cycle = { mode: "seasonal", cycleId: "c1", startsAt: start, endsAt: null,
    enabled: true, upstreamContract: "game_mode" } as const;
  const make = async (aid: number, snapshots: number) => {
    let profile = { mode: "seasonal" as const, cycleId: "c1", aid, nickname: `P${aid}`,
      profileUpdatedAt: start + aid, lastAccessAt: start + aid, lifetimePvpHours: 100,
      counters: { experience: aid, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1,
        pmcDeaths: 0, pmcKills: 1, killedPmc: 1 } };
    await store.upsertProfile(profile, start);
    await store.captureSnapshot(profile, start);
    if (snapshots === 2) {
      profile = { ...profile, profileUpdatedAt: start + 10_000 + aid,
        counters: { ...profile.counters, experience: aid + 10 } };
      await store.upsertProfile(profile, start);
      await store.captureSnapshot(profile, start);
    }
  };
  await make(1, 1);
  await make(2, 2);
  await make(3, 1);
  db.prepare(`INSERT INTO scan_members (mode, cycle_id, aid, lifetime_band, joined_at, active)
    VALUES ('seasonal', 'c1', 1, 2, ?, 1)`).run(start);
  lifecycle.recordCandidate({ cycleId: "c1", aid: 4, nickname: "P4", trustedHours: 100, now: start });
  db.prepare("DELETE FROM scan_tasks").run();
  const nextDay = start + 86_400_000;
  assert.equal(lifecycle.requeueDaily(cycle, nextDay), true);
  assert.deepEqual(db.prepare("SELECT aid, priority FROM scan_tasks ORDER BY priority, aid").all().map((row) => ({ ...row })), [
    { aid: 1, priority: 1 }, { aid: 2, priority: 2 }, { aid: 3, priority: 3 }, { aid: 4, priority: 4 },
  ]);
  assert.equal(lifecycle.requeueDaily(cycle, nextDay + 1_000), false);
});

test("linked PvP fixes hours once and only then releases the Seasonal follow-up", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  const lifecycle = createSqliteScannerLifecycle(db);
  const cycle = { mode: "seasonal", cycleId: "c1", startsAt: 1_000, endsAt: null,
    enabled: true, upstreamContract: "game_mode" } as const;
  const profile = { mode: "seasonal" as const, cycleId: "c1", aid: 9, nickname: "P9",
    profileUpdatedAt: 2_000, lastAccessAt: 2_000, lifetimePvpHours: null,
    counters: { experience: 10, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1,
      pmcDeaths: 0, pmcKills: 1, killedPmc: 1 } };
  await store.upsertProfile(profile, 2_000);
  await store.captureSnapshot(profile, 2_000);
  lifecycle.recordCandidate({ cycleId: "c1", aid: 9, nickname: "P9", trustedHours: null, now: 2_000 });
  const linked = db.prepare("SELECT id FROM scan_tasks WHERE aid = 9 AND kind = 'linked_pvp'").get();
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_tasks WHERE aid = 9 AND kind = 'profile'").get().n, 0);
  lifecycle.recordLinkedPvp(cycle, 9, 250, 3_000);
  lifecycle.recordLinkedPvp(cycle, 9, 999, 4_000);
  db.prepare("UPDATE scan_tasks SET state = 'completed' WHERE id = ?").run(linked.id);
  lifecycle.finalizeTask(cycle, linked.id, 4_000);
  assert.equal(db.prepare("SELECT lifetime_pvp_hours FROM player_profiles WHERE aid = 9").get().lifetime_pvp_hours, 250);
  assert.deepEqual({ ...db.prepare("SELECT kind, priority FROM scan_tasks WHERE aid = 9 AND kind = 'profile'").get() },
    { kind: "profile", priority: 3 });
});

test("an unchanged profile follow-up is not immediately requeued", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createSqliteSeasonalStore(db);
  const lifecycle = createSqliteScannerLifecycle(db);
  const cycle = { mode: "seasonal", cycleId: "c1", startsAt: 1_000, endsAt: null,
    enabled: true, upstreamContract: "game_mode" } as const;
  const baseline = { mode: "seasonal" as const, cycleId: "c1", aid: 10, nickname: "P10",
    profileUpdatedAt: 2_000, lastAccessAt: 2_000, lifetimePvpHours: 100,
    counters: { experience: 10, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1,
      pmcDeaths: 0, pmcKills: 1, killedPmc: 1 } };
  await store.upsertProfile(baseline, 2_000);
  await store.captureSnapshot(baseline, 2_000);
  await store.enqueueTask({ mode: "seasonal", cycleId: "c1", aid: 10, kind: "profile", priority: 3,
    previousProfileUpdatedAt: 2_000, now: 3_000 });
  const task = db.prepare("SELECT id FROM scan_tasks WHERE aid = 10 AND kind = 'profile'").get();
  db.prepare("UPDATE scan_tasks SET state = 'completed' WHERE id = ?").run(task.id);
  lifecycle.finalizeTask(cycle, task.id, 3_000);
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE id = ?").get(task.id).state, "completed");
});

test("native Seasonal post-capture lifecycle preserves cohort members and trusted hours", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary) return t.skip("RUST_BACKEND_TEST_BINARY not provided");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-lifecycle-"));
  const playersFile=join(dir,"players.db"), path=join(dir,"history.db");
  const native=new DatabaseSync(path), reference=new DatabaseSync(":memory:"), players=new DatabaseSync(playersFile);
  createSqliteSeasonalStore(native);
  createSqliteSeasonalStore(reference);
  const oracle=createSqliteScannerLifecycle(reference);
  const cycle={mode:"seasonal",cycleId:"paired-cycle",startsAt:1_783_000_000_000,endsAt:null,enabled:true,upstreamContract:"direct_profile"};
  const cycleName=cycle.cycleId;
  const profile={aid:9000,nickname:"target"};
  const run=(aid,inserted,at)=>JSON.parse(execFileSync(binary,[
    "record-seasonal-capture",path,playersFile,cycleName,String(aid),inserted?"inserted":"duplicate",String(at),
  ],{encoding:"utf8",timeout:8000,env:{...process.env,PATH:""}}));
  const compare=()=>{
    for(const table of ["scan_candidates","scan_cohorts","scan_members","player_profiles","progression_personal_revisions"]){
      assert.deepEqual(native.prepare("SELECT * FROM "+table+" ORDER BY rowid").all(),
        reference.prepare("SELECT * FROM "+table+" ORDER BY rowid").all(),table);
    }
  };
  try{
    players.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); INSERT INTO players VALUES(9000,30),(9001,5500),(9002,55); INSERT INTO excluded_players VALUES(9001)");
    for(const board of [native,reference]){
      upsertSqliteSeasonCycle(board,cycle);
      board.exec("BEGIN IMMEDIATE");
      const insert=board.prepare("INSERT INTO player_profiles (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at) VALUES ('seasonal',?,?,?,1,1,?,0,0,0,0,0,0,0,?,1)");
      for(let aid=1;aid<=2800;aid+=1) insert.run(cycleName,aid,"p"+aid,aid<=1000?10:aid<=2200?80:900,aid);
      insert.run(cycleName,9000,"target",null,0);
      insert.run(cycleName,9001,"ban",null,0);
      insert.run(cycleName,9002,"failed",null,0);
      board.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE aid=9001");
      board.exec("COMMIT");
      const interval=board.prepare("INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc) VALUES('seasonal',?,9000,?,?,1,'2026-07-01',1,'valid',5,1,0,0,0,0,0)");
      interval.run(cycleName,1,2);
      interval.run(cycleName,2,3);
    }
    const early=cycle.startsAt+minute;
    const inserted=run(9000,true,early);
    oracle.recordCapture(cycle,profile,{inserted:true},30,early);
    assert.equal(inserted.eligible,true);
    assert.deepEqual(inserted.targetSeats,allocateSeasonalPanelForAge([1001,1200,0,0,600,0,0,0],minute));
    compare();
    const late=early+72*60*minute;
    const dupe=run(9000,false,late);
    oracle.recordCapture(cycle,profile,{inserted:false},30,late);
    assert.equal(dupe.targetSeats.reduce((a,b)=>a+b,0),2000);
    compare();
    run(9001,true,late+1);
    oracle.recordCapture(cycle,{aid:9001,nickname:"ban"},{inserted:true},null,late+1);
    assert.equal(native.prepare("SELECT lifetime_pvp_hours FROM scan_candidates WHERE aid=9001").get().lifetime_pvp_hours,null);
    compare();
    native.exec("CREATE TRIGGER simulated_lifecycle_failure BEFORE UPDATE ON player_profiles WHEN NEW.aid=9002 BEGIN SELECT RAISE(ABORT,'test lifecycle rollback'); END");
    assert.throws(()=>run(9002,true,late+2),/test lifecycle rollback/);
    compare();
    assert.throws(()=>run(9010,true,late+3),/Query returned no rows/);
    compare();
  } finally {
    players.close();native.close();reference.close();
    removeClosedFixture(t, dir);
  }
});

test("native scanner prep matches daily priorities, deterministic discovery and atomic cursor advancement",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary)return t.skip("full Rust executable required");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const root=await mkdtemp(join(tmpdir(),"native-seasonal-scanner-")),path=join(root,"progression.db"),publicPath=join(root,"players.db");
  const native=new DatabaseSync(path),reference=new DatabaseSync(":memory:"),players=new DatabaseSync(publicPath);
  const nativeStore=createSqliteSeasonalStore(native),refStore=createSqliteSeasonalStore(reference);
  const now=1_783_500_000_000, cycle={mode:"seasonal",cycleId:"prep-cycle",startsAt:now-500_000,endsAt:null,enabled:true,upstreamContract:"direct_profile"};
  const key=cycle.cycleId;
  const op=createSqliteScannerLifecycle(reference);
  const run=(ts)=>JSON.parse(execFileSync(binary,["prepare-seasonal-scanner",path,publicPath,key,String(ts)],
    {timeout:8000,encoding:"utf8",env:{...process.env,PATH:""}}));
  const traces=()=>{
    for(const name of ["scan_candidates","scan_daily_requeues","scan_discovery_state","scan_members","scan_tasks"]){
      const all=db=>db.prepare("SELECT * FROM "+name+" ORDER BY rowid").all();
      assert.deepEqual(all(native),all(reference),name);
    }
  };
  try{
    players.exec("CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT NOT NULL); CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    const seed=players.prepare("INSERT INTO player_index VALUES(?,?)");
    const add=players.prepare("INSERT INTO players VALUES(?,?)");
    const seen=[];
    for(let aid=10;aid<275;aid+=1){
      const p={aid,nickname:"p"+aid,trustedHours:aid%2===0?aid:null};
      seed.run(aid,p.nickname);
      if(p.trustedHours!==null)add.run(aid,p.trustedHours);
      if(aid!==13) seen.push(p);
    }
    players.exec("INSERT INTO excluded_players VALUES(13)");
    seen.sort((a,b)=>seasonalCandidateOrderKey(key,a.aid)-seasonalCandidateOrderKey(key,b.aid)||a.aid-b.aid);
    for(const [db,store] of [[native,nativeStore],[reference,refStore]]){
      upsertSqliteSeasonCycle(db,cycle);
      for(const [aid,hours] of [[1,30],[2,null],[3,5500]]){
        await store.upsertProfile({mode:"seasonal",cycleId:key,aid,nickname:"seed"+aid,
          profileUpdatedAt:now,lastAccessAt:now,lifetimePvpHours:hours,
          counters:{experience:0,pmcRaids:0,scavRaids:0,pmcSurvived:0,pmcDeaths:0,pmcKills:0,killedPmc:0}},now);
      }
      db.prepare("INSERT INTO scan_members(mode,cycle_id,aid,joined_at) VALUES('seasonal',?,1,?)").run(key,now);
      db.prepare("UPDATE player_profiles SET confirmed_banned=1 WHERE aid=3").run();
      db.prepare("INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,available_at,created_at,updated_at) VALUES('seasonal',?,1,'profile',4,'leased','other-owner',?,?,?,?)").run(key,now+60_000,now,now,now);
    }
    const first=run(now);
    assert.deepEqual(first,{supported:true,discovered:250,dailyRequeued:true});
    op.requeueDaily(cycle,now);
    function oracle(offset,count,at){
      const page=seen.slice(offset,offset+count);
      for(const p of page)op.recordCandidate({cycleId:key,...p,now:at});
      const end=page.at(-1);
      op.advanceDiscovery(key,page.length===250?{orderKey:seasonalCandidateOrderKey(key,end.aid),aid:end.aid}:null,at);
    }
    oracle(0,250,now);
    traces();
    assert.equal(native.prepare("SELECT lease_owner FROM scan_tasks WHERE aid=1").get().lease_owner,"other-owner");
    assert.deepEqual(run(now+1),{supported:true,discovered:0,dailyRequeued:false});
    traces();
    for(const db of [native,reference]) db.exec("UPDATE scan_tasks SET state='completed' WHERE priority=4");
    native.exec("CREATE TRIGGER reject_candidate BEFORE INSERT ON scan_candidates BEGIN SELECT RAISE(ABORT,'candidate rollback'); END");
    assert.throws(()=>run(now+2),/candidate rollback/);
    traces();
    native.exec("DROP TRIGGER reject_candidate");
    assert.deepEqual(run(now+3),{supported:true,discovered:14,dailyRequeued:false});
    oracle(250,250,now+3);
    traces();
    assert.deepEqual(run(now+4),{supported:true,discovered:0,dailyRequeued:false});
    traces();
  }finally{native.close();reference.close();players.close();removeClosedFixture(t, root);}
});

test("native linked PvP enrichment matches Seasonal versioning and never changes combat history",async(t)=>{
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary)return t.skip("full Rust executable required");
  const {execFileSync}=await import("node:child_process");
  const {mkdtemp,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const root=await mkdtemp(join(tmpdir(),"native-linked-pvp-")),path=join(root,"progression.db"),publicPath=join(root,"players.db");
  const native=new DatabaseSync(path),reference=new DatabaseSync(":memory:"),players=new DatabaseSync(publicPath);
  const nativeStore=createSqliteSeasonalStore(native),refStore=createSqliteSeasonalStore(reference);
  const at=1_783_500_000_000, cycle={mode:"seasonal",cycleId:"linked-fixture",startsAt:at-86_400_000,endsAt:null,enabled:true,upstreamContract:"direct_profile"};
  const ref=createSqliteScannerLifecycle(reference), aid=5100;
  const run=(account,now)=>JSON.parse(execFileSync(binary,["associate-seasonal-pvp",path,publicPath,cycle.cycleId,String(account),String(now)],{
    timeout:8000,encoding:"utf8",env:{...process.env,PATH:""},
  }));
  function compare(){
    for(const table of ["player_profiles","scan_candidates","scan_cohorts","scan_members","progression_snapshots","progression_personal_revisions"]){
      assert.deepEqual(native.prepare("SELECT * FROM "+table+" ORDER BY rowid").all(),reference.prepare("SELECT * FROM "+table+" ORDER BY rowid").all(),table);
    }
  }
  try{
    players.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT,profile_updated_at INTEGER); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    const set=players.prepare("INSERT OR REPLACE INTO players VALUES(?,?,?,?)");
    for(const [db,store] of [[native,nativeStore],[reference,refStore]]){
      for(const key of [cycle.cycleId,"other-cycle"]){
        upsertSqliteSeasonCycle(db,{...cycle,cycleId:key});
        const p={mode:"seasonal",cycleId:key,aid,nickname:"participant",profileUpdatedAt:at,lastAccessAt:at,lifetimePvpHours:null,
          counters:{experience:1234,pmcRaids:11,scavRaids:2,pmcSurvived:3,pmcDeaths:8,pmcKills:4,killedPmc:1}};
        await store.upsertProfile(p,at);
        await store.captureSnapshot(p,at);
      }
    }
    const update=(account,hours,ids,version,now,expected)=>{
      set.run(account,hours,JSON.stringify(ids),version);
      const got=run(account,now);
      assert.deepEqual(got,{found:true,linked:expected,profileUpdatedAt:version});
      ref.recordLinkedPvp(cycle,account,{hours,achievementIds:ids.filter(x=>typeof x==="string"),profileUpdatedAt:version},now);
      compare();
    };
    update(aid,20,["a","a","b",34],null,at,true);
    update(aid,44,["too-old"],null,at+1,false);
    update(aid,200,["new"],at+1000,at+2,true);
    update(aid,300,["stale"],at+999,at+3,false);
    update(aid,201,["new","edited"],at+1000,at+4,true);
    update(5101,88,[],at+2000,at+5,false);
    assert.deepEqual(run(5000,at+6),{found:false,linked:false});
    players.exec("INSERT INTO excluded_players VALUES(5100)");
    assert.deepEqual(run(aid,at+7),{found:false,linked:false});
    players.exec("DELETE FROM excluded_players");
    set.run(aid,333,"{broken",at+3000);
    assert.throws(()=>run(aid,at+8),/Seasonal linked PvP write failed/);
    compare();
    assert.equal(native.prepare("SELECT experience FROM player_profiles WHERE cycle_id=?").get(cycle.cycleId).experience,1234);
    assert.equal(native.prepare("SELECT lifetime_pvp_hours FROM player_profiles WHERE cycle_id='other-cycle'").get().lifetime_pvp_hours,null);
  }finally{native.close();reference.close();players.close();removeClosedFixture(t, root);}
});
