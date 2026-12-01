//! Storage error taxonomy and user-facing formatting.
//!
//! Errors distinguish missing platform directories, absent requests, invalid
//! persisted data, filesystem failures, and SQLite failures. Messages identify
//! the failed resource without including stored URLs, headers, or bodies, which
//! may contain secrets.

use std::path::PathBuf;

use thiserror::Error;
use uuid::Uuid;

/// Errors produced by SQLite persistence and managed data-directory setup.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Neither `XDG_DATA_HOME` nor `HOME` was set when resolving the default database path.
    #[error("Could not resolve the user data directory because HOME is unavailable.")]
    MissingDataDirectory,
    /// A requested row does not exist in SQLite.
    #[error("Saved request {0} was not found.")]
    RequestNotFound(Uuid),
    /// Persisted database contents violate Pakpos's domain invariants.
    #[error("The collection database contains invalid data: {message}.")]
    InvalidData {
        /// Human-readable description of the invariant violation.
        message: String,
    },
    /// Creating, opening, or restricting permissions on a filesystem path failed.
    #[error("Could not access {}: {source}", path.display())]
    Filesystem {
        /// Filesystem path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// An underlying SQLite operation returned an error.
    #[error("Collection database error: {0}")]
    Database(#[from] rusqlite::Error),
}
