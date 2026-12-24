//! Connection setup, migrations and the shared-library write lock.

use std::fs::{self, File, TryLockError};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, Params, Row};

use crate::config::Paths;
use crate::error::{Error, Kind, Result};

/// Append only. `PRAGMA user_version` records how many have been applied.
const MIGRATIONS: &[&str] = &[
    include_str!("schema/001_initial.sql"),
    include_str!("schema/002_attachments.sql"),
    include_str!("schema/003_imports.sql"),
    include_str!("schema/004_undo.sql"),
    include_str!("schema/005_downloads.sql"),
    include_str!("schema/006_organization.sql"),
    include_str!("schema/007_download_provider.sql"),
    include_str!("schema/008_attachment_folders.sql"),
];

pub(crate) const CURRENT_SCHEMA: i64 = MIGRATIONS.len() as i64;

/// Held for one mutation and its file finalization. The kernel releases it if the process dies.
pub struct LibraryLock {
    _file: File,
}

impl LibraryLock {
    pub fn acquire(paths: &Paths, timeout: Duration) -> Result<Self> {
        let path = paths.lock_file();
        let failed =
            |error: &std::io::Error| Error::io(format!("cannot lock {}", path.display()), error);
        fs::create_dir_all(&paths.data_dir).map_err(|error| failed(&error))?;
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| failed(&error))?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => return Err(Error::busy()),
                Err(TryLockError::Error(error)) => return Err(failed(&error)),
            }
        }
    }
}

/// Open the library. Without `write`, a library that does not exist yet stays that way and an
/// empty in-memory one stands in for it.
pub fn open(paths: &Paths, timeout: Duration, write: bool) -> Result<Connection> {
    let path = paths.database();
    if !write
        && (!path
            .try_exists()
            .map_err(|e| Error::io(path.display(), &e))?
            || path
                .metadata()
                .map_err(|e| Error::io(path.display(), &e))?
                .len()
                == 0)
    {
        let mut connection = Connection::open_in_memory()?;
        configure(&connection, timeout)?;
        apply(&mut connection, MIGRATIONS)?;
        return Ok(connection);
    }
    if !write {
        let connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        configure(&connection, timeout)?;
        let current = version(&connection)?;
        if current < MIGRATIONS.len() {
            // A preview or search must never upgrade the user's database.
            let mut copy = preview(&connection)?;
            apply(&mut copy, MIGRATIONS)?;
            return Ok(copy);
        }
        check_version(current, MIGRATIONS.len())?;
        return Ok(connection);
    }
    // Writers take the lock here so two first runs cannot initialize the same file.
    let _lock = LibraryLock::acquire(paths, timeout)?;
    let mut connection = Connection::open(&path)?;
    configure(&connection, timeout)?;
    if version(&connection)? != MIGRATIONS.len() {
        upgrade(&mut connection, paths, MIGRATIONS)?;
    }
    Ok(connection)
}

/// Run the normal mutation code against a consistent private copy, even while a
/// different process holds the writer slot in the live library.
pub fn preview(source: &Connection) -> Result<Connection> {
    let mut copy = Connection::open_in_memory()?;
    if !matches!(Backup::new(source, &mut copy)?.step(-1)?, StepResult::Done) {
        return Err(Error::busy());
    }
    copy.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(copy)
}

fn configure(connection: &Connection, timeout: Duration) -> Result<()> {
    connection.busy_timeout(timeout)?;
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(())
}

fn version(connection: &Connection) -> Result<usize> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(usize::try_from(version).unwrap_or(usize::MAX))
}

fn check_version(current: usize, supported: usize) -> Result<()> {
    if current > supported {
        return Err(Error::new(
            Kind::Failure,
            "library_too_new",
            format!("the library uses schema {current}; this Foli supports up to {supported}"),
        ));
    }
    Ok(())
}

/// Call with the library lock held. Existing databases are backed up first.
fn upgrade(connection: &mut Connection, paths: &Paths, migrations: &[&str]) -> Result<()> {
    let current = version(connection)?;
    check_version(current, migrations.len())?;
    if current == 0 {
        // Lets readers continue during writes. The setting is stored in the database.
        connection.pragma_update(None, "journal_mode", "WAL")?;
    } else if current < migrations.len() {
        snapshot(connection, paths, current)?;
    }
    apply(connection, migrations)
}

fn apply(connection: &mut Connection, migrations: &[&str]) -> Result<()> {
    for (index, sql) in migrations.iter().enumerate().skip(version(connection)?) {
        let transaction = connection.transaction()?;
        transaction.execute_batch(sql)?;
        transaction.pragma_update(None, "user_version", (index + 1) as i64)?;
        transaction.commit()?;
    }
    Ok(())
}

fn snapshot(connection: &Connection, paths: &Paths, version: usize) -> Result<PathBuf> {
    let directory = paths.backups();
    fs::create_dir_all(&directory)
        .map_err(|error| Error::io(format!("cannot create {}", directory.display()), &error))?;
    let stamp: String =
        connection.query_row("SELECT strftime('%Y%m%dT%H%M%f', 'now')", [], |row| {
            row.get(0)
        })?;
    let path = directory.join(format!("schema-{version}-{stamp}.sqlite3"));
    connection.execute("VACUUM INTO ?1", [path.to_string_lossy()])?;

    let copy = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let check: String = copy.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(Error::new(
            Kind::Failure,
            "snapshot_failed",
            format!("the snapshot {} is damaged: {check}", path.display()),
        ));
    }
    Ok(path)
}

pub fn now(connection: &Connection) -> Result<String> {
    let sql = "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    Ok(connection.query_row(sql, [], |row| row.get(0))?)
}

/// Run a query with a cached statement and collect every row.
pub fn rows<T>(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement
        .query_map(params, read)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_millis(40);

    fn paths(home: &std::path::Path) -> Paths {
        Paths::resolve(|name| (name == "HOME").then(|| home.into())).unwrap()
    }

    #[test]
    fn upgrades_back_up_the_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let mut connection = open(&paths, WAIT, true).unwrap();
        assert!(!paths.backups().exists());

        let current = MIGRATIONS.len();
        let next = [MIGRATIONS, &["CREATE TABLE added (x);"]].concat();
        upgrade(&mut connection, &paths, &next).unwrap();
        assert_eq!(version(&connection).unwrap(), current + 1);
        let backups: Vec<_> = fs::read_dir(paths.backups()).unwrap().collect();
        assert_eq!(backups.len(), 1);
        let backup = Connection::open(backups[0].as_ref().unwrap().path()).unwrap();
        assert_eq!(version(&backup).unwrap(), current);

        drop(connection);
        assert_eq!(
            open(&paths, WAIT, false).unwrap_err().code,
            "library_too_new"
        );
    }

    #[test]
    fn a_failed_migration_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let mut connection = open(&paths, WAIT, true).unwrap();
        let broken = "CREATE TABLE added (x); CREATE TABLE added (x);";
        let next = [MIGRATIONS, &[broken]].concat();
        assert!(upgrade(&mut connection, &paths, &next).is_err());
        assert_eq!(version(&connection).unwrap(), MIGRATIONS.len());
        assert!(connection.prepare("SELECT * FROM added").is_err());
    }

    #[test]
    fn a_milestone_1_library_gains_attachments_and_keeps_its_items() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        fs::create_dir_all(&paths.data_dir).unwrap();
        let mut old = Connection::open(paths.database()).unwrap();
        upgrade(&mut old, &paths, &MIGRATIONS[..1]).unwrap();
        old.execute_batch(
            "INSERT INTO items (id, revision, type, title, created_at, updated_at)
             VALUES ('x', 1, 'book', 'Kept', '', '');",
        )
        .unwrap();
        drop(old);

        let count = |connection: &Connection, sql: &str| -> i64 {
            connection.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        // Reading works on an upgraded copy and leaves the file alone.
        let reader = open(&paths, WAIT, false).unwrap();
        assert_eq!(count(&reader, "SELECT count(*) FROM attachments"), 0);
        drop(reader);
        let raw = Connection::open(paths.database()).unwrap();
        assert_eq!(version(&raw).unwrap(), 1);
        drop(raw);

        let writer = open(&paths, WAIT, true).unwrap();
        assert_eq!(version(&writer).unwrap(), MIGRATIONS.len());
        assert_eq!(count(&writer, "SELECT count(*) FROM items"), 1);
        assert_eq!(fs::read_dir(paths.backups()).unwrap().count(), 1);
    }

    #[test]
    fn attachment_folders_keep_existing_files_downloads_and_text() {
        let mut db = Connection::open_in_memory().unwrap();
        configure(&db, WAIT).unwrap();
        apply(&mut db, &MIGRATIONS[..7]).unwrap();
        db.execute_batch(
            "INSERT INTO items (id, revision, type, title, created_at, updated_at)
             VALUES ('x', 1, 'book', 'X', '', ''), ('y', 1, 'book', 'Y', '', '');
             INSERT INTO attachments (seq, id, item_id, original_name, path, origin, media_type,
                 label, is_primary, size, mtime_ns, sha256, created_at, provider)
             VALUES (7, 'a', 'x', 'o.pdf', 'a.pdf', 'downloaded', 'application/pdf',
                 'Label', 1, 3, 4, 'hash', 'then', 'scihub');
             INSERT INTO pdf_fts (rowid, body) VALUES (7, 'words');
             INSERT INTO downloads (item_id, token, state, attachment_id, updated_at)
             VALUES ('x', 't', 'saved', 'a', ''), ('y', 'u', 'failed', NULL, '');",
        )
        .unwrap();
        apply(&mut db, MIGRATIONS).unwrap();

        let text = |sql: &str| -> String { db.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(
            text(
                "SELECT concat_ws('|', seq, id, item_id, original_name, folder, path, origin,
                     media_type, label, is_primary, size, mtime_ns, sha256, created_at, provider)
                 FROM attachments"
            ),
            "7|a|x|o.pdf||a.pdf|downloaded|application/pdf|Label|1|3|4|hash|then|scihub"
        );
        assert_eq!(
            text(
                "SELECT group_concat(item_id || coalesce(attachment_id, '-'), ' ') FROM
                     (SELECT * FROM downloads ORDER BY item_id)"
            ),
            "xa y-"
        );
        assert!(
            rows(&db, "PRAGMA foreign_key_check", [], |_| Ok(()))
                .unwrap()
                .is_empty()
        );

        // The same path can be used in different folders, but only once in each.
        let add = |id: &str, folder: &str, origin: &str| {
            db.execute(
                "INSERT INTO attachments (id, item_id, original_name, folder, path, origin,
                     media_type, is_primary, size, mtime_ns, sha256, created_at)
                 VALUES (?1, 'x', '', ?2, 'a.pdf', ?3, '', 0, 0, 0, '', '')",
                [id, folder, origin],
            )
        };
        add("b", "books", "linked").unwrap();
        assert!(add("c", "books", "linked").is_err());
        assert!(add("d", "scans", "copied").is_err());

        // Moving a file to another folder still invalidates its text, and deleting the
        // attachment still clears the download.
        let texts = "SELECT count(*) || '' FROM pdf_fts";
        assert_eq!(text(texts), "1");
        db.execute_batch(
            "UPDATE attachments SET folder = 'scans', origin = 'linked' WHERE id = 'a'",
        )
        .unwrap();
        assert_eq!(text(texts), "0");
        db.execute_batch("DELETE FROM attachments WHERE id = 'a'")
            .unwrap();
        assert_eq!(
            text("SELECT count(*) || '' FROM downloads WHERE attachment_id IS NULL"),
            "2"
        );
    }

    #[test]
    fn lock_waits_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let held = LibraryLock::acquire(&paths, WAIT).unwrap();
        let error = LibraryLock::acquire(&paths, WAIT).err().unwrap();
        assert_eq!((error.code, error.retryable), ("library_busy", true));
        drop(held);
        LibraryLock::acquire(&paths, WAIT).unwrap();
    }
}
