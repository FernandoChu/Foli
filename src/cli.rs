//! Command-line interface. No command prompts for input.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::config::{Config, Format, Paths};
use crate::error::{Error, Kind, Result, Warning};
use crate::fsutil;
use crate::library::{Library, Outcome};
use crate::model::{Item, Patch, TextField};
use crate::search::{Options, Sort};

const SCHEMA_VERSION: u32 = 1;

const ROOT_HELP: &str = r#"Items are selected by UUID, citation key or former citation key.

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
  5  saved, but a follow-up step such as the automatic export failed"#;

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
  identifiers      [{scheme, value}] with scheme doi, arxiv, isbn or pmid
  relations        [{type, target}] with type is_preprint_of, is_version_of,
                   is_translation_of, is_supplement_to or is_related_to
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

Example:
  foli search 'author:knuth year:1980..1990 "computer programming"' --sort year --json"#;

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
    /// Add a reference from JSON on stdin
    #[command(after_help = ADD_HELP)]
    Add {
        /// Read one JSON object from stdin
        #[arg(long)]
        stdin: bool,
        /// Show the result without saving anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Show one reference
    Show { item: String },
    /// Change some fields of a reference from JSON on stdin
    #[command(after_help = UPDATE_HELP)]
    Update {
        item: String,
        /// Read one JSON object from stdin
        #[arg(long)]
        stdin: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Find references
    #[command(after_help = SEARCH_HELP)]
    Search {
        /// Search terms; lists everything when empty
        query: Vec<String>,
        #[arg(long, value_enum, default_value_t)]
        sort: Sort,
        /// Reverse the sort order; unknown values stay last
        #[arg(long)]
        desc: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Search the trash instead
        #[arg(long)]
        trash: bool,
    },
    /// Print a citation
    Cite {
        #[arg(required = true)]
        items: Vec<String>,
        #[arg(long, value_enum, default_value_t = CiteFormat::Latex)]
        format: CiteFormat,
    },
    /// Export a bibliography
    Export {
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
    /// Move a reference to the trash
    Trash {
        item: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Take a reference out of the trash
    Restore {
        item: String,
        #[command(flatten)]
        write: WriteArgs,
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
        // The interactive interface arrives with Milestone 2.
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
        for warning in &response.warnings {
            eprintln!("warning: {} [{}]", warning.message, warning.code);
        }
        if let Some(error) = &response.error {
            eprintln!("error: {error}");
        }
        response.text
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
        Command::Add { stdin, dry_run } => {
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
        Command::Show { item } => {
            let item = open(false)?.show(&item)?;
            Ok(Response::new(json!(item), describe(&item)))
        }
        Command::Update { item, stdin, write } => {
            let patch = read_patch(stdin)?;
            let mut library = open(!write.dry_run)?;
            let outcome = library.update(&item, &patch, write.if_revision, write.dry_run)?;
            Ok(changed("Updated", outcome, write.dry_run))
        }
        Command::Trash { item, write } => {
            let mut library = open(!write.dry_run)?;
            let outcome = library.set_trashed(&item, true, write.if_revision, write.dry_run)?;
            Ok(changed("Trashed", outcome, write.dry_run))
        }
        Command::Restore { item, write } => {
            let mut library = open(!write.dry_run)?;
            let outcome = library.set_trashed(&item, false, write.if_revision, write.dry_run)?;
            Ok(changed("Restored", outcome, write.dry_run))
        }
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
        Command::Search {
            query,
            sort,
            desc,
            limit,
            offset,
            trash,
        } => {
            let options = Options {
                sort,
                descending: desc,
                limit,
                offset,
                trash,
            };
            let page = open(false)?.search(&query.join(" "), &options)?;
            let text = page.items.iter().map(summary).collect();
            let data = json!({
                "items": page.items,
                "total": page.total,
                "offset": offset,
                "limit": limit,
                "sort": sort,
            });
            Ok(Response::new(data, text))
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
            ids,
            format,
            output,
            force,
            ..
        } => export(&ids, format, output.as_deref(), force, json),
    }
}

fn export(
    ids: &[String],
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
    let rendered = open(false)?.export(ids, format)?;
    let mut response = match output.filter(|_| !to_stdout) {
        // `data.content` carries the bibliography when --json is used without --output.
        None => Response::new(json!({ "content": rendered.text }), rendered.text),
        Some(path) => {
            if !force && path.symlink_metadata().is_ok() {
                return Err(Error::conflict(
                    "file_exists",
                    format!("{} exists; pass --force to replace it", path.display()),
                ));
            }
            let destination = fsutil::export_path(&Paths::from_env()?, path)?;
            fsutil::write_atomic(&destination, rendered.text.as_bytes(), force)?;
            Response::new(
                json!({ "path": path.to_string_lossy() }),
                format!("Wrote {}\n", path.display()),
            )
        }
    };
    response.warnings = rendered.warnings;
    Ok(response)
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
