//! Finds, downloads and checks the PDF of a publication.
//!
//! Try arXiv or publisher links, then the configured DOI fallback. Each provider
//! has its own request list. Only the DOI is sent to the fallback.

pub mod browser;
pub(crate) mod check;
mod html;
mod http;

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use url::Url;

use http::{Event, Events};

/// For everything one provider does, including retries.
const PROVIDER_LIMIT: Duration = Duration::from_secs(5 * 60);
/// The longest wait for a response or for more data.
const STALL: Duration = Duration::from_secs(30);
/// How often to check for cancellation while waiting.
const TICK: Duration = Duration::from_millis(100);
const ATTEMPTS: u32 = 3;
const MAX_WAIT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 8;
/// From one record or page.
const MAX_LINKS: usize = 4;
/// Both are measured after decompression.
const MAX_PDF: u64 = 200 * 1024 * 1024;
const MAX_PAGE: u64 = 4 * 1024 * 1024;
/// PDF readers accept some bytes before the signature and after the end marker.
const SIGNATURE_WINDOW: usize = 1024;
const END_WINDOW: u64 = 4096;

/// Identifiers are bare. An arXiv ID keeps any requested version and takes precedence over the DOI,
/// which may name the published article instead.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub doi: Option<&'a str>,
    pub arxiv: Option<&'a str>,
    /// CSL-JSON as returned by DOI.org.
    pub doi_record: Option<&'a str>,
    pub providers: &'a [String],
    /// HTTPS origins for the DOI fallback, tried in order.
    pub scihub_urls: &'a [String],
}

#[derive(Debug)]
pub struct Success {
    pub provider: String,
    pub attempts: Vec<String>,
}

#[derive(Debug)]
pub struct Failure {
    pub cancelled: bool,
    /// Every source failed without a local error, and Sci-Hub was one of them. The browser
    /// extension opens the same DOI there, so it may still succeed.
    pub try_extension: bool,
    pub attempts: Vec<String>,
}

/// Download into `file`, an empty file open for reading and writing, trying providers in order.
/// After a success the file holds a checked PDF and is positioned at its start. After a failure its
/// contents are unspecified.
///
/// `progress` gets the provider and the bytes received for the current request. It runs before each
/// request, for each chunk and several times a second while waiting. Returning `false` cancels.
pub fn fetch(
    req: &Request<'_>,
    file: &mut File,
    mut progress: impl FnMut(&str, u64) -> bool,
) -> Result<Success, Failure> {
    // Nothing could be accepted without the parser, so do not contact anyone.
    if (req.doi.is_some() || req.providers.iter().any(|p| p == "first_party"))
        && let Err(reason) = check::available()
    {
        return Err(Failure {
            cancelled: false,
            try_extension: false,
            attempts: vec![reason],
        });
    }
    let engine = Engine {
        transport: http::transport(),
        inspect: &check::inspect,
        backoff: Duration::from_secs(1),
    };
    run(req, file, &mut progress, &engine)
}

type Inspect = dyn Fn(&mut File, &mut dyn FnMut() -> bool) -> Result<check::Report, Stop>;

/// The parts that tests replace.
struct Engine<'a> {
    transport: http::Transport,
    inspect: &'a Inspect,
    /// The wait before the first retry.
    backoff: Duration,
}

/// Why a step did not produce a PDF.
enum Stop {
    Cancelled,
    /// A problem on this machine, which another source would also run into.
    Local(String),
    Failed(String),
    /// A temporary failure, with the delay the server asked for.
    Retry(String, Option<Duration>),
}

fn local(action: &str, error: &io::Error) -> Stop {
    Stop::Local(format!("cannot {action} the downloaded file: {error}"))
}

fn run(
    request: &Request<'_>,
    file: &mut File,
    progress: &mut dyn FnMut(&str, u64) -> bool,
    engine: &Engine<'_>,
) -> Result<Success, Failure> {
    let mut attempts = Vec::new();
    for provider in request.providers {
        let mut job = Job {
            engine,
            request,
            provider,
            file: &mut *file,
            progress: &mut *progress,
            attempts: &mut attempts,
            tried: Vec::new(),
            host: String::new(),
            deadline: Instant::now() + PROVIDER_LIMIT,
        };
        let result = match provider.as_str() {
            "first_party" => job.first_party(),
            "scihub" => job.scihub(),
            _ => Err(Stop::Failed(
                "skipped, this provider is not supported".into(),
            )),
        };
        let (reason, last) = match result {
            Ok(()) => {
                return Ok(Success {
                    provider: provider.clone(),
                    attempts,
                });
            }
            Err(Stop::Cancelled) => {
                return Err(Failure {
                    cancelled: true,
                    try_extension: false,
                    attempts,
                });
            }
            Err(Stop::Local(reason)) => (reason, true),
            Err(Stop::Failed(reason) | Stop::Retry(reason, _)) => (reason, false),
        };
        attempts.push(format!("{provider}: {reason}"));
        if last {
            return Err(Failure {
                cancelled: false,
                try_extension: false,
                attempts,
            });
        }
    }
    Err(Failure {
        cancelled: false,
        try_extension: request.doi.is_some() && request.providers.iter().any(|p| p == "scihub"),
        attempts,
    })
}

enum Download {
    /// The file holds something that starts like a PDF, of this size.
    Pdf(u64),
    /// A web page and its address.
    Page(Url, String),
}

/// The work of one provider.
struct Job<'a> {
    engine: &'a Engine<'a>,
    request: &'a Request<'a>,
    provider: &'a str,
    file: &'a mut File,
    progress: &'a mut dyn FnMut(&str, u64) -> bool,
    attempts: &'a mut Vec<String>,
    tried: Vec<Url>,
    /// The server in use, for messages. Full addresses may contain access tokens.
    host: String,
    deadline: Instant,
}

impl Job<'_> {
    fn scihub(&mut self) -> Result<(), Stop> {
        let Some(doi) = self.request.doi else {
            return Err(Stop::Failed("skipped, there is no DOI".into()));
        };
        let Some((last, earlier)) = self.request.scihub_urls.split_last() else {
            return Err(Stop::Local("no fallback mirror is configured".into()));
        };
        for mirror in earlier {
            match self.mirror(mirror, doi) {
                Err(Stop::Failed(reason) | Stop::Retry(reason, _)) => {
                    self.attempts.push(format!("{}: {reason}", self.provider));
                }
                result => return result,
            }
        }
        self.mirror(last, doi)
    }

    /// Look up the DOI on one mirror, which gets the full time limit to itself.
    fn mirror(&mut self, origin: &str, doi: &str) -> Result<(), Stop> {
        self.deadline = Instant::now() + PROVIDER_LIMIT;
        let mut reader = Url::parse(origin)
            .ok()
            .filter(|url| url.scheme() == "https" && url.path() == "/" && url.query().is_none())
            .and_then(http::secure)
            .ok_or_else(|| Stop::Local("invalid fallback origin".into()))?;
        reader
            .path_segments_mut()
            .map_err(|_| Stop::Local("invalid fallback origin".into()))?
            .pop_if_empty()
            .extend(doi.split('/'));
        let (url, page) = match self.download(&reader)? {
            Download::Pdf(size) => return self.verify(size),
            Download::Page(url, html) => (url, html),
        };
        if self.any(html::viewer_links(&page, &url))? {
            return Ok(());
        }
        Err(self.failed("no usable PDF on the reader page"))
    }

    fn first_party(&mut self) -> Result<(), Stop> {
        if let Some(id) = self.request.arxiv {
            return self.pdf(&arxiv_address(id));
        }
        let Some(doi) = self.request.doi else {
            return Err(Stop::Failed("skipped, there is no DOI or arXiv ID".into()));
        };
        if self.any(record_links(self.request.doi_record))? {
            return Ok(());
        }
        let (url, html) = match self.download(&address("https://doi.org/", doi))? {
            Download::Pdf(size) => return self.verify(size),
            Download::Page(url, html) => (url, html),
        };
        let links = html::pdf_links(&html, &url);
        if links.is_empty() {
            return Err(self.failed("the page has no PDF link; it may require sign-in"));
        }
        if self.any(links)? {
            return Ok(());
        }
        Err(Stop::Failed("no usable PDF from the publisher".into()))
    }

    /// Try links in order until one gives a valid PDF, recording each failure.
    fn any(&mut self, links: Vec<Url>) -> Result<bool, Stop> {
        let limit = self.tried.len() + MAX_LINKS;
        for link in links {
            if self.tried.len() == limit {
                break;
            }
            if self.tried.contains(&link) {
                continue;
            }
            self.tried.push(link.clone());
            match self.pdf(&link) {
                Ok(()) => return Ok(true),
                Err(Stop::Failed(reason)) => {
                    self.attempts.push(format!("{}: {reason}", self.provider));
                }
                Err(stop) => return Err(stop),
            }
        }
        Ok(false)
    }

    /// Download and check an address that should be a PDF.
    fn pdf(&mut self, url: &Url) -> Result<(), Stop> {
        match self.download(url)? {
            Download::Pdf(size) => self.verify(size),
            Download::Page(..) => {
                Err(self.failed("a web page instead of a PDF; it may require sign-in"))
            }
        }
    }

    fn download(&mut self, url: &Url) -> Result<Download, Stop> {
        let mut attempt = 0;
        loop {
            let (reason, delay) = match self.request(url.clone()) {
                Err(Stop::Retry(reason, delay)) => (reason, delay),
                result => return result,
            };
            let delay = delay.unwrap_or(self.engine.backoff * (1 << attempt));
            attempt += 1;
            if attempt == ATTEMPTS || delay > MAX_WAIT || Instant::now() + delay >= self.deadline {
                return Err(Stop::Failed(reason));
            }
            self.wait(delay)?;
        }
    }

    /// One request, following redirects.
    fn request(&mut self, mut url: Url) -> Result<Download, Stop> {
        for _ in 0..=MAX_REDIRECTS {
            self.host = url.host_str().unwrap_or_default().to_string();
            self.tick(0)?;
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.failed("the time limit was reached"));
            }
            let events = http::start(&self.engine.transport, url.clone(), left);
            let Event::Head(head) = self.next(&events, 0)? else {
                return Err(self.failed("unexpected response"));
            };
            match head.status {
                200 => return self.receive(url, &head.content_type, &events),
                301 | 302 | 303 | 307 | 308 => {
                    url = head
                        .location
                        .and_then(|location| url.join(&location).ok())
                        .and_then(http::secure)
                        .ok_or_else(|| {
                            self.failed("redirected to an address that is not allowed")
                        })?;
                }
                status @ 401..=403 => {
                    return Err(self.failed(&format!(
                        "access denied (HTTP status {status}); it may require sign-in"
                    )));
                }
                status @ (408 | 425 | 429 | 500 | 502..=504) => {
                    return Err(self.retry(&format!("HTTP status {status}"), head.retry_after));
                }
                status => return Err(self.failed(&format!("HTTP status {status}"))),
            }
        }
        Err(self.failed("too many redirects"))
    }

    /// Replace the contents of the file with the response.
    fn receive(&mut self, url: Url, content_type: &str, events: &Events) -> Result<Download, Stop> {
        self.file
            .set_len(0)
            .and_then(|()| self.file.rewind())
            .map_err(|error| local("write", &error))?;
        let mut start = Vec::new();
        let mut size = 0;
        let mut is_pdf = false;
        while let Event::Data(chunk) = self.next(events, size)? {
            let missing = SIGNATURE_WINDOW.saturating_sub(start.len());
            start.extend_from_slice(&chunk[..chunk.len().min(missing)]);
            is_pdf = is_pdf || contains(&start, b"%PDF-");
            size += chunk.len() as u64;
            let limit = if is_pdf { MAX_PDF } else { MAX_PAGE };
            if size > limit {
                let limit = limit / (1024 * 1024);
                return Err(self.failed(&format!("the response is larger than {limit} MB")));
            }
            self.file
                .write_all(&chunk)
                .map_err(|error| local("write", &error))?;
            self.tick(size)?;
        }
        if is_pdf {
            return Ok(Download::Pdf(size));
        }
        if !matches!(content_type, "text/html" | "application/xhtml+xml") {
            return Err(self.failed("the response is neither a PDF nor a web page"));
        }
        let mut page = Vec::new();
        self.file
            .rewind()
            .and_then(|()| self.file.read_to_end(&mut page))
            .map_err(|error| local("read", &error))?;
        let page = String::from_utf8_lossy(&page).into_owned();
        Ok(Download::Page(url, page))
    }

    fn verify(&mut self, size: u64) -> Result<(), Stop> {
        // The fallback is a DOI lookup even for a preprint with a related article.
        let mut expected = *self.request;
        if self.provider == "scihub" {
            expected.arxiv = None;
        }
        let (provider, progress) = (self.provider, &mut *self.progress);
        let result = accept(self.file, size, &expected, self.engine.inspect, &mut || {
            progress(provider, size)
        });
        match result {
            Err(Stop::Failed(reason)) => Err(self.failed(&reason)),
            result => result,
        }
    }

    fn next(&mut self, events: &Events, size: u64) -> Result<Event, Stop> {
        let stalled = Instant::now() + STALL;
        loop {
            match events.recv_timeout(TICK) {
                // Checked here too, since a slow server may keep sending a little at a time.
                _ if Instant::now() >= self.deadline => {
                    return Err(self.failed("the time limit was reached"));
                }
                Ok(Ok(event)) => return Ok(event),
                Ok(Err(problem)) if problem.retry => {
                    return Err(self.retry(&problem.reason, None));
                }
                Ok(Err(problem)) => return Err(self.failed(&problem.reason)),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.failed("the request ended unexpectedly"));
                }
                Err(RecvTimeoutError::Timeout) => self.tick(size)?,
            }
            if Instant::now() >= stalled {
                return Err(self.retry("the server stopped responding", None));
            }
        }
    }

    fn wait(&mut self, delay: Duration) -> Result<(), Stop> {
        let end = Instant::now() + delay;
        loop {
            self.tick(0)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(TICK));
        }
    }

    fn tick(&mut self, size: u64) -> Result<(), Stop> {
        if (self.progress)(self.provider, size) {
            Ok(())
        } else {
            Err(Stop::Cancelled)
        }
    }

    fn failed(&self, reason: &str) -> Stop {
        Stop::Failed(format!("{}: {reason}", self.host))
    }

    fn retry(&self, reason: &str, delay: Option<Duration>) -> Stop {
        Stop::Retry(format!("{}: {reason}", self.host), delay)
    }
}

/// Check a complete file of `size` bytes that starts like a PDF, and leave it at its start.
fn accept(
    file: &mut File,
    size: u64,
    expected: &Request<'_>,
    inspect: &Inspect,
    keep_going: &mut dyn FnMut() -> bool,
) -> Result<(), Stop> {
    let mut end = Vec::new();
    file.seek(SeekFrom::Start(size.saturating_sub(END_WINDOW)))
        .and_then(|_| file.read_to_end(&mut end))
        .map_err(|error| local("read", &error))?;
    if !contains(&end, b"%%EOF") {
        return Err(Stop::Failed("the PDF is incomplete".into()));
    }
    let report = inspect(file, keep_going)?;
    check::verify(&report, expected).map_err(Stop::Failed)?;
    file.rewind().map_err(|error| local("read", &error))
}

fn contains(bytes: &[u8], text: &[u8]) -> bool {
    bytes.windows(text.len()).any(|window| window == text)
}

/// Append an identifier to a fixed address, encoding everything but its slashes.
fn address(base: &str, id: &str) -> Url {
    let mut url = Url::parse(base).expect("the base is a valid URL");
    url.path_segments_mut()
        .expect("the base has a path")
        .pop_if_empty()
        .extend(id.split('/'));
    url
}

/// arXiv's host for automated access. Old IDs are listed without their subject class.
fn arxiv_address(id: &str) -> Url {
    address("https://export.arxiv.org/pdf/", &arxiv_path(id))
}

fn arxiv_path(id: &str) -> String {
    match id.split_once('/') {
        Some((archive, number)) => {
            let archive = archive.split('.').next().unwrap_or(archive);
            format!("{archive}/{number}")
        }
        None => id.to_string(),
    }
}

/// Full-text links that the publisher registered with Crossref, with known PDFs first.
fn record_links(record: Option<&str>) -> Vec<Url> {
    let record: Value = record
        .and_then(|record| serde_json::from_str(record).ok())
        .unwrap_or_default();
    let links = record["link"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    ["application/pdf", "unspecified"]
        .iter()
        .flat_map(|kind| {
            links
                .iter()
                .filter(move |link| link["content-type"].as_str() == Some(*kind))
        })
        .filter_map(|link| Url::parse(link["URL"].as_str()?).ok())
        .filter_map(http::secure)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::check::Report;
    use super::http::{Body, Head, Problem, Transport};
    use super::*;

    const RECORD: &str = r#"{"DOI":"10.1000/x","link":[
        {"URL":"http://pub.test/x.xml","content-type":"text/xml"},
        {"URL":"http://pub.test/x","content-type":"unspecified"},
        {"URL":"http://pub.test/x.pdf","content-type":"application/pdf"},
        {"URL":"https://pub.test/x.pdf","content-type":"application/pdf"}]}"#;
    const LINK: &str = "https://pub.test/x.pdf";
    const SECOND: &str = "https://pub.test/x";
    const LANDING: &str = "https://doi.org/10.1000/x";
    const DECLARED: &str = "https://pub.test/declared.pdf";
    static MIRROR: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec!["https://unused.test".into()]);

    const PDF: &str = "application/pdf";
    const HTML: &str = "text/html";
    const GOOD: &str = "%PDF-1.7\nPages: 3\nSubject: doi:10.1000/x\n%%EOF\n";
    const OTHER: &str = "%PDF-1.7\nPages: 3\nSubject: doi:10.1000/other\n%%EOF\n";
    const LOGIN: &str = "<html><form>Sign in</form></html>";
    const PAGE: &str = r#"<meta name="citation_pdf_url" content="https://pub.test/declared.pdf">"#;
    /// Ends a body with a connection error.
    const CUT: &str = "<cut>";

    /// Address, status, content type or redirect target, and body. Each is used once, in order.
    type Canned = (&'static str, u16, &'static str, &'static str);

    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("connection reset"))
        }
    }

    struct Played {
        result: Result<Success, Failure>,
        requests: Vec<String>,
        saved: String,
    }

    impl Played {
        fn failure(&self) -> &Failure {
            self.result.as_ref().expect_err("the download succeeded")
        }

        fn success(&self) -> &Success {
            self.result.as_ref().expect("the download failed")
        }
    }

    fn replay(responses: &[Canned], log: &Arc<Mutex<Vec<String>>>) -> Transport {
        let log = Arc::clone(log);
        let queue = Mutex::new(responses.to_vec());
        Arc::new(move |url: &Url, _: Duration| {
            log.lock().unwrap().push(url.to_string());
            let mut queue = queue.lock().unwrap();
            let Some(index) = queue.iter().position(|canned| canned.0 == url.as_str()) else {
                return Err(Problem {
                    reason: "no such page".into(),
                    retry: false,
                });
            };
            let (_, status, detail, body) = queue.remove(index);
            let head = Head {
                status,
                location: (300..400).contains(&status).then(|| detail.to_string()),
                retry_after: None,
                content_type: detail.to_string(),
            };
            let body: Body = match body.strip_suffix(CUT) {
                Some(start) => Box::new(start.as_bytes().chain(Broken)),
                None => Box::new(body.as_bytes()),
            };
            Ok((head, body))
        })
    }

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

    fn play_into(
        mut file: File,
        request: &Request<'_>,
        responses: &[Canned],
        mut progress: impl FnMut(&str, u64) -> bool,
    ) -> Played {
        let log = Arc::new(Mutex::new(Vec::new()));
        let engine = Engine {
            transport: replay(responses, &log),
            inspect: &inspect,
            backoff: Duration::ZERO,
        };
        let result = run(request, &mut file, &mut progress, &engine);
        let mut saved = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut saved).unwrap();
        let requests = log.lock().unwrap().clone();
        Played {
            result,
            requests,
            saved,
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn by_doi(providers: &[String]) -> Request<'_> {
        Request {
            doi: Some("10.1000/x"),
            arxiv: None,
            doi_record: Some(RECORD),
            providers,
            scihub_urls: &MIRROR,
        }
    }

    fn play(responses: &[Canned]) -> Played {
        let providers = names(&["first_party"]);
        let file = tempfile::tempfile().unwrap();
        play_into(file, &by_doi(&providers), responses, |_, _| true)
    }

    #[test]
    fn the_first_valid_pdf_ends_the_search() {
        let played = play(&[(LINK, 200, PDF, GOOD), (LANDING, 200, HTML, PAGE)]);
        assert_eq!(played.success().provider, "first_party");
        assert!(played.success().attempts.is_empty());
        assert_eq!(played.requests, [LINK]);
        assert_eq!(played.saved, GOOD);
    }

    #[test]
    fn unusable_links_lead_to_the_article_page() {
        let played = play(&[
            (LINK, 200, HTML, LOGIN),
            (SECOND, 403, HTML, LOGIN),
            (LANDING, 302, "http://pub.test/article", ""),
            ("https://pub.test/article", 200, HTML, PAGE),
            (DECLARED, 200, PDF, GOOD),
        ]);
        let attempts = &played.success().attempts;
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].starts_with("first_party: pub.test: a web page"));
        assert!(attempts[1].contains("403"));
        assert_eq!(
            played.requests,
            [LINK, SECOND, LANDING, "https://pub.test/article", DECLARED]
        );
        // Nothing is left of the longer pages saved before.
        assert_eq!(played.saved, GOOD);
    }

    #[test]
    fn publisher_login_falls_back_by_doi_and_stops_after_a_valid_copy() {
        let providers = names(&["first_party", "scihub"]);
        let reader = "https://unused.test/10.1000/x";
        let paper = "https://files.test/paper.pdf";
        let page = "<embed id='pdf' src='//files.test/paper.pdf#view'><iframe src='/other.pdf'>";
        let responses = [
            (LINK, 200, HTML, LOGIN),
            (SECOND, 403, HTML, LOGIN),
            (LANDING, 200, HTML, LOGIN),
            (reader, 200, HTML, page),
            (paper, 200, PDF, GOOD),
        ];
        let play = |requests: &[Canned]| {
            play_into(
                tempfile::tempfile().unwrap(),
                &by_doi(&providers),
                requests,
                |_, _| true,
            )
        };
        let result = play(&responses);
        assert_eq!(result.success().provider, "scihub");
        assert_eq!(result.success().attempts.len(), 3);
        assert_eq!(result.requests, [LINK, SECOND, LANDING, reader, paper]);
        assert_eq!(result.saved, GOOD);
        let first = play(&[(LINK, 200, PDF, GOOD)]);
        assert_eq!(first.requests, [LINK]);
        assert_eq!(first.success().provider, "first_party");
        let bad = play(&[(LANDING, 200, HTML, LOGIN), (reader, 200, PDF, OTHER)]);
        assert_eq!(bad.failure().attempts.len(), 4);
        assert!(bad.failure().attempts[3].contains("different publication"));
    }

    #[test]
    fn fallback_mirrors_are_tried_in_order_until_one_has_the_paper() {
        let providers = names(&["scihub"]);
        let mirrors = names(&["https://gone.test", "https://slow.test", "https://up.test"]);
        let request = Request {
            scihub_urls: &mirrors,
            ..by_doi(&providers)
        };
        let gone = "https://gone.test/10.1000/x";
        let slow = "https://slow.test/10.1000/x";
        let up = "https://up.test/10.1000/x";
        let file = || tempfile::tempfile().unwrap();
        let responses = [
            (slow, 503, HTML, ""),
            (slow, 503, HTML, ""),
            (slow, 503, HTML, ""),
            (up, 200, PDF, GOOD),
            (up, 200, PDF, GOOD),
        ];
        let played = play_into(file(), &request, &responses, |_, _| true);
        assert_eq!(played.success().provider, "scihub");
        let attempts = &played.success().attempts;
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].starts_with("scihub: gone.test: no such page"));
        assert!(attempts[1].starts_with("scihub: slow.test: HTTP status 503"));
        assert_eq!(played.requests, [gone, slow, slow, slow, up]);
        assert_eq!(played.saved, GOOD);

        // Every mirror is reported, and a local problem stops the search.
        let failed = play_into(file(), &request, &[], |_, _| true);
        assert_eq!(failed.failure().attempts.len(), 3);
        assert!(failed.failure().try_extension);
        assert!(failed.failure().attempts[2].starts_with("scihub: up.test:"));
        let body = "%PDF-1.7\nno parser\n%%EOF";
        let local = play_into(file(), &request, &[(gone, 200, PDF, body)], |_, _| true);
        assert_eq!(local.failure().attempts.len(), 1);
        assert!(!local.failure().try_extension);
        assert_eq!(local.requests, [gone]);
    }

    #[test]
    fn the_extension_needs_every_source_to_fail_and_scihub_to_be_enabled() {
        let offer = |providers: &[&str]| {
            let providers = names(providers);
            let file = tempfile::tempfile().unwrap();
            let played = play_into(file, &by_doi(&providers), &[], |_, _| true);
            played.failure().try_extension
        };
        assert!(offer(&["first_party", "scihub"]));
        assert!(offer(&["scihub"]));
        assert!(!offer(&["first_party"]));

        let providers = names(&["first_party", "scihub"]);
        let file = tempfile::tempfile().unwrap();
        let cancelled = play_into(file, &by_doi(&providers), &[], |name, _| name != "scihub");
        assert!(cancelled.failure().cancelled);
        assert!(!cancelled.failure().try_extension);
    }

    #[test]
    fn arxiv_fallback_requires_a_doi_and_checks_the_published_record() {
        let providers = names(&["scihub"]);
        let mut request = by_doi(&providers);
        request.arxiv = Some("1706.03762v2");
        let reader = "https://unused.test/10.1000/x";
        let played = play_into(
            tempfile::tempfile().unwrap(),
            &request,
            &[(reader, 200, PDF, OTHER)],
            |_, _| true,
        );
        assert!(played.failure().attempts[0].contains("different publication"));
        assert_eq!(played.requests, [reader]);
        request.doi = None;
        let missing = play_into(tempfile::tempfile().unwrap(), &request, &[], |_, _| true);
        assert!(missing.failure().attempts[0].contains("no DOI"));
        assert!(!missing.failure().try_extension);
        assert!(missing.requests.is_empty());
    }

    #[test]
    fn arxiv_takes_precedence_and_keeps_the_version() {
        let providers = names(&["first_party"]);
        let request = Request {
            arxiv: Some("1706.03762v5"),
            ..by_doi(&providers)
        };
        let address = "https://export.arxiv.org/pdf/1706.03762v5";
        let file = || tempfile::tempfile().unwrap();
        let played = play_into(file(), &request, &[(address, 200, PDF, GOOD)], |_, _| true);
        assert_eq!(played.success().provider, "first_party");
        assert_eq!(played.requests, [address]);
        // The DOI may name the published article, which is a different document.
        let played = play_into(file(), &request, &[(LINK, 200, PDF, GOOD)], |_, _| true);
        assert_eq!(played.failure().attempts.len(), 1);
        assert_eq!(played.requests, [address]);

        assert_eq!(
            arxiv_address("math.CT/0608040v1").as_str(),
            "https://export.arxiv.org/pdf/math/0608040v1"
        );
        let request = Request {
            doi: None,
            ..by_doi(&providers)
        };
        let played = play_into(file(), &request, &[], |_, _| true);
        assert!(played.failure().attempts[0].contains("no DOI"));
        assert!(played.requests.is_empty());
    }

    #[test]
    fn invalid_files_are_rejected() {
        for (kind, body, reason) in [
            (PDF, OTHER, "different publication, 10.1000/other"),
            (PDF, "%PDF-1.7\nPages: 3\n", "incomplete"),
            (PDF, "%PDF-1.7\nPages: 0\n%%EOF", "no pages"),
            (PDF, "", "neither a PDF nor a web page"),
            ("application/zip", "PK", "neither a PDF nor a web page"),
        ] {
            let played = play(&[(LINK, 200, kind, body), (SECOND, 200, PDF, GOOD)]);
            let attempts = &played.success().attempts;
            assert!(attempts[0].contains(reason), "{attempts:?}");
            assert_eq!(played.saved, GOOD);
        }
        let large: &'static str = "x".repeat(MAX_PAGE as usize + 1).leak();
        let played = play(&[(LINK, 200, HTML, large)]);
        assert!(played.failure().attempts[0].contains("larger than 4 MB"));
    }

    #[test]
    fn redirects_are_checked_and_limited() {
        let played = play(&[
            (LINK, 302, "/moved", ""),
            ("https://pub.test/moved", 307, "http://cdn.test/y#p", ""),
            ("https://cdn.test/y", 200, PDF, GOOD),
        ]);
        assert!(played.success().attempts.is_empty());

        for target in ["https://me:pw@pub.test/", "ftp://pub.test/x", "file:///x"] {
            let played = play(&[(LINK, 302, target, ""), (SECOND, 200, PDF, GOOD)]);
            assert!(played.success().attempts[0].contains("not allowed"));
            assert_eq!(played.requests, [LINK, SECOND]);
        }

        let played = play(&[(LINK, 302, LINK, ""); 20]);
        assert!(played.failure().attempts[0].contains("too many redirects"));
        let count = played.requests.iter().filter(|url| *url == LINK).count();
        assert_eq!(count, MAX_REDIRECTS + 1);
    }

    #[test]
    fn temporary_failures_are_retried_a_few_times() {
        let cut = "%PDF-1.7\nPages: 3\na partial file that is longer than the complete one<cut>";
        let played = play(&[
            (LINK, 503, HTML, ""),
            (LINK, 200, PDF, cut),
            (LINK, 200, PDF, GOOD),
        ]);
        assert!(played.success().attempts.is_empty());
        assert_eq!(played.requests, [LINK, LINK, LINK]);
        assert_eq!(played.saved, GOOD);

        let played = play(&[(LINK, 503, HTML, ""); 5]);
        assert!(played.failure().attempts[0].contains("503"));
        let count = played.requests.iter().filter(|url| *url == LINK).count();
        assert_eq!(count, ATTEMPTS as usize);
    }

    #[test]
    fn cancellation_contacts_nobody_else() {
        let providers = names(&["first_party", "scihub"]);
        let responses = [(LINK, 200, PDF, GOOD), (LANDING, 200, HTML, PAGE)];
        let play = |progress: fn(&str, u64) -> bool| {
            let file = tempfile::tempfile().unwrap();
            play_into(file, &by_doi(&providers), &responses, progress)
        };
        let before = play(|_, _| false);
        assert!(before.failure().cancelled);
        assert!(before.requests.is_empty());
        let during = play(|_, bytes| bytes == 0);
        assert!(during.failure().cancelled);
        assert_eq!(during.requests, [LINK]);
    }

    #[test]
    fn local_problems_stop_the_search() {
        let providers = names(&["first_party", "scihub"]);
        let request = by_doi(&providers);
        let more = (SECOND, 200, PDF, GOOD);

        let read_only = tempfile::NamedTempFile::new().unwrap();
        let file = File::open(read_only.path()).unwrap();
        let played = play_into(file, &request, &[(LINK, 200, PDF, GOOD), more], |_, _| true);
        assert!(!played.failure().cancelled);
        assert_eq!(played.failure().attempts.len(), 1);
        assert!(played.failure().attempts[0].contains("cannot write"));
        assert_eq!(played.requests, [LINK]);

        let file = tempfile::tempfile().unwrap();
        let body = "%PDF-1.7\nno parser\n%%EOF";
        let played = play_into(file, &request, &[(LINK, 200, PDF, body), more], |_, _| true);
        assert_eq!(played.failure().attempts.len(), 1);
        assert!(played.failure().attempts[0].contains("not installed"));
        assert_eq!(played.requests, [LINK]);
    }

    #[test]
    fn identifiers_cannot_change_the_address() {
        assert_eq!(
            address("https://doi.org/", "10.1000/a?b#c d%2F").as_str(),
            "https://doi.org/10.1000/a%3Fb%23c%20d%252F"
        );
        assert!(record_links(Some("not JSON")).is_empty());
        assert!(record_links(Some(r#"{"link":[{"URL":5},null]}"#)).is_empty());
    }
}
