import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { materializePersistentProgression } from "../lib/regular-progression.ts";
import { upsertSqliteSeasonCycle } from "../lib/seasonal/storage.ts";

const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
const exec=promisify(execFile);
const CLI="materialize-progression-due",day=86_400_000;
const ready=(file,settings={})=>exec(rustBackendBinary(),[
  CLI,file,
],{env:{PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:"season-1",SEASONAL_STARTS_AT:"2020-01-01",
  SEASONAL_UPSTREAM_CONTRACT:"direct_profile",...settings},encoding:"utf8",timeout:40_000}).then(({stdout})=>JSON.parse(stdout));
const latest=(db,mode)=>db.prepare("SELECT c.generation,c.generated_at,g.payload FROM progression_population_current c "+
  "JOIN progression_population_generations g USING(mode,cycle_id,generation) WHERE c.mode=?").get(mode);

test("due progression runs native normalization, aggregate refresh and saved population publication", {timeout:90_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-progression-due-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"profiles.db"),db=new DatabaseSync(file);
  try{
    createSqliteProgressionStore(db);
    await assert.rejects(ready(file),/configured Seasonal cycle must first be enabled/);
    const ts=Date.parse("2026-02-01T20:59:00Z");
    upsertSqliteSeasonCycle(db,{cycleId:"season-1",startsAt:Date.parse("2020-01-01"),endsAt:null,enabled:true,upstreamContract:"direct_profile"});
    upsertSqliteSeasonCycle(db,{cycleId:"disabled",startsAt:ts-day,endsAt:null,enabled:false,upstreamContract:"direct_profile"});
    const put=db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,"+
      "captured_at,local_date,series_id,nickname,stats_json) VALUES(?,'persistent',?,?,?,?,'legacy',99,?,?)");
    for(const mode of ["regular","pve"]){
      for(let aid=1;aid<=30;aid++){
        for(let i=0;i<5;i++){
          const date=ts+i*day,raids=10+aid+i*4;
          const stats={nickname:"Synthetic "+aid,hoursPlayed:100+raids/3,experience:1000+raids*100,pmcRaids:raids,
            scavRaids:3,pmcSurvived:raids/2,pmcDeaths:raids/2,pmcKills:raids*2,killedPmc:raids};
          put.run(mode,aid,date,date,date+100,stats.nickname,JSON.stringify(stats));
        }
        if(mode==="pve")materializePersistentProgression(db,mode,aid,{refreshAggregates:false});
      }
    }
    const first=await ready(file);
    assert.deepEqual(first.scopes.map(item=>[item.mode,item.cycleId,item.status]),
      [["regular","persistent","published"],["pve","persistent","published"],["seasonal","season-1","published"]]);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_normalizations WHERE mode='regular'").get().n,30);
    assert.ok(db.prepare("SELECT COUNT(*) AS n FROM daily_aggregates WHERE mode='regular'").get().n>0);
    for(const mode of ["regular","pve","seasonal"])assert.ok(JSON.parse(latest(db,mode).payload).average);
    assert.ok((await ready(file)).scopes.every(scope=>scope.status==="skipped"));
    db.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode='regular'").run(Date.now()-7*60*60_000);
    const previous=latest(db,"regular"),savedPve=latest(db,"pve");
    db.exec("CREATE TRIGGER broken_population BEFORE INSERT ON progression_population_generations WHEN NEW.mode='regular' "+
      "BEGIN SELECT RAISE(ABORT,'population interrupted'); END;");
    await assert.rejects(ready(file),error=>error.code===1&&JSON.parse(error.stdout).scopes[0].phase==="publication");
    assert.deepEqual(latest(db,"regular"),previous);
    assert.deepEqual(latest(db,"pve"),savedPve);
    db.exec("DROP TRIGGER broken_population;");
    const recovered=await ready(file);
    assert.deepEqual(recovered.scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.deepEqual(latest(db,"pve"),savedPve);

    const expire = db.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode=?");
    expire.run(Date.now()-7*60*60_000,"regular");
    expire.run(Date.now()-7*60*60_000,"pve");
    const retained = latest(db,"regular"), beforePve = latest(db,"pve");
    const regularAggregates = () => db.prepare("SELECT * FROM daily_aggregates WHERE mode='regular' ORDER BY cycle_id,local_date,kind,dimension,bucket_min").all();
    const regularGenerations = () => db.prepare("SELECT * FROM progression_population_generations WHERE mode='regular' ORDER BY cycle_id,generation").all();
    const beforeAggregates = regularAggregates(), beforeGenerations = regularGenerations();
    assert.ok(beforeAggregates.length>0);
    // Force a zero-row CAS result on a valid existing generation without depending
    // on scheduling two SQLite writers at a particular instant.
    db.exec("CREATE TRIGGER supersede_aggregates BEFORE UPDATE ON progression_materializations WHEN NEW.mode='regular' " +
      "BEGIN SELECT RAISE(IGNORE); END;");
    await assert.rejects(ready(file),error=>{
      assert.equal(error.code,75);
      assert.deepEqual(JSON.parse(error.stdout).scopes.map(({mode,cycleId,status})=>[mode,cycleId,status]),
        [["regular","persistent","aggregates_superseded"],["pve","persistent","published"],["seasonal","season-1","skipped"]]);
      return true;
    });
    assert.deepEqual(latest(db,"regular"),retained);
    assert.deepEqual(regularAggregates(),beforeAggregates);
    assert.deepEqual(regularGenerations(),beforeGenerations);
    assert.ok(latest(db,"pve").generation>beforePve.generation);
    db.exec("DROP TRIGGER supersede_aggregates;");
    const resumed=await ready(file);
    assert.deepEqual(resumed.scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.ok(latest(db,"regular").generation>retained.generation);

    expire.run(Date.now()-7*60*60_000,"regular");
    expire.run(Date.now()-7*60*60_000,"pve");
    const populationBefore=latest(db,"regular"), pveBefore=latest(db,"pve");
    const aggregateCheckpoint=() => db.prepare("SELECT generation FROM progression_materializations WHERE mode='regular' AND cycle_id='persistent'").get().generation;
    const aggregateBefore=aggregateCheckpoint();
    db.exec("CREATE TRIGGER supersede_population BEFORE UPDATE ON progression_population_current WHEN NEW.mode='regular' " +
      "BEGIN SELECT RAISE(IGNORE); END;");
    await assert.rejects(ready(file),error=>{
      assert.equal(error.code,75);
      const { scopes }=JSON.parse(error.stdout);
      assert.deepEqual(scopes.map(({mode,cycleId,status})=>[mode,cycleId,status]),
        [["regular","persistent","population_superseded"],["pve","persistent","published"],["seasonal","season-1","skipped"]]);
      assert.equal(scopes[0].publication,undefined);
      assert.equal(scopes[0].current.generation,populationBefore.generation);
      return true;
    });
    assert.ok(aggregateCheckpoint()>aggregateBefore,"the aggregate was accepted before rejecting the population promotion");
    assert.deepEqual(latest(db,"regular"),populationBefore);
    assert.ok(latest(db,"pve").generation>pveBefore.generation);
    db.exec("DROP TRIGGER supersede_population;");
    assert.deepEqual((await ready(file)).scopes.map(item=>[item.mode,item.status]),
      [["regular","published"],["pve","skipped"],["seasonal","skipped"]]);
    assert.ok(latest(db,"regular").generation>populationBefore.generation);
  }finally{db.close();}
});

test("active Seasonal collector publishes real progression and ownership without manufacturing history", {timeout: 90_000}, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "rust-active-season-"));
  const file = join(dir, "progression.db"), db = new DatabaseSync(file);
  const scope = "untar-control-s2", archive = "kord-breach-s1", catalog = "6ae4930d8814ccf1cd045e5b";
  const now = Date.now(), start = now - 7 * day, end = now + 7 * day;
  const env = {
    PATH: "", NODE_ENV:"production", PROGRESSION_SQLITE_PATH: file, SQLITE_PATH: join(dir, "players.db"),
    AVERAGE_PUBLICATION_SQLITE_PATH: join(dir, "average.db"), ADMIN_ANALYTICS_SQLITE_PATH: join(dir, "analytics.db"),
    OBSERVABILITY_SAMPLE_RATE: "0", ACHIEVEMENTS_CACHE_DIR: dir,
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: scope, SEASONAL_STARTS_AT: String(start),
    SEASONAL_ENDS_AT: String(end), SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_CATALOG_ID: catalog,
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json"
  };
  const publish = (at = now, cycle = scope, override = {}) => exec(rustBackendBinary(),
    ["materialize-progression-population", file, "seasonal", cycle, String(at), "--active-season"],
    {env: {...env, ...override}, timeout: 25_000}).then(({stdout}) => JSON.parse(stdout));
  const check=(path=file) => exec(rustBackendBinary(),
    ["materialize-progression-population",path,"seasonal",scope,String(Date.now()),"--check-current"],
    {env,timeout:5000}).then(({stdout})=>JSON.parse(stdout));
  const read = cycle => db.prepare("SELECT c.generation,c.generated_at,g.payload FROM progression_population_current c JOIN progression_population_generations g USING(mode,cycle_id,generation) WHERE c.mode='seasonal' AND c.cycle_id=?").get(cycle);
  let http;
  t.after(async () => { if (http) await http.stop(); db.close(); removeClosedFixture(t, dir); });
  createSqliteProgressionStore(db);
  for (const [id, from, until] of [[scope,start,end],[archive,start - 7 * day,start]]) {
    upsertSqliteSeasonCycle(db,{cycleId:id, startsAt:from, endsAt:until, enabled:true, upstreamContract:"direct_profile"});
  }
  db.exec("CREATE TABLE seasonal_modifier_catalogs(cycle_id TEXT PRIMARY KEY, source_id TEXT, starts_at INTEGER, ends_at INTEGER)");
  db.prepare("INSERT INTO seasonal_modifier_catalogs VALUES(?,?,?,?)").run(scope,catalog,start-1,end);
  db.prepare("INSERT INTO progression_population_generations VALUES('seasonal',?,1,1,'{}')").run(archive);
  db.prepare("INSERT INTO progression_population_current VALUES('seasonal',?,1,1)").run(archive);
  const archiveBefore = read(archive);
  const metadata = ["carried","current","legacy"].map(id => ({
    id, name:id, nameEn:id, nameRu:id, descriptionEn:id, descriptionRu:id, imageUrl:null,
    side:"pmc", rarity:"common", playersCompletedPercent:1, adjustedPlayersCompletedPercent:1
  }));
  writeFileSync(join(dir,"achievements-seasonal.json"), JSON.stringify({version:2,mode:"seasonal",savedAt:now,entries:metadata}));
  // The unscoped legacy reference belongs to Kord, not to the active UNTAR cycle.
  db.exec("CREATE TABLE seasonal_achievement_catalogs(cycle_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, generated_at INTEGER NOT NULL, entries_json TEXT NOT NULL)");
  db.prepare("INSERT INTO seasonal_achievement_catalogs VALUES(?,?,?,?)").run(scope,catalog,now,JSON.stringify(metadata.map(entry=>[entry.id,entry])));
  http = await startRustBackend(env);
  const get = async (path) => {
    const response = await fetch(http.base + path + "?mode=seasonal&cycle=" + scope, {signal:AbortSignal.timeout(12_000)});
    return {status:response.status, body:await response.json(), at:response.headers.get("x-statistics-generated-at"),stale:response.headers.get("x-statistics-stale"),retry:response.headers.get("retry-after")};
  };
  const progress = "/api/progression/average", achieves = "/api/average/achievements";
  assert.deepEqual(await check(),{valid:false});
  assert.equal((await get(progress)).status,503);
  assert.equal((await get(achieves)).status,503);
  await assert.rejects(publish(), /no eligible Seasonal progression snapshots/);
  const profile = db.prepare(`INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
    experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
    VALUES('seasonal',?,?,'synthetic',?,?,150,1000,10,0,6,4,8,2,?,?)`);
  const snap = db.prepare(`INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,
    experience,pmc_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,level,stats_json,achievements)
    VALUES('seasonal',?,?,?,?,?,'2026-12-27',?,?,?,?,?, ?,10,?,?)`);
  const insert = (aid,cycle,ach) => {
    profile.run(cycle,aid,start+day,start+day,start+day,start+day);
    return Number(snap.run(cycle,aid,start+day,start+day,start+day,1000,10,6,4,8,2,
      '{"pvpStatsKnown":true,"pmcKilledPmc":2}',ach).lastInsertRowid);
  };
  insert(3,scope,null); insert(4,scope,"not-json");
  const partial=await publish(now-1);
  assert.equal(partial.achievementEligibleN,0); assert.deepEqual(await check(),{valid:true,...partial});
  assert.equal((await get(progress)).body.population.n,2);
  assert.equal((await get(achieves)).status,503,"no known achievement lists: don't invent 0%");
  assert.equal(JSON.parse(read(scope).payload).achievementBaseline,null);
  insert(1,scope,JSON.stringify([{id:"current",unlockedAt:start},{id:"current",unlockedAt:start},
    {id:"carried",unlockedAt:start-1},"legacy"]));
  insert(2,scope,"[]");
  insert(1,archive,'["archive-only"]');
  await assert.rejects(publish(now,archive),/configured, active Seasonal cycle/);
  await assert.rejects(publish(now,scope,{SEASONAL_CATALOG_ID:"other"}), /catalog is no longer active/);
  assert.equal(read(scope).generation,partial.generation);
  const first = await publish();
  assert.deepEqual(first, {mode:"seasonal",cycleId:scope,generation:read(scope).generation,generatedAt:now,aggregateGeneration:2,achievementEligibleN:2});
  const summary = await get(progress);
  assert.equal(summary.status,200); assert.equal(summary.at,String(now)); assert.equal(summary.body.population.n,4);
  for (const part of ["cumulative","tempo","form"]) assert.deepEqual(summary.body.series[part].overall,[]);
  const got = await get(achieves);
  assert.equal(got.status,200);
  assert.equal(got.body.total,2,"known empty participates; missing/corrupt does not");
  assert.deepEqual(got.body.achievements.map(a=>[a.id,a.owners,a.samplePct]),[
    ["carried",1,50],["current",1,50],["legacy",1,50]]);
  const published = JSON.parse(read(scope).payload);
  assert.deepEqual(published.progressionPercentiles,{});
  assert.equal(published.riskBaselines.reduce((n,r)=>n+r.baseline.n,0),4);
  for (const metric of Object.values(published.metrics)) assert.equal(metric.overall.length,0);
  assert.deepEqual(Object.fromEntries(published.achievementBaseline.achievements.map(a => [a.id,[a.timestampOwners,a.unlockDayP20]])),
    {carried:[0,null], current:[1,0],legacy:[0,null]});

  // Independent AIDs, same raid band. No graph should appear by merely duplicating a single player's observations.
  const interval = db.prepare(`INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,
    local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence)
    VALUES('seasonal',?,?,?,?,?,'2026-12-27',1,'valid',?,4,0,2,2,4,1,1)`);
  db.exec("BEGIN");
  for(let aid=5;aid<125;aid++) {
    const initial=insert(aid,scope,'[]'), t2=start+2*day;
    const final=Number(snap.run(scope,aid,t2,t2,t2,1000+aid,14,8,6,12,3,
      '{"pvpStatsKnown":true,"pmcKilledPmc":3}','[]').lastInsertRowid);
    interval.run(scope,aid,initial,final,t2,aid);
  }
  // The admin exclusion table is independent of the upstream confirmed_banned flag.
  for(const aid of [2000,2001]) {
    const initial=insert(aid,scope,'["outlier"]'), t2=start+2*day;
    db.prepare("UPDATE player_profiles SET experience=1000000000 WHERE mode='seasonal' AND cycle_id=? AND aid=?").run(scope,aid);
    const final=Number(snap.run(scope,aid,t2,t2,t2,1000000000,14,8,6,12,3,
      '{"pvpStatsKnown":true,"pmcKilledPmc":3}','["outlier"]').lastInsertRowid);
    interval.run(scope,aid,initial,final,t2,999999000);
  }
  insert(2000,archive,'["archive-owner"]');
  db.prepare("INSERT INTO excluded_players(aid,reason,created_at) VALUES(2000,'admin_manual',?)").run(now);
  db.prepare("UPDATE player_profiles SET confirmed_banned=1 WHERE mode='seasonal' AND cycle_id=? AND aid=2001").run(scope);
  const oldOutlier=db.prepare("SELECT * FROM progression_snapshots WHERE mode='seasonal' AND aid=2000 AND cycle_id=?").get(archive);
  db.exec("COMMIT");
  // Legacy wrappers used the cache-fill time, which can sort after the next writer's start.
  const compat = new DatabaseSync(env.AVERAGE_PUBLICATION_SQLITE_PATH);
  const oldKey="statistics-v1:achievement-baseline:seasonal:"+scope;
  assert.equal(compat.prepare("UPDATE statistics_response_cache SET payload_json=json_remove(payload_json,'$.ownershipGeneration'),generated_at=? WHERE cache_key=?").run(now+day,oldKey).changes,1);
  compat.close();
  const second=await publish(now+1);
  assert.ok(second.generation>first.generation); assert.equal(second.aggregateGeneration,3);
  const grown=await get(progress);
  assert.equal(grown.at,String(now+1)); assert.equal(grown.body.population.n,124);
  assert.equal(grown.body.population.averages.experience,1000,"neither the banned nor the 1-billion-XP suppressed profile contributes");
  assert.equal(grown.body.population.lifetimeBandCounts.reduce((a,b)=>a+b,0),124);
  assert.equal(grown.body.series.cumulative.overall[0].n,124);
  assert.deepEqual(db.prepare("SELECT DISTINCT score_sample_n n FROM progression_intervals WHERE mode='seasonal' AND cycle_id=? AND aid<2000").all(scope).map(r=>r.n),[120]);
  assert.ok(db.prepare("SELECT * FROM daily_aggregates WHERE mode='seasonal' AND cycle_id=? AND kind IN('tempo','form')").all(scope).every(r=>r.n===120));
  for (const kind of ["tempo","form"]) assert.equal(grown.body.series[kind].overall[0].n,120,kind);
  const big=JSON.parse(read(scope).payload);
  assert.equal(big.metrics.xp_per_day.overall[0].n,120);
  assert.equal(big.metrics.xp_per_day.overall[0].value,64.5);
  assert.equal(big.riskBaselines.reduce((n,r)=>n+r.baseline.n,0),124);
  assert.equal(big.progressionPercentiles["2026-12-27"].xpPerPmcRaid[100],31);
  assert.deepEqual(db.prepare("SELECT * FROM progression_snapshots WHERE mode='seasonal' AND aid=2000 AND cycle_id=?").get(archive),oldOutlier);
  assert.equal(big.progressionPercentiles["2026-12-27"].xpPerPmcRaid.length,101);
  assert.equal(big.achievementBaseline.eligibleN,122); assert.equal(second.achievementEligibleN,122);
  assert.deepEqual(await check(),{valid:true,...second});
  const snapPayload=read(scope).payload;
  const replacePayload=db.prepare("UPDATE progression_population_generations SET payload=? WHERE mode='seasonal' AND cycle_id=? AND generation=?");
  const invalidCases=[
    "not-json",
    JSON.stringify({...big,average:{...big.average,series:{cumulative:"bad"}}}),
    JSON.stringify({...big,average:{...big.average,cycleId:archive}}),
    JSON.stringify({...big,achievementBaseline:null}),
    JSON.stringify({...big,metrics:{}}), JSON.stringify({...big,riskBaselines:[]}),
    JSON.stringify({...big,aggregateGeneration:1}),
    JSON.stringify({...big,achievementBaseline:{...big.achievementBaseline,
        achievements:[{...big.achievementBaseline.achievements[0],samplePct:42}]}}),
  ];
  for (const bad of invalidCases) {
    replacePayload.run(bad,scope,second.generation);
    assert.deepEqual(await check(),{valid:false});
  }
  replacePayload.run(snapPayload,scope,second.generation);
  assert.deepEqual(await check(),{valid:true,...second});
  const hot = await get(achieves);
  assert.equal(hot.body.total,122,"second ownership generation must be visible to the same hot HTTP process");
  assert.equal(hot.body.achievements[0].samplePct,1/122*100); assert.equal(hot.at,String(now+1));
  assert.equal(hot.stale,"0");
  const backdate=(g,c) => {
    db.prepare("UPDATE progression_population_generations SET generated_at=? WHERE cycle_id=? AND generation=?").run(g,scope,second.generation);
    db.prepare("UPDATE progression_population_current SET generated_at=? WHERE cycle_id=?").run(c,scope);
  };
  backdate(now-7*3600000,now-7*3600000);
  const aged=await get(achieves);
  assert.equal(aged.at,String(now-7*3600000)); assert.equal(aged.stale,"1"); assert.equal(aged.retry,"5");
  for (const [g,c] of [[0,0],[now+day,now+day],[now+1,now]]) {
    backdate(g,c); const invalid=await get(achieves);
    assert.equal(invalid.stale,"1"); assert.equal(invalid.at,aged.at,"an untrusted pointer cannot misdate its fallback");
    assert.deepEqual(await check(),{valid:false});
  }
  backdate(now+1,now+1);
  assert.deepEqual(await get(achieves),hot);
  db.exec("ALTER TABLE progression_population_current RENAME TO unavailable_current");
  const unavailable=await get(achieves);
  assert.deepEqual(unavailable.body,hot.body); assert.equal(unavailable.at,hot.at);
  assert.equal(unavailable.stale,"1"); assert.equal(unavailable.retry,"5");
  await http.stop(); http=await startRustBackend(env);
  const restored=await get(achieves);
  assert.deepEqual(restored,unavailable,"fresh process must restore the same verified data as stale");
  db.exec("ALTER TABLE unavailable_current RENAME TO progression_population_current");
  assert.deepEqual(await get(achieves),hot);
  const saved=read(scope);
  await assert.rejects(publish(now),/timestamp is not newer/);
  db.exec("CREATE TRIGGER reject_active BEFORE UPDATE ON progression_population_current WHEN NEW.cycle_id='untar-control-s2' BEGIN SELECT RAISE(IGNORE); END;");
  await assert.rejects(publish(now+2),/not promoted/);
  assert.deepEqual(read(scope),saved);
  assert.equal(db.prepare("SELECT count(*) n FROM progression_population_generations WHERE cycle_id=?").get(scope).n,2);
  db.exec("DROP TRIGGER reject_active");
  db.prepare("UPDATE progression_snapshots SET achievements=NULL WHERE mode='seasonal' AND cycle_id=?").run(scope);
  await assert.rejects(publish(now+3),/refusing to replace.*achievement baseline/);
  assert.deepEqual(read(scope),saved,"a valid total and its progression snapshot stay readable");
  assert.deepEqual(await check(),{valid:false},"an advanced aggregate without a matching population is not a successful new pass");
  const lockFile=join(dir,"busy.db"), held=new DatabaseSync(lockFile);
  try {
    held.exec("PRAGMA journal_mode=DELETE; CREATE TABLE guard(value); BEGIN EXCLUSIVE");
    await assert.rejects(check(lockFile),e=>[5,6].includes(e.code),"busy is not mislabeled as malformed or missing data");
  } finally { held.exec("ROLLBACK"); held.close(); }
  assert.deepEqual(await get(progress),grown);
  assert.deepEqual(read(archive),archiveBefore);
  assert.equal(db.prepare("SELECT COUNT(*) n FROM progression_materializations WHERE cycle_id=?").get(archive).n,0);
});
