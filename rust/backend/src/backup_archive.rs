//! Create a verified, staged archive without changing the source or retention.
use crate::backup_snapshot;
use flate2::{Compression, bufread::MultiGzDecoder, write::GzEncoder};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    ffi::{CString, OsString},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufReader, Write},
    mem::MaybeUninit,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const DEFAULT_RESERVE: u64 = 1024 * 1024 * 1024;
type Failure = Box<dyn std::error::Error>;

fn free_bytes(path: &Path) -> io::Result<u128> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut result = MaybeUninit::<libc::statvfs>::uninit();
    // statvfs writes a statvfs struct on success; neither argument outlives the call.
    if unsafe { libc::statvfs(path.as_ptr(), result.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Initialized by the successful statvfs call above.
    let result = unsafe { result.assume_init() };
    Ok(u128::from(result.f_bavail) * u128::from(result.f_frsize))
}
struct GuardedWriter<'a> {
    file: File,
    directory: &'a Path,
    reserve: u64,
}
impl Write for GuardedWriter<'_> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if free_bytes(self.directory)? < u128::from(self.reserve) + chunk.len() as u128 {
            return Err(io::Error::other(
                "insufficient free space while writing backup data",
            ));
        }
        self.file.write(chunk)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
struct Stage(PathBuf);
impl Stage {
    fn new(parent: &Path) -> Result<Self, Failure> {
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        for index in 0..16 {
            let path = parent.join(format!(
                ".tarkovstats-snapshot-{}-{epoch}-{index}",
                std::process::id()
            ));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err("could not create private backup staging directory".into())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("backup staging cleanup failed: {error}");
        }
    }
}
fn no_existing_output(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "backup destination already exists",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
fn archive(source: &Path, output: &Path, reserve: u64) -> Result<Value, Failure> {
    if !source.is_file() {
        return Err("backup requires an existing SQLite source".into());
    }
    no_existing_output(output)?;
    let parent = output
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err("backup destination directory does not exist".into());
    }
    let mut wal = OsString::from(source.as_os_str());
    wal.push("-wal");
    let wal_bytes = match fs::metadata(Path::new(&wal)) {
        Ok(stat) => stat.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let estimated =
        u128::from(source.metadata()?.len()) + u128::from(wal_bytes) + u128::from(reserve);
    if free_bytes(parent)? < estimated {
        return Err("insufficient free space before creating SQLite snapshot".into());
    }
    let work = Stage::new(parent)?;
    let database = work.0.join("snapshot.db");
    let compressed = work.0.join("snapshot.db.gz");
    OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(&database)?;
    {
        let db = Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute(
            "VACUUM INTO ?1",
            [database
                .to_str()
                .ok_or("unsupported backup snapshot path")?],
        )?;
    }
    let checks = backup_snapshot::verify(&database)?;
    let archived = OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(&compressed)?;
    let mut gzip = GzEncoder::new(
        GuardedWriter {
            file: archived,
            directory: &work.0,
            reserve,
        },
        Compression::default(),
    );
    let plain_size = io::copy(&mut BufReader::new(File::open(&database)?), &mut gzip)?;
    let mut writer = gzip.finish()?;
    writer.flush()?;
    writer.file.sync_all()?;
    let bytes = writer.file.metadata()?.len();
    drop(writer);
    // Finish gzip and read it back before the output filename is visible.
    let mut read_back = MultiGzDecoder::new(BufReader::new(File::open(&compressed)?));
    if io::copy(&mut read_back, &mut io::sink())? != plain_size {
        return Err("backup archive failed gzip verification".into());
    }
    // Same filesystem, atomic no-clobber publication of a new output file.
    fs::hard_link(&compressed, output)?;
    File::open(parent)?.sync_all()?;
    Ok(json!({"archiveBytes":bytes,"snapshotBytes":plain_size,"verification":checks}))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let source = args.next();
    let output = args.next();
    let reserve = args.next();
    let valid = reserve
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|s| s.parse::<u64>().ok());
    let (Some(source), Some(output), None) = (source, output, args.next()) else {
        eprintln!("archive-sqlite-backup SOURCE_SQLITE NEW_ARCHIVE_GZIP [RESERVE_BYTES]");
        return 2;
    };
    if reserve.is_some() && valid.is_none() {
        eprintln!("invalid backup disk reserve");
        return 2;
    }
    match archive(
        Path::new(&source),
        Path::new(&output),
        valid.unwrap_or(DEFAULT_RESERVE),
    ) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(e) => {
            eprintln!("SQLite backup archive failed: {e}");
            1
        }
    }
}

#[cfg(target_os = "linux")]
const BACKUP_DATABASES: &[&str] = &[
    "players",
    "bans",
    "progression",
    "community-reports",
    "admin-analytics",
];
#[cfg(target_os = "linux")]
const PUBLICATION_DATABASES: &[&str] =
    &["leaderboards", "average-publications", "achievement-tempo"];
#[cfg(target_os = "linux")]
const FULL_MARKER: &str = ".complete-v2";
#[cfg(target_os = "linux")]
const FULL_FORMAT: &[u8] = b"tarkovstats-sqlite-backup-v2\n";

#[cfg(target_os = "linux")]
const CUTOVER_MARKER: &str = ".complete-v3";
#[cfg(target_os = "linux")]
const CUTOVER_WITH_TEMPO: &[u8] = b"tarkovstats-sqlite-backup-v3\nachievement-tempo=present\n";
#[cfg(target_os = "linux")]
const CUTOVER_WITHOUT_TEMPO: &[u8] = b"tarkovstats-sqlite-backup-v3\nachievement-tempo=absent\n";

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Core,
    Publications,
    Cutover { tempo: bool },
}

#[cfg(target_os = "linux")]
impl Layout {
    fn database_names(self) -> impl Iterator<Item = &'static str> {
        let extra: &[&str] = match self {
            Self::Core => &[],
            Self::Publications => PUBLICATION_DATABASES,
            Self::Cutover { tempo: false } => {
                &["leaderboards", "average-publications", "system-metrics"]
            }
            Self::Cutover { tempo: true } => &[
                "leaderboards",
                "average-publications",
                "system-metrics",
                "achievement-tempo",
            ],
        };
        BACKUP_DATABASES.iter().chain(extra).copied()
    }

    fn marker(self) -> (&'static str, &'static [u8]) {
        match self {
            Self::Core => (".complete", b""),
            Self::Publications => (FULL_MARKER, FULL_FORMAT),
            Self::Cutover { tempo: false } => (CUTOVER_MARKER, CUTOVER_WITHOUT_TEMPO),
            Self::Cutover { tempo: true } => (CUTOVER_MARKER, CUTOVER_WITH_TEMPO),
        }
    }

    fn describe(self, mut response: Value) -> Value {
        if let Self::Cutover { tempo } = self {
            response["inventoryVersion"] = json!(3);
            response["absent"] = if tempo {
                json!([])
            } else {
                json!(["achievement-tempo"])
            };
        }
        response
    }
}

#[cfg(target_os = "linux")]
fn exists_without_following(path: &Path) -> Result<bool, Failure> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn cutover_has_tempo(source: &Path) -> Result<bool, Failure> {
    match source.join("achievement-tempo.db").symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.len() >= 100 => Ok(true),
        Ok(meta) if meta.is_file() => {
            Err("backup source achievement-tempo does not have a complete SQLite header".into())
        }
        Ok(_) => Err("backup source achievement-tempo must be a regular SQLite file".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // An orphaned journal may be a damaged or incomplete copy, not a
            // database that was intentionally never initialized.
            for name in [
                "achievement-tempo.db-wal",
                "achievement-tempo.db-shm",
                "achievement-tempo.db-journal",
            ] {
                if exists_without_following(&source.join(name))? {
                    return Err(
                        "backup source achievement-tempo has an orphaned SQLite sidecar".into(),
                    );
                }
            }
            Ok(false)
        }
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("backup source achievement-tempo: {error}"),
        )
        .into()),
    }
}

#[cfg(target_os = "linux")]
fn marker_exists(path: &Path) -> Result<bool, Failure> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err("backup completion marker is not a regular file".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn completed_layout(source: &Path) -> Result<Layout, Failure> {
    use std::io::Read;
    if !source.symlink_metadata()?.is_dir() {
        return Err("restore requires a completed regular backup directory".into());
    }
    let full = source.join(FULL_MARKER);
    let cutover = source.join(CUTOVER_MARKER);
    let read = |file: PathBuf, max: usize| -> Result<Vec<u8>, Failure> {
        let input = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(file)?;
        let mut format = Vec::new();
        input.take(max as u64 + 1).read_to_end(&mut format)?;
        Ok(format)
    };
    match (
        marker_exists(&source.join(".complete"))?,
        marker_exists(&full)?,
        marker_exists(&cutover)?,
    ) {
        (true, false, false) => Ok(Layout::Core),
        (false, true, false) => {
            if read(full, FULL_FORMAT.len())? != FULL_FORMAT {
                return Err("unknown or invalid SQLite backup format".into());
            }
            Ok(Layout::Publications)
        }
        (false, false, true) => {
            let marker = read(
                cutover,
                CUTOVER_WITH_TEMPO.len().max(CUTOVER_WITHOUT_TEMPO.len()),
            )?;
            if marker == CUTOVER_WITH_TEMPO {
                Ok(Layout::Cutover { tempo: true })
            } else if marker == CUTOVER_WITHOUT_TEMPO {
                if exists_without_following(&source.join("achievement-tempo.db.gz"))? {
                    return Err("achievement-tempo archive contradicts declared absence".into());
                }
                Ok(Layout::Cutover { tempo: false })
            } else {
                Err("unknown or invalid SQLite cutover backup format".into())
            }
        }
        (false, false, false) => Err("restore requires a SQLite backup completion marker".into()),
        _ => Err("ambiguous SQLite backup completion markers".into()),
    }
}

/// The visible directory is the commit boundary. A competing writer cannot
/// overwrite even an empty directory or dangling symlink.
#[cfg(target_os = "linux")]
fn publish_directory(stage: &Path, output: &Path) -> io::Result<()> {
    let source = CString::new(stage.as_os_str().as_bytes())?;
    let destination = CString::new(output.as_os_str().as_bytes())?;
    // The syscall only reads the two live NUL-terminated arguments. Refuse
    // kernel/filesystem errors rather than fall back to a racy plain rename.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn archive_set(
    source: &Path,
    output: &Path,
    reserve: u64,
    mut layout: Layout,
) -> Result<Value, Failure> {
    let name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !name.starts_with("backup-")
        || name.len() <= "backup-".len()
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err("target must be a new backup-* directory".into());
    }
    no_existing_output(output)?;
    let parent = output
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err("backup destination parent does not exist".into());
    }
    if let Layout::Cutover { .. } = layout {
        layout = Layout::Cutover {
            tempo: cutover_has_tempo(source)?,
        };
    }
    for name in layout.database_names() {
        let metadata =
            fs::symlink_metadata(source.join(format!("{name}.db"))).map_err(|error| {
                io::Error::new(error.kind(), format!("backup source {name}: {error}"))
            })?;
        if !metadata.is_file() {
            return Err(format!("backup source {name} must be a regular SQLite file").into());
        }
        // A zero-byte file can be opened by SQLite as an empty database.
        // Cutover must preserve actual data/absence, not bless a placeholder.
        if matches!(layout, Layout::Cutover { .. }) && metadata.len() < 100 {
            return Err(
                format!("backup source {name} does not have a complete SQLite header").into(),
            );
        }
    }

    let work = Stage::new(parent)?;
    let staged = work.0.join("set");
    DirBuilder::new().mode(0o700).create(&staged)?;
    let mut results = serde_json::Map::new();
    for name in layout.database_names() {
        let verified = archive(
            &source.join(format!("{name}.db")),
            &staged.join(format!("{name}.db.gz")),
            reserve,
        )?;
        results.insert(name.into(), verified);
    }
    // The operator must quiesce all writers first. Still refuse to publish if
    // the file appeared or vanished while the other databases were archived.
    if let Layout::Cutover { tempo } = layout
        && cutover_has_tempo(source)? != tempo
    {
        return Err("achievement-tempo presence changed during the cutover backup".into());
    }
    let (marker_name, contents) = layout.marker();
    let mut marker = OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(staged.join(marker_name))?;
    marker.write_all(contents)?;
    marker.sync_all()?;
    File::open(&staged)?.sync_all()?;
    File::open(&work.0)?.sync_all()?;
    publish_directory(&staged, output)?;
    File::open(parent)?.sync_all()?;
    Ok(layout.describe(json!({"archives": results, "complete": true})))
}

#[cfg(target_os = "linux")]
fn restore_set(source: &Path, output: &Path, reserve: u64) -> Result<Value, Failure> {
    let layout = completed_layout(source)?;
    no_existing_output(output)?;
    let parent = output
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err("restore destination parent does not exist".into());
    }
    for name in layout.database_names() {
        let metadata = source.join(format!("{name}.db.gz")).symlink_metadata()?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(format!("restore source {name} must be a nonempty regular archive").into());
        }
    }

    let work = Stage::new(parent)?;
    let staged = work.0.join("restore");
    DirBuilder::new().mode(0o700).create(&staged)?;
    let mut results = serde_json::Map::new();
    for name in layout.database_names() {
        let archived = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(source.join(format!("{name}.db.gz")))?;
        let database = staged.join(format!("{name}.db"));
        let file = OpenOptions::new()
            .mode(0o600)
            .create_new(true)
            .write(true)
            .open(&database)?;
        let mut output = GuardedWriter {
            file,
            directory: &staged,
            reserve,
        };
        let mut input = MultiGzDecoder::new(BufReader::new(archived));
        let bytes = io::copy(&mut input, &mut output)?;
        if bytes < 100 {
            return Err(format!("restore source {name} has no complete SQLite header").into());
        }
        output.flush()?;
        output.file.sync_all()?;
        drop(output);
        let facts = backup_snapshot::verify(&database)?;
        results.insert(
            name.into(),
            json!({"snapshotBytes":bytes,"verification":facts}),
        );
    }
    File::open(&staged)?.sync_all()?;
    File::open(&work.0)?.sync_all()?;
    publish_directory(&staged, output)?;
    File::open(parent)?.sync_all()?;
    Ok(layout.describe(json!({"databases": results, "verified": true})))
}

#[cfg(target_os = "linux")]
pub(crate) fn run_set() -> i32 {
    run_set_operation(
        "archive-sqlite-backup-set [--with-publications|--cutover-inventory] EXISTING_SOURCE_DIR NEW_BACKUP_DIR [RESERVE_BYTES]",
        "SQLite backup set",
        true,
        archive_set,
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn run_restore() -> i32 {
    run_set_operation(
        "restore-sqlite-backup-set COMPLETED_BACKUP_DIR NEW_SCRATCH_DIR [RESERVE_BYTES]",
        "SQLite backup restore",
        false,
        |source, output, reserve, _| restore_set(source, output, reserve),
    )
}

#[cfg(target_os = "linux")]
fn run_set_operation(
    usage: &str,
    name: &str,
    allow_inventory: bool,
    run: impl FnOnce(&Path, &Path, u64, Layout) -> Result<Value, Failure>,
) -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let (layout, args) = if allow_inventory {
        match args.first().and_then(|v| v.to_str()) {
            Some("--with-publications") => (Layout::Publications, &args[1..]),
            Some("--cutover-inventory") => (Layout::Cutover { tempo: false }, &args[1..]),
            _ => (Layout::Core, &args[..]),
        }
    } else {
        (Layout::Core, &args[..])
    };
    let (source, output, reserve) = match args {
        [source, output] => (source, output, DEFAULT_RESERVE),
        [source, output, reserve] => match reserve.to_str().and_then(|s| s.parse().ok()) {
            Some(reserve) => (source, output, reserve),
            None => {
                eprintln!("invalid backup disk reserve");
                return 2;
            }
        },
        _ => {
            eprintln!("{usage}");
            return 2;
        }
    };
    match run(Path::new(source), Path::new(output), reserve, layout) {
        Ok(result) => {
            println!("{result}");
            0
        }
        Err(error) => {
            eprintln!("{name} failed: {error}");
            1
        }
    }
}
