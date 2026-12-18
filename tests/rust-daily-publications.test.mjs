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

test("native daily job publishes all three families and isolates an average-worker outage", {timeout:120_000},async(t)=>{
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
    await t.test("explicit completed night advances all current generations without waiting for due ages", async()=>{
      const readAverages=()=>avg.prepare("SELECT scope,generation FROM average_publication_current ORDER BY scope").all();
      const readProgression=()=>fixture.seasonalDb.prepare(
        "SELECT mode,cycle_id,generation FROM progression_population_current ORDER BY mode,cycle_id"
      ).all();
      const manual=(bin=worker)=>exec(rustBackendBinary(),[
        "run-native-publications","--after-complete-night","--without-tempo",players,progression,average,bin,
      ],{env:settings,encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
      const a=readAverages(),p=readProgression();
      const periodic=await run();
      assert.ok(periodic.phases.slice(0,2).every(phase=>phase.report.scopes.every(row=>row.status==="skipped")));
      assert.deepEqual(readAverages(),a);
      assert.deepEqual(readProgression(),p);
      const baselineRows=fixture.playersDb.prepare("SELECT name FROM sqlite_schema WHERE name='achievement_baseline_publications'").all();
      const fresh=await manual();
      assert.equal(fresh.ok,true);
      assert.deepEqual(fresh.phases.map(phase=>[phase.phase,phase.status]),[["averages","completed"],["progression","completed"]]);
      assert.deepEqual(fresh.omitted,["achievementTempo"]);
      const nextA=readAverages(),nextP=readProgression();
      assert.equal(nextA.length,4);
      assert.equal(nextP.length,3);
      assert.equal(nextA.length,a.length);
      assert.equal(nextP.length,p.length);
      for(const [i,row] of nextA.entries()){
        assert.equal(row.scope,a[i].scope);
        assert.ok(row.generation>a[i].generation);
        assert.equal(fresh.phases[0].report.scopes.find(r=>r.scope===row.scope).publication.generation,row.generation);
      }
      for(const [i,row] of nextP.entries()){
        assert.equal(row.mode,p[i].mode);
        assert.equal(row.cycle_id,p[i].cycle_id);
        assert.ok(row.generation>p[i].generation);
        assert.equal(fresh.phases[1].report.scopes.find(r=>r.mode===row.mode&&r.cycleId===row.cycle_id).publication.generation,row.generation);
      }
      assert.deepEqual(fixture.playersDb.prepare("SELECT name FROM sqlite_schema WHERE name='achievement_baseline_publications'").all(),baselineRows);
      await assert.rejects(manual(join(fixture.directory,"missing-manual-worker")),error=>{
        const stopped=JSON.parse(error.stdout);
        return error.code===1 && !stopped.ok && stopped.phases.length===1 && stopped.phases[0].phase==="averages";
      });
      assert.deepEqual(readAverages(),nextA);
      assert.deepEqual(readProgression(),nextP);
    });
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
        assert.equal(saved.find(row=>row.mode===mode).generation,publication.generation);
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
          partial.phases[1].report.modes[1].status==="failed" && partial.phases[2].status==="completed";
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
