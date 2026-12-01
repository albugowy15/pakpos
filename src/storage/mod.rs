//! SQLite persistence adapter for collections, requests, per-mode bodies, and responses.
//!
//! [`CollectionStore`] owns one connection and exposes collection-level
//! operations rather than table-specific repositories. A save validates
//! ownership and commits its collection, request, field, body, and deletion
//! changes in one transaction, so callers never observe partial state.
//!
//! Normal reads are deliberately lazy: collection lists return summaries,
//! request lists read lightweight metadata from `requests` without touching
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
    collections::{CollectionRequest, CollectionSummary, RequestSummary},
    config::STORAGE_BUSY_TIMEOUT,
    models::{
        BodyMode, KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody,
        parse_supported_method,
    },
    response::{ResponseBody, ResponseData, ResponseHeader, ResponseInfo, ResponseTextKind},
};

#[cfg(feature = "storage-profiling")]
thread_local! {
    static PROFILED_STATEMENTS: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(feature = "storage-profiling")]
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
    pub value: T,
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
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::Borrowed(
            rusqlite::types::ValueRef::Text(&self.0),
        ))
    }
}

pub struct CollectionStore {
    connection: Connection,
}

impl CollectionStore {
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

    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref();
        let mut connection = Connection::open(path).map_err(StorageError::Database)?;
        connection
            .busy_timeout(STORAGE_BUSY_TIMEOUT)
            .map_err(StorageError::Database)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(StorageError::Database)?;

        initialize(&mut connection)?;
        Ok(Self { connection })
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let mut connection = Connection::open_in_memory().map_err(StorageError::Database)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(StorageError::Database)?;
        initialize(&mut connection)?;
        Ok(Self { connection })
    }

    /// Counts SQLite statements executed by one storage operation.
    ///
    /// This is available only to opt-in performance tooling so normal builds do
    /// not enable SQLite tracing or pay profiling overhead. The callback and
    /// counter are scoped to the current thread and connection.
    #[cfg(feature = "storage-profiling")]
    pub fn profile<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, StorageError>,
    ) -> Result<StorageProfile<T>, StorageError> {
        PROFILED_STATEMENTS.with(|count| count.set(Some(0)));
        self.connection.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(count_profiled_statement),
        );

        let result = operation(self);

        self.connection.trace_v2(TraceEventCodes::empty(), None);
        let statement_count = PROFILED_STATEMENTS.with(|count| count.take().unwrap_or_default());
        result.map(|value| StorageProfile {
            value,
            statement_count,
        })
    }

    pub fn list_collections(&self) -> Result<Vec<CollectionSummary>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name FROM collections ORDER BY name COLLATE NOCASE, id")
            .map_err(StorageError::Database)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(StorageError::Database)?;

        rows.map(|row| {
            let (id, name) = row.map_err(StorageError::Database)?;
            Ok(CollectionSummary {
                id: parse_uuid(&id)?,
                name,
            })
        })
        .collect()
    }

    /// Returns the collection that was last made active, if it still exists.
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
            .optional()
            .map_err(StorageError::Database)?
            .map(|(id, name)| {
                Ok(CollectionSummary {
                    id: parse_uuid(&id)?,
                    name,
                })
            })
            .transpose()
    }

    /// Records an active collection without modifying its saved contents.
    pub fn mark_collection_opened(&mut self, collection_id: Uuid) -> Result<(), StorageError> {
        let changed = self
            .connection
            .execute(
                "INSERT INTO application_settings (key, value)
                 SELECT 'last_opened_collection_id', id
                 FROM collections
                 WHERE id = ?1
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [SqlId::new(collection_id)],
            )
            .map_err(StorageError::Database)?;
        if changed == 0 {
            return Err(StorageError::InvalidData {
                message: format!("collection {collection_id} was not found"),
            });
        }
        Ok(())
    }

    pub fn list_requests(&self, collection_id: Uuid) -> Result<Vec<RequestSummary>, StorageError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, name, position, method
                 FROM requests
                 WHERE collection_id = ?1
                 ORDER BY position, id",
            )
            .map_err(StorageError::Database)?;
        let rows = statement
            .query_map([SqlId::new(collection_id)], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(StorageError::Database)?;

        rows.map(|row| {
            let (id, name, position, method) = row.map_err(StorageError::Database)?;
            Ok(RequestSummary {
                id: parse_uuid(&id)?,
                collection_id,
                name,
                position,
                method: parse_http_method(&method)?,
            })
        })
        .collect()
    }

    pub fn load_request(&self, request_id: Uuid) -> Result<CollectionRequest, StorageError> {
        let row = self
            .connection
            .query_row(
                "SELECT collection_id, name, position, method, url, body_mode
                 FROM requests
                 WHERE id = ?1",
                [SqlId::new(request_id)],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u32>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(StorageError::Database)?
            .ok_or(StorageError::RequestNotFound(request_id))?;

        let (collection_id, name, position, method, url, body_mode_str) = row;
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
    pub fn switch_request_body_mode(
        &mut self,
        request_id: Uuid,
        mode: BodyMode,
    ) -> Result<RequestBody, StorageError> {
        let transaction = self
            .connection
            .transaction()
            .map_err(StorageError::Database)?;
        let changed = transaction
            .execute(
                "UPDATE requests SET body_mode = ?1 WHERE id = ?2",
                params![mode.as_str(), SqlId::new(request_id)],
            )
            .map_err(StorageError::Database)?;
        if changed == 0 {
            return Err(StorageError::RequestNotFound(request_id));
        }
        let body = load_body(&transaction, request_id, mode)?;
        transaction.commit().map_err(StorageError::Database)?;
        Ok(body)
    }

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
                    Ok((
                        row.get::<_, u16>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, Option<i64>>(9)?,
                        row.get::<_, Option<String>>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, String>(13)?,
                    ))
                },
            )
            .optional()
            .map_err(StorageError::Database)?;
        let Some((
            status,
            reason,
            elapsed_micros,
            body_size,
            body_kind,
            body_text,
            truncated,
            headers_json,
            notices_json,
            sent_at_unix_ms,
            request_url,
            remote_addr,
            http_version,
            request_headers_json,
        )) = stored
        else {
            return Ok(None);
        };

        let headers = serde_json::from_str::<Vec<(String, String)>>(&headers_json)
            .map_err(|error| StorageError::InvalidData {
                message: format!("response for request {request_id} has invalid headers: {error}"),
            })?
            .into_iter()
            .map(|(name, value)| ResponseHeader { name, value })
            .collect();
        let request_headers = serde_json::from_str::<Vec<(String, String)>>(&request_headers_json)
            .map_err(|error| StorageError::InvalidData {
                message: format!(
                    "response for request {request_id} has invalid request headers: {error}"
                ),
            })?
            .into_iter()
            .map(|(name, value)| ResponseHeader { name, value })
            .collect();
        let body = match body_kind.as_str() {
            "empty" => ResponseBody::Empty,
            "json" | "plain" | "html" => {
                let notices =
                    serde_json::from_str::<Vec<String>>(&notices_json).map_err(|error| {
                        StorageError::InvalidData {
                            message: format!(
                                "response for request {request_id} has invalid notices: {error}"
                            ),
                        }
                    })?;
                ResponseBody::Text {
                    text: body_text.ok_or_else(|| StorageError::InvalidData {
                        message: format!("response for request {request_id} has no text body"),
                    })?,
                    kind: match body_kind.as_str() {
                        "json" => ResponseTextKind::Json,
                        "plain" => ResponseTextKind::Plain,
                        "html" => ResponseTextKind::Html,
                        _ => unreachable!(),
                    },
                    truncated,
                    saved_path: None,
                    notices,
                }
            }
            value => {
                return Err(StorageError::InvalidData {
                    message: format!(
                        "response for request {request_id} has unknown body kind {value:?}"
                    ),
                });
            }
        };
        Ok(Some(ResponseData {
            status,
            reason,
            elapsed: Duration::from_micros(elapsed_micros as u64),
            body_size: body_size as u64,
            info: ResponseInfo {
                sent_at_unix_ms,
                request_url,
                remote_addr,
                http_version,
            },
            request_headers,
            headers,
            body,
        }))
    }

    pub fn replace_response(
        &mut self,
        request_id: Uuid,
        response: Option<&ResponseData>,
    ) -> Result<bool, StorageError> {
        let Some(response) = response.filter(|response| response.is_persistable()) else {
            self.connection
                .execute(
                    "DELETE FROM responses WHERE request_id = ?1",
                    [SqlId::new(request_id)],
                )
                .map_err(StorageError::Database)?;
            return Ok(false);
        };

        let elapsed_micros =
            i64::try_from(response.elapsed.as_micros()).map_err(|_| StorageError::InvalidData {
                message: format!("response for request {request_id} has an excessive duration"),
            })?;
        let body_size =
            i64::try_from(response.body_size).map_err(|_| StorageError::InvalidData {
                message: format!("response for request {request_id} has an excessive body size"),
            })?;
        let (body_kind, body_text, truncated, notices) = match &response.body {
            ResponseBody::Empty => ("empty", None, false, &[][..]),
            ResponseBody::Text {
                text,
                kind,
                truncated,
                saved_path: None,
                notices,
            } => (
                match kind {
                    ResponseTextKind::Json => "json",
                    ResponseTextKind::Plain => "plain",
                    ResponseTextKind::Html => "html",
                },
                Some(text.as_str()),
                *truncated,
                notices.as_slice(),
            ),
            _ => unreachable!("non-persistable responses were filtered above"),
        };

        let header_pairs: Vec<(&str, &str)> = response
            .headers
            .iter()
            .map(|h| (h.name.as_str(), h.value.as_str()))
            .collect();
        let headers_json =
            serde_json::to_string(&header_pairs).map_err(|error| StorageError::InvalidData {
                message: format!("could not encode response headers: {error}"),
            })?;
        let request_header_pairs: Vec<(&str, &str)> = response
            .request_headers
            .iter()
            .map(|h| (h.name.as_str(), h.value.as_str()))
            .collect();
        let request_headers_json =
            serde_json::to_string(&request_header_pairs).map_err(|error| {
                StorageError::InvalidData {
                    message: format!("could not encode request headers: {error}"),
                }
            })?;
        let notices_json =
            serde_json::to_string(notices).map_err(|error| StorageError::InvalidData {
                message: format!("could not encode response notices: {error}"),
            })?;

        let changed = self
            .connection
            .execute(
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
                    body_kind,
                    body_text,
                    truncated,
                    headers_json,
                    notices_json,
                    response.info.sent_at_unix_ms,
                    response.info.request_url,
                    response.info.remote_addr,
                    response.info.http_version,
                    request_headers_json,
                ],
            )
            .map_err(StorageError::Database)?;
        Ok(changed > 0)
    }

    /// Loads a consistent, complete snapshot for explicit interchange export.
    /// Normal collection navigation continues to use the lazy list/load methods.
    pub fn load_collection_for_export(
        &self,
        collection_id: Uuid,
    ) -> Result<(CollectionSummary, Vec<CollectionRequest>), StorageError> {
        // A read transaction gives export one point-in-time view even if another
        // Pakpos process writes between the metadata and detail queries.
        // `unchecked_transaction` is needed because these read helpers take
        // `&self`; all calls still use this same connection and transaction.
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(StorageError::Database)?;
        let name = transaction
            .query_row(
                "SELECT name FROM collections WHERE id = ?1",
                [SqlId::new(collection_id)],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(StorageError::Database)?
            .ok_or_else(|| StorageError::InvalidData {
                message: format!("collection {collection_id} was not found"),
            })?;
        let summaries = self.list_requests(collection_id)?;
        let requests = summaries
            .into_iter()
            .map(|summary| self.load_request(summary.id))
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit().map_err(StorageError::Database)?;
        Ok((
            CollectionSummary {
                id: collection_id,
                name,
            },
            requests,
        ))
    }

    pub fn save_collection(
        &mut self,
        collection: &CollectionSummary,
        changed_summaries: &[RequestSummary],
        changed_requests: &[CollectionRequest],
        deleted_requests: &[Uuid],
    ) -> Result<(), StorageError> {
        validate_changes(collection, changed_summaries, changed_requests)?;
        // One transaction is the persistence boundary for the aggregate. Header
        // replacement or a later request failure must roll back earlier writes.
        let transaction = self
            .connection
            .transaction()
            .map_err(StorageError::Database)?;
        transaction
            .execute(
                "INSERT INTO collections (id, name) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name",
                params![SqlId::new(collection.id), collection.name],
            )
            .map_err(StorageError::Database)?;

        for request_id in deleted_requests {
            transaction
                .execute(
                    "DELETE FROM requests WHERE id = ?1 AND collection_id = ?2",
                    params![SqlId::new(*request_id), SqlId::new(collection.id)],
                )
                .map_err(StorageError::Database)?;
        }

        let mut saved_request_ids = HashSet::with_capacity(changed_requests.len());
        for request in changed_requests {
            save_request(&transaction, request)?;
            saved_request_ids.insert(request.summary.id);
        }

        for summary in changed_summaries {
            if saved_request_ids.contains(&summary.id) {
                continue;
            }
            let changed = transaction
                .execute(
                    "UPDATE requests
                     SET name = ?1, position = ?2
                     WHERE id = ?3 AND collection_id = ?4",
                    params![
                        summary.name,
                        summary.position,
                        SqlId::new(summary.id),
                        SqlId::new(summary.collection_id),
                    ],
                )
                .map_err(StorageError::Database)?;
            if changed == 0 {
                return Err(StorageError::RequestNotFound(summary.id));
            }
        }

        transaction.commit().map_err(StorageError::Database)
    }

    fn ensure_default_collection(&mut self) -> Result<(), StorageError> {
        let has_collections: bool = self
            .connection
            .query_row("SELECT EXISTS(SELECT 1 FROM collections)", [], |row| {
                row.get(0)
            })
            .map_err(StorageError::Database)?;
        if !has_collections {
            self.save_collection(&CollectionSummary::new("Personal"), &[], &[], &[])?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn connection(&self) -> &Connection {
        &self.connection
    }
}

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
    connection
        .query_row(
            "SELECT content FROM request_bodies WHERE request_id = ?1 AND mode = ?2",
            params![SqlId::new(request_id), mode],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(StorageError::Database)
        .map(Option::unwrap_or_default)
}

fn load_key_values(
    connection: &Connection,
    request_id: Uuid,
    section: &str,
) -> Result<Vec<KeyValue>, StorageError> {
    let mut statement = connection
        .prepare(
            "SELECT enabled, name, value
             FROM request_fields
             WHERE request_id = ?1 AND section = ?2
             ORDER BY position",
        )
        .map_err(StorageError::Database)?;
    statement
        .query_map(params![SqlId::new(request_id), section], |row| {
            Ok(KeyValue {
                enabled: row.get(0)?,
                name: row.get(1)?,
                value: row.get(2)?,
            })
        })
        .map_err(StorageError::Database)?
        .map(|row| row.map_err(StorageError::Database))
        .collect()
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
    let mut statement = connection
        .prepare(
            "SELECT enabled, name, value_kind, value
             FROM request_fields
             WHERE request_id = ?1 AND section = 'multipart'
             ORDER BY position",
        )
        .map_err(StorageError::Database)?;
    let rows = statement
        .query_map([SqlId::new(request_id)], |row| {
            let value = match row.get_ref(3)? {
                ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
                    Ok(text) => RawFieldValue::Text(text.to_owned()),
                    Err(_) => RawFieldValue::InvalidType,
                },
                ValueRef::Blob(bytes) => RawFieldValue::Blob(bytes.to_vec()),
                _ => RawFieldValue::InvalidType,
            };
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                value,
            ))
        })
        .map_err(StorageError::Database)?;

    rows.map(|row| {
        let (enabled, name, kind, raw_value) = row.map_err(StorageError::Database)?;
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
    summaries: &[RequestSummary],
    requests: &[CollectionRequest],
) -> Result<(), StorageError> {
    if collection.name.trim().is_empty() {
        return Err(StorageError::InvalidData {
            message: "a collection name cannot be empty".to_owned(),
        });
    }
    for summary in summaries {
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
    }
    for request in requests {
        if request.summary.collection_id != collection.id {
            return Err(StorageError::InvalidData {
                message: format!(
                    "request {} does not belong to this collection",
                    request.summary.id
                ),
            });
        }
        if request.summary.name.trim().is_empty() {
            return Err(StorageError::InvalidData {
                message: format!("request {} has an empty name", request.summary.id),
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
    transaction
        .execute(
            "INSERT INTO requests (id, collection_id, name, position, method, url, body_mode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                collection_id = excluded.collection_id,
                name = excluded.name,
                position = excluded.position,
                method = excluded.method,
                url = excluded.url,
                body_mode = excluded.body_mode",
            params![
                request_id,
                SqlId::new(request.summary.collection_id),
                request.summary.name,
                request.summary.position,
                request.request.method.as_str(),
                request.request.url,
                body_mode.as_str(),
            ],
        )
        .map_err(StorageError::Database)?;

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
        transaction
            .execute(
                "DELETE FROM request_bodies WHERE request_id = ?1 AND mode = ?2",
                params![request_id, mode],
            )
            .map_err(StorageError::Database)?;
    } else {
        transaction
            .execute(
                "INSERT INTO request_bodies (request_id, mode, content)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(request_id, mode) DO UPDATE SET content = excluded.content",
                params![request_id, mode, content],
            )
            .map_err(StorageError::Database)?;
    }
    Ok(())
}

fn replace_key_values(
    transaction: &Transaction<'_>,
    request_id: &SqlId,
    section: &str,
    rows: &[KeyValue],
) -> Result<(), StorageError> {
    transaction
        .execute(
            "DELETE FROM request_fields WHERE request_id = ?1 AND section = ?2",
            params![request_id, section],
        )
        .map_err(StorageError::Database)?;
    for (position, row) in rows.iter().enumerate() {
        transaction
            .execute(
                "INSERT INTO request_fields
                    (request_id, section, position, enabled, name, value_kind, value)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'text', ?6)",
                params![
                    request_id,
                    section,
                    position as u32,
                    row.enabled,
                    row.name,
                    row.value,
                ],
            )
            .map_err(StorageError::Database)?;
    }
    Ok(())
}

fn replace_multipart_fields(
    transaction: &Transaction<'_>,
    request_id: &SqlId,
    fields: &[MultipartField],
) -> Result<(), StorageError> {
    transaction
        .execute(
            "DELETE FROM request_fields WHERE request_id = ?1 AND section = 'multipart'",
            [request_id],
        )
        .map_err(StorageError::Database)?;
    for (position, field) in fields.iter().enumerate() {
        match &field.value {
            MultipartValue::Text(value) => {
                transaction
                    .execute(
                        "INSERT INTO request_fields
                            (request_id, section, position, enabled, name, value_kind, value)
                         VALUES (?1, 'multipart', ?2, ?3, ?4, 'text', ?5)",
                        params![
                            request_id,
                            position as u32,
                            field.enabled,
                            field.name,
                            value
                        ],
                    )
                    .map_err(StorageError::Database)?;
            }
            MultipartValue::File(path) => {
                transaction
                    .execute(
                        "INSERT INTO request_fields
                            (request_id, section, position, enabled, name, value_kind, value)
                         VALUES (?1, 'multipart', ?2, ?3, ?4, 'file', ?5)",
                        params![
                            request_id,
                            position as u32,
                            field.enabled,
                            field.name,
                            path_to_bytes(path),
                        ],
                    )
                    .map_err(StorageError::Database)?;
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
