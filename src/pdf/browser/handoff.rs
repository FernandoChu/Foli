//! A one-job loopback server. Only the initial page contains the upload token.
//! The extension posts the PDF in the background without using the save dialog.
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

pub(super) struct Handoff {
    listener: TcpListener,
    pub url: Url,
    token: String,
    opened: bool,
}

pub(super) struct Upload {
    stream: TcpStream,
    prefix: Vec<u8>,
    pub length: u64,
}

impl Upload {
    pub fn body(&mut self) -> impl Read + '_ {
        self.prefix.as_slice().chain(&self.stream).take(self.length)
    }

    pub fn finish(mut self, accepted: bool) {
        let status = if accepted {
            "204 No Content"
        } else {
            "422 Unprocessable Content"
        };
        let _ = write!(
            self.stream,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
    }
}

impl Handoff {
    pub fn new() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let job = Uuid::new_v4().simple();
        let address = listener.local_addr()?;
        let url = Url::parse(&format!("http://{address}/foli/{job}")).unwrap();
        Ok(Self {
            listener,
            url,
            token: Uuid::new_v4().simple().to_string(),
            opened: false,
        })
    }

    /// Ignore preconnects and unrelated requests. Limit each header read so
    /// cancellation keeps working even if a client stalls.
    pub fn poll(&mut self, paper: &Url) -> io::Result<Option<Upload>> {
        let (mut stream, _) = match self.listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        };
        stream.set_write_timeout(Some(Duration::from_millis(200)))?;
        let mut bytes = [0; 16384];
        let Ok((headers, prefix)) = read_headers(&mut stream, &mut bytes) else {
            return Ok(None);
        };
        let host = stream.local_addr()?.to_string();
        if header(headers, "host") != Some(&host) {
            return Ok(None);
        }
        let method = headers.lines().next().unwrap_or_default();
        if !self.opened && method == format!("GET {} HTTP/1.1", self.url.path()) {
            self.opened = self.serve(&mut stream, paper).is_ok();
            return Ok(None);
        }
        if !self.opened
            || method != format!("POST {}/pdf HTTP/1.1", self.url.path())
            || header(headers, "x-foli-token") != Some(&self.token)
            || header(headers, "content-type") != Some("application/pdf")
            || headers.lines().any(|line| {
                line.split_once(':')
                    .is_some_and(|(key, _)| key.eq_ignore_ascii_case("transfer-encoding"))
            })
        {
            return Ok(None);
        }
        let Some(length) = header(headers, "content-length").and_then(|s| s.parse::<u64>().ok())
        else {
            return Ok(None);
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        Ok(Some(Upload {
            stream,
            prefix: prefix.to_vec(),
            length,
        }))
    }

    fn serve(&self, stream: &mut TcpStream, paper: &Url) -> io::Result<()> {
        let target = paper
            .as_str()
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        let body = format!(
            r#"<!doctype html><meta charset="utf-8"><title>Foli</title>
<h1>Waiting for the Foli extension</h1>
<p>If this page stays open, reload Foli 1.1 or later in your browser's extension manager, grant site access, then cancel and retry in Foli.</p>
<p>For a manual download, use <code>:browser scihub</code> instead.</p>
<a id="foli-transfer" hidden data-token="{}" href="{target}">Paper</a>"#,
            self.token
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }
}

// Keep any body bytes received in the same read as the headers.
fn read_headers<'a>(
    stream: &mut TcpStream,
    bytes: &'a mut [u8],
) -> io::Result<(&'a str, &'a [u8])> {
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut length = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || length == bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stream.set_read_timeout(Some(left))?;
        let n = stream.read(&mut bytes[length..])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let start = length.saturating_sub(3);
        length += n;
        if let Some(pos) = bytes[start..length]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
        {
            let end = start + pos;
            let headers =
                std::str::from_utf8(&bytes[..end]).map_err(|_| io::ErrorKind::InvalidData)?;
            return Ok((headers, &bytes[end + 4..length]));
        }
    }
}

fn header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    let mut values = headers.lines().skip(1).filter_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    });
    let value = values.next()?;
    values.next().is_none().then_some(value)
}
