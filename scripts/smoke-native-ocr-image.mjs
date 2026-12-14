import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { axisScoreboardFrame } from "../tests/fixtures/axis-ocr-scoreboard.mjs";

const [tag] = process.argv.slice(2);
assert.match(tag ?? "", /^[a-z0-9][a-z0-9.-]*:[a-z0-9][a-z0-9.-]*$/u,
  "expected a local image name and tag");
// Resolve once without a registry contact; both probes exercise the same
// local immutable image even if an unrelated process moves the tag.
const inspection = spawnSync("docker", ["image", "inspect", "--format={{.Id}}", tag], {
  encoding: "utf8", timeout: 5_000, maxBuffer: 1024,
});
assert.equal(inspection.status, 0, "local OCR image inspection failed");
const image = inspection.stdout.trim();
assert.match(image, /^sha256:[0-9a-f]{64}$/u, "expected a verified local immutable image ID");
const restrictions = ["--rm", "--pull=never", "--network=none", "--read-only", "--memory=768m", "--cpus=1",
  "--cap-drop=ALL", "--security-opt=no-new-privileges"];
function docker(args, input) {
  const cmd = spawnSync("docker", ["run", ...restrictions, ...args], {
    input, encoding: "utf8", timeout: 45_000, maxBuffer: 8 * 1024 * 1024,
  });
  assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
  return cmd.stdout.trim();
}
const expectedEnv = docker(["--entrypoint=/bin/sh", image, "-ec", [
  '[ "$(id -u)" = 1001 ]',
  '[ "$NODE_ENV" = production ]',
  '[ "${RUST_AXIS_SUBMISSION_API_ENABLED:-false}" = false ]',
  '[ "${RUST_AXIS_DISCORD_SUBMISSION_API_ENABLED:-false}" = false ]',
  '[ "${RUST_AXIS_MATCH_STATS_API_ENABLED:-false}" = false ]',
  '! command -v node',
  '! command -v npm',
  'test -x "$RUST_COHORT_BIN"',
  'printf "%s\\n" "$AXIS_NATIVE_VIPS_LIBRARY" "$AXIS_NATIVE_ONNX_LIBRARY" "$AXIS_NATIVE_OCR_ASSETS"',
].join("\n")]).split("\n");
assert.deepEqual(expectedEnv, ["/app/native/libvips-cpp.so.8.18.7",
  "/app/native/libonnxruntime.so.1.30.0", "/app/assets/axis-ocr"]);

const frame = await axisScoreboardFrame({ width: 1200, height: 440, offset: 3 });
const output = docker(["--interactive", "--env=PATH=", image, "recognize-axis-upload",
  ...expectedEnv], frame.data.toString("base64"));
const { photo, result } = JSON.parse(output);
assert.equal(photo.width, 1200);
assert.equal(photo.height, 440);
assert.match(photo.revision, /^[a-f0-9]{64}$/u);
assert.equal(result.rows.length, 10);
console.log("Non-root staging image executed native ten-row OCR, without Node or networking.");
