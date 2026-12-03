import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import test from "node:test";

const loadNextModule = createRequire(import.meta.url);
const { NextResponse } = loadNextModule("next/server");
const { NodeNextRequest, NodeNextResponse } = loadNextModule("next/dist/server/base-http/node");
const { sendResponse } = loadNextModule("next/dist/server/send-response");
const compress = loadNextModule("next/dist/compiled/compression")();

test("Next applies the negotiated encoding once to timeline JSON", async () => {
  const timeline = { points: Array.from({ length: 600 }, (_, value) => ({ value, date: "2026-03-19" })) };
  const server = createServer((request, response) => compress(request, response, () => {
    const body = NextResponse.json(timeline, { headers: { "Cache-Control": "no-store", Vary: "Accept-Encoding" } });
    void sendResponse(new NodeNextRequest(request), new NodeNextResponse(response), body)
      .catch((error: Error) => response.destroy(error));
  }));
  server.listen(0, "127.0.0.1");
  try {
    await once(server, "listening");
    const address = server.address();
    assert.ok(address && typeof address === "object");
    for (const [acceptEncoding, expected] of [["identity", null], ["br, gzip", "gzip"]] as const) {
      const response: Response = await fetch(`http://127.0.0.1:${address.port}/api/progression/timeline`, {
        headers: { "Accept-Encoding": acceptEncoding }, signal: AbortSignal.timeout(5000),
      });
      assert.equal(response.status, 200);
      assert.equal(response.headers.get("Content-Encoding"), expected);
      assert.equal(response.headers.get("Cache-Control"), "no-store");
      assert.match(response.headers.get("Vary") ?? "", /\bAccept-Encoding\b/i);
      assert.deepEqual(await response.json(), timeline);
    }
  } finally {
    if (server.listening) {
      server.closeAllConnections();
      await new Promise<void>(resolve => server.close(() => resolve()));
    }
  }
});
