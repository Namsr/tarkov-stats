import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const image = "sha256:" + "a".repeat(64), revision = "b".repeat(40), id = "c".repeat(64);
const fakeDocker = `#!${process.execPath}
const fs=require("node:fs");
const args=process.argv.slice(2);
if(args.shift()!=="--host"||args.shift()!=="unix:///var/run/docker.sock")process.exit(62);
fs.appendFileSync(process.env.TEST_LOG,JSON.stringify(args)+"\\n");
const mode=process.env.TEST_MODE;
switch(args[0]+":"+args[1]){
 case "image:inspect": console.log(process.env.TEST_IMAGE+" "+(mode==="mismatch"?"wrong":process.env.TEST_REV)+" [\\"/app/tarkov-backend\\"]"); break;
 case "volume:inspect":
  console.log("scratch-fixture|local|/scratch-fixture|"+(mode==="replaced"&&fs.existsSync(process.env.TEST_OWNER)?"new":"original")); break;
 case "container:ls":
  if(mode==="importer-error")process.exitCode=64;
  else if(mode==="another-native-role"&&args[4]==="label=org.tarkovstats.native-job-owner")console.log("previous-native-writer");
  else if(mode==="importer"||mode==="importer-after-create"&&fs.existsSync(process.env.TEST_OWNER))console.log("known-foreign-importer");
  break;
 case "network:inspect":
  console.log((mode==="network-swapped"&&args[4]==="approved-egress"?"e".repeat(64):process.env.TEST_NETWORK)
    +"|bridge|"+(mode==="network-internal"?"true":"false")+"|local|approved-egress"); break;
 case "create:--name":
  if(mode==="foreign"){process.exitCode=125;break}
  if(args.some((value, i)=>value==="--env"&&args[i+1]==="SEASONAL_UPSTREAM_FIXTURE_CONFIRMED")){
    fs.writeFileSync(process.env.TEST_SEASONAL_CONFIRMATION,JSON.stringify(process.env.SEASONAL_UPSTREAM_FIXTURE_CONFIRMED??null));
  }
  fs.writeFileSync(process.env.TEST_OWNER,args[args.indexOf("--label")+1].split("=")[1]);
  if(mode==="authority-revoked")fs.unlinkSync(process.env.TEST_AUTHORITY);
  console.log(process.env.TEST_ID); break;
 case "container:inspect":
  if(args[3].includes(".State"))console.log(mode==="running"?"true 0":"false 0");
  else if(args[3].includes("NetworkMode"))console.log(mode==="network-mismatch"?"wrong":"approved-egress");
  else if(args[3].includes(".Mounts"))console.log(mode==="mismount"?"volume wrong-volume true":"volume scratch-fixture true");
  else console.log(process.env.TEST_ID+" foreign-owner");
  break;
 case "start:--attach":
  if(mode==="timeout"||mode==="signal")setTimeout(()=>{},30000);
  else if(mode==="child-error")process.exitCode=75;
  break;
 case "stop:-t": break;
 case "rm:-f": if(mode==="rm-fail")process.exitCode=1;break;
 default:process.exitCode=63;
}
`;

function fixture(t) {
  const root=mkdtempSync(join(tmpdir(),"native-publications-launcher-"));
  const bin=join(root,"bin"), file=join(root,"launcher"), log=join(root,"calls"), owner=join(root,"owner");
  let stopOwnedChild;
  t.after(async()=>{
    await stopOwnedChild?.();
    removeClosedFixture(t,root);
  });
  mkdirSync(bin);
  writeFileSync(join(bin,"docker"),fakeDocker,{mode:0o700});
  writeFileSync(join(bin,"systemctl"),`#!/bin/sh
case "$*" in
  'is-active --quiet tarkovstats-background.slice') exit 0;;
  'show --property=MemoryMax --value tarkovstats-background.slice') echo 536870912;;
  'show --property=MemorySwapMax --value tarkovstats-background.slice') echo 268435456;;
  *) exit 61;;
esac
`,{mode:0o700});
  writeFileSync(join(bin,"date"),`#!/bin/sh
if [ "$1" = "+%s" ]; then echo 1800000000; else echo "\${TEST_NIGHT_END:-1800007200}"; fi
`,{mode:0o700});
  writeFileSync(join(bin,"id"), '#!/bin/sh\necho "${TEST_AUTH_UID:-0}"\n', {mode:0o700});
  writeFileSync(join(bin,"stat"), '#!/bin/sh\nif [ "$2" = "%u:%a" ]; then\n  printf "0:%s\\n" "$(/usr/bin/stat -c "%a" -- "$4")"\nelse\n  exec /usr/bin/stat "$@"\nfi\n', {mode:0o700});
  const original=readFileSync("ops/run-native-pinned-role.sh","utf8");
  const authority = join(root, "authority", "ready");
  mkdirSync(join(root, "authority"), {mode:0o700});
  writeFileSync(authority, image + " " + revision + " scratch-fixture\n", {mode:0o600});
  const pair=[["/run/tarkovstats-data-sync.lock",join(root,"data-sync.lock")],
    ["/run/tarkovstats-background-job.lock",join(root,"background.lock")],
    ["/run/tarkovstats-leaderboard.lock",join(root,"leaderboard.lock")],
    ["/run/tarkovstats-seasonal-sync.lock",join(root,"seasonal.lock")],
    ["/run/tarkovstats-native-writes/ready",authority]];
  assert.ok(original.includes("PATH=/usr/sbin:/usr/bin:/sbin:/bin"));
  let source=original.replace("PATH=/usr/sbin:/usr/bin:/sbin:/bin", "PATH=\""+bin+":/usr/sbin:/usr/bin:/sbin:/bin\"");
  for(const [prod,local] of pair){
    assert.ok(source.includes(prod));
    source=source.replaceAll(prod,local);
    assert.ok(!source.includes(prod));
  }
  assert.equal((source.match(/flock -w 7200/g) ?? []).length,1);
  source=source.replace("flock -w 7200","flock -w 0").replaceAll("flock -w 3600","flock -w 0");
  writeFileSync(file,source);
  const confirmation=join(root,"seasonal-confirmation");
  const env={PATH:bin+":"+process.env.PATH,TMPDIR:root,TEST_LOG:log,TEST_OWNER:owner,TEST_AUTHORITY:authority,
    TEST_SEASONAL_CONFIRMATION:confirmation,
    TEST_IMAGE:image,TEST_REV:revision,TEST_ID:id,TEST_NETWORK:"d".repeat(64),
    TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256:createHash("sha256").update("scratch-fixture|local|/scratch-fixture|original").digest("hex"),
    TARKOVSTATS_NATIVE_IMAGE_ID:image,TARKOVSTATS_NATIVE_REVISION:revision,TARKOVSTATS_NATIVE_VOLUME:"scratch-fixture",
    TARKOVSTATS_NATIVE_COLLECTION_NETWORK_ID:"d".repeat(64),
    TARKOVSTATS_NATIVE_JOB_ROLE:"averages-progression",TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:"scratch-fixture",
    TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:image,TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION:revision,
    TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"2",};
  return {file,env,log,authority,confirmation,locks:pair.map(([,local])=>local),
    beforeCleanup:(stop)=>{stopOwnedChild=stop;},
    calls:()=>existsSync(log)?readFileSync(log,"utf8").trim().split("\n").map(line=>JSON.parse(line)):[],
    run:(extra={})=>spawnSync("/bin/sh",[file],{env:{...env,...extra},encoding:"utf8",timeout:12000})};
}

test("native publications launcher requires explicit verified pin and role", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t);
  for(const extra of [
    {TARKOVSTATS_NATIVE_JOB_ROLE:"production"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID:"tarkovstats-web:latest"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME:"scratch-fixture\n,type=bind"},
    {TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"10801"},
  ])assert.equal(f.run(extra).status,64);
  assert.deepEqual(f.calls(),[]);
  assert.equal(f.run({TEST_MODE:"mismatch"}).status,64);
  assert.deepEqual(f.calls().map(args=>args[0]),["container","container","image"]);
});

test("native publication command retains container and cgroup bounds and exact native-only role", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t), result=f.run();
  assert.equal(result.status,0,result.stderr);
  const calls=f.calls(), command=calls.find(args=>args[0]==="create");
  assert.deepEqual(command.slice(-7),[image,"run-native-publications","--without-tempo",
    "/data/players.db","/data/progression.db","/data/average-publications.db","/app/tarkov-cohort-worker"]);
  for(const flags of [["--pull","never"],["--network","none"],["--restart","no"],["--user","1001:1001"],
    ["--cap-drop","ALL"],["--cgroup-parent","tarkovstats-background.slice"],["--memory","512m"],["--memory-swap","768m"],
    ["--entrypoint","/app/tarkov-backend"]])assert.ok(command.some((value, i) => value === flags[0] && command[i+1] === flags[1]), flags.join(" "));
  assert.ok(command.includes("--read-only"));
  assert.ok(command.includes("type=volume,source=scratch-fixture,target=/data,volume-nocopy"));
  assert.ok(!command.some(arg=>/achievement-tempo\.db|\bnode\b|web:3000/.test(arg)));
  assert.deepEqual(calls.slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
});

test("only owning index/profile roles pass the original Seasonal confirmation by name", {skip:process.platform!=="linux"}, t=>{
  const key="SEASONAL_UPSTREAM_FIXTURE_CONFIRMED";
  for(const role of ["index-seasonal","profiles-nightly","index-regular"]){
    for(const value of ["true","false",undefined]){
      const f=fixture(t);
      const result=f.run({TARKOVSTATS_NATIVE_JOB_ROLE:role,...(value===undefined?{}:{[key]:value})});
      assert.equal(result.status,0,result.stderr);
      const command=f.calls().find(args=>args[0]==="create");
      const receives=role!=="index-regular";
      assert.equal(command.filter((arg,i)=>arg===key&&command[i-1]==="--env").length,Number(receives));
      assert.ok(!command.some(arg=>arg.startsWith(key+"=")),"the wrapper must not assign or enable confirmation");
      assert.equal(existsSync(f.confirmation),receives);
      if(receives)assert.equal(JSON.parse(readFileSync(f.confirmation,"utf8")),value??null);
    }
  }
});

test("existing data and background lock owners prevent a second native container", {skip:process.platform!=="linux"}, t=>{
  const f=fixture(t);
  for(const lock of f.locks.slice(0,2)){
    const wrapped=execFileSync("flock",["-x",lock,process.execPath,"-e",
      `let r=require("child_process").spawnSync("/bin/sh",${JSON.stringify([f.file])});process.stdout.write(String(r.status));`],
    {env:f.env,encoding:"utf8",timeout:7000});
    assert.equal(wrapped,"75");
  }
  assert.deepEqual(f.calls(),[],"resource inspection must occur under both locks");
});

test("error, timeout, cancellation and ownership cleanup are bounded", {skip:process.platform!=="linux",timeout:30_000}, async t=>{
  for(const [mode,status] of [["child-error",75],["timeout",124],["running",1],["rm-fail",1],["foreign",125],["replaced",64],["mismount",64]]){
    const f=fixture(t), result=f.run({TEST_MODE:mode,TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"1"});
    assert.equal(result.status,status,mode+": "+result.stderr);
    if(mode==="replaced"||mode==="mismount"){
      assert.ok(!f.calls().some(args=>args[0]==="start"),"never start on a changed data volume");
    }
    if(mode==="foreign"){
      assert.ok(!f.calls().some(args=>["stop","rm"].includes(args[0])));
    }else{
      assert.deepEqual(f.calls().slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
    }
  }
  const f=fixture(t);
  const child=spawn("/bin/sh",[f.file],{env:{...f.env,TEST_MODE:"signal",TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS:"10"},stdio:"ignore"});
  const exit=once(child,"exit",{signal:AbortSignal.timeout(15000)});
  f.beforeCleanup(async()=>{
    if(child.exitCode===null&&child.signalCode===null)child.kill();
    await exit;
  });
  for(let n=0;n<100&&!f.calls().some(args=>args[0]==="start");n++)await delay(20);
  assert.ok(f.calls().some(args=>args[0]==="start"),"attach must have started before cancellation");
  child.kill("SIGTERM");
  assert.deepEqual(await exit,[143,null]);
  assert.deepEqual(f.calls().slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
});

test("native index dispatch admits only a verified local egress bridge with importer excluded", { skip: process.platform !== "linux" }, t => {
  for (const mode of ["regular", "pve", "arena", "seasonal"]) {
    const f = fixture(t);
    const result = f.run({ TARKOVSTATS_NATIVE_JOB_ROLE: "index-" + mode });
    assert.equal(result.status, 0, result.stderr);
    const calls = f.calls(), create = calls.find(args => args[0] === "create");
    assert.deepEqual(create.slice(-3), [image, "sync-nickname-index", mode]);
    assert.equal(create[create.indexOf("--network") + 1], "approved-egress");
    assert.deepEqual(calls[0], ["container", "ls", "--all", "--filter",
      "name=^/tarkovstats-public-profile-importer$", "--format", "{{.ID}}"]);
    assert.equal(calls.filter(args => args[0] === "network").length, 2);
    assert.ok(!create.some(arg => /AUTH_SECRET|OPERATOR.*TOKEN|(?:^|\/)node$|web:3000/.test(arg)));
  }
  for (const [mode, code] of [["importer", 75], ["importer-error", 64],
    ["network-internal", 64], ["network-mismatch", 64], ["network-swapped", 64], ["importer-after-create",75]]) {
    const f = fixture(t);
    assert.equal(f.run({ TARKOVSTATS_NATIVE_JOB_ROLE: "index-regular", TEST_MODE: mode }).status, code);
    assert.ok(!f.calls().some(args => args[0] === "start"));
  }
});

test("native nightly role computes Moscow cutoff after locks, preserves distinct parser state and defers outside window",
  { skip: process.platform !== "linux" }, t => {
  const valid = fixture(t);
  const worked = valid.run({ TARKOVSTATS_NATIVE_JOB_ROLE: "profiles-nightly" });
  assert.equal(worked.status, 0, worked.stderr);
  const create = valid.calls().find(args => args[0] === "create");
  assert.ok(create.includes("PROFILE_QUEUE_DEADLINE_MS=1800007200000"));
  assert.deepEqual(create.slice(-6), [image, "run-native-profile-night", "/data/players.db",
    "/data/progression.db", "/data/native-parser-refresh.json", "/data/native-parser-refresh.lock"]);
  const missed = fixture(t);
  assert.equal(missed.run({ TARKOVSTATS_NATIVE_JOB_ROLE: "profiles-nightly", TEST_NIGHT_END: "1799999999" }).status, 75);
  assert.ok(!missed.calls().some(args => args[0] === "create"));
});

test("rank-all uses one native container and the legacy secondary leaderboard fence", { skip: process.platform !== "linux" }, t => {
  const f = fixture(t);
  const blocked = execFileSync("flock", ["-x", f.locks[2], process.execPath, "-e",
    `let r=require("child_process").spawnSync("/bin/sh",${JSON.stringify([f.file])});process.stdout.write(String(r.status));`],
    {env:{...f.env,TARKOVSTATS_NATIVE_JOB_ROLE:"rank-all"},encoding:"utf8",timeout:7000});
  assert.equal(blocked,"75");
  assert.deepEqual(f.calls(),[]);
  const result = f.run({ TARKOVSTATS_NATIVE_JOB_ROLE: "rank-all" });
  assert.equal(result.status,0,result.stderr);
  const calls = f.calls(), create = calls.find(args => args[0] === "create");
  assert.equal(calls.filter(args => args[0] === "create").length, 1);
  assert.deepEqual(create.slice(-5), [image, "run-native-ranks", "/data/players.db",
    "/data/progression.db", "/data/leaderboards.db"]);
  assert.equal(create[create.indexOf("--network")+1],"none");
  assert.ok(!calls.some(args => args[0] === "network"));
});

test("publications compatibility entrypoint cannot select an index writer", { skip: process.platform !== "linux" }, () => {
  const result = spawnSync("/bin/sh", ["ops/run-native-publications-role.sh"], {
    env: { PATH: process.env.PATH, TARKOVSTATS_NATIVE_JOB_ROLE:"index-regular" },
  });
  assert.equal(result.status,64);
});

test("revoked, stale or publicly writable authority cannot start an OCI writer", { skip: process.platform !== "linux" }, t => {
  const user = fixture(t);
  assert.equal(user.run({TEST_AUTH_UID:"1000"}).status,64);
  assert.deepEqual(user.calls(),[]);
  const absent = fixture(t);
  unlinkSync(absent.authority);
  assert.equal(absent.run().status,64);
  assert.deepEqual(absent.calls(),[]);
  const stale = fixture(t);
  writeFileSync(stale.authority, image + " " + "c".repeat(40) + " scratch-fixture\\n");
  assert.equal(stale.run().status,64);
  assert.deepEqual(stale.calls(),[]);
  const mode = fixture(t);
  chmodSync(mode.authority,0o644);
  assert.equal(mode.run().status,64);
  assert.deepEqual(mode.calls(),[]);
  const replacedEarlier = fixture(t);
  assert.equal(replacedEarlier.run({TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256:"f".repeat(64)}).status,64);
  assert.ok(!replacedEarlier.calls().some(args=>args[0]==="create"));
  const revoked = fixture(t);
  assert.equal(revoked.run({TEST_MODE:"authority-revoked"}).status,64);
  assert.ok(!revoked.calls().some(args=>args[0]==="start"));
  assert.deepEqual(revoked.calls().slice(-2),[["stop","-t","25",id],["rm","-f",id]]);
});

test("Seasonal index acquires its exact secondary writer fence", { skip: process.platform !== "linux" }, t => {
  const f = fixture(t);
  const blocked = execFileSync("flock", ["-x",f.locks[3],process.execPath,"-e",
    `let r=require("child_process").spawnSync("/bin/sh",${JSON.stringify([f.file])});process.stdout.write(String(r.status));`],
    {env:{...f.env,TARKOVSTATS_NATIVE_JOB_ROLE:"index-seasonal"},encoding:"utf8",timeout:7000});
  assert.equal(blocked,"75");
  assert.deepEqual(f.calls(),[]);
});

test("an earlier native container fences a different role after cleanup failure", { skip: process.platform !== "linux" }, t => {
  const f = fixture(t);
  const result = f.run({TEST_MODE:"another-native-role",TARKOVSTATS_NATIVE_JOB_ROLE:"rank-all"});
  assert.equal(result.status,75,result.stderr);
  assert.match(result.stderr,/earlier native writer remains/);
  assert.ok(!f.calls().some(args=>["create","start","stop","rm"].includes(args[0])));
});
