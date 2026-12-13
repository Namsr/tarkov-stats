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
                "insufficient free space during backup compression",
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
