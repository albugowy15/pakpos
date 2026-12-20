//! HTTP request domain model and send-time validation.
//!
//! The same [`Request`] value is used by the editor, persistence, cURL/Postman
//! conversion, and network adapter. It is intentionally permissive while the
//! user edits; [`Request::validated`] is the boundary that rejects incomplete or
//! unsafe values, removes disabled placeholder rows, and produces sendable data.
//!
//! Query param, header, URL-form, and multipart vectors preserve order, duplicates,
//! and enabled state. Textual request bodies are stored as source text rather than
//! parsed values so formatting survives round trips and JSON validation does not
//! require a second payload-sized copy.

use std::{borrow::Cow, fmt, path::PathBuf};

pub use reqwest::Method;
use reqwest::{
    Url,
    header::{HeaderName, HeaderValue},
};
use serde::Deserialize;
use thiserror::Error;

use crate::config::{DEFAULT_ACCEPT, DEFAULT_USER_AGENT, SUPPORTED_METHODS};

/// Parses an HTTP method string and verifies it is in [`SUPPORTED_METHODS`].
///
/// # Errors
///
/// Returns [`ValidationError::UnsupportedMethod`] if `value` is not a valid
/// HTTP method or is not supported by Pakpos.
///
/// # Examples
///
/// ```
/// use pakpos::models::{Method, parse_supported_method};
///
/// assert_eq!(parse_supported_method("POST"), Ok(Method::POST));
/// assert!(parse_supported_method("TRACE").is_err());
/// ```
pub fn parse_supported_method(value: &str) -> Result<Method, ValidationError> {
    value
        .parse::<Method>()
        .ok()
        .filter(|method| SUPPORTED_METHODS.contains(method))
        .ok_or_else(|| ValidationError::UnsupportedMethod(value.to_owned()))
}

/// An enabled/disabled key-value row shared by query params, HTTP headers, and URL-encoded form fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyValue {
    /// Whether this row is included when sending or exporting the request.
    pub enabled: bool,
    /// Parameter, header, or form field name.
    pub name: String,
    /// Parameter, header, or form field value.
    pub value: String,
}

impl KeyValue {
    /// Creates an enabled key-value row.
    #[must_use]
    pub fn enabled(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            enabled: true,
            name: name.into(),
            value: value.into(),
        }
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.name.trim().is_empty() && self.value.is_empty()
    }

    /// URL-encoded form fields intentionally preserve whitespace-only field
    /// names, unlike query params and headers.
    pub(crate) const fn is_blank_field(&self) -> bool {
        self.name.is_empty() && self.value.is_empty()
    }
}

/// Controls whether multipart file paths are checked against the local filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultipartFileCheck {
    /// Verify each enabled multipart file path exists, is a regular file, and can be opened.
    VerifyOnDisk,
    /// Skip disk checks (used when importing commands whose files may be reselected later).
    SkipDiskCheck,
}

/// Discriminant identifying the active [`RequestBody`] mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BodyMode {
    /// No request body.
    #[default]
    None,
    /// Raw JSON text body (`application/json`).
    Json,
    /// Raw XML text body (`application/xml`).
    Xml,
    /// URL-encoded form key-value pairs (`application/x-www-form-urlencoded`).
    FormUrlEncoded,
    /// Multipart form fields including text and file parts (`multipart/form-data`).
    Multipart,
    /// Raw plain-text body (`text/plain`).
    Text,
}

impl BodyMode {
    /// All body modes in UI presentation order.
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Json,
        Self::Xml,
        Self::FormUrlEncoded,
        Self::Multipart,
        Self::Text,
    ];

    /// Returns the stable SQLite storage identifier for this body mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Json => "json",
            Self::Xml => "xml",
            Self::FormUrlEncoded => "form_urlencoded",
            Self::Multipart => "multipart",
            Self::Text => "text",
        }
    }

    /// Parses a SQLite body-mode identifier back into a [`BodyMode`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "json" => Some(Self::Json),
            "xml" => Some(Self::Xml),
            "form_urlencoded" => Some(Self::FormUrlEncoded),
            "multipart" => Some(Self::Multipart),
            "text" => Some(Self::Text),
            _ => None,
        }
    }

    /// Returns the human-readable UI label for this body mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::FormUrlEncoded => "Form Url Encoded",
            Self::Multipart => "Form Multipart",
            Self::Text => "Plain Text",
        }
    }

    /// Returns the [`BodyMode`] corresponding to `body`.
    #[must_use]
    pub const fn from_body(body: &RequestBody) -> Self {
        body.mode()
    }

    /// Default `Content-Type` header value sent when a request body mode has a
    /// static media type and no manual `Content-Type` header is configured.
    #[must_use]
    pub const fn default_content_type(self) -> Option<&'static str> {
        match self {
            Self::None | Self::Multipart => None,
            Self::Json => Some("application/json"),
            Self::Xml => Some("application/xml"),
            Self::FormUrlEncoded => Some("application/x-www-form-urlencoded"),
            Self::Text => Some("text/plain"),
        }
    }
}

/// A default HTTP header automatically sent by Pakpos.
///
/// Overridable defaults (`Accept` and static body `Content-Type`) are marked
/// `overridden` when an enabled request header supplies the same name
/// (case-insensitively). `User-Agent` is always sent as `pakpos` and cannot be
/// overridden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultHeader {
    /// Canonical header name.
    pub name: &'static str,
    /// Automatic header value.
    pub value: &'static str,
    /// Whether an enabled user header overrides this default.
    pub overridden: bool,
}

/// Computes the default HTTP headers Pakpos displays and sends automatically
/// for `body_mode`.
///
/// Overridable entries (`Accept` and static body `Content-Type`) are marked
/// `overridden` when an enabled header name in `enabled_header_names` matches
/// case-insensitively.
#[must_use]
pub fn default_headers<S: AsRef<str>>(
    body_mode: BodyMode,
    enabled_header_names: impl IntoIterator<Item = S>,
) -> Vec<DefaultHeader> {
    let mut has_accept = false;
    let mut has_content_type = false;

    for name in enabled_header_names {
        let name = name.as_ref();
        if name.trim().is_empty() {
            continue;
        }
        if name.eq_ignore_ascii_case("accept") {
            has_accept = true;
        } else if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
    }

    let mut headers = Vec::with_capacity(3);
    headers.push(DefaultHeader {
        name: "User-Agent",
        value: DEFAULT_USER_AGENT,
        overridden: false,
    });
    headers.push(DefaultHeader {
        name: "Accept",
        value: DEFAULT_ACCEPT,
        overridden: has_accept,
    });
    match body_mode {
        BodyMode::None => {}
        BodyMode::Multipart => {
            headers.push(DefaultHeader {
                name: "Content-Type",
                value: "multipart/form-data; boundary=<auto>",
                overridden: false,
            });
        }
        other => {
            if let Some(content_type) = other.default_content_type() {
                headers.push(DefaultHeader {
                    name: "Content-Type",
                    value: content_type,
                    overridden: has_content_type,
                });
            }
        }
    }
    headers
}

/// Request payload variants supported by Pakpos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RequestBody {
    /// No body sent.
    #[default]
    None,
    /// Raw JSON source text.
    Json(String),
    /// Raw XML source text.
    Xml(String),
    /// URL-encoded form key-value rows.
    FormUrlEncoded(Vec<KeyValue>),
    /// Raw plain-text payload.
    Text(String),
    /// Multipart form fields containing text values or local file paths.
    Multipart(Vec<MultipartField>),
}

impl RequestBody {
    /// Returns the [`BodyMode`] discriminant for this request body.
    #[must_use]
    pub const fn mode(&self) -> BodyMode {
        match self {
            Self::None => BodyMode::None,
            Self::Json(_) => BodyMode::Json,
            Self::Xml(_) => BodyMode::Xml,
            Self::FormUrlEncoded(_) => BodyMode::FormUrlEncoded,
            Self::Text(_) => BodyMode::Text,
            Self::Multipart(_) => BodyMode::Multipart,
        }
    }
}

/// Value stored in a single multipart form field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultipartValue {
    /// UTF-8 text field value.
    Text(String),
    /// Local filesystem path streamed during upload.
    File(PathBuf),
}

/// A single row in a `multipart/form-data` request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartField {
    /// Whether this field is included when sending or exporting the request.
    pub enabled: bool,
    /// Form part field name.
    pub name: String,
    /// Text value or local file path.
    pub value: MultipartValue,
}

impl MultipartField {
    /// Creates an enabled text multipart field.
    #[must_use]
    pub fn text(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            enabled: true,
            name: name.into(),
            value: MultipartValue::Text(value.into()),
        }
    }

    /// Creates an enabled file multipart field.
    #[must_use]
    pub fn file(name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            name: name.into(),
            value: MultipartValue::File(path.into()),
        }
    }

    fn is_blank(&self) -> bool {
        self.name.trim().is_empty()
            && match &self.value {
                MultipartValue::Text(value) => value.is_empty(),
                MultipartValue::File(path) => path.as_os_str().is_empty(),
            }
    }
}

/// A request as edited and persisted by Pakpos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, or `HEAD`).
    pub method: Method,
    /// Base URL as entered by the user.
    pub url: String,
    /// Ordered query parameter rows appended on send/export when enabled.
    pub params: Vec<KeyValue>,
    /// Ordered HTTP header rows.
    pub headers: Vec<KeyValue>,
    /// Active request body payload.
    pub body: RequestBody,
}

impl Request {
    /// Returns the default headers Pakpos sends for this request alongside
    /// whether each one is overridden by an enabled header row.
    #[must_use]
    pub fn default_headers(&self) -> Vec<DefaultHeader> {
        default_headers(
            self.body.mode(),
            self.headers
                .iter()
                .filter(|header| header.enabled && !header.is_blank())
                .map(|header| header.name.as_str()),
        )
    }

    /// Validates this request and normalizes it in place for HTTP execution.
    ///
    /// Trims leading/trailing whitespace from `url` and strips disabled or
    /// blank placeholder rows without cloning large request bodies.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] if the method, URL, enabled query params,
    /// enabled headers, JSON syntax, or multipart file paths are invalid.
    ///
    /// # Examples
    ///
    /// ```
    /// use pakpos::models::{KeyValue, Request};
    ///
    /// let request = Request {
    ///     url: "  https://example.com/items  ".to_owned(),
    ///     params: vec![KeyValue::enabled("page", "1")],
    ///     ..Request::default()
    /// };
    /// let validated = request.validated().unwrap();
    /// assert_eq!(validated.url, "https://example.com/items");
    /// ```
    pub fn validated(mut self) -> Result<Self, ValidationError> {
        self.check(MultipartFileCheck::VerifyOnDisk)?;
        // Trim in place so validating a large request does not clone its URL or
        // body merely to normalize the send-time representation.
        let start = self.url.len() - self.url.trim_start().len();
        let end = self.url.trim_end().len();
        self.url.truncate(end);
        self.url.drain(..start);
        self.params
            .retain(|param| param.enabled && !param.is_blank());
        self.headers
            .retain(|header| header.enabled && !header.is_blank());
        match &mut self.body {
            RequestBody::Multipart(fields) => {
                fields.retain(|field| field.enabled && !field.is_blank());
            }
            RequestBody::FormUrlEncoded(fields) => {
                fields.retain(|field| field.enabled && !field.is_blank_field());
            }
            RequestBody::None
            | RequestBody::Json(_)
            | RequestBody::Xml(_)
            | RequestBody::Text(_) => {}
        }
        Ok(self)
    }

    /// Returns the trimmed request URL with enabled, non-blank query parameters
    /// appended as URL search params.
    ///
    /// When no query parameters are active, returns the trimmed URL verbatim
    /// without rewriting existing query encoding or allocating.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] if the URL is missing, malformed, uses an
    /// unsupported scheme, or an enabled query parameter is missing a name.
    pub fn resolved_url(&self) -> Result<Cow<'_, str>, ValidationError> {
        let entered_url = self.url.trim();
        let mut parsed = parse_validated_url(entered_url)?;
        let has_active_params = validate_params(&self.params)?;
        if !has_active_params {
            return Ok(Cow::Borrowed(entered_url));
        }
        {
            let mut query_pairs = parsed.query_pairs_mut();
            for param in &self.params {
                if param.enabled && !param.is_blank() {
                    query_pairs.append_pair(&param.name, &param.value);
                }
            }
        }
        Ok(Cow::Owned(parsed.into()))
    }

    pub(crate) fn try_for_each_enabled_text<B>(
        &self,
        mut f: impl FnMut(&str) -> std::ops::ControlFlow<B>,
    ) -> std::ops::ControlFlow<B> {
        f(&self.url)?;
        for param in &self.params {
            if param.enabled {
                f(&param.name)?;
                f(&param.value)?;
            }
        }
        for header in &self.headers {
            if header.enabled {
                f(&header.name)?;
                f(&header.value)?;
            }
        }
        match &self.body {
            RequestBody::None => {}
            RequestBody::Json(body) | RequestBody::Xml(body) | RequestBody::Text(body) => {
                f(body)?;
            }
            RequestBody::FormUrlEncoded(fields) => {
                for field in fields {
                    if field.enabled {
                        f(&field.name)?;
                        f(&field.value)?;
                    }
                }
            }
            RequestBody::Multipart(fields) => {
                for field in fields {
                    if field.enabled {
                        f(&field.name)?;
                        match &field.value {
                            MultipartValue::Text(value) => f(value)?,
                            MultipartValue::File(path) => {
                                if let Some(text) = path.to_str() {
                                    f(text)?;
                                }
                            }
                        }
                    }
                }
            }
        }
        std::ops::ControlFlow::Continue(())
    }

    pub(crate) fn for_each_enabled_text(&self, mut f: impl FnMut(&str)) {
        let _ = self.try_for_each_enabled_text::<std::convert::Infallible>(|text| {
            f(text);
            std::ops::ControlFlow::Continue(())
        });
    }

    pub(crate) fn check(&self, file_check: MultipartFileCheck) -> Result<(), ValidationError> {
        if !SUPPORTED_METHODS.contains(&self.method) {
            return Err(ValidationError::UnsupportedMethod(self.method.to_string()));
        }
        parse_validated_url(self.url.trim())?;
        let _ = validate_params(&self.params)?;
        validate_headers(&self.headers)?;
        validate_body(&self.body, file_check)
    }
}

fn validate_params(params: &[KeyValue]) -> Result<bool, ValidationError> {
    let mut has_active_params = false;
    for (index, param) in params.iter().enumerate() {
        if param.is_blank() || !param.enabled {
            continue;
        }
        let row = index + 1;
        if param.name.trim().is_empty() {
            return Err(ValidationError::MissingParamName { row });
        }
        has_active_params = true;
    }
    Ok(has_active_params)
}

fn validate_headers(headers: &[KeyValue]) -> Result<(), ValidationError> {
    for (index, header) in headers.iter().enumerate() {
        if header.is_blank() || !header.enabled {
            continue;
        }
        let row = index + 1;
        if header.name.trim().is_empty() {
            return Err(ValidationError::MissingHeaderName { row });
        }
        if header.name.contains(['\r', '\n']) || header.value.contains(['\r', '\n']) {
            return Err(ValidationError::HeaderContainsNewline { row });
        }
        HeaderName::from_bytes(header.name.as_bytes())
            .map_err(|_| ValidationError::InvalidHeaderName { row })?;
        HeaderValue::from_str(&header.value)
            .map_err(|_| ValidationError::InvalidHeaderValue { row })?;
    }
    Ok(())
}

fn validate_body(
    body: &RequestBody,
    file_check: MultipartFileCheck,
) -> Result<(), ValidationError> {
    match body {
        RequestBody::None
        | RequestBody::Xml(_)
        | RequestBody::FormUrlEncoded(_)
        | RequestBody::Text(_) => Ok(()),
        RequestBody::Json(text) => {
            if text.trim().is_empty() {
                return Err(ValidationError::EmptyJsonBody);
            }
            validate_json(text).map_err(|error| ValidationError::InvalidJson {
                line: error.line(),
                column: error.column(),
                message: error.to_string(),
            })
        }
        RequestBody::Multipart(fields) => validate_multipart_fields(fields, file_check),
    }
}

fn validate_multipart_fields(
    fields: &[MultipartField],
    file_check: MultipartFileCheck,
) -> Result<(), ValidationError> {
    for (index, field) in fields.iter().enumerate() {
        if !field.enabled || field.is_blank() {
            continue;
        }
        let row = index + 1;
        if field.name.trim().is_empty() {
            return Err(ValidationError::MissingMultipartName { row });
        }
        if field.name.contains(['\r', '\n']) {
            return Err(ValidationError::MultipartNameContainsNewline { row });
        }
        if let MultipartValue::File(path) = &field.value {
            if path.as_os_str().is_empty() {
                return Err(ValidationError::MissingMultipartFile { row });
            }
            if file_check == MultipartFileCheck::VerifyOnDisk {
                let metadata = std::fs::metadata(path).map_err(|error| {
                    ValidationError::UnreadableMultipartFile {
                        row,
                        path: path.clone(),
                        reason: error.to_string(),
                    }
                })?;
                if !metadata.is_file() {
                    return Err(ValidationError::UnreadableMultipartFile {
                        row,
                        path: path.clone(),
                        reason: "the selected path is not a regular file".to_owned(),
                    });
                }
                std::fs::File::open(path).map_err(|error| {
                    ValidationError::UnreadableMultipartFile {
                        row,
                        path: path.clone(),
                        reason: error.to_string(),
                    }
                })?;
            }
        }
    }
    Ok(())
}

pub(crate) fn parse_validated_url(entered_url: &str) -> Result<Url, ValidationError> {
    if entered_url.is_empty() {
        return Err(ValidationError::MissingUrl);
    }
    let url = Url::parse(entered_url).map_err(|error| ValidationError::InvalidUrl {
        reason: error.to_string(),
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ValidationError::UnsupportedScheme(url.scheme().to_owned()));
    }
    if url.host().is_none() {
        return Err(ValidationError::InvalidUrl {
            reason: "the URL must include a host".to_owned(),
        });
    }
    Ok(url)
}

pub(crate) fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

pub(crate) fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|start| text.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

pub(crate) fn bare_media_type(value: &str) -> Option<&str> {
    let media = value.split(';').next()?.trim();
    (!media.is_empty()).then_some(media)
}

pub(crate) fn is_json_media_type(bare: &str) -> bool {
    bare.eq_ignore_ascii_case("application/json") || ends_with_ignore_ascii_case(bare, "+json")
}

pub(crate) fn is_xml_media_type(bare: &str) -> bool {
    bare.eq_ignore_ascii_case("application/xml")
        || bare.eq_ignore_ascii_case("text/xml")
        || ends_with_ignore_ascii_case(bare, "+xml")
}

pub(crate) fn enabled_content_type(headers: &[KeyValue]) -> Option<&str> {
    headers
        .iter()
        .find(|header| header.enabled && header.name.eq_ignore_ascii_case("content-type"))
        .and_then(|header| bare_media_type(&header.value))
}

pub(crate) fn push_header_if_absent(
    headers: &mut Vec<KeyValue>,
    name: &str,
    value: impl Into<String>,
) {
    if !headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(name))
    {
        headers.push(KeyValue::enabled(name, value));
    }
}

/// Splits a URL string into its base URL (without `?query`, preserving any
/// `#fragment`) and its decoded query parameters as enabled [`KeyValue`] rows.
pub(crate) fn split_url_and_query_params(raw_url: &str) -> (String, Vec<KeyValue>) {
    let (before_hash, fragment) = match raw_url.split_once('#') {
        Some((before, hash)) => (before, Some(hash)),
        None => (raw_url, None),
    };
    let Some((base, query)) = before_hash.split_once('?') else {
        return (raw_url.to_owned(), Vec::new());
    };
    let params = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(name, value)| !(name.is_empty() && value.is_empty()))
        .map(|(name, value)| KeyValue::enabled(name.into_owned(), value.into_owned()))
        .collect();
    let cleaned_url = match fragment {
        Some(hash) => format!("{base}#{hash}"),
        None => base.to_owned(),
    };
    (cleaned_url, params)
}

// Validate with serde_json's normal scalar and recursion checks, but discard
// values as they are visited instead of allocating a Value tree.
pub(crate) fn validate_json(text: &str) -> Result<(), serde_json::Error> {
    serde_json::from_str::<ValidJson>(text).map(|_| ())
}

/// Pretty-print JSON by changing only whitespace outside strings.
///
/// Keep object order, duplicate keys, number spellings, and string escapes intact
/// so formatting cannot change the request's data.
///
/// # Errors
///
/// Returns `serde_json::Error` if `text` is not syntactically valid JSON.
///
/// # Examples
///
/// ```
/// use pakpos::models::format_json;
///
/// assert_eq!(format_json(r#"{"z":1,"a":2}"#, 2).unwrap(), "{\n  \"z\": 1,\n  \"a\": 2\n}");
/// ```
pub fn format_json(text: &str, indent_width: usize) -> Result<String, serde_json::Error> {
    validate_json(text)?;
    let mut formatted = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    let mut depth = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut previous = None;
    while let Some(character) = characters.next() {
        if in_string {
            formatted.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            previous = Some(character);
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                formatted.push(character);
            }
            '{' | '[' => {
                formatted.push(character);
                depth += 1;
                while characters.peek().is_some_and(char::is_ascii_whitespace) {
                    characters.next();
                }
                if !matches!(characters.peek(), Some('}' | ']')) {
                    append_json_indent(&mut formatted, indent_width, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                if !matches!(previous, Some('{' | '[')) {
                    append_json_indent(&mut formatted, indent_width, depth);
                }
                formatted.push(character);
            }
            ',' => {
                formatted.push(character);
                append_json_indent(&mut formatted, indent_width, depth);
            }
            ':' => formatted.push_str(": "),
            character if character.is_ascii_whitespace() => continue,
            _ => formatted.push(character),
        }
        previous = Some(character);
    }
    Ok(formatted)
}

fn append_json_indent(output: &mut String, indent_width: usize, depth: usize) {
    output.push('\n');
    output.extend(std::iter::repeat_n(' ', depth.saturating_mul(indent_width)));
}

struct ValidJson;

impl<'de> Deserialize<'de> for ValidJson {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> serde::de::Visitor<'de> for ValidJson {
    type Value = Self;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self, E> {
        Ok(Self)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self, E> {
        Ok(Self)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self, A::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(Self)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self, A::Error> {
        while map.next_entry::<Self, Self>()?.is_some() {}
        Ok(Self)
    }
}

/// Validation errors returned when checking or normalizing a [`Request`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    /// The request URL is empty or whitespace only.
    #[error("Enter an HTTP or HTTPS URL.")]
    MissingUrl,
    /// The request URL failed parsing or lacked a host.
    #[error("The URL is invalid: {reason}.")]
    InvalidUrl {
        /// Details from URL parsing.
        reason: String,
    },
    /// The request URL uses a scheme other than `http` or `https`.
    #[error("The URL scheme ‘{0}’ is not supported. Use http:// or https://.")]
    UnsupportedScheme(String),
    /// The HTTP method is outside [`SUPPORTED_METHODS`].
    #[error("The request method ‘{0}’ is not supported.")]
    UnsupportedMethod(String),
    /// An enabled query parameter has a value without a name.
    #[error("Param row {row} needs a name.")]
    MissingParamName {
        /// 1-based row index in [`Request::params`].
        row: usize,
    },
    /// An enabled header row has a value without a name.
    #[error("Header row {row} needs a name.")]
    MissingHeaderName {
        /// 1-based row index in [`Request::headers`].
        row: usize,
    },
    /// An enabled header row has an invalid HTTP header token name.
    #[error("Header row {row} has an invalid name.")]
    InvalidHeaderName {
        /// 1-based row index in [`Request::headers`].
        row: usize,
    },
    /// An enabled header row contains CR or LF characters.
    #[error("Header row {row} contains a line break.")]
    HeaderContainsNewline {
        /// 1-based row index in [`Request::headers`].
        row: usize,
    },
    /// An enabled header row contains bytes disallowed in an HTTP header value.
    #[error("Header row {row} has an invalid value.")]
    InvalidHeaderValue {
        /// 1-based row index in [`Request::headers`].
        row: usize,
    },
    /// A JSON body mode was selected without any JSON content.
    #[error("Enter a JSON body or select None.")]
    EmptyJsonBody,
    /// A JSON body failed syntax validation.
    #[error("The JSON body is invalid at line {line}, column {column}: {message}")]
    InvalidJson {
        /// 1-based line number of the JSON error.
        line: usize,
        /// 1-based column number of the JSON error.
        column: usize,
        /// Parser diagnostic message.
        message: String,
    },
    /// An enabled multipart row has a value without a field name.
    #[error("Multipart row {row} needs a field name.")]
    MissingMultipartName {
        /// 1-based row index in [`RequestBody::Multipart`].
        row: usize,
    },
    /// An enabled multipart field name contains a CR or LF character.
    #[error("Multipart row {row} has a line break in its name.")]
    MultipartNameContainsNewline {
        /// 1-based row index in [`RequestBody::Multipart`].
        row: usize,
    },
    /// An enabled file multipart row has no file path selected.
    #[error("Multipart row {row} needs a file.")]
    MissingMultipartFile {
        /// 1-based row index in [`RequestBody::Multipart`].
        row: usize,
    },
    /// A selected multipart file does not exist, is not a regular file, or cannot be opened.
    #[error("The file in multipart row {row} cannot be read ({}): {reason}.", path.display())]
    UnreadableMultipartFile {
        /// 1-based row index in [`RequestBody::Multipart`].
        row: usize,
        /// Path that failed validation.
        path: PathBuf,
        /// Reason the file could not be read.
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn formats_json_without_changing_keys_numbers_or_strings() {
        let source = r#" {"z":1e+03,"a":-0,"z":9007199254740993,"nested":[{},[],{"text":"spaces  stay, [braces] \"quoted\" \\ \u0061 ☺"}]} "#;
        let expected = concat!(
            "{\n",
            "  \"z\": 1e+03,\n",
            "  \"a\": -0,\n",
            "  \"z\": 9007199254740993,\n",
            "  \"nested\": [\n",
            "    {},\n",
            "    [],\n",
            "    {\n",
            r#"      "text": "spaces  stay, [braces] \"quoted\" \\ \u0061 ☺""#,
            "\n    }\n  ]\n}",
        );
        let formatted = format_json(source, 2).unwrap();
        assert_eq!(formatted, expected);
        assert_eq!(format_json(&formatted, 2).unwrap(), formatted);
    }

    #[test]
    fn formats_json_scalars_empty_containers_and_custom_indentation() {
        for source in ["null", "42", "true", r#""text""#, "{}", "[]"] {
            assert_eq!(format_json(&format!(" \n{source}\t"), 2).unwrap(), source);
        }
        assert_eq!(
            format_json("{ \"data\" : [ 1 , 2 ] }", 4).unwrap(),
            "{\n    \"data\": [\n        1,\n        2\n    ]\n}"
        );
    }

    #[test]
    fn formatting_rejects_invalid_json_with_a_location() {
        for source in ["", "{", "{\"a\":1,}", "[1] trailing", "NaN", "1e999"] {
            assert!(format_json(source, 2).is_err(), "accepted {source:?}");
        }
        let error = format_json("{\n  nope\n}", 2).unwrap_err();
        assert_eq!(error.line(), 2);
        assert!(error.column() > 0);
    }

    #[test]
    fn request_methods_and_body_modes_round_trip() {
        assert_eq!(Request::default().method, Method::GET);
        for method in &SUPPORTED_METHODS {
            assert_eq!(parse_supported_method(method.as_str()).unwrap(), *method);
        }
        for mode in BodyMode::ALL {
            assert_eq!(BodyMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(BodyMode::parse("unknown"), None);
    }

    #[test]
    fn unsupported_and_malformed_methods_are_rejected_at_input_boundaries() {
        for value in [
            "OPTIONS", "CONNECT", "TRACE", "QUERY", "PROPFIND", "get", "", "GET\n",
        ] {
            assert_eq!(
                parse_supported_method(value),
                Err(ValidationError::UnsupportedMethod(value.into()))
            );
        }
        let request = Request {
            method: Method::OPTIONS,
            url: "https://example.com".into(),
            ..Request::default()
        };
        assert_eq!(
            request.validated(),
            Err(ValidationError::UnsupportedMethod("OPTIONS".into()))
        );
    }

    fn temporary_file(contents: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("pakpos-model-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn request(url: &str) -> Request {
        Request {
            url: url.to_owned(),
            ..Request::default()
        }
    }

    #[test]
    fn streaming_json_validation_matches_value_validation() {
        for text in [
            r#"{"a":[1,true,null,{"escaped\u0020key":"a\nb"}],"a":2}"#,
            "1e9999",
            r#""\uD800""#,
            r#"{"\uD800":0}"#,
            "[1,]",
            "[0] trailing",
            "{} {}",
            "",
            "null",
            "-1.25e3",
            "18446744073709551616",
        ] {
            assert_eq!(
                validate_json(text).is_ok(),
                serde_json::from_str::<serde_json::Value>(text).is_ok(),
                "{text}"
            );
        }
        let deep = format!("{}0{}", "[".repeat(140), "]".repeat(140));
        assert!(validate_json(&deep).is_err());
    }

    #[test]
    fn validation_reuses_url_params_headers_and_multipart_buffers() {
        let request = Request {
            url: "  https://example.com/path?a=1&b=2  ".into(),
            params: vec![KeyValue::default(), KeyValue::enabled("page", "2")],
            headers: vec![KeyValue::default(), KeyValue::enabled("X-Test", "yes")],
            body: RequestBody::Multipart(vec![
                MultipartField::text("", ""),
                MultipartField::text("field", "value"),
            ]),
            ..Request::default()
        };
        let url_ptr = request.url.as_ptr();
        let params_ptr = request.params.as_ptr();
        let headers_ptr = request.headers.as_ptr();
        let RequestBody::Multipart(fields) = &request.body else {
            unreachable!()
        };
        let fields_ptr = fields.as_ptr();
        let request = request.validated().unwrap();
        assert_eq!(url_ptr, request.url.as_ptr());
        assert_eq!(params_ptr, request.params.as_ptr());
        assert_eq!(headers_ptr, request.headers.as_ptr());
        assert_eq!(request.url, "https://example.com/path?a=1&b=2");
        assert_eq!(request.params, vec![KeyValue::enabled("page", "2")]);
        let RequestBody::Multipart(fields) = request.body else {
            unreachable!()
        };
        assert_eq!(fields_ptr, fields.as_ptr());
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn accepts_http_url_without_rewriting_query_order() {
        let request = request("https://example.com/x?b=2&a=1")
            .validated()
            .unwrap();
        assert_eq!(request.url, "https://example.com/x?b=2&a=1");
    }

    #[test]
    fn rejects_non_http_scheme() {
        let error = request("file:///tmp/example").validated().unwrap_err();
        assert_eq!(error, ValidationError::UnsupportedScheme("file".to_owned()));
    }

    #[test]
    fn keeps_enabled_duplicate_headers_in_order() {
        let mut value = request("http://localhost:3000");
        value.headers = vec![
            KeyValue::enabled("X-Tag", "first"),
            KeyValue {
                enabled: false,
                name: "X-Skip".to_owned(),
                value: "no".to_owned(),
            },
            KeyValue::enabled("X-Tag", "second"),
        ];
        let request = value.validated().unwrap();
        assert_eq!(request.headers.len(), 2);
        assert_eq!(request.headers[0].value, "first");
        assert_eq!(request.headers[1].value, "second");
    }

    #[test]
    fn rejects_invalid_header_values() {
        let mut value = request("https://example.com");
        value.headers = vec![KeyValue::enabled("X-Test", "bad\0value")];
        assert_eq!(
            value.validated().unwrap_err(),
            ValidationError::InvalidHeaderValue { row: 1 }
        );
    }

    #[test]
    fn validates_any_nonempty_json_value() {
        for json in ["null", "42", "[]", "{\"ok\":true}"] {
            let mut value = request("https://example.com");
            value.body = RequestBody::Json(json.to_owned());
            value.validated().unwrap();
        }
    }

    #[test]
    fn xml_body_is_preserved_for_sending() {
        let mut value = request("https://example.com/xml");
        value.body = RequestBody::Xml("<?xml version=\"1.0\"?><message>hello</message>".to_owned());

        assert_eq!(value.clone().validated().unwrap().body, value.body);
    }

    #[test]
    fn validation_filters_disabled_and_blank_urlencoded_fields() {
        let mut value = request("https://example.com/form");
        value.body = RequestBody::FormUrlEncoded(vec![
            KeyValue::enabled("tag", "one"),
            KeyValue {
                enabled: false,
                name: "hidden".to_owned(),
                value: "ignored".to_owned(),
            },
            KeyValue::default(),
            KeyValue::enabled("tag", "two words"),
        ]);

        let request = value.validated().unwrap();
        assert_eq!(
            request.body,
            RequestBody::FormUrlEncoded(vec![
                KeyValue::enabled("tag", "one"),
                KeyValue::enabled("tag", "two words"),
            ])
        );
    }

    #[test]
    fn reports_json_error_location() {
        let mut value = request("https://example.com");
        value.body = RequestBody::Json("{\n  nope\n}".to_owned());
        let error = value.validated().unwrap_err();
        assert_matches!(error, ValidationError::InvalidJson { line: 2, .. });
    }

    #[test]
    fn validates_and_filters_multipart_fields() {
        let path = temporary_file(b"file bytes");
        let mut value = request("https://example.com/upload");
        value.body = RequestBody::Multipart(vec![
            MultipartField::text("tag", "one"),
            MultipartField {
                enabled: false,
                name: "ignored".to_owned(),
                value: MultipartValue::File("/missing/disabled-file".into()),
            },
            MultipartField::text("tag", ""),
            MultipartField::file("asset", &path),
            MultipartField::text("", ""),
        ]);

        let request = value.validated().unwrap();
        let RequestBody::Multipart(fields) = request.body else {
            panic!("expected multipart body");
        };
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].name, "tag");
        assert_eq!(fields[1].name, "tag");
        assert_eq!(fields[2].name, "asset");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn allows_manual_multipart_content_type_without_overriding_auto_default() {
        let mut value = request("https://example.com/upload");
        value.headers = vec![KeyValue::enabled("Content-Type", "multipart/form-data")];
        value.body = RequestBody::Multipart(vec![MultipartField::text("name", "Pakpos")]);

        assert!(!value.default_headers()[2].overridden);
        assert!(value.validated().is_ok());
    }

    #[test]
    fn rejects_missing_or_unreadable_multipart_files() {
        let mut missing = request("https://example.com/upload");
        missing.body = RequestBody::Multipart(vec![MultipartField::file("asset", "")]);
        assert_matches!(
            missing.validated().unwrap_err(),
            ValidationError::MissingMultipartFile { row: 1 }
        );

        let mut unreadable = request("https://example.com/upload");
        unreadable.body = RequestBody::Multipart(vec![MultipartField::file(
            "asset",
            "/missing/pakpos-test-file",
        )]);
        assert_matches!(
            unreadable.validated().unwrap_err(),
            ValidationError::UnreadableMultipartFile { row: 1, .. }
        );
    }

    #[test]
    fn keeps_enabled_duplicate_params_in_order_and_rejects_missing_param_name() {
        let mut value = request("http://localhost:3000/search");
        value.params = vec![
            KeyValue::enabled("tag", "first"),
            KeyValue {
                enabled: false,
                name: String::new(),
                value: "ignored-disabled-without-name".to_owned(),
            },
            KeyValue::enabled("   ", ""),
            KeyValue::enabled("flag", ""),
            KeyValue::enabled("tag", "two words"),
        ];
        let validated = value.validated().unwrap();
        assert_eq!(
            validated.params,
            vec![
                KeyValue::enabled("tag", "first"),
                KeyValue::enabled("flag", ""),
                KeyValue::enabled("tag", "two words"),
            ]
        );
        assert_eq!(
            validated.resolved_url().unwrap().as_ref(),
            "http://localhost:3000/search?tag=first&flag=&tag=two+words"
        );

        let mut missing_name = request("https://example.com/search");
        missing_name.params = vec![
            KeyValue::enabled("ok", "1"),
            KeyValue::enabled("   ", "value-without-name"),
        ];
        assert_eq!(
            missing_name.clone().validated().unwrap_err(),
            ValidationError::MissingParamName { row: 2 }
        );
        assert_eq!(
            missing_name.resolved_url().unwrap_err(),
            ValidationError::MissingParamName { row: 2 }
        );
    }

    #[test]
    fn resolves_url_preserving_existing_query_fragments_and_zero_copy_when_inactive() {
        let mut inactive = request("https://example.com/x?b=2&tag=two%20words");
        inactive.params = vec![
            KeyValue::default(),
            KeyValue {
                enabled: false,
                name: "skip".to_owned(),
                value: "1".to_owned(),
            },
        ];
        let resolved = inactive.resolved_url().unwrap();
        assert_matches!(resolved, Cow::Borrowed(_));
        assert_eq!(
            resolved.as_ref(),
            "https://example.com/x?b=2&tag=two%20words"
        );

        let mut with_existing = request("https://example.com/items?existing=0#top");
        with_existing.params = vec![
            KeyValue::enabled("q", "a&b=c"),
            KeyValue::enabled("lang", "café"),
        ];
        assert_eq!(
            with_existing.resolved_url().unwrap().as_ref(),
            "https://example.com/items?existing=0&q=a%26b%3Dc&lang=caf%C3%A9#top"
        );
    }

    #[test]
    fn splits_url_and_query_params_without_rewriting_fragments_or_templates() {
        assert_eq!(
            split_url_and_query_params("https://example.com/items"),
            ("https://example.com/items".to_owned(), Vec::new())
        );
        assert_eq!(
            split_url_and_query_params("https://example.com/items?"),
            ("https://example.com/items".to_owned(), Vec::new())
        );
        assert_eq!(
            split_url_and_query_params("https://example.com/items#section?notquery=1"),
            (
                "https://example.com/items#section?notquery=1".to_owned(),
                Vec::new()
            )
        );
        assert_eq!(
            split_url_and_query_params(
                "https://example.com/items/{id}?tag=one&&tag=two%20words&flag=#top"
            ),
            (
                "https://example.com/items/{id}#top".to_owned(),
                vec![
                    KeyValue::enabled("tag", "one"),
                    KeyValue::enabled("tag", "two words"),
                    KeyValue::enabled("flag", ""),
                ]
            )
        );
    }

    #[test]
    fn computes_default_headers_and_allows_manual_user_agent_header() {
        let mut req = request("https://example.com");
        assert_eq!(
            req.default_headers(),
            vec![
                DefaultHeader {
                    name: "User-Agent",
                    value: DEFAULT_USER_AGENT,
                    overridden: false,
                },
                DefaultHeader {
                    name: "Accept",
                    value: DEFAULT_ACCEPT,
                    overridden: false,
                },
            ]
        );

        // Disabled headers are ignored; case-insensitive enabled headers override
        // Accept and static Content-Type, never User-Agent.
        req.headers = vec![
            KeyValue {
                enabled: false,
                name: "User-Agent".to_owned(),
                value: "Disabled/1.0".to_owned(),
            },
            KeyValue::enabled("accept", "application/json"),
            KeyValue::enabled("Accept-Encoding", "gzip"),
            KeyValue::enabled("CONTENT-TYPE", "application/merge-patch+json"),
        ];
        req.body = RequestBody::Json("{}".to_owned());
        assert_eq!(
            req.default_headers(),
            vec![
                DefaultHeader {
                    name: "User-Agent",
                    value: DEFAULT_USER_AGENT,
                    overridden: false,
                },
                DefaultHeader {
                    name: "Accept",
                    value: DEFAULT_ACCEPT,
                    overridden: true,
                },
                DefaultHeader {
                    name: "Content-Type",
                    value: "application/json",
                    overridden: true,
                },
            ]
        );
        assert!(req.clone().validated().is_ok());

        // Enabled User-Agent is allowed by validation but never marks the fixed
        // default User-Agent as overridden.
        req.headers
            .push(KeyValue::enabled("user-agent", "Custom/1.0"));
        assert!(!req.default_headers()[0].overridden);
        assert!(req.validated().is_ok());

        // Multipart Content-Type is shown as auto-generated and never overridden.
        let multipart_defaults = default_headers(BodyMode::Multipart, ["user-agent"]);
        assert_eq!(
            multipart_defaults[0],
            DefaultHeader {
                name: "User-Agent",
                value: DEFAULT_USER_AGENT,
                overridden: false,
            }
        );
        assert_eq!(
            multipart_defaults[2],
            DefaultHeader {
                name: "Content-Type",
                value: "multipart/form-data; boundary=<auto>",
                overridden: false,
            }
        );
    }
}
