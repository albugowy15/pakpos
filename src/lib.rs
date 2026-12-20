//! Headless core of the Pakpos HTTP client.
//!
//! This crate contains the domain model, open-collection session aggregate,
//! protocol adapters, HTTP execution, response processing, and SQLite
//! persistence. GPUI application models and views live in the binary crate so
//! these modules remain usable by headless library and integration tests.
//!
//! # Examples
//!
//! ```
//! use pakpos::{
//!     collections::CollectionSummary,
//!     models::{KeyValue, Method, Request, RequestBody},
//!     session::CollectionSession,
//! };
//!
//! let mut session = CollectionSession::empty(CollectionSummary::new("Demo API"));
//! let id = session.add_request_with(Request {
//!     method: Method::POST,
//!     url: "https://api.example.com/items".to_owned(),
//!     params: vec![KeyValue::enabled("dry_run", "true")],
//!     headers: Vec::new(),
//!     body: RequestBody::Json(r#"{"name":"widget"}"#.to_owned()),
//! });
//! assert!(session.request(id).unwrap().clone().validated().is_ok());
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod config;
mod domain;
mod format;
mod http;
pub mod interchange;
pub mod storage;

pub use domain::{collections, models, session, variables};
pub use format::body as body_format;
use format::html as html_format;
pub use http::{net, response};
pub use interchange::{curl, openapi, postman};

#[cfg(test)]
mod error_tests {
    use std::{assert_matches, error::Error as _};

    use uuid::Uuid;

    use crate::{
        body_format::{BodyFormat, FormatError, format_body},
        curl::{CurlError, from_command},
        interchange::{ImportSourceContext, InterchangeError, inspect_spec},
        models::ValidationError,
        net::{RequestError, SpecFetchError},
        openapi::OpenApiError,
        postman::PostmanError,
        response::DownloadDirectoryError,
        storage::StorageError,
    };

    fn assert_error_bounds<T: std::error::Error + Send + Sync + 'static>() {}

    #[test]
    fn all_public_errors_are_send_sync_static() {
        assert_error_bounds::<FormatError>();
        assert_error_bounds::<CurlError>();
        assert_error_bounds::<DownloadDirectoryError>();
        assert_error_bounds::<InterchangeError>();
        assert_error_bounds::<ValidationError>();
        assert_error_bounds::<RequestError>();
        assert_error_bounds::<SpecFetchError>();
        assert_error_bounds::<OpenApiError>();
        assert_error_bounds::<PostmanError>();
        assert_error_bounds::<StorageError>();
    }

    #[test]
    fn error_display_and_source_chaining_work_across_layers() {
        let json_err = format_body("{invalid", BodyFormat::Json, 2).unwrap_err();
        assert!(json_err.to_string().starts_with("Invalid JSON:"));
        assert!(json_err.source().is_some());

        let xml_err = format_body("<root><a></root>", BodyFormat::Xml, 2).unwrap_err();
        assert!(xml_err.to_string().starts_with("Invalid XML:"));
        assert!(xml_err.source().is_some());

        let curl_err = from_command("curl https://example.com -H 'BadHeader'").unwrap_err();
        assert!(curl_err.to_string().contains("header"));
        assert!(curl_err.source().is_none());

        let curl_validation: CurlError = ValidationError::MissingUrl.into();
        assert_eq!(curl_validation.to_string(), "Enter an HTTP or HTTPS URL.");
        assert!(curl_validation.source().is_some());

        let req_validation: RequestError = ValidationError::MissingUrl.into();
        assert_eq!(req_validation.to_string(), "Enter an HTTP or HTTPS URL.");
        assert!(req_validation.source().is_some());

        let req_timeout = RequestError::Timeout;
        assert!(req_timeout.to_string().contains("timed out"));
        assert!(req_timeout.source().is_none());

        let download_dir_err = DownloadDirectoryError;
        assert!(download_dir_err.to_string().contains("Downloads"));
        assert!(download_dir_err.source().is_none());

        let storage_fs = StorageError::Filesystem {
            path: std::path::PathBuf::from("/tmp/pakpos.sqlite3"),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing"),
        };
        assert!(storage_fs.to_string().contains("/tmp/pakpos.sqlite3"));
        assert!(storage_fs.source().is_some());

        let storage_db: StorageError = rusqlite::Error::QueryReturnedNoRows.into();
        assert!(
            storage_db
                .to_string()
                .starts_with("Collection database error:")
        );
        assert!(storage_db.source().is_some());

        let missing_req = StorageError::RequestNotFound(Uuid::nil());
        assert!(missing_req.to_string().contains(&Uuid::nil().to_string()));
        assert!(missing_req.source().is_none());

        let spec_too_large = SpecFetchError::TooLarge { limit_bytes: 1024 };
        assert!(spec_too_large.to_string().contains("limit"));
        assert!(spec_too_large.source().is_none());

        let interchange_err = inspect_spec("{}", ImportSourceContext::Pasted).unwrap_err();
        assert_matches!(interchange_err, InterchangeError::InvalidFormat(_));

        let postman_err =
            crate::postman::import_collection("{}", std::path::Path::new(".")).unwrap_err();
        let postman_wrapped: InterchangeError = postman_err.into();
        assert_ne!(postman_wrapped.to_string(), "");
        assert!(postman_wrapped.source().is_some());

        let openapi_err = inspect_spec(
            r#"{"openapi":"3.0.3","info":{"title":"Broken"}}"#,
            ImportSourceContext::Pasted,
        )
        .unwrap_err();
        assert_matches!(openapi_err, InterchangeError::OpenApi(_));
        assert!(openapi_err.source().is_some());
    }
}
