import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { trackRuntime, validateNativeEvidence } from "../scripts/ci/native-evidence.mjs";
import { selectCiScope } from "../scripts/ci-scope.mjs";
import { plan as planApplicationShards, PARTS as APP_PARTS } from "../scripts/ci/run-app-shard.mjs";

test("CI selects the union of affected groups and keeps unknown changes on the full gate", () => {
  const counter = selectCiScope(["lib/home-counter-sampler.ts", "tests/public-index-coverage.test.ts"], "pull_request");
  assert.equal(counter.home_counter, true);
  assert.equal(counter.full, false);
  assert.equal(counter.benchmarks, false);
  const publications = selectCiScope([
    "ops/materialize-publications.sh", "rust/backend/README.md",
    "scripts/ci-scope.mjs", "tests/background-isolation.test.mjs",
  ], "pull_request");
  assert.equal(selectCiScope(["rust/backend/README.md"], "pull_request").image, false);
  assert.equal(publications.ops, true);
  assert.equal(publications.runtime_contract, true);
  assert.equal(publications.full, false);
  assert.equal(publications.benchmarks, false);
  const mixed = selectCiScope(["lib/home-counter.ts", "scripts/start-web.mjs", "components/SiteHeader.tsx", "ops/Caddyfile"], "pull_request");
  for (const key of ["home_counter", "ops", "proxy", "navigation", "arena_browser", "runtime_contract", "image"]) assert.equal(mixed[key], true, key);
  assert.equal(mixed.full, false);
  for (const path of ["package.json", "package-lock.json", "lib/db.ts", "rust/backend/src/main.rs", "tests/new.test.mjs", "new\nfile.ts"]) {
    const scope = selectCiScope(["lib/home-counter.ts", path], "pull_request");
    for (const key of ["full", "benchmarks", "runtime_contract", "arena_browser", "image"]) assert.equal(scope[key], true, path + ":" + key);
  }
});

test("CI scopes AXIS seasons with shared store callers and composes mixed changes", () => {
  const axisPaths = ["lib/axis-seasons.ts", "lib/admin/axis-league-db.ts", "tests/axis-league.test.mjs"];
  for (const event of ["pull_request", "push"]) {
    for (const paths of axisPaths.map(path => [path]).concat([axisPaths])) {
      const scope = selectCiScope(paths, event);
      assert.equal(scope.axis_seasons, true);
      assert.equal(scope.image, true);
      for (const key of ["full", "benchmarks", "runtime_contract", "arena_browser"]) assert.equal(scope[key], false, key);
    }
    const mixed = selectCiScope([...axisPaths, "scripts/ci-scope.mjs", ".github/workflows/vps-image.yml", "tests/background-isolation.test.mjs"], event);
    assert.equal(mixed.full, false);
    assert.equal(mixed.axis_seasons, true);
    assert.equal(mixed.ops, true);
    assert.equal(mixed.runtime_contract, true);
    assert.equal(mixed.benchmarks, false);
    assert.equal(mixed.arena_browser, false);
    for (const path of ["package.json", "lib/axis-history.ts", "lib/axis-win-probability.ts", "rust/backend/src/axis_stats.rs"]) {
      const scope = selectCiScope([...axisPaths, path], event);
      assert.equal(scope.full, true, path);
      assert.equal(scope.benchmarks, true, path);
    }
  }
});

test("CI scopes Seasonal parser changes without skipping the runtime image", () => {
  const paths = ["lib/seasonal-upstream.ts", "tests/seasonal-profile-service.test.ts", "tests/seasonal-upstream.test.mjs"];
  for (const event of ["pull_request", "push"]) {
    for (const changed of [...paths.map(path => [path]), paths]) {
      const scope = selectCiScope(changed, event);
      assert.equal(scope.seasonal_profile, true);
      assert.equal(scope.image, true);
      for (const key of ["full", "benchmarks", "arena_browser", "persistent_benchmark", "runtime_contract"]) {
        assert.equal(scope[key], false, key);
      }
    }
    const mixed = selectCiScope([...paths, "ops/Caddyfile"], event);
    for (const key of ["seasonal_profile", "image", "proxy", "arena_browser"]) assert.equal(mixed[key], true, key);
    assert.equal(mixed.full, false);
    assert.equal(selectCiScope([...paths, "app/api/player/profile/route.ts"], event).full, true);
  }
});

test("CI runs the timeline image and its HTTP tests without unrelated benchmarks", () => {
  const paths = ["app/api/progression/timeline/route.ts", "lib/compressed-json-response.ts",
    "tests/compressed-json-response.test.ts", "tests/progression-timeline.test.ts",
    "tests/rust-progression-timeline-http.test.mjs"];
  for (const event of ["pull_request", "push"]) {
    for (const changed of [...paths.map(path => [path]), paths]) {
      const scope = selectCiScope(changed, event);
      assert.equal(scope.progression_timeline, true);
      assert.equal(scope.image, true);
      for (const key of ["full", "benchmarks", "persistent_benchmark", "arena_browser"]) {
        assert.equal(scope[key], false, key);
      }
    }
    assert.equal(selectCiScope([...paths, "package.json"], event).full, true);
    assert.equal(selectCiScope([...paths, "rust/backend/src/main.rs"], event).full, true);
  }
});

test("CI selects population-only checks and expands them when the shared worker changes", () => {
  const paths = ["rust/cohort-worker/src/population.rs", "tests/rust-population.test.mjs", "tests/risk-latency.test.mjs"];
  for (const event of ["pull_request", "push"]) {
    const population = selectCiScope(paths, event);
    for (const key of ["cohort_worker", "persistent_benchmark", "risk_test", "image"]) assert.equal(population[key], true, key);
    for (const key of ["full", "benchmarks", "arena_browser", "runtime_contract"]) assert.equal(population[key], false, key);
    for (const path of ["rust/cohort-worker/src/main.rs", "rust/cohort-worker/Cargo.toml", "rust/cohort-worker/Cargo.lock"]) {
      const shared = selectCiScope([...paths, path], event);
      for (const key of ["cohort_worker", "persistent_benchmark", "benchmarks", "arena_browser", "runtime_contract"]) assert.equal(shared[key], true, key);
      assert.equal(shared.full, false);
    }
    const fallback = selectCiScope([...paths, "lib/db.ts"], event);
    assert.equal(fallback.full, true);
    assert.equal(fallback.persistent_benchmark, true);
  }
  assert.equal(selectCiScope(["tests/risk-latency.test.mjs"], "pull_request").cohort_worker, false);
});

test("CI retains full manual and missing-diff runs, and builds every deployed main revision", () => {
  for (const paths of [null, []]) assert.equal(selectCiScope(paths, "pull_request").full, true);
  assert.equal(selectCiScope(["lib/home-counter.ts"], "workflow_dispatch").full, true);
  const docs = selectCiScope(["docs/architecture.md", "README.md"], "pull_request");
  assert.equal(docs.full, false);
  assert.equal(docs.image, false);
  assert.equal(selectCiScope(["README.md"], "push").image, true);
  const ci = selectCiScope([".github/workflows/vps-image.yml", "scripts/ci-scope.mjs", "tests/background-isolation.test.mjs"], "pull_request");
  assert.equal(ci.ops, true);
  assert.equal(ci.runtime_contract, true);
  assert.equal(ci.full, false);
  const fixtureTests = selectCiScope(["tests/rust-arena-browser-lifecycle.test.mjs"], "pull_request");
  assert.equal(fixtureTests.proxy, true);
  assert.equal(fixtureTests.arena_browser, false);
  for (const path of ["ops/Caddyfile", "scripts/serve-rust-arena-benchmark.mjs", "scripts/benchmark-rust-arena-browser.mjs"]) {
    assert.equal(selectCiScope([path], "pull_request").arena_browser, true);
  }
});

test("CI selector consumes NUL-delimited paths and writes only boolean step outputs", async () => {
  const dir = await mkdtemp(join(tmpdir(), "ci-scope-"));
  try {
    const paths = join(dir, "paths");
    const output = join(dir, "output");
    await writeFile(paths, "lib/home-counter-sampler.ts\0scripts/start-web.mjs\0");
    execFileSync(process.execPath, ["scripts/ci-scope.mjs", paths], {
      env: { ...process.env, GITHUB_EVENT_NAME: "pull_request", GITHUB_OUTPUT: output },
      timeout: 10_000,
    });
    const values = Object.fromEntries((await readFile(output, "utf8")).trim().split("\n").map(line => line.split("=")));
    assert.equal(values.home_counter, "true");
    assert.equal(values.ops, "true");
    assert.equal(values.full, "false");
    assert.equal(values.benchmarks, "false");
    assert.ok(Object.values(values).every(value => value === "true" || value === "false"));
  } finally { await rm(dir, { recursive: true, force: true }); }
});

test("workflow keeps scoped tests, full fallback and native runtime validation wired to the selector", async () => {
  const workflow = (await readFile(".github/workflows/vps-image.yml", "utf8")).replaceAll("\r\n", "\n");
  assert.doesNotMatch(workflow, /ui_proxy_only/);
  assert.match(workflow, /node scripts\/ci-scope\.mjs "\$RUNNER_TEMP\/check-paths"/);
  assert.match(workflow, /else\s+node scripts\/ci-scope\.mjs/);
  assert.match(workflow, /  app_shard:\s+name: Application suite/);
  assert.match(workflow, /RUST_PROGRESSION_POPULATION_PARITY: "1"\s+PART: .*matrix.part.*\s+run: node scripts\/ci\/run-app-shard.mjs "\$PART"/);
  assert.match(workflow, /APP_SHARDS: .*needs.app_shard.result/);
  assert.match(workflow, /test "\$APP_SHARDS" = success/);
  assert.match(workflow, /home_counter == 'true'\s+run: node .*tests\/public-index-coverage\.test\.ts tests\/home-showcase-mode\.test\.mjs/);
  assert.match(workflow, /ops == 'true'\s+run: node .*tests\/background-isolation\.test\.mjs tests\/deploy-wrapper\.test\.mjs/);
  const timelineStep = workflow.match(/- name: Run the affected progression timeline tests\n([\s\S]*?)(?=\n      - )/);
  assert.ok(timelineStep);
  assert.match(timelineStep[1], /full != 'true' && needs\.scope\.outputs\.progression_timeline == 'true'/);
  assert.match(timelineStep[1], /npm run rust:build[\s\S]*?npm run rust:backend:build/);
  assert.match(timelineStep[1], /tests\/compressed-json-response\.test\.ts tests\/progression-timeline\.test\.ts tests\/rust-progression-timeline-http\.test\.mjs/);
  const axisStep = workflow.match(/- name: Run the affected AXIS season and shared store tests\n([\s\S]*?)(?=\n      - )/);
  assert.ok(axisStep);
  assert.match(axisStep[1], /full != 'true' && needs\.scope\.outputs\.axis_seasons == 'true'/);
  // Every existing test that imports the shared store or season detector belongs
  // in this group, including auth, access and submission callers outside history.
  for (const file of ["axis-league", "axis-player-profile", "axis-league-routes", "axis-win-probability", "axis-access", "axis-history-access", "axis-match-submission", "axis-submission-storage", "axis-discord-submission", "axis-ocr-context", "client-axis-league", "auth-session"]) {
    assert.ok(axisStep[1].includes(`tests/${file}.test.mjs`), file);
  }
  assert.match(workflow, /if: needs\.scope\.outputs\.image == 'true'/);
  for (const [suite, name] of [
    ["cohort", "Benchmark isolated TypeScript and Rust API workloads"],
    ["http", "Benchmark production Next and Rust HTTP endpoints"],
    ["persistent", "Compare isolated production Regular and PvE population APIs"],
    ["arena", "Compare Arena interfaces on the isolated Linux browser runner"],
  ]) {
    assert.ok(workflow.includes(`name: ${name}\n        if: matrix.suite == '${suite}'`));
    assert.ok(workflow.includes(`if: always() && matrix.suite == '${suite}'`));
  }
  assert.match(workflow, /needs: \[scope, checks, native, native_checks, ui_checks, ui_contract, image, benchmark, release\]/);
  assert.match(workflow, /fail-fast: false\s+matrix:\s+suite: .*fromJSON\(needs.image.outputs.suites\)/);
  assert.doesNotMatch(workflow, /docker|web\.tar\.gz|contents: write|gh release/i);
  assert.match(workflow, /echo "\$DIGEST  runtime.tar.zst" \| sha256sum --check/);
  assert.match(workflow, /uses: \.\/\.github\/workflows\/native-ocr-staging.yml/);
  assert.match(workflow, /bash scripts\/ci\/compat-runtime.sh/);
  assert.match(workflow, /name: Run the affected Rust worker and HTTP tests[\s\S]*?npm run rust:test[\s\S]*?tests\/rust-persistent-http\.test\.mjs/);
  assert.match(workflow, /risk_test == 'true'\s+run: node .*tests\/risk-latency\.test\.mjs/);

});

const shell = process.platform === "win32"
  ? resolve(execFileSync("git", ["--exec-path"], { encoding: "utf8" }).trim(), "../../../bin/bash.exe") : "/bin/bash";
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

test("parallel CI selects independent suites and refuses incomplete release checks", async () => {
  const workflow = (await readFile(".github/workflows/vps-image.yml", "utf8")).replaceAll("\r\n", "\n");
  const scripts = JSON.parse(await readFile("package.json", "utf8")).scripts;
  const jobs = Object.fromEntries(Array.from(workflow.matchAll(/^  (\w+):\n((?:    .*\n)+)/gm),
    ([, key, body]) => [key, body]));
  assert.match(jobs.image_cold, /needs: \[scope, cache_probe, backend_release, worker_release, ui, next_base\]/);
  assert.match(jobs.image, /needs: \[scope, cache_probe, image_cold, backend_release, worker_release, ui, next_base\]/);
  assert.match(jobs.cache_probe, /bash scripts\/ci\/exact-runtime-cache.sh restore/);
  assert.match(jobs.cache_probe, /bash scripts\/ci\/smoke-runtime.sh/);
  assert.match(jobs.image_cold, /bash scripts\/ci\/smoke-runtime.sh/);
  assert.match(jobs.image_cold, /bash scripts\/ci\/exact-runtime-cache.sh seal/);
  assert.match(jobs.tests, /needs: \[scope, native, ui, ui_contract, backend_release, worker_release\]/);
  assert.match(jobs.benchmark, /needs: \[image, benchmark_shard, fast_benchmark_shard\]/);
  assert.match(jobs.benchmark, /needs.benchmark_shard.result == 'success'/);
  assert.ok(jobs.benchmark.includes("if: matrix.suite == 'arena'"));
  assert.ok(jobs.benchmark.includes("name: bench-shard-${{ github.run_id }}-${{ github.run_attempt }}-arena-all"));
  assert.ok(jobs.benchmark.includes("path: ${{ runner.temp }}/bench-shards/bench-shard-${{ github.run_id }}-${{ github.run_attempt }}-arena-all"));

  assert.match(jobs.benchmark_shard, /include: .*fromJSON\(needs.image_cold.outputs.shards\)/);
  assert.match(jobs.fast_benchmark_shard, /include: .*fromJSON\(needs.cache_probe.outputs.shards\)/);
  assert.match(jobs.benchmark, /needs.fast_benchmark_shard.result == 'success'/);
  // Both paths must run byte-for-byte identical verification and workload steps.
  const slowSteps = jobs.benchmark_shard.split("    steps:\n")[1].replaceAll("needs.image_cold.outputs.", "needs.runtime.outputs.");
  const fastSteps = jobs.fast_benchmark_shard.split("    steps:\n")[1].replaceAll("needs.cache_probe.outputs.", "needs.runtime.outputs.");
  assert.equal(slowSteps.trim(),fastSteps.trim());
  const imageGate = jobs.image.split("run: |\n")[1];
  for (const [hit, probe, cold, suites, digest, ok, inputs="success,success,success,success", match=true] of [
    ["true","success","skipped",'["persistent"]',"a".repeat(64),true],
    ["false","success","success",'["persistent"]',"a".repeat(64),true],
    ["true","success","success",'["persistent"]',"a".repeat(64),false],
    ["false","success","skipped",'["persistent"]',"a".repeat(64),false],
    ["garbage","success","success",'["persistent"]',"a".repeat(64),false],
    ["true","failure","skipped",'["persistent"]',"a".repeat(64),false],
    ["true","success","skipped",'["persistent"]',"a".repeat(64),false,"failure,success,success,success"],
    ["true","success","skipped",'["persistent"]',"a".repeat(64),false,"success,success,success,success",false],
    ["true","success","skipped",'["persistent"]',"bad",false],
    ["false","success","success","[]","",true],
  ]) {
    const result = spawnSync(shell, ["-e", "-c", imageGate], {env:{...process.env,HIT:hit,PROBE_RESULT:probe,BUILD_INPUTS:inputs,CACHED_BINARIES:Array(5).fill("a".repeat(64)).join(","),FRESH_BINARIES:Array(5).fill((match?"a":"b").repeat(64)).join(","),CACHED_NODE:"v22.1.0",FRESH_NODE:"v22.1.0",COLD_RESULT:cold,SUITES:suites,DIGEST:digest,ARTIFACT:"comparison-1-1",GITHUB_RUN_ID:"1",GITHUB_RUN_ATTEMPT:"1"}});
    assert.ifError(result.error);
    assert.equal(result.status===0,ok,[hit,probe,cold,digest].join(","));
  }
  assert.match(jobs.checks, /needs: \[scope, static, audit, tests, app_shard, native_checks, ui_checks\]/);
  const qualityGate = jobs.checks.split("run: |\n")[1];
  for (const [results, full, shards, ok, image = "true", nativeChecks = "success", uiChecks = "success"] of [
    ["success,success,success,success", "true", "success", true],
    ["success,success,success,success", "true", "skipped", false],
    ["success,success,success,success", "true", "failure", false],
    ["success,success,success,success", "false", "skipped", true],
    ["success,success,success,success", "", "skipped", false],
    ["success,success,success,success", "false", "skipped", true, "false", "skipped", "skipped"],
    ["success,success,success,success", "true", "success", false, "true", "failure", "success"],
    ["success,success,success,success", "true", "success", false, "true", "success", "skipped"],
    ["success,success,success,success", "false", "skipped", false, "false", "success", "skipped"],
    ["success,success,success,success", "false", "success", false],
    ["success,failure,success,success", "true", "success", false],
    ["success,success,success,skipped", "true", "success", false],
  ]) {
    const result = spawnSync(shell, ["-e", "-c", qualityGate], { env: { ...process.env, RESULTS: results, FULL: full, APP_SHARDS: shards, IMAGE: image, NATIVE_CHECKS: nativeChecks, UI_CHECKS: uiChecks } });
    assert.ifError(result.error);
    assert.equal(result.status === 0, ok, results);
  }
  for (const key of ["native", "ui", "ui_contract", "backend_release", "worker_release"]) {
    assert.ok(jobs.tests.includes("name: ${{ needs." + key + ".outputs.artifact }}"));
    assert.ok(jobs.tests.includes("tar -xf " + key + ".tar"));
  }
  assert.ok(jobs.native.includes("run: npm run rust:axis:build"));
  assert.match(jobs.native, /cargo build --locked --manifest-path rust\/backend\/Cargo.toml/);
  for (const script of ["rust:axis:test", "rust:test"]) assert.ok(jobs.native_checks.includes("run: npm run " + script), script);
  assert.match(jobs.native_checks, /cargo test --locked --manifest-path rust\/backend\/Cargo.toml/);
  for (const key of ["native", "native_checks", "ui_checks"]) {
    for (const field of ["DEV", "TEST"]) {
      assert.ok(jobs[key].includes("CARGO_PROFILE_" + field + "_DEBUG: line-tables-only"));
      assert.ok(jobs[key].includes("CARGO_PROFILE_" + field + '_DEBUG_ASSERTIONS: "true"'));
      assert.ok(jobs[key].includes("CARGO_PROFILE_" + field + '_OVERFLOW_CHECKS: "true"'));
    }
  }
  for (const script of ["rust:leaderboard:wasm", "rust:ui:build"]) {
    assert.ok(jobs.ui.includes("run: npm run " + script), script);
  }
  assert.match(jobs.backend_release, /cargo build --release --locked --manifest-path rust\/backend\/Cargo.toml/);
  assert.match(jobs.worker_release, /cargo build --release --locked --manifest-path rust\/cohort-worker\/Cargo.toml/);
  assert.match(jobs.ui_checks, /cargo clippy --locked --all-targets --features ssr/);
  assert.match(jobs.ui_checks, /cargo clippy --locked --lib --features hydrate --target wasm32-unknown-unknown/);
  assert.match(jobs.ui_checks, /cargo test --locked --features ssr/);
  assert.match(jobs.ui_contract, /cargo build --locked --release --example ui-contract/);
  assert.match(jobs.next_base, /bash scripts\/ci\/compat-runtime.sh prepare/);
  assert.match(jobs.ocr_backend, /bash scripts\/build-native-site.sh backend/);
  assert.match(jobs.ocr_assets, /bash scripts\/build-native-site.sh assets/);
  assert.match(jobs.release, /needs: \[scope, ocr_backend, ocr_assets, worker_release\]/);
  for (const [part, job] of [["backend","ocr_backend"],["assets","ocr_assets"],["worker","worker_release"]]) {
    assert.ok(jobs.release.includes(part + "_artifact: ${{ needs." + job + ".outputs.artifact }}"));
  }
  assert.match(jobs.image_cold, /bash scripts\/ci\/compat-runtime.sh attach/);
  assert.match(jobs.image_cold, /echo "\$BASE_DIGEST  next-base.tar.zst" \| sha256sum --check/);
  assert.deepEqual(scripts.pretest.split(" && "), ["npm run precheck:native", "npm run precheck:ui", "npm run precheck:node"]);
  const plan = workflow.split("id: plan\n")[1].split("node -e '")[1].split("' >>")[0];
  for (let mask = 0; mask < 8; mask++) {
    const result = spawnSync(process.execPath, ["-e", plan], { encoding: "utf8",
      env: { ...process.env, HTTP: String(!!(mask & 1)), PERSISTENT: String(!!(mask & 2)), ARENA: String(!!(mask & 4)) } });
    assert.equal(result.status, 0, result.stderr);
    const [suites, shards] = result.stdout.trim().split("\n");
    assert.deepEqual(JSON.parse(suites.slice("suites=".length)), [
      ...(mask & 1 ? ["cohort", "http"] : []), ...(mask & 2 ? ["persistent"] : []), ...(mask & 4 ? ["arena"] : []),
    ]);
    assert.deepEqual(JSON.parse(shards.slice("shards=".length)), [
      ...(mask & 1 ? ["regular", "pve", "arena", "seasonal"].map(part => ({suite: "cohort", part})) : []),
      ...(mask & 1 ? ["1", "2"].map(part => ({suite: "http", part})) : []),
      ...(mask & 2 ? ["1", "2"].map(part => ({suite: "persistent", part})) : []),
      ...(mask & 4 ? [{suite: "arena", part: "all"}] : []),
    ]);
  }
  const gate = workflow.split("Require every selected check before releasing")[1].split("run: |\n")[1].split("\n      - uses:")[0];
  for (const [suites, benchmark, image, ok, release = "success", event = "pull_request", native = "success", ui = "success", contract = "success", nativeChecks = "success"] of [
    ["[]", "skipped", "success", false, "failure"],
    ["[]", "skipped", "success", false, "skipped"],
    ["[]", "skipped", "success", true, "skipped", "push"],
    ["[]", "skipped", "success", true], ['["arena"]', "success", "success", true],
    ['["http"]', "failure", "success", false], ['["http"]', "skipped", "success", false],
    ["[]", "skipped", "failure", false], ["", "success", "success", false],
    ["[]", "skipped", "success", false, "success", "pull_request", "failure"],
    ["[]", "skipped", "success", false, "success", "pull_request", "success", "skipped"],
    ["[]", "skipped", "success", false, "success", "pull_request", "success", "success", "failure"],
    ["[]", "skipped", "success", false, "success", "pull_request", "success", "success", "success", "failure"],
  ]) {
    const result = spawnSync(shell, ["-e", "-c", gate], { encoding: "utf8",
      env: { ...process.env, GITHUB_EVENT_NAME: event, RELEASE: release, CHECKS: "success", IMAGE: image, NATIVE: native, NATIVE_CHECKS: nativeChecks, UI_CHECKS: ui, UI_CONTRACT: contract, SUITES: suites, BENCHMARK: benchmark } });
    assert.ifError(result.error);
    assert.equal(result.status === 0, ok, result.stderr);
  }
});

test("CI shards preserve the exact npm test registry, arguments and all prechecks", async () => {
  const {scripts} = JSON.parse(await readFile("package.json", "utf8"));
  const workflow = (await readFile(".github/workflows/vps-image.yml", "utf8")).replaceAll("\r\n", "\n");
  assert.ok(workflow.includes("part: [" + APP_PARTS.join(", ") + "]"));
  const parts = planApplicationShards(scripts);
  const files = Object.values(parts).flatMap(part => part.files ?? []);
  const expectedFiles = scripts.test.split(/\s+/).filter(v => /\.test\.(mjs|ts)$/.test(v));
  assert.deepEqual(files.sort(), expectedFiles.sort());
  for (const part of Object.values(parts).filter(part => part.files)) assert.deepEqual(part.args, ["--experimental-strip-types", "--test", "--test-concurrency=8"]);
  const names = Object.values(parts).flatMap(part => part.npm ?? []);
  assert.deepEqual(names.sort(), scripts["precheck:node"].split(" && ").map(v => v.slice("npm run ".length)).sort());
  assert.throws(() => planApplicationShards({...scripts, test: scripts.test+" tests/achievement-tempo.test.mjs"}));
  assert.throws(() => planApplicationShards({...scripts, test: scripts.test+" && echo success"}));
});

test("CI packages the same checked native release with all three inputs, without changing direct standalone builds", async () => {
  const script = await readFile("scripts/build-native-site.sh", "utf8");
  const workflow = await readFile(".github/workflows/native-ocr-staging.yml", "utf8");
  assert.match(script, /phase="\$\{1:-all\}"/);
  assert.match(script, /\$phase == all \|\| \$phase == backend/);
  assert.match(script, /--features axis-ocr-onnx,axis-ocr-vips --bin tarkov-backend/);
  assert.match(script, /--bin tarkov-cohort-worker --bin tarkov-leaderboard/);
  assert.match(script, /npm run rust:ui:build/);
  assert.match(script, /python3 scripts\/package-rust-site.py/);
  for (const name of ["backend", "assets", "worker"]) {
    assert.ok(workflow.includes("name: ${{ inputs." + name + "_artifact }}"));
  }
  assert.match(workflow, /if: inputs.backend_artifact == ''\s+run: bash scripts\/build-native-site.sh\s/);
  assert.match(workflow, /if: inputs.backend_artifact != ''\s+run: bash scripts\/build-native-site.sh package/);
  assert.match(workflow, /sha256sum --quiet --strict --check SHA256SUMS/);
  assert.match(workflow, /node scripts\/smoke-native-ocr.mjs/);
});

test("CI benchmark aggregation rejects missing shard, truncated Arena evidence and wrong revision", {skip: process.platform !== "linux"}, async () => {
  const temp = await mkdtemp(join(tmpdir(), "ci-bench-shards-"));
  const sha = "a".repeat(40), digest = "sha256:" + "b".repeat(64);
  const input = join(temp, "inputs"), dir = join(input, "bench-shard-1-1-arena-all"), evidence = join(dir, "evidence");
  const script = resolve("scripts/ci/aggregate-benchmark.sh");
  const env = {...process.env, GITHUB_ACTIONS: "true", GITHUB_RUN_ID: "1", GITHUB_RUN_ATTEMPT: "1", GITHUB_SHA: sha, RUNTIME_DIGEST: digest};
  let index = 0;
  const run = (suite) => spawnSync("bash", [script, suite, input, join(temp, String(++index))], {env, encoding:"utf8"});
  try {
    await mkdir(input);
    assert.notEqual(run("arena").status, 0);
    assert.notEqual(run("cohort").status, 0);
    await mkdir(evidence, {recursive:true});
    const provenance = {runtimeDigest:digest, sourceRevision:sha, execution:"native"};
    const report = {failure:null, samples:Array(20).fill({}), functional:[{},{}], warmups:[{},{}], versions:{imageId:digest,head:sha}};
    await writeFile(join(dir,"image-provenance.json"), JSON.stringify(provenance));
    await writeFile(join(evidence,"raw.json"), JSON.stringify(report));
    for (const name of ["summary.md","next.png","rust.png"]) await writeFile(join(evidence,name), "synthetic gate fixture");
    const positive = run("arena");
    assert.equal(positive.status, 0, positive.stderr);
    await writeFile(join(evidence,"raw.json"), JSON.stringify({...report, samples:report.samples.slice(1)}));
    assert.notEqual(run("arena").status, 0);
    await writeFile(join(evidence,"raw.json"), JSON.stringify(report));
    await writeFile(join(dir,"image-provenance.json"), JSON.stringify({...provenance,sourceRevision:"c".repeat(40)}));
    assert.notEqual(run("arena").status, 0);
  } finally { await rm(temp,{recursive:true,force:true}); }
});

test("exact release workspace cache refuses a changed source tree", {skip: process.platform !== "linux"}, async () => {
  const temp = await mkdtemp(join(tmpdir(),"exact-release-cache-"));
  const script = resolve("scripts/ci/exact-release-cache.sh");
  const env = {...process.env, GITHUB_ACTIONS:"true", GITHUB_OUTPUT:join(temp,"out")};
  const git = (...args) => execFileSync("git",args,{cwd:temp,encoding:"utf8"}).trim();
  const run = (mode) => spawnSync("bash",[script,mode,"backend"],{cwd:temp,env,encoding:"utf8"});
  try {
    git("init","-q"); git("config","user.name","CI fixture"); git("config","user.email","ci@example.invalid");
    await writeFile(join(temp,"source.rs"),"fn main() {}\n");
    git("add","source.rs"); git("commit","-qm","fixture");
    env.GITHUB_SHA = git("rev-parse","HEAD");
    assert.equal(run("key").status,0);
    env.EXACT_KEY=(await readFile(env.GITHUB_OUTPUT,"utf8")).trim().slice(4);
    await mkdir(join(temp,"rust/backend/target/release"),{recursive:true});
    await writeFile(join(temp,"rust/backend/target/release/tarkov-backend"),"fixture binary",{mode:0o755});
    assert.equal(run("seal").status,0);
    assert.equal(run("restore").status,0);
    await writeFile(join(temp,"source.rs"),"fn main() { println!(\"changed\"); }\n");
    git("add","source.rs"); git("commit","-qm","changed source");
    env.GITHUB_SHA = git("rev-parse","HEAD");
    assert.notEqual(run("restore").status,0);
    assert.equal(git("status","--short").startsWith("M"),false);
  } finally { await rm(temp,{recursive:true,force:true}); }
});

test("exact runtime cache accepts only a matching tree and verified prior archive", {skip: process.platform !== "linux"}, async () => {
  const temp=await mkdtemp(join(tmpdir(),"exact-runtime-cache-"));
  const script=resolve("scripts/ci/exact-runtime-cache.sh");
  const env={...process.env,GITHUB_ACTIONS:"true",GITHUB_OUTPUT:join(temp,"out"),RUNNER_TEMP:join(temp,"runner")};
  const git=(...args)=>execFileSync("git",args,{cwd:temp,encoding:"utf8"}).trim();
  const run=mode=>spawnSync("bash",[script,mode],{cwd:temp,env,encoding:"utf8"});
  const comparison=join(env.RUNNER_TEMP,"comparison");
  try {
    git("init","-q"); git("config","user.name","CI fixture"); git("config","user.email","ci@example.invalid");
    await writeFile(join(temp,"source"),"exact tree");
    git("add","source"); git("commit","-qm","fixture");
    const built=env.GITHUB_SHA=git("rev-parse","HEAD");
    assert.equal(run("key").status,0);
    env.EXACT_KEY=(await readFile(env.GITHUB_OUTPUT,"utf8")).trim().slice(4);
    await mkdir(comparison,{recursive:true});
    await writeFile(join(comparison,"REVISION"),built+"\n");
    assert.equal(run("identify").status,0);
    execFileSync("tar",["-I","zstd","-cf",join(env.RUNNER_TEMP,"runtime.tar.zst"),"-C",comparison,"."]);
    assert.equal(run("seal").status,0);
    await rm(comparison,{recursive:true});
    git("commit","--allow-empty","-qm","identical tree retry");
    env.GITHUB_SHA=git("rev-parse","HEAD");
    const restored=run("restore");
    assert.equal(restored.status,0,restored.stderr);
    assert.equal((await readFile(join(comparison,"REVISION"),"utf8")).trim(),env.GITHUB_SHA);
    assert.equal((await readFile(join(comparison,"BUILT_REVISION"),"utf8")).trim(),built);
    await rm(comparison,{recursive:true});
    await writeFile(join(temp,".ci-runtime-cache","digest"),"0".repeat(64)+"\n");
    assert.notEqual(run("restore").status,0);
    await writeFile(join(temp,"source"),"different tree");
    git("add","source"); git("commit","-qm","different tree");
    env.GITHUB_SHA=git("rev-parse","HEAD");
    assert.notEqual(run("restore").status,0);
  } finally { await rm(temp,{recursive:true,force:true}); }
});

test("VPS containers leave host headroom and all offline jobs use the shared budget", async () => {
  const compose = await readFile("ops/docker-compose.vps.yml", "utf8");
  const web = compose.slice(compose.indexOf("  web:"), compose.indexOf("  worker:"));
  const worker = compose.slice(compose.indexOf("  worker:"), compose.indexOf("  caddy:"));
  assert.match(web, /WEB_BACKGROUND_WORKERS: "false"/);
  // The dedicated service owns the sampler in this deployment; the web child is
  // only the fallback for composes that predate that service.
  assert.match(web, /HOME_COUNTER_SAMPLER: "false"/);
  assert.match(web, /mem_limit: 896m/);
  assert.match(web, /memswap_limit: 1152m/);
  assert.match(web, /^\s+- \/tmp:size=64m$/m);
  assert.match(web, /^\s+- \/app\/\.next\/cache:uid=1001,gid=1001,mode=0700,size=256m$/m);
  assert.match(worker, /cgroup_parent: tarkovstats-background.slice/);
  assert.match(worker, /mem_limit: 512m/);
  assert.match(worker, /memswap_limit: 768m/);
  assert.doesNotMatch(worker, /^\s+(ports|expose|build|depends_on):/m);
  assert.match(worker, /profiles: \["background"\]/);
  assert.match(compose, /worker: &background-worker/);
  assert.match(compose, /axis-league:\s+<<: \*background-worker\s+profiles: \[\]/);
  assert.match(web, /depends_on:\s+- axis-league/);
  assert.match(compose, /home-counter-sampler:\s+<<: \*background-worker\s+profiles: \[\]/);
  assert.match(web, /- home-counter-sampler/);
  assert.match(compose, /command: \["node", "--experimental-strip-types", "--experimental-sqlite", "scripts\/sample-home-coverage\.mjs"\]/);
  const dockerfile = await readFile("Dockerfile", "utf8");
  assert.match(dockerfile, /COPY .*scripts\/sample-home-coverage\.mjs/);
  // The web container also samples the counter, so an outdated compose file
  // cannot leave the public total frozen until the next index swap.
  assert.match(dockerfile, /ENV HOME_COUNTER_SAMPLER=true/);
  const startup = await readFile("scripts/start-web.mjs", "utf8");
  assert.match(startup, /HOME_COUNTER_SAMPLER === "true"/);
  assert.match(startup, /"scripts\/sample-home-coverage\.mjs"/);
  const slice = await readFile("ops/systemd/tarkovstats-background.slice", "utf8");
  assert.match(slice, /^MemoryMax=512M$/m);
  assert.match(slice, /^MemorySwapMax=256M$/m);
  assert.match(slice, /^CPUQuota=50%$/m);
  assert.match(slice, /^IOReadBandwidthMax=\/dev\/vda 8M$/m);
  assert.match(slice, /^IOWriteBandwidthMax=\/dev\/vda 4M$/m);
  for (const name of ["arena", "pve", "regular", "seasonal"]) {
    const unit = await readFile(`ops/systemd/tarkovstats-${name}-profile-sync.service`, "utf8");
    assert.match(unit, /tarkovstats-run-background .* worker nice -n 19 node/);
    assert.doesNotMatch(unit, /compose .*exec/);
  }
  for (const name of ["arena", "pve", "player", "seasonal"]) {
    const unit = await readFile(`ops/systemd/tarkovstats-${name}-index-sync.service`, "utf8");
    assert.match(unit, /tarkovstats-run-background worker nice -n 19 node/);
  }
  const leaderboard = await readFile("ops/systemd/tarkovstats-leaderboard-materialize.service", "utf8");
  const dataLock = leaderboard.indexOf("data-sync.lock");
  const boardLock = leaderboard.indexOf("leaderboard.lock");
  assert.ok(dataLock >= 0 && boardLock > dataLock, "both locks must be acquired in data/leaderboard order");
  assert.match(leaderboard, /tarkovstats-run-background worker/);
  const backup = await readFile("ops/backup-db.sh", "utf8");
  assert.match(backup, /tarkovstats-run-background worker nice -n 19 ionice -c 3 node/);
  assert.doesNotMatch(backup, /docker exec tarkovstats-web/);
  const service = await readFile("ops/systemd/tarkovstats-publications.service", "utf8");
  assert.match(service, /flock -w 7200 -E 75 \/run\/tarkovstats-data-sync.lock/);
  assert.match(service, /^TimeoutStartSec=5h$/m);
  assert.match(service, /^RestartSec=1h$/m);
  const timer = await readFile("ops/systemd/tarkovstats-publications.timer", "utf8");
  assert.match(timer, /^OnCalendar=\*-\*-\* 02:30:00 UTC$/m);
});

test("HTTP-only startup launches no materializers and still supervises HTTP exit", async () => {
  const dir = await mkdtemp(join(tmpdir(), "http-only-"));
  try {
    await mkdir(join(dir, "scripts"));
    await writeFile(join(dir, "scripts/web-runtime-health.mjs"), "");
    await writeFile(join(dir, "server.js"), 'console.log("HTTP_STARTED"); process.exitCode = 7;');
    const result = spawnSync(process.execPath, [resolve("scripts/start-web.mjs")], {
      cwd: dir, encoding: "utf8", timeout: 20_000,
      // The statistics upstream defaults to the Rust process (web:3001), which does
      // not exist in this temporary HTTP-only directory. Keep the run Next-only.
      env: { ...process.env, WEB_BACKGROUND_WORKERS: "false", AXIS_STATISTICS_API_UPSTREAM: "web:3000" },
    });
    assert.ifError(result.error);
    assert.equal(result.status, 7, result.stderr);
    assert.match(result.stdout, /HTTP_STARTED/);
    // No materializer files exist in the temporary cwd. Spawning one is a failure.
    assert.doesNotMatch(result.stderr, /materialize-|MODULE_NOT_FOUND|retry in/);
  } finally { await rm(dir, { recursive: true, force: true }); }
});

test("one-shot progression terminates and reports source failures without five-minute startup delay", async () => {
  for (const broken of [false, true]) {
    const dir = await mkdtemp(join(tmpdir(), "progression-once-"));
    try {
      if (broken) await writeFile(join(dir, "players.db"), "not sqlite");
      else execFileSync(process.execPath, ["--experimental-sqlite", "-e", `
        const { DatabaseSync } = require("node:sqlite");
        const db = new DatabaseSync(process.argv[1]);
        db.exec("CREATE TABLE players (aid INTEGER PRIMARY KEY, hours REAL, achievements TEXT);" +
          "CREATE TABLE mode_players (mode TEXT, aid INTEGER, hours REAL, achievements TEXT);" +
          "CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);");
        db.close();
      `, join(dir, "players.db")], { timeout: 10_000 });
      const result = spawnSync(process.execPath, [
        "--experimental-strip-types", "--experimental-sqlite", "scripts/materialize-progression-population.mjs",
      ], {
        encoding: "utf8", timeout: 90_000,
        env: { ...process.env, PROGRESSION_MATERIALIZE_ONCE: "true", SEASONAL_ENABLED: "false",
          SQLITE_PATH: join(dir, "players.db"), PROGRESSION_SQLITE_PATH: join(dir, "progression.db") },
      });
      assert.ifError(result.error);
      assert.equal(result.status, broken ? 1 : 0, result.stdout + result.stderr);
      if (broken) assert.match(result.stderr, /achievement baseline materialization failed/);
      else assert.match(result.stdout, /progression population checked/);
    } finally { await rm(dir, { recursive: true, force: true }); }
  }
});

test("background runner pins the live image, refuses missing limits and propagates job errors", async () => {
  const source = await readFile("ops/run-background.sh", "utf8");
  for (const scenario of ["ok", "job-failed", "interrupted", "no-slice", "unlimited", "wrong-swap", "busy", "no-web"]) {
    const dir = await mkdtemp(join(tmpdir(), "background-run-"));
    try {
      const target = dir.replaceAll("\\", "/");
      const mock = `
systemctl() {
  case "$*" in
    is-active*) [ "$SCENARIO" != no-slice ];;
    *MemoryMax*) if [ "$SCENARIO" = unlimited ]; then echo infinity; else echo 536870912; fi;;
    *MemorySwapMax*) if [ "$SCENARIO" = wrong-swap ]; then echo infinity; else echo 268435456; fi;;
    *) return 91;;
  esac
}
flock() { [ "$SCENARIO" != busy ]; }
docker() {
  case "$*" in
    *"ps -q web") [ "$SCENARIO" = no-web ] || echo live-container;;
    "inspect --format {{.Image}} live-container") echo sha256:live-image;;
    *" run "*)
      for argument in "$@"; do
        case "$argument" in --no-build) echo "unknown flag: --no-build" >&2; return 125;; esac
      done
      printf '%s\\n' "$TARKOVSTATS_WORKER_IMAGE $*" >> calls
      if [ "$SCENARIO" = interrupted ]; then kill -TERM "$$"; fi
      [ "$SCENARIO" != job-failed ] || return 9;;
    "stop -t 30 tarkovstats-background-job") echo stop >> calls;;
    *) echo "unexpected docker command: $*" >&2; return 92;;
  esac
}
`;
      assert.match(source, /^APP=\/opt\/tarkovstats-auto$/m);
      const script = source.replace("APP=/opt/tarkovstats-auto", () => `APP=${quote(target)}\n${mock}`)
        .replace("exec 8>/run/tarkovstats-background-job.lock", 'exec 8>"$APP/job.lock"');
      assert.doesNotMatch(script, /\/opt\/tarkovstats-auto|\/run\/tarkovstats-background-job.lock/);
      const file = join(dir, "runner.sh");
      await writeFile(file, script.replaceAll("\r\n", "\n"));
      const result = spawnSync(shell, [file, "-e", "BUDGET=123", "worker", "nice", "-n", "19", "node", "job.mjs"], {
        encoding: "utf8", timeout: 20_000, env: { ...process.env, SCENARIO: scenario },
      });
      assert.ifError(result.error);
      const calls = await readFile(join(dir, "calls"), "utf8").catch(() => "");
      if (scenario === "ok" || scenario === "job-failed" || scenario === "interrupted") {
        assert.equal(result.status, scenario === "ok" ? 0 : scenario === "interrupted" ? 143 : 9, result.stderr);
        assert.match(calls, /^sha256:live-image /);
        assert.match(calls, /run --rm --no-deps --pull never -T --name tarkovstats-background-job -e BUDGET=123 worker nice -n 19 node job.mjs/);
        if (scenario === "interrupted") assert.match(calls, /\nstop\n/);
      } else {
        assert.notEqual(result.status, 0, scenario);
        assert.equal(calls, "", scenario);
        if (scenario === "busy") assert.equal(result.status, 75);
      }
    } finally { await rm(dir, { recursive: true, force: true }); }
  }
});

test("daily refresh remains sequential and tries progression and achievement tempo even after average failure", async () => {
  const source = await readFile("ops/materialize-publications.sh", "utf8");
  const dir = await mkdtemp(join(tmpdir(), "daily-publications-"));
  try {
    const mock = `runner() {
      case "$*" in
        *AVERAGE_MATERIALIZE_ONCE*) echo "average:$*"; return 9;;
        *PROGRESSION_MATERIALIZE_ONCE*) echo "progression:$*"; return 0;;
        *"tarkov-backend materialize-achievement-tempo") echo "tempo:$*"; return 0;;
        *materialize-achievement-tempo.mjs*) echo "tempo:$*"; return 0;;
        *) return 88;;
      esac
    }
`;
    const succeeds = mock.replace("return 9", "return 0");
    const aggregateFlag = "RUST_PROGRESSION_AGGREGATES_ENABLED";
    const writerFlag = "RUST_PROGRESSION_POPULATION_WRITER_ENABLED";
    const tempoFlag = "RUST_ACHIEVEMENT_TEMPO_WRITER_ENABLED";
    for (const [name, setup, expected, flags] of [
      ["average-failure", mock, 1, {}],
      ["tempo-failure", succeeds.replace('materialize-achievement-tempo.mjs*) echo "tempo:$*"; return 0', 'materialize-achievement-tempo.mjs*) echo "tempo:$*"; return 7'), 1, {}],
      ["success-default", succeeds, 0, {}],
      ["success-native-tempo", succeeds, 0, { [tempoFlag]: "true" }],
      ["failed-native-tempo", succeeds.replace('materialize-achievement-tempo") echo "tempo:$*"; return 0', 'materialize-achievement-tempo") echo "tempo:$*"; return 7'), 1, { [tempoFlag]: "true" }],
      ["success-rust-aggregates", succeeds, 0, { [aggregateFlag]: "true" }],
      ["success-rust-writer", succeeds, 0, { [writerFlag]: "true" }],
      ["success-both-rust", succeeds, 0, { [aggregateFlag]: "true", [writerFlag]: "true" }],
    ]) {
      const file = join(dir, `${name}.sh`);
      await writeFile(file, setup + source.replaceAll("/usr/local/sbin/tarkovstats-run-background", "runner"));
      const env = { ...process.env };
      for (const flag of [aggregateFlag, writerFlag, tempoFlag]) delete env[flag];
      Object.assign(env, flags);
      const result = spawnSync(shell, [file], { env, encoding: "utf8", timeout: 10_000 });
      assert.ifError(result.error);
      assert.equal(result.status, expected, result.stderr);
      const lines = result.stdout.trim().split(/\r?\n/);
      assert.deepEqual(lines.map(line => line.split(":")[0]), ["average", "progression", "tempo"]);
      assert.ok(lines[2].endsWith(flags[tempoFlag] === "true"
        ? "tarkov-backend materialize-achievement-tempo" : "scripts/materialize-achievement-tempo.mjs"));
      const serviceSeparator = lines[1].indexOf(" worker ");
      assert.ok(serviceSeparator > 0, "progression runner must select the worker service");
      const composeOptions = lines[1].slice(0, serviceSeparator);
      for (const flag of [aggregateFlag, writerFlag]) {
        assert.match(composeOptions, new RegExp(`(^| )-e ${flag}=${flags[flag] ?? "false"}( |$)`));
        assert.ok(!lines[1].slice(serviceSeparator).includes(flag), "flags must stay out of Node's arguments");
        for (const line of [lines[0], lines[2]]) assert.ok(!line.includes(flag));
      }
    }
  } finally { await rm(dir, { recursive: true, force: true }); }
});

test("native CI rejects weakened isolation, mixed builds and replayed measurements", async () => {
  const record = {
    kind: "systemd", suite: "cohort", id: "1".repeat(32), digest: "sha256:" + "2".repeat(64),
    sourceRevision: "3".repeat(40), uid: 65534, gid: 65534, capabilities: "0".repeat(16),
    noNewPrivileges: "1", interfaces: ["lo"], privateIPC: true, privateNetwork: true,
    pidsMax: 128, memory: 384 * 1024 ** 2, swap: 0, cpus: 0.5, appOptions: ["ro"],
    scratch: { "/tmp": { type: "tmpfs", bytes: 128 * 1024 ** 2, options: ["rw", "nodev", "nosuid", "noexec"] } },
  };
  validateNativeEvidence(record, "cohort");
  for (const change of [{ uid: 0 }, { appOptions: ["rw"] }, { privateNetwork: false }, { interfaces: ["lo", "eth0"] },
    { swap: 1 }, { cpus: 1 }, { scratch: {} }, { memory: 0 }, { privateIPC: false }]) {
    assert.throws(() => validateNativeEvidence({ ...record, ...change }, "cohort"));
  }
  const track = trackRuntime({ RUNTIME_DIGEST: record.digest, GITHUB_SHA: record.sourceRevision });
  track(record);
  assert.throws(() => track(record));
  const next = { ...record, id: "a".repeat(32) };
  for (const change of [{ kind: undefined }, { digest: "sha256:" + "0".repeat(64) }, { sourceRevision: "0".repeat(40) }]) {
    assert.throws(() => track({ ...next, ...change }));
  }
  track(next);
  for (const name of ["axis-discord-staging", "native-ocr-staging", "rust-site-archive", "vps-image"]) {
    const workflow = await readFile(".github/workflows/" + name + ".yml", "utf8");
    assert.doesNotMatch(workflow, /docker|buildx|^ +(?:container|services):/im);
  }
});
