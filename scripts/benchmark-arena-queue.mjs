// node --experimental-strip-types --experimental-sqlite scripts/benchmark-arena-queue.mjs
// Set RUST_BACKEND_BIN and RUST_COHORT_BIN to the binaries under test.
import { execFileSync, spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { mkdtempSync, rmSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { createArenaSeasonalFixture, ARENA_TEST_MODES } from "../tests/fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "../tests/fixtures/rust-cohort-data.mjs";
import { startRustBackend } from "../tests/fixtures/rust-seasonal-http.mjs";

if (process.argv[2] === "--worker") {
  // Model a busy single CPU without generating load on a real server.
  const child = spawn(process.argv[3], [], { stdio: ["pipe", "inherit", "inherit"] });
  for await (const line of createInterface({ input: process.stdin })) {
    if (JSON.parse(line).args[0].kind === "arena") await sleep(120);
    child.stdin.write(line + "\n");
  }
  child.stdin.end();
} else if (process.argv[2] === "--run") {
  const fixture = await createArenaSeasonalFixture("arena-queue-");
  let server;
  try {
    for (const arena_mode of ARENA_TEST_MODES) {
      fixture.seedArena(Array.from({ length: 100 }, (_, i) => ({ aid: i + 1, arena_mode })));
    }
    server = await startRustBackend({
      ARENA_BATCH_API_UPSTREAM: "web:3001", ARENA_COHORT_API_UPSTREAM: "web:3001",
      ARENA_UI_UPSTREAM: "web:3000", AVERAGE_PUBLICATIONS_ENABLED: "false",
      AVERAGE_PUBLICATION_SQLITE_PATH: join(fixture.directory, "queue.db"),
      RUST_COHORT_BIN: process.execPath,
      RUST_COHORT_ARGS: JSON.stringify(["--experimental-strip-types", fileURLToPath(import.meta.url), "--worker", rustCohortBinary()]),
    });
    const request = async (aid, batch) => {
      const start = performance.now();
      const path = batch ? "/batch?mode=arena" : "?mode=arena&arenaMode=overall";
      const res = await fetch(server.base + "/api/average/cohort" + path + "&aid=" + aid,
        { signal: AbortSignal.timeout(18000) });
      if (!res.headers.get("content-type")?.includes("json")) throw Error(path + " HTTP " + res.status);
      const body = await res.json();
      if (![200, 503].includes(res.status)) throw Error(JSON.stringify(body));
      return [res.status, body.unavailable?.length ?? 0, Math.round(performance.now() - start)];
    };
    if ((await request(100, false))[0] !== 200) throw Error(server.logs());
    for (let aid = 1; aid <= 13; aid += 4) {
      const batches = [request(aid, true), request(aid + 1, true)];
      await sleep(45);
      const singles = [request(aid + 2, false), request(aid + 3, false)];
      console.log(JSON.stringify(await Promise.all([...batches, ...singles])));
    }
  } finally {
    await server?.stop();
    fixture.close();
  }
} else {
  // The TS store keeps a SQLite handle until exit. Clean up after it exits on Windows.
  const root = resolve(tmpdir());
  const dir = mkdtempSync(join(root, "arena-benchmark-"));
  try {
    execFileSync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
      fileURLToPath(import.meta.url), "--run"], {
      stdio: "inherit", env: { ...process.env, TMPDIR: dir, TMP: dir, TEMP: dir },
    });
  } finally {
    if (dirname(dir) === root && basename(dir).startsWith("arena-benchmark-")) {
      rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
    }
  }
}
