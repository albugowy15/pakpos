//! SQLite persistence adapter for collections, folders, requests, per-mode bodies, and responses.
//!
//! [`CollectionStore`] owns one connection and exposes collection-level
//! operations rather than table-specific repositories. A save validates
//! ownership and commits its collection, folder, request, field, body, and
//! deletion changes in one transaction, so callers never observe partial state.
//!
//! Normal reads are deliberately lazy: collection lists return summaries,
//! folder and request lists read lightweight metadata without touching
//! `request_bodies` or `request_fields`, and full request details load only
//! when selected. Switching body modes updates `requests.body_mode` and loads
//! that mode's persisted content from SQLite without losing inactive modes.

use std::{
    collections::HashSet,
    env, fs,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(feature = "storage-profiling")]
use std::cell::Cell;

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::ValueRef};
use uuid::Uuid;

#[cfg(feature = "storage-profiling")]
use rusqlite::trace::{TraceEvent, TraceEventCodes};

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary, RequestSummary},
    config::STORAGE_BUSY_TIMEOUT,
    models::{
        BodyMode, KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody,
        parse_supported_method,
    },
    response::{ResponseBody, ResponseData, ResponseHeader, ResponseInfo, ResponseTextKind},
    variables::CollectionVariable,
};

#[cfg(feature = "storage-profiling")]
thread_local! {
    static PROFILED_STATEMENTS: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(feature = "storage-profiling")]
#[expect(
    clippy::needless_pass_by_value,
    reason = "callback signature required by rusqlite::Connection::trace_v2"
)]
fn count_profiled_statement(event: TraceEvent<'_>) {
    if matches!(event, TraceEvent::Stmt(_, _)) {
        PROFILED_STATEMENTS.with(|count| {
            if let Some(current) = count.get() {
                count.set(Some(current + 1));
            }
        });
    }
}

/// Result of one explicitly profiled storage operation.
#[cfg(feature = "storage-profiling")]
#[derive(Debug)]
pub struct StorageProfile<T> {
    /// Return value produced by the profiled storage closure.
    pub value: T,
    /// Number of SQLite statements executed during the closure.
    pub statement_count: usize,
}

/// SQLite keeps UUIDs as text; bind a stack-encoded value without a temporary String.
struct SqlId([u8; 36]);

impl SqlId {
    fn new(id: Uuid) -> Self {
        let mut bytes = [0; 36];
        id.hyphenated().encode_lower(&mut bytes);
        Self(bytes)
    }
}

impl rusqlite::ToSql for SqlId {
    fn to_sql(&self, a: rusqlite::types::Assign<'_>) -> rusqlite::Result<()> {
        ValueRef::Text(&self.0).to_sql(a)
    }
}

/// Borrowed batch of folder, request, and variable changes committed atomically by
/// [`CollectionStore::save_collection`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CollectionWrite<'a> {
    /// Folders to insert or update.
    pub changed_folders: &'a [FolderSummary],
    /// Folder UUIDs to delete (cascading to persisted child requests).
    pub deleted_folders: &'a [Uuid],
    /// Request metadata rows to update without rewriting request bodies or fields.
    pub changed_summaries: &'a [RequestSummary],
    /// Full requests to insert or update.
    pub changed_requests: &'a [CollectionRequest],
    /// Request UUIDs to delete.
    pub deleted_requests: &'a [Uuid],
    /// Ordered collection variables to replace when `Some`; untouched when `None`.
    pub variables: Option<&'a [CollectionVariable]>,
}

/// Consistent point-in-time snapshot of a collection loaded for interchange export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionExportSnapshot {
    /// Collection metadata.
    pub summary: CollectionSummary,
    /// Ordered single-level folders belonging to the collection.
    pub folders: Vec<FolderSummary>,
    /// Ordered requests with full details loaded.
    pub requests: Vec<CollectionRequest>,
    /// Ordered collection variables.
    pub variables: Vec<CollectionVariable>,
}

/// Transactional SQLite repository owning a single short-lived database connection.
///
/// # Examples
///
/// ```
/// use pakpos::{
///     collections::CollectionSummary,
///     storage::{CollectionStore, CollectionWrite},
/// };
///
/// let mut store = CollectionStore::open_in_memory().unwrap();
/// let summary = CollectionSummary::new("Personal");
/// store
///     .save_collection(&summary, CollectionWrite::default())
///     .unwrap();
/// assert_eq!(store.list_collections().unwrap(), vec![summary]);
/// ```
pub struct CollectionStore {
    connection: Connection,
}

impl CollectionStore {
    /// Opens the XDG-managed Pakpos SQLite database with `0700`/`0600`
    /// permissions and creates a default `"Personal"` collection if empty.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if the data directory cannot be resolved or
    /// created, permissions cannot be restricted, or SQLite initialization fails.
    pub fn open_default() -> Result<Self, StorageError> {
        let path = default_database_path()?;
        let mut store = Self::open_managed(&path)?;
        store.ensure_default_collection()?;
        Ok(store)
    }

    fn open_managed(path: &Path) -> Result<Self, StorageError> {
        let parent = path.parent().ok_or_else(|| StorageError::InvalidData {
            message: format!("the database path has no parent: {}", path.display()),
        })?;
        fs::create_dir_all(parent).map_err(|source| StorageError::Filesystem {
            path: parent.to_path_buf(),
            source,
        })?;
        restrict_directory(parent)?;

        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|source| StorageError::Filesystem {
                path: path.to_path_buf(),
                source,
            })?;
        restrict_file(path)?;

        Self::open(path)
    }

    /// Opens or creates a SQLite database at `path`, configuring busy timeout,
    /// foreign keys, and schema initialization.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if SQLite cannot open or initialize `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(STORAGE_BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;

        initialize(&mut connection)?;
        Ok(Self { connection })
    }

    /// Opens an ephemeral in-memory SQLite database initialized with Pakpos's schema.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::Database`] if SQLite cannot initialize the database.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let mut connection = Connection::open_in_memory()?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        initialize(&mut connection)?;
        Ok(Self { connection })
    }

    /// Counts SQLite statements executed by one storage operation.
    ///
    /// This is available only to opt-in performance tooling so normal builds do
    /// not enable SQLite tracing or pay profiling overhead. The callback and
    /// counter are scoped to the current thread and connection.
    ///
    /// # Errors
    ///
    /// Propagates any [`StorageError`] returned by `operation`.
    #[cfg(feature = "storage-profiling")]
    pub fn profile<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, StorageError>,
    ) -> Result<StorageProfile<T>, StorageError> {
        self.connection.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(count_profiled_statement),
        )?;
        PROFILED_STATEMENTS.with(|count| count.set(Some(0)));

        let result = operation(self);

        let clear_result = self
            .connection
            .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>);
        let statement_count = PROFILED_STATEMENTS.with(|count| count.take().unwrap_or_default());
        match (result, clear_result) {
            (Ok(value), Ok(())) => Ok(StorageProfile {
                value,
                statement_count,
            }),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error.into()),
        }
    }

    /// Lists all saved collections sorted case-insensitively by name.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if querying SQLite fails or a stored UUID is malformed.
    pub fn list_collections(&self) -> Result<Vec<CollectionSummary>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name FROM collections ORDER BY name COLLATE NOCASE, id")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;

        rows.map(|row| {
            let (id, name) = row?;
            Ok(CollectionSummary {
                id: parse_uuid(&id)?,
                name,
            })
        })
        .collect()
    }

    /// Returns the collection that was last made active, if it still exists.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if querying SQLite fails or the stored collection UUID is invalid.
    pub fn most_recently_opened_collection(
        &self,
    ) -> Result<Option<CollectionSummary>, StorageError> {
        self.connection
            .query_row(
                "SELECT c.id, c.name
                 FROM application_settings AS settings
                 JOIN collections AS c ON c.id = settings.value
                 WHERE settings.key = 'last_opened_collection_id'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .map(|(id, name)| {
                Ok(CollectionSummary {
                    id: parse_uuid(&id)?,
                    name,
                })
            })
            .transpose()
    }

    /// Records an active collection without modifying its saved contents.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidData`] if `collection_id` does not exist,
    /// or [`StorageError::Database`] on SQLite failures.
    pub fn mark_collection_opened(&mut self, collection_id: Uuid) -> Result<(), StorageError> {
        let changed = self.connection.execute(
            "INSERT INTO application_settings (key, value)
             SELECT 'last_opened_collection_id', id
             FROM collections
             WHERE id = ?1
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [SqlId::new(collection_id)],
        )?;
        if changed == 0 {
            return Err(StorageError::InvalidData {
                message: format!("collection {collection_id} was not found"),
            });
        }
        Ok(())
    }

    /// Lists ordered collection variables for `collection_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if querying SQLite fails.
    pub fn list_variables(
        &self,
        collection_id: Uuid,
    ) -> Result<Vec<CollectionVariable>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT enabled, name, value, secret
             FROM collection_variables
             WHERE collection_id = ?1
             ORDER BY position",
        )?;
        let rows = statement.query_map([SqlId::new(collection_id)], |row| {
            Ok(CollectionVariable {
                enabled: row.get(0)?,
                name: row.get(1)?,
                value: row.get(2)?,
                secret: row.get(3)?,
            })
        })?;
        rows.map(|row| Ok(row?)).collect()
    }

    /// Lists lightweight folder summaries for `collection_id` in display order.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if querying SQLite fails or stored metadata is invalid.
    pub fn list_folders(&self, collection_id: Uuid) -> Result<Vec<FolderSummary>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, name, position
             FROM folders
             WHERE collection_id = ?1
             ORDER BY position, id",
        )?;
        let rows = statement.query_map([SqlId::new(collection_id)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u32>(2)?,
            ))
        })?;

        rows.map(|row| {
            let (id, name, position) = row?;
            Ok(FolderSummary {
                id: parse_uuid(&id)?,
                collection_id,
                name,
                position,
            })
        })
        .collect()
    }

    /// Lists lightweight request summaries for `collection_id` in display order.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] if querying SQLite fails or stored metadata is invalid.
    pub fn list_requests(&self, collection_id: Uuid) -> Result<Vec<RequestSummary>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT id, folder_id, name, position, method
             FROM requests
             WHERE collection_id = ?1
             ORDER BY position, id",
        )?;
        let rows = statement.query_map([SqlId::new(collection_id)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u32>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        rows.map(|row| {
            let (id, folder_id, name, position, method) = row?;
            Ok(RequestSummary {
                id: parse_uuid(&id)?,
                collection_id,
                folder_id: folder_id.as_deref().map(parse_uuid).transpose()?,
                name,
                position,
                method: parse_http_method(&method)?,
            })
        })
        .collect()
    }

    /// Loads full request details (params, headers, and active body mode) for `request_id`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::RequestNotFound`] if `request_id` does not exist,
    /// [`StorageError::InvalidData`] if persisted fields are corrupt, or
    /// [`StorageError::Database`] on SQLite failures.
    pub fn load_request(&self, request_id: Uuid) -> Result<CollectionRequest, StorageError> {
        let row = self
            .connection
            .query_row(
                "SELECT collection_id, folder_id, name, position, method, url, body_mode
                 FROM requests
                 WHERE id = ?1",
                [SqlId::new(request_id)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?
            .ok_or(StorageError::RequestNotFound(request_id))?;

        let (collection_id, folder_id, name, position, method, url, body_mode_str) = row;
        let body_mode =
            BodyMode::parse(&body_mode_str).ok_or_else(|| StorageError::InvalidData {
                message: format!("request {request_id} has unknown body mode {body_mode_str:?}"),
            })?;
        let params = load_key_values(&self.connection, request_id, "param")?;
        let headers = load_key_values(&self.connection, request_id, "header")?;
        let body = load_body(&self.connection, request_id, body_mode)?;
        let method = parse_http_method(&method)?;

        Ok(CollectionRequest {
            summary: RequestSummary {
                id: request_id,
                collection_id: parse_uuid(&collection_id)?,
                folder_id: folder_id.as_deref().map(parse_uuid).transpose()?,
                name,
                position,
                method: method.clone(),
            },
            request: Request {
                method,
                url,
                params,
                headers,
                body,
            }
            .into(),
        })
    }

    /// Switches a persisted request's active `body_mode` and loads that mode's
    /// saved body from SQLite without disturbing other modes' persisted bodies.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::RequestNotFound`] if `request_id` does not exist,
    /// or [`StorageError::Database`] / [`StorageError::InvalidData`] on failure.
    pub fn switch_request_body_mode(
        &mut self,
        request_id: Uuid,
        mode: BodyMode,
    ) -> Result<RequestBody, StorageError> {
        let transaction = self.connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE requests SET body_mode = ?1 WHERE id = ?2",
            params![mode.as_str(), SqlId::new(request_id)],
        )?;
        if changed == 0 {
            return Err(StorageError::RequestNotFound(request_id));
        }
        let body = load_body(&transaction, request_id, mode)?;
        transaction.commit()?;
        Ok(body)
    }

    /// Loads the latest persisted response for `request_id`, if one was stored.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidData`] if persisted JSON header/notice
    /// payloads or body kinds are malformed, or [`StorageError::Database`] on SQLite failures.
    pub fn load_response(&self, request_id: Uuid) -> Result<Option<ResponseData>, StorageError> {
        let stored = self
            .connection
            .query_row(
                "SELECT status, reason, elapsed_micros, body_size,
                        body_kind, body_text, truncated, headers_json, notices_json,
                        sent_at_ms, request_url, remote_addr, http_version, request_headers_json
                 FROM responses WHERE request_id = ?1",
                [SqlId::new(request_id)],
                |row| {
                    Ok(StoredResponseRow {
                        status: row.get(0)?,
                        reason: row.get(1)?,
                        elapsed_micros: row.get(2)?,
                        body_size: row.get(3)?,
                        body_kind: row.get(4)?,
                        body_text: row.get(5)?,
                        truncated: row.get(6)?,
                        headers_json: row.get(7)?,
                        notices_json: row.get(8)?,
                        sent_at_unix_ms: row.get(9)?,
                        request_url: row.get(10)?,
                        remote_addr: row.get(11)?,
                        http_version: row.get(12)?,
                        request_headers_json: row.get(13)?,
                    })
                },
            )
            .optional()?;
        let Some(row) = stored else {
            return Ok(None);
        };

        let headers = decode_stored_headers(&row.headers_json, request_id, "headers")?;
        let request_headers =
            decode_stored_headers(&row.request_headers_json, request_id, "request headers")?;
        let body = decode_stored_response_body(
            request_id,
            &row.body_kind,
            row.body_text,
            row.truncated,
            &row.notices_json,
        )?;
        Ok(Some(ResponseData {
            status: row.status,
            reason: row.reason,
            elapsed: Duration::from_micros(row.elapsed_micros.cast_unsigned()),
            body_size: row.body_size.cast_unsigned(),
            info: ResponseInfo {
                sent_at_unix_ms: row.sent_at_unix_ms,
                request_url: row.request_url,
                remote_addr: row.remote_addr,
                http_version: row.http_version,
            },
            request_headers,
            headers,
            body,
        }))
    }

    /// Replaces or clears the stored latest response for `request_id`.
    ///
    /// Non-persistable responses (downloads and file-backed previews) delete any
    /// previous stored response and return `Ok(false)`. Returns `Ok(true)` when
    /// a persistable response was stored for an existing request.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidData`] if numeric metadata overflows SQLite
    /// `INTEGER` range or JSON encoding fails, or [`StorageError::Database`] on SQLite failures.
    pub fn replace_response(
        &mut self,
        request_id: Uuid,
        response: Option<&ResponseData>,
    ) -> Result<bool, StorageError> {
        let Some(persistable) = response.and_then(extract_persistable_response_body) else {
            self.connection.execute(
                "DELETE FROM responses WHERE request_id = ?1",
                [SqlId::new(request_id)],
            )?;
            return Ok(false);
        };
        let response = persistable.response;

        let elapsed_micros =
            i64::try_from(response.elapsed.as_micros()).map_err(|_| StorageError::InvalidData {
                message: format!("response for request {request_id} has an excessive duration"),
            })?;
        let body_size =
            i64::try_from(response.body_size).map_err(|_| StorageError::InvalidData {
                message: format!("response for request {request_id} has an excessive body size"),
            })?;
        let headers_json = encode_stored_headers(&response.headers, "response headers")?;
        let request_headers_json =
            encode_stored_headers(&response.request_headers, "request headers")?;
        let notices_json = serde_json::to_string(persistable.notices).map_err(|error| {
            StorageError::InvalidData {
                message: format!("could not encode response notices: {error}"),
            }
        })?;

        let changed = self.connection.execute(
            "INSERT INTO responses (
                request_id, status, reason, elapsed_micros, body_size,
                body_kind, body_text, truncated, headers_json, notices_json,
                sent_at_ms, request_url, remote_addr, http_version, request_headers_json
             )
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
             FROM requests WHERE id = ?1
             ON CONFLICT(request_id) DO UPDATE SET
                status = excluded.status,
                reason = excluded.reason,
                elapsed_micros = excluded.elapsed_micros,
                body_size = excluded.body_size,
                body_kind = excluded.body_kind,
                body_text = excluded.body_text,
                truncated = excluded.truncated,
                headers_json = excluded.headers_json,
                notices_json = excluded.notices_json,
                sent_at_ms = excluded.sent_at_ms,
                request_url = excluded.request_url,
                remote_addr = excluded.remote_addr,
                http_version = excluded.http_version,
                request_headers_json = excluded.request_headers_json",
            params![
                SqlId::new(request_id),
                response.status,
                response.reason,
                elapsed_micros,
                body_size,
                persistable.body_kind,
                persistable.body_text,
                persistable.truncated,
                headers_json,
                notices_json,
                response.info.sent_at_unix_ms,
                response.info.request_url,
                response.info.remote_addr,
                response.info.http_version,
                request_headers_json,
            ],
        )?;
        Ok(changed > 0)
    }

    /// Loads a consistent, complete snapshot (collection metadata, ordered
    /// folders, full requests, and variables) for explicit interchange export.
    /// Normal collection navigation continues to use the lazy list/load methods.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidData`] if `collection_id` does not exist
    /// or persisted rows are corrupt, or [`StorageError::Database`] on SQLite failures.
    pub fn load_collection_for_export(
        &self,
        collection_id: Uuid,
    ) -> Result<CollectionExportSnapshot, StorageError> {
        // A read transaction gives export one point-in-time view even if another
        // Pakpos process writes between the metadata and detail queries.
        // `unchecked_transaction` is needed because these read helpers take
        // `&self`; all calls still use this same connection and transaction.
        let transaction = self.connection.unchecked_transaction()?;
        let name = transaction
            .query_row(
                "SELECT name FROM collections WHERE id = ?1",
                [SqlId::new(collection_id)],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| StorageError::InvalidData {
                message: format!("collection {collection_id} was not found"),
            })?;
        let folders = self.list_folders(collection_id)?;
        let variables = self.list_variables(collection_id)?;
        let summaries = self.list_requests(collection_id)?;
        let requests = summaries
            .into_iter()
            .map(|summary| self.load_request(summary.id))
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(CollectionExportSnapshot {
            summary: CollectionSummary {
                id: collection_id,
                name,
            },
            folders,
            requests,
            variables,
        })
    }

    /// Atomically persists collection metadata, folder updates/deletions,
    /// modified requests, summary updates, and request deletions in one SQLite
    /// transaction.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::InvalidData`] if collection/folder/request
    /// ownership, names, or folder references are invalid,
    /// [`StorageError::RequestNotFound`] if a summary update targets a missing
    /// request, or [`StorageError::Database`] on SQLite failures.
    pub fn save_collection(
        &mut self,
        collection: &CollectionSummary,
        write: CollectionWrite<'_>,
    ) -> Result<(), StorageError> {
        validate_changes(collection, &write)?;
        // One transaction is the persistence boundary for the aggregate. Header
        // replacement or a later request failure must roll back earlier writes.
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO collections (id, name) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            params![SqlId::new(collection.id), collection.name],
        )?;

        if !write.deleted_requests.is_empty() {
            let mut delete_stmt =
                transaction.prepare("DELETE FROM requests WHERE id = ?1 AND collection_id = ?2")?;
            for request_id in write.deleted_requests {
                delete_stmt.execute(params![SqlId::new(*request_id), SqlId::new(collection.id)])?;
            }
        }

        if !write.deleted_folders.is_empty() {
            let mut delete_folder_stmt =
                transaction.prepare("DELETE FROM folders WHERE id = ?1 AND collection_id = ?2")?;
            for folder_id in write.deleted_folders {
                delete_folder_stmt
                    .execute(params![SqlId::new(*folder_id), SqlId::new(collection.id)])?;
            }
        }

        if !write.changed_folders.is_empty() {
            let mut upsert_folder_stmt = transaction.prepare(
                "INSERT INTO folders (id, collection_id, name, position)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET
                    collection_id = excluded.collection_id,
                    name = excluded.name,
                    position = excluded.position",
            )?;
            for folder in write.changed_folders {
                upsert_folder_stmt.execute(params![
                    SqlId::new(folder.id),
                    SqlId::new(folder.collection_id),
                    folder.name,
                    folder.position,
                ])?;
            }
        }

        verify_referenced_folders(&transaction, collection.id, &write)?;

        let mut saved_request_ids = HashSet::with_capacity(write.changed_requests.len());
        for request in write.changed_requests {
            save_request(&transaction, request)?;
            saved_request_ids.insert(request.summary.id);
        }

        if !write.changed_summaries.is_empty() {
            let mut update_stmt = transaction.prepare(
                "UPDATE requests
                 SET folder_id = ?1, name = ?2, position = ?3
                 WHERE id = ?4 AND collection_id = ?5",
            )?;
            for summary in write.changed_summaries {
                if saved_request_ids.contains(&summary.id) {
                    continue;
                }
                let changed = update_stmt.execute(params![
                    summary.folder_id.map(SqlId::new),
                    summary.name,
                    summary.position,
                    SqlId::new(summary.id),
                    SqlId::new(summary.collection_id),
                ])?;
                if changed == 0 {
                    return Err(StorageError::RequestNotFound(summary.id));
                }
            }
        }

        if let Some(variables) = write.variables {
            replace_variables(&transaction, collection.id, variables)?;
        }

        transaction.commit()?;
        Ok(())
    }

    fn ensure_default_collection(&mut self) -> Result<(), StorageError> {
        let has_collections: bool =
            self.connection
                .query_row("SELECT EXISTS(SELECT 1 FROM collections)", [], |row| {
                    row.get(0)
                })?;
        if !has_collections {
            self.save_collection(
                &CollectionSummary::new("Personal"),
                CollectionWrite::default(),
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    const fn connection(&self) -> &Connection {
        &self.connection
    }
}

struct StoredResponseRow {
    status: u16,
    reason: String,
    elapsed_micros: i64,
    body_size: i64,
    body_kind: String,
    body_text: Option<String>,
    truncated: bool,
    headers_json: String,
    notices_json: String,
    sent_at_unix_ms: Option<i64>,
    request_url: Option<String>,
    remote_addr: Option<String>,
    http_version: Option<String>,
    request_headers_json: String,
}

fn decode_stored_headers(
    json: &str,
    request_id: Uuid,
    label: &str,
) -> Result<Vec<ResponseHeader>, StorageError> {
    let pairs = serde_json::from_str::<Vec<(String, String)>>(json).map_err(|error| {
        StorageError::InvalidData {
            message: format!("response for request {request_id} has invalid {label}: {error}"),
        }
    })?;
    Ok(pairs
        .into_iter()
        .map(|(name, value)| ResponseHeader { name, value })
        .collect())
}

fn decode_stored_response_body(
    request_id: Uuid,
    body_kind: &str,
    body_text: Option<String>,
    truncated: bool,
    notices_json: &str,
) -> Result<ResponseBody, StorageError> {
    let kind = match body_kind {
        "empty" => return Ok(ResponseBody::Empty),
        "json" => ResponseTextKind::Json,
        "plain" => ResponseTextKind::Plain,
        "html" => ResponseTextKind::Html,
        value => {
            return Err(StorageError::InvalidData {
                message: format!(
                    "response for request {request_id} has unknown body kind {value:?}"
                ),
            });
        }
    };
    let notices = serde_json::from_str::<Vec<String>>(notices_json).map_err(|error| {
        StorageError::InvalidData {
            message: format!("response for request {request_id} has invalid notices: {error}"),
        }
    })?;
    let text = body_text.ok_or_else(|| StorageError::InvalidData {
        message: format!("response for request {request_id} has no text body"),
    })?;
    Ok(ResponseBody::Text {
        text,
        kind,
        truncated,
        saved_path: None,
        notices,
    })
}

struct PersistableResponse<'a> {
    response: &'a ResponseData,
    body_kind: &'static str,
    body_text: Option<&'a str>,
    truncated: bool,
    notices: &'a [String],
}

const fn extract_persistable_response_body(
    response: &ResponseData,
) -> Option<PersistableResponse<'_>> {
    match &response.body {
        ResponseBody::Empty => Some(PersistableResponse {
            response,
            body_kind: "empty",
            body_text: None,
            truncated: false,
            notices: &[],
        }),
        ResponseBody::Text {
            text,
            kind,
            truncated,
            saved_path: None,
            notices,
        } => {
            let body_kind = match kind {
                ResponseTextKind::Json => "json",
                ResponseTextKind::Plain => "plain",
                ResponseTextKind::Html => "html",
            };
            Some(PersistableResponse {
                response,
                body_kind,
                body_text: Some(text.as_str()),
                truncated: *truncated,
                notices: notices.as_slice(),
            })
        }
        ResponseBody::Text {
            saved_path: Some(_),
            ..
        }
        | ResponseBody::Downloaded { .. }
        | ResponseBody::DownloadFailed { .. } => None,
    }
}

struct StoredHeaderPairs<'a>(&'a [ResponseHeader]);

impl serde::Serialize for StoredHeaderPairs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq as _;

        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for header in self.0 {
            seq.serialize_element(&(header.name.as_str(), header.value.as_str()))?;
        }
        seq.end()
    }
}

fn encode_stored_headers(headers: &[ResponseHeader], label: &str) -> Result<String, StorageError> {
    serde_json::to_string(&StoredHeaderPairs(headers)).map_err(|error| StorageError::InvalidData {
        message: format!("could not encode {label}: {error}"),
    })
}

/// Resolves the default XDG SQLite database path (`$XDG_DATA_HOME/pakpos/pakpos.sqlite3`,
/// falling back to `$HOME/.local/share/pakpos/pakpos.sqlite3`).
///
/// # Errors
///
/// Returns [`StorageError::MissingDataDirectory`] if neither an absolute
/// `XDG_DATA_HOME` nor `HOME` is set in the environment.
pub fn default_database_path() -> Result<PathBuf, StorageError> {
    if let Some(path) = env::var_os("XDG_DATA_HOME") {
        let path = PathBuf::from(path);
        if path.is_absolute() {
            return Ok(path.join("pakpos").join("pakpos.sqlite3"));
        }
    }
    let home = env::var_os("HOME").ok_or(StorageError::MissingDataDirectory)?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("pakpos")
        .join("pakpos.sqlite3"))
}

fn load_body(
    connection: &Connection,
    request_id: Uuid,
    mode: BodyMode,
) -> Result<RequestBody, StorageError> {
    match mode {
        BodyMode::None => Ok(RequestBody::None),
        BodyMode::Json => Ok(RequestBody::Json(load_text_body(
            connection, request_id, "json",
        )?)),
        BodyMode::Xml => Ok(RequestBody::Xml(load_text_body(
            connection, request_id, "xml",
        )?)),
        BodyMode::Text => Ok(RequestBody::Text(load_text_body(
            connection, request_id, "text",
        )?)),
        BodyMode::FormUrlEncoded => Ok(RequestBody::FormUrlEncoded(load_key_values(
            connection,
            request_id,
            "form_urlencoded",
        )?)),
        BodyMode::Multipart => Ok(RequestBody::Multipart(load_multipart_fields(
            connection, request_id,
        )?)),
    }
}

fn load_text_body(
    connection: &Connection,
    request_id: Uuid,
    mode: &str,
) -> Result<String, StorageError> {
    Ok(connection
        .query_row(
            "SELECT content FROM request_bodies WHERE request_id = ?1 AND mode = ?2",
            params![SqlId::new(request_id), mode],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default())
}

fn load_key_values(
    connection: &Connection,
    request_id: Uuid,
    section: &str,
) -> Result<Vec<KeyValue>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT enabled, name, value
         FROM request_fields
         WHERE request_id = ?1 AND section = ?2
         ORDER BY position",
    )?;
    let rows = statement.query_map(params![SqlId::new(request_id), section], |row| {
        Ok(KeyValue {
            enabled: row.get(0)?,
            name: row.get(1)?,
            value: row.get(2)?,
        })
    })?;
    rows.map(|row| Ok(row?)).collect()
}

enum RawFieldValue {
    Text(String),
    Blob(Vec<u8>),
    InvalidType,
}

fn load_multipart_fields(
    connection: &Connection,
    request_id: Uuid,
) -> Result<Vec<MultipartField>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT enabled, name, value_kind, value
         FROM request_fields
         WHERE request_id = ?1 AND section = 'multipart'
         ORDER BY position",
    )?;
    let rows = statement.query_map([SqlId::new(request_id)], |row| {
        let value = match row.get_ref(3)? {
            ValueRef::Text(bytes) => std::str::from_utf8(bytes)
                .map_or(RawFieldValue::InvalidType, |text| {
                    RawFieldValue::Text(text.to_owned())
                }),
            ValueRef::Blob(bytes) => RawFieldValue::Blob(bytes.to_vec()),
            _ => RawFieldValue::InvalidType,
        };
        Ok((
            row.get::<_, bool>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            value,
        ))
    })?;

    rows.map(|row| {
        let (enabled, name, kind, raw_value) = row?;
        let value = match (kind.as_str(), raw_value) {
            ("text", RawFieldValue::Text(text)) => MultipartValue::Text(text),
            ("file", RawFieldValue::Blob(bytes)) => MultipartValue::File(bytes_to_path(bytes)),
            ("text", _) => {
                return Err(StorageError::InvalidData {
                    message: format!(
                        "request {request_id} has a multipart text value that is not UTF-8 text"
                    ),
                });
            }
            ("file", _) => {
                return Err(StorageError::InvalidData {
                    message: format!(
                        "request {request_id} has a multipart file value that is not a blob"
                    ),
                });
            }
            (other, _) => {
                return Err(StorageError::InvalidData {
                    message: format!(
                        "request {request_id} has unknown multipart value kind {other:?}"
                    ),
                });
            }
        };
        Ok(MultipartField {
            enabled,
            name,
            value,
        })
    })
    .collect()
}

fn validate_changes(
    collection: &CollectionSummary,
    write: &CollectionWrite<'_>,
) -> Result<(), StorageError> {
    if collection.name.trim().is_empty() {
        return Err(StorageError::InvalidData {
            message: "a collection name cannot be empty".to_owned(),
        });
    }
    for folder in write.changed_folders {
        if folder.collection_id != collection.id {
            return Err(StorageError::InvalidData {
                message: format!("folder {} does not belong to this collection", folder.id),
            });
        }
        if folder.name.trim().is_empty() {
            return Err(StorageError::InvalidData {
                message: format!("folder {} has an empty name", folder.id),
            });
        }
    }
    let deleted_folders: Option<HashSet<Uuid>> = (!write.deleted_folders.is_empty())
        .then(|| write.deleted_folders.iter().copied().collect());
    for summary in write.changed_summaries.iter().chain(
        write
            .changed_requests
            .iter()
            .map(|request| &request.summary),
    ) {
        if summary.collection_id != collection.id {
            return Err(StorageError::InvalidData {
                message: format!("request {} does not belong to this collection", summary.id),
            });
        }
        if summary.name.trim().is_empty() {
            return Err(StorageError::InvalidData {
                message: format!("request {} has an empty name", summary.id),
            });
        }
        if let Some(folder_id) = summary.folder_id
            && deleted_folders
                .as_ref()
                .is_some_and(|deleted| deleted.contains(&folder_id))
        {
            return Err(StorageError::InvalidData {
                message: format!(
                    "request {} references deleted folder {folder_id}",
                    summary.id
                ),
            });
        }
    }
    Ok(())
}

fn verify_referenced_folders(
    transaction: &Transaction<'_>,
    collection_id: Uuid,
    write: &CollectionWrite<'_>,
) -> Result<(), StorageError> {
    let mut referenced = write
        .changed_requests
        .iter()
        .map(|request| request.summary.folder_id)
        .chain(
            write
                .changed_summaries
                .iter()
                .map(|summary| summary.folder_id),
        )
        .flatten()
        .peekable();
    if referenced.peek().is_none() {
        return Ok(());
    }
    // Folders in `changed_folders` already passed ownership validation and were
    // upserted into `folders` earlier in this transaction, so skip SQL re-checks.
    let mut checked_folders: HashSet<Uuid> = write
        .changed_folders
        .iter()
        .map(|folder| folder.id)
        .collect();
    let mut check_stmt = None;
    for folder_id in referenced {
        if !checked_folders.insert(folder_id) {
            continue;
        }
        let statement = match check_stmt.as_mut() {
            Some(statement) => statement,
            None => check_stmt.insert(transaction.prepare(
                "SELECT EXISTS(SELECT 1 FROM folders WHERE id = ?1 AND collection_id = ?2)",
            )?),
        };
        let exists: bool = statement.query_row(
            params![SqlId::new(folder_id), SqlId::new(collection_id)],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(StorageError::InvalidData {
                message: format!("folder {folder_id} does not belong to this collection"),
            });
        }
    }
    Ok(())
}

fn save_request(
    transaction: &Transaction<'_>,
    request: &CollectionRequest,
) -> Result<(), StorageError> {
    let request_id = SqlId::new(request.summary.id);
    let body_mode = request.request.body.mode();
    transaction.execute(
        "INSERT INTO requests (id, collection_id, folder_id, name, position, method, url, body_mode)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
            collection_id = excluded.collection_id,
            folder_id = excluded.folder_id,
            name = excluded.name,
            position = excluded.position,
            method = excluded.method,
            url = excluded.url,
            body_mode = excluded.body_mode",
        params![
            request_id,
            SqlId::new(request.summary.collection_id),
            request.summary.folder_id.map(SqlId::new),
            request.summary.name,
            request.summary.position,
            request.request.method.as_str(),
            request.request.url,
            body_mode.as_str(),
        ],
    )?;

    replace_key_values(transaction, &request_id, "param", &request.request.params)?;
    replace_key_values(transaction, &request_id, "header", &request.request.headers)?;

    // Persist only the active body mode so inactive modes' saved drafts stay intact.
    match &request.request.body {
        RequestBody::None => {}
        RequestBody::Json(content) => {
            save_text_body(transaction, &request_id, "json", content)?;
        }
        RequestBody::Xml(content) => {
            save_text_body(transaction, &request_id, "xml", content)?;
        }
        RequestBody::Text(content) => {
            save_text_body(transaction, &request_id, "text", content)?;
        }
        RequestBody::FormUrlEncoded(fields) => {
            replace_key_values(transaction, &request_id, "form_urlencoded", fields)?;
        }
        RequestBody::Multipart(fields) => {
            replace_multipart_fields(transaction, &request_id, fields)?;
        }
    }
    Ok(())
}

fn save_text_body(
    transaction: &Transaction<'_>,
    request_id: &SqlId,
    mode: &str,
    content: &str,
) -> Result<(), StorageError> {
    if content.is_empty() {
        transaction.execute(
            "DELETE FROM request_bodies WHERE request_id = ?1 AND mode = ?2",
            params![request_id, mode],
        )?;
    } else {
        transaction.execute(
            "INSERT INTO request_bodies (request_id, mode, content)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(request_id, mode) DO UPDATE SET content = excluded.content",
            params![request_id, mode, content],
        )?;
    }
    Ok(())
}

fn field_position_u32(position: usize) -> Result<u32, StorageError> {
    u32::try_from(position).map_err(|_| StorageError::InvalidData {
        message: "too many request fields to persist".to_owned(),
    })
}

fn replace_variables(
    transaction: &Transaction<'_>,
    collection_id: Uuid,
    variables: &[CollectionVariable],
) -> Result<(), StorageError> {
    let collection_id = SqlId::new(collection_id);
    transaction.execute(
        "DELETE FROM collection_variables WHERE collection_id = ?1",
        [&collection_id],
    )?;
    if variables.is_empty() {
        return Ok(());
    }
    let mut insert = transaction.prepare(
        "INSERT INTO collection_variables
            (collection_id, position, enabled, name, value, secret)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (position, variable) in variables.iter().enumerate() {
        let position = field_position_u32(position)?;
        insert.execute(params![
            &collection_id,
            position,
            variable.enabled,
            variable.name,
            variable.value,
            variable.secret,
        ])?;
    }
    Ok(())
}

fn replace_key_values(
    transaction: &Transaction<'_>,
    request_id: &SqlId,
    section: &str,
    rows: &[KeyValue],
) -> Result<(), StorageError> {
    transaction.execute(
        "DELETE FROM request_fields WHERE request_id = ?1 AND section = ?2",
        params![request_id, section],
    )?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut insert = transaction.prepare(
        "INSERT INTO request_fields
            (request_id, section, position, enabled, name, value_kind, value)
         VALUES (?1, ?2, ?3, ?4, ?5, 'text', ?6)",
    )?;
    for (position, row) in rows.iter().enumerate() {
        let position = field_position_u32(position)?;
        insert.execute(params![
            request_id,
            section,
            position,
            row.enabled,
            row.name,
            row.value,
        ])?;
    }
    Ok(())
}

fn replace_multipart_fields(
    transaction: &Transaction<'_>,
    request_id: &SqlId,
    fields: &[MultipartField],
) -> Result<(), StorageError> {
    transaction.execute(
        "DELETE FROM request_fields WHERE request_id = ?1 AND section = 'multipart'",
        [request_id],
    )?;
    if fields.is_empty() {
        return Ok(());
    }
    let mut insert_text = transaction.prepare(
        "INSERT INTO request_fields
            (request_id, section, position, enabled, name, value_kind, value)
         VALUES (?1, 'multipart', ?2, ?3, ?4, 'text', ?5)",
    )?;
    let mut insert_file = transaction.prepare(
        "INSERT INTO request_fields
            (request_id, section, position, enabled, name, value_kind, value)
         VALUES (?1, 'multipart', ?2, ?3, ?4, 'file', ?5)",
    )?;
    for (position, field) in fields.iter().enumerate() {
        let position = field_position_u32(position)?;
        match &field.value {
            MultipartValue::Text(value) => {
                insert_text.execute(params![
                    request_id,
                    position,
                    field.enabled,
                    field.name,
                    value
                ])?;
            }
            MultipartValue::File(path) => {
                insert_file.execute(params![
                    request_id,
                    position,
                    field.enabled,
                    field.name,
                    path_to_bytes(path),
                ])?;
            }
        }
    }
    Ok(())
}

fn parse_http_method(value: &str) -> Result<Method, StorageError> {
    parse_supported_method(value).map_err(|error| StorageError::InvalidData {
        message: error.to_string(),
    })
}

fn parse_uuid(value: &str) -> Result<Uuid, StorageError> {
    Uuid::parse_str(value).map_err(|_| StorageError::InvalidData {
        message: format!("invalid stored identifier {value:?}"),
    })
}

fn path_to_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn bytes_to_path(value: Vec<u8>) -> PathBuf {
    std::ffi::OsString::from_vec(value).into()
}

fn restrict_directory(path: &Path) -> Result<(), StorageError> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|source| {
        StorageError::Filesystem {
            path: path.to_path_buf(),
            source,
        }
    })
}

fn restrict_file(path: &Path) -> Result<(), StorageError> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|source| {
        StorageError::Filesystem {
            path: path.to_path_buf(),
            source,
        }
    })
}

mod error;
mod schema;

pub use error::StorageError;
use schema::initialize;

#[cfg(test)]
mod tests;
