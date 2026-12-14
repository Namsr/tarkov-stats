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

test("the native averages/progression role writes due generations that survive v3 scratch restore without tempo", {
  skip: process.platform !== "linux", timeout: 45_000,
}, async () => {
  const worker = rustCohortBinary();
  const fixture = await createSeasonalPopulationFixture("rust-daily-role-");
  const source = fixture.directory;
  const settings = { PATH:"", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
    SEASONAL_STARTS_AT:"2020-01-01", SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    ACHIEVEMENT_TEMPO_SQLITE_PATH:join(source, "achievement-tempo.db") };
  const averageScopes = ["arena", "pve", "regular", "seasonal:" + SEASONAL_TEST_CYCLE];
  const progressionScopes = ["pve:persistent", "regular:persistent", "seasonal:" + SEASONAL_TEST_CYCLE];
  const run = (...args) => exec(rustBackendBinary(), args, {
    env:settings, encoding:"utf8", timeout:20_000,
  }).then(({stdout})=>JSON.parse(stdout));
  const publish = dir => run("run-native-publications", "--without-tempo",
    join(dir,"players.db"), join(dir,"progression.db"), join(dir,"average-publications.db"), worker);
  function generations(dir) {
    const avg = new DatabaseSync(join(dir,"average-publications.db"), {readOnly:true});
    const prog = new DatabaseSync(join(dir,"progression.db"), {readOnly:true});
    try {
      const currentAvg = avg.prepare("SELECT scope,generation,generated_at FROM average_publication_current ORDER BY scope").all();
      assert.deepEqual(currentAvg.map(row => row.scope), averageScopes);
      const currentProg = prog.prepare("SELECT mode,cycle_id,generation,generated_at FROM progression_population_current ORDER BY mode,cycle_id").all();
      assert.deepEqual(currentProg.map(row => row.mode + ":" + row.cycle_id), progressionScopes);
      for (const row of [...currentAvg,...currentProg]) {
        assert.ok(row.generation > 0 && row.generated_at > 0);
      }
      const payloadAvg = avg.prepare("SELECT c.scope,p.variant,p.payload_json FROM average_publication_current c " +
        "JOIN average_publication_payloads p USING(scope,generation) ORDER BY c.scope,p.variant").all();
      const payloadProg = prog.prepare("SELECT c.mode,c.cycle_id,p.payload FROM progression_population_current c " +
        "JOIN progression_population_generations p USING(mode,cycle_id,generation) ORDER BY c.mode,c.cycle_id").all();
      assert.deepEqual([...new Set(payloadAvg.map(row => row.scope))], averageScopes);
      assert.equal(payloadProg.length, 3);
      assert.ok(JSON.parse(payloadProg.find(row => row.mode === "seasonal").payload).average);
      for (const row of payloadAvg) assert.ok(JSON.parse(row.payload_json));
      return {currentAvg,currentProg,payloadAvg,payloadProg};
    } finally { avg.close();prog.close(); }
  }

  try {
    const now=Date.now();
    fixture.seed(seasonalPopulationRows(61,now),now);
    for(const mode of ["regular","pve"])fixture.seedPlayers(syntheticCohortRows(61),now,mode);
    for(const mode of ARENA_TEST_MODES)fixture.seedArena(syntheticArenaRows(61,{arenaMode:mode}));
    for (const name of ["bans","community-reports","admin-analytics","leaderboards","system-metrics","average-publications"]) {
      const file = join(source,name+".db");
      if (existsSync(file)) continue;
      const db = new DatabaseSync(file);
      db.exec("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES ('synthetic');");
      db.close();
    }

    const first = await publish(source);
    assert.equal(first.ok,true);
    assert.deepEqual(first.omitted,["achievementTempo"]);
    assert.deepEqual(first.phases.map(p=>[p.phase,p.status]),[["averages","completed"],["progression","completed"]]);
    assert.deepEqual(first.phases[0].report.scopes.map(item=>item.scope).sort(),averageScopes);
    assert.ok(first.phases.every(phase=>phase.report.scopes.every(scope=>scope.status==="published")));
    const published = generations(source);
    assert.equal(existsSync(settings.ACHIEVEMENT_TEMPO_SQLITE_PATH),false);
    const archive = join(source,"backup-role"), restored = join(source,"scratch-role");
    assert.deepEqual((await run("archive-sqlite-backup-set","--cutover-inventory",source,archive,"0")).absent,["achievement-tempo"]);
    assert.deepEqual((await run("restore-sqlite-backup-set",archive,restored,"0")).absent,["achievement-tempo"]);
    assert.deepEqual(generations(restored),published);
    const again = await publish(restored);
    assert.deepEqual(again.omitted,["achievementTempo"]);
    assert.ok(again.phases.every(phase=>phase.report.scopes.every(scope=>scope.status==="skipped")));
    assert.deepEqual(generations(restored),published);
    assert.equal(existsSync(join(restored,"achievement-tempo.db")),false);
    assert.equal(existsSync(settings.ACHIEVEMENT_TEMPO_SQLITE_PATH),false);
  } finally { await fixture.cleanup(); }
});
