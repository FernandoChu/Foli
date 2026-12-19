use super::*;
use crate::library::organize::SavedSearch;
use std::fmt::Write as _;

#[derive(Args)]
pub(super) struct SearchArgs {
    /// Terms to filter by. Can further narrow a saved search.
    query: Vec<String>,
    #[arg(long, value_enum)]
    sort: Option<Sort>,
    #[arg(long)]
    desc: bool,
    /// Second sort field for ties
    #[arg(long, value_enum, alias = "then")]
    secondary: Option<Sort>,
    #[arg(long, requires = "secondary")]
    secondary_desc: bool,
    /// Allow one typo in metadata words of at least four letters
    #[arg(long)]
    fuzzy: bool,
    /// Include explicitly indexed PDF text for unqualified words
    #[arg(long)]
    full_text: bool,
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long, default_value_t = 0)]
    offset: usize,
    #[arg(long)]
    trash: bool,
    /// Reuse a saved query and its sort and search preferences
    #[arg(long)]
    saved: Option<String>,
    /// Save or replace a named query, without pagination
    #[arg(long)]
    save: Option<String>,
    #[arg(long, requires = "save")]
    dry_run: bool,
}

pub(super) fn search(args: SearchArgs) -> Result<Response> {
    let mut lib = open(args.save.is_some() && !args.dry_run)?;
    let mut query = args.query.join(" ");
    let mut options = Options::default();
    if let Some(name) = args.saved {
        let saved = lib.saved_search(&name)?;
        options = saved.options;
        query = format!("{} {query}", saved.query).trim().into();
    }
    if let Some(sort) = args.sort {
        options.sort = sort;
        options.descending = args.desc;
    } else if args.desc {
        options.descending = true;
    }
    if args.secondary.is_some() {
        options.secondary = args.secondary;
        options.secondary_descending = args.secondary_desc;
    }
    options.fuzzy |= args.fuzzy;
    options.full_text |= args.full_text;
    options.trash |= args.trash;
    options.offset = args.offset;
    options.limit = args.limit;
    let page = lib.search(&query, &options)?;
    let mut text: String = page.items.iter().map(summary).collect();
    let mut data = json!({"items":page.items,"total":page.total,"limit":options.limit,"offset":options.offset,
        "sort":options.sort,"secondary":options.secondary,"query":query,"options":options});
    if let Some(name) = args.save {
        let saved = lib.save_search(
            SavedSearch {
                name,
                query,
                options,
            },
            args.dry_run,
        )?;
        let verb = if args.dry_run { "Would save" } else { "Saved" };
        writeln!(text, "{verb} search {}", saved.name).unwrap();
        data["saved"] = json!(saved);
        data["dry_run"] = json!(args.dry_run);
    }
    Ok(Response::new(data, text))
}

pub(super) fn saved(remove: Option<String>, dry: bool) -> Result<Response> {
    let mut lib = open(remove.is_some() && !dry)?;
    if let Some(name) = remove {
        lib.remove_search(&name, dry)?;
        let verb = if dry { "Would remove" } else { "Removed" };
        return Ok(Response::new(
            json!({"name":name,"dry_run":dry}),
            format!("{verb} {name}\n"),
        ));
    }
    let saved = lib.saved_searches()?;
    let text = saved
        .iter()
        .map(|s| format!("{}\t{}\n", s.name, s.query))
        .collect();
    Ok(Response::new(json!({"searches":saved}), text))
}

pub(super) fn groups(collections: bool) -> Result<Response> {
    let groups = open(false)?.groups(collections)?;
    let text = groups
        .iter()
        .map(|g| format!("{}\t{}\n", g.name, g.count))
        .collect();
    let name = if collections { "collections" } else { "tags" };
    Ok(Response::new(json!({(name):groups}), text))
}

pub(super) fn index(items: &[String], dry: bool) -> Result<Response> {
    let report = open(!dry)?.index_pdfs(items, dry)?;
    let verb = if dry { "Would index" } else { "Indexed" };
    let mut text = format!("{verb} {} PDF(s)\n", report.indexed);
    for f in &report.failures {
        writeln!(text, "{}  {}", f["path"], f["error"]["message"]).unwrap();
    }
    let mut response = Response::new(json!(report), text);
    if !report.failures.is_empty() {
        let kind = if report.indexed > 0 {
            Kind::Partial
        } else {
            Kind::Failure
        };
        response.error = Some(Error::new(
            kind,
            "index_failed",
            "Some PDFs could not be indexed",
        ));
    }
    Ok(response)
}

pub(super) fn note(item: &str, edit: bool, stdin: bool, write: WriteArgs) -> Result<Response> {
    let mut lib = open(false)?;
    let before = lib.show(item)?;
    crate::library::require_revision(&before, write.if_revision)?;
    let mut notes = before.organization.notes.clone();
    if !edit && !stdin {
        return Ok(Response::new(
            json!({"id":before.id,"revision":before.revision,"notes":notes}),
            notes,
        ));
    }
    crate::library::require_active(&before)?;
    let mut draft = None;
    if edit {
        let editor = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("EDITOR").ok())
            .and_then(|e| shlex::split(&e))
            .filter(|args| !args.is_empty())
            .ok_or_else(|| Error::invalid("Set VISUAL or EDITOR to edit Markdown notes"))?;
        let mut file = tempfile::Builder::new()
            .prefix("foli-")
            .suffix(".md")
            .tempfile()
            .map_err(|e| Error::io("cannot create note draft", &e))?;
        file.write_all(notes.as_bytes())
            .map_err(|e| Error::io("cannot write note draft", &e))?;
        let status = std::process::Command::new(&editor[0])
            .args(&editor[1..])
            .arg(file.path())
            .stdout(std::io::stderr())
            .status()
            .map_err(|e| Error::io("cannot start editor", &e))?;
        if !status.success() {
            return Err(Error::new(
                Kind::Failure,
                "editor_failed",
                "The editor exited unsuccessfully",
            ));
        }
        notes = std::fs::read_to_string(file.path())
            .map_err(|e| Error::io("cannot read note draft", &e))?;
        draft = Some(file);
    } else {
        notes.clear();
        std::io::stdin()
            .read_to_string(&mut notes)
            .map_err(|e| Error::io("cannot read notes", &e))?;
    }
    let patch = Patch {
        notes: Some(notes),
        ..Default::default()
    };
    let result = if write.dry_run {
        lib.update(&before.id, &patch, Some(before.revision), true)
    } else {
        open(true).and_then(|mut lib| lib.update(&before.id, &patch, Some(before.revision), false))
    };
    let result = result.map_err(|mut error| {
        if let Some(file) = draft
            && let Ok((_, path)) = file.keep()
        {
            error
                .message
                .push_str(&format!(" Draft saved at {}", path.display()));
        }
        error
    })?;
    Ok(changed("Updated notes for", result, write.dry_run))
}
