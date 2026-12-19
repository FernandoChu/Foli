//! HTTPS requests with time and size limits, spacing between requests and bounded retries.

use std::io::Read;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{Error, Kind, Result};

const ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For one attempt, including redirects and reading the body.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Give up rather than block for longer than this between attempts.
const MAX_WAIT: Duration = Duration::from_secs(20);
/// Measured after decompression.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

pub(super) struct Provider {
    pub name: &'static str,
    /// The minimum time from the end of one request to the start of the next.
    interval: Duration,
    /// Held during a request, so each provider sees one connection at a time from this process.
    last: Mutex<Option<Instant>>,
}

impl Provider {
    pub const fn new(name: &'static str, interval: Duration) -> Self {
        Self {
            name,
            interval,
            last: Mutex::new(None),
        }
    }

    /// `None` means the provider does not know the identifier.
    pub fn get(&self, url: &str, accept: &str) -> Result<Option<String>> {
        retry(self.name, thread::sleep, || {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(last) = *last {
                thread::sleep(self.interval.saturating_sub(last.elapsed()));
            }
            let outcome = request(url, accept);
            *last = Some(Instant::now());
            outcome
        })
    }
}

enum Outcome {
    Body(String),
    Missing,
    /// A temporary problem, with the delay the provider asked for.
    Retry(String, Option<Duration>),
    Failed(String),
}

fn retry(
    name: &str,
    sleep: impl Fn(Duration),
    mut request: impl FnMut() -> Outcome,
) -> Result<Option<String>> {
    let mut attempt = 1;
    loop {
        let (reason, delay) = match request() {
            Outcome::Body(body) => return Ok(Some(body)),
            Outcome::Missing => return Ok(None),
            Outcome::Failed(reason) => {
                return Err(Error::new(
                    Kind::Failure,
                    "provider_error",
                    format!("{name}: {reason}"),
                ));
            }
            Outcome::Retry(reason, delay) => (reason, delay),
        };
        let delay = delay.unwrap_or(Duration::from_secs(1 << (attempt - 1)));
        if attempt == ATTEMPTS || delay > MAX_WAIT {
            return Err(Error::new(
                Kind::Failure,
                "provider_unavailable",
                format!("{name} is unavailable: {reason}"),
            )
            .retryable(true));
        }
        sleep(delay);
        attempt += 1;
    }
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .https_only(true)
            .redirects(5)
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .user_agent(concat!("foli/", env!("CARGO_PKG_VERSION")))
            .build()
    })
}

fn request(url: &str, accept: &str) -> Outcome {
    let response = match agent().get(url).set("Accept", accept).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let delay = response
                .header("Retry-After")
                .and_then(|value| value.trim().parse().ok())
                .map(Duration::from_secs);
            return status_outcome(status, delay);
        }
        Err(ureq::Error::Transport(error)) => {
            let reason = error.to_string();
            return match error.kind() {
                ureq::ErrorKind::InvalidUrl
                | ureq::ErrorKind::UnknownScheme
                | ureq::ErrorKind::InsecureRequestHttpsOnly
                | ureq::ErrorKind::TooManyRedirects => Outcome::Failed(reason),
                _ => Outcome::Retry(reason, None),
            };
        }
    };
    read(response.into_reader(), MAX_BYTES)
}

fn status_outcome(status: u16, delay: Option<Duration>) -> Outcome {
    let reason = format!("HTTP status {status}");
    match status {
        // 406: the DOI exists but its registration agency has no CSL-JSON.
        404 | 406 | 410 => Outcome::Missing,
        408 | 425 | 429 | 500 | 502 | 503 | 504 => Outcome::Retry(reason, delay),
        _ => Outcome::Failed(reason),
    }
}

fn read(reader: impl Read, limit: u64) -> Outcome {
    let mut body = Vec::new();
    match reader.take(limit + 1).read_to_end(&mut body) {
        Err(error) => Outcome::Retry(error.to_string(), None),
        Ok(_) if body.len() as u64 > limit => Outcome::Failed("the response is too large".into()),
        Ok(_) => match String::from_utf8(body) {
            Ok(body) => Outcome::Body(body),
            Err(_) => Outcome::Failed("the response is not UTF-8".into()),
        },
    }
}

/// Encode everything except unreserved characters and `/`.
pub(super) fn encode(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn run(outcomes: Vec<Outcome>) -> (Result<Option<String>>, Vec<u64>) {
        let delays = RefCell::new(Vec::new());
        let mut outcomes = outcomes.into_iter();
        let result = retry(
            "test",
            |delay| delays.borrow_mut().push(delay.as_secs()),
            || outcomes.next().expect("too many requests"),
        );
        (result, delays.into_inner())
    }

    #[test]
    fn temporary_failures_are_retried_a_few_times() {
        let busy = || status_outcome(503, None);
        let (result, delays) = run(vec![busy(), busy(), Outcome::Body("x".into())]);
        assert_eq!(result.unwrap().as_deref(), Some("x"));
        assert_eq!(delays, [1, 2]);

        let (result, delays) = run(vec![busy(), busy(), busy()]);
        let error = result.unwrap_err();
        assert_eq!(
            (error.code, error.retryable),
            ("provider_unavailable", true)
        );
        assert_eq!(delays.len(), 2);
    }

    #[test]
    fn the_requested_delay_is_respected_or_reported() {
        let limited = |seconds| status_outcome(429, Some(Duration::from_secs(seconds)));
        let (result, delays) = run(vec![limited(7), Outcome::Missing]);
        assert_eq!(result.unwrap(), None);
        assert_eq!(delays, [7]);
        let (result, delays) = run(vec![limited(3600)]);
        assert!(result.unwrap_err().retryable);
        assert!(delays.is_empty());
    }

    #[test]
    fn permanent_failures_are_not_retried() {
        let (result, _) = run(vec![status_outcome(400, None)]);
        let error = result.unwrap_err();
        assert_eq!((error.code, error.retryable), ("provider_error", false));
        assert_eq!(run(vec![status_outcome(404, None)]).0.unwrap(), None);
    }

    #[test]
    fn responses_are_limited_and_must_be_utf8() {
        assert!(matches!(read(&b"abc"[..], 3), Outcome::Body(_)));
        assert!(matches!(read(&b"abcd"[..], 3), Outcome::Failed(_)));
        assert!(matches!(read(&b"\xff"[..], 3), Outcome::Failed(_)));
    }

    #[test]
    fn identifiers_cannot_change_the_url() {
        assert_eq!(
            encode("10.1000/a?b#c&d e%é(1)"),
            "10.1000/a%3Fb%23c%26d%20e%25%C3%A9%281%29"
        );
    }
}
