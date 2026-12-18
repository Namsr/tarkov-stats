use rusqlite::{Connection, Error, Result};

const SCHEMA: &str = include_str!("daily_aggregate_schema.sql");
const COLUMNS: &[(&str, &str, bool, i64)] = &[
    ("mode", "TEXT", true, 1),
    ("cycle_id", "TEXT", true, 2),
    ("local_date", "TEXT", true, 3),
    ("kind", "TEXT", true, 4),
    ("dimension", "TEXT", true, 5),
    ("bucket_min", "REAL", true, 6),
    ("bucket_max", "REAL", false, 0),
    ("mean", "REAL", true, 0),
    ("p25", "REAL", false, 0),
    ("p75", "REAL", false, 0),
    ("n", "INTEGER", true, 0),
    ("confidence", "REAL", true, 0),
    ("freshness_at", "INTEGER", true, 0),
    ("score_version", "INTEGER", true, 0),
];

fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    let kind: String = db.query_row(
        "SELECT type FROM main.sqlite_schema WHERE name = 'daily_aggregates'",
        [],
        |row| row.get(0),
    )?;
    if kind != "table" {
        return Err(Error::InvalidQuery);
    }
    let mut query = db.prepare(
        "SELECT name, type, [notnull], pk, dflt_value, hidden \
         FROM pragma_table_xinfo('daily_aggregates', 'main') ORDER BY cid",
    )?;
    let mut actual = query.query([])?;
    for &(name, ty, required, key_order) in COLUMNS {
        let Some(row) = actual.next()? else {
            return Err(Error::InvalidQuery);
        };
        if row.get::<_, String>(0)? != name
            || row.get::<_, String>(1)? != ty
            || row.get::<_, bool>(2)? != required
            || row.get::<_, i64>(3)? != key_order
            || row.get::<_, Option<String>>(4)?.is_some()
            || row.get::<_, i64>(5)? != 0
        {
            return Err(Error::InvalidQuery);
        }
    }
    if actual.next()?.is_some() {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    if !matches!(args.as_slice(), [flag] if flag == "--synthetic-self-check") {
        eprintln!("init-daily-aggregate-schema requires --synthetic-self-check");
        return 2;
    }
    match Connection::open_in_memory().and_then(|db| initialize(&db)) {
        Ok(()) => {
            println!("DAILY_AGGREGATE_SCHEMA_SYNTHETIC_OK");
            0
        }
        Err(error) => {
            eprintln!("daily aggregate schema self-check failed: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Connection, SCHEMA, initialize};

    #[test]
    fn preserves_rows_and_stock_positional_publication() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        initialize(&db)?;
        db.execute_batch(include_str!(
            "daily_aggregate_schema_publication_fixture.sql"
        ))?;
        initialize(&db)?;
        let upsert = include_str!("daily_aggregate_schema_upsert_fixture.sql");
        db.execute_batch(upsert)?;
        assert_eq!(db.changes(), 1);
        db.execute_batch(upsert)?;
        assert_eq!(db.changes(), 0);
        let get_mean = |mode| {
            db.query_row(
                "SELECT mean FROM daily_aggregates WHERE mode = ?",
                [mode],
                |r| r.get::<_, f64>(0),
            )
        };
        assert_eq!(get_mean("regular")?, 7.5);
        assert_eq!(get_mean("arena")?, 2.5);
        Ok(())
    }

    #[test]
    fn refuses_legacy_with_reordered_columns_without_rewriting() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        let swapped = SCHEMA.replace(
            "  mean REAL NOT NULL,\n  p25 REAL,",
            "  p25 REAL,\n  mean REAL NOT NULL,",
        );
        assert_ne!(swapped, SCHEMA);
        db.execute_batch(&swapped)?;
        let before: String = db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name = 'daily_aggregates'",
            [],
            |r| r.get(0),
        )?;
        assert!(initialize(&db).is_err());
        let after: String = db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name = 'daily_aggregates'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(before, after);
        Ok(())
    }
}
