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
  for(const mode of ["regular","pve"])fixture.seedPlayers(syntheticCohortRows(61),now,mode);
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
