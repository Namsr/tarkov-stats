import { chmodSync, linkSync, mkdtempSync, rmSync, statfsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { parseArgs } from "node:util";

const { values } = parseArgs({ options: {
  "offline-source": { type: "string" },
  output: { type: "string" },
} });
if (!values["offline-source"] || !values.output) {
  throw new Error("Usage: node scripts/compact-admin-analytics.mjs --offline-source <stopped or snapshot database> --output <new database>");
}

const source = resolve(values["offline-source"]);
const output = resolve(values.output);
const parent = dirname(output);
const db = new DatabaseSync(source, { readOnly: true });
let directory;
try {
  const pageSize = Number(db.prepare("PRAGMA page_size").get().page_size);
  const pages = Number(db.prepare("PRAGMA page_count").get().page_count);
  const freePages = Number(db.prepare("PRAGMA freelist_count").get().freelist_count);
  const space = statfsSync(parent);
  const estimate = pageSize * (pages - freePages);
  if (space.bavail * space.bsize < estimate * 1.1 + 1024 ** 3) {
    throw new Error("Insufficient free space on the output filesystem for a compact copy and 1 GiB reserve");
  }
  directory = mkdtempSync(join(parent, ".compact-admin-analytics-"));
  const staged = join(directory, "admin-analytics.db");
  db.exec("PRAGMA auto_vacuum = INCREMENTAL");
  db.prepare("VACUUM INTO ?").run(staged);
  const compact = new DatabaseSync(staged, { readOnly: true });
  try {
    if (compact.prepare("PRAGMA quick_check").get().quick_check !== "ok") {
      throw new Error("Compacted copy failed SQLite quick_check");
    }
    if (Number(compact.prepare("PRAGMA auto_vacuum").get().auto_vacuum) !== 2) {
      throw new Error("Compacted copy did not enable incremental vacuum");
    }
  } finally {
    compact.close();
  }
  chmodSync(staged, 0o600);
  // Publish only a verified file. Hard-linking fails if the destination exists.
  linkSync(staged, output);
  console.log(output);
} finally {
  db.close();
  if (directory) rmSync(directory, { recursive: true, force: true });
}
