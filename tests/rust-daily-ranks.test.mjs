import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("the native rank batch writes 13 generations, preserves failed-scope last-good, and rejects policy drift",
  { timeout: 45_000 }, async t => {
  const fixture = await createSeasonalPopulationFixture("rank-night-fixture-");
  t.after(() => fixture.cleanup());
  const source = fixture.directory;
  const runnerImage = process.env.TARKOVSTATS_TEST_NATIVE_OCI;
  const dockerHost = ["--host", "unix:///var/run/docker.sock"];
  let imageId;
  if (runnerImage) {
    assert.equal(runnerImage,"tarkovstats-native-site-preview:ci");
    assert.equal(process.env.GITHUB_ACTIONS,"true");
    assert.equal(process.env.RUNNER_ENVIRONMENT,"github-hosted");
    assert.equal(process.env.GITHUB_REPOSITORY,"Namsr/tarkov-stats");
    assert.equal(process.env.GITHUB_EVENT_NAME,"push");
    assert.equal(process.env.GITHUB_REF,"refs/heads/dot/rust-site-image-preview");
    assert.equal(process.getuid(),1001,"actual synthetic bind owner must match the service UID");
    assert.match(process.env.GITHUB_SHA ?? "",/^[a-f0-9]{40}$/);
    const format='{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}} {{.Config.User}}';
    const inspected=spawnSync("docker",[...dockerHost,"image","inspect","--format",format,runnerImage],
      {encoding:"utf8",timeout:10_000});
    assert.equal(inspected.status,0,inspected.stderr);
    imageId=inspected.stdout.split(" ")[0];
    assert.match(imageId,/^sha256:[a-f0-9]{64}$/);
    assert.equal(inspected.stdout.trim(),`${imageId} ${process.env.GITHUB_SHA} ["/app/tarkov-backend"] 1001:1001`);
  }
  const now = Date.now();
  fixture.seed(seasonalPopulationRows(61, now), now);
  for (const mode of ["regular", "pve"]) fixture.seedPlayers(syntheticCohortRows(61), now, mode);
  for (const mode of ARENA_TEST_MODES) fixture.seedArena(syntheticArenaRows(61, {arenaMode:mode}));
  const output = join(source, "rank-published.db");
  const env = {
    PATH:"", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:SEASONAL_TEST_CYCLE,
    SEASONAL_STARTS_AT:"2020-01-01", SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:"0", TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS:"0",
    TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE:"6", TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE:"6",
    TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE:"6", TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE:"6",
    TARKOVSTATS_NATIVE_ARENA_ARP_SEASON:"initial", TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED:"true",
    TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"enabled", TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE:"6",
  };
  function run(progression, extra = {}) {
    if (!imageId) return spawnSync(rustBackendBinary(),
      ["run-native-ranks",join(source, "players.db"),join(source, progression),output],
      {env:{...env,...extra},encoding:"utf8",timeout:20_000});
    assert.ok(!source.includes(","),"invalid synthetic fixture mount");
    return spawnSync("docker",[...dockerHost,"run","--rm","--pull","never",
      "--network","none","--read-only","--cap-drop","ALL","--security-opt","no-new-privileges",
      "--memory","512m","--memory-swap","768m","--cpus","0.5","--pids-limit","128",
      "--user","1001:1001","--tmpfs","/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777",
      "--mount",`type=bind,source=${source},target=/data`,"--entrypoint","/app/tarkov-backend",
      ...Object.entries({...env,...extra,PATH:"/usr/bin:/bin"}).flatMap(([key,value])=>["--env",`${key}=${value}`]),
      imageId,"run-native-ranks","/data/players.db",`/data/${progression}`,"/data/rank-published.db"],
      {encoding:"utf8",timeout:20_000});
  }
  function storage() {
    const db = new DatabaseSync(output, {readOnly:true});
    try {
      return db.prepare("SELECT scope,generation FROM leaderboard_current ORDER BY scope").all();
    } finally { db.close(); }
  }
  const rejected = run("progression.db", {TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"disabled"});
  assert.equal(rejected.status,2,rejected.stderr);
  assert.equal(existsSync(output),false,"policy drift must fail before the first publication");
  // The cutover restores a pre-existing, distinct rankings database.
  const target = new DatabaseSync(output);
  target.exec("PRAGMA user_version=1");
  target.close();
  const timedOut=run("progression.db",{NATIVE_RANK_DEADLINE_MS:"1"});
  assert.equal(timedOut.status,75,timedOut.stderr);
  assert.deepEqual(JSON.parse(timedOut.stdout).scopes.map(item=>[item.scope,item.status]),[["regular","deadline"]]);
  const empty = new DatabaseSync(output,{readOnly:true});
  try { assert.equal(empty.prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='leaderboard_current'").get().n,0); }
  finally { empty.close(); }
  const first = run("progression.db");
  assert.equal(first.status,0,first.stderr + "\n" + first.stdout);
  const proof = JSON.parse(first.stdout);
  assert.equal(proof.ok,true);
  assert.deepEqual(proof.scopes.map(item=>[item.scope,item.status]),
    [["regular","published"],["pve","published"],["arena","published"],["seasonal","published"]]);
  assert.equal(proof.scopes[2].report.scopes.length,10);
  const previous = storage();
  assert.equal(previous.length,13);
  assert.ok(previous.every(row=>row.generation>0));
  // A changed cutoff requests a fresh generation in each available scope;
  // ordinary incremental publications correctly reuse their generation ID.
  const partial = run("missing-progression.db", {
    TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS:"1", TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS:"1",
  });
  assert.equal(partial.status,1,partial.stderr + "\n" + partial.stdout);
  assert.equal(existsSync(join(source,"missing-progression.db")),false);
  assert.deepEqual(JSON.parse(partial.stdout).scopes.map(item=>[item.scope,item.status]),
    [["regular","published"],["pve","published"],["arena","published"],["seasonal","failed"]]);
  const after = storage();
  assert.equal(after.length,13);
  const priorByScope = new Map(previous.map(row=>[row.scope,row.generation]));
  assert.equal(after.find(row=>row.scope==="seasonal:"+SEASONAL_TEST_CYCLE).generation,
    priorByScope.get("seasonal:"+SEASONAL_TEST_CYCLE));
  assert.ok(after.filter(row=>!row.scope.startsWith("seasonal:")).every(row=>row.generation>priorByScope.get(row.scope)));
  if (imageId) console.log(`Exact OCI ${imageId}: 13 persisted native rank scopes; policy/deadline/partial-failure gates passed.`);
});
