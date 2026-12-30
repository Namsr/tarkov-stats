import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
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
    const averages=()=>avg.prepare("SELECT scope,generation,generated_at FROM average_publication_current ORDER BY scope").all();
    const history=()=>fixture.seasonalDb.prepare(
      "SELECT mode,cycle_id,generation,generated_at FROM progression_population_current ORDER BY mode,cycle_id").all();
    const beforeAverages=averages(),beforeHistory=history();
    assert.equal(beforeAverages.length,4);
    assert.equal(beforeHistory.length,3);
    const key=(row)=>row.scope??[row.mode,row.cycleId??row.cycle_id].join(":");
    const keys=(rows)=>rows.map(key).sort();
    assert.deepEqual(keys(first.phases[0].report.scopes),keys(beforeAverages));
    assert.deepEqual(keys(first.phases[1].report.scopes),keys(beforeHistory));
    for(const result of first.phases[0].report.scopes) {
      assert.equal(result.status,"published");
      const current=beforeAverages.find(row=>row.scope===result.scope);
      assert.equal(result.publication.generation,current.generation);
      assert.equal(result.publication.generatedAt,current.generated_at);
    }
    for(const result of first.phases[1].report.scopes) {
      assert.equal(result.status,"published");
      const current=beforeHistory.find(row=>row.mode===result.mode&&row.cycle_id===result.cycleId);
      assert.deepEqual(result.publication,{generation:current.generation,generatedAt:current.generated_at});
    }
    const notDue=await run();
    for(const phase of notDue.phases.slice(0,2)) {
      assert.equal(phase.status,"completed");
      const expected=phase.phase==="averages"?beforeAverages:beforeHistory;
      assert.deepEqual(keys(phase.report.scopes),keys(expected));
      assert.ok(phase.report.scopes.every(row=>row.status==="skipped"&&!Object.hasOwn(row,"publication")));
    }
    assert.deepEqual(averages(),beforeAverages,"completed does not mean averages advanced");
    assert.deepEqual(history(),beforeHistory,"completed does not mean progression advanced");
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
    await t.test("pinned role owns due baselines and risk repair before progression, never Tempo", async t=>{
      const { playersDb:db, seasonalDb:history, directory }=fixture;
      const omitted=join(directory,"omitted-tempo.db"),missing=join(directory,"missing-worker");
      const pinned=(bin=worker,env={})=>exec(rustBackendBinary(), [
        "run-native-publications","--without-tempo",players,progression,average,bin,
      ],{env:{...settings,ACHIEVEMENT_TEMPO_SQLITE_PATH:omitted,...env},encoding:"utf8",timeout:20_000});
      const read=()=>db.prepare("SELECT * FROM achievement_baseline_publications ORDER BY mode").all();
      const stale=()=>history.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode='regular'").run(old);
      const current=()=>history.prepare("SELECT * FROM progression_population_current WHERE mode='regular'").get();
      const {profile_updated_at:version}=db.prepare("SELECT profile_updated_at FROM players WHERE aid=1").get();
      fixture.snapshots([{mode:"regular",cycle_id:"persistent",aid:1,profile_updated_at:version,upstream_updated_at:version}]);
      history.prepare("UPDATE progression_snapshots SET stats_json=? WHERE mode='regular' AND aid=1").run(
        JSON.stringify({profileUpdatedAt:version,nickname:"Synthetic",hoursPlayed:80,experience:1200,
          pmcRaids:28,pmcDeaths:14,pmcSurvived:14,scavRaids:3,pmcKills:30,killedPmc:9,
          pvpStatsVersion:1,pvpStatsKnown:true,pvpStatsParserVersion:2}));
      db.exec(`UPDATE players SET achievements='["one"]' WHERE aid=1;
        UPDATE mode_players SET achievements='["two"]' WHERE mode='pve' AND aid=1`);
      const report=JSON.parse((await pinned()).stdout);
      assert.deepEqual(report.omitted,["achievementTempo"]);
      assert.deepEqual(report.phases.map(p=>[p.phase,p.status]),[
        ["averages","completed"],["achievementBaselines","completed"],["progression","completed"]]);
      const baseline=report.phases[1].report;
      assert.deepEqual(baseline.modes.map(row=>[row.mode,row.status]),[["regular","published"],["pve","published"]]);
      assert.equal(baseline.regularRiskBackfill.updated,1);
      assert.equal(db.prepare("SELECT risk_raids FROM players WHERE aid=1").get().risk_raids,28);
      const saved=read();
      assert.equal(saved.length,2);
      for (const {mode,publication} of baseline.modes) {
        const current=saved.find(row=>row.mode===mode);
        assert.equal(current.generation,publication.generation);
        assert.equal(current.generated_at,publication.generatedAt);
      }
      assert.ok(JSON.parse((await pinned(missing)).stdout).phases[1].report.modes.every(row=>row.status==="skipped"));
      db.exec("DELETE FROM regular_risk_reference_state");
      const repair=JSON.parse((await pinned(missing)).stdout).phases[1].report;
      assert.deepEqual(repair.modes.map(row=>row.status),["owners_rebuilt","skipped"]);
      assert.deepEqual(read(),saved);

      db.exec(`UPDATE players SET risk_raids=NULL,risk_parser_version=NULL WHERE aid=1;
        CREATE TRIGGER reject_backfill BEFORE UPDATE OF risk_raids ON players
        BEGIN SELECT RAISE(ABORT,'fixture rejects risk update'); END`);
      await assert.rejects(pinned(),error=>{
        const phase=JSON.parse(error.stdout).phases[1];
        return error.code===1 && phase.status==="failed" && phase.report.regularRiskBackfill.status==="failed" &&
          phase.report.regularRiskBackfill.reason==="database_error" && !error.stdout.includes("fixture rejects risk update") &&
          phase.report.modes.every(row=>row.status==="skipped");
      });
      db.exec("DROP TRIGGER reject_backfill");

      db.prepare("UPDATE achievement_baseline_publications SET generated_at=? WHERE mode='pve'").run(old);
      const previous=read();
      stale();
      await assert.rejects(pinned(missing),error=>{
        const partial=JSON.parse(error.stdout);
        return error.code===1 && !partial.ok && partial.reason==="partial_failure" &&
          partial.phases[0].status==="completed" && partial.phases[1].status==="failed" &&
          partial.phases[1].report.modes[1].status==="failed" &&
          partial.phases[1].report.modes[1].step==="worker" && partial.phases[1].report.modes[1].reason==="missing_input" &&
          partial.phases[2].status==="completed";
      });
      assert.notEqual(current().generated_at,old);
      assert.deepEqual(read(),previous);

      await t.test("signal or shared deadline during baselines cannot commit the next phase",
        {skip:process.platform!=="linux"},async()=>{
          const blocked=join(directory,"blocked-worker"),marker=join(directory,"started");
          writeFileSync(blocked,`#!/bin/sh
IFS= read -r request || exit 1
case "$request" in *achievement_publication*) : > "$MARKER";; *) exit 1;; esac
i=0
while [ "$i" -lt 100 ] && kill -0 "$PPID" 2>/dev/null; do /bin/sleep 0.05; i=$((i+1)); done
`,{mode:0o700});
          stale();
          const before=current();
          const pending=pinned(blocked,{MARKER:marker});
          const cancelled=assert.rejects(pending,error=>{
            const result=JSON.parse(error.stdout);
            return error.code===143 && result.reason==="signal" && result.phases.length===2 &&
              result.phases[1].status==="stopped";
          });
          for(let i=0;i<500&&!existsSync(marker);i++)await delay(10);
          pending.child.kill("SIGTERM");
          await cancelled;
          assert.ok(existsSync(marker));
          await assert.rejects(pinned(blocked,{MARKER:marker,PUBLICATION_DEADLINE_MS:String(Date.now()+2000)}),error=>{
            const result=JSON.parse(error.stdout);
            return error.code===75 && result.reason==="deadline" && result.phases.length===2 &&
              result.phases[1].status==="deadline";
          });
          assert.deepEqual(current(),before);
          assert.deepEqual(read(),previous);
        });
      assert.equal(existsSync(omitted),false);
    });

  }finally{try{tempoDb?.close();}finally{avg.close();}}
});
