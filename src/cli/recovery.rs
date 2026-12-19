use super::*;
use crate::backup;
use crate::library::recovery::Target;

pub(super) fn batch(
    items: Vec<String>,
    write: WriteArgs,
    patch: Option<Patch>,
    trash: bool,
) -> Result<Response> {
    let dry = write.dry_run;
    let mut library = open(!dry)?;
    let verb = if patch.is_some() {
        "Updated"
    } else if trash {
        "Trashed"
    } else {
        "Restored"
    };
    if items.len() == 1 && patch.is_none() {
        return Ok(changed(
            verb,
            library.set_trashed(&items[0], trash, write.if_revision, dry)?,
            dry,
        ));
    }
    let targets = items
        .iter()
        .map(|s| Target::new(s, write.if_revision))
        .collect::<Vec<_>>();
    let outcome = match patch {
        Some(patch) => library.update_many(&targets, &patch, dry)?,
        None => library.trash_many(&targets, trash, dry)?,
    };
    let text = outcome
        .value
        .iter()
        .map(|v| done(if v.changed { verb } else { "Unchanged" }, &v.item, dry))
        .collect();
    let items: Vec<_> = outcome
        .value
        .iter()
        .map(|v| {
            let mut data = item_data(&v.item, dry);
            data["changed"] = json!(v.changed);
            data
        })
        .collect();
    Ok(Response::new(json!({"items":items,"dry_run":dry}), text).after(outcome))
}

pub(super) fn purge(
    item: String,
    confirm: bool,
    delete: bool,
    write: WriteArgs,
) -> Result<Response> {
    if !confirm && !write.dry_run {
        return Err(Error::invalid(
            "Purge is permanent. Preview with --dry-run, then pass --confirm",
        ));
    }
    let result = open(!write.dry_run)?.purge(
        &Target::new(&item, write.if_revision),
        delete,
        write.dry_run,
    )?;
    let mut data = json!(result.value);
    data["dry_run"] = json!(write.dry_run);
    let prefix = if write.dry_run {
        "Would purge"
    } else {
        "Purged"
    };
    let mut text = format!("{prefix} {}\n", result.value.key);
    for path in &result.value.removed {
        text.push_str(&format!("Remove copy  {path}\n"))
    }
    for path in &result.value.kept {
        text.push_str(&format!("Keep file  {path}\n"))
    }
    Ok(Response::new(data, text).after(result))
}

pub(super) fn undo(token: Option<String>, dry: bool) -> Result<Response> {
    let outcome = open(!dry)?.undo(token.as_deref(), dry)?;
    let mut data = json!(outcome.value);
    data["dry_run"] = json!(dry);
    let prefix = if dry { "Would undo" } else { "Undid" };
    let text = format!(
        "{prefix} {} for {}\n",
        outcome.value.action,
        outcome.value.keys.join(", ")
    );
    Ok(Response::new(data, text).after(outcome))
}

pub(super) fn check(rebuild: bool, dry: bool) -> Result<Response> {
    let mut library = open(rebuild && !dry)?;
    let mut text = String::new();
    if rebuild {
        let count = library.rebuild_index(dry)?;
        let prefix = if dry { "Would reindex" } else { "Reindexed" };
        text.push_str(&format!("{prefix} {count} references\n"));
    }
    let report = library.check()?;
    text.push_str(&report.lines().join("\n"));
    text.push('\n');
    let mut data = json!(report);
    data["dry_run"] = json!(dry);
    let mut response = Response::new(data, text);
    if !report.ok {
        response.error = Some(Error::new(
            Kind::Failure,
            "check_failed",
            "The library needs attention. See the check results.",
        ));
    }
    Ok(response)
}

pub(super) fn diagnostics() -> Result<Response> {
    let data = open(false)?.diagnostics()?;
    let text = format!("{data:#}\n");
    Ok(Response::new(data, text))
}

pub(super) fn recover(dry: bool) -> Result<Response> {
    let lib = open(false)?;
    let pending = lib.diagnostics()?["pending"].clone();
    let count = pending.as_array().map_or(0, Vec::len);
    if dry || !lib.has_pending_exports()? {
        return Ok(Response::new(
            json!({"pending":pending,"dry_run":dry,"written":[]}),
            format!("{count} pending tasks\n"),
        ));
    }
    let report = open(true)?.recover()?;
    let mut response = Response::new(
        json!({"written":report.written,"dry_run":false}),
        format!("Recovered {} exports\n", report.written.len()),
    );
    response.error = report.error(Kind::Failure);
    response.warnings = report.warnings;
    Ok(response)
}

pub(super) fn backup(
    directory: Option<PathBuf>,
    verify: Option<PathBuf>,
    dry: bool,
) -> Result<Response> {
    if let Some(path) = verify {
        return Ok(snapshot("Verify", backup::verify(&path)?, false));
    }
    let lib = open(false)?;
    let directory = match directory {
        Some(path) => path,
        None => lib.backup_directory()?,
    };
    Ok(snapshot(
        "Backup",
        backup::create(&lib, &directory, dry)?,
        dry,
    ))
}

pub(super) fn snapshot(verb: &str, report: backup::Report, dry: bool) -> Response {
    let mut data = json!(report);
    data["dry_run"] = json!(dry);
    let prefix = if dry { "Dry run  " } else { "" };
    let text = format!(
        "{prefix}{verb}  {}  ({} references, {} files)\n",
        report.path.display(),
        report.items,
        report.files
    );
    Response::new(data, text)
}
