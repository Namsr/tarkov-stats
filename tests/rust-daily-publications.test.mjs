import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { rustCohortBinary, syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);

test("native daily job publishes all three families and isolates an average-worker outage", {timeout:90_000},async(t)=>{
  const worker=rustCohortBinary();
  const fixture=await createSeasonalPopulationFixture("rust-daily-publications-");
  t.after(()=>fixture.cleanup());
  const players=process.env.SQLITE_PATH,progression=process.env.PROGRESSION_SQLITE_PATH;
  const average=join(fixture.directory,"published-averages.db"),tempo=join(fixture.directory,"published-tempo.db");
  const avg=new DatabaseSync(average);
  let tempoDb;
  try {
    const now=Date.now();
    fixture.seed(seasonalPopulationRows(61,now),now);
    for(const mode of ["regular","pve"])fixture.seedPlayers(syntheticCohortRows(61),now,mode);
    for(const mode of ARENA_TEST_MODES)fixture.seedArena(syntheticArenaRows(61,{arenaMode:mode}));
    const settings={PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
      SEASONAL_STARTS_AT:"2020-01-01",SEASONAL_UPSTREAM_CONTRACT:"direct_profile"};
    const run=(bin=worker,env={},averagesPath=average)=>exec(rustBackendBinary(),[
      "run-native-publications",players,progression,averagesPath,tempo,bin,
    ],{env:{...settings,...env},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
    const first=await run();
    assert.equal(first.ok,true);
    assert.deepEqual(first.phases.map(phase=>[phase.phase,phase.status]),
      [["averages","completed"],["progression","completed"],["achievementTempo","completed"]]);
    assert.deepEqual(avg.prepare("SELECT COUNT(*) AS n FROM average_publication_current").get().n,4);
    assert.ok(fixture.seasonalDb.prepare("SELECT COUNT(*) AS n FROM progression_population_current").get().n>=2);
    tempoDb=new DatabaseSync(tempo,{readOnly:true});
    assert.ok(tempoDb.prepare("SELECT COUNT(*) AS n FROM achievement_tempo_publications").get().n>=1);
    const previous=avg.prepare("SELECT * FROM average_publication_payloads WHERE scope='regular' ORDER BY generation,variant").all();
    const old=now-7*60*60_000;
    avg.prepare("UPDATE average_publication_current SET generated_at=? WHERE scope='regular'").run(old);
    fixture.seasonalDb.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode='regular'").run(old);
    await assert.rejects(run(join(fixture.directory,"missing-worker")),error=>{
      const partial=JSON.parse(error.stdout);
      return error.code===1 && partial.reason==="partial_failure" &&
        partial.phases[0].status==="failed" && partial.phases[1].status==="completed" &&
        partial.phases[1].report.scopes.some(scope=>scope.mode==="regular"&&scope.status==="published") &&
        partial.phases[2].status==="completed";
    });
    assert.deepEqual(avg.prepare("SELECT * FROM average_publication_payloads WHERE scope='regular' ORDER BY generation,variant").all(),previous);
    await assert.rejects(run(worker,{},progression),/database paths must be distinct/);
    await assert.rejects(run(worker,{PUBLICATION_DEADLINE_MS:String(now-1000)}),error=>error.code===75&&JSON.parse(error.stdout).reason==="deadline");
    const omitted=join(fixture.directory,"omitted-tempo.db");
    const {stdout}=await exec(rustBackendBinary(), [
      "run-native-publications","--without-tempo",players,progression,average,worker,
    ],{env:{...settings,ACHIEVEMENT_TEMPO_SQLITE_PATH:omitted},encoding:"utf8",timeout:20_000});
    const report=JSON.parse(stdout);
    assert.deepEqual(report.omitted,["achievementTempo"]);
    assert.deepEqual(report.phases.map(phase=>phase.phase),["averages","progression"]);
    assert.equal(existsSync(omitted),false);

  }finally{try{tempoDb?.close();}finally{avg.close();}}
});
