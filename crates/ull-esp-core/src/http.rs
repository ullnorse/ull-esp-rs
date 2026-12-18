//! Minimal HTTP/1.1 request/response head parsing, content negotiation, and
//! static-asset response helpers for small device clients and servers.

use core::fmt::{self, Write as _};
use core::net::Ipv4Addr;
use core::str;

/// Standard `400 Bad Request` empty response with `Connection: close`.
pub const BAD_REQUEST: &str =
    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Standard `403 Forbidden` empty response with `Connection: close`.
pub const FORBIDDEN: &str =
    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Standard `404 Not Found` empty response with `Connection: close`.
pub const NOT_FOUND: &str =
    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Standard `503 Service Unavailable` empty response with `Connection: close`.
pub const SERVICE_UNAVAILABLE: &str =
    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HttpError {
    /// The start line or a header line is malformed, or the head is not UTF-8.
    Malformed,
    /// `Content-Length` is present but not a decimal number.
    InvalidContentLength,
}

/// A parsed response head. Header lookups borrow from the receive buffer.
#[derive(Copy, Clone, Debug)]
pub struct ResponseHead<'a> {
    pub status: u16,
    /// Offset of the first body byte in the buffer that was parsed.
    pub header_end: usize,
    headers: &'a str,
}

impl<'a> ResponseHead<'a> {
    /// Returns the trimmed value of the first header named `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.headers(name).next()
    }

    /// Iterates over the trimmed values of every header named `name` (case-insensitive).
    pub fn headers<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'a str> + 'b {
        iter_headers(self.headers, name)
    }

    pub fn content_length(&self) -> Result<Option<usize>, HttpError> {
        self.header("content-length")
            .map(|value| value.parse().map_err(|_| HttpError::InvalidContentLength))
            .transpose()
    }

    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Parses the head at the start of `response`.
///
/// Returns `Ok(None)` while the blank line ending the head has not arrived yet,
/// so callers can keep reading into the same buffer.
pub fn parse_response_head(response: &[u8]) -> Result<Option<ResponseHead<'_>>, HttpError> {
    let Some(header_end) = find_header_end(response) else {
        return Ok(None);
    };

    let head = str::from_utf8(&response[..header_end]).map_err(|_| HttpError::Malformed)?;
    let (status_line, headers) = head.split_once("\r\n").ok_or(HttpError::Malformed)?;
    let status = parse_status_line(status_line)?;

    if !all_header_lines_valid(headers) {
        return Err(HttpError::Malformed);
    }

    Ok(Some(ResponseHead {
        status,
        header_end,
        headers,
    }))
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn all_header_lines_valid(headers: &str) -> bool {
    headers
        .split("\r\n")
        .filter(|line| !line.is_empty())
        .all(|line| {
            line.split_once(':')
                .is_some_and(|(name, _)| !name.trim_ascii().is_empty())
        })
}

fn parse_status_line(line: &str) -> Result<u16, HttpError> {
    let mut parts = line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/") {
        return Err(HttpError::Malformed);
    }

    let code = parts.next().ok_or(HttpError::Malformed)?;
    if code.len() != 3 {
        return Err(HttpError::Malformed);
    }
    code.parse().map_err(|_| HttpError::Malformed)
}

/// A parsed request head, for the device's own small servers.
#[derive(Copy, Clone, Debug)]
pub struct RequestHead<'a> {
    pub method: &'a str,
    /// The request target without the query string.
    pub path: &'a str,
    /// The query string after the first `?` in the request target, if present.
    pub query: Option<&'a str>,
    /// Offset of the first body byte in the buffer that was parsed.
    pub header_end: usize,
    headers: &'a str,
}

impl<'a> RequestHead<'a> {
    /// Returns the trimmed value of the first header named `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.headers(name).next()
    }

    /// Iterates over the trimmed values of every header named `name` (case-insensitive).
    pub fn headers<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'a str> + 'b {
        iter_headers(self.headers, name)
    }

    pub fn content_length(&self) -> Result<usize, HttpError> {
        self.header("content-length").map_or(Ok(0), |value| {
            value.parse().map_err(|_| HttpError::InvalidContentLength)
        })
    }

    /// Returns whether the client accepts `gzip` content coding per RFC 9110
    /// §12.5.3, inspecting every `Accept-Encoding` header field and honouring
    /// `q=0` / `q=0.000` exclusions.
    #[must_use]
    pub fn accepts_gzip(&self) -> bool {
        let mut accepted = false;
        for value in self.headers("accept-encoding") {
            for item in value.split(',') {
                let mut parts = item.split(';');
                let Some(coding) = parts.next() else {
                    continue;
                };
                if coding.trim_ascii().eq_ignore_ascii_case("gzip") {
                    if parts.any(q_is_zero) {
                        return false;
                    }
                    accepted = true;
                }
            }
        }
        accepted
    }
}

fn q_is_zero(param: &str) -> bool {
    let param = param.trim_ascii();
    let Some(rest) = param
        .strip_prefix("q=")
        .or_else(|| param.strip_prefix("Q="))
    else {
        return false;
    };
    match rest.strip_prefix('0') {
        Some("") => true,
        Some(frac) => match frac.strip_prefix('.') {
            Some(zeros) => zeros.len() <= 3 && zeros.bytes().all(|b| b == b'0'),
            None => false,
        },
        None => false,
    }
}

/// Parses the request head at the start of `request`; `Ok(None)` until the
/// blank line ending the head has arrived.
pub fn parse_request_head(request: &[u8]) -> Result<Option<RequestHead<'_>>, HttpError> {
    let Some(header_end) = find_header_end(request) else {
        return Ok(None);
    };
    let head = str::from_utf8(&request[..header_end]).map_err(|_| HttpError::Malformed)?;
    let (request_line, headers) = head.split_once("\r\n").ok_or(HttpError::Malformed)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpError::Malformed);
    };
    if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/1.") {
        return Err(HttpError::Malformed);
    }
    if !all_header_lines_valid(headers) {
        return Err(HttpError::Malformed);
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    Ok(Some(RequestHead {
        method,
        path,
        query,
        header_end,
        headers,
    }))
}

fn iter_headers<'a, 'b>(
    headers: &'a str,
    name: &'b str,
) -> impl Iterator<Item = &'a str> + use<'a, 'b> {
    headers.split("\r\n").filter_map(move |line| {
        let (key, value) = line.split_once(':')?;
        key.trim_ascii()
            .eq_ignore_ascii_case(name)
            .then_some(value.trim_ascii())
    })
}

/// Reusable `HTTP/1.1 200 OK` response header builder for static assets.
///
/// Formats via [`fmt::Display`] or writes directly into a stack byte buffer
/// with [`Self::encode`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AssetHeaders<'a> {
    pub content_type: &'a str,
    pub content_length: usize,
    pub gzip: bool,
    pub vary_accept_encoding: bool,
    pub cache_control: Option<&'a str>,
}

impl<'a> AssetHeaders<'a> {
    #[must_use]
    pub const fn new(content_type: &'a str, content_length: usize) -> Self {
        Self {
            content_type,
            content_length,
            gzip: false,
            vary_accept_encoding: false,
            cache_control: None,
        }
    }

    /// Sets `Content-Encoding: gzip` when `gzip` is `true`.
    #[must_use]
    pub const fn with_gzip(mut self, gzip: bool) -> Self {
        self.gzip = gzip;
        self
    }

    /// Sets `Vary: Accept-Encoding` when `vary` is `true`.
    #[must_use]
    pub const fn with_vary_accept_encoding(mut self, vary: bool) -> Self {
        self.vary_accept_encoding = vary;
        self
    }

    /// Marks the asset as content-negotiated for `gzip`: emits
    /// `Vary: Accept-Encoding` unconditionally and `Content-Encoding: gzip`
    /// when `gzip` is `true`.
    #[must_use]
    pub const fn with_negotiated_gzip(mut self, gzip: bool) -> Self {
        self.gzip = gzip;
        self.vary_accept_encoding = true;
        self
    }

    /// Sets the `Cache-Control` directive (e.g. `"no-store"` or
    /// `"public, max-age=3600"`).
    #[must_use]
    pub const fn with_cache_control(mut self, cache_control: &'a str) -> Self {
        self.cache_control = Some(cache_control);
        self
    }

    /// Writes the formatted HTTP response head into `out`, returning the
    /// written prefix slice or `None` if `out` is too small.
    pub fn encode<'b>(&self, out: &'b mut [u8]) -> Option<&'b [u8]> {
        let mut writer = SliceWriter { out, pos: 0 };
        write!(writer, "{self}").ok()?;
        let len = writer.pos;
        Some(&out[..len])
    }
}

impl fmt::Display for AssetHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\n",
            self.content_type
        )?;
        if self.gzip {
            f.write_str("Content-Encoding: gzip\r\n")?;
        }
        if self.vary_accept_encoding {
            f.write_str("Vary: Accept-Encoding\r\n")?;
        }
        write!(f, "Content-Length: {}\r\n", self.content_length)?;
        if let Some(cache_control) = self.cache_control {
            write!(f, "Cache-Control: {cache_control}\r\n")?;
        }
        f.write_str("Connection: close\r\n\r\n")
    }
}

/// Static asset descriptor pairing an uncompressed body with an optional
/// pre-compressed `gzip` representation and `Cache-Control` policy.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StaticAsset<'a> {
    pub content_type: &'a str,
    pub plain: &'a [u8],
    pub gzipped: Option<&'a [u8]>,
    pub cache_control: Option<&'a str>,
}

impl<'a> StaticAsset<'a> {
    #[must_use]
    pub const fn new(content_type: &'a str, plain: &'a [u8]) -> Self {
        Self {
            content_type,
            plain,
            gzipped: None,
            cache_control: None,
        }
    }

    #[must_use]
    pub const fn with_gzip(mut self, gzipped: &'a [u8]) -> Self {
        self.gzipped = Some(gzipped);
        self
    }

    #[must_use]
    pub const fn with_cache_control(mut self, cache_control: &'a str) -> Self {
        self.cache_control = Some(cache_control);
        self
    }

    /// Selects the body and matching [`AssetHeaders`] for `request`.
    #[must_use]
    pub fn respond(&self, request: &RequestHead<'_>) -> (AssetHeaders<'a>, &'a [u8]) {
        self.respond_gzip(request.accepts_gzip())
    }

    /// Selects the body and matching [`AssetHeaders`] given whether the client
    /// accepts `gzip`.
    #[must_use]
    pub const fn respond_gzip(&self, accepts_gzip: bool) -> (AssetHeaders<'a>, &'a [u8]) {
        let (body, gzip, vary) = match self.gzipped {
            Some(gz) if accepts_gzip => (gz, true, true),
            Some(_) => (self.plain, false, true),
            None => (self.plain, false, false),
        };
        let mut headers = AssetHeaders::new(self.content_type, body.len())
            .with_gzip(gzip)
            .with_vary_accept_encoding(vary);
        headers.cache_control = self.cache_control;
        (headers, body)
    }
}

struct SliceWriter<'a> {
    out: &'a mut [u8],
    pos: usize,
}

impl fmt::Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let end = self.pos.checked_add(bytes.len()).ok_or(fmt::Error)?;
        let dst = self.out.get_mut(self.pos..end).ok_or(fmt::Error)?;
        dst.copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }
}

/// A plain-HTTP base URL with a literal IPv4 host, like `http://192.168.1.5:3000`.
/// Devices here have no DNS client, so host names are rejected.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BaseUrl<'a> {
    /// `host[:port]`, for the `Host` header.
    pub authority: &'a str,
    pub ip: Ipv4Addr,
    pub port: u16,
}

impl<'a> BaseUrl<'a> {
    #[must_use]
    pub fn parse(url: &'a str) -> Option<Self> {
        let authority = url.strip_prefix("http://")?;
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        if authority.is_empty() || authority.contains('/') {
            return None;
        }

        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (authority, 80),
        };

        Some(Self {
            authority,
            ip: host.parse().ok()?,
            port,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_base_urls() {
        assert_eq!(
            BaseUrl::parse("http://192.168.100.11:3000/"),
            Some(BaseUrl {
                authority: "192.168.100.11:3000",
                ip: Ipv4Addr::new(192, 168, 100, 11),
                port: 3000,
            })
        );
        assert_eq!(
            BaseUrl::parse("http://10.0.0.1").map(|url| url.port),
            Some(80)
        );
        for bad in [
            "https://10.0.0.1",
            "http://",
            "http://10.0.0.1/api",
            "http://fleet.local:3000",
            "http://10.0.0.1:99999",
            "10.0.0.1:3000",
        ] {
            assert_eq!(BaseUrl::parse(bad), None, "{bad}");
        }
    }

    const RESPONSE: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\nX-Thing:  value \r\n\r\nbody";

    #[test]
    fn parses_request_heads_and_queries() {
        let request =
            b"POST /save?x=1&y=2 HTTP/1.1\r\nHost: 192.168.4.1\r\nContent-Length: 5\r\n\r\nssid=";
        let head = parse_request_head(request).unwrap().unwrap();
        assert_eq!(
            (head.method, head.path, head.query),
            ("POST", "/save", Some("x=1&y=2"))
        );
        assert_eq!(head.content_length(), Ok(5));
        assert_eq!(&request[head.header_end..], b"ssid=");

        let empty_query = parse_request_head(b"GET /set? HTTP/1.1\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!((empty_query.path, empty_query.query), ("/set", Some("")));

        let question_in_query = parse_request_head(b"GET /page?next=/a?b=1 HTTP/1.1\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!(
            (question_in_query.path, question_in_query.query),
            ("/page", Some("next=/a?b=1"))
        );

        assert!(parse_request_head(b"GET / HTTP/1.1\r\n").unwrap().is_none());
        let plain = parse_request_head(b"GET / HTTP/1.1\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!((plain.path, plain.query), ("/", None));
        assert_eq!(plain.content_length(), Ok(0));

        for malformed in [
            &b"GET /\r\n\r\n"[..],
            b"GET / HTTP/2.0\r\n\r\n",
            b"GET  HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nMissingColon\r\n\r\n",
            b"GET / HTTP/1.1\r\n: empty-name\r\n\r\n",
            b"\x16\x03\x01\r\n\r\n",
        ] {
            assert_eq!(
                parse_request_head(malformed).map(|h| h.map(|h| h.path)),
                Err(HttpError::Malformed),
                "{malformed:?}"
            );
        }
    }

    #[test]
    fn iterates_multiple_headers_case_insensitively() {
        let raw = b"GET /ws HTTP/1.1\r\n\
            Host: 192.168.4.1\r\n\
            Accept-Encoding: deflate\r\n\
            Connection: keep-alive\r\n\
            accept-encoding:  gzip, br \r\n\
            CONNECTION: Upgrade\r\n\r\n";
        let head = parse_request_head(raw).unwrap().unwrap();
        assert_eq!(head.header("accept-encoding"), Some("deflate"));
        let encodings: Vec<&str> = head.headers("ACCEPT-ENCODING").collect();
        assert_eq!(encodings, ["deflate", "gzip, br"]);
        let connections: Vec<&str> = head.headers("connection").collect();
        assert_eq!(connections, ["keep-alive", "Upgrade"]);
        assert_eq!(head.headers("x-missing").count(), 0);
    }

    #[test]
    fn negotiates_accept_encoding_gzip_per_rfc_9110() {
        let check = |headers: &str| {
            let raw = format!("GET / HTTP/1.1\r\n{headers}\r\n");
            parse_request_head(raw.as_bytes())
                .unwrap()
                .unwrap()
                .accepts_gzip()
        };

        assert!(!check(""));
        assert!(check("Accept-Encoding: gzip\r\n"));
        assert!(check("Accept-Encoding: br, GZIP, deflate\r\n"));
        assert!(check("Accept-Encoding: deflate, gzip;q=0.8\r\n"));
        assert!(check("Accept-Encoding: gzip;q=1.000\r\n"));
        assert!(check("Accept-Encoding: gzip;foo=bar;q=0.05\r\n"));
        assert!(check(
            "Accept-Encoding: deflate\r\nAccept-Encoding: br, gzip;q=0.5\r\n"
        ));

        assert!(!check("Accept-Encoding: gzip;q=0\r\n"));
        assert!(!check("Accept-Encoding: gzip; q=0.0\r\n"));
        assert!(!check("Accept-Encoding: gzip; q=0.00\r\n"));
        assert!(!check("Accept-Encoding: gzip; q=0.000\r\n"));
        assert!(!check("Accept-Encoding: gzip; Q=0\r\n"));
        assert!(!check("Accept-Encoding: br, deflate\r\n"));
        assert!(!check("Accept-Encoding: x-gzip\r\n"));
        assert!(!check(
            "Accept-Encoding: gzip\r\nAccept-Encoding: gzip;q=0\r\n"
        ));
    }

    #[test]
    fn status_response_constants_parse_cleanly() {
        for (constant, expected) in [
            (BAD_REQUEST, 400),
            (FORBIDDEN, 403),
            (NOT_FOUND, 404),
            (SERVICE_UNAVAILABLE, 503),
        ] {
            let head = parse_response_head(constant.as_bytes()).unwrap().unwrap();
            assert_eq!(head.status, expected);
            assert_eq!(head.content_length(), Ok(Some(0)));
            assert_eq!(head.header("connection"), Some("close"));
            assert_eq!(head.header_end, constant.len());
        }
    }

    #[test]
    fn builds_static_asset_headers_and_selects_gzip_representation() {
        const PLAIN: &[u8] = b"<!doctype html><title>ull</title>";
        const GZIPPED: &[u8] = &[0x1f, 0x8b, 0x08, 0x00, 0xaa, 0xbb];
        let asset = StaticAsset::new("text/html; charset=utf-8", PLAIN)
            .with_gzip(GZIPPED)
            .with_cache_control("no-store");

        let req_gz = parse_request_head(b"GET / HTTP/1.1\r\nAccept-Encoding: br, gzip\r\n\r\n")
            .unwrap()
            .unwrap();
        let (headers_gz, body_gz) = asset.respond(&req_gz);
        assert_eq!(body_gz, GZIPPED);
        let mut buf = [0u8; 256];
        let wire_gz = headers_gz.encode(&mut buf).unwrap();
        assert_eq!(
            wire_gz,
            b"HTTP/1.1 200 OK\r\n\
              Content-Type: text/html; charset=utf-8\r\n\
              Content-Encoding: gzip\r\n\
              Vary: Accept-Encoding\r\n\
              Content-Length: 6\r\n\
              Cache-Control: no-store\r\n\
              Connection: close\r\n\r\n"
        );
        let parsed = parse_response_head(wire_gz).unwrap().unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.header("content-encoding"), Some("gzip"));
        assert_eq!(parsed.header("vary"), Some("Accept-Encoding"));
        assert_eq!(parsed.header("cache-control"), Some("no-store"));
        assert_eq!(parsed.content_length(), Ok(Some(GZIPPED.len())));

        let req_plain = parse_request_head(b"GET / HTTP/1.1\r\n\r\n")
            .unwrap()
            .unwrap();
        let (headers_plain, body_plain) = asset.respond(&req_plain);
        assert_eq!(body_plain, PLAIN);
        assert_eq!(
            headers_plain.to_string(),
            format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/html; charset=utf-8\r\n\
                 Vary: Accept-Encoding\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\r\n",
                PLAIN.len()
            )
        );

        // Non-negotiated asset omits Content-Encoding and Vary, and too-small encode buffer returns None.
        let jpeg = StaticAsset::new("image/jpeg", &[0xff, 0xd8, 0xff, 0xd9]);
        let (jpeg_headers, _) = jpeg.respond(&req_gz);
        assert!(!jpeg_headers.gzip);
        assert!(!jpeg_headers.vary_accept_encoding);
        assert!(jpeg_headers.encode(&mut [0u8; 16]).is_none());
    }

    #[test]
    fn incomplete_head_returns_none() {
        assert_eq!(
            parse_response_head(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n")
                .unwrap()
                .map(|head| head.status),
            None
        );
    }

    #[test]
    fn parses_status_headers_and_body_offset() {
        let head = parse_response_head(RESPONSE).unwrap().unwrap();
        assert_eq!(head.status, 200);
        assert!(head.is_success());
        assert_eq!(&RESPONSE[head.header_end..], b"body");
        assert_eq!(head.content_length(), Ok(Some(12)));
        assert_eq!(head.header("x-thing"), Some("value"));
        assert_eq!(head.headers("X-THING").collect::<Vec<_>>(), ["value"]);
        assert_eq!(head.header("missing"), None);
    }

    #[test]
    fn status_without_reason_phrase_parses() {
        let head = parse_response_head(b"HTTP/1.1 204\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!(head.status, 204);
        assert_eq!(head.content_length(), Ok(None));
    }

    #[test]
    fn rejects_malformed_heads() {
        for response in [
            &b"garbage\r\n\r\n"[..],
            b"HTTP/1.1 2000 OK\r\n\r\n",
            b"HTTP/1.1 abc OK\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nno colon here\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n: empty\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nBad: \xff\r\n\r\n",
        ] {
            assert_eq!(
                parse_response_head(response).map(|head| head.map(|head| head.status)),
                Err(HttpError::Malformed),
                "{response:?}"
            );
        }
    }

    #[test]
    fn rejects_non_numeric_content_length() {
        let head = parse_response_head(b"HTTP/1.1 200 OK\r\nContent-Length: ten\r\n\r\n")
            .unwrap()
            .unwrap();
        assert_eq!(head.content_length(), Err(HttpError::InvalidContentLength));
    }
}
