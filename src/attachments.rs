//! Attachment files: naming, copying, linking in place, relinking and status.
//!
//! Hashing and copying happen before the library lock is taken. The copy is staged beside its
//! destination and published under a new name, so no existing file is ever overwritten.
//! Detaching a file leaves it on disk.
//!
//! Copies and downloads go to the main attachment directory. Files in it or in a folder named in
//! the configuration are linked in place. Foli never renames or deletes files in named folders.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::config::Folders;
use crate::db;
use crate::error::{Error, Kind, Result, Warning};
use crate::library::{Change, Library, Outcome, load, require_active, require_revision, resolve};
use crate::model::{Attachment, Contributor, Item, Origin, Role};
use crate::text;

/// Longest file name common Linux filesystems accept, in bytes.
const NAME_LIMIT: usize = 255;

#[derive(Debug, Clone, Default)]
pub struct AttachOptions {
    pub label: Option<String>,
    /// Make this the primary file. The first attachment always is.
    pub primary: bool,
    pub if_revision: Option<i64>,
    pub dry_run: bool,
}

/// The result of every attachment operation.
#[derive(Debug)]
pub struct Attached {
    pub item: Item,
    pub attachment: Attachment,
    /// `None` if the folder of the file is not configured.
    pub path: Option<PathBuf>,
    /// An existing attachment can change without creating another record.
    pub created: bool,
    /// False when the request was already satisfied.
    pub changed: bool,
    /// The file itself was removed from disk too.
    pub deleted: bool,
}

impl Attached {
    /// How to report a removed attachment.
    pub fn detach_verb(&self) -> &'static str {
        if self.deleted {
            "Detached and deleted:"
        } else {
            "Detached, file kept:"
        }
    }

    /// The absolute path, if it is known.
    pub fn location(&self) -> String {
        match &self.path {
            Some(path) => path.to_string_lossy().into_owned(),
            None => self.attachment.name(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Ok,
    /// Size or modification time differ from the last observation.
    Modified,
    Missing,
}

impl FileStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Modified => "modified",
            Self::Missing => "missing",
        }
    }
}

/// Where a file would go, worked out without reading its contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub path: PathBuf,
    pub copy: bool,
}

struct Content {
    size: i64,
    mtime_ns: i64,
    sha256: String,
}

/// A validated, private file. Hash it outside the write transaction, then use the
/// same collision handling as a manual copy under the library lock.
pub(crate) struct Downloaded<'a> {
    content: Content,
    file: NamedTempFile,
    provider: &'a str,
    identifier: &'a str,
}

impl<'a> Downloaded<'a> {
    pub(crate) fn new(file: NamedTempFile, provider: &'a str, identifier: &'a str) -> Result<Self> {
        file.as_file()
            .sync_all()
            .map_err(|e| Error::io("cannot sync PDF", &e))?;
        let content = observe(file.path())?;
        Ok(Self {
            content,
            file,
            provider,
            identifier,
        })
    }

    pub(crate) fn publish(
        self,
        db: &Connection,
        item: &Item,
        folders: &Folders,
        template: &str,
        published: &mut Option<PathBuf>,
    ) -> Result<(String, &'static str)> {
        let Self {
            content,
            file,
            provider,
            identifier,
        } = self;
        for a in &item.attachments {
            let Some(path) = folders.path(a) else {
                continue;
            };
            if fs::metadata(&path).is_ok_and(|m| m.is_file() && size(&m) == content.size)
                && observe(&path).is_ok_and(|other| other.sha256 == content.sha256)
            {
                return Ok((a.id.clone(), "skipped"));
            }
        }
        let name = FileName::new(template, item, None, Some("pdf"))?;
        let Settled { place, origin } = settle(
            db,
            None,
            folders.main(),
            &name,
            &content,
            Placement::Staged(file),
            published,
        )?;
        let id = Uuid::new_v4().to_string();
        let origin = if origin == Origin::Copied {
            Origin::Downloaded
        } else {
            origin
        };
        db.execute(
            "INSERT INTO attachments(id,item_id,original_name,path,origin,media_type,is_primary,
                size,mtime_ns,sha256,created_at,provider,retrieved_at,download_identifier)
             VALUES(?1,?2,?3,?3,?4,'application/pdf',?5,?6,?7,?8,?9,?10,?9,?11)",
            params![
                id,
                item.id,
                place.path,
                origin,
                item.attachments.is_empty(),
                content.size,
                content.mtime_ns,
                content.sha256,
                db::now(db)?,
                provider,
                identifier
            ],
        )?;
        touch(db, &item.id)?;
        Ok((id, "saved"))
    }
}

/// A file in the main directory or a named folder. The path is relative to the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    folder: String,
    path: String,
}

impl Place {
    fn holds(&self, attachment: &Attachment) -> bool {
        self.folder == attachment.folder && self.path == attachment.path
    }
}

enum Placement {
    /// Already in one of the folders.
    InPlace(Place),
    Staged(NamedTempFile),
    /// A dry run that would copy.
    Planned,
}

struct Incoming {
    name: String,
    content: Content,
    placement: Placement,
}

/// Where a file ended up and how it got there.
struct Settled {
    place: Place,
    origin: Origin,
}

impl Folders {
    /// `None` if the folder of the file is not configured.
    pub fn path(&self, attachment: &Attachment) -> Option<PathBuf> {
        self.get(&attachment.folder)
            .map(|folder| folder.join(&attachment.path))
    }
}

impl Library {
    pub fn folders(&self) -> Result<Folders> {
        self.config.attachments.resolve(&self.paths)
    }

    /// The main directory, which receives copies and downloads.
    pub fn attachment_dir(&self) -> Result<PathBuf> {
        self.paths.expand(&self.config.attachments.directory)
    }

    pub fn attachment_path(&self, attachment: &Attachment) -> Result<PathBuf> {
        self.folders()?.path(attachment).ok_or_else(|| {
            Error::new(
                Kind::Failure,
                "folder_not_configured",
                format!(
                    "the folder of {} is not configured; add '{}' under [attachments.folders]",
                    attachment.name(),
                    attachment.folder
                ),
            )
        })
    }

    /// Compare a file with its last observation, without reading the contents.
    pub fn attachment_status(&self, attachment: &Attachment) -> Result<FileStatus> {
        let Some(path) = self.folders()?.path(attachment) else {
            return Ok(FileStatus::Missing);
        };
        Ok(match fs::metadata(path) {
            Ok(found) if !found.is_file() => FileStatus::Missing,
            Ok(found)
                if size(&found) == attachment.size && mtime_ns(&found) == attachment.mtime_ns =>
            {
                FileStatus::Ok
            }
            Ok(_) => FileStatus::Modified,
            Err(_) => FileStatus::Missing,
        })
    }

    /// The existing file to open: the primary one, or the one selected by `which`.
    pub fn file_to_open(&self, item: &Item, which: Option<&str>) -> Result<(Attachment, PathBuf)> {
        let attachment = match which {
            Some(which) => find(item, which)?,
            None => item
                .attachments
                .iter()
                .find(|attachment| attachment.primary)
                .ok_or_else(|| {
                    Error::new(
                        Kind::NotFound,
                        "attachment_not_found",
                        format!("{} has no attachments", item.key),
                    )
                })?,
        };
        let path = self.attachment_path(attachment)?;
        if !path.is_file() {
            return Err(Error::new(
                Kind::Failure,
                "attachment_missing",
                format!("{} is missing; relink the attachment", path.display()),
            ));
        }
        Ok((attachment.clone(), path))
    }

    /// Preview the destination of a file. Attaching may still pick a higher number or reuse
    /// an identical file, because only then are the contents compared.
    pub fn propose(&self, item: &Item, source: &Path, label: Option<&str>) -> Result<Proposal> {
        let folders = self.folders()?;
        let root = folders.main();
        let located = locate(&folders, source)?;
        if let Some(place) = &located.inside
            && let Some(folder) = folders.get(&place.folder)
        {
            return Ok(Proposal {
                path: folder.join(&place.path),
                copy: false,
            });
        }
        let name = self.file_name(item, label, extension(&located.name))?;
        let mut number = 1;
        while exists(&root.join(name.numbered(number)))
            || reserved(&self.connection, &name.numbered(number), None)?
        {
            number += 1;
        }
        Ok(Proposal {
            path: root.join(name.numbered(number)),
            copy: true,
        })
    }

    /// Attach a file. Files in the main directory or a named folder are linked in place, others
    /// are copied into the main directory.
    pub fn attach(
        &mut self,
        selector: &str,
        source: &Path,
        options: &AttachOptions,
    ) -> Result<Outcome<Attached>> {
        // Fail before copying anything when the request cannot succeed.
        let item = self.show(selector)?;
        require_revision(&item, options.if_revision)?;
        require_active(&item)?;
        let label = clean_label(options.label.as_deref());
        let folders = self.folders()?;
        let template = self.config.attachments.filename.clone();
        FileName::new(&template, &item, label.as_deref(), None)?;
        let incoming = prepare(&folders, source, options.dry_run)?;

        let mut published = None;
        let result = self.mutate(options.dry_run, |connection| {
            let item = load(connection, &resolve(connection, selector)?)?;
            require_revision(&item, options.if_revision)?;
            require_active(&item)?;

            let same_path = |attachment: &&Attachment| matches!(&incoming.placement, Placement::InPlace(place) if place.holds(attachment));
            let same_content = |attachment: &&Attachment| {
                let Some(path) = folders.path(attachment) else {
                    return attachment.sha256 == incoming.content.sha256;
                };
                // An external viewer may have annotated or replaced this copy.
                match fs::metadata(&path) {
                    Ok(m) if size(&m) != incoming.content.size || !m.is_file() => false,
                    Ok(m) if size(&m) != attachment.size || mtime_ns(&m) != attachment.mtime_ns =>
                        observe(&path).is_ok_and(|c| c.sha256 == incoming.content.sha256),
                    _ => attachment.sha256 == incoming.content.sha256,
                }
            };
            let existing = item
                .attachments
                .iter()
                .find(same_path)
                .or_else(|| item.attachments.iter().find(same_content))
                .cloned();
            if let Some(existing) = existing {
                let linked = matches!(&incoming.placement, Placement::InPlace(place) if place.holds(&existing));
                return already_attached(
                    connection,
                    &folders,
                    &item,
                    existing,
                    linked.then_some(&incoming.content),
                    options.primary,
                );
            }

            let mut warnings = elsewhere(connection, &item, &incoming.content)?;
            let name = FileName::new(&template, &item, label.as_deref(), extension(&incoming.name))?;
            let Incoming {
                name: original_name,
                content,
                placement,
            } = incoming;
            let settled = settle(connection, None, folders.main(), &name, &content, placement, &mut published)?;
            if let Some(existing) = item.attachments.iter().find(|other| settled.place.holds(other)) {
                // The stored checksum was out of date, but the file itself is identical.
                return already_attached(
                    connection,
                    &folders,
                    &item,
                    existing.clone(),
                    Some(&content),
                    options.primary,
                );
            }
            let Settled {
                place: Place { folder, path },
                origin,
            } = settled;
            if origin == Origin::Linked && name_of(&path) != original_name {
                let message = format!("reused the identical file {path}");
                warnings.push(Warning::new("file_reused", message, &item.id));
            }
            let primary = options.primary || item.attachments.is_empty();
            if primary {
                clear_primary(connection, &item.id)?;
            }
            let id = Uuid::new_v4().to_string();
            connection.execute(
                "INSERT INTO attachments (id, item_id, original_name, path, origin, media_type,
                     label, is_primary, size, mtime_ns, sha256, created_at, folder)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    item.id,
                    original_name,
                    path,
                    origin,
                    media_type(&path),
                    label,
                    primary,
                    content.size,
                    content.mtime_ns,
                    content.sha256,
                    db::now(connection)?,
                    folder
                ],
            )?;
            let mut change = finish(connection, &folders, &item.id, &id, warnings)?;
            change.value.created = true;
            Ok(change)
        });
        discard_unless_saved(&result, published);
        result
    }

    /// Point an attachment at another file, for example after it was moved or renamed.
    pub fn relink(
        &mut self,
        selector: &str,
        which: &str,
        source: &Path,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Attached>> {
        let item = self.show(selector)?;
        require_revision(&item, if_revision)?;
        require_active(&item)?;
        // A position could shift before the lock is taken, so settle on the UUID now.
        let id = find(&item, which)?.id.clone();
        let folders = self.folders()?;
        let template = self.config.attachments.filename.clone();
        let incoming = prepare(&folders, source, dry_run)?;

        let mut published = None;
        let result = self.mutate(dry_run, |connection| {
            let item = load(connection, &resolve(connection, selector)?)?;
            require_revision(&item, if_revision)?;
            require_active(&item)?;
            let before = find(&item, &id)?;
            let Incoming {
                name: original_name,
                content,
                placement,
            } = incoming;
            let name = FileName::new(
                &template,
                &item,
                before.label.as_deref(),
                extension(&original_name),
            )?;
            let settled = settle(
                connection,
                Some(&id),
                folders.main(),
                &name,
                &content,
                placement,
                &mut published,
            )?;
            if item
                .attachments
                .iter()
                .any(|other| other.id != id && settled.place.holds(other))
            {
                return Err(Error::conflict(
                    "already_attached",
                    format!(
                        "{} is already another attachment of {}",
                        settled.place.path, item.key
                    ),
                ));
            }
            let mut warnings = Vec::new();
            if content.sha256 != before.sha256 {
                let message = "the contents differ from the last observed version";
                warnings.push(Warning::new("content_changed", message, &item.id));
            }
            // Foli may rename only files it created itself.
            let origin = if settled.place.holds(before) {
                before.origin
            } else {
                settled.origin
            };
            let Place { folder, path } = settled.place;
            connection.execute(
                "UPDATE attachments SET original_name = ?2, path = ?3, origin = ?4,
                     media_type = ?5, size = ?6, mtime_ns = ?7, sha256 = ?8, folder = ?9
                 WHERE id = ?1",
                params![
                    id,
                    original_name,
                    path,
                    origin,
                    media_type(&path),
                    content.size,
                    content.mtime_ns,
                    content.sha256,
                    folder
                ],
            )?;
            finish(connection, &folders, &item.id, &id, warnings)
        });
        discard_unless_saved(&result, published);
        result
    }

    /// Make an attachment primary or change its label. The file name stays the same.
    pub fn set_attachment(
        &mut self,
        selector: &str,
        which: &str,
        primary: bool,
        label: Option<Option<&str>>,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Attached>> {
        let folders = self.folders()?;
        self.mutate(dry_run, |connection| {
            let item = load(connection, &resolve(connection, selector)?)?;
            require_revision(&item, if_revision)?;
            require_active(&item)?;
            let before = find(&item, which)?.clone();
            let label = match label {
                Some(label) => clean_label(label),
                None => before.label.clone(),
            };
            let primary = primary || before.primary;
            if (primary, &label) == (before.primary, &before.label) {
                return Ok(unchanged(&folders, item.clone(), before, Vec::new()));
            }
            if primary {
                clear_primary(connection, &item.id)?;
            }
            connection.execute(
                "UPDATE attachments SET is_primary = ?2, label = ?3 WHERE id = ?1",
                params![before.id, primary, label],
            )?;
            finish(connection, &folders, &item.id, &before.id, Vec::new())
        })
    }

    /// Rename a Foli-created copy after its item's current metadata.
    pub fn rename_attachment(
        &mut self,
        selector: &str,
        which: &str,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Attached>> {
        let folders = self.folders()?;
        let root = folders.main();
        let template = self.config.attachments.filename.clone();
        let mut published = None;
        let mut old = None;
        let result = self.mutate(dry_run, |connection| {
            let item = load(connection, &resolve(connection, selector)?)?;
            require_revision(&item, if_revision)?;
            require_active(&item)?;
            let before = find(&item, which)?.clone();
            // This includes every file in a named folder.
            if before.origin == Origin::Linked {
                return Err(Error::conflict(
                    "attachment_not_managed",
                    "only files copied by Foli can be renamed; this one was linked in place",
                ));
            }
            let shared: i64 = connection.query_row(
                "SELECT count(*) FROM attachments WHERE folder = '' AND path = ?1",
                [&before.path],
                |row| row.get(0),
            )?;
            if shared > 1 {
                return Err(Error::conflict(
                    "attachment_shared",
                    format!("another item also uses {}", before.path),
                ));
            }
            let from = root.join(&before.path);
            if !from.is_file() {
                return Err(Error::new(
                    Kind::Failure,
                    "attachment_missing",
                    format!("{} is missing; relink the attachment", from.display()),
                ));
            }
            let name = FileName::new(
                &template,
                &item,
                before.label.as_deref(),
                extension(&before.path),
            )?;
            let folder = Path::new(&before.path).parent().unwrap_or(Path::new(""));
            let mut number = 1;
            let path = loop {
                let candidate = folder.join(name.numbered(number));
                let candidate = candidate.to_string_lossy().into_owned();
                if candidate == before.path {
                    return Ok(unchanged(&folders, item.clone(), before, Vec::new()));
                }
                if reserved(connection, &candidate, None)? {
                    number += 1;
                    continue;
                }
                let to = root.join(&candidate);
                if dry_run {
                    if !exists(&to) {
                        break candidate;
                    }
                } else {
                    // Both names exist until the change is saved, so a crash loses nothing.
                    match fs::hard_link(&from, &to) {
                        Ok(()) => {
                            published = Some(to);
                            break candidate;
                        }
                        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                        Err(error) => {
                            return Err(Error::io(
                                format!("cannot rename {}", from.display()),
                                &error,
                            ));
                        }
                    }
                }
                number += 1;
            };
            connection.execute(
                "UPDATE attachments SET path = ?2 WHERE id = ?1",
                params![before.id, path],
            )?;
            old = Some(from);
            finish(connection, &folders, &item.id, &before.id, Vec::new())
        });
        discard_unless_saved(&result, published);
        if !dry_run
            && result.is_ok()
            && let Some(old) = old
        {
            let _ = fs::remove_file(old); // its contents live on under the new name
        }
        result
    }

    /// Forget an attachment. The file stays where it is.
    pub fn detach(
        &mut self,
        selector: &str,
        which: &str,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Attached>> {
        let folders = self.folders()?;
        self.mutate(dry_run, |connection| {
            remove_row(connection, &folders, selector, which, if_revision)
        })
    }

    fn file_name(
        &self,
        item: &Item,
        label: Option<&str>,
        extension: Option<&str>,
    ) -> Result<FileName> {
        let label = clean_label(label);
        FileName::new(
            &self.config.attachments.filename,
            item,
            label.as_deref(),
            extension,
        )
    }
}

/// Remove an attachment from its item without touching the file.
pub(crate) fn remove_row(
    connection: &Connection,
    folders: &Folders,
    selector: &str,
    which: &str,
    if_revision: Option<i64>,
) -> Result<Change<Attached>> {
    let item = load(connection, &resolve(connection, selector)?)?;
    require_revision(&item, if_revision)?;
    require_active(&item)?;
    let attachment = find(&item, which)?.clone();
    connection.execute("DELETE FROM attachments WHERE id = ?1", [&attachment.id])?;
    if attachment.primary {
        connection.execute(
            "UPDATE attachments SET is_primary = 1 WHERE seq =
                 (SELECT min(seq) FROM attachments WHERE item_id = ?1)",
            [&item.id],
        )?;
    }
    touch(connection, &item.id)?;
    Ok(Change {
        value: Attached {
            item: load(connection, &item.id)?,
            path: folders.path(&attachment),
            attachment,
            created: false,
            changed: true,
            deleted: false,
        },
        touched: Vec::new(),
        warnings: Vec::new(),
    })
}

/// Select by UUID or by position, starting at 1.
pub fn find<'a>(item: &'a Item, which: &str) -> Result<&'a Attachment> {
    let found = match which.parse::<usize>() {
        Ok(number) => number
            .checked_sub(1)
            .and_then(|index| item.attachments.get(index)),
        Err(_) => item.attachments.iter().find(|file| file.id == which),
    };
    found.ok_or_else(|| {
        Error::new(
            Kind::NotFound,
            "attachment_not_found",
            format!("{} has no attachment '{which}'", item.key),
        )
    })
}

fn clear_primary(connection: &Connection, item_id: &str) -> Result<()> {
    connection.execute(
        "UPDATE attachments SET is_primary = 0 WHERE item_id = ?1",
        [item_id],
    )?;
    Ok(())
}

/// Attachment changes count as new revisions of the item.
fn touch(connection: &Connection, item_id: &str) -> Result<()> {
    connection.execute(
        "UPDATE items SET revision = revision + 1, updated_at = ?2 WHERE id = ?1",
        params![item_id, db::now(connection)?],
    )?;
    Ok(())
}

fn finish(
    connection: &Connection,
    folders: &Folders,
    item_id: &str,
    attachment_id: &str,
    warnings: Vec<Warning>,
) -> Result<Change<Attached>> {
    touch(connection, item_id)?;
    let item = load(connection, item_id)?;
    let attachment = find(&item, attachment_id)?.clone();
    Ok(Change {
        value: Attached {
            path: folders.path(&attachment),
            item,
            attachment,
            created: false,
            changed: true,
            deleted: false,
        },
        touched: Vec::new(),
        warnings,
    })
}

fn unchanged(
    folders: &Folders,
    item: Item,
    attachment: Attachment,
    warnings: Vec<Warning>,
) -> Change<Attached> {
    Change {
        value: Attached {
            path: folders.path(&attachment),
            item,
            attachment,
            created: false,
            changed: false,
            deleted: false,
        },
        touched: Vec::new(),
        warnings,
    }
}

/// Repeating an attach succeeds without a new row. `observed` refreshes the stored checksum.
fn already_attached(
    connection: &Connection,
    folders: &Folders,
    item: &Item,
    existing: Attachment,
    observed: Option<&Content>,
    primary: bool,
) -> Result<Change<Attached>> {
    let modified = observed.filter(|c| {
        c.size != existing.size || c.mtime_ns != existing.mtime_ns || c.sha256 != existing.sha256
    });
    if let Some(content) = modified {
        connection.execute(
            "UPDATE attachments SET size = ?2, mtime_ns = ?3, sha256 = ?4 WHERE id = ?1",
            params![existing.id, content.size, content.mtime_ns, content.sha256],
        )?;
    }
    let mut warnings = Vec::new();
    if !folders.path(&existing).is_some_and(|path| path.is_file()) {
        let message = format!(
            "already attached, but {} is missing; relink the attachment",
            existing.name()
        );
        warnings.push(Warning::new("attachment_missing", message, &item.id));
    }
    if primary && !existing.primary {
        clear_primary(connection, &item.id)?;
        connection.execute(
            "UPDATE attachments SET is_primary = 1 WHERE id = ?1",
            [&existing.id],
        )?;
    }
    if modified.is_some() || (primary && !existing.primary) {
        return finish(connection, folders, &item.id, &existing.id, warnings);
    }
    Ok(unchanged(folders, item.clone(), existing, warnings))
}

/// Warn when another item has the same file, which often means a duplicate record.
fn elsewhere(connection: &Connection, item: &Item, content: &Content) -> Result<Vec<Warning>> {
    let key: Option<String> = connection
        .query_row(
            "SELECT k.key FROM attachments a
             JOIN citation_keys k ON k.item_id = a.item_id AND k.is_primary = 1
             WHERE a.sha256 = ?1 AND a.item_id <> ?2 ORDER BY k.key LIMIT 1",
            [&content.sha256, &item.id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(key
        .map(|key| {
            let message = format!("{key} has an attachment with the same contents");
            Warning::new("duplicate_attachment", message, &item.id)
        })
        .into_iter()
        .collect())
}

/// Remove a file this operation created if the matching database change was not committed.
pub(crate) fn discard_unless_saved<T>(result: &Result<T>, published: Option<PathBuf>) {
    if result.is_err()
        && let Some(path) = published
    {
        let _ = fs::remove_file(path);
    }
}

struct Located {
    name: String,
    inside: Option<Place>,
}

/// Check a source file and find out whether it already is in one of the folders.
fn locate(folders: &Folders, source: &Path) -> Result<Located> {
    let failed = |error: io::Error| {
        if error.kind() == ErrorKind::NotFound {
            let message = format!("{} does not exist", source.display());
            Error::new(Kind::Invalid, "file_not_found", message)
        } else {
            Error::io(format!("cannot read {}", source.display()), &error)
        }
    };
    let not_text = || Error::invalid(format!("{} is not valid UTF-8", source.display()));
    if !fs::metadata(source).map_err(failed)?.is_file() {
        return Err(Error::invalid(format!(
            "{} is not a regular file",
            source.display()
        )));
    }
    let target = fs::canonicalize(source).map_err(failed)?;
    let name = source
        .file_name()
        .or_else(|| target.file_name())
        .ok_or_else(|| Error::invalid("missing file name"))?
        .to_str()
        .ok_or_else(not_text)?
        .to_string();
    let parent = match source.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let direct = fs::canonicalize(parent).map_err(failed)?.join(&name);

    let roots: Vec<(&str, PathBuf)> = folders
        .iter()
        .filter_map(|(folder, root)| Some((folder, fs::canonicalize(root).ok()?)))
        .collect();
    let mut inside = None;
    // Prefer the name in the directory over the target of a symbolic link there.
    for path in [&direct, &target] {
        // Symbolic links can still nest folders. The innermost one holds the file.
        let nearest = roots
            .iter()
            .filter_map(|(folder, root)| Some((folder, path.strip_prefix(root).ok()?)))
            .min_by_key(|(_, relative)| relative.components().count());
        if let Some((folder, relative)) = nearest {
            inside = Some(Place {
                folder: (*folder).to_string(),
                path: relative.to_str().ok_or_else(not_text)?.to_string(),
            });
            break;
        }
    }
    Ok(Located { name, inside })
}

fn prepare(folders: &Folders, source: &Path, dry_run: bool) -> Result<Incoming> {
    let located = locate(folders, source)?;
    let (placement, content) = match located.inside {
        Some(place) => (Placement::InPlace(place), observe(source)?),
        None if dry_run => (Placement::Planned, observe(source)?),
        None => {
            let (file, content) = stage(folders.main(), source)?;
            (Placement::Staged(file), content)
        }
    };
    Ok(Incoming {
        name: located.name,
        content,
        placement,
    })
}

fn size(metadata: &fs::Metadata) -> i64 {
    i64::try_from(metadata.len()).unwrap_or(i64::MAX)
}

fn mtime_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec())
}

pub(crate) fn digest(mut reader: impl Read, mut writer: impl Write) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..count]);
        writer.write_all(&buffer[..count])?;
    }
    let bytes = hasher.finalize();
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn observe(path: &Path) -> Result<Content> {
    let failed = |error: io::Error| Error::io(format!("cannot read {}", path.display()), &error);
    let file = File::open(path).map_err(failed)?;
    let metadata = file.metadata().map_err(failed)?;
    Ok(Content {
        size: size(&metadata),
        mtime_ns: mtime_ns(&metadata),
        sha256: digest(file, io::sink()).map_err(failed)?,
    })
}

/// Copy a file beside its destination and check the copy.
fn stage(root: &Path, source: &Path) -> Result<(NamedTempFile, Content)> {
    let failed = |error: io::Error| Error::io(format!("cannot copy {}", source.display()), &error);
    fs::create_dir_all(root)
        .map_err(|error| Error::io(format!("cannot create {}", root.display()), &error))?;
    let input = File::open(source).map_err(failed)?;
    let mode = input.metadata().map_err(failed)?.permissions().mode();
    let mut staged = tempfile::Builder::new()
        .prefix(".foli-")
        .suffix(".part")
        .tempfile_in(root)
        .map_err(failed)?;
    let sha256 = digest(input, staged.as_file_mut()).map_err(failed)?;
    let permissions = fs::Permissions::from_mode(mode & 0o666 | 0o600);
    staged
        .as_file()
        .set_permissions(permissions)
        .map_err(failed)?;
    staged.as_file().sync_all().map_err(failed)?;
    let copy = observe(staged.path())?;
    if copy.sha256 != sha256 {
        return Err(Error::new(
            Kind::Failure,
            "copy_failed",
            format!("the copy of {} is damaged", source.display()),
        )
        .retryable(true));
    }
    Ok((staged, copy))
}

/// A missing file can still be referenced by an item (including in trash).
/// Only explicit relinking can put a new file at such a path. Paths are in the main directory.
fn reserved(connection: &Connection, path: &str, except: Option<&str>) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM attachments
                 WHERE folder = '' AND path = ?1 AND id IS NOT ?2)",
        params![path, except],
        |row| row.get(0),
    )?)
}

/// Give the file its final name. `root` is the main directory.
fn settle(
    connection: &Connection,
    relinking: Option<&str>,
    root: &Path,
    name: &FileName,
    content: &Content,
    placement: Placement,
    published: &mut Option<PathBuf>,
) -> Result<Settled> {
    let settled = |path, origin| Settled {
        place: Place {
            folder: String::new(),
            path,
        },
        origin,
    };
    let mut staged = match placement {
        Placement::InPlace(place) => {
            return Ok(Settled {
                place,
                origin: Origin::Linked,
            });
        }
        Placement::Staged(file) => Some(file),
        Placement::Planned => None,
    };
    let mut number = 1;
    loop {
        let candidate = name.numbered(number);
        let path = root.join(&candidate);
        if !exists(&path) && reserved(connection, &candidate, relinking)? {
            number += 1;
            continue;
        }
        match staged.take() {
            None if !exists(&path) => return Ok(settled(candidate, Origin::Copied)),
            None => {}
            Some(file) => match file.persist_noclobber(&path) {
                Ok(_) => {
                    if let Ok(directory) = File::open(root) {
                        let _ = directory.sync_all();
                    }
                    *published = Some(path);
                    return Ok(settled(candidate, Origin::Copied));
                }
                Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                    staged = Some(error.file);
                }
                Err(error) => {
                    let context = format!("cannot create {}", path.display());
                    return Err(Error::io(context, &error.error));
                }
            },
        }
        // Compare sizes first; hashing only happens for likely matches.
        let identical = fs::metadata(&path)
            .is_ok_and(|found| found.is_file() && size(&found) == content.size)
            && observe(&path).is_ok_and(|found| found.sha256 == content.sha256);
        if identical {
            return Ok(settled(candidate, Origin::Linked));
        }
        number += 1;
    }
}

/// Also true for dangling symbolic links.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension(name: &str) -> Option<&str> {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            extension.len() <= 16 && extension.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

fn media_type(path: &str) -> &'static str {
    match extension(path)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "djvu" | "djv" => "image/vnd.djvu",
        "ps" => "application/postscript",
        "html" | "htm" => "text/html",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn clean_label(label: Option<&str>) -> Option<String> {
    let label = clean_name(label?);
    let label = truncate(&label, 60).trim_end().to_string();
    (!label.is_empty()).then_some(label)
}

/// Drop characters that are unsafe in file names on common filesystems.
fn clean_name(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| {
            if text::is_unsafe(c) || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = spaced.split_whitespace().collect();
    words.join(" ").trim_start_matches(['.', ' ']).to_string()
}

fn truncate(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A generated name, before adding a number for collisions.
struct FileName {
    stem: String,
    extension: String,
}

impl FileName {
    fn new(
        template: &str,
        item: &Item,
        label: Option<&str>,
        extension: Option<&str>,
    ) -> Result<Self> {
        if template.contains('/') {
            return Err(Error::config(
                "attachments.filename must not contain '/'; set attachments.directory instead",
            ));
        }
        let extension = extension.map_or_else(String::new, |extension| format!(".{extension}"));
        let label = label.map_or_else(String::new, |label| format!(" - {label}"));
        let limit = NAME_LIMIT - extension.len() - label.len() - " (99999)".len();
        let mut title = clean_name(item.title());
        if title.is_empty() {
            title = clean_name(&item.key);
        }
        loop {
            let stem = clean_name(&expand(template, |name| match name {
                "title" => Some(title.clone()),
                "authors" => Some(authors(item)),
                "year" => Some(
                    item.year
                        .map_or_else(|| "n.d.".into(), |year| year.to_string()),
                ),
                "key" => Some(item.key.clone()),
                _ => None,
            })?);
            // Shorten the title first so the authors and year stay readable.
            if stem.len() > limit && !title.is_empty() {
                let excess = stem.len() - limit;
                let shorter = truncate(&title, title.len().saturating_sub(excess));
                title = shorter.trim_end().to_string();
                continue;
            }
            let mut stem = truncate(&stem, limit).trim_end().to_string();
            if stem.is_empty() {
                stem = clean_name(&item.key);
            }
            return Ok(Self {
                stem: format!("{stem}{label}"),
                extension,
            });
        }
    }

    fn numbered(&self, number: usize) -> String {
        if number == 1 {
            format!("{}{}", self.stem, self.extension)
        } else {
            format!("{} ({number}){}", self.stem, self.extension)
        }
    }
}

fn expand(template: &str, value: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut result = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after
            .find('}')
            .ok_or_else(|| Error::config("attachments.filename has an unclosed '{'"))?;
        let name = &after[..end];
        result.push_str(&value(name).ok_or_else(|| {
            Error::config(format!(
                "attachments.filename: unknown placeholder '{{{name}}}'; use title, authors, year or key"
            ))
        })?);
        rest = &after[end + 1..];
    }
    result.push_str(rest);
    Ok(result)
}

/// `Ahrens`, `Ahrens and Lumsdaine` or `Ahrens et al.`, falling back to the editors.
pub fn authors(item: &Item) -> String {
    let mut people: Vec<&Contributor> = item.with_role(Role::Author).collect();
    if people.is_empty() {
        people = item.with_role(Role::Editor).collect();
    }
    let names: Vec<String> = people.into_iter().map(surname).collect();
    match names.as_slice() {
        [] => "Unknown author".into(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [first, ..] => format!("{first} et al."),
    }
}

fn surname(person: &Contributor) -> String {
    if let Some(literal) = &person.literal {
        return literal.clone();
    }
    let family = person.family.as_deref().unwrap_or_default();
    match person.particle.as_deref() {
        Some(particle) if particle.ends_with(['\'', '’', '-']) => format!("{particle}{family}"),
        Some(particle) => format!("{particle} {family}"),
        None => family.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ItemType, Patch};

    fn item(json: &str) -> Item {
        let mut item = Item::new("id".into(), ItemType::Book, String::new());
        item.key = "key".into();
        item.apply(&Patch::from_json(json).unwrap()).unwrap();
        item
    }

    fn name(json: &str, label: Option<&str>) -> String {
        let template = "{title} - {authors} ({year})";
        FileName::new(template, &item(json), label, Some("pdf"))
            .unwrap()
            .numbered(1)
    }

    #[test]
    fn names_follow_the_plan() {
        let two = r#"{"title":"Displayed Categories","year":2019,
            "contributors":[{"family":"Ahrens"},{"family":"Lumsdaine"}]}"#;
        assert_eq!(
            name(two, None),
            "Displayed Categories - Ahrens and Lumsdaine (2019).pdf"
        );
        assert_eq!(
            name(two, Some("Supplement")),
            "Displayed Categories - Ahrens and Lumsdaine (2019) - Supplement.pdf"
        );
        let many = r#"{"title":"T","contributors":[{"particle":"van der","family":"Maaten"},
            {"family":"B"},{"family":"C"}]}"#;
        assert_eq!(name(many, None), "T - van der Maaten et al. (n.d.).pdf");
        assert_eq!(
            name(r#"{"title":"../a/b: \"c\"?"}"#, None),
            "a b c - Unknown author (n.d.).pdf"
        );
    }

    #[test]
    fn long_titles_are_shortened_and_the_rest_survives() {
        let json = format!(
            r#"{{"title":"{}","year":2001,"contributors":[{{"family":"Doe"}}]}}"#,
            "é".repeat(300)
        );
        let name = name(&json, Some("Supplement"));
        assert!(name.len() <= NAME_LIMIT, "{}", name.len());
        assert!(name.ends_with(" - Doe (2001) - Supplement.pdf"), "{name}");
    }

    #[test]
    fn bad_templates_are_rejected() {
        let record = item(r#"{"title":"T"}"#);
        for template in ["{titel}", "{title", "a/{title}"] {
            assert!(
                FileName::new(template, &record, None, None).is_err(),
                "{template}"
            );
        }
    }
}
