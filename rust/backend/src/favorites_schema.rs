//! Explicit offline migration. The HTTP server never calls this module.
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, types::ValueRef};
use std::{io::ErrorKind, path::Path};

const MODE: &str = "mode TEXT NOT NULL DEFAULT 'regular'";
const CYCLE: &str = "cycle_id TEXT NOT NULL DEFAULT 'persistent'";
const INDEX: &str =
    "CREATE INDEX idx_favorites_user_identity ON favorites(user_sub, mode, cycle_id)";

fn table(before: &str, after: &str) -> String {
    format!(
        "CREATE TABLE favorites (
        user_sub TEXT NOT NULL, {before}
        aid INTEGER NOT NULL, nickname TEXT, note TEXT,
        is_main INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, {after}
        PRIMARY KEY (user_sub, aid))"
    )
}

// Accept only known DDL, including SQLite's quoted name after a Node rebuild.
// Checking column names alone would miss e.g. a NOCASE owner key.
fn normalized(sql: &str) -> String {
    sql.replace("\"favorites\"", "favorites")
        .replace('(', " ( ")
        .replace(')', " ) ")
        .replace(',', " , ")
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn stored(db: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE AND type!='trigger'",
        [name],
        |r| Ok(normalized(&r.get::<_, String>(0)?)),
    )
    .optional()
}

fn check_dependencies(db: &Connection) -> Result<(), Box<dyn std::error::Error>> {
    let dependent: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
             WHERE type IN ('trigger','view')
               AND (tbl_name='favorites' COLLATE NOCASE OR instr(lower(sql),'favorites')>0))
          OR EXISTS(SELECT 1 FROM sqlite_schema AS child
             JOIN pragma_foreign_key_list(child.name, 'main') AS fk
             WHERE child.type='table' AND fk.[table]='favorites' COLLATE NOCASE)",
        [],
        |r| r.get(0),
    )?;
    if dependent {
        // The lexical check on external SQL intentionally includes comments
        // and literals. Do not infer a rewrite of a dependent object.
        return Err("unexpected favorites trigger, view or incoming foreign key".into());
    }

    // Validate before ALTER: a quoted name for a not-yet-present column may
    // currently be a string literal in an index expression (SQLite DQS).
    let bad_index: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('favorites', 'main') AS idx
           WHERE idx.partial OR (idx.[unique] AND idx.origin!='pk')
             OR EXISTS(SELECT 1 FROM pragma_index_xinfo(idx.name, 'main') AS k
               WHERE k.[key] AND (coalesce(k.coll,'') COLLATE NOCASE NOT IN ('BINARY','NOCASE','RTRIM')
                 OR NOT EXISTS(
                 SELECT 1 FROM pragma_table_xinfo('favorites', 'main') AS c
                 WHERE c.cid=k.cid AND c.name=k.name COLLATE NOCASE AND NOT c.hidden))))",
        [],
        |r| r.get(0),
    )?;
    if bad_index {
        return Err("unexpected favorites constraint or non-column index".into());
    }
    Ok(())
}

fn check_existing_rows(db: &Connection, current: bool) -> Result<(), Box<dyn std::error::Error>> {
    let identity = if current { ",mode,cycle_id" } else { "" };
    let mut query = db.prepare(&format!(
        "SELECT user_sub,aid,nickname,note,is_main,created_at{identity}
         FROM favorites ORDER BY user_sub COLLATE BINARY"
    ))?;
    let mut rows = query.query([])?;
    let mut last_main: Option<String> = None;
    while let Some(row) = rows.next()? {
        // SQLite affinity is not a storage-type constraint. Match the native
        // reader's integer and UTF-8 text requirements without casting values.
        let text = |index, nullable| -> rusqlite::Result<bool> {
            let value = row.get_ref(index)?;
            Ok(value.as_str().is_ok() || (nullable && matches!(value, ValueRef::Null)))
        };
        let invalid = "unsupported favorites row storage type or encoding";
        let owner = row.get_ref(0)?.as_str().map_err(|_| invalid)?;
        let main = row.get_ref(4)?.as_i64().map_err(|_| invalid)?;
        if row.get_ref(1)?.as_i64().is_err()
            || !text(2, true)?
            || !text(3, true)?
            || row.get_ref(5)?.as_i64().is_err()
            || (current && (!text(6, false)? || !text(7, false)?))
        {
            return Err(invalid.into());
        }
        if main != 0 {
            if last_main.as_deref() == Some(owner) {
                return Err(
                    "multiple main favorites for an owner; no automatic deduplication".into(),
                );
            }
            last_main = Some(owner.into());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn require_single_link_copy(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() {
        return Err("favorites migration requires a regular SQLite file, not a link".into());
    }
    if metadata.nlink() != 1 {
        return Err("favorites migration must not open a hard link; use a standalone copy".into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn require_single_link_copy(_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    Err("favorites migration requires Unix to verify a single-link staged copy".into())
}

fn initialize(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // Validate and open the same literal path. An absolute filesystem path
    // avoids SQLite's special interpretations of some relative names.
    let path = std::path::absolute(path)?;
    let sidecar_suffixes = ["-wal", "-shm", "-journal"];
    let name = path.file_name().unwrap_or_default().as_encoded_bytes();
    if sidecar_suffixes.iter().any(|suffix| {
        name.len()
            .checked_sub(suffix.len())
            .is_some_and(|offset| name[offset..].eq_ignore_ascii_case(suffix.as_bytes()))
    }) {
        return Err("favorites migration requires the main SQLite file, not a sidecar".into());
    }
    require_single_link_copy(&path)?;
    // This is an offline command on a standalone snapshot. Merely opening a
    // WAL or hot rollback journal read-write may recover/checkpoint it before
    // the schema preflight can refuse it.
    for suffix in sidecar_suffixes {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        match std::fs::symlink_metadata(sidecar) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                return Err("favorites migration requires a standalone checkpointed copy".into());
            }
        }
    }
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_dependencies(&tx)?;
    if stored(&tx, "favorites_global")?.is_some() {
        return Err("unfinished favorites rebuild; favorites_global already exists".into());
    }
    let create_index = match stored(&tx, "idx_favorites_user_identity")? {
        None => true,
        Some(sql) if sql == normalized(INDEX) => false,
        Some(_) => return Err("incompatible favorites identity index".into()),
    };
    let identity = format!("{MODE}, {CYCLE},");
    let current = table(&identity, "");
    match stored(&tx, "favorites")? {
        None => {
            let allowed: bool = tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)
                    OR (EXISTS(SELECT 1 FROM sqlite_schema
                            WHERE name='players' COLLATE NOCASE AND type='table')
                        AND (SELECT COUNT(*) FROM pragma_table_xinfo('players','main') WHERE pk>0)=1
                        AND EXISTS(SELECT 1 FROM pragma_table_xinfo('players','main')
                            WHERE name='aid' COLLATE NOCASE AND type='INTEGER' COLLATE NOCASE AND pk=1 AND NOT hidden)
                        AND NOT EXISTS(SELECT 1 FROM pragma_index_list('players','main') WHERE origin='pk'))",
                [], |r| r.get(0),
            )?;
            if !allowed {
                return Err("unrecognized players database".into());
            }
            tx.execute(&current, [])?;
        }
        Some(sql) if sql == normalized(&table("", "")) => {
            check_existing_rows(&tx, false)?;
            for column in [MODE, CYCLE] {
                tx.execute(&format!("ALTER TABLE favorites ADD COLUMN {column}"), [])?;
            }
        }
        Some(sql) if sql == normalized(&current) || sql == normalized(&table("", &identity)) => {
            check_existing_rows(&tx, true)?;
        }
        Some(_) => return Err("unsupported favorites schema; no automatic rebuild".into()),
    }
    if create_index {
        tx.execute(INDEX, [])?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("init-favorites-schema EXISTING_PLAYERS_SQLITE");
        return 2;
    };
    if let Err(error) = initialize(Path::new(&path)) {
        eprintln!("Favorites migration failed: {error}");
        return 1;
    }
    0
}
