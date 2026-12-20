//! Incremental response classification, decoding, display, and download storage.
//!
//! The internal `ResponseBodyCollector` consumes network chunks while enforcing the preview
//! limit before a large string or JSON tree can be created. Text keeps a bounded
//! decoded preview; attachments, binary data, and oversized bodies stream to a
//! partial file and are finalized under a collision-free name. In-memory text
//! responses can be persisted for their request while downloaded and file-backed
//! responses remain external.
//!
//! Classification uses response headers first and a conservative incremental
//! UTF-8/control-byte probe when no media type is supplied. Download filenames
//! are sanitized, partial files are removed on failure or drop, and existing
//! destination files are never overwritten.

use std::{
    borrow::Cow,
    fmt::{self, Write as _},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, FixedOffset, Local, Offset as _};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    config::{DOWNLOAD_FILENAME_BYTE_BUDGET, RESPONSE_PREVIEW_LIMIT},
    html_format::format_html,
};

/// Error returned when the user's Linux Downloads directory cannot be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("Could not resolve the home directory for Downloads.")]
pub struct DownloadDirectoryError;

/// Text presentation classification for decoded in-memory response previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseTextKind {
    /// JSON response body eligible for pretty-printing when untruncated.
    Json,
    /// Plain text, XML, CSS, JavaScript, or other text response body.
    Plain,
    /// HTML response body eligible for single-line indentation when untruncated.
    Html,
}

impl ResponseTextKind {
    /// Returns the stable SQLite storage identifier for this text kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Plain => "plain",
            Self::Html => "html",
        }
    }

    /// Parses a SQLite text-kind identifier back into a [`ResponseTextKind`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "plain" => Some(Self::Plain),
            "html" => Some(Self::Html),
            _ => None,
        }
    }
}

/// Decoded or streamed representation of an HTTP response body.
#[derive(Debug, Clone)]
pub enum ResponseBody {
    /// Zero-byte response body.
    Empty,
    /// Bounded UTF-8 text preview, optionally backed by a saved full download file.
    Text {
        /// Decoded preview text (at most [`RESPONSE_PREVIEW_LIMIT`] bytes).
        text: String,
        /// Presentation kind used for display formatting.
        kind: ResponseTextKind,
        /// `true` when the wire payload exceeded the in-memory preview limit.
        truncated: bool,
        /// Path where the full response was saved when truncated, if saving succeeded.
        saved_path: Option<PathBuf>,
        /// Decoding or download notices appended to the display output.
        notices: Vec<String>,
    },
    /// Non-text or attachment body streamed directly to disk.
    Downloaded {
        /// Collision-free final file path inside the Downloads directory.
        path: PathBuf,
    },
    /// Streamed download could not be created, written, or finalized.
    DownloadFailed {
        /// User-facing failure reason.
        reason: String,
    },
}

/// Single HTTP header name/value pair captured from a request or response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHeader {
    /// Header name.
    pub name: String,
    /// Lossy UTF-8 header value.
    pub value: String,
}

/// Transport and dispatch metadata captured for an HTTP exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponseInfo {
    /// Unix timestamp in milliseconds when the request was dispatched.
    pub sent_at_unix_ms: Option<i64>,
    /// Final resolved request URL sent over the wire (including enabled query parameters).
    pub request_url: Option<String>,
    /// Remote socket address (`ip:port`) returned by the transport, when available.
    pub remote_addr: Option<String>,
    /// Negotiated HTTP protocol version (e.g. `"HTTP/1.1"`, `"HTTP/2"`).
    pub http_version: Option<String>,
}

impl ResponseInfo {
    /// Returns `true` when no exchange metadata fields are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sent_at_unix_ms.is_none()
            && self.request_url.as_deref().is_none_or(str::is_empty)
            && self.remote_addr.as_deref().is_none_or(str::is_empty)
            && self.http_version.as_deref().is_none_or(str::is_empty)
    }

    /// Formats `sent_at_unix_ms` in the system's local timezone (e.g.
    /// `Dec 1, 2026, 2:33:44 PM GMT+7`).
    #[must_use]
    pub fn formatted_sent_at(&self) -> Option<String> {
        let unix_ms = self.sent_at_unix_ms?;
        let utc = DateTime::from_timestamp_millis(unix_ms)?;
        let local = utc.with_timezone(&Local);
        format_unix_ms_with_offset(unix_ms, local.offset().fix().local_minus_utc())
    }
}

/// Complete captured HTTP response ready for inspection and optional SQLite persistence.
#[derive(Debug, Clone)]
pub struct ResponseData {
    /// Numeric HTTP status code (e.g. `200`).
    pub status: u16,
    /// Status reason phrase (e.g. `"OK"`).
    pub reason: String,
    /// End-to-end wall-clock duration of the HTTP exchange.
    pub elapsed: std::time::Duration,
    /// Total wire body size in bytes as received by the client.
    pub body_size: u64,
    /// Exchange metadata (`sent_at`, final URL, remote address, HTTP version).
    pub info: ResponseInfo,
    /// Effective headers actually sent over the wire.
    pub request_headers: Vec<ResponseHeader>,
    /// Sorted response headers received from the server.
    pub headers: Vec<ResponseHeader>,
    /// Decoded preview or streamed download outcome.
    pub body: ResponseBody,
}

impl ResponseData {
    /// Whether this response can be persisted as the request's latest response.
    ///
    /// Downloaded bodies and file-backed text previews deliberately remain
    /// excluded so SQLite never retains external file responses.
    #[must_use]
    pub const fn is_persistable(&self) -> bool {
        matches!(
            &self.body,
            ResponseBody::Empty
                | ResponseBody::Text {
                    saved_path: None,
                    ..
                }
        )
    }

    /// Formats the HTTP status code and optional reason phrase (e.g. `200 OK` or `204`).
    #[must_use]
    pub fn status_label(&self) -> String {
        if self.reason.trim().is_empty() {
            self.status.to_string()
        } else {
            format!("{} {}", self.status, self.reason)
        }
    }

    /// Formats the exchange duration for display (e.g. `12 ms`, `1.4 s`).
    #[must_use]
    pub fn elapsed_label(&self) -> String {
        format_elapsed(self.elapsed)
    }

    /// Formats the total wire body size for display (e.g. `0 B`, `1.5 KB`).
    #[must_use]
    pub fn body_size_label(&self) -> String {
        format_byte_count(self.body_size)
    }

    /// Formats the compact status, elapsed time, and size summary badge string.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{}  •  {}  •  {}",
            self.status_label(),
            self.elapsed_label(),
            self.body_size_label(),
        )
    }

    /// Returns display-ready body text, borrowing directly when no formatting or notices apply.
    #[must_use]
    pub fn display_body(&self) -> Cow<'_, str> {
        match &self.body {
            ResponseBody::Empty => Cow::Borrowed("This response has no body."),
            ResponseBody::Downloaded { path } => {
                Cow::Owned(format!("Saved the response to:\n{}", path.display()))
            }
            ResponseBody::DownloadFailed { reason } => {
                Cow::Owned(format!("The response could not be saved: {reason}"))
            }
            ResponseBody::Text {
                text,
                kind,
                truncated,
                saved_path,
                notices,
            } => {
                let mut displayed = if *kind == ResponseTextKind::Json && !truncated {
                    match serde_json::from_str::<serde_json::Value>(text) {
                        Ok(value) => serde_json::to_string_pretty(&value)
                            .map_or(Cow::Borrowed(text.as_str()), Cow::Owned),
                        Err(error) => {
                            let mut raw = text.clone();
                            append_notice_args(&mut raw, format_args!("Invalid JSON: {error}"));
                            Cow::Owned(raw)
                        }
                    }
                } else if *kind == ResponseTextKind::Html && !truncated {
                    format_html(text).map_or(Cow::Borrowed(text.as_str()), Cow::Owned)
                } else {
                    Cow::Borrowed(text.as_str())
                };

                if *truncated {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "display-only MiB formatting for preview limit"
                    )]
                    let limit_mib = RESPONSE_PREVIEW_LIMIT as f64 / (1024.0 * 1024.0);
                    append_notice_args(
                        displayed.to_mut(),
                        format_args!("Preview stopped at {limit_mib} MiB"),
                    );
                }
                if let Some(path) = saved_path {
                    append_notice_args(
                        displayed.to_mut(),
                        format_args!("Full response saved to {}", path.display()),
                    );
                }
                for notice in notices {
                    append_notice_args(displayed.to_mut(), format_args!("{notice}"));
                }
                displayed
            }
        }
    }

    /// Formats the response headers as `Name: Value` lines.
    #[must_use]
    pub fn display_headers(&self) -> String {
        let mut text = String::new();
        append_header_lines(&mut text, &self.headers);
        text
    }

    /// Formats the visible Headers tab sections (`Info`, `Request Headers`, and
    /// `Response Headers`) as plain text for clipboard copy.
    #[must_use]
    pub fn display_headers_summary(&self) -> String {
        let mut output = String::new();

        let sent = self.info.formatted_sent_at();
        let request_url = self.info.request_url.as_deref().filter(|v| !v.is_empty());
        let remote_addr = self.info.remote_addr.as_deref().filter(|v| !v.is_empty());
        let http_version = self.info.http_version.as_deref().filter(|v| !v.is_empty());
        if sent.is_some()
            || request_url.is_some()
            || remote_addr.is_some()
            || http_version.is_some()
        {
            output.push_str("Info");
            if let Some(sent) = sent {
                let _ = write!(output, "\nSent: {sent}");
            }
            if let Some(url) = request_url {
                let _ = write!(output, "\nRequest URL: {url}");
            }
            if let Some(addr) = remote_addr {
                let _ = write!(output, "\nRemote Address: {addr}");
            }
            if let Some(version) = http_version {
                let _ = write!(output, "\nVersion: {version}");
            }
        }

        if !self.request_headers.is_empty() {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            output.push_str("Request Headers\n");
            append_header_lines(&mut output, &self.request_headers);
        }

        if !self.headers.is_empty() {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            output.push_str("Response Headers\n");
            append_header_lines(&mut output, &self.headers);
        }

        output
    }

    /// Returns the first `Content-Type` response header value, if present.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case("content-type"))
            .map(|header| header.value.as_str())
    }
}

fn append_header_lines(text: &mut String, headers: &[ResponseHeader]) {
    for (index, header) in headers.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str(&header.name);
        text.push_str(": ");
        text.push_str(&header.value);
    }
}

fn format_unix_ms_with_offset(unix_ms: i64, offset_secs: i32) -> Option<String> {
    let utc = DateTime::from_timestamp_millis(unix_ms)?;
    let offset = FixedOffset::east_opt(offset_secs)?;
    let local = utc.with_timezone(&offset);
    let tz = format_gmt_offset(offset_secs);
    Some(format!("{} {tz}", local.format("%b %-d, %Y, %-I:%M:%S %p")))
}

fn format_gmt_offset(offset_secs: i32) -> Cow<'static, str> {
    if offset_secs == 0 {
        return Cow::Borrowed("GMT");
    }
    let sign = if offset_secs >= 0 { '+' } else { '-' };
    let abs_secs = offset_secs.unsigned_abs();
    let hours = abs_secs / 3600;
    let minutes = (abs_secs % 3600) / 60;
    if minutes == 0 {
        Cow::Owned(format!("GMT{sign}{hours}"))
    } else {
        Cow::Owned(format!("GMT{sign}{hours}:{minutes:02}"))
    }
}

fn append_notice_args(text: &mut String, notice: fmt::Arguments<'_>) {
    let _ = write!(text, "\n\n— {notice} —");
}

fn format_byte_count(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "display-only human-readable byte size formatting"
    )]
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{} {}", one_decimal_without_rounding_up(value), UNITS[unit])
}

fn format_elapsed(elapsed: std::time::Duration) -> String {
    if elapsed < std::time::Duration::from_secs(1) {
        return format!("{} ms", elapsed.as_millis());
    }

    let seconds = elapsed.as_secs_f64();
    let (value, unit) = if seconds < 60.0 {
        (seconds, "s")
    } else if seconds < 60.0 * 60.0 {
        (seconds / 60.0, "min")
    } else if seconds < 24.0 * 60.0 * 60.0 {
        (seconds / (60.0 * 60.0), "h")
    } else if seconds < 7.0 * 24.0 * 60.0 * 60.0 {
        (seconds / (24.0 * 60.0 * 60.0), "d")
    } else {
        (seconds / (7.0 * 24.0 * 60.0 * 60.0), "wk")
    };
    format!("{} {unit}", one_decimal_without_rounding_up(value))
}

fn one_decimal_without_rounding_up(value: f64) -> String {
    format!("{:.1}", (value * 10.0).floor() / 10.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyClassification {
    Text(ResponseTextKind),
    Download,
    Unknown,
}

pub(crate) struct ResponseBodyCollector {
    classification: BodyClassification,
    charset: Option<String>,
    suggested_name: String,
    download_directory: Result<PathBuf, DownloadDirectoryError>,
    prefix: Vec<u8>,
    prefix_limit: usize,
    partial: Option<PartialDownload>,
    download_error: Option<String>,
    utf8_probe: Utf8Probe,
    body_size: u64,
}

impl ResponseBodyCollector {
    pub(crate) fn new(
        content_type: Option<&str>,
        content_disposition: Option<&str>,
        final_url: &Url,
        download_directory: Result<PathBuf, DownloadDirectoryError>,
    ) -> Self {
        let media_type = content_type.and_then(media_type);
        let classification = classify(media_type, content_disposition);
        let charset = content_type.and_then(|value| parameter(value, "charset"));
        let prefix_limit = if charset.as_deref().is_some_and(is_utf16_label) {
            RESPONSE_PREVIEW_LIMIT.saturating_mul(2).saturating_add(4)
        } else {
            RESPONSE_PREVIEW_LIMIT
        };
        let suggested_name = suggested_filename(content_disposition, final_url, media_type);

        Self {
            classification,
            charset,
            suggested_name,
            download_directory,
            prefix: Vec::new(),
            prefix_limit,
            partial: None,
            download_error: None,
            utf8_probe: Utf8Probe::default(),
            body_size: 0,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.body_size = self.body_size.saturating_add(bytes.len() as u64);
        if self.classification == BodyClassification::Unknown {
            self.utf8_probe.push(bytes);
        }

        if self.classification == BodyClassification::Download {
            self.write_download_bytes(bytes);
            return;
        }

        if let Some(partial) = self.partial.as_mut() {
            if let Err(error) = partial.write_all(bytes) {
                self.fail_download(&error);
            }
            return;
        }

        let remaining = self.prefix_limit.saturating_sub(self.prefix.len());
        if bytes.len() <= remaining {
            self.prefix.extend_from_slice(bytes);
            return;
        }

        self.flush_prefix_and_bytes_to_partial(bytes);
        self.prefix.extend_from_slice(&bytes[..remaining]);
    }

    pub(crate) fn finish(mut self) -> ResponseBody {
        if self.body_size == 0 {
            return ResponseBody::Empty;
        }

        let classification = match self.classification {
            BodyClassification::Unknown if self.utf8_probe.is_text() => {
                BodyClassification::Text(ResponseTextKind::Plain)
            }
            BodyClassification::Unknown => BodyClassification::Download,
            known => known,
        };

        if classification == BodyClassification::Download {
            self.flush_prefix_to_partial_if_needed();
            return match self.finalize_download() {
                Ok(path) => ResponseBody::Downloaded { path },
                Err(reason) => ResponseBody::DownloadFailed { reason },
            };
        }

        let kind = match classification {
            BodyClassification::Text(kind) => kind,
            BodyClassification::Download | BodyClassification::Unknown => {
                return ResponseBody::DownloadFailed {
                    reason: "The response body could not be classified.".to_owned(),
                };
            }
        };
        let source_was_truncated = self.body_size > self.prefix.len() as u64;
        let is_utf8_charset = self.charset.as_deref().is_none_or(|charset| {
            let charset = normalize_charset(charset);
            charset.eq_ignore_ascii_case("utf-8") || charset.eq_ignore_ascii_case("utf8")
        });
        let decoded = if !source_was_truncated
            && self.prefix.len() <= RESPONSE_PREVIEW_LIMIT
            && is_utf8_charset
        {
            match String::from_utf8(std::mem::take(&mut self.prefix)) {
                Ok(text) => DecodedText {
                    text,
                    truncated: false,
                    notices: Vec::new(),
                },
                Err(error) => {
                    self.prefix = error.into_bytes();
                    decode_text(&self.prefix, self.charset.as_deref(), source_was_truncated)
                }
            }
        } else {
            decode_text(&self.prefix, self.charset.as_deref(), source_was_truncated)
        };
        let needs_full_download = source_was_truncated || decoded.truncated;
        let mut saved_path = None;

        if needs_full_download {
            self.flush_prefix_to_partial_if_needed();
            if self.download_error.is_none() {
                match self.finalize_download() {
                    Ok(path) => saved_path = Some(path),
                    Err(error) => self.download_error = Some(error),
                }
            }
        } else {
            // A conservative raw-byte threshold can create a partial before a
            // contracting UTF-16 response reaches the decoded preview limit.
            self.partial.take();
        }

        let mut notices = decoded.notices;
        if let Some(error) = self.download_error {
            notices.push(format!("The full response could not be saved: {error}"));
        }
        ResponseBody::Text {
            text: decoded.text,
            kind,
            truncated: needs_full_download,
            saved_path,
            notices,
        }
    }

    fn ensure_partial(&mut self) -> Option<&mut PartialDownload> {
        if self.partial.is_none() && self.download_error.is_none() {
            let directory = match &self.download_directory {
                Ok(directory) => directory,
                Err(error) => {
                    self.download_error = Some(error.to_string());
                    return None;
                }
            };
            match PartialDownload::create(directory, &self.suggested_name) {
                Ok(partial) => self.partial = Some(partial),
                Err(error) => {
                    self.download_error = Some(format!("{}: {error}", directory.display()));
                    return None;
                }
            }
        }
        self.partial.as_mut()
    }

    fn flush_prefix_to_partial_if_needed(&mut self) {
        if self.partial.is_some() || self.download_error.is_some() {
            return;
        }
        if self.ensure_partial().is_some() {
            let write_result = self
                .partial
                .as_mut()
                .map(|partial| partial.write_all(&self.prefix));
            if let Some(Err(error)) = write_result {
                self.fail_download(&error);
            }
        }
    }

    fn flush_prefix_and_bytes_to_partial(&mut self, bytes: &[u8]) {
        if self.ensure_partial().is_some() {
            let write_result = self.partial.as_mut().map(|partial| {
                partial
                    .write_all(&self.prefix)
                    .and_then(|()| partial.write_all(bytes))
            });
            if let Some(Err(error)) = write_result {
                self.fail_download(&error);
            }
        }
    }

    fn write_download_bytes(&mut self, bytes: &[u8]) {
        let Some(partial) = self.ensure_partial() else {
            return;
        };
        if let Err(error) = partial.write_all(bytes) {
            self.fail_download(&error);
        }
    }

    fn fail_download(&mut self, error: &io::Error) {
        self.partial.take();
        self.download_error = Some(error.to_string());
    }

    fn finalize_download(&mut self) -> Result<PathBuf, String> {
        if let Some(error) = self.download_error.take() {
            return Err(error);
        }
        self.partial
            .take()
            .ok_or_else(|| "no download file was created".to_owned())?
            .finalize()
            .map_err(|error| error.to_string())
    }
}

fn classify(media_type: Option<&str>, content_disposition: Option<&str>) -> BodyClassification {
    if content_disposition.is_some_and(is_attachment) {
        return BodyClassification::Download;
    }
    let Some(media_type) = media_type else {
        return BodyClassification::Unknown;
    };
    // Check HTML/XHTML before `is_xml_media_type` / `text/` so
    // `application/xhtml+xml` continues to classify as Html.
    if crate::models::is_json_media_type(media_type) {
        BodyClassification::Text(ResponseTextKind::Json)
    } else if media_type.eq_ignore_ascii_case("text/html")
        || media_type.eq_ignore_ascii_case("application/xhtml+xml")
    {
        BodyClassification::Text(ResponseTextKind::Html)
    } else if crate::models::is_xml_media_type(media_type)
        || crate::models::starts_with_ignore_ascii_case(media_type, "text/")
    {
        BodyClassification::Text(ResponseTextKind::Plain)
    } else {
        BodyClassification::Download
    }
}

fn media_type(value: &str) -> Option<&str> {
    crate::models::bare_media_type(value)
}

fn normalize_charset(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

fn is_attachment(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("attachment"))
}

fn parameter(value: &str, wanted: &str) -> Option<String> {
    split_parameters(value).find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.trim().eq_ignore_ascii_case(wanted).then(|| {
            let value = value.trim();
            if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
                unescape_quoted(&value[1..value.len() - 1])
            } else {
                value.to_owned()
            }
        })
    })
}

fn split_parameters(value: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escaped = false;
    value
        .split(move |character| {
            if escaped {
                escaped = false;
            } else if quoted && character == '\\' {
                escaped = true;
            } else if character == '"' {
                quoted = !quoted;
            } else if character == ';' && !quoted {
                return true;
            }
            false
        })
        .skip(1)
}

fn unescape_quoted(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            output.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            output.push(character);
        }
    }
    if escaped {
        output.push('\\');
    }
    output
}

fn suggested_filename(
    content_disposition: Option<&str>,
    final_url: &Url,
    media_type: Option<&str>,
) -> String {
    let raw = content_disposition
        .and_then(filename_from_content_disposition)
        .or_else(|| {
            final_url
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .filter(|segment| !segment.is_empty())
                .map(|segment| percent_decode_str(segment).decode_utf8_lossy().into_owned())
        })
        .unwrap_or_else(|| {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let normalized_media_type = media_type.map(str::to_ascii_lowercase);
            let extension = normalized_media_type
                .as_deref()
                .and_then(mime_guess::get_mime_extensions_str)
                .and_then(|extensions| extensions.first())
                .copied()
                .unwrap_or("bin");
            format!("pakpos-response-{timestamp}.{extension}")
        });
    sanitize_filename(&raw)
}

fn filename_from_content_disposition(value: &str) -> Option<String> {
    if let Some(encoded) = parameter(value, "filename*") {
        let mut parts = encoded.splitn(3, '\'');
        let charset = parts.next().unwrap_or_default();
        let _language = parts.next();
        let encoded_value = parts.next();
        if let Some(encoded_value) = encoded_value
            && (charset.eq_ignore_ascii_case("utf-8") || charset.is_empty())
        {
            let filename = percent_decode_str(encoded_value)
                .decode_utf8_lossy()
                .into_owned();
            if !filename.trim().is_empty() {
                return Some(filename);
            }
        }
    }
    parameter(value, "filename").filter(|filename| !filename.trim().is_empty())
}

fn sanitize_filename(value: &str) -> String {
    const RESERVED_NAMES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let leaf = value.rsplit(['/', '\\']).next().unwrap_or(value);
    let mut safe = String::with_capacity(leaf.len().min(DOWNLOAD_FILENAME_BYTE_BUDGET));
    for character in leaf.chars() {
        if safe.len() >= DOWNLOAD_FILENAME_BYTE_BUDGET {
            break;
        }
        if character.is_control() || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            safe.push('_');
        } else {
            safe.push(character);
        }
    }
    let safe = safe.trim_matches([' ', '.']);
    let stem = safe.split('.').next().unwrap_or(safe);
    let reserved = RESERVED_NAMES
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name));
    if safe.is_empty() || safe == "." || safe == ".." {
        "pakpos-response.bin".to_owned()
    } else if reserved {
        format!("_{safe}")
    } else {
        safe.to_owned()
    }
}

/// Resolves the user's Linux Downloads directory from XDG `user-dirs.dirs`,
/// falling back to `$HOME/Downloads`.
///
/// # Errors
///
/// Returns [`DownloadDirectoryError`] if `HOME` is unset or empty.
pub fn system_download_directory() -> Result<PathBuf, DownloadDirectoryError> {
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(DownloadDirectoryError)?;
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| home.join(".config"), PathBuf::from);
    let configured = fs::read_to_string(config_home.join("user-dirs.dirs"))
        .ok()
        .and_then(|content| parse_download_directory(&content, &home));
    Ok(configured.unwrap_or_else(|| home.join("Downloads")))
}

fn parse_download_directory(content: &str, home: &Path) -> Option<PathBuf> {
    let value = content.lines().find_map(|line| {
        let line = line.trim();
        let value = line.strip_prefix("XDG_DOWNLOAD_DIR=")?.trim();
        Some(value.trim_matches('"'))
    })?;
    let path = if value == "$HOME" {
        home.to_path_buf()
    } else if let Some(relative) = value.strip_prefix("$HOME/") {
        home.join(relative)
    } else {
        PathBuf::from(value)
    };
    path.is_absolute().then_some(path)
}

struct PartialDownload {
    file: File,
    partial_path: PathBuf,
    finalized: bool,
    directory: PathBuf,
    filename: String,
}

impl PartialDownload {
    fn create(directory: &Path, filename: &str) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        for _ in 0..100 {
            let partial_path = directory.join(format!(".{filename}.{}.part", Uuid::new_v4()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial_path)
            {
                Ok(file) => {
                    return Ok(Self {
                        file,
                        partial_path,
                        finalized: false,
                        directory: directory.to_path_buf(),
                        filename: filename.to_owned(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique partial download",
        ))
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn finalize(mut self) -> io::Result<PathBuf> {
        self.file.flush()?;
        self.file.sync_all()?;
        for suffix in 0..10_000 {
            let filename = filename_with_suffix(&self.filename, suffix);
            let final_path = self.directory.join(filename.as_ref());
            // A hard link fails atomically when the destination exists, avoiding
            // the check-then-rename race that could overwrite another download.
            match fs::hard_link(&self.partial_path, &final_path) {
                Ok(()) => {
                    fs::remove_file(&self.partial_path)?;
                    self.finalized = true;
                    return Ok(final_path);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not choose a collision-free download name",
        ))
    }
}

impl Drop for PartialDownload {
    fn drop(&mut self) {
        if !self.finalized {
            let _ = fs::remove_file(&self.partial_path);
        }
    }
}

fn filename_with_suffix(filename: &str, suffix: usize) -> Cow<'_, str> {
    if suffix == 0 {
        return Cow::Borrowed(filename);
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(filename);
    let extension = path.extension().and_then(|value| value.to_str());
    match extension {
        Some(extension) => Cow::Owned(format!("{stem} ({suffix}).{extension}")),
        None => Cow::Owned(format!("{stem} ({suffix})")),
    }
}

#[derive(Default)]
struct Utf8Probe {
    carry: [u8; 4],
    carry_len: usize,
    valid: bool,
    initialized: bool,
    has_binary_control: bool,
}

impl Utf8Probe {
    fn push(&mut self, bytes: &[u8]) {
        if !self.initialized {
            self.valid = true;
            self.initialized = true;
        }
        self.has_binary_control |= bytes
            .iter()
            .any(|byte| matches!(*byte, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f));
        if !self.valid {
            return;
        }

        let mut input = bytes;
        if self.carry_len != 0 {
            let needed = utf8_sequence_length(self.carry[0]).saturating_sub(self.carry_len);
            let taken = needed.min(input.len());
            self.carry[self.carry_len..self.carry_len + taken].copy_from_slice(&input[..taken]);
            self.carry_len += taken;
            input = &input[taken..];
            if self.carry_len < utf8_sequence_length(self.carry[0]) {
                return;
            }
            if std::str::from_utf8(&self.carry[..self.carry_len]).is_err() {
                self.valid = false;
                return;
            }
            self.carry_len = 0;
        }

        if let Err(error) = std::str::from_utf8(input) {
            if error.error_len().is_some() {
                self.valid = false;
            } else {
                let remaining = &input[error.valid_up_to()..];
                self.carry[..remaining.len()].copy_from_slice(remaining);
                self.carry_len = remaining.len();
            }
        }
    }

    const fn is_text(&self) -> bool {
        self.valid && self.carry_len == 0 && !self.has_binary_control
    }
}

const fn utf8_sequence_length(first: u8) -> usize {
    match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Utf16Endianness {
    Little,
    Big,
}

struct DecodedText {
    text: String,
    truncated: bool,
    notices: Vec<String>,
}

fn decode_text(bytes: &[u8], charset: Option<&str>, source_truncated: bool) -> DecodedText {
    let normalized = charset.map(|value| normalize_charset(value).to_ascii_lowercase());
    let mut notices = Vec::new();
    let (text, output_truncated, replacements) = match normalized.as_deref() {
        None | Some("utf-8" | "utf8") => decode_utf8(bytes, source_truncated),
        Some("us-ascii" | "ascii") => decode_ascii(bytes),
        Some("iso-8859-1" | "iso8859-1" | "latin1" | "latin-1") => decode_latin1(bytes),
        Some("windows-1252" | "cp1252") => decode_windows_1252(bytes),
        Some("utf-16" | "utf-16le") => {
            decode_utf16(bytes, Utf16Endianness::Little, source_truncated)
        }
        Some("utf-16be") => decode_utf16(bytes, Utf16Endianness::Big, source_truncated),
        Some(unsupported) => {
            notices.push(format!(
                "Unsupported charset ‘{unsupported}’; displayed as UTF-8"
            ));
            decode_utf8(bytes, source_truncated)
        }
    };
    if replacements {
        notices.push("Invalid byte sequences were replaced while decoding".to_owned());
    }
    DecodedText {
        text,
        truncated: source_truncated || output_truncated,
        notices,
    }
}

fn is_utf16_label(value: &str) -> bool {
    let trimmed = normalize_charset(value);
    trimmed.eq_ignore_ascii_case("utf-16")
        || trimmed.eq_ignore_ascii_case("utf-16le")
        || trimmed.eq_ignore_ascii_case("utf-16be")
}

fn decode_utf8(bytes: &[u8], source_truncated: bool) -> (String, bool, bool) {
    let mut output = String::with_capacity(bytes.len().min(RESPONSE_PREVIEW_LIMIT));
    let mut position = 0;
    let mut replacements = false;
    let mut truncated = false;
    while position < bytes.len() {
        match std::str::from_utf8(&bytes[position..]) {
            Ok(valid) => {
                truncated |= !push_str_bounded(&mut output, valid);
                break;
            }
            Err(error) => {
                let valid_end = position + error.valid_up_to();
                let valid = std::str::from_utf8(&bytes[position..valid_end]).unwrap_or_default();
                if !push_str_bounded(&mut output, valid) {
                    truncated = true;
                    break;
                }
                position = valid_end;
                match error.error_len() {
                    Some(length) => {
                        replacements = true;
                        if !push_char_bounded(&mut output, '\u{fffd}') {
                            truncated = true;
                            break;
                        }
                        position += length;
                    }
                    None if source_truncated => {
                        truncated = true;
                        break;
                    }
                    None => {
                        replacements = true;
                        let _ = push_char_bounded(&mut output, '\u{fffd}');
                        break;
                    }
                }
            }
        }
    }
    (output, truncated, replacements)
}

fn decode_ascii(bytes: &[u8]) -> (String, bool, bool) {
    let mut output = String::with_capacity(bytes.len().min(RESPONSE_PREVIEW_LIMIT));
    let mut replacements = false;
    let mut truncated = false;
    for byte in bytes {
        let character = if byte.is_ascii() {
            char::from(*byte)
        } else {
            replacements = true;
            '\u{fffd}'
        };
        if !push_char_bounded(&mut output, character) {
            truncated = true;
            break;
        }
    }
    (output, truncated, replacements)
}

fn decode_latin1(bytes: &[u8]) -> (String, bool, bool) {
    decode_single_byte(bytes, char::from)
}

fn decode_windows_1252(bytes: &[u8]) -> (String, bool, bool) {
    const SPECIAL: [char; 32] = [
        '€', '\u{0081}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{008d}', 'Ž',
        '\u{008f}', '\u{0090}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ',
        '\u{009d}', 'ž', 'Ÿ',
    ];
    decode_single_byte(bytes, |byte| {
        if (0x80..=0x9f).contains(&byte) {
            SPECIAL[(byte - 0x80) as usize]
        } else {
            char::from(byte)
        }
    })
}

fn decode_single_byte(bytes: &[u8], decode: impl Fn(u8) -> char) -> (String, bool, bool) {
    let mut output = String::with_capacity(bytes.len().min(RESPONSE_PREVIEW_LIMIT));
    let mut truncated = false;
    for byte in bytes {
        if !push_char_bounded(&mut output, decode(*byte)) {
            truncated = true;
            break;
        }
    }
    (output, truncated, false)
}

fn decode_utf16(
    bytes: &[u8],
    default_endianness: Utf16Endianness,
    source_truncated: bool,
) -> (String, bool, bool) {
    let mut output = String::with_capacity(bytes.len().min(RESPONSE_PREVIEW_LIMIT));
    let mut replacements = false;
    let mut truncated = false;
    let mut index = 0;
    let mut endianness = default_endianness;
    if bytes.starts_with(&[0xfe, 0xff]) {
        endianness = Utf16Endianness::Big;
        index = 2;
    } else if bytes.starts_with(&[0xff, 0xfe]) {
        endianness = Utf16Endianness::Little;
        index = 2;
    }

    while index + 1 < bytes.len() {
        let first = read_u16([bytes[index], bytes[index + 1]], endianness);
        index += 2;
        let character = if (0xd800..=0xdbff).contains(&first) {
            if index + 1 < bytes.len() {
                let second = read_u16([bytes[index], bytes[index + 1]], endianness);
                if (0xdc00..=0xdfff).contains(&second) {
                    index += 2;
                    char::from_u32(
                        0x10000 + (u32::from(first - 0xd800) << 10) + u32::from(second - 0xdc00),
                    )
                    .unwrap_or('\u{fffd}')
                } else {
                    replacements = true;
                    '\u{fffd}'
                }
            } else if source_truncated {
                truncated = true;
                break;
            } else {
                replacements = true;
                '\u{fffd}'
            }
        } else if (0xdc00..=0xdfff).contains(&first) {
            replacements = true;
            '\u{fffd}'
        } else {
            char::from_u32(u32::from(first)).unwrap_or('\u{fffd}')
        };
        if !push_char_bounded(&mut output, character) {
            truncated = true;
            break;
        }
    }
    if index < bytes.len() && !source_truncated {
        replacements = true;
        let _ = push_char_bounded(&mut output, '\u{fffd}');
    }
    (output, truncated, replacements)
}

const fn read_u16(pair: [u8; 2], endianness: Utf16Endianness) -> u16 {
    match endianness {
        Utf16Endianness::Little => u16::from_le_bytes(pair),
        Utf16Endianness::Big => u16::from_be_bytes(pair),
    }
}

fn push_str_bounded(output: &mut String, value: &str) -> bool {
    let remaining = RESPONSE_PREVIEW_LIMIT.saturating_sub(output.len());
    if value.len() <= remaining {
        output.push_str(value);
        return true;
    }
    let mut end = remaining;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    output.push_str(&value[..end]);
    false
}

fn push_char_bounded(output: &mut String, value: char) -> bool {
    if output.len().saturating_add(value.len_utf8()) > RESPONSE_PREVIEW_LIMIT {
        return false;
    }
    output.push(value);
    true
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    fn test_directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!("pakpos-response-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }

    fn collector(
        content_type: Option<&str>,
        disposition: Option<&str>,
        directory: &Path,
    ) -> ResponseBodyCollector {
        ResponseBodyCollector::new(
            content_type,
            disposition,
            &Url::parse("https://example.com/files/fallback.dat").unwrap(),
            Ok(directory.to_path_buf()),
        )
    }

    #[test]
    fn only_in_memory_text_and_empty_responses_are_persistable() {
        let response = |body| ResponseData {
            status: 200,
            reason: "OK".into(),
            elapsed: std::time::Duration::default(),
            body_size: 0,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body,
        };

        assert!(response(ResponseBody::Empty).is_persistable());
        assert!(
            response(ResponseBody::Text {
                text: "hello".into(),
                kind: ResponseTextKind::Plain,
                truncated: false,
                saved_path: None,
                notices: Vec::new(),
            })
            .is_persistable()
        );
        assert!(
            !response(ResponseBody::Text {
                text: "preview".into(),
                kind: ResponseTextKind::Plain,
                truncated: true,
                saved_path: Some(PathBuf::from("response.txt")),
                notices: Vec::new(),
            })
            .is_persistable()
        );
        assert!(
            !response(ResponseBody::Downloaded {
                path: PathBuf::from("response.bin"),
            })
            .is_persistable()
        );
    }

    #[test]
    fn complete_utf8_reuses_the_collected_buffer_and_display_borrows_it() {
        let directory = test_directory();
        let mut collector = collector(Some("text/plain; charset=UTF-8"), None, &directory);
        collector.push("hello 🌍".as_bytes());
        let pointer = collector.prefix.as_ptr();
        let body = collector.finish();
        let ResponseBody::Text { text, .. } = &body else {
            panic!("text expected");
        };
        assert_eq!(pointer, text.as_ptr());
        let response = ResponseData {
            status: 200,
            reason: "OK".into(),
            elapsed: std::time::Duration::default(),
            body_size: text.len() as u64,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body,
        };
        assert_matches!(response.display_body(), Cow::Borrowed("hello 🌍"));
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn finds_the_content_type_header_case_insensitively() {
        let response = ResponseData {
            status: 200,
            reason: "OK".into(),
            elapsed: std::time::Duration::default(),
            body_size: 0,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: vec![ResponseHeader {
                name: "Content-Type".into(),
                value: "application/json; charset=utf-8".into(),
            }],
            body: ResponseBody::Empty,
        };

        assert_eq!(
            response.content_type(),
            Some("application/json; charset=utf-8")
        );
    }

    #[test]
    fn formats_response_time_across_units() {
        assert_eq!(
            format_elapsed(std::time::Duration::from_millis(999)),
            "999 ms"
        );
        assert_eq!(
            format_elapsed(std::time::Duration::from_millis(1_500)),
            "1.5 s"
        );
        assert_eq!(
            format_elapsed(std::time::Duration::from_secs(90)),
            "1.5 min"
        );
        assert_eq!(format_elapsed(std::time::Duration::from_mins(90)), "1.5 h");
        assert_eq!(format_elapsed(std::time::Duration::from_hours(36)), "1.5 d");
        assert_eq!(
            format_elapsed(std::time::Duration::from_hours(252)),
            "1.5 wk"
        );
    }

    #[test]
    fn formats_response_size_across_units() {
        assert_eq!(format_byte_count(1023), "1023 B");
        assert_eq!(format_byte_count(1536), "1.5 KB");
        assert_eq!(format_byte_count(1_572_864), "1.5 MB");
        assert_eq!(format_byte_count(1_610_612_736), "1.5 GB");
        assert_eq!(format_byte_count(1_649_267_441_664), "1.5 TB");
    }

    #[test]
    fn utf8_probe_handles_every_split_of_multibyte_characters() {
        let bytes = "a¢€🌍z".as_bytes();
        for split in 0..=bytes.len() {
            let mut probe = Utf8Probe::default();
            probe.push(&bytes[..split]);
            probe.push(&bytes[split..]);
            assert!(probe.is_text(), "split {split}");
        }
        let mut probe = Utf8Probe::default();
        for byte in bytes {
            probe.push(std::slice::from_ref(byte));
        }
        assert!(probe.is_text());
        let mut probe = Utf8Probe::default();
        probe.push(&[0xf0]);
        probe.push(&[0x80, 0x80, 0x80]);
        assert!(!probe.is_text());
    }

    #[test]
    fn classifies_and_formats_json() {
        let directory = test_directory();
        let mut collector = collector(
            Some("Application/Problem+JSON; charset=utf-8"),
            None,
            &directory,
        );
        collector.push(br#"{"ok":true}"#);
        let response = ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::ZERO,
            body_size: 11,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body: collector.finish(),
        };
        assert_eq!(response.display_body(), "{\n  \"ok\": true\n}");
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn formats_single_line_html_previews_and_keeps_the_original_response() {
        let directory = test_directory();
        let source = "<!doctype html><html><head><meta charset=utf-8></head><body><h1>Hello 🌍</h1><p>one<br>two</p></body></html>";
        for content_type in ["Text/HTML; charset=utf-8", "application/xhtml+xml"] {
            let mut collector = collector(Some(content_type), None, &directory);
            collector.push(source.as_bytes());
            let response = ResponseData {
                status: 200,
                reason: "OK".to_owned(),
                elapsed: std::time::Duration::ZERO,
                body_size: source.len() as u64,
                info: ResponseInfo::default(),
                request_headers: Vec::new(),
                headers: Vec::new(),
                body: collector.finish(),
            };
            let displayed = response.display_body();
            assert!(displayed.starts_with("<!doctype html>\n<html>\n  <head>"));
            assert!(displayed.contains("\n    <h1>Hello 🌍</h1>\n    <p>one<br>two</p>"));
            let ResponseBody::Text { text, kind, .. } = &response.body else {
                panic!("expected HTML text");
            };
            assert_eq!(*kind, ResponseTextKind::Html);
            assert_eq!(text, source);
            assert_eq!(response.body_size, source.len() as u64);
            assert!(response.is_persistable());
        }
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn keeps_multiline_and_truncated_html_as_raw_source() {
        let source = "<div>\n  <p>Already readable</p>\n</div>";
        let mut response = ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::ZERO,
            body_size: source.len() as u64,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body: ResponseBody::Text {
                text: source.to_owned(),
                kind: ResponseTextKind::Html,
                truncated: false,
                saved_path: None,
                notices: Vec::new(),
            },
        };
        assert_matches!(response.display_body(), Cow::Borrowed(_));
        assert_eq!(response.display_body(), source);
        let truncated_source = "<div><p>Partial response</p>";
        response.body = ResponseBody::Text {
            text: truncated_source.to_owned(),
            kind: ResponseTextKind::Html,
            truncated: true,
            saved_path: None,
            notices: vec!["decoded charset notice".to_owned()],
        };
        let displayed = response.display_body();
        assert!(displayed.starts_with(truncated_source));
        assert!(displayed.contains("Preview stopped at 5 MiB"));
        assert!(displayed.contains("decoded charset notice"));
    }

    #[test]
    fn classifies_xml_media_types_as_readable_text() {
        let directory = test_directory();
        for content_type in ["application/xml", "application/soap+xml", "text/xml"] {
            let mut collector = collector(Some(content_type), None, &directory);
            collector.push(b"<message>hello</message>");
            let ResponseBody::Text { text, .. } = collector.finish() else {
                panic!("expected {content_type} to remain readable");
            };
            assert_eq!(text, "<message>hello</message>");
        }
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn malformed_json_stays_visible_with_an_error() {
        let directory = test_directory();
        let mut collector = collector(Some("application/json"), None, &directory);
        collector.push(b"{nope}");
        let body = collector.finish();
        let response = ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::ZERO,
            body_size: 6,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body,
        };
        let displayed = response.display_body();
        assert!(displayed.starts_with("{nope}"));
        assert!(displayed.contains("Invalid JSON"));
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn decodes_declared_charsets_and_discloses_replacements() {
        let directory = test_directory();
        let mut latin = collector(Some("text/plain; charset=iso-8859-1"), None, &directory);
        latin.push(b"caf\xe9");
        let ResponseBody::Text { text, notices, .. } = latin.finish() else {
            panic!("expected text");
        };
        assert_eq!(text, "café");
        assert_eq!(notices, Vec::<String>::new());

        let mut utf8 = collector(Some("text/plain; charset=utf-8"), None, &directory);
        utf8.push(b"bad \xff text");
        let ResponseBody::Text { text, notices, .. } = utf8.finish() else {
            panic!("expected text");
        };
        assert_eq!(text, "bad � text");
        assert!(notices.iter().any(|notice| notice.contains("replaced")));
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn missing_content_type_uses_utf8_and_control_byte_detection() {
        let directory = test_directory();
        let mut text = collector(None, None, &directory);
        text.push("héllo".as_bytes());
        assert_matches!(text.finish(), ResponseBody::Text { .. });

        let mut binary = collector(None, None, &directory);
        binary.push(b"PNG\0bytes");
        let ResponseBody::Downloaded { path } = binary.finish() else {
            panic!("expected download");
        };
        assert_eq!(fs::read(&path).unwrap(), b"PNG\0bytes");
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn attachment_names_are_sanitized_and_never_overwritten() {
        let directory = test_directory();
        fs::write(directory.join("secret.txt"), b"existing").unwrap();

        let mut collector = collector(
            Some("text/plain"),
            Some("attachment; filename=\"../../secret.txt\""),
            &directory,
        );
        collector.push(b"new bytes");
        let ResponseBody::Downloaded { path } = collector.finish() else {
            panic!("expected download");
        };
        assert_eq!(path.file_name().unwrap(), "secret (1).txt");
        assert_eq!(fs::read(directory.join("secret.txt")).unwrap(), b"existing");
        assert_eq!(fs::read(&path).unwrap(), b"new bytes");
        fs::remove_file(path).unwrap();
        fs::remove_file(directory.join("secret.txt")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn oversized_text_keeps_a_bounded_preview_and_full_file() {
        let directory = test_directory();
        let bytes = vec![b'a'; RESPONSE_PREVIEW_LIMIT + 32];
        let mut collector = collector(Some("text/plain"), None, &directory);
        for chunk in bytes.chunks(64 * 1024) {
            collector.push(chunk);
        }
        let ResponseBody::Text {
            text,
            truncated,
            saved_path: Some(path),
            ..
        } = collector.finish()
        else {
            panic!("expected saved text preview");
        };
        assert_eq!(text.len(), RESPONSE_PREVIEW_LIMIT);
        assert!(truncated);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!fs::read_dir(&directory).unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "part")
        }));
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn abandoned_download_removes_its_partial_file() {
        let directory = test_directory();
        let mut collector = collector(Some("application/octet-stream"), None, &directory);
        collector.push(b"partial bytes");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        drop(collector);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn download_failure_is_returned_as_response_body_state() {
        let directory = test_directory();
        let unusable_path = directory.join("not-a-directory");
        fs::write(&unusable_path, b"file").unwrap();
        let mut collector = ResponseBodyCollector::new(
            Some("application/octet-stream"),
            None,
            &Url::parse("https://example.com/file.bin").unwrap(),
            Ok(unusable_path),
        );
        collector.push(b"bytes");
        assert_matches!(collector.finish(), ResponseBody::DownloadFailed { .. });
        fs::remove_file(directory.join("not-a-directory")).unwrap();
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn filename_star_accepts_any_language_tag() {
        assert_eq!(
            filename_from_content_disposition(
                "attachment; filename=plain.txt; filename*=UTF-8'id'ringkasan%20api.txt"
            )
            .as_deref(),
            Some("ringkasan api.txt")
        );
    }

    #[test]
    fn parses_xdg_download_directory() {
        let home = Path::new("/home/tester");
        assert_eq!(
            parse_download_directory("XDG_DOWNLOAD_DIR=\"$HOME/Unduhan\"\n", home),
            Some(PathBuf::from("/home/tester/Unduhan"))
        );
    }

    #[test]
    fn formats_sent_timestamp_with_timezone_offsets() {
        // 2026-12-01T07:33:44Z = 2026-12-01 14:33:44 GMT+7
        let unix_ms = 1_796_110_424_000_i64;
        assert_eq!(
            format_unix_ms_with_offset(unix_ms, 7 * 3600).as_deref(),
            Some("Dec 1, 2026, 2:33:44 PM GMT+7")
        );
        assert_eq!(
            format_unix_ms_with_offset(unix_ms, 0).as_deref(),
            Some("Dec 1, 2026, 7:33:44 AM GMT")
        );
        assert_eq!(
            format_unix_ms_with_offset(unix_ms, -5 * 3600).as_deref(),
            Some("Dec 1, 2026, 2:33:44 AM GMT-5")
        );
        assert_eq!(
            format_unix_ms_with_offset(unix_ms, 5 * 3600 + 30 * 60).as_deref(),
            Some("Dec 1, 2026, 1:03:44 PM GMT+5:30")
        );
    }

    #[test]
    fn formats_headers_summary_across_info_request_and_response_sections() {
        let response = ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::ZERO,
            body_size: 0,
            info: ResponseInfo {
                sent_at_unix_ms: None,
                request_url: Some("https://httpbin.org/get?tag=one".to_owned()),
                remote_addr: Some("54.172.45.38:443".to_owned()),
                http_version: Some("HTTP/2".to_owned()),
            },
            request_headers: vec![
                ResponseHeader {
                    name: "accept".to_owned(),
                    value: "*/*".to_owned(),
                },
                ResponseHeader {
                    name: "x-empty-value".to_owned(),
                    value: String::new(),
                },
            ],
            headers: vec![ResponseHeader {
                name: "content-type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: ResponseBody::Empty,
        };
        assert_eq!(
            response.display_headers_summary(),
            concat!(
                "Info\n",
                "Request URL: https://httpbin.org/get?tag=one\n",
                "Remote Address: 54.172.45.38:443\n",
                "Version: HTTP/2\n\n",
                "Request Headers\n",
                "accept: */*\n",
                "x-empty-value: \n\n",
                "Response Headers\n",
                "content-type: application/json",
            )
        );
        assert!(!response.info.is_empty());

        let empty = ResponseData {
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            ..response
        };
        assert!(empty.info.is_empty());
        assert_eq!(empty.display_headers_summary(), "");
    }

    #[test]
    fn formats_status_elapsed_body_size_and_summary_labels() {
        let response = ResponseData {
            status: 201,
            reason: "Created".to_owned(),
            elapsed: std::time::Duration::from_millis(1250),
            body_size: 2048,
            info: ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body: ResponseBody::Empty,
        };
        assert_eq!(response.status_label(), "201 Created");
        assert_eq!(response.elapsed_label(), "1.2 s");
        assert_eq!(response.body_size_label(), "2.0 KB");
        assert_eq!(response.summary(), "201 Created  •  1.2 s  •  2.0 KB");

        let without_reason = ResponseData {
            status: 204,
            reason: "   ".to_owned(),
            elapsed: std::time::Duration::from_millis(42),
            body_size: 0,
            ..response
        };
        assert_eq!(without_reason.status_label(), "204");
        assert_eq!(without_reason.elapsed_label(), "42 ms");
        assert_eq!(without_reason.body_size_label(), "0 B");
        assert_eq!(without_reason.summary(), "204  •  42 ms  •  0 B");
    }
}
