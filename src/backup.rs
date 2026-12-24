//! Verified backups and isolated restores.
//!
//! A snapshot is a directory that holds everything needed to rebuild a library:
//!
//! ```text
//! foli-backup-v2-20260102T030405Z-1a2b3c4d/
//!   manifest.json          size, modification time and SHA-256 of every other file
//!   library.sqlite3
//!   config/                config.toml, keybindings.toml and theme.toml, when present
//!   attachments/           every referenced file, under its path in the attachment directory
//!   folders/books/         the same for each named attachment folder, here `books`
//! ```
//!
//! Snapshots and restored homes are built in a private directory beside their destination,
//! checked there, and published with one rename. Nothing existing is ever overwritten.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::citekey::Formula;
use crate::config::{Citekeys, Config, Folders, Paths, valid_folder_name};
use crate::db::{self, LibraryLock};
use crate::error::{Error, Kind, Result};
use crate::library::Library;

const FORMAT: &str = "foli-backup";
/// Version 2 added named attachment folders. Version 1 is still read.
const VERSION: u32 = 2;
const PREFIX: &str = "foli-backup-v";
const MANIFEST: &str = "manifest.json";
const DATABASE: &str = "library.sqlite3";
const CONFIG_FILES: [&str; 3] = ["config.toml", "keybindings.toml", "theme.toml"];
/// Where a restored home keeps the original configuration. Foli never reads it.
const ORIGINAL_CONFIG: &str = "original-config";
/// Where a restored home keeps named attachment folders.
const RESTORED_FOLDERS: &str = "~/Attachments";

/// The result of creating, verifying or restoring a snapshot.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// The snapshot for `create` and `verify`, the restored home for `restore`.
    /// A dry run of `create` gives an example: the real name is chosen when saving.
    pub path: PathBuf,
    /// Records, including those in the trash.
    pub items: usize,
    /// Distinct attachment files. Several records may share one.
    pub files: usize,
    /// Total size of the database, configuration and attachments.
    pub bytes: u64,
    pub schema_version: i64,
    pub dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct Header {
    format: String,
    version: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    version: u32,
    created_at: String,
    schema_version: i64,
    items: usize,
    files: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    mtime_ns: i64,
    sha256: String,
}

impl Manifest {
    fn report(&self, path: PathBuf, dry_run: bool) -> Report {
        Report {
            path,
            items: self.items,
            files: self
                .files
                .iter()
                .filter(|entry| is_attachment(&entry.path))
                .count(),
            bytes: total(&self.files),
            schema_version: self.schema_version,
            dry_run,
        }
    }
}

/// What a checked database says should be in its snapshot.
struct Contents {
    schema_version: i64,
    items: usize,
    /// Folder names and paths.
    attachments: BTreeSet<(String, String)>,
}

/// The name of an attachment in a snapshot.
fn stored_name(folder: &str, path: &str) -> String {
    if folder.is_empty() {
        format!("attachments/{path}")
    } else {
        format!("folders/{folder}/{path}")
    }
}

/// The folder and path behind the name of an attachment in a snapshot.
fn parse_stored(name: &str) -> Option<(&str, &str)> {
    if let Some(path) = name.strip_prefix("attachments/") {
        return Some(("", path));
    }
    name.strip_prefix("folders/")?
        .split_once('/')
        .filter(|(folder, _)| valid_folder_name(folder))
}

fn is_attachment(name: &str) -> bool {
    parse_stored(name).is_some()
}

/// Identifies one state of a file. Any write or replacement changes it.
#[derive(Debug, PartialEq, Eq)]
struct Stamp([i64; 5], [u64; 2]);

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        Self(
            [
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                i64::try_from(metadata.len()).unwrap_or(i64::MAX),
            ],
            [metadata.dev(), metadata.ino()],
        )
    }
}

/// Save a new snapshot inside `directory`, which may not exist yet. Writers wait until every
/// file has been copied. A dry run reads all files but writes nothing and takes no lock.
pub fn create(library: &Library, directory: &Path, dry_run: bool) -> Result<Report> {
    let directory = absolute(directory)?;
    let folders = library.folders()?;
    let location = physical(&directory)?;
    for (_, folder) in folders.iter() {
        if location.starts_with(physical(folder)?) {
            return Err(Error::new(
                Kind::Invalid,
                "invalid_backup_directory",
                format!(
                    "{} is inside the attachment folder {}; choose another backup directory",
                    directory.display(),
                    folder.display()
                ),
            ));
        }
    }
    outside_snapshots(&location)?;
    if location.exists() && !location.is_dir() {
        return Err(Error::invalid(format!(
            "{} is not a directory",
            directory.display()
        )));
    }

    let timeout = library.config.lock_timeout();
    let lock = if dry_run {
        None
    } else {
        Some(LibraryLock::acquire(&library.paths, timeout)?)
    };
    // The caller's connection may be a private copy made before we had the lock.
    let live = db::open(&library.paths, timeout, false)?;
    let stamp: String = live.query_row("SELECT strftime('%Y%m%dT%H%M%SZ', 'now')", [], |row| {
        row.get(0)
    })?;
    let unique = Uuid::new_v4().simple().to_string();
    let path = directory.join(format!("{PREFIX}{VERSION}-{stamp}-{}", &unique[..8]));

    if dry_run {
        let copy = db::preview(&live)?;
        let contents = inspect(&copy)?;
        let mut bytes: u64 = copy
            .query_row(
                "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
                [],
                |row| row.get::<_, i64>(0),
            )?
            .unsigned_abs();
        for (name, source) in sources(library, &folders, &contents)? {
            bytes = bytes.saturating_add(transfer(&name, &source, true, None)?.0.size);
        }
        return Ok(Report {
            path,
            items: contents.items,
            files: contents.attachments.len(),
            bytes,
            schema_version: contents.schema_version,
            dry_run,
        });
    }

    fs::create_dir_all(&directory)
        .map_err(|error| Error::io(format!("cannot create {}", directory.display()), &error))?;
    let stage = stage(&directory)?;
    let database = stage.path().join(DATABASE);
    let mut copy = Connection::open(&database)?;
    if !matches!(Backup::new(&live, &mut copy)?.step(-1)?, StepResult::Done) {
        return Err(Error::busy());
    }
    let created_at = db::now(&copy)?;
    // A snapshot must be one self-contained file that can be read without side files.
    copy.pragma_update(None, "journal_mode", "DELETE")?;
    let contents = inspect(&copy)?;
    close(copy)?;

    let mut files = vec![transfer(DATABASE, &database, false, None)?.0];
    let mut observed = Vec::new();
    for (name, source) in sources(library, &folders, &contents)? {
        let target = stage.path().join(&name);
        let (entry, stamp) = transfer(&name, &source, true, Some((&target, None)))?;
        files.push(entry);
        observed.push((source, stamp));
    }
    // External programs do not know about our lock. Make sure all files belong together.
    for (source, stamp) in &observed {
        let found = fs::metadata(source)
            .map_err(|error| Error::io(format!("cannot read {}", source.display()), &error))?;
        if Stamp::of(&found) != *stamp {
            return Err(changed(source));
        }
    }
    drop(live);
    drop(lock);

    let manifest = Manifest {
        format: FORMAT.into(),
        version: VERSION,
        created_at,
        schema_version: contents.schema_version,
        items: contents.items,
        files,
    };
    let text = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| Error::new(Kind::Failure, "serialization_failed", error.to_string()))?;
    write_new(&stage.path().join(MANIFEST), &text)?;
    let checked = check(stage.path())?;
    sync_tree(stage.path())?;
    publish(stage.path(), &path, false)?;
    Ok(checked.report(path, false))
}

/// Check a snapshot completely without changing it.
pub fn verify(snapshot: &Path) -> Result<Report> {
    let snapshot = absolute(snapshot)?;
    Ok(check(&snapshot)?.report(snapshot, false))
}

/// Rebuild a library in `destination`, a new or empty directory to use as `HOME` with the XDG
/// variables unset. Exports and external commands are off in the restored configuration.
pub fn restore(snapshot: &Path, destination: &Path, dry_run: bool) -> Result<Report> {
    let snapshot = absolute(snapshot)?;
    let destination = absolute(destination)?;
    let manifest = check(&snapshot)?;
    let supported = db::CURRENT_SCHEMA;
    if manifest.schema_version > supported {
        return Err(Error::new(
            Kind::Failure,
            "library_too_new",
            format!(
                "the backup uses schema {}; this Foli supports up to {supported}",
                manifest.schema_version
            ),
        ));
    }

    require_free(&destination)?;
    let home = physical(&destination)?;
    if home.starts_with(physical(&snapshot)?) {
        return Err(Error::invalid("cannot restore into the backup itself"));
    }
    outside_snapshots(&home)?;
    outside_live_library(&home)?;
    let parent = home
        .parent()
        .ok_or_else(|| Error::invalid("cannot restore into the root directory"))?;
    if dry_run {
        return Ok(manifest.report(destination, true));
    }

    fs::create_dir_all(parent)
        .map_err(|error| Error::io(format!("cannot create {}", parent.display()), &error))?;
    let stage = stage(parent)?;
    let paths = Paths::resolve(|name| (name == "HOME").then(|| stage.path().into()))?;
    let attachments = paths.expand(&Config::default().attachments.directory)?;
    create_dir(&attachments)?;
    let mut named = BTreeSet::new();
    for entry in &manifest.files {
        let target = if entry.path == DATABASE {
            paths.database()
        } else if let Some(name) = entry.path.strip_prefix("config/") {
            paths.config_dir.join(ORIGINAL_CONFIG).join(name)
        } else if let Some((folder, name)) = parse_stored(&entry.path) {
            if folder.is_empty() {
                attachments.join(name)
            } else {
                named.insert(folder.to_string());
                paths.expand(RESTORED_FOLDERS)?.join(folder).join(name)
            }
        } else {
            return Err(damaged(format!("unexpected file {}", entry.path)));
        };
        let source = snapshot.join(&entry.path);
        let copied = transfer(
            &entry.path,
            &source,
            false,
            Some((&target, Some(entry.mtime_ns))),
        )?;
        let written = transfer(&entry.path, &target, false, None)?;
        if copied.0.sha256 != entry.sha256 || written.0.sha256 != entry.sha256 {
            return Err(damaged(format!("{} changed while restoring", entry.path)));
        }
    }
    activate_config(&paths, &named)?;

    let connection = Connection::open(paths.database())?;
    connection.execute_batch("PRAGMA foreign_keys = ON; DELETE FROM pending_work;")?;
    if manifest.schema_version >= 5 {
        connection.execute_batch(
            "DELETE FROM download_stage;
            UPDATE downloads SET state='cancelled' WHERE state IN ('queued','running');",
        )?;
    }
    // Migrations set this once, for new libraries. The snapshot had to turn it off.
    connection.pragma_update(None, "journal_mode", "WAL")?;
    let contents = inspect(&connection)?;
    close(connection)?;
    if contents.items != manifest.items {
        return Err(damaged("the restored database is incomplete"));
    }

    sync_tree(stage.path())?;
    publish(stage.path(), &home, true)?;
    Ok(manifest.report(destination, false))
}

/// Configuration that cannot reach anything outside the restored home.
fn activate_config(paths: &Paths, folders: &BTreeSet<String>) -> Result<()> {
    let original = paths.config_dir.join(ORIGINAL_CONFIG);
    let formula = fs::read_to_string(original.join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str::<Config>(&text).ok())
        .map(|config| config.citekeys.formula)
        .filter(|formula| Formula::parse(formula).is_ok())
        .unwrap_or_else(|| Citekeys::default().formula);
    let folders: String = folders
        .iter()
        .map(|name| format!("{name} = \"{RESTORED_FOLDERS}/{name}\"\n"))
        .collect();
    let text = format!(
        "# Restored by Foli. Automatic exports and downloads are off. Original commands were omitted.\n\
         # The original files are in {ORIGINAL_CONFIG}/ for reference.\n\
         exports = []\n\n\
         [attachments]\ndirectory = \"~/Library\"\n\n\
         [attachments.folders]\n{folders}\n\
         [citekeys]\nformula = {}\n\n\
         [downloads]\non_identifier_import = false\nproviders = []\n",
        toml::Value::String(formula)
    );
    toml::from_str::<Config>(&text).map_err(|error| Error::config(error.to_string()))?;
    write_new(&paths.config_dir.join("config.toml"), text.as_bytes())?;

    // Key bindings only name built-in actions, so they are safe to keep.
    let name = "keybindings.toml";
    if let Ok(text) = fs::read_to_string(original.join(name))
        && crate::tui::valid_bindings(&text)
    {
        write_new(&paths.config_dir.join(name), text.as_bytes())?;
    }
    Ok(())
}

/// Every check that does not depend on where the snapshot will be used.
fn check(root: &Path) -> Result<Manifest> {
    let metadata = fs::symlink_metadata(root).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            Error::new(
                Kind::NotFound,
                "backup_not_found",
                format!("{} does not exist", root.display()),
            )
        } else {
            Error::io(format!("cannot read {}", root.display()), &error)
        }
    })?;
    if !metadata.is_dir() {
        return Err(damaged(format!("{} is not a directory", root.display())));
    }
    let mut found = walk(root)?;
    if !found.remove(MANIFEST) {
        return Err(damaged(format!("{MANIFEST} is missing")));
    }
    let manifest = read_manifest(&root.join(MANIFEST))?;

    let mut listed = BTreeSet::new();
    for entry in &manifest.files {
        check_relative(&entry.path)?;
        let known = entry.path == DATABASE
            || is_attachment(&entry.path)
            || entry
                .path
                .strip_prefix("config/")
                .is_some_and(|name| CONFIG_FILES.contains(&name));
        if !known {
            return Err(damaged(format!("unexpected entry {}", entry.path)));
        }
        if !listed.insert(entry.path.clone()) {
            return Err(damaged(format!("{} is listed twice", entry.path)));
        }
    }
    if !listed.contains(DATABASE) {
        return Err(damaged("the manifest does not list the database"));
    }
    same_files("the manifest", &listed, "the directory", &found)?;

    for entry in &manifest.files {
        let actual = transfer(&entry.path, &root.join(&entry.path), false, None)?.0;
        if actual.size != entry.size || actual.sha256 != entry.sha256 {
            return Err(damaged(format!(
                "{} does not match its checksum",
                entry.path
            )));
        }
    }

    let database = root.join(DATABASE);
    // Opening a WAL database would create files in the snapshot. Bytes 18 and 19 are 1 for
    // rollback journals.
    let mut header = [0; 20];
    open_regular(&database, false)?
        .0
        .read_exact(&mut header)
        .map_err(|_| damaged("the database is truncated"))?;
    if !header.starts_with(b"SQLite format 3\0") || header[18..] != [1, 1] {
        return Err(damaged("the database has an unexpected format"));
    }
    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let contents = inspect(&connection)?;
    close(connection)?;
    if contents.schema_version != manifest.schema_version || contents.items != manifest.items {
        return Err(damaged("the manifest describes a different database"));
    }
    let attached: BTreeSet<String> = listed
        .iter()
        .filter(|path| is_attachment(path))
        .cloned()
        .collect();
    let expected = contents
        .attachments
        .iter()
        .map(|(folder, path)| stored_name(folder, path))
        .collect();
    same_files("the database", &expected, "the manifest", &attached)?;
    Ok(manifest)
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    let mut text = String::new();
    open_regular(path, false)?
        .0
        .read_to_string(&mut text)
        .map_err(|error| Error::io(format!("cannot read {}", path.display()), &error))?;
    let invalid = |error: serde_json::Error| damaged(format!("{MANIFEST}: {error}"));
    let header: Header = serde_json::from_str(&text).map_err(invalid)?;
    if header.format != FORMAT || !(1..=VERSION).contains(&header.version) {
        return Err(Error::new(
            Kind::Failure,
            "backup_unsupported",
            format!(
                "unsupported backup format '{}' version {}",
                header.format, header.version
            ),
        ));
    }
    serde_json::from_str(&text).map_err(invalid)
}

fn same_files(
    left_name: &str,
    left: &BTreeSet<String>,
    right_name: &str,
    right: &BTreeSet<String>,
) -> Result<()> {
    let (has, lacks, path) = if let Some(path) = left.difference(right).next() {
        (left_name, right_name, path)
    } else if let Some(path) = right.difference(left).next() {
        (right_name, left_name, path)
    } else {
        return Ok(());
    };
    Err(damaged(format!("{path} is in {has} but not in {lacks}")))
}

fn inspect(connection: &Connection) -> Result<Contents> {
    let problems = db::rows(connection, "PRAGMA integrity_check", [], |row| {
        row.get::<_, String>(0)
    })?;
    if problems != ["ok"] {
        return Err(damaged(format!(
            "the database is damaged: {}",
            problems.join("; ")
        )));
    }
    let broken = db::rows(connection, "PRAGMA foreign_key_check", [], |row| {
        row.get::<_, String>(0)
    })?;
    if let Some(table) = broken.first() {
        return Err(damaged(format!(
            "the database has broken references in {table}"
        )));
    }
    let schema_version = schema_version(connection)?;
    // Older snapshots are read without upgrading them.
    let sql = if schema_version >= 8 {
        "SELECT DISTINCT folder, path FROM attachments"
    } else {
        "SELECT DISTINCT '', path FROM attachments"
    };
    let attachments: BTreeSet<(String, String)> =
        db::rows(connection, sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?
            .into_iter()
            .collect();
    for (folder, path) in &attachments {
        check_relative(path)?;
        if !folder.is_empty() && !valid_folder_name(folder) {
            return Err(damaged(format!("'{folder}' is not a folder name")));
        }
    }
    let items: i64 = connection.query_row("SELECT count(*) FROM items", [], |row| row.get(0))?;
    Ok(Contents {
        schema_version,
        items: usize::try_from(items).unwrap_or_default(),
        attachments,
    })
}

fn schema_version(connection: &Connection) -> Result<i64> {
    Ok(connection.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

/// Snapshot names and live locations of the configuration and attachments.
/// Reports every missing file at once.
fn sources(
    library: &Library,
    folders: &Folders,
    contents: &Contents,
) -> Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for name in CONFIG_FILES {
        let path = library.paths.config_dir.join(name);
        match path.symlink_metadata() {
            Ok(_) => found.push((format!("config/{name}"), path)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::io(format!("cannot read {}", path.display()), &error));
            }
        }
    }
    for (folder, path) in &contents.attachments {
        let root = folders.get(folder).ok_or_else(|| {
            Error::new(
                Kind::Failure,
                "backup_incomplete",
                format!(
                    "{folder}: {path} cannot be backed up; add '{folder}' under [attachments.folders]"
                ),
            )
        })?;
        found.push((stored_name(folder, path), root.join(path)));
    }
    let missing: Vec<String> = found
        .iter()
        .filter(|(_, path)| !path.is_file())
        .map(|(_, path)| path.to_string_lossy().into_owned())
        .collect();
    if let Some(first) = missing.first() {
        return Err(Error::new(
            Kind::Failure,
            "backup_incomplete",
            format!(
                "{} file(s) cannot be backed up, starting with {first}; restore or relink them first",
                missing.len()
            ),
        )
        .details(serde_json::json!({ "missing": missing })));
    }
    Ok(found)
}

/// Read a regular file completely, hash it and optionally copy it to a new file. Fails if it
/// changes meanwhile. Live files may be symbolic links (`follow`); snapshot files may not.
fn transfer(
    name: &str,
    source: &Path,
    follow: bool,
    target: Option<(&Path, Option<i64>)>,
) -> Result<(Entry, Stamp)> {
    let unreadable =
        |error: io::Error| Error::io(format!("cannot read {}", source.display()), &error);
    let (mut input, metadata) = open_regular(source, follow)?;
    let stamp = Stamp::of(&metadata);
    let mut output = match target {
        Some((path, _)) => Some((create_file(path)?, path)),
        None => None,
    };
    let unwritable = |path: &Path, error: io::Error| {
        Error::io(format!("cannot write {}", path.display()), &error)
    };

    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    let mut size = 0u64;
    loop {
        let count = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(unreadable(error)),
        };
        size += count as u64;
        hasher.update(&buffer[..count]);
        if let Some((file, path)) = &mut output {
            file.write_all(&buffer[..count])
                .map_err(|error| unwritable(path, error))?;
        }
    }
    let after = input.metadata().map_err(unreadable)?;
    let current = if follow {
        fs::metadata(source)
    } else {
        fs::symlink_metadata(source)
    }
    .map_err(unreadable)?;
    if size != metadata.len() || Stamp::of(&after) != stamp || Stamp::of(&current) != stamp {
        return Err(changed(source));
    }

    let mut mtime_ns = metadata
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec());
    if let Some((_, Some(wanted))) = target {
        mtime_ns = wanted;
    }
    if let Some((file, path)) = output {
        // Foli compares modification times to notice edits, so copies keep them.
        file.set_times(FileTimes::new().set_modified(system_time(mtime_ns)))
            .and_then(|()| file.sync_all())
            .map_err(|error| unwritable(path, error))?;
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let entry = Entry {
        path: name.to_string(),
        size,
        mtime_ns,
        sha256,
    };
    Ok((entry, stamp))
}

fn system_time(ns: i64) -> SystemTime {
    let distance = Duration::from_nanos(ns.unsigned_abs());
    if ns < 0 {
        UNIX_EPOCH - distance
    } else {
        UNIX_EPOCH + distance
    }
}

/// Check the type before opening, because opening a FIFO blocks and devices may react.
fn open_regular(path: &Path, follow: bool) -> Result<(File, Metadata)> {
    let failed = |error: io::Error| Error::io(format!("cannot read {}", path.display()), &error);
    let before = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(failed)?;
    if !before.is_file() {
        return Err(unsafe_file(path));
    }
    let file = File::open(path).map_err(failed)?;
    let opened = file.metadata().map_err(failed)?;
    if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return Err(changed(path));
    }
    Ok((file, opened))
}

/// All files below `root`, by relative path. Only directories and regular files are allowed.
fn walk(root: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let directory = root.join(&relative);
        let failed =
            |error: io::Error| Error::io(format!("cannot read {}", directory.display()), &error);
        for entry in fs::read_dir(&directory).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let path = relative.join(entry.file_name());
            let kind = entry.file_type().map_err(failed)?; // does not follow links
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let name = path
                    .to_str()
                    .ok_or_else(|| damaged(format!("{} is not valid UTF-8", path.display())))?;
                files.insert(name.to_string());
            } else {
                return Err(unsafe_file(&entry.path()));
            }
        }
    }
    Ok(files)
}

/// Accept only plain relative paths in their shortest form, so equal files have equal names.
fn check_relative(path: &str) -> Result<()> {
    let parts: Option<Vec<&str>> = Path::new(path)
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    let plain = parts.is_some_and(|parts| !parts.is_empty() && parts.join("/") == path);
    if !plain || path.contains('\0') {
        return Err(Error::new(
            Kind::Failure,
            "unsafe_path",
            format!("'{path}' is not a safe relative path"),
        ));
    }
    Ok(())
}

/// Absolute, without trailing slashes, which would make lookups follow a final link.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path)
        .map(|path| path.components().collect())
        .map_err(|error| Error::invalid(format!("invalid path {}: {error}", path.display())))
}

/// Resolve symbolic links in the part of a path that exists.
fn physical(path: &Path) -> Result<PathBuf> {
    let mut missing: Vec<&OsStr> = Vec::new();
    let mut current = path;
    loop {
        match fs::canonicalize(current) {
            Ok(mut found) => {
                if !missing.is_empty() && !found.is_dir() {
                    return Err(Error::invalid(format!(
                        "{} is not a directory",
                        current.display()
                    )));
                }
                found.extend(missing.iter().rev());
                return Ok(found);
            }
            Err(error)
                if error.kind() == ErrorKind::NotFound && current.symlink_metadata().is_err() =>
            {
                let unusable = || Error::invalid(format!("cannot resolve {}", path.display()));
                missing.push(current.file_name().ok_or_else(unusable)?);
                current = current.parent().ok_or_else(unusable)?;
            }
            Err(error) => {
                return Err(Error::io(
                    format!("cannot resolve {}", current.display()),
                    &error,
                ));
            }
        }
    }
}

fn require_free(destination: &Path) -> Result<()> {
    let failed =
        |error: io::Error| Error::io(format!("cannot read {}", destination.display()), &error);
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed(error)),
        Ok(found) if !found.is_dir() => Err(Error::conflict(
            "destination_not_empty",
            format!("{} exists and is not a directory", destination.display()),
        )),
        Ok(_) => match fs::read_dir(destination).map_err(failed)?.next() {
            None => Ok(()),
            Some(_) => Err(not_empty(destination)),
        },
    }
}

/// An extra file would make an existing snapshot fail verification.
fn outside_snapshots(path: &Path) -> Result<()> {
    let inside = path.ancestors().any(|ancestor| {
        ancestor
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(PREFIX))
            && ancestor.join(MANIFEST).exists()
    });
    if inside {
        return Err(Error::invalid(format!(
            "{} is inside an existing backup",
            path.display()
        )));
    }
    Ok(())
}

/// Keep restored files out of the current user's library. A broken configuration must not
/// prevent recovery, so the default locations stand in for it.
fn outside_live_library(home: &Path) -> Result<()> {
    let Ok(paths) = Paths::from_env() else {
        return Ok(());
    };
    let config = Config::load(&paths).unwrap_or_default();
    let folders = config.attachments.resolve(&paths).ok();
    let attachments: Vec<PathBuf> = folders
        .iter()
        .flat_map(Folders::iter)
        .map(|(_, path)| path.to_path_buf())
        .collect();
    let live = [paths.config_dir, paths.data_dir, paths.state_dir];
    for directory in live.into_iter().chain(attachments) {
        if physical(&directory).is_ok_and(|directory| home.starts_with(directory)) {
            return Err(Error::conflict(
                "protected_path",
                format!(
                    "cannot restore inside {}, which belongs to the current library",
                    directory.display()
                ),
            ));
        }
    }
    Ok(())
}

/// A private directory that disappears again unless it is published.
fn stage(parent: &Path) -> Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".foli-stage-")
        .tempdir_in(parent)
        .map_err(|error| Error::io(format!("cannot write to {}", parent.display()), &error))
}

/// Move a finished directory to its final name. Renaming a directory replaces an empty one but
/// fails for anything else, so an empty directory reserves the name without risk.
fn publish(stage: &Path, target: &Path, may_exist: bool) -> Result<()> {
    let failed =
        |error: io::Error| Error::io(format!("cannot create {}", target.display()), &error);
    let reserved = match fs::create_dir(target) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            if !may_exist {
                return Err(not_empty(target));
            }
            false
        }
        Err(error) => return Err(failed(error)),
    };
    if let Err(error) = fs::rename(stage, target) {
        if reserved {
            let _ = fs::remove_dir(target); // only succeeds while it is empty
        }
        return Err(match error.kind() {
            ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists => not_empty(target),
            _ => failed(error),
        });
    }
    if let Some(parent) = target.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .map_err(|error| Error::io(format!("cannot create {}", path.display()), &error))
}

/// Create a private file that did not exist, along with its directory.
fn create_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| Error::io(format!("cannot create {}", path.display()), &error))
}

fn write_new(path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = create_file(path)?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| Error::io(format!("cannot write {}", path.display()), &error))
}

/// Make everything durable before publication. SQLite wrote the database itself.
fn sync_tree(directory: &Path) -> Result<()> {
    let failed =
        |error: io::Error| Error::io(format!("cannot save {}", directory.display()), &error);
    for entry in fs::read_dir(directory).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if entry.file_type().map_err(failed)?.is_dir() {
            sync_tree(&entry.path())?;
        } else {
            File::open(entry.path())
                .and_then(|file| file.sync_all())
                .map_err(failed)?;
        }
    }
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(failed)
}

fn close(connection: Connection) -> Result<()> {
    connection.close().map_err(|(_, error)| Error::from(error))
}

fn total(files: &[Entry]) -> u64 {
    files
        .iter()
        .fold(0, |sum, entry| sum.saturating_add(entry.size))
}

fn damaged(message: impl Into<String>) -> Error {
    Error::new(Kind::Failure, "backup_invalid", message)
}

fn unsafe_file(path: &Path) -> Error {
    Error::new(
        Kind::Failure,
        "unsafe_file",
        format!("{} is not a regular file", path.display()),
    )
}

fn changed(path: &Path) -> Error {
    Error::new(
        Kind::Failure,
        "file_changed",
        format!("{} changed while it was being read", path.display()),
    )
    .retryable(true)
}

fn not_empty(path: &Path) -> Error {
    Error::conflict(
        "destination_not_empty",
        format!("{} already exists and is not empty", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::attachments::{AttachOptions, FileStatus};
    use crate::config::Format;
    use crate::model::Patch;

    fn paths(home: &Path) -> Paths {
        Paths::resolve(|name| (name == "HOME").then(|| home.into())).unwrap()
    }

    fn open(home: &Path) -> Library {
        let paths = paths(home);
        let config = Config::load(&paths).unwrap();
        Library::open(paths, config, true).unwrap()
    }

    fn add(library: &mut Library, title: &str) -> String {
        let patch = Patch::from_json(&format!(r#"{{"type":"book","title":"{title}"}}"#)).unwrap();
        library.add(&patch, false).unwrap().value.item.id
    }

    fn attach(library: &mut Library, id: &str, path: &Path) -> PathBuf {
        library
            .attach(id, path, &AttachOptions::default())
            .unwrap()
            .value
            .path
            .unwrap()
    }

    /// One copied file, and one linked in place that an active and a trashed item share.
    fn sample(home: &Path) -> (Library, [String; 2]) {
        let config = home.join(".config/foli");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("config.toml"),
            "[citekeys]\nformula = \"auth + '-' + year\"\n[viewers]\npdf = \"/opt/viewer\"\n",
        )
        .unwrap();
        fs::write(config.join("keybindings.toml"), "[normal]\nquit = [\"Q\"]").unwrap();
        fs::create_dir_all(home.join("Library/nested")).unwrap();
        fs::write(home.join("paper.pdf"), "paper").unwrap();
        fs::write(home.join("Library/nested/shared file.pdf"), "shared").unwrap();

        let mut library = open(home);
        let first = add(&mut library, "First");
        let second = add(&mut library, "Second");
        attach(&mut library, &first, &home.join("paper.pdf"));
        for id in [&first, &second] {
            attach(
                &mut library,
                id,
                &home.join("Library/nested/shared file.pdf"),
            );
        }
        library.set_trashed(&second, true, None, false).unwrap();
        (library, [first, second])
    }

    fn entries(directory: &Path) -> usize {
        fs::read_dir(directory).unwrap().count()
    }

    #[test]
    fn a_restored_library_matches_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, ids) = sample(&home);
        // Annotated by another program after it was attached.
        let shared = home.join("Library/nested/shared file.pdf");
        fs::write(&shared, "shared and annotated").unwrap();
        library
            .connection
            .execute(
                "INSERT INTO pending_work (job_type, target, state, updated_at)
                 VALUES ('export', '/elsewhere.bib', 'pending', '')",
                [],
            )
            .unwrap();

        let backups = dir.path().join("new/backups");
        let saved = create(&library, &backups, false).unwrap();
        assert_eq!((saved.items, saved.files), (2, 2));
        assert_eq!(saved.path.parent().unwrap(), backups);
        assert_eq!(entries(&backups), 1);
        let verified = verify(&saved.path).unwrap();
        assert_eq!(verified.path, saved.path);
        assert_eq!(verified.bytes, saved.bytes);

        let target = dir.path().join("restored");
        let report = restore(&saved.path, &target, false).unwrap();
        assert_eq!((&report.path, report.items, report.files), (&target, 2, 2));
        // Restoring did not touch the snapshot.
        verify(&saved.path).unwrap();

        let copy = open(&target);
        for id in &ids {
            assert_eq!(copy.show(id).unwrap(), library.show(id).unwrap());
        }
        assert_eq!(
            copy.export(&[], Format::Biblatex).unwrap().text,
            library.export(&[], Format::Biblatex).unwrap().text
        );
        let pending = |library: &Library| -> i64 {
            library
                .connection
                .query_row("SELECT count(*) FROM pending_work", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!((pending(&copy), pending(&library)), (0, 1));
        let journal: String = copy
            .connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "wal");
        assert_eq!(
            fs::read(target.join("Library/nested/shared file.pdf")).unwrap(),
            b"shared and annotated"
        );
        // Modification times survive, so the untouched file still counts as unchanged.
        let files = copy.show(&ids[0]).unwrap().attachments;
        assert_eq!(copy.attachment_status(&files[0]).unwrap(), FileStatus::Ok);

        assert!(copy.config.exports.is_empty());
        assert!(copy.config.viewers.is_empty());
        assert_eq!(copy.config.citekeys.formula, "auth + '-' + year");
        assert_eq!(copy.config.attachments.directory, "~/Library");
        let config = target.join(".config/foli");
        assert!(config.join("keybindings.toml").is_file());
        let original = fs::read_to_string(config.join("original-config/config.toml")).unwrap();
        assert!(original.contains("/opt/viewer"));
        assert!(!target.join("Library/references.bib").exists());
    }

    #[test]
    fn named_folders_are_restored_inside_the_new_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (_, ids) = sample(&home);
        let books = dir.path().join("Books");
        fs::create_dir_all(books.join("nested")).unwrap();
        // The same path as a file in the main directory.
        let book = books.join("nested/shared file.pdf");
        fs::write(&book, "book").unwrap();
        fs::write(
            home.join(".config/foli/config.toml"),
            format!("[attachments.folders]\nbooks = \"{}\"\n", books.display()),
        )
        .unwrap();
        let mut library = open(&home);
        attach(&mut library, &ids[0], &book);

        let error = create(&library, &books.join("backups"), false).unwrap_err();
        assert_eq!(error.code, "invalid_backup_directory");
        let backups = dir.path().join("backups");
        let saved = create(&library, &backups, false).unwrap();
        assert_eq!(saved.files, 3);
        assert_eq!(
            fs::read(saved.path.join("folders/books/nested/shared file.pdf")).unwrap(),
            b"book"
        );

        let target = dir.path().join("restored");
        restore(&saved.path, &target, false).unwrap();
        let copy = open(&target);
        let item = copy.show(&ids[0]).unwrap();
        assert_eq!(item, library.show(&ids[0]).unwrap());
        assert_eq!(
            copy.attachment_path(&item.attachments[2]).unwrap(),
            target.join("Attachments/books/nested/shared file.pdf")
        );
        for file in &item.attachments {
            assert_eq!(copy.attachment_status(file).unwrap(), FileStatus::Ok);
        }

        // Without its folder, a snapshot would be incomplete.
        fs::remove_file(home.join(".config/foli/config.toml")).unwrap();
        let error = create(&open(&home), &backups, false).unwrap_err();
        assert_eq!(error.code, "backup_incomplete");
        assert!(error.message.contains("attachments.folders"));
    }

    #[test]
    fn dry_runs_write_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, _) = sample(&home);
        let backups = dir.path().join("backups");
        let planned = create(&library, &backups, true).unwrap();
        assert!(planned.dry_run);
        assert_eq!((planned.items, planned.files), (2, 2));
        assert!(!backups.exists());

        let saved = create(&library, &backups, false).unwrap();
        let target = dir.path().join("a/restored");
        let planned = restore(&saved.path, &target, true).unwrap();
        assert_eq!((planned.path, planned.items), (target, 2));
        assert!(!dir.path().join("a").exists());
    }

    #[test]
    fn a_missing_attachment_leaves_no_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, _) = sample(&home);
        // Only the shared file is gone; the trashed item still needs it too.
        fs::remove_file(home.join("Library/nested/shared file.pdf")).unwrap();
        let backups = dir.path().join("backups");
        for dry_run in [true, false] {
            let error = create(&library, &backups, dry_run).unwrap_err();
            assert_eq!(error.code, "backup_incomplete");
        }
        assert_eq!(entries(&backups), 0);
    }

    #[test]
    fn backups_stay_out_of_the_attachment_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, _) = sample(&home);
        symlink(home.join("Library"), dir.path().join("alias")).unwrap();
        for directory in [
            home.join("Library"),
            home.join("Library/new/backups"),
            dir.path().join("alias/backups"),
        ] {
            let error = create(&library, &directory, false).unwrap_err();
            assert_eq!(error.code, "invalid_backup_directory");
        }
        assert!(!home.join("Library/new").exists());
        let saved = create(&library, dir.path(), false).unwrap();
        assert!(create(&library, &saved.path.join("inside"), false).is_err());
    }

    #[test]
    fn linked_files_are_stored_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (mut library, ids) = sample(&home);
        fs::write(dir.path().join("outside.pdf"), "outside").unwrap();
        let link = home.join("Library/link.pdf");
        symlink(dir.path().join("outside.pdf"), &link).unwrap();
        attach(&mut library, &ids[0], &link);
        let saved = create(&library, &dir.path().join("backups"), false).unwrap();
        let stored = saved.path.join("attachments/link.pdf");
        assert!(fs::symlink_metadata(&stored).unwrap().is_file());
        assert_eq!(fs::read(stored).unwrap(), b"outside");
    }

    #[test]
    fn damaged_snapshots_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, _) = sample(&home);
        let shared = "attachments/nested/shared file.pdf";
        let edit_manifest = |root: &Path, from: &str, to: &str| {
            let path = root.join(MANIFEST);
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains(from));
            fs::write(path, text.replace(from, to)).unwrap();
        };
        type DamageCase<'a> = (&'a str, &'a dyn Fn(&Path));
        let damage: [DamageCase<'_>; 8] = [
            ("backup_invalid", &|root| {
                fs::write(root.join(shared), "SHARED").unwrap();
            }),
            ("backup_invalid", &|root| {
                fs::remove_file(root.join(shared)).unwrap();
            }),
            ("backup_invalid", &|root| {
                fs::write(root.join("attachments/extra"), "").unwrap();
            }),
            ("backup_invalid", &|root| {
                fs::remove_file(root.join(MANIFEST)).unwrap();
            }),
            ("unsafe_file", &|root| {
                fs::remove_file(root.join(shared)).unwrap();
                symlink(
                    home.join("Library/nested/shared file.pdf"),
                    root.join(shared),
                )
                .unwrap();
            }),
            ("unsafe_path", &|root| {
                edit_manifest(root, shared, "attachments/../../escape.pdf");
            }),
            ("backup_unsupported", &|root| {
                edit_manifest(root, "\"version\": 2", "\"version\": 3");
            }),
            // Consistent with the manifest, but the database still refers to the old name.
            ("backup_invalid", &|root| {
                let renamed = "attachments/nested/other.pdf";
                fs::rename(root.join(shared), root.join(renamed)).unwrap();
                edit_manifest(root, shared, renamed);
            }),
        ];
        for (index, (code, damage)) in damage.iter().enumerate() {
            let saved = create(&library, &dir.path().join("backups"), false).unwrap();
            damage(&saved.path);
            assert_eq!(verify(&saved.path).unwrap_err().code, *code, "{index}");
            let target = dir.path().join("restored");
            assert!(restore(&saved.path, &target, false).is_err(), "{index}");
            assert!(!target.exists(), "{index}");
        }
        assert_eq!(
            verify(&dir.path().join("absent")).unwrap_err().code,
            "backup_not_found"
        );
    }

    #[test]
    fn restoring_needs_a_new_or_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let (library, _) = sample(&home);
        let saved = create(&library, &dir.path().join("backups"), false).unwrap();

        let used = dir.path().join("used");
        fs::create_dir(&used).unwrap();
        fs::write(used.join("keep"), "mine").unwrap();
        for dry_run in [true, false] {
            let error = restore(&saved.path, &used, dry_run).unwrap_err();
            assert_eq!(error.code, "destination_not_empty");
        }
        assert_eq!(fs::read(used.join("keep")).unwrap(), b"mine");
        assert_eq!(entries(&used), 1);

        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let link = dir.path().join("link");
        symlink(&empty, &link).unwrap();
        assert!(restore(&saved.path, &link, false).is_err());
        assert!(restore(&saved.path, &saved.path.join("inside"), false).is_err());
        restore(&saved.path, &empty, false).unwrap();
        assert!(empty.join(".local/share/foli/library.sqlite3").is_file());
    }

    #[test]
    fn publishing_never_replaces_files() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        let target = dir.path().join("target");
        for path in [&stage, &target] {
            fs::create_dir(path).unwrap();
            fs::write(path.join("file"), path.to_str().unwrap()).unwrap();
        }
        for may_exist in [true, false] {
            assert!(publish(&stage, &target, may_exist).is_err());
        }
        assert_eq!(
            fs::read_to_string(target.join("file")).unwrap(),
            target.to_str().unwrap()
        );
    }

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for good in ["a.pdf", "a/b c.pdf", "..a"] {
            check_relative(good).unwrap();
        }
        for bad in ["", "/a", "../a", "a/../b", "./a", "a//b", "a/", "a\0b"] {
            assert!(check_relative(bad).is_err(), "{bad:?}");
        }
    }
}
