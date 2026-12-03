import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
const output=process.argv[2];
const read=file=>JSON.parse(readFileSync(join(output,file),"utf8"));
const cap=512*1024**2;
let image;
const results=[1,2].map(round=>{
  const pair=["typescript","rust"].map(backend=>{
    const stem="publication-round"+round+"-"+backend;
    const report=read(stem+".json"), container=read(stem+".inspect.json");
    image??=report.imageId;
    assert.match(image,/^sha256:[a-f0-9]{64}$/);
    assert.equal(report.revision,"8b160d939df52ab1b66aa47c6d988847052538e5");
    assert.equal(report.backend,backend);
    assert.equal(report.imageId,image);
    assert.deepEqual([container.sourceRevision,container.imageId],[report.revision,image]);
    assert.deepEqual([container.exitCode,container.oomKilled,container.network,container.readOnly],[0,false,"none",true]);
    const databaseMount = container.mounts.filter(mount => mount.Destination === "/benchmark-data");
    assert.equal(databaseMount.length, 1);
    assert.equal(databaseMount[0].Type, "bind");
    assert.equal(databaseMount[0].RW, true);
    assert.ok(databaseMount[0].Source.endsWith("/" + stem + ".data"));
    assert.deepEqual([report.players,report.snapshotsPerPlayer,report.padding],[2000,24,2048]);
    assert.deepEqual(report.phases.map(p=>p.name),["initial","unchanged","one_percent"]);
    assert.deepEqual(report.phases.map(p => p.workerPhases[0]?.normalizedPlayers), [2000, 0, 20]);
    assert.deepEqual(report.phases.map(p => p.nodePublicationTransactions), Array(3).fill(backend === "typescript" ? 1 : 0));
    const {available,version,memory,cpu,memoryEvents}=report.resources;
    assert.ok(available); assert.equal(version,2);
    assert.deepEqual([memory.maxBytes,memory.swapMaxBytes,cpu.quotaUs/cpu.periodUs,memoryEvents.oomKill],[cap,0,0.5,0]);
    return report;
  });
  const [ts,rust]=pair;
  assert.deepEqual(ts.pragmas,rust.pragmas);
  assert.deepEqual([ts.node,ts.sqlite,ts.databaseBytes],[rust.node,rust.sqlite,rust.databaseBytes]);
  const phases=ts.phases.map((before,i)=>{
    const after=rust.phases[i];
    for(const field of ["canonicalPayloadHash","intervalsHash","aggregatesHash"]){
      assert.match(before[field],/^[a-f0-9]{64}$/); assert.equal(after[field],before[field],before.name+" "+field);
    }
    const metrics=phase=>{
      assert.equal(phase.workerPhases.length,1);
      const {refreshMs:aggregateMs,publishMs,normalizeMs}=phase.workerPhases[0];
      assert.ok([aggregateMs,publishMs,normalizeMs,phase.durationMs].every(ms=>Number.isFinite(ms)&&ms>=0));
      return {aggregateMs,publishMs,normalizeMs,totalMs:phase.durationMs};
    };
    return {phase:before.name,typescript:metrics(before),rust:metrics(after)};
  });
  return {round,revision:ts.revision,imageId:image,phases,resources:Object.fromEntries(pair.map(run=>[run.backend,{cpuUs:run.resources.cpu.usageUs,peakBytes:run.resources.memory.peakBytes}]))};
});
console.log(JSON.stringify(results,null,2));
