//! Asynchronous HTTP execution adapter.
//!
//! This module validates editable [`Request`] values at the I/O boundary, maps
//! them to Reqwest, and streams response chunks into the internal
//! `ResponseBodyCollector`. Cancellation and the whole-transfer timeout race
//! the request future, so neither connection setup nor a slow response can keep
//! the operation alive indefinitely.
//!
//! The caller must drive these async functions on a Tokio runtime away from the
//! GPUI UI thread. HTTP error status codes are valid responses; [`RequestError`]
//! represents validation, cancellation, timeout, local-file, or transport
//! failures instead.

use std::{
    borrow::Cow,
    future::Future,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use reqwest::{
    Client, Url, Version,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT},
    multipart::{Form, Part},
    redirect::Policy,
};
use thiserror::Error;
use tokio::sync::oneshot;

pub use crate::response::{ResponseData, ResponseHeader, ResponseInfo};
use crate::{
    config::{
        DEFAULT_ACCEPT, DEFAULT_USER_AGENT, REQUEST_TIMEOUT, SPEC_IMPORT_MAX_BYTES,
        SPEC_URL_MAX_REDIRECTS,
    },
    models::{MultipartValue, Request, RequestBody, ValidationError, parse_validated_url},
    response::{DownloadDirectoryError, ResponseBodyCollector, system_download_directory},
};

/// Errors produced while validating, building, or executing an HTTP request.
#[derive(Debug, Error)]
pub enum RequestError {
    /// Request failed send-time validation before opening a network connection.
    #[error("{0}")]
    Validation(#[from] ValidationError),
    /// The caller signalled cancellation via the oneshot channel.
    #[error("Request cancelled.")]
    Cancelled,
    /// The request exceeded [`REQUEST_TIMEOUT`].
    #[error("The request timed out after {} seconds.", REQUEST_TIMEOUT.as_secs())]
    Timeout,
    /// A request header could not be encoded for HTTP transmission.
    #[error("Header ‘{name}’ could not be sent: {reason}.")]
    InvalidHeader {
        /// Header name that failed encoding.
        name: String,
        /// Encoding error description.
        reason: String,
    },
    /// A multipart upload file could not be opened or read from disk.
    #[error("Could not read multipart file ‘{path}’: {reason}.")]
    File {
        /// Display path of the unreadable file.
        path: String,
        /// Underlying OS I/O error message.
        reason: String,
    },
    /// An HTTP/TLS/network transport error returned by Reqwest.
    #[error("{}", format_request_transport_error(.0))]
    Transport(#[from] reqwest::Error),
}

fn format_transport_error(error: &reqwest::Error, fallback_prefix: &str) -> String {
    if error.is_connect() {
        format!("Could not connect to the server: {error}")
    } else {
        format!("{fallback_prefix}: {error}")
    }
}

fn format_request_transport_error(error: &reqwest::Error) -> String {
    format_transport_error(error, "The request failed")
}

async fn run_with_cancel_and_timeout<T, E, F>(
    cancel: oneshot::Receiver<()>,
    timeout: std::time::Duration,
    cancelled: E,
    timed_out: E,
    future: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    tokio::select! {
        _ = cancel => Err(cancelled),
        result = tokio::time::timeout(timeout, future) => result.map_err(|_| timed_out)?,
    }
}

/// Validates and executes `request` asynchronously using the user's system
/// Downloads directory for streamed downloads and oversized previews.
///
/// # Errors
///
/// Returns [`RequestError`] if validation fails, `cancel` resolves before
/// completion, the exchange exceeds [`REQUEST_TIMEOUT`], a header or multipart
/// file cannot be read, or Reqwest reports a transport error.
pub async fn execute(
    request: Request,
    cancel: oneshot::Receiver<()>,
) -> Result<ResponseData, RequestError> {
    execute_with_download_directory(request, cancel, system_download_directory()).await
}

/// Validates and executes `request` asynchronously, directing any downloaded
/// or oversized response body into `download_directory`.
///
/// # Errors
///
/// Returns [`RequestError`] if validation fails, `cancel` resolves before
/// completion, the exchange exceeds [`REQUEST_TIMEOUT`], a header or multipart
/// file cannot be read, or Reqwest reports a transport error.
pub async fn execute_with_download_directory(
    request: Request,
    cancel: oneshot::Receiver<()>,
    download_directory: Result<PathBuf, DownloadDirectoryError>,
) -> Result<ResponseData, RequestError> {
    run_with_cancel_and_timeout(
        cancel,
        REQUEST_TIMEOUT,
        RequestError::Cancelled,
        RequestError::Timeout,
        execute_inner(request, download_directory),
    )
    .await
}

async fn execute_inner(
    request: Request,
    download_directory: Result<PathBuf, DownloadDirectoryError>,
) -> Result<ResponseData, RequestError> {
    let request = request.validated()?;
    let client = Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        // Redirects are presented to the user as received. Following them would
        // hide an HTTP exchange and diverge from Pakpos's explicit request model.
        .redirect(Policy::none())
        .build()?;

    let built_request = build_outbound_request(&client, request).await?;
    let request_url = built_request.url().as_str().to_owned();
    let request_headers = collect_sent_request_headers(built_request.headers());
    let sent_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok());

    let started = Instant::now();
    let response = client.execute(built_request).await?;
    read_response_data(
        response,
        started,
        sent_at_unix_ms,
        request_url,
        request_headers,
        download_directory,
    )
    .await
}

async fn build_outbound_request(
    client: &Client,
    request: Request,
) -> Result<reqwest::Request, RequestError> {
    let url = if request.params.is_empty() {
        request.url
    } else {
        request.resolved_url()?.into_owned()
    };
    let mut headers = HeaderMap::with_capacity(request.headers.len());
    let is_multipart = matches!(request.body, RequestBody::Multipart(_));
    let has_content_type = request
        .headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(CONTENT_TYPE.as_str()));

    for header in request.headers {
        let name = HeaderName::from_bytes(header.name.as_bytes()).map_err(|error| {
            RequestError::InvalidHeader {
                name: header.name.clone(),
                reason: error.to_string(),
            }
        })?;
        let value =
            HeaderValue::from_str(&header.value).map_err(|error| RequestError::InvalidHeader {
                name: header.name,
                reason: error.to_string(),
            })?;
        // Pakpos always sends its fixed default User-Agent and lets Reqwest
        // generate the multipart Content-Type boundary automatically.
        if name == USER_AGENT || (is_multipart && name == CONTENT_TYPE) {
            continue;
        }
        headers.append(name, value);
    }

    let mut outbound = client.request(request.method, url).headers(headers);
    if !has_content_type && let Some(content_type) = request.body.mode().default_content_type() {
        outbound = outbound.header(CONTENT_TYPE, content_type);
    }
    match request.body {
        RequestBody::None => {}
        RequestBody::Json(body) | RequestBody::Xml(body) | RequestBody::Text(body) => {
            outbound = outbound.body(body);
        }
        RequestBody::FormUrlEncoded(fields) => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for field in fields {
                serializer.append_pair(&field.name, &field.value);
            }
            outbound = outbound.body(serializer.finish());
        }
        RequestBody::Multipart(fields) => {
            let mut form = Form::new();
            for field in fields {
                form = match field.value {
                    MultipartValue::Text(value) => form.text(field.name, value),
                    MultipartValue::File(path) => {
                        let part = Part::file(&path)
                            .await
                            .map_err(|error| RequestError::File {
                                path: path.display().to_string(),
                                reason: error.to_string(),
                            })?;
                        form.part(field.name, part)
                    }
                };
            }
            outbound = outbound.multipart(form);
        }
    }

    Ok(outbound.build()?)
}

async fn read_response_data(
    mut response: reqwest::Response,
    started: Instant,
    sent_at_unix_ms: Option<i64>,
    request_url: String,
    request_headers: Vec<ResponseHeader>,
    download_directory: Result<PathBuf, DownloadDirectoryError>,
) -> Result<ResponseData, RequestError> {
    let status = response.status();
    let remote_addr = response.remote_addr().map(|addr| addr.to_string());
    let http_version = Some(format_http_version(response.version()));
    let response_headers = header_map_to_response_headers(response.headers());
    let content_type = header_lossy(response.headers(), &CONTENT_TYPE);
    let content_disposition =
        header_lossy(response.headers(), &reqwest::header::CONTENT_DISPOSITION);
    let mut body = ResponseBodyCollector::new(
        content_type.as_deref(),
        content_disposition.as_deref(),
        response.url(),
        download_directory,
    );

    let mut body_size = 0_u64;
    // Feed chunks directly to the bounded collector instead of materializing a
    // complete response body in memory.
    while let Some(chunk) = response.chunk().await? {
        body_size = body_size.saturating_add(chunk.len() as u64);
        body.push(&chunk);
    }

    Ok(ResponseData {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or("Response").to_owned(),
        elapsed: started.elapsed(),
        body_size,
        info: ResponseInfo {
            sent_at_unix_ms,
            request_url: Some(request_url),
            remote_addr,
            http_version,
        },
        request_headers,
        headers: response_headers,
        body: body.finish(),
    })
}

fn header_lossy<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<Cow<'a, str>> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()))
}

fn header_map_to_response_headers(headers: &HeaderMap) -> Vec<ResponseHeader> {
    let mut collected = header_map_entries(headers, 0);
    collected.sort_by(|a, b| a.name.cmp(&b.name));
    collected
}

fn header_map_entries(headers: &HeaderMap, extra_capacity: usize) -> Vec<ResponseHeader> {
    let mut collected = Vec::with_capacity(headers.len() + extra_capacity);
    collected.extend(headers.iter().map(|(name, value)| ResponseHeader {
        name: name.as_str().to_owned(),
        value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
    }));
    collected
}

fn collect_sent_request_headers(headers: &HeaderMap) -> Vec<ResponseHeader> {
    let mut collected = header_map_entries(headers, 2);

    if !headers.contains_key(USER_AGENT) {
        collected.push(ResponseHeader {
            name: USER_AGENT.as_str().to_owned(),
            value: DEFAULT_USER_AGENT.to_owned(),
        });
    }
    if !headers.contains_key(ACCEPT) {
        collected.push(ResponseHeader {
            name: ACCEPT.as_str().to_owned(),
            value: DEFAULT_ACCEPT.to_owned(),
        });
    }

    collected.sort_by(|a, b| a.name.cmp(&b.name));
    collected
}

fn format_http_version(version: Version) -> String {
    match version {
        Version::HTTP_09 => "HTTP/0.9".to_owned(),
        Version::HTTP_10 => "HTTP/1.0".to_owned(),
        Version::HTTP_11 => "HTTP/1.1".to_owned(),
        Version::HTTP_2 => "HTTP/2".to_owned(),
        Version::HTTP_3 => "HTTP/3".to_owned(),
        other => format!("{other:?}"),
    }
}

/// Errors produced when fetching an API specification or collection from a URL.
#[derive(Debug, Error)]
pub enum SpecFetchError {
    /// The supplied URL string was empty.
    #[error("Enter an HTTP or HTTPS specification URL.")]
    MissingUrl,
    /// The supplied URL could not be parsed or had no host.
    #[error("The URL is invalid: {0}.")]
    InvalidUrl(String),
    /// The URL scheme was neither `http` nor `https`.
    #[error("The URL scheme ‘{0}’ is not supported. Use http:// or https://.")]
    UnsupportedScheme(String),
    /// The caller signalled cancellation via the oneshot channel.
    #[error("Fetch cancelled.")]
    Cancelled,
    /// Fetching the specification exceeded [`REQUEST_TIMEOUT`].
    #[error(
        "Fetching the specification timed out after {} seconds.",
        REQUEST_TIMEOUT.as_secs()
    )]
    Timeout,
    /// The remote server responded with a non-2xx HTTP status code.
    #[error("The server returned HTTP {status} {reason}.")]
    HttpStatus {
        /// HTTP status code returned by the server.
        status: u16,
        /// Canonical or fallback reason phrase.
        reason: String,
    },
    /// The remote payload exceeded the configured byte limit.
    #[error("{}", format_spec_too_large(*limit_bytes))]
    TooLarge {
        /// Configured maximum response size in bytes.
        limit_bytes: usize,
    },
    /// The fetched payload was not valid UTF-8.
    #[error("The fetched response is not valid UTF-8 text.")]
    InvalidUtf8,
    /// An HTTP/TLS/network transport error returned by Reqwest.
    #[error("{}", format_spec_transport_error(.0))]
    Transport(#[from] reqwest::Error),
}

fn format_spec_too_large(limit_bytes: usize) -> String {
    // Byte limits are formatted as whole MiB for user display; minor float
    // rounding beyond 2^53 bytes is unreachable for in-memory import limits.
    #[expect(clippy::cast_precision_loss, reason = "display-only MiB formatting")]
    let mib = limit_bytes as f64 / (1024.0 * 1024.0);
    format!("The specification exceeds the {mib:.0} MiB import limit.")
}

fn format_spec_transport_error(error: &reqwest::Error) -> String {
    format_transport_error(error, "Could not fetch the specification")
}

/// Fetches a UTF-8 JSON/YAML specification or collection from an HTTP(S) URL
/// with bounded redirects, streaming size limit, timeout, and cancellation.
///
/// # Errors
///
/// Returns [`SpecFetchError`] if the URL is invalid or non-HTTP(S), the request
/// is cancelled or times out, the server returns a non-2xx status, the payload
/// exceeds [`SPEC_IMPORT_MAX_BYTES`], the body is not valid UTF-8, or Reqwest
/// reports a transport error.
pub async fn fetch_spec_text(
    raw_url: &str,
    cancel: oneshot::Receiver<()>,
) -> Result<(String, Url), SpecFetchError> {
    fetch_spec_text_with_limit(raw_url, cancel, SPEC_IMPORT_MAX_BYTES).await
}

async fn fetch_spec_text_with_limit(
    raw_url: &str,
    cancel: oneshot::Receiver<()>,
    max_bytes: usize,
) -> Result<(String, Url), SpecFetchError> {
    run_with_cancel_and_timeout(
        cancel,
        REQUEST_TIMEOUT,
        SpecFetchError::Cancelled,
        SpecFetchError::Timeout,
        fetch_spec_text_inner(raw_url, max_bytes),
    )
    .await
}

async fn fetch_spec_text_inner(
    raw_url: &str,
    max_bytes: usize,
) -> Result<(String, Url), SpecFetchError> {
    let parsed = parse_validated_url(raw_url.trim()).map_err(|error| match error {
        ValidationError::MissingUrl => SpecFetchError::MissingUrl,
        ValidationError::UnsupportedScheme(scheme) => SpecFetchError::UnsupportedScheme(scheme),
        ValidationError::InvalidUrl { reason } => SpecFetchError::InvalidUrl(reason),
        other => SpecFetchError::InvalidUrl(other.to_string()),
    })?;

    let client = Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() >= SPEC_URL_MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if !matches!(attempt.url().scheme(), "http" | "https") {
                attempt.error("redirected to an unsupported URL scheme")
            } else {
                attempt.follow()
            }
        }))
        .build()?;

    let mut response = client
        .get(parsed)
        .header(
            ACCEPT,
            "application/json, application/yaml, application/x-yaml, text/yaml, text/plain;q=0.5, */*;q=0.1",
        )
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        return Err(SpecFetchError::HttpStatus {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or("Error").to_owned(),
        });
    }

    if let Some(declared_len) = response.content_length()
        && declared_len > max_bytes as u64
    {
        return Err(SpecFetchError::TooLarge {
            limit_bytes: max_bytes,
        });
    }

    let final_url = response.url().clone();
    let initial_capacity = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(1024 * 1024));
    let mut bytes = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(SpecFetchError::TooLarge {
                limit_bytes: max_bytes,
            });
        }
        bytes.extend_from_slice(&chunk);
    }

    let text = String::from_utf8(bytes).map_err(|_| SpecFetchError::InvalidUtf8)?;
    Ok((text, final_url))
}

#[cfg(test)]
mod tests {
    use std::{
        assert_matches,
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    use super::*;
    use crate::{
        models::{KeyValue, Method, Request, RequestBody},
        response::{ResponseBody, ResponseTextKind},
    };

    fn response(preview: &[u8], content_type: Option<&str>) -> ResponseData {
        let kind = if content_type
            .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"))
        {
            ResponseTextKind::Json
        } else {
            ResponseTextKind::Plain
        };
        ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::ZERO,
            body_size: preview.len() as u64,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body: if preview.is_empty() {
                ResponseBody::Empty
            } else {
                ResponseBody::Text {
                    text: String::from_utf8_lossy(preview).into_owned(),
                    kind,
                    truncated: false,
                    saved_path: None,
                    notices: Vec::new(),
                }
            },
        }
    }

    #[test]
    fn formats_response_summary() {
        let mut value = response(&[], None);
        value.status = 404;
        value.reason = "Not Found".to_owned();
        value.elapsed = std::time::Duration::from_millis(12);
        value.body_size = 1536;
        assert_eq!(value.summary(), "404 Not Found  •  12 ms  •  1.5 KB");
    }

    #[test]
    fn pretty_prints_json_responses_case_insensitively() {
        let value = response(br#"{"a":1}"#, Some("Application/JSON; charset=utf-8"));
        assert_eq!(value.display_body(), "{\n  \"a\": 1\n}");
    }

    #[tokio::test]
    async fn validates_the_request_at_the_execution_boundary() {
        let (_cancel_sender, cancel_receiver) = oneshot::channel();
        let error = execute(Request::default(), cancel_receiver)
            .await
            .unwrap_err();
        assert_matches!(error, RequestError::Validation(ValidationError::MissingUrl));
    }

    #[tokio::test]
    async fn sends_json_and_preserves_duplicate_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (request_sender, request_receiver) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if request.ends_with(br#"{"sent":true}"#) {
                    break;
                }
            }
            request_sender.send(request).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nX-Reply: one\r\nX-Reply: two\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                )
                .unwrap();
        });

        let request = Request {
            method: Method::POST,
            url: format!("http://{address}/items?b=2&a=1"),
            params: Vec::new(),
            headers: vec![
                KeyValue::enabled("X-Tag", "first"),
                KeyValue::enabled("X-Tag", "second"),
            ],
            body: RequestBody::Json("{\"sent\":true}".to_owned()),
        };
        let (_cancel_sender, cancel_receiver) = oneshot::channel();
        let response = execute(request, cancel_receiver).await.unwrap();
        let request = String::from_utf8(request_receiver.recv().unwrap()).unwrap();
        server.join().unwrap();

        assert!(request.starts_with("POST /items?b=2&a=1 HTTP/1.1\r\n"));
        assert!(request.contains("x-tag: first\r\n"));
        assert!(request.contains("x-tag: second\r\n"));
        assert!(request.contains("content-type: application/json\r\n"));
        assert!(request.ends_with("{\"sent\":true}"));
        assert_eq!(response.status, 201);
        assert_eq!(
            response
                .headers
                .iter()
                .filter(|header| header.name == "x-reply")
                .count(),
            2
        );
        assert_eq!(response.display_body(), "{\n  \"ok\": true\n}");
    }

    #[tokio::test]
    async fn appends_enabled_query_params_to_request_url_without_disabled_or_blank_rows() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (request_sender, request_receiver) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut buffer = [0_u8; 1024];
            let read = stream.read(&mut buffer).unwrap();
            request_sender.send(buffer[..read].to_vec()).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let request = Request {
            method: Method::GET,
            url: format!("http://{address}/search?existing=0"),
            params: vec![
                KeyValue::enabled("tag", "one"),
                KeyValue {
                    enabled: false,
                    name: "hidden".to_owned(),
                    value: "ignored".to_owned(),
                },
                KeyValue::enabled("", ""),
                KeyValue::enabled("tag", "two words"),
                KeyValue::enabled("empty", ""),
            ],
            headers: Vec::new(),
            body: RequestBody::None,
        };
        let (_cancel_sender, cancel_receiver) = oneshot::channel();
        let response = execute(request, cancel_receiver).await.unwrap();
        let wire = String::from_utf8(request_receiver.recv().unwrap()).unwrap();
        server.join().unwrap();

        assert!(
            wire.starts_with("GET /search?existing=0&tag=one&tag=two+words&empty= HTTP/1.1\r\n"),
            "unexpected wire request line: {wire}"
        );
        assert_eq!(response.status, 200);
    }

    #[tokio::test]
    async fn sends_textual_bodies_with_default_content_types() {
        for (body, expected_content_type, expected_body) in [
            (
                RequestBody::FormUrlEncoded(vec![
                    KeyValue::enabled("name", "Pakpos"),
                    KeyValue::enabled("tag", "one two"),
                    KeyValue {
                        enabled: false,
                        name: "hidden".to_owned(),
                        value: "ignored".to_owned(),
                    },
                ]),
                "application/x-www-form-urlencoded",
                "name=Pakpos&tag=one+two",
            ),
            (
                RequestBody::Text("first line\nsecond line".to_owned()),
                "text/plain",
                "first line\nsecond line",
            ),
            (
                RequestBody::Xml("<message>hello</message>".to_owned()),
                "application/xml",
                "<message>hello</message>",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let expected_body_bytes = expected_body.as_bytes().to_vec();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                loop {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.ends_with(&expected_body_bytes) {
                        break;
                    }
                }
                stream
                    .write_all(
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                request
            });

            let request = Request {
                method: Method::POST,
                url: format!("http://{address}/submit"),
                body,
                ..Request::default()
            };
            let (_cancel_sender, cancel_receiver) = oneshot::channel();
            let response = execute(request, cancel_receiver).await.unwrap();
            let request = String::from_utf8(server.join().unwrap()).unwrap();

            assert!(request.contains(&format!("content-type: {expected_content_type}\r\n")));
            assert!(request.ends_with(expected_body));
            assert_eq!(response.status, 204);
        }
    }

    #[tokio::test]
    async fn streams_multipart_text_and_file_fields() {
        let file_path = std::env::temp_dir().join(format!(
            "pakpos-multipart-test-{}.txt",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&file_path, b"streamed file bytes").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (request_sender, request_receiver) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut expected_length = None;
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if expected_length.is_none()
                    && let Some(header_end) =
                        request.windows(4).position(|part| part == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers.lines().find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .and_then(|value| value.parse::<usize>().ok())
                    });
                    expected_length = content_length.map(|length| (header_end + 4, length));
                }
                if expected_length
                    .is_some_and(|(body_start, length)| request.len() >= body_start + length)
                {
                    break;
                }
            }
            request_sender.send(request).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let request = Request {
            method: Method::POST,
            url: format!("http://{address}/upload"),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::Multipart(vec![
                crate::models::MultipartField::text("tag", "one"),
                crate::models::MultipartField::text("tag", "two"),
                crate::models::MultipartField::file("asset", &file_path),
            ]),
        };
        let (_cancel_sender, cancel_receiver) = oneshot::channel();
        let response = execute(request, cancel_receiver).await.unwrap();
        let request = String::from_utf8(request_receiver.recv().unwrap()).unwrap();
        server.join().unwrap();
        std::fs::remove_file(file_path).unwrap();

        assert!(request.starts_with("POST /upload HTTP/1.1\r\n"));
        assert!(request.contains("content-type: multipart/form-data; boundary="));
        assert_eq!(request.matches("name=\"tag\"").count(), 2);
        assert!(request.contains("\r\n\r\none\r\n"));
        assert!(request.contains("\r\n\r\ntwo\r\n"));
        assert!(request.contains("name=\"asset\""));
        assert!(request.contains("filename=\""));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: text/plain")
        );
        assert!(request.contains("\r\n\r\nstreamed file bytes\r\n"));
        assert_eq!(response.status, 200);
        assert_eq!(response.body_size, 0);
    }

    #[tokio::test]
    async fn streams_binary_response_to_the_selected_download_directory() {
        let download_directory =
            std::env::temp_dir().join(format!("pakpos-net-download-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&download_directory).unwrap();
        let response_bytes = b"\x89PNG\r\n\x1a\nexact binary bytes";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"../../image.png\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_bytes.len()
            )
            .unwrap();
            stream.write_all(response_bytes).unwrap();
        });

        let request = Request {
            url: format!("http://{address}/download"),
            ..Request::default()
        };
        let (_cancel_sender, cancel_receiver) = oneshot::channel();
        let response = execute_with_download_directory(
            request,
            cancel_receiver,
            Ok(download_directory.clone()),
        )
        .await
        .unwrap();
        server.join().unwrap();

        let crate::response::ResponseBody::Downloaded { path } = response.body else {
            panic!("expected a downloaded response");
        };
        assert_eq!(path.parent(), Some(download_directory.as_path()));
        assert_eq!(path.file_name().unwrap(), "image.png");
        assert_eq!(std::fs::read(&path).unwrap(), response_bytes);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(download_directory).unwrap();
    }

    #[test]
    fn builds_reqwest_client_with_default_rustls_provider() {
        Client::builder()
            .redirect(Policy::none())
            .build()
            .expect("reqwest client should build with the default rustls provider");
    }

    #[tokio::test]
    async fn fetch_spec_text_follows_http_redirect_and_returns_final_url() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = "openapi: 3.1.0\ninfo:\n  title: Redirected\n  version: 1.0.0\npaths: {}\n";
        let body_clone = body.to_owned();
        let (wire_tx, wire_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0_u8; 1024];
                let read = stream.read(&mut buf).unwrap();
                wire_tx
                    .send(String::from_utf8_lossy(&buf[..read]).into_owned())
                    .unwrap();
                if i == 0 {
                    write!(
                        stream,
                        "HTTP/1.1 302 Found\r\nLocation: http://{address}/v1/openapi.yaml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/yaml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_clone.len(),
                        body_clone
                    )
                    .unwrap();
                }
            }
        });

        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let (text, final_url) = fetch_spec_text(&format!("http://{address}/docs"), cancel_rx)
            .await
            .unwrap();
        server.join().unwrap();

        let first_wire = wire_rx.recv().unwrap().to_ascii_lowercase();
        let second_wire = wire_rx.recv().unwrap().to_ascii_lowercase();
        assert!(
            first_wire.contains(&format!("user-agent: {DEFAULT_USER_AGENT}\r\n")),
            "expected default User-Agent on initial spec fetch: {first_wire}"
        );
        assert!(
            second_wire.contains(&format!("user-agent: {DEFAULT_USER_AGENT}\r\n")),
            "expected default User-Agent on redirected spec fetch: {second_wire}"
        );
        assert_eq!(text, body);
        assert_eq!(final_url.path(), "/v1/openapi.yaml");
    }

    #[tokio::test]
    async fn fetch_spec_text_rejects_bad_scheme_http_errors_and_oversized_bodies() {
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        assert_matches!(
            fetch_spec_text("file:///etc/passwd", cancel_rx).await,
            Err(SpecFetchError::UnsupportedScheme(_))
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            // Request 1: 404 Not Found
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf);
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found",
                    )
                    .unwrap();
            }
            // Request 2: oversized payload
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 1024];
                let _ = stream.read(&mut buf);
                let big = "x".repeat(256);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    big.len(),
                    big
                )
                .unwrap();
            }
        });

        let (_tx1, rx1) = oneshot::channel();
        assert_matches!(
            fetch_spec_text(&format!("http://{address}/missing"), rx1).await,
            Err(SpecFetchError::HttpStatus { status: 404, .. })
        );

        let (_tx2, rx2) = oneshot::channel();
        assert_matches!(
            fetch_spec_text_with_limit(&format!("http://{address}/big"), rx2, 64).await,
            Err(SpecFetchError::TooLarge { limit_bytes: 64 })
        );

        server.join().unwrap();
    }

    #[tokio::test]
    async fn decompresses_gzip_deflate_brotli_and_zstd_json_responses() {
        // Each payload compresses `{"count":42}` with the corresponding HTTP Content-Encoding.
        const CASES: [(&str, &[u8]); 4] = [
            (
                "gzip",
                &[
                    31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 171, 86, 74, 206, 47, 205, 43, 81, 178, 50,
                    49, 170, 5, 0, 3, 179, 76, 34, 12, 0, 0, 0,
                ],
            ),
            (
                "deflate",
                &[
                    120, 156, 171, 86, 74, 206, 47, 205, 43, 81, 178, 50, 49, 170, 5, 0, 27, 124,
                    4, 6,
                ],
            ),
            (
                "br",
                &[
                    143, 5, 128, 123, 34, 99, 111, 117, 110, 116, 34, 58, 52, 50, 125, 3,
                ],
            ),
            (
                "zstd",
                &[
                    40, 181, 47, 253, 4, 88, 97, 0, 0, 123, 34, 99, 111, 117, 110, 116, 34, 58, 52,
                    50, 125, 134, 27, 112, 157,
                ],
            ),
        ];

        for (encoding, compressed_body) in CASES {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    compressed_body.len()
                )
                .unwrap();
                stream.write_all(compressed_body).unwrap();
            });

            let request = Request {
                method: Method::GET,
                url: format!("http://{address}/api/notification/queries/count"),
                params: vec![
                    KeyValue::enabled("status", "OPEN"),
                    KeyValue::enabled("type", "APPROVAL"),
                ],
                headers: vec![
                    KeyValue::enabled("Accept", "application/json, text/plain, */*"),
                    KeyValue::enabled("Accept-Encoding", "gzip, deflate, br, zstd"),
                ],
                body: RequestBody::None,
            };
            let (_cancel_sender, cancel_receiver) = oneshot::channel();
            let response = execute(request, cancel_receiver).await.unwrap();
            server.join().unwrap();

            assert_eq!(response.status, 200);
            assert_eq!(
                response.display_body(),
                "{\n  \"count\": 42\n}",
                "failed to decompress Content-Encoding: {encoding}"
            );
        }
    }

    #[tokio::test]
    async fn sends_default_headers_and_allows_case_insensitive_overrides() {
        use crate::config::DEFAULT_ACCEPT;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (wire_tx, wire_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0_u8; 2048];
                let read = stream.read(&mut buf).unwrap();
                wire_tx
                    .send(String::from_utf8_lossy(&buf[..read]).into_owned())
                    .unwrap();
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
        });

        // Request 1: no enabled default overrides (disabled User-Agent is ignored).
        let default_request = Request {
            method: Method::GET,
            url: format!("http://{address}/defaults"),
            params: Vec::new(),
            headers: vec![KeyValue {
                enabled: false,
                name: "User-Agent".to_owned(),
                value: "ignored-disabled-agent".to_owned(),
            }],
            body: RequestBody::None,
        };
        let (_tx1, rx1) = oneshot::channel();
        let response1 = execute(default_request, rx1).await.unwrap();
        assert_eq!(response1.status, 200);

        // Request 2: custom Accept and Accept-Encoding override defaults while
        // User-Agent remains pakpos.
        let custom_request = Request {
            method: Method::GET,
            url: format!("http://{address}/custom"),
            params: Vec::new(),
            headers: vec![
                KeyValue::enabled("ACCEPT", "application/json"),
                KeyValue::enabled("Accept-Encoding", "gzip"),
            ],
            body: RequestBody::None,
        };
        let (_tx2, rx2) = oneshot::channel();
        let response2 = execute(custom_request, rx2).await.unwrap();
        assert_eq!(response2.status, 200);
        server.join().unwrap();

        let wire1 = wire_rx.recv().unwrap().to_ascii_lowercase();
        assert!(
            wire1.contains(&format!("user-agent: {DEFAULT_USER_AGENT}\r\n")),
            "expected default User-Agent, got:\n{wire1}"
        );
        assert!(
            wire1.contains(&format!("accept: {DEFAULT_ACCEPT}\r\n")),
            "expected default Accept, got:\n{wire1}"
        );
        assert!(!wire1.contains("ignored-disabled-agent"));

        let wire2 = wire_rx.recv().unwrap().to_ascii_lowercase();
        assert!(
            wire2.contains(&format!("user-agent: {DEFAULT_USER_AGENT}\r\n")),
            "expected default User-Agent to stay pakpos, got:\n{wire2}"
        );
        assert!(
            wire2.contains("accept: application/json\r\n"),
            "expected custom Accept, got:\n{wire2}"
        );
        assert!(!wire2.contains(&format!("accept: {DEFAULT_ACCEPT}\r\n")));
        assert!(
            wire2.contains("accept-encoding: gzip\r\n"),
            "expected custom Accept-Encoding, got:\n{wire2}"
        );
    }

    #[tokio::test]
    async fn manual_user_agent_header_still_sends_default_user_agent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (wire_tx, wire_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0_u8; 2048];
            let read = stream.read(&mut buf).unwrap();
            wire_tx
                .send(String::from_utf8_lossy(&buf[..read]).into_owned())
                .unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let request = Request {
            method: Method::GET,
            url: format!("http://{address}/manual-ua"),
            params: Vec::new(),
            headers: vec![KeyValue::enabled("user-agent", "custom-client/2.0")],
            body: RequestBody::None,
        };
        let (_tx, rx) = oneshot::channel();
        let response = execute(request, rx).await.unwrap();
        server.join().unwrap();

        assert_eq!(response.status, 200);
        let wire = wire_rx.recv().unwrap().to_ascii_lowercase();
        assert!(
            wire.contains(&format!("user-agent: {DEFAULT_USER_AGENT}\r\n")),
            "expected fixed default User-Agent, got:\n{wire}"
        );
        assert!(
            !wire.contains("custom-client/2.0"),
            "manual User-Agent must not be transmitted, got:\n{wire}"
        );
        assert!(
            response.request_headers.iter().any(|header| {
                header.name == "user-agent" && header.value == DEFAULT_USER_AGENT
            })
        );
        assert!(
            !response
                .request_headers
                .iter()
                .any(|header| header.value == "custom-client/2.0")
        );
    }

    #[tokio::test]
    async fn manual_multipart_content_type_still_sends_generated_boundary() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (wire_tx, wire_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut expected_length = None;
            let mut buf = [0_u8; 2048];
            loop {
                let read = stream.read(&mut buf).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if expected_length.is_none()
                    && let Some(header_end) =
                        request.windows(4).position(|part| part == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers.lines().find_map(|line| {
                        line.strip_prefix("content-length: ")
                            .and_then(|value| value.parse::<usize>().ok())
                    });
                    expected_length = content_length.map(|length| (header_end + 4, length));
                }
                if expected_length
                    .is_some_and(|(body_start, length)| request.len() >= body_start + length)
                {
                    break;
                }
            }
            wire_tx
                .send(String::from_utf8_lossy(&request).into_owned())
                .unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let request = Request {
            method: Method::POST,
            url: format!("http://{address}/upload"),
            params: Vec::new(),
            headers: vec![KeyValue::enabled(
                "Content-Type",
                "multipart/form-data; boundary=stale-manual-boundary",
            )],
            body: RequestBody::Multipart(vec![crate::models::MultipartField::text(
                "name", "Pakpos",
            )]),
        };
        let (_tx, rx) = oneshot::channel();
        let response = execute(request, rx).await.unwrap();
        server.join().unwrap();

        assert_eq!(response.status, 200);
        let wire = wire_rx.recv().unwrap().to_ascii_lowercase();
        assert!(
            wire.contains("content-type: multipart/form-data; boundary="),
            "expected generated multipart boundary, got:\n{wire}"
        );
        assert!(
            !wire.contains("stale-manual-boundary"),
            "manual multipart Content-Type must be omitted on send, got:\n{wire}"
        );
        assert!(response.request_headers.iter().any(|header| {
            header.name == "content-type"
                && header.value.starts_with("multipart/form-data; boundary=")
                && !header.value.contains("stale-manual-boundary")
        }));
    }

    #[tokio::test]
    async fn captures_response_info_and_sorted_sent_request_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0_u8; 2048];
            let _ = stream.read(&mut buf).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nX-Zeta: last\r\nContent-Type: application/json\r\nX-Alpha: first\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                )
                .unwrap();
        });

        let request = Request {
            method: Method::GET,
            url: format!("http://{address}/get"),
            params: vec![
                KeyValue::enabled("tag", "one"),
                KeyValue::enabled("limit", "25"),
            ],
            headers: vec![
                KeyValue::enabled("X-Tag", "first"),
                KeyValue::enabled("X-Empty-Value", ""),
                KeyValue::enabled("X-Tag", "second"),
            ],
            body: RequestBody::None,
        };
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let response = execute(request, cancel_rx).await.unwrap();
        server.join().unwrap();

        assert!(response.info.sent_at_unix_ms.is_some());
        assert_eq!(
            response.info.request_url.as_deref(),
            Some(format!("http://{address}/get?tag=one&limit=25").as_str())
        );
        assert_eq!(
            response.info.remote_addr.as_deref(),
            Some(address.to_string().as_str())
        );
        assert_eq!(response.info.http_version.as_deref(), Some("HTTP/1.1"));

        assert_eq!(
            response.request_headers,
            vec![
                ResponseHeader {
                    name: "accept".to_owned(),
                    value: DEFAULT_ACCEPT.to_owned(),
                },
                ResponseHeader {
                    name: "user-agent".to_owned(),
                    value: DEFAULT_USER_AGENT.to_owned(),
                },
                ResponseHeader {
                    name: "x-empty-value".to_owned(),
                    value: String::new(),
                },
                ResponseHeader {
                    name: "x-tag".to_owned(),
                    value: "first".to_owned(),
                },
                ResponseHeader {
                    name: "x-tag".to_owned(),
                    value: "second".to_owned(),
                },
            ]
        );

        let response_names: Vec<&str> = response.headers.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            response_names,
            vec![
                "connection",
                "content-length",
                "content-type",
                "x-alpha",
                "x-zeta"
            ]
        );
    }

    #[test]
    fn formats_http_versions_compactly() {
        assert_eq!(format_http_version(Version::HTTP_09), "HTTP/0.9");
        assert_eq!(format_http_version(Version::HTTP_10), "HTTP/1.0");
        assert_eq!(format_http_version(Version::HTTP_11), "HTTP/1.1");
        assert_eq!(format_http_version(Version::HTTP_2), "HTTP/2");
        assert_eq!(format_http_version(Version::HTTP_3), "HTTP/3");
    }
}
