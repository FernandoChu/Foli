use super::*;
use std::fmt::Write;

/// Only wait for the jobs created by this command. A failed PDF must never hide
/// the saved item, or an independent failure to update its bibliography.
pub(super) fn finish_import(
    library: &mut Library,
    response: &mut Response,
    batch: bool,
    dry: bool,
) {
    let mut failures = 0;
    let mut run = |data: &mut Value| {
        if data["created"] != true
            || !data["identifiers"].as_array().is_some_and(|ids| {
                ids.iter()
                    .any(|id| matches!(id["scheme"].as_str(), Some("doi" | "arxiv")))
            })
        {
            return;
        }
        if dry {
            data["download"] = json!({"state":"planned"});
            response.text.push_str("Would request PDF\n");
            return;
        }
        let id = data["id"].as_str().unwrap().to_owned();
        match library.run_download(&id) {
            Ok(job) => {
                if !matches!(job.state.as_str(), "saved" | "skipped") {
                    failures += 1;
                }
                writeln!(response.text, "PDF  {}", job.summary()).unwrap();
                if let Ok(current) = library.show(&id) {
                    *data = item_data(&current, false);
                    data["created"] = json!(true);
                }
                data["download"] = json!(job);
            }
            Err(error) => {
                failures += 1;
                writeln!(response.text, "PDF  {id}  {error}").unwrap();
                data["download"] = json!({"state":"error","error":error});
            }
        }
    };
    if batch {
        for row in response.data["results"].as_array_mut().unwrap() {
            run(&mut row["data"]);
        }
        response.data["download_failures"] = json!(failures);
    } else {
        run(&mut response.data);
    }
    if failures > 0 && response.error.is_none() {
        let message = format!(
            "References saved. Incomplete PDFs: {failures}. Retry with foli download ITEM."
        );
        response.error =
            Some(Error::new(Kind::Partial, "download_failed", message).retryable(true));
    }
}

pub(super) fn list() -> Result<Response> {
    let downloads = open(false)?.downloads()?;
    let mut text = String::new();
    for job in &downloads {
        writeln!(text, "{}", job.summary()).unwrap();
    }
    Ok(Response::new(json!({"downloads":downloads}), text))
}

pub(super) fn browser(item: &str, source: crate::pdf::browser::Source) -> Result<Response> {
    let mut library = open(true)?;
    let directory = library.browser_directory(source)?;
    let (config, paths) = (library.config.clone(), library.paths.clone());
    let minutes = crate::library::downloads::BROWSER_WAIT.as_secs() / 60;
    let mut open_page = |url: &url::Url| {
        if let Some(directory) = &directory {
            eprintln!(
                "Opening {url}\nSave the PDF in {}. Waiting up to {minutes} minutes; press Ctrl-C to stop.",
                directory.display()
            );
        } else {
            eprintln!(
                "Waiting up to {minutes} minutes for a direct PDF transfer from the Foli extension. Press Ctrl-C to stop."
            );
        }
        crate::launch::open_url(&config, &paths, url.as_str()).map_err(|error| error.message)
    };
    let job = library.browser_download(item, source, &mut open_page)?;
    let mut response = Response::new(json!(job), format!("{}\n", job.summary()));
    if !matches!(job.state.as_str(), "saved" | "skipped") {
        response.error = Some(
            Error::new(Kind::Failure, "download_failed", "PDF was not attached").retryable(true),
        );
    }
    Ok(response)
}

pub(super) fn request(
    item: &str,
    cancel: bool,
    dry: bool,
    provider: Option<&str>,
) -> Result<Response> {
    let mut library = open(!dry)?;
    let mut job = library.request_download_from(item, cancel, dry, provider)?;
    if !dry && !cancel {
        job = library.run_download(&job.item_id)?;
    }
    let prefix = if dry { "Dry run: " } else { "" };
    let mut response = Response::new(json!(job), format!("{prefix}{}\n", job.summary()));
    response.data["dry_run"] = json!(dry);
    if !cancel && !dry && !matches!(job.state.as_str(), "saved" | "skipped") {
        response.error = Some(
            Error::new(Kind::Failure, "download_failed", "PDF was not attached").retryable(true),
        );
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_automatic_pdf_reports_partial_success_with_saved_id_and_key() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(|s| (s == "HOME").then(|| home.path().into())).unwrap();
        let mut config = Config::default();
        config.downloads.providers = vec!["scihub".into()];
        let mut library = Library::open(paths, config, true).unwrap();
        let patch = Patch::from_json(
            r#"{"type":"preprint","title":"Paper","key":"x",
            "identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#,
        )
        .unwrap();
        let item = library.add(&patch, false).unwrap().value.item;
        library.request_download(&item.id, false, false).unwrap();
        let mut data = item_data(&item, false);
        data["created"] = json!(true);
        let mut response = Response::new(data, String::new());
        finish_import(&mut library, &mut response, false, false);
        assert_eq!(response.error.unwrap().kind.exit_code(), 5);
        assert_eq!(response.data["download"]["state"], "failed");
        assert_eq!(response.data["key"], item.key);
        assert_eq!(response.data["id"], library.show("x").unwrap().id);
        assert!(home.path().join("Library/references.bib").exists());
    }
}
