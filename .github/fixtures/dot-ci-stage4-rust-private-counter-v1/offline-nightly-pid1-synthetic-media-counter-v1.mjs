// Hosted synthetic-only media for the NIC-less PID1 test.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, lstatSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import { rustCohortBinary, syntheticCohortRows } from "../../../tests/fixtures/rust-cohort-data.mjs";
import { ARENA_TEST_MODES, syntheticArenaRows } from "../../../tests/fixtures/rust-arena-seasonal-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "../../../tests/fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "../../../tests/fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
assert.equal(process.argv.length,4);
assert.equal(process.argv[2],"--emit-synthetic-stage4-db-media");
const out=realpathSync(process.argv[3]);
assert.match(out,/^\/tmp\/ts-stage4-ci-[A-Za-z0-9]{10}\/db$/);
assert.equal(lstatSync(out).mode & 0o777,0o700);
const fixture=await createSeasonalPopulationFixture("manual-night-ci-");
const players=process.env.SQLITE_PATH,progression=process.env.PROGRESSION_SQLITE_PATH;
const averages=join(fixture.directory,"published-averages.db"),tempo=join(fixture.directory,"published-tempo.db");
const avg=new DatabaseSync(averages);
try {
  const now=Date.now();
  fixture.seed(seasonalPopulationRows(61,now),now);
  for(const mode of ["regular","pve"]){
    const rows=Array.from(syntheticCohortRows(61));
    if(mode==="regular")Object.assign(rows[0],{hours:10,pmc_raids:6,total_raids:6,pmc_killed_pmc:0,level:2});
    fixture.seedPlayers(rows,now,mode);
  }
  for(const mode of ARENA_TEST_MODES)fixture.seedArena(syntheticArenaRows(61,{arenaMode:mode}));
  const env={PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
    SEASONAL_STARTS_AT:"2020-01-01",SEASONAL_UPSTREAM_CONTRACT:"direct_profile"};
  const result=await exec(rustBackendBinary(),[
    "run-native-publications",players,progression,averages,tempo,rustCohortBinary(),
  ],{env,encoding:"utf8",timeout:30_000});
  assert.equal(JSON.parse(result.stdout).ok,true);
  const a=avg.prepare("SELECT COUNT(*) AS n FROM average_publication_current").get().n;
  const p=fixture.seasonalDb.prepare("SELECT COUNT(*) AS n FROM progression_population_current").get().n;
  assert.equal(a,4);assert.equal(p,3);
  // Existing current profiles must have matching persistent history; otherwise
  // the real collector must repair every missing snapshot before it can finish.
  const snapshot=fixture.seasonalDb.prepare(
    "INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,nickname,hours,total_raids,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,stats_json) "+
    "VALUES(?,'persistent',?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const latest=fixture.seasonalDb.prepare(
    "SELECT MAX(profile_updated_at) AS v FROM progression_snapshots WHERE mode=? AND cycle_id='persistent' AND aid=?");
  fixture.seasonalDb.exec("BEGIN IMMEDIATE");
  try {
    for(const mode of ["regular","pve"]){
      const source=mode==="regular"?"players":"mode_players WHERE mode='pve'";
      const rows=fixture.playersDb.prepare("SELECT aid,nickname,profile_updated_at,hours,pmc_raids,total_raids,pmc_killed_pmc,experience FROM "+source+" ORDER BY aid").all();
      assert.equal(rows.length,61);
      for(const row of rows){
        const version=row.profile_updated_at;
        assert.ok(Number.isSafeInteger(version)&&version>0&&version<now);
        assert.equal(latest.get(mode,row.aid).v,null);
        const pmcRaids=row.pmc_raids,scavRaids=row.total_raids-pmcRaids;
        const stats={nickname:row.nickname,hoursPlayed:row.hours,experience:row.experience??0,pmcRaids,scavRaids,
          pmcSurvived:Math.min(4,pmcRaids),pmcDeaths:Math.min(1,pmcRaids),pmcKills:Math.min(4,pmcRaids),
          killedPmc:row.pmc_killed_pmc??0};
        assert.ok([stats.experience,pmcRaids,scavRaids,stats.pmcSurvived,stats.pmcDeaths,stats.pmcKills,stats.killedPmc]
          .every(x=>Number.isSafeInteger(x)&&x>=0));
        assert.equal(snapshot.run(mode,row.aid,version,version,version,new Date(version+3*3600_000).toISOString().slice(0,10),
          row.nickname,row.hours,row.total_raids,stats.experience,pmcRaids,scavRaids,stats.pmcSurvived,stats.pmcDeaths,stats.pmcKills,
          stats.killedPmc,JSON.stringify(stats)).changes,1);
        assert.equal(latest.get(mode,row.aid).v,version);
      }
    }
    fixture.seasonalDb.exec("COMMIT");
  } catch(e) { fixture.seasonalDb.exec("ROLLBACK"); throw e; }

  for(const [db,name] of [[fixture.playersDb,"players.db"],[fixture.seasonalDb,"progression.db"],[avg,"averages.db"]]){
    const target=join(out,name);
    assert.ok(!existsSync(target));
    db.prepare("VACUUM INTO ?").run(target);
    const st=lstatSync(target);
    assert.ok(st.isFile()&&st.nlink===1&&st.size>0&&st.size<=16*1024*1024);
  }
  assert.match(SEASONAL_TEST_CYCLE,/^[a-z0-9][a-z0-9-]{0,40}$/);
  writeFileSync(join(out,"cycle"),SEASONAL_TEST_CYCLE+"\n",{flag:"wx",mode:0o400});
  process.stdout.write("STAGE4_SYNTHETIC_MEDIA_READY "+JSON.stringify({cycle:SEASONAL_TEST_CYCLE,average:a,progression:p})+"\n");
} finally {
  avg.close();
  await fixture.cleanup();
}
