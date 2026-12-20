//! Persistence contract tests.
//!
//! Each test uses an isolated in-memory or temporary SQLite database to exercise
//! transactions, lazy reads, per-mode body persistence, cascading deletes,
//! restart persistence, private file modes, and lossless Linux path storage.

use std::assert_matches;

use super::*;

fn collection(name: &str) -> CollectionSummary {
    CollectionSummary::new(name)
}

fn request(url: &str) -> Request {
    Request {
        method: Method::POST,
        url: url.to_owned(),
        params: vec![
            KeyValue::enabled("filter", "active"),
            KeyValue {
                enabled: false,
                name: "filter".to_owned(),
                value: "archived".to_owned(),
            },
        ],
        headers: vec![
            KeyValue::enabled("X-Tag", "first"),
            KeyValue {
                enabled: false,
                name: "X-Tag".to_owned(),
                value: "second".to_owned(),
            },
        ],
        body: RequestBody::Json("{\"ok\":true}".to_owned()),
    }
}

#[test]
fn saves_lists_and_loads_a_request() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Payments");
    let request = CollectionRequest::new(
        collection.id,
        "Create payment",
        0,
        request("https://example.com/payments"),
    );

    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(store.list_collections().unwrap(), vec![collection.clone()]);
    let items = store.list_requests(collection.id).unwrap();
    assert_eq!(items, vec![request.summary.clone()]);
    assert_eq!(items[0].method, Method::POST);
    assert_eq!(store.load_request(request.summary.id).unwrap(), request);
}

#[test]
fn stores_only_the_latest_text_response_and_cascades_on_request_delete() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Responses");
    let request = CollectionRequest::new(
        collection.id,
        "Status",
        0,
        request("https://example.com/status"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    let response = ResponseData {
        status: 200,
        reason: "OK".into(),
        elapsed: Duration::from_millis(125),
        body_size: 11,
        info: ResponseInfo {
            sent_at_unix_ms: Some(1_796_110_424_000),
            request_url: Some("https://example.com/items?tag=one".into()),
            remote_addr: Some("54.172.45.38:443".into()),
            http_version: Some("HTTP/2".into()),
        },
        request_headers: vec![
            ResponseHeader {
                name: "accept".into(),
                value: "*/*".into(),
            },
            ResponseHeader {
                name: "x-empty-value".into(),
                value: String::new(),
            },
            ResponseHeader {
                name: "x-tag".into(),
                value: "first".into(),
            },
            ResponseHeader {
                name: "x-tag".into(),
                value: "second".into(),
            },
        ],
        headers: vec![
            ResponseHeader {
                name: "content-type".into(),
                value: "text/plain".into(),
            },
            ResponseHeader {
                name: "x-repeat".into(),
                value: "one".into(),
            },
            ResponseHeader {
                name: "x-repeat".into(),
                value: "two".into(),
            },
        ],
        body: ResponseBody::Text {
            text: "hello world".into(),
            kind: ResponseTextKind::Plain,
            truncated: false,
            saved_path: None,
            notices: vec!["decoded as UTF-8".into()],
        },
    };

    assert!(
        store
            .replace_response(request.summary.id, Some(&response))
            .unwrap()
    );
    let loaded = store.load_response(request.summary.id).unwrap().unwrap();
    assert_eq!(loaded.status, 200);
    assert_eq!(loaded.reason, "OK");
    assert_eq!(loaded.elapsed, Duration::from_millis(125));
    assert_eq!(loaded.body_size, 11);
    assert_eq!(loaded.info, response.info);
    assert_eq!(loaded.request_headers, response.request_headers);
    assert_eq!(loaded.headers.len(), 3);
    assert_eq!(loaded.headers[1].name, "x-repeat");
    assert_eq!(loaded.headers[1].value, "one");
    assert_eq!(loaded.headers[2].value, "two");
    let ResponseBody::Text { text, notices, .. } = loaded.body else {
        panic!("stored text response expected");
    };
    assert_eq!(text, "hello world");
    assert_eq!(notices, ["decoded as UTF-8"]);

    let replacement = ResponseData {
        status: 201,
        reason: "Created".into(),
        headers: vec![ResponseHeader {
            name: "x-latest".into(),
            value: "true".into(),
        }],
        body: ResponseBody::Empty,
        ..response
    };
    store
        .replace_response(request.summary.id, Some(&replacement))
        .unwrap();
    let loaded = store.load_response(request.summary.id).unwrap().unwrap();
    assert_eq!(loaded.status, 201);
    assert_eq!(loaded.headers.len(), 1);
    assert_eq!(loaded.headers[0].name, "x-latest");
    assert_matches!(loaded.body, ResponseBody::Empty);

    let downloaded = ResponseData {
        body: ResponseBody::Downloaded {
            path: PathBuf::from("/tmp/response.bin"),
        },
        ..replacement
    };
    assert!(
        !store
            .replace_response(request.summary.id, Some(&downloaded))
            .unwrap()
    );
    assert!(store.load_response(request.summary.id).unwrap().is_none());

    store
        .replace_response(
            request.summary.id,
            Some(&ResponseData {
                body: ResponseBody::Empty,
                ..downloaded
            }),
        )
        .unwrap();
    store
        .save_collection(
            &collection,
            CollectionWrite {
                deleted_requests: &[request.summary.id],
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert!(store.load_response(request.summary.id).unwrap().is_none());
}

#[cfg(feature = "storage-profiling")]
#[test]
fn profiles_sql_statements_for_one_operation() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Profiled");
    store
        .save_collection(&collection, CollectionWrite::default())
        .unwrap();

    let profile = store.profile(|store| store.list_collections()).unwrap();

    assert_eq!(profile.value, [collection]);
    assert_eq!(profile.statement_count, 1);
}

#[test]
fn tracks_the_most_recently_opened_collection() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let first = collection("First");
    let second = collection("Second");
    store
        .save_collection(&first, CollectionWrite::default())
        .unwrap();
    store
        .save_collection(&second, CollectionWrite::default())
        .unwrap();

    assert_eq!(store.most_recently_opened_collection().unwrap(), None);
    store.mark_collection_opened(first.id).unwrap();
    assert_eq!(
        store.most_recently_opened_collection().unwrap(),
        Some(first.clone())
    );
    store.mark_collection_opened(second.id).unwrap();
    assert_eq!(
        store.most_recently_opened_collection().unwrap(),
        Some(second)
    );
}

#[test]
fn creates_personal_collection_when_no_collections_exist() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    store.ensure_default_collection().unwrap();

    let collections = store.list_collections().unwrap();
    assert_eq!(collections.len(), 1);
    assert_eq!(collections[0].name, "Personal");
}

#[test]
fn saves_multipart_paths_and_order_losslessly() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Uploads");
    let mut request = CollectionRequest::new(collection.id, "Upload", 0, Request::default());
    std::sync::Arc::make_mut(&mut request.request).body = RequestBody::Multipart(vec![
        MultipartField::text("tag", "one"),
        MultipartField {
            enabled: false,
            name: "tag".to_owned(),
            value: MultipartValue::Text(String::new()),
        },
        MultipartField::file("asset", PathBuf::from("/tmp/image.dat")),
    ]);

    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert_eq!(store.load_request(request.summary.id).unwrap(), request);
}

#[test]
fn saves_textual_body_modes_losslessly() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Text bodies");
    let form = CollectionRequest::new(
        collection.id,
        "Submit form",
        0,
        Request {
            body: RequestBody::FormUrlEncoded(vec![
                KeyValue::enabled("name", "Pakpos"),
                KeyValue::enabled("tag", "one"),
                KeyValue {
                    enabled: false,
                    name: "tag".to_owned(),
                    value: "two".to_owned(),
                },
            ]),
            ..Request::default()
        },
    );
    let text = CollectionRequest::new(
        collection.id,
        "Submit text",
        1,
        Request {
            body: RequestBody::Text("first line\nsecond line".to_owned()),
            ..Request::default()
        },
    );
    let xml = CollectionRequest::new(
        collection.id,
        "Submit XML",
        2,
        Request {
            body: RequestBody::Xml("<message>hello</message>".to_owned()),
            ..Request::default()
        },
    );

    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: &[
                    form.summary.clone(),
                    text.summary.clone(),
                    xml.summary.clone(),
                ],
                changed_requests: &[form.clone(), text.clone(), xml.clone()],
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(store.load_request(form.summary.id).unwrap(), form);
    assert_eq!(store.load_request(text.summary.id).unwrap(), text);
    assert_eq!(store.load_request(xml.summary.id).unwrap(), xml);
}

#[test]
fn switching_body_modes_preserves_every_mode_in_sqlite_and_cascades_on_delete() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Modes");
    let mut req = CollectionRequest::new(
        collection.id,
        "Multi-mode",
        0,
        Request {
            method: Method::POST,
            url: "https://example.com/multi".to_owned(),
            params: vec![KeyValue::enabled("version", "2")],
            headers: vec![KeyValue::enabled("X-Keep", "yes")],
            body: RequestBody::Json("{\"a\": 1}".to_owned()),
        },
    );
    let id = req.summary.id;
    let save_req = |store: &mut CollectionStore, req: &CollectionRequest| {
        store
            .save_collection(
                &collection,
                CollectionWrite {
                    changed_requests: std::slice::from_ref(req),
                    ..CollectionWrite::default()
                },
            )
            .unwrap();
    };
    save_req(&mut store, &req);

    // Switch to XML (starts empty), save XML.
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::Xml).unwrap(),
        RequestBody::Xml(String::new())
    );
    std::sync::Arc::make_mut(&mut req.request).body = RequestBody::Xml("<root/>".to_owned());
    save_req(&mut store, &req);

    // Switch to Text, save Text.
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::Text).unwrap(),
        RequestBody::Text(String::new())
    );
    std::sync::Arc::make_mut(&mut req.request).body = RequestBody::Text("plain note".to_owned());
    save_req(&mut store, &req);

    // Switch to FormUrlEncoded, save form fields.
    assert_eq!(
        store
            .switch_request_body_mode(id, BodyMode::FormUrlEncoded)
            .unwrap(),
        RequestBody::FormUrlEncoded(Vec::new())
    );
    let form_fields = vec![KeyValue::enabled("k", "v")];
    std::sync::Arc::make_mut(&mut req.request).body =
        RequestBody::FormUrlEncoded(form_fields.clone());
    save_req(&mut store, &req);

    // Switch to Multipart, save multipart fields.
    let mp_fields = vec![MultipartField::text("part", "data")];
    std::sync::Arc::make_mut(&mut req.request).body = RequestBody::Multipart(mp_fields.clone());
    save_req(&mut store, &req);

    // Switch to None, then back through every previously saved mode.
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::None).unwrap(),
        RequestBody::None
    );
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::Json).unwrap(),
        RequestBody::Json("{\"a\": 1}".to_owned())
    );
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::Xml).unwrap(),
        RequestBody::Xml("<root/>".to_owned())
    );
    assert_eq!(
        store.switch_request_body_mode(id, BodyMode::Text).unwrap(),
        RequestBody::Text("plain note".to_owned())
    );
    assert_eq!(
        store
            .switch_request_body_mode(id, BodyMode::FormUrlEncoded)
            .unwrap(),
        RequestBody::FormUrlEncoded(form_fields)
    );
    assert_eq!(
        store
            .switch_request_body_mode(id, BodyMode::Multipart)
            .unwrap(),
        RequestBody::Multipart(mp_fields)
    );

    // Deleting the request cascades all saved per-mode bodies and fields.
    store
        .save_collection(
            &collection,
            CollectionWrite {
                deleted_requests: &[id],
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    let body_rows: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM request_bodies", [], |row| row.get(0))
        .unwrap();
    let field_rows: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM request_fields", [], |row| row.get(0))
        .unwrap();
    assert_eq!(body_rows, 0);
    assert_eq!(field_rows, 0);
}

#[test]
fn saves_non_utf8_linux_file_paths_losslessly() {
    use std::os::unix::ffi::OsStringExt;

    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Linux paths");
    let path = PathBuf::from(std::ffi::OsString::from_vec(vec![
        b'/', b't', b'm', b'p', b'/', 0xff, b'.', b'd', b'a', b't',
    ]));
    let mut request = CollectionRequest::new(collection.id, "Upload", 0, Request::default());
    std::sync::Arc::make_mut(&mut request.request).body =
        RequestBody::Multipart(vec![MultipartField::file("asset", path)]);

    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert_eq!(store.load_request(request.summary.id).unwrap(), request);
}

#[test]
fn request_listing_does_not_deserialize_request_details() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Lazy");
    let request = CollectionRequest::new(
        collection.id,
        "Deferred body",
        0,
        request("https://example.com"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    // Corrupt the active body_mode column to an invalid value bypass-tested via
    // a broken response/body lookup; listing only reads id/name/position/method.
    store
        .connection()
        .execute("PRAGMA ignore_check_constraints = ON", [])
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE requests SET body_mode = 'corrupt' WHERE id = ?1",
            [request.summary.id.to_string()],
        )
        .unwrap();

    assert_eq!(
        store.list_requests(collection.id).unwrap(),
        vec![request.summary.clone()]
    );
    assert_matches!(
        store.load_request(request.summary.id),
        Err(StorageError::InvalidData { .. })
    );
}

#[test]
fn updating_one_request_does_not_rewrite_another() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("API");
    let mut first = CollectionRequest::new(
        collection.id,
        "First",
        0,
        request("https://example.com/first"),
    );
    let second = CollectionRequest::new(
        collection.id,
        "Second",
        1,
        request("https://example.com/second"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: &[first.summary.clone(), second.summary.clone()],
                changed_requests: &[first.clone(), second.clone()],
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    std::sync::Arc::make_mut(&mut first.request).url = "https://example.com/changed".to_owned();
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_requests: std::slice::from_ref(&first),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(store.load_request(second.summary.id).unwrap(), second);
}

#[test]
fn renaming_a_request_updates_only_its_metadata() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("API");
    let request = CollectionRequest::new(
        collection.id,
        "Before",
        0,
        request("https://example.com/request"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    let mut renamed = request.summary.clone();
    renamed.name = "After".to_owned();
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&renamed),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    let loaded = store.load_request(request.summary.id).unwrap();
    assert_eq!(loaded.summary.name, "After");
    assert_eq!(loaded.request, request.request);
}

#[test]
fn failed_save_rolls_back_all_changes() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Rollback");
    let missing = RequestSummary::new(collection.id, "Orphan", 0, Method::GET);
    // Updating metadata for a missing request fails after the collection insert
    // and must roll back the entire transaction.
    assert_matches!(
        store.save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&missing),
                ..CollectionWrite::default()
            },
        ),
        Err(StorageError::RequestNotFound(_))
    );
    assert_eq!(
        store.list_collections().unwrap(),
        Vec::<CollectionSummary>::new()
    );
}

#[test]
fn deletion_cascades_to_request_details() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Delete");
    let request = CollectionRequest::new(
        collection.id,
        "Temporary",
        0,
        request("https://example.com"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&request.summary),
                changed_requests: std::slice::from_ref(&request),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    store
        .save_collection(
            &collection,
            CollectionWrite {
                deleted_requests: &[request.summary.id],
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(
        store.list_requests(collection.id).unwrap(),
        Vec::<RequestSummary>::new()
    );
    assert_matches!(
        store.load_request(request.summary.id),
        Err(StorageError::RequestNotFound(_))
    );
}

#[test]
fn persists_across_reopen() {
    let path = env::temp_dir().join(format!("pakpos-storage-test-{}.sqlite3", Uuid::new_v4()));
    let collection = collection("Persistent");
    let request = CollectionRequest::new(
        collection.id,
        "Get status",
        0,
        request("https://example.com/status"),
    );
    let response = ResponseData {
        status: 204,
        reason: "No Content".into(),
        elapsed: Duration::from_millis(8),
        body_size: 0,
        info: ResponseInfo {
            sent_at_unix_ms: Some(1_796_110_424_500),
            request_url: Some("https://example.com/status".into()),
            remote_addr: Some("93.184.216.34:443".into()),
            http_version: Some("HTTP/2".into()),
        },
        request_headers: vec![ResponseHeader {
            name: "user-agent".into(),
            value: "pakpos".into(),
        }],
        headers: Vec::new(),
        body: ResponseBody::Empty,
    };
    {
        let mut store = CollectionStore::open(&path).unwrap();
        store
            .save_collection(
                &collection,
                CollectionWrite {
                    changed_summaries: std::slice::from_ref(&request.summary),
                    changed_requests: std::slice::from_ref(&request),
                    ..CollectionWrite::default()
                },
            )
            .unwrap();
        store
            .replace_response(request.summary.id, Some(&response))
            .unwrap();
    }
    {
        let store = CollectionStore::open(&path).unwrap();
        assert_eq!(store.list_collections().unwrap(), vec![collection]);
        assert_eq!(store.load_request(request.summary.id).unwrap(), request);
        let loaded_response = store.load_response(request.summary.id).unwrap().unwrap();
        assert_eq!(loaded_response.status, 204);
        assert_eq!(loaded_response.reason, "No Content");
        assert_eq!(loaded_response.info, response.info);
        assert_eq!(loaded_response.request_headers, response.request_headers);
        assert_matches!(loaded_response.body, ResponseBody::Empty);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn managed_database_uses_private_linux_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let root = env::temp_dir().join(format!("pakpos-permission-test-{}", Uuid::new_v4()));
    let directory = root.join("pakpos");
    let path = directory.join("pakpos.sqlite3");
    let store = CollectionStore::open_managed(&path).unwrap();
    drop(store);

    assert_eq!(
        fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn loads_a_complete_collection_snapshot_for_export() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Export");
    let folder = FolderSummary::new(collection.id, "Items", 0);
    let first = CollectionRequest::new(
        collection.id,
        "First",
        0,
        request("https://example.com/first"),
    )
    .with_folder(Some(folder.id));
    let second = CollectionRequest::new(
        collection.id,
        "Second",
        0,
        request("https://example.com/second"),
    );
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&folder),
                changed_summaries: &[first.summary.clone(), second.summary.clone()],
                changed_requests: &[first.clone(), second.clone()],
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    let snapshot = store.load_collection_for_export(collection.id).unwrap();

    assert_eq!(snapshot.summary, collection);
    assert_eq!(snapshot.folders, [folder]);
    assert_eq!(snapshot.requests.len(), 2);
    assert!(snapshot.requests.contains(&first));
    assert!(snapshot.requests.contains(&second));
    assert_eq!(
        snapshot.variables,
        [] as [crate::variables::CollectionVariable; 0]
    );
}

#[test]
fn initializes_the_eight_table_schema_directly() {
    let store = CollectionStore::open_in_memory().unwrap();
    let mut tables = store
        .connection()
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap();
    let table_names = tables
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        table_names,
        [
            "application_settings",
            "collection_variables",
            "collections",
            "folders",
            "request_bodies",
            "request_fields",
            "requests",
            "responses",
        ]
    );

    let mut columns = store
        .connection()
        .prepare("SELECT name FROM pragma_table_info('requests') ORDER BY cid")
        .unwrap();
    let columns = columns
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        columns,
        [
            "id",
            "collection_id",
            "folder_id",
            "name",
            "position",
            "method",
            "url",
            "body_mode"
        ]
    );
    assert_eq!(store.most_recently_opened_collection().unwrap(), None);
}

#[test]
fn failed_initialization_rolls_back_created_tables() {
    let mut connection = Connection::open_in_memory().unwrap();
    // An existing table blocks creation of the ordering index midway through setup.
    connection
        .execute_batch("CREATE TABLE requests_order (id TEXT)")
        .unwrap();
    assert!(initialize(&mut connection).is_err());
    let table_count: u32 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table_count, 1);
    connection
        .execute_batch("DROP TABLE requests_order")
        .unwrap();
    initialize(&mut connection).unwrap();
    initialize(&mut connection).unwrap();
}

#[test]
fn drops_orphaned_legacy_tables_so_foreign_key_writes_succeed() {
    let path = env::temp_dir().join(format!(
        "pakpos-legacy-orphan-test-{}.sqlite3",
        Uuid::new_v4()
    ));
    {
        let mut connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .unwrap();
        initialize(&mut connection).unwrap();
        // Simulate orphaned pre-v0.5.1 tables left beside the current `requests(id)` schema.
        connection
            .execute_batch(
                "
                CREATE TABLE collection_nodes (
                    id TEXT PRIMARY KEY NOT NULL,
                    collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
                    name TEXT NOT NULL,
                    position INTEGER NOT NULL
                ) STRICT;
                CREATE TABLE request_headers (
                    request_id TEXT NOT NULL REFERENCES requests(node_id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    enabled INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value TEXT NOT NULL,
                    PRIMARY KEY (request_id, position)
                ) STRICT;
                CREATE TABLE form_urlencoded_fields (
                    request_id TEXT NOT NULL REFERENCES requests(node_id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    enabled INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value TEXT NOT NULL,
                    PRIMARY KEY (request_id, position)
                ) STRICT;
                CREATE TABLE multipart_fields (
                    request_id TEXT NOT NULL REFERENCES requests(node_id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    enabled INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value_kind TEXT NOT NULL,
                    value BLOB NOT NULL,
                    PRIMARY KEY (request_id, position)
                ) STRICT;
                CREATE TABLE response_headers (
                    request_id TEXT NOT NULL REFERENCES responses(request_id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value TEXT NOT NULL,
                    PRIMARY KEY (request_id, position)
                ) STRICT;
                CREATE TABLE response_notices (
                    request_id TEXT NOT NULL REFERENCES responses(request_id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    notice TEXT NOT NULL,
                    PRIMARY KEY (request_id, position)
                ) STRICT;
                ",
            )
            .unwrap();
    }

    let mut store = CollectionStore::open(&path).unwrap();
    let imported = collection("Imported API");
    let req = CollectionRequest::new(
        imported.id,
        "List items",
        0,
        request("https://example.com/items"),
    );
    store
        .save_collection(
            &imported,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&req.summary),
                changed_requests: std::slice::from_ref(&req),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert_eq!(store.list_requests(imported.id).unwrap().len(), 1);
    drop(store);
    fs::remove_file(path).unwrap();
}

const PRE_PARAMS_SCHEMA_SQL: &str = "
    CREATE TABLE collections (
        id TEXT PRIMARY KEY NOT NULL,
        name TEXT NOT NULL
    ) STRICT;
    CREATE TABLE requests (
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
    CREATE INDEX requests_order ON requests(collection_id, position, id);
    CREATE TABLE request_bodies (
        request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
        mode TEXT NOT NULL CHECK (mode IN ('json', 'xml', 'text')),
        content TEXT NOT NULL,
        PRIMARY KEY (request_id, mode)
    ) STRICT;
    CREATE TABLE request_fields (
        request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
        section TEXT NOT NULL CHECK (
            section IN ('header', 'form_urlencoded', 'multipart')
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
    CREATE TABLE responses (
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
        notices_json TEXT NOT NULL DEFAULT '[]'
    ) STRICT;
    CREATE TABLE application_settings (
        key TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    ) STRICT;
";

fn seed_pre_params_schema(
    path: &std::path::Path,
    collection_id: Uuid,
    request_id: Uuid,
    binary_path: &std::path::Path,
) {
    let connection = Connection::open(path).unwrap();
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .unwrap();
    // Seed a v0.5.1 database whose `request_fields.section` omits `'param'`.
    connection.execute_batch(PRE_PARAMS_SCHEMA_SQL).unwrap();
    connection
        .execute(
            "INSERT INTO collections (id, name) VALUES (?1, 'Legacy')",
            [SqlId::new(collection_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO requests (id, collection_id, name, position, method, url, body_mode)
             VALUES (?1, ?2, 'Upload', 0, 'POST', 'https://example.com/upload', 'multipart')",
            params![SqlId::new(request_id), SqlId::new(collection_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO request_fields (request_id, section, position, enabled, name, value_kind, value)
             VALUES (?1, 'header', 0, 1, 'X-Legacy', 'text', 'preserved')",
            [SqlId::new(request_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO request_fields (request_id, section, position, enabled, name, value_kind, value)
             VALUES (?1, 'form_urlencoded', 0, 1, 'saved', 'text', 'form-value')",
            [SqlId::new(request_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO request_fields (request_id, section, position, enabled, name, value_kind, value)
             VALUES (?1, 'multipart', 0, 1, 'asset', 'file', ?2)",
            params![SqlId::new(request_id), path_to_bytes(binary_path)],
        )
        .unwrap();
}

#[test]
fn migrates_request_fields_check_constraint_to_allow_params_without_losing_rows() {
    use std::os::unix::ffi::OsStringExt;

    let path = env::temp_dir().join(format!(
        "pakpos-params-migration-test-{}.sqlite3",
        Uuid::new_v4()
    ));
    let collection_id = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    let binary_path = PathBuf::from(std::ffi::OsString::from_vec(vec![
        b'/', b't', b'm', b'p', b'/', 0xff, b'.', b'b', b'i', b'n',
    ]));

    seed_pre_params_schema(&path, collection_id, request_id, &binary_path);

    let mut store = CollectionStore::open(&path).unwrap();
    let mut loaded = store.load_request(request_id).unwrap();
    assert_eq!(loaded.request.params, Vec::<KeyValue>::new());
    assert_eq!(
        loaded.request.headers,
        vec![KeyValue::enabled("X-Legacy", "preserved")]
    );
    assert_eq!(
        loaded.request.body,
        RequestBody::Multipart(vec![MultipartField::file("asset", &binary_path)])
    );

    // Inactive form_urlencoded rows also survived the table rebuild.
    assert_eq!(
        store
            .switch_request_body_mode(request_id, BodyMode::FormUrlEncoded)
            .unwrap(),
        RequestBody::FormUrlEncoded(vec![KeyValue::enabled("saved", "form-value")])
    );

    // Saving params on the migrated database succeeds cleanly.
    std::sync::Arc::make_mut(&mut loaded.request).params = vec![
        KeyValue::enabled("page", "1"),
        KeyValue {
            enabled: false,
            name: "debug".to_owned(),
            value: "true".to_owned(),
        },
    ];
    let collection = CollectionSummary {
        id: collection_id,
        name: "Legacy".to_owned(),
    };
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_requests: std::slice::from_ref(&loaded),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    let reloaded = store.load_request(request_id).unwrap();
    assert_eq!(reloaded.request.params, loaded.request.params);
    assert_eq!(reloaded.request.headers, loaded.request.headers);

    drop(store);
    fs::remove_file(path).unwrap();
}

fn seed_legacy_responses_schema(path: &std::path::Path, collection_id: Uuid, request_id: Uuid) {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "
            PRAGMA foreign_keys = ON;
            CREATE TABLE collections (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL
            ) STRICT;
            CREATE TABLE requests (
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
            CREATE TABLE request_bodies (
                request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                mode TEXT NOT NULL CHECK (mode IN ('json', 'xml', 'text')),
                content TEXT NOT NULL,
                PRIMARY KEY (request_id, mode)
            ) STRICT;
            CREATE TABLE request_fields (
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
            CREATE TABLE responses (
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
                CHECK (
                    (body_kind = 'empty' AND body_text IS NULL AND truncated = 0)
                    OR (body_kind != 'empty' AND body_text IS NOT NULL)
                )
            ) STRICT;
            CREATE TABLE application_settings (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            ) STRICT;
            ",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO collections (id, name) VALUES (?1, 'Legacy')",
            [SqlId::new(collection_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO requests (id, collection_id, name, position, method, url, body_mode)
             VALUES (?1, ?2, 'Status', 0, 'GET', 'https://example.com/status', 'none')",
            params![SqlId::new(request_id), SqlId::new(collection_id)],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO responses (
                request_id, status, reason, elapsed_micros, body_size,
                body_kind, body_text, truncated, headers_json, notices_json
             )
             VALUES (?1, 200, 'OK', 42000, 11, 'json', '{\"ok\":true}', 0,
                     '[[\"content-type\",\"application/json\"]]', '[]')",
            [SqlId::new(request_id)],
        )
        .unwrap();
}

#[test]
fn upgrades_legacy_responses_table_without_losing_saved_responses() {
    let path = env::temp_dir().join(format!(
        "pakpos-responses-migration-{}.sqlite3",
        Uuid::new_v4()
    ));
    let collection_id = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    seed_legacy_responses_schema(&path, collection_id, request_id);

    let mut store = CollectionStore::open(&path).unwrap();
    let legacy = store.load_response(request_id).unwrap().unwrap();
    assert_eq!(legacy.status, 200);
    assert!(legacy.info.is_empty());
    assert_eq!(legacy.request_headers, Vec::<ResponseHeader>::new());
    assert_eq!(
        legacy.headers,
        vec![ResponseHeader {
            name: "content-type".into(),
            value: "application/json".into(),
        }]
    );

    let updated = ResponseData {
        info: ResponseInfo {
            sent_at_unix_ms: Some(1_796_110_424_000),
            request_url: Some("https://example.com/status".into()),
            remote_addr: Some("127.0.0.1:443".into()),
            http_version: Some("HTTP/2".into()),
        },
        request_headers: vec![ResponseHeader {
            name: "accept".into(),
            value: "*/*".into(),
        }],
        ..legacy
    };
    assert!(store.replace_response(request_id, Some(&updated)).unwrap());
    let reloaded = store.load_response(request_id).unwrap().unwrap();
    assert_eq!(reloaded.info, updated.info);
    assert_eq!(reloaded.request_headers, updated.request_headers);

    drop(store);
    fs::remove_file(path).unwrap();
}

#[test]
fn migrates_legacy_six_table_database_to_folders_without_losing_requests_or_responses() {
    let path = env::temp_dir().join(format!(
        "pakpos-folders-migration-{}.sqlite3",
        Uuid::new_v4()
    ));
    let collection_id = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    seed_legacy_responses_schema(&path, collection_id, request_id);
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO request_bodies (request_id, mode, content)
                 VALUES (?1, 'json', '{\"migrated\":true}')",
                [SqlId::new(request_id)],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO request_fields (request_id, section, position, enabled, name, value_kind, value)
                 VALUES (?1, 'header', 0, 1, 'X-Keep', 'text', 'yes')",
                [SqlId::new(request_id)],
            )
            .unwrap();
    }

    let mut store = CollectionStore::open(&path).unwrap();
    assert_eq!(
        store.list_folders(collection_id).unwrap(),
        Vec::<FolderSummary>::new()
    );
    let listed = store.list_requests(collection_id).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].folder_id, None);
    let loaded = store.load_request(request_id).unwrap();
    assert_eq!(loaded.summary.folder_id, None);
    assert_eq!(
        loaded.request.headers,
        vec![KeyValue::enabled("X-Keep", "yes")]
    );
    assert_eq!(
        store
            .switch_request_body_mode(request_id, BodyMode::Json)
            .unwrap(),
        RequestBody::Json("{\"migrated\":true}".to_owned())
    );
    assert!(store.load_response(request_id).unwrap().is_some());

    // Create a folder and move the migrated request into it via summary-only update.
    let collection = CollectionSummary {
        id: collection_id,
        name: "Legacy".to_owned(),
    };
    let folder = FolderSummary::new(collection_id, "Health", 0);
    let mut moved_summary = loaded.summary;
    moved_summary.folder_id = Some(folder.id);
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&folder),
                changed_summaries: std::slice::from_ref(&moved_summary),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(
        store.list_folders(collection_id).unwrap(),
        vec![folder.clone()]
    );
    assert_eq!(
        store.list_requests(collection_id).unwrap()[0].folder_id,
        Some(folder.id)
    );
    assert_eq!(
        store.load_request(request_id).unwrap().summary.folder_id,
        Some(folder.id)
    );

    drop(store);
    fs::remove_file(path).unwrap();
}

#[test]
fn persists_folder_crud_and_ordering_across_reopen() {
    let path = env::temp_dir().join(format!("pakpos-folder-crud-{}.sqlite3", Uuid::new_v4()));
    let collection = collection("Folders");
    let mut auth = FolderSummary::new(collection.id, "Auth", 0);
    let billing = FolderSummary::new(collection.id, "Billing", 1);
    {
        let mut store = CollectionStore::open(&path).unwrap();
        store
            .save_collection(
                &collection,
                CollectionWrite {
                    changed_folders: &[billing.clone(), auth.clone()],
                    ..CollectionWrite::default()
                },
            )
            .unwrap();
        assert_eq!(
            store.list_folders(collection.id).unwrap(),
            vec![auth.clone(), billing.clone()]
        );

        auth.name = "Authentication".to_owned();
        store
            .save_collection(
                &collection,
                CollectionWrite {
                    changed_folders: std::slice::from_ref(&auth),
                    ..CollectionWrite::default()
                },
            )
            .unwrap();
    }
    {
        let store = CollectionStore::open(&path).unwrap();
        assert_eq!(
            store.list_folders(collection.id).unwrap(),
            vec![auth, billing]
        );
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn deleting_a_folder_cascades_child_requests_bodies_fields_and_responses() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Cascade");
    let folder = FolderSummary::new(collection.id, "Users", 0);
    let child = CollectionRequest::new(
        collection.id,
        "Create user",
        0,
        request("https://example.com/users"),
    )
    .with_folder(Some(folder.id));
    let root = CollectionRequest::new(
        collection.id,
        "Health",
        0,
        request("https://example.com/health"),
    );

    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&folder),
                changed_requests: &[child.clone(), root.clone()],
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    let response = ResponseData {
        status: 200,
        reason: "OK".into(),
        elapsed: Duration::from_millis(12),
        body_size: 0,
        info: ResponseInfo::default(),
        request_headers: Vec::new(),
        headers: Vec::new(),
        body: ResponseBody::Empty,
    };
    store
        .replace_response(child.summary.id, Some(&response))
        .unwrap();
    store
        .replace_response(root.summary.id, Some(&response))
        .unwrap();

    // Deleting only the folder cascades to the child request and all of its dependent rows.
    store
        .save_collection(
            &collection,
            CollectionWrite {
                deleted_folders: &[folder.id],
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(
        store.list_folders(collection.id).unwrap(),
        Vec::<FolderSummary>::new()
    );
    assert_eq!(
        store.list_requests(collection.id).unwrap(),
        vec![root.summary.clone()]
    );
    assert_matches!(
        store.load_request(child.summary.id),
        Err(StorageError::RequestNotFound(_))
    );
    assert!(store.load_response(child.summary.id).unwrap().is_none());
    assert!(store.load_response(root.summary.id).unwrap().is_some());

    let child_bodies: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM request_bodies WHERE request_id = ?1",
            [SqlId::new(child.summary.id)],
            |row| row.get(0),
        )
        .unwrap();
    let child_fields: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM request_fields WHERE request_id = ?1",
            [SqlId::new(child.summary.id)],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(child_bodies, 0);
    assert_eq!(child_fields, 0);
}

#[test]
fn rejects_cross_collection_folder_references_and_empty_folder_names_atomically() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let first = collection("First");
    let second = collection("Second");
    let first_folder = FolderSummary::new(first.id, "Shared", 0);
    store
        .save_collection(
            &first,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&first_folder),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    // Empty folder name is rejected and rolls back / never commits.
    let blank_folder = FolderSummary::new(second.id, "   ", 0);
    let blank_err = store
        .save_collection(
            &second,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&blank_folder),
                ..CollectionWrite::default()
            },
        )
        .unwrap_err();
    assert_matches!(blank_err, StorageError::InvalidData { .. });
    assert!(blank_err.to_string().contains("empty name"));
    assert_eq!(store.list_collections().unwrap(), vec![first.clone()]);

    // Request in `second` referencing `first_folder` is rejected and rolls back `second`.
    let cross_req =
        CollectionRequest::new(second.id, "Cross", 0, request("https://example.com/cross"))
            .with_folder(Some(first_folder.id));
    let cross_err = store
        .save_collection(
            &second,
            CollectionWrite {
                changed_requests: std::slice::from_ref(&cross_req),
                ..CollectionWrite::default()
            },
        )
        .unwrap_err();
    assert_matches!(cross_err, StorageError::InvalidData { .. });
    assert!(
        cross_err
            .to_string()
            .contains("does not belong to this collection")
    );
    assert_eq!(store.list_collections().unwrap(), vec![first.clone()]);

    // Request targeting a folder deleted in the same write is rejected.
    let doomed_req =
        CollectionRequest::new(first.id, "Doomed", 0, request("https://example.com/doomed"))
            .with_folder(Some(first_folder.id));
    let doomed_err = store
        .save_collection(
            &first,
            CollectionWrite {
                deleted_folders: &[first_folder.id],
                changed_requests: std::slice::from_ref(&doomed_req),
                ..CollectionWrite::default()
            },
        )
        .unwrap_err();
    assert_matches!(doomed_err, StorageError::InvalidData { .. });
    assert!(doomed_err.to_string().contains("deleted folder"));
    assert_eq!(store.list_folders(first.id).unwrap(), vec![first_folder]);
}

#[test]
fn lazy_folder_and_request_listing_reads_folder_id_without_touching_details() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("LazyFolders");
    let folder = FolderSummary::new(collection.id, "Auth", 0);
    let req = CollectionRequest::new(
        collection.id,
        "Login",
        0,
        request("https://example.com/login"),
    )
    .with_folder(Some(folder.id));
    store
        .save_collection(
            &collection,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&folder),
                changed_requests: std::slice::from_ref(&req),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    store
        .connection()
        .execute("PRAGMA ignore_check_constraints = ON", [])
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE requests SET body_mode = 'corrupt' WHERE id = ?1",
            [SqlId::new(req.summary.id)],
        )
        .unwrap();

    assert_eq!(
        store.list_folders(collection.id).unwrap(),
        vec![folder.clone()]
    );
    let summaries = store.list_requests(collection.id).unwrap();
    assert_eq!(summaries, vec![req.summary]);
    assert_eq!(summaries[0].folder_id, Some(folder.id));
}

#[test]
fn persists_updates_clears_and_cascades_collection_variables_and_loads_for_export() {
    use crate::variables::CollectionVariable;

    let mut store = CollectionStore::open_in_memory().unwrap();
    let collection = collection("Vars");
    let vars = vec![
        CollectionVariable::enabled("host", "api.example.test"),
        CollectionVariable::secret("token", "s3cr3t"),
        CollectionVariable {
            enabled: false,
            name: "debug".to_owned(),
            value: "1".to_owned(),
            secret: false,
        },
    ];
    store
        .save_collection(
            &collection,
            CollectionWrite {
                variables: Some(&vars),
                ..CollectionWrite::default()
            },
        )
        .unwrap();

    assert_eq!(store.list_variables(collection.id).unwrap(), vars);
    let snapshot = store.load_collection_for_export(collection.id).unwrap();
    assert_eq!(snapshot.variables, vars);

    // Saving with `variables: None` leaves existing rows untouched.
    store
        .save_collection(&collection, CollectionWrite::default())
        .unwrap();
    assert_eq!(store.list_variables(collection.id).unwrap(), vars);

    // Saving with `variables: Some(&[])` clears them.
    store
        .save_collection(
            &collection,
            CollectionWrite {
                variables: Some(&[]),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert_eq!(
        store.list_variables(collection.id).unwrap(),
        [] as [CollectionVariable; 0]
    );

    // Re-insert and verify ON DELETE CASCADE with parent collection.
    store
        .save_collection(
            &collection,
            CollectionWrite {
                variables: Some(&vars),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    store
        .connection()
        .execute(
            "DELETE FROM collections WHERE id = ?1",
            [SqlId::new(collection.id)],
        )
        .unwrap();
    assert_eq!(
        store.list_variables(collection.id).unwrap(),
        [] as [CollectionVariable; 0]
    );
}

#[test]
fn migrates_seven_table_database_to_include_collection_variables() {
    let dir = std::env::temp_dir().join(format!("pakpos-migrate-vars-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("legacy.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE collections (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL) STRICT;
            CREATE TABLE folders (
                id TEXT PRIMARY KEY NOT NULL,
                collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                position INTEGER NOT NULL CHECK (position >= 0)
            ) STRICT;
            CREATE TABLE requests (
                id TEXT PRIMARY KEY NOT NULL,
                collection_id TEXT NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
                folder_id TEXT REFERENCES folders(id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                position INTEGER NOT NULL CHECK (position >= 0),
                method TEXT NOT NULL,
                url TEXT NOT NULL,
                body_mode TEXT NOT NULL
            ) STRICT;
            CREATE TABLE request_bodies (
                request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                mode TEXT NOT NULL,
                content TEXT NOT NULL,
                PRIMARY KEY (request_id, mode)
            ) STRICT;
            CREATE TABLE request_fields (
                request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                section TEXT NOT NULL CHECK (section IN ('param', 'header', 'form_urlencoded', 'multipart')),
                position INTEGER NOT NULL,
                enabled INTEGER NOT NULL,
                name TEXT NOT NULL,
                value_kind TEXT NOT NULL DEFAULT 'text',
                value ANY NOT NULL,
                PRIMARY KEY (request_id, section, position)
            ) STRICT;
            CREATE TABLE responses (
                request_id TEXT PRIMARY KEY NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
                status INTEGER NOT NULL,
                reason TEXT NOT NULL,
                elapsed_micros INTEGER NOT NULL,
                body_size INTEGER NOT NULL,
                body_kind TEXT NOT NULL,
                body_text TEXT,
                truncated INTEGER NOT NULL,
                headers_json TEXT NOT NULL DEFAULT '[]',
                notices_json TEXT NOT NULL DEFAULT '[]'
            ) STRICT;
            CREATE TABLE application_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL) STRICT;
            ",
        )
        .unwrap();
    }
    let mut store = CollectionStore::open(&path).unwrap();
    let col = collection("Migrated");
    let vars = vec![crate::variables::CollectionVariable::enabled("k", "v")];
    store
        .save_collection(
            &col,
            CollectionWrite {
                variables: Some(&vars),
                ..CollectionWrite::default()
            },
        )
        .unwrap();
    assert_eq!(store.list_variables(col.id).unwrap(), vars);
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}
