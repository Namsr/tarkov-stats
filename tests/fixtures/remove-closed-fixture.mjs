import { rmSync } from "node:fs";

// Call only after all owned connections and servers have closed. A Windows
// scanner can still hold the database briefly; unrelated failures must surface.
export function removeClosedFixture(t, directory) {
  try { rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 }); }
  catch (error) {
    if (process.platform !== "win32" || !["EPERM", "EBUSY"].includes(error.code)) throw error;
    t.diagnostic("Windows still holds the closed SQLite fixture: " + error.code);
  }
}
