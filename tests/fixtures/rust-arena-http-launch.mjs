import { spawn } from "node:child_process";
import { resolve } from "node:path";
import { createInterface } from "node:readline";

export async function reference(env) {
  const child = spawn(process.execPath, ["--experimental-strip-types", "--experimental-sqlite", resolve("tests/fixtures/rust-arena-http-reference.mjs")],
    { env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
  let logs = ""; let exited = false;
  const exit = new Promise((done) => { child.once("close", () => { exited = true; done(); }); });
  const lines = createInterface({ input: child.stdout });
  for (const stream of [child.stdout, child.stderr]) stream.on("data", (value) => { logs = `${logs}${value}`.slice(-65536); });
  async function stop() { lines.close(); if (!exited) child.kill(); await exit; child.stdout.destroy(); child.stderr.destroy(); }
  try {
    const base = await new Promise((done, reject) => {
      const timer = setTimeout(() => reject(new Error(`TS reference startup timed out: ${logs}`)), 15000);
      child.once("error", (error) => { clearTimeout(timer); reject(error); });
      child.once("close", () => { clearTimeout(timer); reject(new Error(`TS reference exited: ${logs}`)); });
      lines.on("line", (line) => { try { const event = JSON.parse(line); if (event.event === "arena_ts_ready") { clearTimeout(timer); done(event.address); } } catch { /* Plain operational log. */ } });
    });
    return { base, child, stop };
  } catch (error) { await stop(); throw error; }
}
