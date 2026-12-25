import { readFileSync, statfsSync, statSync } from "node:fs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";
import { validateNativeEvidence } from "./native-evidence.mjs";

const read = path => readFileSync(path, "utf8").trim();
const status = read("/proc/self/status");
const group = snapshotContainerResources();
if (!group.available) throw new Error(group.reason);
const mounts = new Map(read("/proc/self/mountinfo").split("\n").map(line => {
  const [left, right] = line.split(" - ");
  const fields = left.split(" ");
  return [fields[4], { options: fields[5].split(","), type: right.split(" ")[0] }];
}));
const scratch = {};
for (const path of ["/tmp", "/app/.next/cache"]) {
  if (!mounts.has(path)) continue;
  const { bsize, blocks } = statfsSync(path);
  scratch[path] = { ...mounts.get(path), bytes: bsize * blocks, uid: statSync(path).uid };
}
const evidence = {
  kind: "systemd", suite: process.env.BENCHMARK_PROFILE, id: process.env.INVOCATION_ID,
  sourceRevision: read("/app/REVISION"), digest: process.env.BENCHMARK_IMAGE_ID,
  uid: process.getuid(), gid: process.getgid(), appOptions: mounts.get("/app").options, scratch,
  pidsMax: Number(read(group.path + "/pids.max")),
  memory: group.memory.maxBytes, swap: group.memory.swapMaxBytes,
  cpus: group.cpu.quotaUs / group.cpu.periodUs,
  capabilities: status.match(/^CapBnd:\s*(\w+)/m)?.[1],
  noNewPrivileges: status.match(/^NoNewPrivs:\s*(\d+)/m)?.[1],
  interfaces: read("/proc/net/dev").split("\n").slice(2).map(row => row.split(":")[0].trim()),
  privateIPC: statSync("/proc/self/ns/ipc").ino !== Number(process.env.HOST_IPC),
  privateNetwork: statSync("/proc/self/ns/net").ino !== Number(process.env.HOST_NET),
};
if (!process.env.HOST_IPC || !process.env.HOST_NET) throw new Error("Missing host namespace IDs");
validateNativeEvidence(evidence, process.env.BENCHMARK_PROFILE);
process.stderr.write("NATIVE_EVIDENCE " + JSON.stringify(evidence) + "\n");
globalThis[Symbol.for("tarkov.nativeIsolation")] = evidence.suite;
