//! HTTPS for addresses taken from untrusted records and pages. Requests run on their own thread, so
//! the caller can cancel or give up while a server stalls.

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// arXiv asks for three seconds between requests.
const ARXIV_INTERVAL: Duration = Duration::from_secs(3);
const CHUNK: usize = 64 * 1024;
/// DOI.org treats a request for other types as a metadata query instead of showing the article.
const ACCEPT: &str = "text/html,application/xhtml+xml,*/*;q=0.8";

pub(super) struct Head {
    pub status: u16,
    pub location: Option<String>,
    pub retry_after: Option<Duration>,
    /// Lowercase, without parameters.
    pub content_type: String,
}

pub(super) struct Problem {
    pub reason: String,
    pub retry: bool,
}

pub(super) enum Event {
    Head(Head),
    Data(Vec<u8>),
    End,
}

pub(super) type Body = Box<dyn Read + Send>;
pub(super) type Events = Receiver<Result<Event, Problem>>;

/// Send one request, without following redirects, that may take at most the given time.
pub(super) type Transport =
    Arc<dyn Fn(&Url, Duration) -> Result<(Head, Body), Problem> + Send + Sync>;

pub(super) fn transport() -> Transport {
    Arc::new(send)
}

/// Dropping the receiver abandons the request. Its thread ends at the next chunk or timeout.
pub(super) fn start(transport: &Transport, url: Url, limit: Duration) -> Events {
    let (sender, receiver) = sync_channel(4);
    let transport = Arc::clone(transport);
    thread::spawn(move || {
        let mut body = match transport(&url, limit) {
            Ok((head, body)) => {
                if sender.send(Ok(Event::Head(head))).is_err() {
                    return;
                }
                body
            }
            Err(problem) => {
                let _ = sender.send(Err(problem));
                return;
            }
        };
        let mut buffer = vec![0; CHUNK];
        loop {
            let event = match body.read(&mut buffer) {
                Ok(0) => Ok(Event::End),
                Ok(count) => Ok(Event::Data(buffer[..count].to_vec())),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => Err(Problem {
                    reason: error.to_string(),
                    retry: true,
                }),
            };
            let more = matches!(event, Ok(Event::Data(_)));
            if sender.send(event).is_err() || !more {
                return;
            }
        }
    });
    receiver
}

/// Upgrade `http` and refuse other schemes and embedded credentials.
pub(super) fn secure(mut url: Url) -> Option<Url> {
    if url.scheme() == "http" {
        url.set_scheme("https").ok()?;
    }
    url.set_fragment(None);
    let allowed = url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none();
    allowed.then_some(url)
}

/// No cookies, credentials or referrer are ever sent.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .https_only(true)
            // The caller checks each redirect before following it.
            .redirects(0)
            .timeout_connect(CONNECT_TIMEOUT)
            .resolver(resolve)
            .user_agent(concat!("foli/", env!("CARGO_PKG_VERSION")))
            .build()
    })
}

fn send(url: &Url, limit: Duration) -> Result<(Head, Body), Problem> {
    pace(url.host_str().unwrap_or_default());
    let response = match agent()
        .get(url.as_str())
        .set("Accept", ACCEPT)
        .timeout(limit)
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => {
            // The full message repeats the URL, which may contain an access token.
            let reason = match std::error::Error::source(&error) {
                Some(source) => format!("{}: {source}", error.kind()),
                None => error.kind().to_string(),
            };
            let retry = !matches!(
                error.kind(),
                ureq::ErrorKind::InvalidUrl
                    | ureq::ErrorKind::UnknownScheme
                    | ureq::ErrorKind::InsecureRequestHttpsOnly
            );
            return Err(Problem { reason, retry });
        }
    };
    let head = Head {
        status: response.status(),
        location: response.header("Location").map(str::to_string),
        retry_after: response
            .header("Retry-After")
            .and_then(|value| value.trim().parse().ok())
            .map(Duration::from_secs),
        content_type: response
            .header("Content-Type")
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
    };
    let body: Body = response.into_reader();
    Ok((head, body))
}

fn pace(host: &str) {
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);
    if host != "arxiv.org" && !host.ends_with(".arxiv.org") {
        return;
    }
    let slot = {
        let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let slot = next.map_or(now, |next| next.max(now));
        *next = Some(slot + ARXIV_INTERVAL);
        slot
    };
    thread::sleep(slot.saturating_duration_since(Instant::now()));
}

/// ureq connects only to the addresses returned here, so a name cannot lead to the local network,
/// even if it resolves differently the next time.
fn resolve(address: &str) -> io::Result<Vec<SocketAddr>> {
    let public: Vec<SocketAddr> = address
        .to_socket_addrs()?
        .filter(|address| is_public(address.ip()))
        .collect();
    if public.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a public Internet address",
        ));
    }
    Ok(public)
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a >= 224 // multicast and reserved
                || ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b))) // benchmarks
        }
        IpAddr::V6(ip) => {
            let parts = ip.segments();
            let embedded = |high: u16, low: u16| {
                let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
                is_public(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
            };
            match parts {
                // IPv4-mapped, and NAT64 as used on IPv6-only networks.
                [0, 0, 0, 0, 0, 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
                    embedded(high, low)
                }
                [0x2002, ..] => false,                            // 6to4
                [0x2001, second, ..] if second < 0x200 => false,  // Teredo and other protocols
                [0x2001, 0xdb8, ..] => false,                     // documentation
                [0x3fff, second, ..] if second < 0x1000 => false, // documentation
                [first, ..] => first & 0xe000 == 0x2000,          // global unicast
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_allowed() {
        for address in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "64:ff9b::10.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "1.1.1.1",
            "100.128.0.1",
            "172.32.0.1",
            "::ffff:1.1.1.1",
            "64:ff9b::1.1.1.1",
            "2606:4700::1111",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
        // Literal addresses, so this does not use DNS.
        assert!(resolve("127.0.0.1:443").is_err());
        assert!(resolve("[::1]:443").is_err());
        assert_eq!(resolve("1.1.1.1:443").unwrap().len(), 1);
    }

    #[test]
    fn addresses_must_be_https_without_credentials() {
        let check = |url: &str| secure(Url::parse(url).unwrap()).map(String::from);
        assert_eq!(
            check("http://a.test/x?y#page=2").as_deref(),
            Some("https://a.test/x?y")
        );
        for bad in [
            "ftp://a.test/x",
            "file:///etc/passwd",
            "data:,x",
            "https://user@a.test/",
            "https://user:secret@a.test/",
        ] {
            assert_eq!(check(bad), None, "{bad}");
        }
    }
}
