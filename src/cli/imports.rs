use super::*;
use crate::library::{imports::Draft, keys::KeyChange};
use std::fmt::Write as _;

#[derive(Clone, Copy, Default, ValueEnum)]
pub(super) enum InputFormat {
    #[default]
    Auto,
    Bibtex,
    Biblatex,
    Identifiers,
}

pub(super) fn identifier(input: &str, dry_run: bool, no_download: bool) -> Result<Response> {
    if input.trim().lines().count() != 1 {
        return Err(Error::invalid(
            "use import --stdin for multiple identifiers",
        ));
    }
    let drafts = open(false)?.prepare(input, false)?;
    drafts[0].patch.as_ref().map_err(Clone::clone)?;
    let mut library = open(!dry_run)?;
    library.config.downloads.on_identifier_import &= !no_download;
    let outcome = library.import(&drafts, dry_run)?;
    let added = outcome.value[0].as_ref().map_err(Clone::clone)?;
    let mut data = item_data(&added.item, dry_run);
    data["created"] = json!(added.created);
    let text = if dry_run && added.created {
        data["id"] = Value::Null;
        format!("Would add {} — {}\n", added.item.key, added.item.title())
    } else {
        done(
            if added.created {
                "Added"
            } else {
                "Already in the library:"
            },
            &added.item,
            dry_run,
        )
    };
    let mut response = Response::new(data, text).after(outcome);
    if library.automatic_downloads() {
        downloads::finish_import(&mut library, &mut response, false, dry_run);
    }
    Ok(response)
}

pub(super) fn batch(format: InputFormat, dry_run: bool, no_download: bool) -> Result<Response> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| Error::io("cannot read input", &e))?;
    let bibliography = match format {
        InputFormat::Bibtex | InputFormat::Biblatex => true,
        InputFormat::Identifiers => false,
        InputFormat::Auto => crate::library::imports::looks_like_bib(&input),
    };
    let drafts = open(false)?.prepare(&input, bibliography)?;
    let can_write = !dry_run && drafts.iter().any(|d| d.patch.is_ok());
    let mut library = open(can_write)?;
    library.config.downloads.on_identifier_import &= !no_download;
    let outcome = library.import(&drafts, !can_write)?;
    let mut text = String::new();
    let mut rows = vec![];
    let mut created = 0;
    let mut failed = 0;
    let mut first_error = None;
    let mut temporary = std::collections::BTreeSet::new();
    for (index, (Draft { input, .. }, result)) in drafts.iter().zip(&outcome.value).enumerate() {
        let number = index + 1;
        match result {
            Ok(added) => {
                if added.created {
                    created += 1;
                    temporary.insert(&added.item.id);
                }
                let mut data = item_data(&added.item, dry_run);
                if dry_run && temporary.contains(&added.item.id) {
                    data["id"] = Value::Null;
                }
                data["created"] = json!(added.created);
                let label = match (added.created, dry_run) {
                    (true, true) => "would add",
                    (true, false) => "added",
                    _ => "existing",
                };
                writeln!(
                    text,
                    "{number}. {label} {} — {}",
                    added.item.key,
                    added.item.title()
                )
                .unwrap();
                rows.push(json!({"index":index,"input":input,"data":data,"error":null}));
            }
            Err(e) => {
                failed += 1;
                first_error.get_or_insert_with(|| e.clone());
                writeln!(text, "{number}. {e}").unwrap();
                rows.push(json!({"index":index,"input":input,"data":null,"error":e}));
            }
        }
    }
    let mut response = Response::new(
        json!({"results":rows,"created":created,"failed":failed,"dry_run":dry_run}),
        text,
    )
    .after(outcome);
    if response.error.is_none() && failed > 0 {
        response.error = if failed == rows.len() {
            first_error
        } else {
            Some(Error::new(
                Kind::Partial,
                "partial_import",
                format!(
                    "{failed} of {} entries failed, see individual results",
                    rows.len()
                ),
            ))
        };
    }
    if !bibliography && library.automatic_downloads() {
        downloads::finish_import(&mut library, &mut response, true, dry_run);
    }
    Ok(response)
}

pub(super) fn refresh(item: &str, write: WriteArgs) -> Result<Response> {
    let mut library = open(!write.dry_run)?;
    let before = library.show(item)?;
    crate::library::require_revision(&before, write.if_revision)?;
    let preview = library.preview_refresh(&before.id)?;
    crate::library::require_revision(&preview.item, Some(before.revision))?;
    let outcome = library.apply_refresh(&preview, write.dry_run)?;
    let mut response = changed("Refreshed", outcome, write.dry_run);
    for (kind, values) in [
        ("changes", preview.changes),
        ("protected", preview.protected),
    ] {
        for diff in &values {
            writeln!(
                response.text,
                "{kind} {}  {} -> {}",
                diff.field, diff.target, diff.source
            )
            .unwrap();
        }
        response.data[kind] = json!(values);
    }
    Ok(response)
}

fn mapping(changes: &[KeyChange]) -> String {
    let mut text = String::new();
    for c in changes {
        writeln!(
            text,
            "{} -> {}{}",
            c.old,
            c.new,
            if c.collision { " (collision)" } else { "" }
        )
        .unwrap();
    }
    text
}

pub(super) fn formula(set: Option<String>, ids: Vec<String>, dry_run: bool) -> Result<Response> {
    let mut library = open(false)?;
    let formula = set.as_deref().unwrap_or(library.formula()).to_owned();
    let preview = library.preview_keys(&ids, &formula)?;
    let save = set.is_some() && !dry_run;
    if save {
        library.save_formula(&formula)?;
    }
    Ok(Response::new(
        json!({"formula":formula,"preview":preview,"saved":save,"dry_run":dry_run}),
        format!("{formula}\n{}", mapping(&preview)),
    ))
}

pub(super) fn regenerate(ids: Vec<String>, apply: bool) -> Result<Response> {
    let mut library = open(apply)?;
    let formula = library.formula().to_string();
    let changes = library.preview_keys(&ids, &formula)?;
    let mut response = Response::new(
        json!({"changes":changes,"dry_run":!apply}),
        mapping(&changes),
    );
    if apply {
        response = response.after(library.regenerate(&changes, &formula)?);
    }
    for change in changes.iter().filter(|c| c.old != c.new) {
        response.warnings.push(Warning::new(
            "key_renamed",
            format!(
                "Check documents citing {}. The old key stays reserved as an alias.",
                change.old
            ),
            &change.id,
        ));
    }
    Ok(response)
}
