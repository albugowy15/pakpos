//! Current SQLite schema initialization.
//!
//! Startup creates the 6-table strict schema directly in one transaction:
//! initialization either leaves a complete usable schema or rolls back all
//! partial changes. Foreign-key cascades keep per-mode request bodies, fields,
//! and latest responses aligned with their owning requests.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension};

use super::StorageError;

/// Create the current schema directly in a single transaction.
pub(super) fn initialize(connection: &mut Connection) -> Result<(), StorageError> {
    let transaction = connection.transaction().map_err(StorageError::Database)?;
    transaction
        .execute_batch(
            "
            CREATE TABLE IF NOT EXISTS collections (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL
            ) STRICT;

            CREATE TABLE IF NOT EXISTS requests (
                id TEXT PRIMARY KEY NOT NULL,
                collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                position INTEGER NOT NULL CHECK (position >= 0),
                method TEXT NOT NULL,
                url TEXT NOT NULL,
                body_mode TEXT NOT NULL CHECK (
                    body_mode IN ('none', 'json', 'xml', 'form_urlencoded', 'text', 'multipart')
                )
            ) STRICT;

            CREATE INDEX IF NOT EXISTS requests_order
            ON requests(collection_id, position, id);

            CREATE TABLE IF NOT EXISTS request_bodies (
                request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                mode TEXT NOT NULL CHECK (mode IN ('json', 'xml', 'text')),
                content TEXT NOT NULL,
                PRIMARY KEY (request_id, mode)
            ) STRICT;

            CREATE TABLE IF NOT EXISTS request_fields (
                request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                section TEXT NOT NULL CHECK (
                    section IN ('param', 'header', 'form_urlencoded', 'multipart')
                ),
                position INTEGER NOT NULL CHECK (position >= 0),
                enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                name TEXT NOT NULL,
                value_kind TEXT NOT NULL DEFAULT 'text' CHECK (value_kind IN ('text', 'file')),
                value ANY NOT NULL,
                PRIMARY KEY (request_id, section, position),
                CHECK (
                    (value_kind = 'text' AND typeof(value) = 'text')
                    OR (section = 'multipart' AND value_kind = 'file' AND typeof(value) = 'blob')
                )
            ) STRICT;

            CREATE TABLE IF NOT EXISTS responses (
                request_id TEXT PRIMARY KEY NOT NULL
                    REFERENCES requests(id) ON DELETE CASCADE,
                status INTEGER NOT NULL CHECK (status BETWEEN 100 AND 999),
                reason TEXT NOT NULL,
                elapsed_micros INTEGER NOT NULL CHECK (elapsed_micros >= 0),
                body_size INTEGER NOT NULL CHECK (body_size >= 0),
                body_kind TEXT NOT NULL CHECK (
                    body_kind IN ('empty', 'json', 'plain', 'html')
                ),
                body_text TEXT,
                truncated INTEGER NOT NULL CHECK (truncated IN (0, 1)),
                headers_json TEXT NOT NULL DEFAULT '[]',
                notices_json TEXT NOT NULL DEFAULT '[]',
                sent_at_ms INTEGER,
                request_url TEXT,
                remote_addr TEXT,
                http_version TEXT,
                request_headers_json TEXT NOT NULL DEFAULT '[]',
                CHECK (
                    (body_kind = 'empty' AND body_text IS NULL AND truncated = 0)
                    OR (body_kind != 'empty' AND body_text IS NOT NULL)
                )
            ) STRICT;

            CREATE TABLE IF NOT EXISTS application_settings (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            ) STRICT;
            ",
        )
        .map_err(StorageError::Database)?;

    // Drop orphaned pre-v0.5.1 tables when the current 6-table `requests(id)`
    // schema is active. Their legacy `REFERENCES requests(node_id)` foreign
    // keys otherwise cause SQLite `foreign key mismatch` errors on writes.
    let has_current_requests_schema: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('requests') WHERE name = 'id')",
            [],
            |row| row.get(0),
        )
        .map_err(StorageError::Database)?;
    if has_current_requests_schema {
        transaction
            .execute_batch(
                "
                DROP TABLE IF EXISTS request_headers;
                DROP TABLE IF EXISTS form_urlencoded_fields;
                DROP TABLE IF EXISTS multipart_fields;
                DROP TABLE IF EXISTS response_headers;
                DROP TABLE IF EXISTS response_notices;
                DROP TABLE IF EXISTS collection_nodes;
                ",
            )
            .map_err(StorageError::Database)?;
    }

    // Upgrade pre-params databases whose `request_fields.section` CHECK constraint
    // predates `'param'`. No other table references `request_fields`, so rebuilding
    // it inside the transaction preserves every row (including binary file paths).
    let request_fields_sql: Option<String> = transaction
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'request_fields'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(StorageError::Database)?;
    if request_fields_sql
        .as_deref()
        .is_some_and(|sql| !sql.contains("'param'"))
    {
        transaction
            .execute_batch(
                "
                CREATE TABLE request_fields_migrated (
                    request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                    section TEXT NOT NULL CHECK (
                        section IN ('param', 'header', 'form_urlencoded', 'multipart')
                    ),
                    position INTEGER NOT NULL CHECK (position >= 0),
                    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                    name TEXT NOT NULL,
                    value_kind TEXT NOT NULL DEFAULT 'text' CHECK (value_kind IN ('text', 'file')),
                    value ANY NOT NULL,
                    PRIMARY KEY (request_id, section, position),
                    CHECK (
                        (value_kind = 'text' AND typeof(value) = 'text')
                        OR (section = 'multipart' AND value_kind = 'file' AND typeof(value) = 'blob')
                    )
                ) STRICT;

                INSERT INTO request_fields_migrated
                    (request_id, section, position, enabled, name, value_kind, value)
                SELECT request_id, section, position, enabled, name, value_kind, value
                FROM request_fields;

                DROP TABLE request_fields;
                ALTER TABLE request_fields_migrated RENAME TO request_fields;
                ",
            )
            .map_err(StorageError::Database)?;
    }

    // Upgrade existing `responses` tables with exchange metadata and sent
    // request headers columns while preserving previously stored responses.
    let existing_response_columns: HashSet<String> = {
        let mut statement = transaction
            .prepare("SELECT name FROM pragma_table_info('responses')")
            .map_err(StorageError::Database)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(StorageError::Database)?;
        rows.collect::<Result<_, _>>()
            .map_err(StorageError::Database)?
    };
    for (column, alter_sql) in [
        (
            "sent_at_ms",
            "ALTER TABLE responses ADD COLUMN sent_at_ms INTEGER",
        ),
        (
            "request_url",
            "ALTER TABLE responses ADD COLUMN request_url TEXT",
        ),
        (
            "remote_addr",
            "ALTER TABLE responses ADD COLUMN remote_addr TEXT",
        ),
        (
            "http_version",
            "ALTER TABLE responses ADD COLUMN http_version TEXT",
        ),
        (
            "request_headers_json",
            "ALTER TABLE responses ADD COLUMN request_headers_json TEXT NOT NULL DEFAULT '[]'",
        ),
    ] {
        if !existing_response_columns.contains(column) {
            transaction
                .execute(alter_sql, [])
                .map_err(StorageError::Database)?;
        }
    }

    transaction.commit().map_err(StorageError::Database)
}
