import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { removeClosedFixture } from "./remove-closed-fixture.mjs";

const exec = promisify(execFile);

// The real CLI, SQLite, socket and undici body reader run in each child.
export async function verifyStalledIndex(t, script, env) {
  const dir = await mkdtemp(join(tmpdir(),"stalled-index-"));
  const seen = new Set();
  const server = createServer((request,response) => {
    const path = new URL(request.url,"http://127.0.0.1").pathname;
    seen.add(path);
    if (path === "/body") {
      response.writeHead(200, {"content-type":"application/json"});
      response.write('{"1":"part'); // real headers and partial body; the next read never resolves unaided
    }
    // /headers: accept request but never return headers.
  });
  try {
    await new Promise((ok,fail) => { server.once("error",fail); server.listen(0,"127.0.0.1",ok); });
    const run = async phase => {
      const url = `http://127.0.0.1:${server.address().port}/${phase}`;
      const task = exec(process.execPath, ["--experimental-strip-types","--experimental-sqlite",
        "--import",new URL("./stalled-index-clock.mjs",import.meta.url).href,
        script,"--db",join(dir,phase+".db"),"--url",url], {env:{...process.env,...env},timeout:10_000});
      await assert.rejects(task, error => {
        assert.equal(error.killed,false,"the CLI, not the watchdog, must stop the request");
        assert.equal(error.code,1);
        assert.match(error.stderr,/stalled-fixture: budget=30000/);
        assert.match(error.stderr,/stalled-fixture: native deadline fired/);
        assert.match(error.stderr,/aborted|TimeoutError|timed out/i);
        assert.equal(error.stderr.includes("stalled-fixture: received headers"),phase === "body");
        return true;
      });
      assert.ok(seen.has("/"+phase),"real upstream must receive the request");
    };
    // Do not tear down the other real connection/DB early if a mutation fails one side.
    const results = await Promise.allSettled(["headers","body"].map(run));
    for (const result of results) if (result.status === "rejected") throw result.reason;
  } finally {
    server.closeAllConnections();
    if (server.listening) await new Promise(ok=>server.close(ok));
    removeClosedFixture(t,dir);
  }
}
