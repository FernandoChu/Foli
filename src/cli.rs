//! Command-line interface. No command prompts for input.

use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::attachments::{AttachOptions, Attached};
use crate::config::{Config, Format, Paths};
use crate::error::{Error, Kind, Result, Warning};
use crate::library::{Library, Outcome};
use crate::model::{Attachment, Item, Patch, TextField};
use crate::search::{Options, Sort};
use crate::text::printable_lines;
use crate::{fsutil, launch, tui};

mod downloads;
mod imports;
mod organize;
mod recovery;
use imports::InputFormat;

const SCHEMA_VERSION: u32 = 1;

const ROOT_HELP: &str = r#"Run `foli` without a command in a terminal to open the interactive interface.

Items are selected by UUID, citation key or former citation key.

With --json, stdout holds one object:
  {"schema_version":1,"data":{...},"warnings":[],"error":null}
  {"schema_version":1,"data":null,"warnings":[],
   "error":{"code":"item_not_found","message":"...","retryable":false}}

Exit codes:
  0  success
  1  operational failure
  2  invalid input or configuration
  3  item not found
  4  conflict or busy library
  5  some entries failed or a saved change needs a follow-up step"#;

const ADD_HELP: &str = r#"Example:
  printf '%s' '{
    "type": "journal_article",
    "title": "Displayed Categories",
    "contributors": [{"given": "Benedikt", "family": "Ahrens"},
                     {"given": "Peter LeFanu", "family": "Lumsdaine"}],
    "issued": "2019-03",
    "container_title": "Logical Methods in Computer Science",
    "identifiers": [{"scheme": "arxiv", "value": "1705.04296"}]
  }' | foli add --stdin --json

Fields:
  type             journal_article, conference_paper, preprint, book, chapter or thesis (required)
  title            (required)
  abstract, container_title, publisher, volume, issue, pages, edition, language, url
  issued           YYYY, YYYY-MM or YYYY-MM-DD; `year` is a shorthand
  contributors     [{role, given, family, particle, suffix}] or [{role, literal}]
                   role is author (default), editor or translator
  tags, collections   lists of names. Also add_tags, remove_tags, add_collections, remove_collections
  notes            private Markdown text
  identifiers      [{scheme, value}] with scheme doi, arxiv, isbn or pmid
  relations        [{type, target}] with type is_preprint_of, is_version_of,
                   is_translation_of, is_supplement_to, is_correction_of or is_related_to
                   Set is_correction_of on a correction and target the original reference.
  overrides        {field: LaTeX} used verbatim on export, such as {"title": "On {HoTT}"}
  extra            any other data; series, location, note and thesis_type are exported
  key              citation key; generated from the configured formula when absent

A repeated DOI, arXiv ID, PMID or book ISBN returns the existing item with "created": false."#;

const UPDATE_HELP: &str = r#"Accepts the fields of `foli add`. Absent fields stay unchanged and null clears a field.
`overrides` and `extra` are merged per entry; other lists and objects are replaced.

Examples:
  printf '%s' '{"year": 2015}' | foli update ahrens2019 --stdin --if-revision 3 --json
  printf '%s' '{"key": "displayed"}' | foli update ahrens2019 --stdin
  printf '%s' '{"overrides": {"title": null}}' | foli update ahrens2019 --stdin

Setting `key` renames the item. The old key stays reserved as an alias."#;

const SEARCH_HELP: &str = r#"Words match prefixes in titles, names, abstracts, publications and citation keys.
Quoted phrases match whole words. All terms must match. Accents and case are ignored.

Filters: title: author: year:2015 year:1980..1990 key: type: doi: arxiv: isbn: pmid:
         has:pdf has:file tag: collection: note: pdf:

Example:
  foli search 'author:knuth year:1980..1990 "computer programming"' --sort year --json"#;

const ATTACH_HELP: &str = r#"Files outside the attachment directory (~/Library by default) are copied into it under a name
built from the reference. Files already inside are linked in place and keep their name, and so
are files in the folders listed under [attachments.folders] in config.toml.
Nothing is overwritten: an identical file is reused and a different one gets a number.
Attaching the same contents again returns the existing attachment with "created": false.

Examples:
  foli attach ahrens2019 "./my paper.pdf"
  foli attach ahrens2019 ./extra.pdf --label Supplement --json"#;

const DOWNLOAD_HELP: &str = r#"By default, Foli tries downloads.providers in order. Use --provider scihub to fetch
the PDF automatically by DOI from your configured mirrors, skipping the publisher.
If they all fail, Foli opens the paper in your browser for the Foli extension, which transfers
the PDF directly without a save dialog, and waits up to 10 minutes. Set scihub_extension = false
under [downloads] to turn this off. Use --browser extension to go straight to the extension.

For a manual save, --browser opens the paper's page in your browser: the DOI
or arXiv page, or with --browser scihub the first mirror in scihub_urls. Save the PDF from the
browser into your downloads folder (browser_directory under [downloads], by default the XDG
download folder). Foli waits up to 10 minutes, checks the new PDF against the reference and
attaches it. The saved file stays where the browser put it.

Examples:
  foli download ahrens2019
  foli download ahrens2019 --provider scihub
  foli download ahrens2019 --browser extension
  foli download ahrens2019 --browser
  foli download ahrens2019 --browser scihub"#;

const ATTACHMENT_HELP: &str = r#"ATTACHMENT is a UUID from `foli attachment list` or a position such as 1.

Examples:
  foli attachment list ahrens2019
  foli attachment set ahrens2019 2 --primary
  foli attachment relink ahrens2019 1 ~/Library/"moved here.pdf"
  foli attachment rename ahrens2019 1 --dry-run

Only `remove --delete-file` deletes a file."#;

#[derive(Parser)]
#[command(name = "foli", version, about = "A personal, local-first reference manager", after_help = ROOT_HELP)]
struct Cli {
    /// Write one JSON object to stdout
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Add a DOI, arXiv ID, ISBN, PMID or URL, or read manual JSON with --stdin
    #[command(after_help = ADD_HELP)]
    Add {
        #[arg(conflicts_with = "stdin")]
        identifier: Option<String>,
        /// Skip automatic PDF retrieval
        #[arg(long)]
        no_download: bool,
        /// Read one JSON object from stdin
        #[arg(long)]
        stdin: bool,
        /// Show the result without saving anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Import BibTeX, BibLaTeX, or one identifier per line
    Import {
        /// Skip automatic PDF retrieval for identifier input
        #[arg(long)]
        no_download: bool,
        #[arg(long, value_enum, default_value_t)]
        format: InputFormat,
        #[arg(long, required = true)]
        stdin: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Fetch or retry a PDF for an existing reference
    #[command(after_help = DOWNLOAD_HELP)]
    Download {
        item: String,
        /// Automatically fetch from just this enabled provider
        #[arg(long, value_parser = ["first_party", "scihub"], conflicts_with_all = ["cancel", "browser"])]
        provider: Option<String>,
        /// Cancel a pending or running download
        #[arg(long)]
        cancel: bool,
        #[arg(long)]
        dry_run: bool,
        /// Use the browser for a manual save or automatic extension download
        #[arg(
            long,
            value_name = "PAGE",
            value_enum,
            num_args = 0..=1,
            default_missing_value = "publisher",
            conflicts_with_all = ["cancel", "dry_run"]
        )]
        browser: Option<crate::pdf::browser::Source>,
    },
    /// List download progress, sources and any failures
    Downloads,
    /// Refresh provider metadata, protecting local edits
    Refresh {
        item: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Show or change the formula for future citation keys
    Formula {
        #[arg(long)]
        set: Option<String>,
        /// Preview the formula on this reference (repeatable)
        #[arg(long = "id")]
        ids: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Preview citation key changes. Pass --apply to rename and retain aliases
    Regenerate {
        #[arg(required = true)]
        items: Vec<String>,
        #[arg(long, conflicts_with = "dry_run")]
        apply: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show saved import sources (use --json for raw responses)
    History { item: String },
    /// Show one reference
    Show { item: String },
    /// Change some fields of a reference from JSON on stdin
    #[command(after_help = UPDATE_HELP)]
    Update {
        #[arg(required = true)]
        items: Vec<String>,
        /// Read one JSON object from stdin
        #[arg(long)]
        stdin: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Link a published correction to an original work, preserving other relations
    Correction {
        original: String,
        /// The reference to edit (--if-revision applies to this record)
        correction: String,
        /// Remove the link and keep both references
        #[arg(long)]
        remove: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Find references
    #[command(after_help = SEARCH_HELP)]
    Search(organize::SearchArgs),
    /// List active tags with reference counts
    Tags,
    /// List active collections including subcollections
    Collections,
    /// List saved searches or remove a named search
    Saved {
        #[arg(long)]
        remove: Option<String>,
        #[arg(long, requires = "remove")]
        dry_run: bool,
    },
    /// Display Markdown notes, replace from stdin or edit in VISUAL / EDITOR
    Note {
        item: String,
        #[arg(long,conflicts_with_all=["stdin","dry_run"])]
        edit: bool,
        #[arg(long)]
        stdin: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Index PDFs attached to the given references or all active references
    IndexPdf {
        items: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// List candidate DOIs from the first two PDF pages without a network request
    ExtractDoi { file: PathBuf },
    /// Print a citation
    Cite {
        #[arg(required = true)]
        items: Vec<String>,
        #[arg(long, value_enum, default_value_t = CiteFormat::Latex)]
        format: CiteFormat,
    },
    /// Export a bibliography
    Export {
        /// Include members of this collection and its children
        #[arg(long,conflicts_with_all=["ids","auto"])]
        collection: Option<String>,
        /// Export only this item; may be repeated
        #[arg(long = "id", value_name = "ITEM")]
        ids: Vec<String>,
        #[arg(long, value_enum, default_value_t = Format::Biblatex)]
        format: Format,
        /// Destination file, or - for stdout
        #[arg(long, short, value_name = "PATH")]
        output: Option<PathBuf>,
        /// Run the configured automatic exports now
        #[arg(long, conflicts_with_all = ["ids", "format", "output"])]
        auto: bool,
        /// Replace an existing file
        #[arg(long)]
        force: bool,
    },
    /// Attach a file to a reference
    #[command(after_help = ATTACH_HELP)]
    Attach {
        item: String,
        file: PathBuf,
        /// Describe the file, as in "Supplement"; becomes part of a copy's name
        #[arg(long)]
        label: Option<String>,
        /// Make this the file that `foli open` opens
        #[arg(long)]
        primary: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// List and manage the files of a reference
    #[command(after_help = ATTACHMENT_HELP)]
    Attachment {
        #[command(subcommand)]
        command: AttachmentCommand,
    },
    /// Open an attached file in an external viewer
    Open {
        item: String,
        /// UUID or position; the primary file when absent
        #[arg(long, value_name = "ATTACHMENT")]
        attachment: Option<String>,
    },
    /// Move one or more references to recoverable trash
    Trash {
        #[arg(required = true)]
        items: Vec<String>,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Restore trashed references or extract a backup into an isolated home
    Restore {
        #[arg(required_unless_present = "backup", conflicts_with = "backup")]
        items: Vec<String>,
        /// A snapshot directory created with foli backup
        #[arg(long, requires = "to", conflicts_with = "if_revision")]
        backup: Option<PathBuf>,
        /// A new or empty isolated home directory
        #[arg(long, requires = "backup")]
        to: Option<PathBuf>,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Permanently forget a trashed reference. Keep its files by default
    Purge {
        item: String,
        #[arg(long)]
        confirm: bool,
        /// Additionally delete unchanged, unshared Foli-created copies
        #[arg(long)]
        delete_files: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Reverse the most recent trash, restore, bulk update or key regeneration
    Undo {
        /// Only undo this action token (from --dry-run)
        #[arg(long)]
        if_action: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Check SQLite, citation keys, search, exports and attachment checksums
    Check {
        /// Recreate the search index from the stored references before checking
        #[arg(long)]
        rebuild_index: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show paths, item counts, versions and queued jobs
    #[command(visible_alias = "doctor")]
    Diagnostics,
    /// Resume pending automatic exports
    Recover {
        #[arg(long)]
        dry_run: bool,
    },
    /// Create or verify a versioned snapshot
    Backup {
        /// Parent directory for a new snapshot
        #[arg(long, visible_alias = "output", conflicts_with = "verify")]
        directory: Option<PathBuf>,
        /// Check an existing snapshot without restoring it
        #[arg(long)]
        verify: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Merge SOURCE into TARGET, which keeps its UUID and primary key
    Merge {
        target: String,
        source: String,
        /// Keep the target's values where the records differ
        #[arg(long)]
        keep_target: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
}

#[derive(Subcommand)]
enum AttachmentCommand {
    /// Show every file with its path and whether it changed or is missing
    List { item: String },
    /// Point an attachment at a file that was moved, renamed or replaced
    Relink {
        item: String,
        attachment: String,
        file: PathBuf,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Choose the primary file or change a label
    #[command(group(ArgGroup::new("change").required(true).multiple(true)))]
    Set {
        item: String,
        attachment: String,
        #[arg(long, group = "change")]
        primary: bool,
        /// New label; an empty one removes it
        #[arg(long, group = "change")]
        label: Option<String>,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Rename a copy made by Foli after the current title, authors and year
    Rename {
        item: String,
        attachment: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Remove an attachment from the reference, keeping the file unless asked to delete it
    Remove {
        item: String,
        attachment: String,
        /// Also delete the file from disk, unless it changed or another attachment uses it
        #[arg(long)]
        delete_file: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
}

#[derive(Args)]
struct WriteArgs {
    /// Show the result without saving anything
    #[arg(long)]
    dry_run: bool,
    /// Fail unless the item is still at this revision
    #[arg(long, value_name = "REVISION")]
    if_revision: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CiteFormat {
    /// \cite{key1,key2}
    Latex,
    /// key1,key2
    Key,
    /// [@key1; @key2]
    Pandoc,
    /// Formatted references in plain text
    Text,
}

/// What a command prints. `error` accompanies data only for partial success.
struct Response {
    data: Value,
    text: String,
    warnings: Vec<Warning>,
    error: Option<Error>,
}

impl Response {
    fn new(data: Value, text: String) -> Self {
        Self {
            data,
            text,
            warnings: Vec::new(),
            error: None,
        }
    }

    fn after<T>(mut self, outcome: Outcome<T>) -> Self {
        self.warnings = outcome.warnings;
        self.error = outcome.export_error;
        self
    }
}

pub fn run() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&arguments) {
        Ok(cli) => cli,
        Err(error) => {
            let informational = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if !informational && arguments.iter().any(|argument| argument == "--json") {
                let error = Error::new(Kind::Invalid, "usage", error.to_string().trim());
                return finish(Err(error), true);
            }
            let _ = error.print();
            return ExitCode::from(if informational { 0 } else { 2 });
        }
    };
    let Some(command) = cli.command else {
        if cli.json {
            let error = Error::new(
                Kind::Invalid,
                "usage",
                "a command is required; see `foli --help`",
            );
            return finish(Err(error), true);
        }
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return match tui::run() {
                Ok(code) => code,
                Err(error) => finish(Err(error), false),
            };
        }
        eprint!("{}", Cli::command().render_help());
        return ExitCode::from(2);
    };
    finish(execute(command, cli.json), cli.json)
}

fn finish(result: Result<Response>, json: bool) -> ExitCode {
    let response = result.unwrap_or_else(|error| Response {
        data: Value::Null,
        text: String::new(),
        warnings: Vec::new(),
        error: Some(error),
    });
    let code = response
        .error
        .as_ref()
        .map_or(0, |error| error.kind.exit_code());
    let output = if json {
        let object = json!({
            "schema_version": SCHEMA_VERSION,
            "data": response.data,
            "warnings": response.warnings,
            "error": response.error,
        });
        format!("{object}\n")
    } else {
        // Metadata must not be able to send escape sequences to a terminal. Redirected output
        // stays exact.
        let shown = |text: String, terminal: bool| {
            if terminal {
                printable_lines(&text)
            } else {
                text
            }
        };
        // The terminal may be gone, so printing must not panic as `eprintln!` does.
        let mut stderr = std::io::stderr();
        let terminal = stderr.is_terminal();
        for warning in &response.warnings {
            let line = format!("warning: {} [{}]", warning.message, warning.code);
            let _ = writeln!(stderr, "{}", shown(line, terminal));
        }
        if let Some(error) = &response.error {
            let _ = writeln!(stderr, "{}", shown(format!("error: {error}"), terminal));
        }
        shown(response.text, std::io::stdout().is_terminal())
    };
    // A closed pipe, as in `foli search | head`, is not an error.
    let _ = std::io::stdout().write_all(output.as_bytes());
    ExitCode::from(code)
}

fn open(write: bool) -> Result<Library> {
    let paths = Paths::from_env()?;
    let config = Config::load(&paths)?;
    Library::open(paths, config, write)
}

fn execute(command: Command, json: bool) -> Result<Response> {
    match command {
        Command::Import {
            format,
            dry_run,
            no_download,
            ..
        } => imports::batch(format, dry_run, no_download),
        Command::Download {
            item,
            browser: Some(source),
            ..
        } => downloads::browser(&item, source),
        Command::Download {
            item,
            cancel,
            dry_run,
            provider,
            browser: None,
        } => downloads::request(&item, cancel, dry_run, provider.as_deref()),
        Command::Downloads => downloads::list(),
        Command::Refresh { item, write } => imports::refresh(&item, write),
        Command::Formula { set, ids, dry_run } => imports::formula(set, ids, dry_run),
        Command::Regenerate { items, apply, .. } => imports::regenerate(items, apply),
        Command::Add {
            identifier: Some(id),
            dry_run,
            no_download,
            ..
        } => imports::identifier(&id, dry_run, no_download),
        Command::Add {
            identifier: None,
            stdin,
            dry_run,
            ..
        } => {
            let patch = read_patch(stdin)?;
            let outcome = open(!dry_run)?.add(&patch, dry_run)?;
            let added = &outcome.value;
            let mut data = item_data(&added.item, dry_run);
            data["created"] = json!(added.created);
            let verb = if added.created {
                "Added"
            } else {
                "Already in the library:"
            };
            let mut text = done(verb, &added.item, dry_run);
            if dry_run && added.created {
                // The real run assigns a different UUID.
                data["id"] = Value::Null;
                text = format!("Would add {}\n", added.item.key);
            }
            Ok(Response::new(data, text).after(outcome))
        }
        Command::History { item } => {
            let history = open(false)?.history(&item)?;
            let text = history
                .iter()
                .map(|row| {
                    format!(
                        "{}  {}\n",
                        row["fetched_at"].as_str().unwrap_or_default(),
                        row["source"]["provider"].as_str().unwrap_or("metadata")
                    )
                })
                .collect();
            Ok(Response::new(json!({"history":history}), text))
        }
        Command::Show { item } => {
            let item = open(false)?.show(&item)?;
            Ok(Response::new(json!(item), describe(&item)))
        }
        Command::Update {
            items,
            stdin,
            write,
        } => {
            if items.len() > 1 {
                return recovery::batch(items, write, Some(read_patch(stdin)?), false);
            }
            let item = &items[0];
            let patch = read_patch(stdin)?;
            let mut library = open(!write.dry_run)?;
            let outcome = library.update(item, &patch, write.if_revision, write.dry_run)?;
            Ok(changed("Updated", outcome, write.dry_run))
        }
        Command::Correction {
            original,
            correction,
            remove,
            write,
        } => {
            let outcome = open(!write.dry_run)?.set_correction(
                &original,
                &correction,
                remove,
                write.if_revision,
                write.dry_run,
            )?;
            let verb = if remove {
                "Unlinked correction"
            } else {
                "Linked correction"
            };
            Ok(changed(verb, outcome, write.dry_run))
        }
        Command::Attach {
            item,
            file,
            label,
            primary,
            write,
        } => {
            let options = AttachOptions {
                label,
                primary,
                if_revision: write.if_revision,
                dry_run: write.dry_run,
            };
            let outcome = open(!write.dry_run)?.attach(&item, &file, &options)?;
            let verb = if outcome.value.changed {
                "Attached"
            } else {
                "Already attached:"
            };
            let created = outcome.value.created;
            let mut response = attached(verb, outcome, write.dry_run);
            response.data["created"] = json!(created);
            if write.dry_run && created {
                // The real run assigns a different UUID.
                let planned = response.data["attachment"]["id"].take();
                if let Some(files) = response.data["attachments"].as_array_mut() {
                    for file in files.iter_mut().filter(|file| file["id"] == planned) {
                        file["id"] = Value::Null;
                    }
                }
            }
            Ok(response)
        }
        Command::Attachment { command } => attachment(command),
        Command::Open { item, attachment } => {
            let library = open(false)?;
            let item = library.show(&item)?;
            let (attachment, path) = library.file_to_open(&item, attachment.as_deref())?;
            launch::open_file(&library.config, &library.paths, &path)?;
            let data = json!({
                "id": item.id,
                "key": item.key,
                "attachment": attachment,
                "path": path.to_string_lossy(),
            });
            Ok(Response::new(data, format!("Opened {}\n", path.display())))
        }
        Command::Trash { items, write } => recovery::batch(items, write, None, true),
        Command::Restore {
            items,
            backup,
            to,
            write,
        } => {
            if let (Some(snapshot), Some(home)) = (backup, to) {
                let report = crate::backup::restore(&snapshot, &home, write.dry_run)?;
                return Ok(recovery::snapshot("Restore", report, write.dry_run));
            }
            recovery::batch(items, write, None, false)
        }
        Command::Purge {
            item,
            confirm,
            delete_files,
            write,
        } => recovery::purge(item, confirm, delete_files, write),
        Command::Undo { if_action, dry_run } => recovery::undo(if_action, dry_run),
        Command::Check {
            rebuild_index,
            dry_run,
        } => recovery::check(rebuild_index, dry_run),
        Command::Diagnostics => recovery::diagnostics(),
        Command::Recover { dry_run } => recovery::recover(dry_run),
        Command::Backup {
            directory,
            verify,
            dry_run,
        } => recovery::backup(directory, verify, dry_run),
        Command::Merge {
            target,
            source,
            keep_target,
            write,
        } => {
            let mut library = open(!write.dry_run)?;
            let outcome = library.merge(
                &target,
                &source,
                keep_target,
                write.if_revision,
                write.dry_run,
            )?;
            let merged = &outcome.value;
            let mut data = item_data(&merged.item, write.dry_run);
            data["merged_id"] = json!(merged.merged_id);
            data["conflicts"] = json!(merged.conflicts);
            let mut text = done("Merged into", &merged.item, write.dry_run);
            for conflict in &merged.conflicts {
                text.push_str(&format!(
                    "  {}: keeps {}, drops {}\n",
                    conflict.field, conflict.target, conflict.source
                ));
            }
            Ok(Response::new(data, text).after(outcome))
        }
        Command::Search(args) => organize::search(args),
        Command::Tags => organize::groups(false),
        Command::Collections => organize::groups(true),
        Command::Saved { remove, dry_run } => organize::saved(remove, dry_run),
        Command::Note {
            item,
            edit,
            stdin,
            write,
        } => organize::note(&item, edit, stdin, write),
        Command::IndexPdf { items, dry_run } => organize::index(&items, dry_run),
        Command::ExtractDoi { file } => {
            let dois = crate::library::fulltext::doi_candidates(&file)?;
            let text = dois.iter().map(|doi| format!("{doi}\n")).collect();
            Ok(Response::new(json!({"dois":dois}), text))
        }
        Command::Cite { items, format } => {
            let library = open(false)?;
            let items = items
                .iter()
                .map(|item| library.show(item))
                .collect::<Result<Vec<Item>>>()?;
            let keys: Vec<&str> = items.iter().map(|item| item.key.as_str()).collect();
            let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
            let citation = match format {
                CiteFormat::Latex => format!("\\cite{{{}}}", keys.join(",")),
                CiteFormat::Key => keys.join(","),
                CiteFormat::Pandoc => format!("[@{}]", keys.join("; @")),
                CiteFormat::Text => crate::citations::formatted(&items).trim_end().to_string(),
            };
            let data = json!({ "ids": ids, "keys": keys, "citation": citation });
            let mut response = Response::new(data, format!("{citation}\n"));
            response.warnings = items
                .iter()
                .filter(|item| item.deleted_at.is_some())
                .map(|item| {
                    let message =
                        format!("{} is in the trash and not in the bibliography", item.key);
                    Warning::new("item_trashed", message, &item.id)
                })
                .collect();
            Ok(response)
        }
        Command::Export {
            auto: true, force, ..
        } => {
            let report = open(true)?.export_automatic(force)?;
            let kind = if report.written.is_empty() {
                Kind::Failure
            } else {
                Kind::Partial
            };
            let paths: Vec<String> = report
                .written
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            let text = paths.iter().map(|path| format!("Wrote {path}\n")).collect();
            let mut response = Response::new(json!({ "paths": paths }), text);
            response.error = report.error(kind);
            response.warnings = report.warnings;
            Ok(response)
        }
        Command::Export {
            collection,
            ids,
            format,
            output,
            force,
            ..
        } => export(
            &ids,
            collection.as_deref(),
            format,
            output.as_deref(),
            force,
            json,
        ),
    }
}

fn export(
    ids: &[String],
    collection: Option<&str>,
    format: Format,
    output: Option<&Path>,
    force: bool,
    json: bool,
) -> Result<Response> {
    let to_stdout = output == Some(Path::new("-"));
    if to_stdout && json {
        return Err(Error::invalid(
            "--output - writes the raw bibliography and cannot be combined with --json",
        ));
    }
    let library = open(false)?;
    let rendered = match collection {
        Some(name) => library.export_collection(name, format)?,
        None => library.export(ids, format)?,
    };
    let mut response = match output.filter(|_| !to_stdout) {
        // `data.content` carries the bibliography when --json is used without --output.
        None => Response::new(json!({ "content": rendered.text }), rendered.text),
        Some(path) => {
            fsutil::save_export(&Paths::from_env()?, path, &rendered.text, force)?;
            Response::new(
                json!({ "path": path.to_string_lossy() }),
                format!("Wrote {}\n", path.display()),
            )
        }
    };
    response.warnings = rendered.warnings;
    Ok(response)
}

fn attachment(command: AttachmentCommand) -> Result<Response> {
    match command {
        AttachmentCommand::List { item } => {
            let library = open(false)?;
            let item = library.show(&item)?;
            let mut files = Vec::new();
            let mut text = String::new();
            for (index, attachment) in item.attachments.iter().enumerate() {
                let status = library.attachment_status(attachment)?;
                let path = library.folders()?.path(attachment);
                let path = path.map(|path| path.to_string_lossy().into_owned());
                let mut data = json!(attachment);
                data["position"] = json!(index + 1);
                data["absolute_path"] = json!(path);
                data["status"] = json!(status);
                files.push(data);
                text.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\n",
                    index + 1,
                    if attachment.primary { "primary" } else { "-" },
                    status.as_str(),
                    attachment.label.as_deref().unwrap_or("-"),
                    path.unwrap_or_else(|| attachment.name())
                ));
            }
            let data = json!({
                "id": item.id,
                "key": item.key,
                "revision": item.revision,
                "attachments": files,
            });
            Ok(Response::new(data, text))
        }
        AttachmentCommand::Relink {
            item,
            attachment,
            file,
            write,
        } => {
            let outcome = open(!write.dry_run)?.relink(
                &item,
                &attachment,
                &file,
                write.if_revision,
                write.dry_run,
            )?;
            Ok(attached("Relinked", outcome, write.dry_run))
        }
        AttachmentCommand::Set {
            item,
            attachment,
            primary,
            label,
            write,
        } => {
            let outcome = open(!write.dry_run)?.set_attachment(
                &item,
                &attachment,
                primary,
                label.as_deref().map(Some),
                write.if_revision,
                write.dry_run,
            )?;
            Ok(attached("Updated", outcome, write.dry_run))
        }
        AttachmentCommand::Rename {
            item,
            attachment,
            write,
        } => {
            let outcome = open(!write.dry_run)?.rename_attachment(
                &item,
                &attachment,
                write.if_revision,
                write.dry_run,
            )?;
            Ok(attached("Renamed to", outcome, write.dry_run))
        }
        AttachmentCommand::Remove {
            item,
            attachment,
            delete_file,
            write,
        } => {
            let mut library = open(!write.dry_run)?;
            let (revision, dry_run) = (write.if_revision, write.dry_run);
            let outcome = if delete_file {
                library.detach_and_delete(&item, &attachment, revision, dry_run)?
            } else {
                library.detach(&item, &attachment, revision, dry_run)?
            };
            let deleted = outcome.value.deleted;
            let mut response = attached(outcome.value.detach_verb(), outcome, dry_run);
            response.data["deleted"] = json!(deleted);
            Ok(response)
        }
    }
}

fn attached(verb: &str, outcome: Outcome<Attached>, dry_run: bool) -> Response {
    let value = &outcome.value;
    let mut data = item_data(&value.item, dry_run);
    data["attachment"] = json!(value.attachment);
    data["path"] = json!(value.path.as_ref().map(|path| path.to_string_lossy()));
    data["changed"] = json!(value.changed);
    let prefix = if dry_run { "Dry run: " } else { "" };
    let text = format!("{prefix}{verb} {} ({})\n", value.location(), value.item.key);
    Response::new(data, text).after(outcome)
}

/// One-line description used by `show`.
fn file_summary(attachment: &Attachment) -> String {
    let mut text = attachment.name();
    if let Some(label) = &attachment.label {
        text.push_str(&format!(" [{label}]"));
    }
    if attachment.primary {
        text.push_str(" (primary)");
    }
    text
}

fn read_patch(stdin: bool) -> Result<Patch> {
    if !stdin {
        return Err(Error::invalid(
            "pass --stdin and provide one JSON object on standard input",
        ));
    }
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|error| Error::invalid(format!("cannot read standard input: {error}")))?;
    Patch::from_json(&input)
}

fn item_data(item: &Item, dry_run: bool) -> Value {
    let mut data = json!(item);
    data["dry_run"] = json!(dry_run);
    data
}

fn changed(verb: &str, outcome: Outcome<crate::library::Changed>, dry_run: bool) -> Response {
    let value = &outcome.value;
    let mut data = item_data(&value.item, dry_run);
    data["changed"] = json!(value.changed);
    let verb = if value.changed { verb } else { "Unchanged:" };
    let text = done(verb, &value.item, dry_run);
    Response::new(data, text).after(outcome)
}

fn done(verb: &str, item: &Item, dry_run: bool) -> String {
    let prefix = if dry_run { "Dry run: " } else { "" };
    format!("{prefix}{verb} {} ({})\n", item.key, item.id)
}

/// One tab-separated line per search result.
fn summary(item: &Item) -> String {
    let names: Vec<String> = item
        .contributors
        .iter()
        .map(|person| person.display())
        .collect();
    let year = item
        .year
        .map_or("n.d.".to_string(), |year| year.to_string());
    format!(
        "{}\t{year}\t{}\t{}\n",
        item.key,
        names.join("; "),
        item.title()
    )
}

fn describe(item: &Item) -> String {
    let mut lines = vec![
        ("key", item.key.clone()),
        ("id", item.id.clone()),
        ("revision", item.revision.to_string()),
        ("type", item.item_type.as_str().to_string()),
    ];
    let org = &item.organization;
    if !org.tags.is_empty() {
        lines.push(("tags", org.tags.join(", ")));
    }
    if !org.collections.is_empty() {
        lines.push(("collections", org.collections.join(", ")));
    }
    if !org.notes.is_empty() {
        lines.push(("notes", org.notes.clone()));
    }
    if !item.aliases.is_empty() {
        lines.push(("aliases", item.aliases.join(", ")));
    }
    for person in &item.contributors {
        lines.push((person.role.as_str(), person.display()));
    }
    for field in TextField::ALL {
        if let Some(value) = item.text(*field) {
            lines.push((field.as_str(), value.to_string()));
        }
    }
    if let Some(issued) = &item.issued {
        lines.push(("issued", issued.clone()));
    }
    for identifier in &item.identifiers {
        lines.push((identifier.scheme.as_str(), identifier.value.clone()));
    }
    for relation in &item.relations {
        lines.push((relation.relation.as_str(), relation.target_key.clone()));
    }
    for correction in &item.corrections {
        lines.push(("correction", correction.key.clone()));
    }
    for (field, value) in &item.overrides {
        let stale = if value.stale { " (stale)" } else { "" };
        lines.push((
            "override",
            format!("{}: {}{stale}", field.as_str(), value.latex),
        ));
    }
    for (name, value) in &item.extra {
        lines.push(("extra", format!("{name}: {value}")));
    }
    for attachment in &item.attachments {
        lines.push(("file", file_summary(attachment)));
    }
    if let Some(deleted) = &item.deleted_at {
        lines.push(("trashed", deleted.clone()));
    }
    lines
        .into_iter()
        .map(|(name, value)| format!("{name}: {value}\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_definition_is_consistent() {
        Cli::command().debug_assert();
    }
}
