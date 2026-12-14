import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { join, sep } from "node:path";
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
  // Normal PR tests use the locally built backend; staged OCI proof opts in
  // only on the dedicated GitHub-hosted private image workflow.
  const runnerImage = process.env.TARKOVSTATS_TEST_NATIVE_OCI;
  const worker = runnerImage ? "/app/tarkov-cohort-worker" : rustCohortBinary();
  const fixture = await createSeasonalPopulationFixture("rust-daily-role-");
  const source = fixture.directory;
  const settings = { PATH:"", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
    SEASONAL_STARTS_AT:"2020-01-01", SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    ACHIEVEMENT_TEMPO_SQLITE_PATH:join(source, "achievement-tempo.db") };
  const averageScopes = ["arena", "pve", "regular", "seasonal:" + SEASONAL_TEST_CYCLE];
  const progressionScopes = ["pve:persistent", "regular:persistent", "seasonal:" + SEASONAL_TEST_CYCLE];
  const dockerHost = ["--host","unix:///var/run/docker.sock"];
  let imageId;
  async function run(...args) {
    if (!runnerImage) {
      return JSON.parse((await exec(rustBackendBinary(), args, {env:settings, encoding:"utf8", timeout:20_000})).stdout);
    }
    // Keep the original synthetic source out of the publisher container.
    // The archive/restore commands alone need the disposable fixture parent.
    const mountRoot = args[0]==="run-native-publications" ? join(source,"scratch-role") : source;
    const containerArgs = args.map(arg=>{
      if (arg===mountRoot) return "/data";
      if (arg.startsWith(mountRoot+sep)) return "/data"+arg.slice(mountRoot.length);
      assert.ok(!arg.startsWith(source+sep),"wrong synthetic volume path");
      return arg;
    });
    const result = await exec("docker", [...dockerHost,"run","--rm","--pull","never",
      "--network","none","--read-only","--cap-drop","ALL","--security-opt","no-new-privileges",
      "--memory","512m","--memory-swap","768m","--cpus","0.5","--pids-limit","128",
      "--user","1001:1001","--tmpfs","/tmp:rw,noexec,nosuid,nodev,size=64m",
      "--volume",mountRoot+":/data","--entrypoint","/app/tarkov-backend",
      ...Object.entries({...settings,PATH:"/usr/bin:/bin",ACHIEVEMENT_TEMPO_SQLITE_PATH:"/data/achievement-tempo.db"})
        .flatMap(([key,value])=>["--env",key+"="+value]),
      imageId,...containerArgs,
    ], {encoding:"utf8",timeout:20_000});
    return JSON.parse(result.stdout);
  }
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
    if (runnerImage) {
      assert.equal(runnerImage,"tarkovstats-native-site-preview:ci");
      assert.equal(process.env.GITHUB_ACTIONS,"true");
      assert.equal(process.env.RUNNER_ENVIRONMENT,"github-hosted");
      assert.equal(process.env.GITHUB_REPOSITORY,"Namsr/tarkov-stats");
      assert.equal(process.env.GITHUB_EVENT_NAME,"push");
      assert.equal(process.env.GITHUB_REF,"refs/heads/dot/rust-site-image-preview");
      assert.equal(process.getuid(),1001,"actual synthetic bind owner must match the service UID");
      const sha=process.env.GITHUB_SHA ?? "";
      assert.match(sha,/^[a-f0-9]{40}$/);
      const format='{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}}';
      const identity=(await exec("docker",[...dockerHost,"image","inspect","--format",format,runnerImage],
        {encoding:"utf8",timeout:10_000})).stdout.trim();
      imageId=identity.split(" ")[0];
      assert.match(imageId,/^sha256:[a-f0-9]{64}$/);
      assert.equal(identity,imageId+" "+sha+' ["/app/tarkov-backend"]');
    }
    const now=Date.now();
    fixture.seed(seasonalPopulationRows(61,now),now);
    for(const mode of ["regular","pve"])fixture.seedPlayers(syntheticCohortRows(61),now,mode);
    for(const mode of ARENA_TEST_MODES)fixture.seedArena(syntheticArenaRows(61,{arenaMode:mode}));
    for (const name of ["bans","community-reports","admin-analytics","leaderboards","system-metrics","average-publications"]) {
      const file = join(source,name+".db");
      const db = new DatabaseSync(file);
      db.exec("CREATE TABLE IF NOT EXISTS role_fixture(value TEXT); INSERT INTO role_fixture VALUES ('synthetic');");
      db.close();
    }

    // First restore the sources. A successful role must PUBLISH on the
    // isolated restored database, not merely skip fresh pre-existing output.
    const archive = join(source,"backup-role"), restored = join(source,"scratch-role");
    assert.deepEqual((await run("archive-sqlite-backup-set","--cutover-inventory",source,archive,"0")).absent,["achievement-tempo"]);
    assert.deepEqual((await run("restore-sqlite-backup-set",archive,restored,"0")).absent,["achievement-tempo"]);
    const first = await publish(restored);
    assert.equal(first.ok,true);
    assert.deepEqual(first.omitted,["achievementTempo"]);
    assert.deepEqual(first.phases.map(p=>[p.phase,p.status]),[["averages","completed"],["progression","completed"]]);
    assert.deepEqual(first.phases[0].report.scopes.map(item=>item.scope).sort(),averageScopes);
    assert.ok(first.phases.every(phase=>phase.report.scopes.every(scope=>scope.status==="published")));
    const published = generations(restored);
    assert.equal(existsSync(settings.ACHIEVEMENT_TEMPO_SQLITE_PATH),false);
    const freshArchive = join(source,"backup-role-written"), readback = join(source,"scratch-role-written");
    assert.deepEqual((await run("archive-sqlite-backup-set","--cutover-inventory",restored,freshArchive,"0")).absent,["achievement-tempo"]);
    assert.deepEqual((await run("restore-sqlite-backup-set",freshArchive,readback,"0")).absent,["achievement-tempo"]);
    assert.deepEqual(generations(readback),published);
    const again = await publish(restored);
    assert.deepEqual(again.omitted,["achievementTempo"]);
    assert.ok(again.phases.every(phase=>phase.report.scopes.every(scope=>scope.status==="skipped")));
    assert.deepEqual(generations(restored),published);
    assert.equal(existsSync(join(restored,"achievement-tempo.db")),false);
    assert.equal(existsSync(join(readback,"achievement-tempo.db")),false);
    if (imageId) console.log("Exact OCI "+imageId+": 4 average / 3 progression scopes written on restored v3, read back with unchanged generations, tempo absent; no network.");
    assert.equal(existsSync(settings.ACHIEVEMENT_TEMPO_SQLITE_PATH),false);
  } finally { await fixture.cleanup(); }
});
