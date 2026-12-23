CREATE TABLE IF NOT EXISTS seasonal_modifier_catalogs(
 cycle_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, starts_at INTEGER NOT NULL,
 ends_at INTEGER NOT NULL CHECK(ends_at>starts_at), definitions TEXT NOT NULL CHECK(json_valid(definitions))
) WITHOUT ROWID;
