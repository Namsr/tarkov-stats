import assert from "node:assert/strict";

// Verify observations from inside the service, independently of the requested flags.
export function validateNativeEvidence(record, suite, environment) {
  assert.equal(record.kind, "systemd");
  assert.equal(record.suite, suite);
  assert.match(record.id, /^[a-f0-9]{32}$/);
  assert.match(record.digest, /^sha256:[a-f0-9]{64}$/);
  assert.match(record.sourceRevision, /^[a-f0-9]{40}$/);
  if (environment) {
    assert.equal(record.digest, environment.imageId);
    assert.equal(record.sourceRevision, environment.sourceRevision);
  }
  assert.equal(record.uid, 65534);
  assert.equal(record.gid, 65534);
  assert.equal(record.capabilities, "0000000000000000");
  assert.equal(record.noNewPrivileges, "1");
  assert.deepEqual(record.interfaces, ["lo"]);
  assert.equal(record.privateIPC, true);
  assert.equal(record.privateNetwork, true);
  assert.equal(record.pidsMax, 128);
  assert.equal(record.memory, (suite === "cohort" ? 384 : 896) * 1024 ** 2);
  assert.equal(record.swap, 0);
  assert.equal(record.cpus, 0.5);
  assert.ok(record.appOptions.includes("ro"));
  const expected = { "/tmp": suite === "persistent" ? 384 : 128 };
  if (suite !== "cohort") expected["/app/.next/cache"] = 32;
  assert.deepEqual(Object.keys(record.scratch).sort(), Object.keys(expected).sort());
  for (const [path, size] of Object.entries(expected)) {
    const disk = record.scratch[path];
    assert.equal(disk.type, "tmpfs");
    assert.equal(disk.bytes, size * 1024 ** 2);
    for (const flag of ["rw", "nodev", "nosuid", "noexec"]) assert.ok(disk.options.includes(flag));
    if (path !== "/tmp") assert.equal(disk.uid, record.uid);
  }
}

// CI passes the digest verified at download. Offline legacy reports have no such input.
export function trackRuntime(env = process.env) {
  const ids = new Set();
  let kind, digest, revision;
  return record => {
    kind ??= env.RUNTIME_DIGEST ? "systemd" : record.kind ?? "legacy";
    assert.equal(record.kind ?? "legacy", kind);
    if (kind !== "systemd") return;
    digest ??= env.RUNTIME_DIGEST || record.digest;
    revision ??= env.RUNTIME_DIGEST ? env.GITHUB_SHA : record.sourceRevision;
    assert.equal(record.digest, digest);
    assert.equal(record.sourceRevision, revision);
    assert.ok(!ids.has(record.id), "reused service invocation");
    ids.add(record.id);
  };
}
