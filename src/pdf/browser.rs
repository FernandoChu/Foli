//! Manual browser jobs watch for a saved PDF. Extension jobs receive bytes
//! directly over loopback. Both paths use the same validation and attachment checks.

mod handoff;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use url::Url;

use super::{
    Failure, Inspect, MAX_PDF, Request, SIGNATURE_WINDOW, Stop, Success, accept, address,
    arxiv_path, check, contains, local,
};

/// Recorded as the provider of the job and of the attachment.
pub const PROVIDER: &str = "browser";

/// The page to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Source {
    /// The arXiv abstract, or the DOI landing page at the publisher.
    Publisher,
    /// The paper's DOI on the first configured Sci-Hub mirror.
    Scihub,
    /// Automatically save the Sci-Hub PDF with the Foli browser extension.
    Extension,
}

impl Source {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "" | "publisher" => Some(Self::Publisher),
            "scihub" => Some(Self::Scihub),
            "extension" => Some(Self::Extension),
            _ => None,
        }
    }
}

/// Where and how long to wait for the browser.
pub struct Watch<'a> {
    pub directory: Option<&'a Path>,
    pub timeout: Duration,
    /// How often to look for new files. A file must be unchanged for one interval to be read.
    pub poll: Duration,
}

pub fn doi_page(doi: &str) -> Url {
    address("https://doi.org/", doi)
}

pub fn arxiv_page(id: &str) -> Url {
    address("https://arxiv.org/abs/", &arxiv_path(id))
}

pub fn page(request: &Request<'_>, source: Source) -> Result<Url, String> {
    match source {
        Source::Publisher => match (request.arxiv, request.doi) {
            (Some(id), _) => Ok(arxiv_page(id)),
            (None, Some(doi)) => Ok(doi_page(doi)),
            (None, None) => Err("there is no DOI or arXiv ID".into()),
        },
        Source::Scihub | Source::Extension => {
            let doi = request.doi.ok_or("Sci-Hub needs a DOI")?;
            let mirror = request
                .scihub_urls
                .first()
                .ok_or("no Sci-Hub mirror is configured")?;
            let mut url = Url::parse(mirror).map_err(|_| "invalid Sci-Hub mirror")?;
            if source == Source::Extension
                && !matches!(url.as_str(), "https://sci-hub.st/" | "https://sci-hub.se/")
            {
                return Err(
                    "the extension supports sci-hub.st and sci-hub.se as the first mirror".into(),
                );
            }
            url.path_segments_mut()
                .map_err(|_| "invalid Sci-Hub mirror")?
                .pop_if_empty()
                .extend(doi.split('/'));
            Ok(url)
        }
    }
}

/// Check the extension's direct transfer or a PDF saved during a manual job.
/// Manual downloads stay in place and a rejected file does not end the wait.
pub fn receive(
    request: &Request<'_>,
    source: Source,
    file: &mut File,
    progress: &mut dyn FnMut(&str, u64) -> bool,
    watch: &Watch<'_>,
    open: &mut dyn FnMut(&Url) -> Result<(), String>,
) -> Result<Success, Failure> {
    if let Err(reason) = check::available() {
        return Err(Failure {
            cancelled: false,
            try_extension: false,
            attempts: vec![note(&reason)],
        });
    }
    run(
        request,
        source,
        file,
        progress,
        watch,
        open,
        &check::inspect,
    )
}

fn note(reason: &str) -> String {
    format!("{PROVIDER}: {reason}")
}

/// Size and modification time, which change while the browser writes.
type Stamp = (u64, SystemTime);

fn run(
    request: &Request<'_>,
    source: Source,
    file: &mut File,
    progress: &mut dyn FnMut(&str, u64) -> bool,
    watch: &Watch<'_>,
    open: &mut dyn FnMut(&Url) -> Result<(), String>,
    inspect: &Inspect,
) -> Result<Success, Failure> {
    let mut attempts = Vec::new();
    let stop = |mut attempts: Vec<String>, cancelled, reason: Option<String>| {
        attempts.extend(reason.as_deref().map(note));
        Err(Failure {
            cancelled,
            try_extension: false,
            attempts,
        })
    };
    let page = match page(request, source) {
        Ok(page) => page,
        Err(reason) => return stop(attempts, false, Some(reason)),
    };
    // The Sci-Hub page is a DOI lookup even for a preprint with a related article.
    let mut expected = *request;
    if source != Source::Publisher {
        expected.arxiv = None;
    }
    if source == Source::Extension {
        let result = receive_extension(&page, file, &expected, inspect, progress, watch, open);
        return match result {
            Ok(()) => Ok(Success {
                provider: PROVIDER.into(),
                attempts,
            }),
            Err(Stop::Cancelled) => stop(attempts, true, None),
            Err(Stop::Local(reason) | Stop::Failed(reason) | Stop::Retry(reason, _)) => {
                stop(attempts, false, Some(reason))
            }
        };
    }
    let Some(directory) = watch.directory else {
        return stop(
            attempts,
            false,
            Some("missing browser download directory".into()),
        );
    };
    let mut seen = match scan(directory) {
        Ok(files) => files,
        Err(reason) => return stop(attempts, false, Some(reason)),
    };
    if !progress(PROVIDER, 0) {
        return stop(attempts, true, None);
    }
    if let Err(reason) = open(&page) {
        return stop(
            attempts,
            false,
            Some(format!("cannot open {page}: {reason}")),
        );
    }
    let deadline = Instant::now() + watch.timeout;
    let mut changing: HashMap<PathBuf, Stamp> = HashMap::new();
    loop {
        if !progress(PROVIDER, 0) {
            return stop(attempts, true, None);
        }
        let files = match scan(directory) {
            Ok(files) => files,
            Err(reason) => return stop(attempts, false, Some(reason)),
        };
        for (path, stamp) in files {
            if seen.get(&path) == Some(&stamp) {
                continue;
            }
            // Read a file only once it has stopped changing.
            if changing.insert(path.clone(), stamp) != Some(stamp) {
                continue;
            }
            seen.insert(path.clone(), stamp);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match take(&path, file, &expected, inspect, progress) {
                Ok(()) => {
                    return Ok(Success {
                        provider: PROVIDER.into(),
                        attempts,
                    });
                }
                Err(Stop::Cancelled) => return stop(attempts, true, None),
                Err(Stop::Local(reason)) => return stop(attempts, false, Some(reason)),
                Err(Stop::Failed(reason) | Stop::Retry(reason, _)) => {
                    attempts.push(note(&format!("{name}: {reason}")));
                }
            }
        }
        if Instant::now() >= deadline {
            let reason = format!(
                "no matching PDF was saved in {} within {} s",
                directory.display(),
                watch.timeout.as_secs()
            );
            return stop(attempts, false, Some(reason));
        }
        thread::sleep(
            watch
                .poll
                .min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn receive_extension(
    page: &Url,
    file: &mut File,
    expected: &Request<'_>,
    inspect: &Inspect,
    progress: &mut dyn FnMut(&str, u64) -> bool,
    watch: &Watch<'_>,
    open: &mut dyn FnMut(&Url) -> Result<(), String>,
) -> Result<(), Stop> {
    let mut handoff = handoff::Handoff::new()
        .map_err(|e| Stop::Local(format!("cannot start extension handoff: {e}")))?;
    if !progress(PROVIDER, 0) {
        return Err(Stop::Cancelled);
    }
    open(&handoff.url).map_err(Stop::Local)?;
    let deadline = Instant::now() + watch.timeout;
    loop {
        if !progress(PROVIDER, 0) {
            return Err(Stop::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Stop::Failed("timed out waiting for the extension".into()));
        }
        if let Some(mut upload) = handoff
            .poll(page)
            .map_err(|e| Stop::Local(format!("extension handoff failed: {e}")))?
        {
            let length = upload.length;
            let result = match length {
                0 => Err(Stop::Failed(
                    "the extension could not fetch a PDF. Check site access or try a manual save"
                        .into(),
                )),
                n if n > MAX_PDF => Err(Stop::Failed("the PDF is too large".into())),
                _ => copy_checked(
                    upload.body(),
                    Some(length),
                    file,
                    expected,
                    inspect,
                    &mut |provider, size| Instant::now() < deadline && progress(provider, size),
                ),
            };
            let result = match result {
                Err(Stop::Cancelled) if Instant::now() >= deadline => {
                    Err(Stop::Failed("the extension transfer timed out".into()))
                }
                other => other,
            };
            upload.finish(result.is_ok());
            return result;
        }
        thread::sleep(watch.poll.min(Duration::from_millis(100)));
    }
}

/// The PDFs in the folder, without following links. Browsers write to a temporary name such as
/// `paper.pdf.part` and rename it when done; an empty placeholder is not a candidate yet.
fn scan(directory: &Path) -> Result<HashMap<PathBuf, Stamp>, String> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?;
    let mut files = HashMap::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let pdf = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if pdf && metadata.is_file() && metadata.len() > 0 {
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.insert(path, (metadata.len(), modified));
        }
    }
    Ok(files)
}

/// Copy a saved file into `file` and check it.
fn take(
    path: &Path,
    file: &mut File,
    expected: &Request<'_>,
    inspect: &Inspect,
    progress: &mut dyn FnMut(&str, u64) -> bool,
) -> Result<(), Stop> {
    let source =
        File::open(path).map_err(|error| Stop::Failed(format!("cannot read it: {error}")))?;
    copy_checked(source, None, file, expected, inspect, progress)
}

fn copy_checked(
    mut source: impl Read,
    length: Option<u64>,
    file: &mut File,
    expected: &Request<'_>,
    inspect: &Inspect,
    progress: &mut dyn FnMut(&str, u64) -> bool,
) -> Result<(), Stop> {
    file.set_len(0)
        .and_then(|()| file.rewind())
        .map_err(|error| local("write", &error))?;
    let mut start = Vec::new();
    let mut size = 0;
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = source
            .read(&mut chunk)
            .map_err(|error| Stop::Failed(format!("cannot read it: {error}")))?;
        if read == 0 {
            break;
        }
        let missing = SIGNATURE_WINDOW.saturating_sub(start.len());
        start.extend_from_slice(&chunk[..read.min(missing)]);
        size += read as u64;
        if size > MAX_PDF {
            let limit = MAX_PDF / (1024 * 1024);
            return Err(Stop::Failed(format!("the file is larger than {limit} MB")));
        }
        if !progress(PROVIDER, size) {
            return Err(Stop::Cancelled);
        }
        file.write_all(&chunk[..read])
            .map_err(|error| local("write", &error))?;
    }
    if length.is_some_and(|length| length != size) {
        return Err(Stop::Failed("the extension transfer was incomplete".into()));
    }
    if !contains(&start, b"%PDF-") {
        return Err(Stop::Failed("not a PDF".into()));
    }
    accept(file, size, expected, inspect, &mut || {
        progress(PROVIDER, size)
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::super::check::Report;
    use super::*;

    const GOOD: &str = "%PDF-1.7\nPages: 3\nSubject: doi:10.1000/x\n%%EOF\n";
    const OTHER: &str = "%PDF-1.7\nPages: 3\nSubject: doi:10.1000/other\n%%EOF\n";

    /// Treats the text of the file as the output of `pdfinfo`.
    fn inspect(file: &mut File, _: &mut dyn FnMut() -> bool) -> Result<Report, Stop> {
        let mut info = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut info).unwrap();
        if info.contains("no parser") {
            return Err(Stop::Local("pdfinfo is not installed".into()));
        }
        Ok(Report {
            info,
            ..Report::default()
        })
    }

    fn request(mirrors: &[String]) -> Request<'_> {
        Request {
            doi: Some("10.1000/x"),
            arxiv: None,
            doi_record: None,
            providers: &[],
            scihub_urls: mirrors,
        }
    }

    struct Played {
        result: Result<Success, Failure>,
        opened: Vec<String>,
        saved: String,
    }

    /// Run with a browser that saves `files` in order, one per poll, after the page opens.
    fn play(source: Source, request: &Request<'_>, files: &[(&str, &str)]) -> Played {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("old.pdf"), GOOD).unwrap();
        let mut file = tempfile::tempfile().unwrap();
        let opened = RefCell::new(Vec::new());
        let queue = RefCell::new(files.to_vec());
        let mut progress = |_: &str, _: u64| {
            if !opened.borrow().is_empty()
                && let Some((name, body)) = queue.borrow_mut().pop_first()
            {
                fs::write(dir.path().join(name), body).unwrap();
            }
            true
        };
        let watch = Watch {
            directory: Some(dir.path()),
            timeout: Duration::from_millis(300),
            poll: Duration::from_millis(5),
        };
        let mut open = |url: &Url| {
            opened.borrow_mut().push(url.to_string());
            Ok(())
        };
        let result = run(
            request,
            source,
            &mut file,
            &mut progress,
            &watch,
            &mut open,
            &inspect,
        );
        let mut saved = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut saved).unwrap();
        Played {
            result,
            opened: opened.into_inner(),
            saved,
        }
    }

    trait PopFirst<T> {
        fn pop_first(&mut self) -> Option<T>;
    }

    impl<T> PopFirst<T> for Vec<T> {
        fn pop_first(&mut self) -> Option<T> {
            (!self.is_empty()).then(|| self.remove(0))
        }
    }

    #[test]
    fn pages_follow_the_source_and_identifiers() {
        let mirrors = vec!["https://mirror.test".to_string()];
        let mut req = request(&mirrors);
        let page = |req: &Request<'_>, source| page(req, source).map(|url| url.to_string());
        assert_eq!(
            page(&req, Source::Publisher).unwrap(),
            "https://doi.org/10.1000/x"
        );
        assert_eq!(
            page(&req, Source::Scihub).unwrap(),
            "https://mirror.test/10.1000/x"
        );
        req.arxiv = Some("math.CT/0406507v2");
        assert_eq!(
            page(&req, Source::Publisher).unwrap(),
            "https://arxiv.org/abs/math/0406507v2"
        );
        req.doi = None;
        assert!(page(&req, Source::Scihub).unwrap_err().contains("DOI"));
        assert!(page(&request(&[]), Source::Scihub).is_err());
        assert_eq!(Source::parse(""), Some(Source::Publisher));
        assert_eq!(Source::parse("scihub"), Some(Source::Scihub));
        assert_eq!(Source::parse("other"), None);
    }

    #[test]
    fn extension_requires_a_single_handoff_and_matching_upload_token() {
        use std::net::TcpStream;
        if let Err(e) = handoff::Handoff::new() {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                eprintln!("skipped: loopback sockets unavailable");
                return;
            }
            panic!("{e}");
        }
        let watch = Watch {
            directory: None,
            timeout: Duration::from_secs(3),
            poll: Duration::from_millis(10),
        };
        let mut worker = None;
        let mut open = |url: &Url| {
            let url = url.clone();
            worker = Some(thread::spawn(move || {
                let host = format!("127.0.0.1:{}", url.port().unwrap());
                let path = url.path();
                let send = |request: &str| {
                    let mut socket = TcpStream::connect(&host).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    socket.write_all(request.as_bytes()).unwrap();
                    let mut response = String::new();
                    socket.read_to_string(&mut response).unwrap();
                    response
                };
                let get = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
                assert!(send(&get.replace(path, "/foli/wrong")).is_empty());
                let page = send(&get);
                assert!(page.contains("href=\"https://sci-hub.st/10.1000/x\""));
                assert!(page.contains("Referrer-Policy: no-referrer"));
                let token = page
                    .split_once("data-token=\"")
                    .unwrap()
                    .1
                    .split('"')
                    .next()
                    .unwrap();
                assert_eq!(token.len(), 32);
                assert!(send(&get).is_empty());
                let post = format!(
                    "POST {path}/pdf HTTP/1.1\r\nHost: {host}\r\nX-Foli-Token: {token}\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\n\r\n{GOOD}",
                    GOOD.len()
                );
                assert!(send(&post.replace(token, "invalid")).is_empty());
                assert!(send(&post).starts_with("HTTP/1.1 204"));
            }));
            Ok(())
        };
        let mut file = tempfile::tempfile().unwrap();
        let result = run(
            &request(&["https://sci-hub.st".into()]),
            Source::Extension,
            &mut file,
            &mut |_, _| true,
            &watch,
            &mut open,
            &inspect,
        );
        worker.unwrap().join().unwrap();
        assert_eq!(result.unwrap().provider, PROVIDER);
        let mut saved = String::new();
        file.read_to_string(&mut saved).unwrap();
        assert_eq!(saved, GOOD);
    }

    #[test]
    fn direct_transfers_reject_truncation_wrong_doi_and_cancellation() {
        let mut file = tempfile::tempfile().unwrap();
        let mut check = |body: &str, length, allow| {
            copy_checked(
                body.as_bytes(),
                Some(length),
                &mut file,
                &request(&[]),
                &inspect,
                &mut |_, _| allow,
            )
        };
        assert!(
            matches!(check(GOOD, GOOD.len() as u64 + 1, true), Err(Stop::Failed(s)) if s.contains("incomplete"))
        );
        assert!(
            matches!(check(OTHER, OTHER.len() as u64, true), Err(Stop::Failed(s)) if s.contains("different publication"))
        );
        assert!(matches!(
            check(GOOD, GOOD.len() as u64, false),
            Err(Stop::Cancelled)
        ));
    }

    #[test]
    fn the_first_new_matching_pdf_is_taken_and_others_are_reported() {
        let mirrors = vec!["https://mirror.test".to_string()];
        let played = play(
            Source::Scihub,
            &request(&mirrors),
            &[
                ("notes.txt", "not a candidate"),
                ("empty.pdf", ""),
                ("wrong.pdf", OTHER),
                ("fake.pdf", "<html>Sign in</html>"),
                ("paper.pdf", GOOD),
            ],
        );
        let success = played.result.as_ref().expect("the PDF was not taken");
        assert_eq!(success.provider, "browser");
        assert_eq!(played.opened, ["https://mirror.test/10.1000/x"]);
        assert_eq!(success.attempts.len(), 2);
        assert!(success.attempts[0].starts_with("browser: wrong.pdf:"));
        assert!(success.attempts[0].contains("different publication"));
        assert_eq!(success.attempts[1], "browser: fake.pdf: not a PDF");
        assert_eq!(played.saved, GOOD);
    }

    #[test]
    fn waiting_ends_after_the_limit_and_files_already_there_are_ignored() {
        let played = play(Source::Publisher, &request(&[]), &[]);
        let failure = played.result.as_ref().expect_err("nothing was saved");
        assert!(!failure.cancelled);
        assert_eq!(played.opened, ["https://doi.org/10.1000/x"]);
        assert!(failure.attempts[0].contains("no matching PDF was saved"));

        let local = play(
            Source::Publisher,
            &request(&[]),
            &[("a.pdf", "%PDF-1.7\nno parser\n%%EOF"), ("b.pdf", GOOD)],
        );
        let failure = local.result.as_ref().expect_err("a local problem stops");
        assert_eq!(failure.attempts, ["browser: pdfinfo is not installed"]);
    }

    #[test]
    fn cancelling_and_failing_to_open_stop_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let mut file = tempfile::tempfile().unwrap();
        let watch = Watch {
            directory: Some(dir.path()),
            timeout: Duration::from_secs(60),
            poll: Duration::from_millis(5),
        };
        let mut polls = 0;
        let mut progress = |_: &str, _: u64| {
            polls += 1;
            polls < 3
        };
        let mut open = |_: &Url| Ok(());
        let cancelled = run(
            &request(&[]),
            Source::Publisher,
            &mut file,
            &mut progress,
            &watch,
            &mut open,
            &inspect,
        );
        assert!(cancelled.unwrap_err().cancelled);

        let mut open = |_: &Url| Err("xdg-open is not installed".to_string());
        let failed = run(
            &request(&[]),
            Source::Publisher,
            &mut file,
            &mut |_, _| true,
            &watch,
            &mut open,
            &inspect,
        )
        .unwrap_err();
        assert!(!failed.cancelled);
        assert!(failed.attempts[0].contains("xdg-open is not installed"));

        let missing = Watch {
            directory: Some(&dir.path().join("missing")),
            ..watch
        };
        let mut open = |_: &Url| panic!("the folder is checked first");
        let failed = run(
            &request(&[]),
            Source::Publisher,
            &mut file,
            &mut |_, _| true,
            &missing,
            &mut open,
            &inspect,
        )
        .unwrap_err();
        assert!(failed.attempts[0].contains("cannot read"));
    }
}
