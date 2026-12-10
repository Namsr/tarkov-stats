import { reissueEditedTriggers, sqliteTrigger, type TriggerDatabase } from "./sqlite-trigger-ddl.ts";

const TABLE = "regular_risk_owner_revisions";
const SOURCES = {
  regular_risk_achievement_owners: ["aid", "ach_id", "hours"],
  players: ["aid"],
  excluded_players: ["aid"],
} as const;

// Keep these triggers additive. An older reader/writer still uses the original
// whole-population revision; rolling its binary back cannot disable this one.
const triggers = Object.entries(SOURCES).flatMap(([table, columns]) =>
  (["insert", "update", "delete"] as const).map((event) => {
    const sides = event === "insert" ? ["NEW"] : event === "delete" ? ["OLD"] : ["OLD", "NEW"];
    const field = table === "regular_risk_achievement_owners" ? "ach_id" : "aid";
    const affected = sides.map((side) => `${side}.${field}`).join(", ");
    const select = field === "ach_id"
      ? event === "update"
        ? "SELECT OLD.ach_id, 1 WHERE 1 UNION ALL SELECT NEW.ach_id, 1 WHERE OLD.ach_id IS NOT NEW.ach_id"
        : `SELECT ${affected}, 1 WHERE 1`
      : `SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (${affected})`;
    return sqliteTrigger(`risk_owner_revisions_${table}_${event}`, `AFTER ${event.toUpperCase()} ON ${table}
${event === "update" ? `WHEN ${columns.map((column) => `OLD.${column} IS NOT NEW.${column}`).join(" OR ")}` : ""}
BEGIN
  INSERT INTO ${TABLE}(ach_id, revision) ${select}
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;`);
  }),
);

function ready(db: Pick<TriggerDatabase, "prepare">): boolean {
  const row = db.prepare(`SELECT COUNT(*) AS n FROM sqlite_master
    WHERE (type = 'table' AND name = '${TABLE}')
      OR (type = 'trigger' AND name IN (${triggers.map(({ name }) => `'${name}'`).join(", ")}))`)
    .get() as { n: number } | undefined;
  return row?.n === triggers.length + 1;
}

export function initializeRegularRiskOwnerRevisions(db: TriggerDatabase): void {
  if (!ready(db)) {
    db.exec("SAVEPOINT initialize_regular_owner_revisions");
    try {
      db.exec(`CREATE TABLE IF NOT EXISTS ${TABLE} (
        ach_id TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL
      ) WITHOUT ROWID`);
      for (const { ddl } of triggers) db.exec(ddl);
      db.exec("RELEASE initialize_regular_owner_revisions");
    } catch (error) {
      db.exec("ROLLBACK TO initialize_regular_owner_revisions; RELEASE initialize_regular_owner_revisions");
      throw error;
    }
  }
  reissueEditedTriggers(db, triggers);
}

// The caller wraps the full replacement in a savepoint. Other connections
// see the owner rows and the reinstated triggers together at commit. The DDL
// bumps schema_version, invalidating every cached summary after the rebuild.
export function rebuildWithOwnerRevisionInvalidation(db: TriggerDatabase, rebuild: () => void): void {
  const definition = db.prepare("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?");
  const restore: string[] = [];
  for (const event of ["insert", "delete"]) {
    const name = `risk_owner_revisions_regular_risk_achievement_owners_${event}`;
    const row = definition.get(name) as { sql: string } | undefined;
    if (!row) continue;
    db.exec(`DROP TRIGGER ${name}`);
    restore.push(row.sql);
  }
  rebuild();
  for (const sql of restore) db.exec(sql);
}

export function readRegularRiskOwnerRevisions(db: { prepare(sql: string): {
  get(...params: unknown[]): unknown;
  all?(...params: unknown[]): Record<string, unknown>[];
} }, ids: ReadonlySet<string>): { schema: string; entries: Map<string, number> } | null {
  if (!ready(db)) return null;
  const entries = db.prepare(`SELECT request.value AS id, COALESCE(r.revision, 0) AS revision
    FROM json_each(?) request LEFT JOIN ${TABLE} r ON request.value = r.ach_id`)
    .all?.(JSON.stringify([...ids]));
  if (!entries || entries.length !== ids.size || entries.some(({ id, revision }) =>
    typeof id !== "string" || !Number.isSafeInteger(revision) || Number(revision) < 0)) return null;
  const { schema_version } = db.prepare("PRAGMA schema_version").get() as { schema_version: number };
  return { schema: `owners:${schema_version}`, entries: new Map(entries.map(({ id, revision }) => [String(id), Number(revision)])) };
}
