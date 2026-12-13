import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("opt-in readiness requires the matching worker, retaining the default legacy startup", {
  skip: process.platform === "win32", timeout: 15000,
}, async t => {
  const temp = await mkdtemp(join(tmpdir(), "rust-worker-contract-"));
  const apps=[];
  t.after(async () => {
    for(const app of apps) await app.stop();
    try { await rm(temp,{recursive:true,force:true}); } catch {}
  });
  const commands=join(temp,"commands");
  await mkdir(commands);
  const nice=["/usr/bin/nice","/bin/nice"].find(existsSync);
  assert.ok(nice);
  await symlink(nice,join(commands,"nice"));
  const fixture = async (name, reply) => {
    const file=join(temp,name);
    await writeFile(file,"#!/bin/sh\nIFS= read -r message\n"+reply+"\n",{mode:0o700});
    return file;
  };
  const old=await fixture("old",`printf '%s\\n' '{"id":1,"error":"Unsupported job kind"}'`);
  const incompatible=await fixture("incompatible",`printf '%s\\n' '{"id":1,"result":"unrelated-worker"}'`);
  const stuck=await fixture("stuck","IFS= read -r next_message");
  const env = {
    PATH:commands,
    RUST_REQUIRE_COHORT_CONTRACT:"true",
    ARENA_UI_UPSTREAM:"web:3000",
    SQLITE_PATH:join(temp,"players.db"),
    PROGRESSION_SQLITE_PATH:join(temp,"progression.db"),
    ADMIN_ANALYTICS_SQLITE_PATH:join(temp,"analytics.db"),
    BANS_SQLITE_PATH:join(temp,"bans.db"),
  };
  const ready=await startRustBackend({...env,RUST_COHORT_BIN:rustCohortBinary()});
  apps.push(ready);
  assert.equal((await fetch(ready.base+"/healthz")).status,200);
  assert.match(ready.logs(),/"kind":"native_worker_contract"/);
  const incompatibleWorkers=[[old,"calculation_error"],[incompatible,"protocol"],[stuck,"deadline"]];
  if (process.env.RUST_STALE_TEST_COHORT_BIN) {
    incompatibleWorkers.push([process.env.RUST_STALE_TEST_COHORT_BIN,"calculation_error"]);
  }
  for(const [bin,reason] of incompatibleWorkers) {
    const log=await startRejectedUi({...env,RUST_COHORT_BIN:bin});
    assert.match(log,new RegExp("does not satisfy the required native contract \\("+reason+"\\)"));
    assert.doesNotMatch(log,/"event":"rust_api_ready"/);
  }
  const legacy=await startRustBackend({...env,RUST_REQUIRE_COHORT_CONTRACT:"false",RUST_COHORT_BIN:old});
  apps.push(legacy);
  assert.equal((await fetch(legacy.base+"/healthz")).status,200);
  assert.doesNotMatch(legacy.logs(),/"kind":"native_worker_contract"/);
});
