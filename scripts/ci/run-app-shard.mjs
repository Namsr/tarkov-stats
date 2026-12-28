import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { resolve, delimiter } from "node:path";

// Derive all files and precheck script names from npm test, never a second registry.
export const PARTS = ["pre-ops", "pre-leaderboard", "pre-other", "main-auth", "main-regular-profile", "main-0", "main-1", "main-2", "main-3"];
// The two existing concurrent HTTP fixtures have timing-sensitive assertions.
// Keep each on its own runner instead of competing with unrelated file tests.
// Neither the original registry, test flags, sample sizes nor assertions change.
const ISOLATED_HTTP = {"main-auth": "tests/auth-session.test.mjs", "main-regular-profile": "tests/rust-regular-profile-http.test.mjs"};
const MAIN_SHARDS = 4;
const filePattern = /^(tests|lib)\/[\w./-]+\.test\.(mjs|ts)$/;
export function plan(scripts) {
  const tokens = scripts.test.split(/\s+/);
  const start = tokens.findIndex(token => filePattern.test(token));
  assert.ok(start > 0 && tokens[0] === "node" && tokens.includes("--test"), "unsupported npm test entry point");
  const args = tokens.slice(1, start), files = tokens.slice(start);
  assert.ok(args.every(token => /^--[\w-]+(?:=[\w-]+)?$/.test(token)));
  assert.ok(files.length >= MAIN_SHARDS && files.every(file => filePattern.test(file)));
  assert.equal(new Set(files).size, files.length, "duplicate main test registration");
  const names = scripts["precheck:node"].split(" && ").map(command => {
    const m = /^npm run ([\w:-]+)$/.exec(command);
    assert.ok(m && typeof scripts[m[1]] === "string", "unsupported precheck");
    return m[1];
  });
  assert.equal(new Set(names).size, names.length);
  for (const required of ["test:ops", "test:leaderboard"]) assert.ok(names.includes(required));
  const result = {
    "pre-ops": {npm: ["test:ops"]},
    "pre-leaderboard": {npm: ["test:leaderboard"]},
    "pre-other": {npm: names.filter(name => !["test:ops", "test:leaderboard"].includes(name))},
  };
  const isolated = new Set(Object.values(ISOLATED_HTTP));
  for (const [part, file] of Object.entries(ISOLATED_HTTP)) {
    assert.ok(files.includes(file), `missing isolated HTTP test: ${file}`);
    result[part] = {args, files: [file]};
  }
  for (let i=0; i<MAIN_SHARDS; i++) result[`main-${i}`] = {args, files: files.filter((file, n) => n % MAIN_SHARDS === i && !isolated.has(file))};
  assert.deepEqual(Object.keys(result), PARTS);
  return result;
}
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  assert.equal(process.argv.length, 3);
  assert.equal(process.platform, "linux");
  const part = process.argv[2];
  assert.ok(PARTS.includes(part), "unknown application shard");
  const item = plan(JSON.parse(readFileSync("package.json", "utf8")).scripts)[part];
  const env = {...process.env, PATH: resolve("node_modules/.bin") + delimiter + process.env.PATH};
  const run = (binary, args) => {
    const result = spawnSync(binary, args, {env, stdio: "inherit"});
    if (result.error) throw result.error;
    assert.equal(result.status, 0, `Failed ${binary} ${args.join(" ")}`);
  };
  if (item.npm) for (const name of item.npm) run("npm", ["run", name]);
  else run(process.execPath, [...item.args, ...item.files]);
}
