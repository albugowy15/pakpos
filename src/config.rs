//! Shared compile-time configuration defaults.
//!
//! Runtime models and views consume these values directly. This module
//! performs no I/O and has no dependency on GPUI, SQLite, or Tokio.

use std::time::Duration;

use reqwest::Method;

/// Reverse-DNS desktop application identifier used for Wayland and XDG metadata.
pub const APPLICATION_ID: &str = "com.bughowi.Pakpos";
/// Default `User-Agent` header sent when a request does not specify one.
pub const DEFAULT_USER_AGENT: &str = "pakpos";
/// Default `Accept` header sent when a request does not specify one.
pub const DEFAULT_ACCEPT: &str = "*/*";
/// Default `Accept-Encoding` header sent by Reqwest's decompression middleware
/// when a request does not specify one (matches enabled Cargo features:
/// `zstd`, `gzip`, `deflate`, `brotli`).
pub const DEFAULT_ACCEPT_ENCODING: &str = "zstd,gzip,deflate,br";
/// Official JSON schema URI embedded in exported Postman Collection v2.1 files.
pub const POSTMAN_COLLECTION_SCHEMA: &str =
    "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";
/// OpenAPI 3.0 patch version string emitted on export.
pub const OPENAPI_3_0_VERSION: &str = "3.0.3";
/// OpenAPI 3.1 patch version string emitted on export.
pub const OPENAPI_3_1_VERSION: &str = "3.1.0";

/// Maximum decoded response text retained for an in-memory preview, in bytes.
pub const RESPONSE_PREVIEW_LIMIT: usize = 5 * 1024 * 1024;
/// Maximum byte size accepted when importing a collection or API specification.
pub const SPEC_IMPORT_MAX_BYTES: usize = 10 * 1024 * 1024;
/// Maximum recursion depth for resolving OpenAPI/Swagger local `$ref`s and nested schemas.
pub const SPEC_SCHEMA_MAX_DEPTH: usize = 16;
/// Maximum HTTP redirects followed when fetching a remote specification URL.
pub const SPEC_URL_MAX_REDIRECTS: usize = 5;
/// Maximum time for the whole HTTP exchange, including reading its body.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum time SQLite waits for another writer before returning a lock error.
pub const STORAGE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// Filename byte budget before adding a download's collision suffix.
pub const DOWNLOAD_FILENAME_BYTE_BUDGET: usize = 180;

/// Methods exposed by the editor and accepted by Pakpos import/validation.
pub static SUPPORTED_METHODS: [Method; 6] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::HEAD,
];

/// Spaces per indentation level when formatting JSON/XML request bodies.
pub const EDITOR_INDENT_WIDTH: usize = 2;
/// Display width of a tab stop in request/response code editors.
pub const EDITOR_TAB_WIDTH: usize = 2;
/// Maximum XML nesting depth accepted by the request body formatter.
pub const XML_FORMAT_MAX_DEPTH: usize = 128;
/// Maximum HTML nesting depth accepted by the single-line response indenter.
pub const HTML_FORMAT_MAX_DEPTH: usize = 128;
/// Spaces per indentation level when indenting single-line HTML responses.
pub const HTML_RESPONSE_INDENT_WIDTH: usize = 2;
