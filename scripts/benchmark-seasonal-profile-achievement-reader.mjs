import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as pause } from "node:timers/promises";
import { distribution } from "./benchmark-rust-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";

export const sizes = [1, 4, 8];
export const iterations = 32;

export async function measure(backend, smoke) {
  assert.ok(["typescript", "rust"].includes(backend));
  assert.ok(smoke || process.platform === "linux", "benchmark only in Linux");
  const directory = mkdtempSync(join(tmpdir(), "seasonal-profile-reader-benchmark-"));
  const path = join(directory, "progression.db");
  Object.assign(process.env, { PROGRESSION_SQLITE_PATH: path, SEASONAL_PROFILE_ACHIEVEMENTS_BACKEND: backend });
  const { getPublishedSeasonalAchievementBaseline: getBaseline } = await import("../lib/seasonal/progression-db.ts");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  const writer = new DatabaseSync(path);
  const native = backend === "rust";
  let fullReads = 0;
  let installed = false;
  const prepare = DatabaseSync.prototype.prepare;
  const reports = [];

  try {
    initializeSeasonalSchema(writer);
    writer.exec("CREATE TABLE benchmark_activity(n INTEGER); INSERT INTO benchmark_activity VALUES(0)");
    const activity = writer.prepare("UPDATE benchmark_activity SET n = n+1");
    const insertPublication = writer.prepare("INSERT INTO progression_population_generations VALUES('seasonal',?,1,100,?)");
    const selectPublication = writer.prepare("INSERT INTO progression_population_current VALUES('seasonal',?,1,100)");
    const repair = writer.prepare("UPDATE progression_population_generations SET payload=? WHERE mode='seasonal' AND cycle_id=? AND generation=1");
    DatabaseSync.prototype.prepare = function (sql) {
      if (sql.startsWith("SELECT g.generation, g.generated_at, g.payload")) fullReads++;
      return prepare.call(this, sql);
    };
    installed = true;
    const achievements = Array.from({ length: 131 }, (_, i) => ({
      id: `test-achievement-${i}`, owners: i + 1, samplePct: i / 2,
      meanHours: 240 + i, stdHours: 30 + i % 9, earlyHours: 0, unlockHours: 0,
    }));
    const baseline = { eligibleN: 200, achievements };
    async function read(cycle, expectsMiss, expectedRows, eligibleN = 200) {
      const readsBefore = fullReads;
      const started = performance.now();
      const value = await getBaseline(cycle);
      const totalMs = performance.now() - started;
      assert.deepEqual(value, { eligibleN, achievements: expectedRows });
      assert.equal(fullReads - readsBefore, Number(expectsMiss && !native), "unexpected TypeScript full-publication read");
      const hash = createHash("sha256").update(JSON.stringify(value)).digest("hex");
      return { elapsedMs: smoke ? null : totalMs, hash };
    }

    for (const [i, sizeMiB] of sizes.entries()) {
      const cycle = `benchmark-${sizeMiB}`;
      const item = JSON.stringify({ kills: Array(16).fill(17), raids: 45, source: "synthetic" });
      const sizeBytes = smoke ? 4096 : sizeMiB * 1024 ** 2;
      const payload = JSON.stringify({ metrics: {}, riskBaselines: [], achievementBaseline: baseline }).slice(0, -1)
        + ',"timeline":[' + Array(Math.ceil(sizeBytes / (item.length + 1))).fill(item).join(",") + "]}";
      insertPublication.run(cycle, payload);
      selectPublication.run(cycle);
      const first = await read(cycle, true, achievements);
      for (const mode of ["miss", "hit"]) {
        const samples = [];
        for (let n = 0; n < (smoke ? 2 : iterations); n++) {
          if (!smoke) await pause(125);
          if (mode === "miss") activity.run();
          samples.push(await read(cycle, mode === "miss", achievements));
        }
        reports.push({ sizeMiB, payloadBytes: Buffer.byteLength(payload), mode, first, samples,
          readLatency: smoke ? null : distribution(samples.map(row => row.elapsedMs)) });
      }
      if (i === sizes.length - 1) {
        const updated = payload.replace('"eligibleN":200', '"eligibleN":201');
        assert.equal(repair.run(updated, cycle).changes, 1);
        await read(cycle, true, achievements, 201);
      }
    }
  } finally {
    if (installed) DatabaseSync.prototype.prepare = prepare;
    writer.close();
  }
  return { backend, smoke, reports, resources: smoke ? null : snapshotContainerResources() };
}

const [backend, flag] = process.argv.slice(2);
process.stdout.write(JSON.stringify(await measure(backend, flag === "--smoke"), null, 2) + "\n");
