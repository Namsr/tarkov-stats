#!/usr/bin/env node

import path from "node:path";

const { fetchTarkovJson } = await import("../lib/tarkov-api.ts");
const { argValue, hasArg, indexTableExists, isClearlyTruncatedIndex, openIndexDatabase } = await import("./seasonal-profile-sync-core.mjs");

const DEFAULT_URL = "https://players.tarkov.dev/profile/index.json";
const NICKNAME_RE = /^[a-zA-Z0-9_-]{1,15}$/;

function usage() {
  console.log(`Usage:
  node --experimental-strip-types --experimental-sqlite scripts/sync-player-index.mjs [options]

Options:
  --db <path>       SQLite DB path. Default: SQLITE_PATH or /data/players.db
  --url <url>       Source index URL. Default: ${DEFAULT_URL}
  --force           Ignore saved ETag/Last-Modified and download anyway
  --dry-run         Download and validate, but do not write SQLite
`);
}

function getMeta(db, key) {
  if (!indexTableExists(db, "player_index_meta")) return null;
  const row = db
    .prepare("SELECT value FROM player_index_meta WHERE key = ?")
    .get(key);
  return typeof row?.value === "string" ? row.value : null;
}

function setMeta(db, key, value) {
  db.prepare(
    "INSERT INTO player_index_meta (key, value) VALUES (?, ?) " +
      "ON CONFLICT(key) DO UPDATE SET value = excluded.value"
  ).run(key, String(value));
}

function deleteMeta(db, key) {
  db.prepare("DELETE FROM player_index_meta WHERE key = ?").run(key);
}

function currentRowCount(db) {
  try {
    return Number(db.prepare("SELECT COUNT(*) AS n FROM player_index").get()?.n) || 0;
  } catch {
    return 0;
  }
}

function initMeta(db) {
  db.exec(`
CREATE TABLE IF NOT EXISTS player_index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
`);
}

function initImportTable(db) {
  db.exec(`
DROP TABLE IF EXISTS player_index_next;
CREATE TABLE player_index_next (
  aid INTEGER PRIMARY KEY,
  nickname TEXT NOT NULL,
  nickname_lower TEXT NOT NULL,
  synced_at INTEGER NOT NULL
);
`);
}

async function requestIndex(url, db, force, signal) {
  const headers = {
  };

  if (!force) {
    const etag = getMeta(db, "etag");
    const lastModified = getMeta(db, "last_modified");
    if (etag) headers["if-none-match"] = etag;
    if (lastModified) headers["if-modified-since"] = lastModified;
  }

  const res = await fetchTarkovJson(url, { headers, cache: "no-store", signal });
  if (res.status === 304) return { unchanged: true };
  if (!res.ok) {
    await res.body?.cancel();
    throw Object.assign(new Error(`index download failed: HTTP ${res.status}`), {
      retryable: res.status === 429 || res.status >= 500,
    });
  }

  return {
    unchanged: false,
    res,
    etag: res.headers.get("etag"),
    lastModified: res.headers.get("last-modified"),
  };
}

async function downloadIndex(url, db, force, dryRun) {
  for (let attempt = 0; ; attempt += 1) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 15 * 60_000);
    try {
      const downloaded = await requestIndex(url, db, force, controller.signal);
      if (downloaded.unchanged) return downloaded;
      const syncedAt = Date.now();
      const result = await consumeIndex(db, downloaded.res, syncedAt, dryRun, currentRowCount(db));
      return { ...downloaded, syncedAt, result };
    } catch (error) {
      const transport = error?.retryable === true || controller.signal.aborted ||
        /terminated|fetch failed|ECONNRESET|ETIMEDOUT|UND_ERR_/i.test(`${error.message} ${error.cause?.code ?? ""}`);
      if (!transport || attempt >= 2) throw error;
      console.warn(`index transport retry ${attempt + 1}/2: ${error.message} (${error.cause?.code ?? "no cause code"})`);
      await new Promise((resolve) => setTimeout(resolve, 1_000 * 2 ** attempt));
    } finally {
      clearTimeout(timeout);
    }
  }
}

function skipWs(buffer, pos) {
  while (pos < buffer.length && /[ \t\r\n]/.test(buffer[pos])) pos += 1;
  return pos;
}

function readJsonString(buffer, start) {
  if (start >= buffer.length) return null;
  if (buffer[start] !== "\"") throw new Error("expected JSON string");

  let out = "";
  let i = start + 1;
  while (i < buffer.length) {
    const ch = buffer[i];
    if (ch === "\"") return { value: out, next: i + 1 };
    if (ch !== "\\") {
      if (ch.charCodeAt(0) < 0x20) throw new Error("unescaped control character in JSON string");
      out += ch;
      i += 1;
      continue;
    }

    if (i + 1 >= buffer.length) return null;
    const esc = buffer[i + 1];
    if (esc === "u") {
      if (i + 6 > buffer.length) return null;
      const hex = buffer.slice(i + 2, i + 6);
      if (!/^[0-9a-fA-F]{4}$/.test(hex)) throw new Error("invalid unicode escape");
      out += String.fromCharCode(Number.parseInt(hex, 16));
      i += 6;
      continue;
    }

    const decoded =
      esc === "\"" ? "\"" :
      esc === "\\" ? "\\" :
      esc === "/" ? "/" :
      esc === "b" ? "\b" :
      esc === "f" ? "\f" :
      esc === "n" ? "\n" :
      esc === "r" ? "\r" :
      esc === "t" ? "\t" :
      null;
    if (decoded == null) throw new Error("invalid escape sequence");
    out += decoded;
    i += 2;
  }

  return null;
}

function createIndexParser(onEntry) {
  let buffer = "";
  let pos = 0;
  let state = "start";
  let currentKey = "";
  let done = false;

  function parse(final = false) {
    while (!done) {
      pos = skipWs(buffer, pos);
      if (pos >= buffer.length) break;

      if (state === "start") {
        if (buffer[pos] === "<") throw new Error("index download returned HTML instead of JSON");
        if (buffer[pos] !== "{") throw new Error("index JSON must be an object");
        pos += 1;
        state = "keyOrEnd";
        continue;
      }

      if (state === "keyOrEnd" || state === "keyRequired") {
        if (state === "keyOrEnd" && buffer[pos] === "}") {
          pos += 1;
          state = "done";
          done = true;
          break;
        }
        const key = readJsonString(buffer, pos);
        if (!key) break;
        currentKey = key.value;
        pos = key.next;
        state = "colon";
        continue;
      }

      if (state === "colon") {
        if (buffer[pos] !== ":") throw new Error("expected ':' after account id");
        pos += 1;
        state = "value";
        continue;
      }

      if (state === "value") {
        const value = readJsonString(buffer, pos);
        if (!value) break;
        onEntry(currentKey, value.value);
        currentKey = "";
        pos = value.next;
        state = "commaOrEnd";
        continue;
      }

      if (state === "commaOrEnd") {
        if (buffer[pos] === ",") {
          pos += 1;
          state = "keyRequired";
          continue;
        }
        if (buffer[pos] === "}") {
          pos += 1;
          state = "done";
          done = true;
          break;
        }
        throw new Error("expected ',' or '}' after nickname");
      }
    }

    if (pos > 0) {
      buffer = buffer.slice(pos);
      pos = 0;
    }

    if (final) {
      pos = skipWs(buffer, pos);
      if (!done || pos < buffer.length) throw new Error("truncated or invalid index JSON");
    }
  }

  return {
    append(chunk) {
      buffer += chunk;
      parse(false);
    },
    finish(chunk) {
      if (chunk) buffer += chunk;
      parse(true);
    },
  };
}

async function streamIndex(response, onEntry) {
  const reader = response.body?.getReader();
  if (!reader) throw new Error("index response has no readable body");

  const decoder = new TextDecoder();
  const parser = createIndexParser(onEntry);
  let bytes = 0;

  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
    parser.append(decoder.decode(value, { stream: true }));
  }
  parser.finish(decoder.decode());
  return bytes;
}

async function consumeIndex(db, response, syncedAt, dryRun, previousRows) {
  let insert = null;
  if (!dryRun) {
    initImportTable(db);
    insert = db.prepare(
      "INSERT OR REPLACE INTO player_index_next " +
        "(aid, nickname, nickname_lower, synced_at) VALUES (?, ?, ?, ?)"
    );
  }

  let inserted = 0;
  let skipped = 0;
  let sourceRows = 0;

  if (!dryRun) db.exec("BEGIN");
  try {
    const bytes = await streamIndex(response, (aidRaw, nicknameRaw) => {
      sourceRows += 1;
      const aid = Number(aidRaw);
      const nickname = typeof nicknameRaw === "string" ? nicknameRaw.trim() : "";
      if (!Number.isInteger(aid) || aid <= 0 || !NICKNAME_RE.test(nickname)) {
        skipped += 1;
        return;
      }

      if (insert) insert.run(aid, nickname, nickname.toLowerCase(), syncedAt);
      inserted += 1;

      if (inserted % 100000 === 0) {
        console.log(`loaded ${inserted.toLocaleString("en-US")} rows...`);
      }
    });
    const rowCount = dryRun
      ? inserted
      : Number(db.prepare("SELECT COUNT(*) AS n FROM player_index_next").get()?.n) || 0;
    if (rowCount === 0) throw new Error("player index contains no valid players");
    if (isClearlyTruncatedIndex(previousRows, rowCount)) {
      throw new Error(`player index appears truncated: ${rowCount} rows would replace ${previousRows}`);
    }
    if (!dryRun) db.exec("COMMIT");
    return { inserted: rowCount, skipped, sourceRows, bytes };
  } catch (error) {
    if (!dryRun) db.exec("ROLLBACK");
    throw error;
  }
}

function swapImportTable(db, meta) {
  db.exec("BEGIN IMMEDIATE");
  try {
    const previous = db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'player_index'").get();
    if (previous && db.prepare("SELECT 1 FROM player_index LIMIT 1").get()) {
      if (db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'players'").get()) {
        db.exec(`INSERT OR IGNORE INTO player_index_next (aid, nickname, nickname_lower, synced_at)
          SELECT i.aid, i.nickname, i.nickname_lower, i.synced_at FROM player_index i
          WHERE EXISTS (SELECT 1 FROM players p WHERE p.aid = i.aid)`);
      }
      db.exec(`DROP TABLE IF EXISTS player_index_previous;
        ALTER TABLE player_index RENAME TO player_index_previous;
        DROP INDEX IF EXISTS idx_player_index_nickname_lower;
        CREATE INDEX idx_player_index_previous_nickname_lower ON player_index_previous(nickname_lower);`);
    } else if (previous) db.exec("DROP TABLE player_index");
    db.exec(`
ALTER TABLE player_index_next RENAME TO player_index;
CREATE INDEX IF NOT EXISTS idx_player_index_nickname_lower
  ON player_index(nickname_lower);
`);
    setMeta(db, "synced_at", String(meta.syncedAt));
    setMeta(db, "source_url", meta.url);
    setMeta(db, "row_count", String(currentRowCount(db)));
    setMeta(db, "source_rows", String(meta.sourceRows));
    setMeta(db, "skipped", String(meta.skipped));
    setMeta(db, "bytes", String(meta.bytes));
    setMeta(db, "duration_ms", String(meta.durationMs));
    setMeta(db, "last_poll_at", String(meta.polledAt));
    setMeta(db, "last_status", "updated");
    if (meta.etag) setMeta(db, "etag", meta.etag);
    else deleteMeta(db, "etag");
    if (meta.lastModified) setMeta(db, "last_modified", meta.lastModified);
    else deleteMeta(db, "last_modified");
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

async function main() {
  if (hasArg(process.argv, "--help") || hasArg(process.argv, "-h")) {
    usage();
    return;
  }

  const file = argValue(process.argv, "--db", process.env.SQLITE_PATH || "/data/players.db");
  const url = argValue(process.argv, "--url", DEFAULT_URL);
  const force = hasArg(process.argv, "--force");
  const dryRun = hasArg(process.argv, "--dry-run");
  const started = Date.now();

  const resolved = path.resolve(file);
  // Index replacement can exceed the worker's /tmp tmpfs; use the writable data volume.
  if (!dryRun) process.env.SQLITE_TMPDIR ||= path.dirname(resolved);
  const db = openIndexDatabase(resolved, dryRun);
  if (!dryRun) initMeta(db);

  console.log(`syncing player index from ${url}`);
  console.log(`sqlite: ${resolved}`);

  const downloaded = await downloadIndex(url, db, force, dryRun);
  if (downloaded.unchanged) {
    if (!dryRun) {
      setMeta(db, "last_poll_at", Date.now());
      setMeta(db, "last_status", "unchanged");
      setMeta(db, "duration_ms", Date.now() - started);
    }
    console.log("player index is unchanged");
    db.close();
    return;
  }

  const { syncedAt, result } = downloaded;
  console.log(
    `downloaded ${(result.bytes / 1024 / 1024).toFixed(1)} MiB, ` +
      `${result.sourceRows.toLocaleString("en-US")} source rows`
  );

  if (dryRun) {
    console.log(`dry run: ${result.inserted.toLocaleString("en-US")} valid rows`);
    db.close();
    return;
  }

  swapImportTable(db, {
    syncedAt,
    url,
    inserted: result.inserted,
    sourceRows: result.sourceRows,
    skipped: result.skipped,
    bytes: result.bytes,
    durationMs: Date.now() - started,
    polledAt: Date.now(),
    etag: downloaded.etag,
    lastModified: downloaded.lastModified,
  });

  db.exec("DROP TABLE IF EXISTS player_index_next");
  db.close();

  const seconds = ((Date.now() - started) / 1000).toFixed(1);
  console.log(
    `done: ${result.inserted.toLocaleString("en-US")} rows, ` +
      `${result.skipped.toLocaleString("en-US")} skipped, ${seconds}s`
  );
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : error);
  process.exit(1);
});
