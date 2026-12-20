//! Unit and headless GPUI integration tests for Pakpos views and helpers.

use std::{
    cell::RefCell,
    fs,
    io::{Read as _, Write as _},
    net::TcpListener,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use gpui_kit::{
    Action as _, AnyWindowHandle, AppContext as _, Bounds, Entity, Focusable as _, Role,
    TestAppContext, WindowBounds, WindowOptions,
    component::{
        ActiveTheme as _, Theme, WindowExt as _,
        input::{EditorState, FoldRange, Position, Redo, RopeExt as _, Search, Undo},
    },
    px, size,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary, RequestSummary},
    interchange::{ExportFormat, TextEncoding, suggested_export_filename},
    models::{BodyMode, KeyValue, Method, MultipartField, Request, RequestBody},
    storage::{CollectionStore, CollectionWrite},
};
use uuid::Uuid;

use super::{
    FocusCollections, FoldAll, FoldSection, NewCollection, NewRequest, UnfoldAll, UnfoldSection,
    WorkspaceView,
    import_dialog::ImportSourceTab,
    matches_request_search, register_keybindings,
    request_pane::{RequestPaneEvent, RequestPaneView},
    response_language_for_content_type, response_mime_type,
    response_pane::{ResponsePaneView, response_status_color},
    sidebar::{folder_row_id, request_row_id},
};
use crate::store::{
    ExportCollectionRequest, ImportCollectionRequest, PendingTransition, StoreTarget,
    WorkspaceEvent, WorkspaceStore,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pakpos-ui-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_test_workspace(
    cx: &mut TestAppContext,
) -> (TempDir, PathBuf, AnyWindowHandle, Entity<WorkspaceView>) {
    open_test_workspace_with_seed(cx, |store| {
        store
            .save_collection(
                &CollectionSummary::new("Personal"),
                CollectionWrite::default(),
            )
            .expect("seed default Personal collection");
    })
}

fn open_test_workspace_with_seed(
    cx: &mut TestAppContext,
    seed: impl FnOnce(&mut CollectionStore),
) -> (TempDir, PathBuf, AnyWindowHandle, Entity<WorkspaceView>) {
    cx.background_executor.allow_parking();
    let dir = TempDir::new();
    let db_path = dir.path().join("pakpos.sqlite3");
    {
        let mut store = CollectionStore::open(&db_path).expect("seed test sqlite db");
        seed(&mut store);
    }
    let target = StoreTarget::Path(db_path.clone());

    let (window, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        register_keybindings(cx);
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            window.activate_window();
            let store = cx.new(|_| WorkspaceStore::new(target));
            cx.new(|cx| WorkspaceView::new(store, window, cx))
        })
        .expect("open headless test window")
    });

    cx.run_until_parked();
    (dir, db_path, window, workspace)
}

/// Polls GPUI and real wall-clock time until `predicate` returns `true` or
/// `timeout` elapses. Unlike `TestAppContextExt::wait_for` (which advances
/// GPUI's simulated test clock), this waits safely for real OS loopback HTTP
/// threads without racing the simulated clock.
fn wait_for_real(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    timeout: Duration,
    mut predicate: impl FnMut(&mut gpui_kit::Window, &mut gpui_kit::App) -> bool,
) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        let ready = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                predicate(window, cx)
            })
            .expect("test window closed while waiting");
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "real-time UI condition timed out after {timeout:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn response_mime_type_ignores_parameters_and_rejects_empty_values() {
    assert_eq!(
        response_mime_type(" application/json ; charset=utf-8"),
        Some("application/json")
    );
    assert_eq!(response_mime_type(""), None);
    assert_eq!(response_mime_type(" ; charset=utf-8"), None);
}

#[test]
fn response_language_maps_supported_media_types() {
    assert_eq!(
        response_language_for_content_type(Some("application/json; charset=utf-8")),
        "json"
    );
    assert_eq!(
        response_language_for_content_type(Some("application/problem+json")),
        "json"
    );
    assert_eq!(
        response_language_for_content_type(Some("application/xml")),
        "xml"
    );
    assert_eq!(
        response_language_for_content_type(Some("application/atom+xml; charset=utf-8")),
        "xml"
    );
    assert_eq!(
        response_language_for_content_type(Some("text/html; charset=utf-8")),
        "html"
    );
    assert_eq!(
        response_language_for_content_type(Some("application/xhtml+xml")),
        "html"
    );
    assert_eq!(response_language_for_content_type(Some("text/css")), "css");
    assert_eq!(
        response_language_for_content_type(Some("application/javascript")),
        "javascript"
    );
    assert_eq!(
        response_language_for_content_type(Some("text/plain")),
        "text"
    );
    assert_eq!(
        response_language_for_content_type(Some("application/octet-stream")),
        "text"
    );
    assert_eq!(response_language_for_content_type(None), "text");
}

#[test]
fn sanitize_export_filename_replaces_path_separators() {
    assert_eq!(
        suggested_export_filename("Team/API\\v2", ExportFormat::PostmanV21, TextEncoding::Json),
        "Team-API-v2.postman_collection.json"
    );
    assert_eq!(
        suggested_export_filename("Team/API\\v2", ExportFormat::OpenApi31, TextEncoding::Yaml),
        "Team-API-v2.openapi.yaml"
    );
}

#[test]
fn request_search_matches_case_insensitively() {
    assert!(matches_request_search("List Users", ""));
    assert!(matches_request_search("List Users", "user"));
    assert!(!matches_request_search("List Users", "orders"));
}

#[test]
fn body_mode_round_trips_every_request_body_variant() {
    assert_eq!(BodyMode::from_body(&RequestBody::None), BodyMode::None);
    assert_eq!(
        BodyMode::from_body(&RequestBody::Json("{}".into())),
        BodyMode::Json
    );
    assert_eq!(
        BodyMode::from_body(&RequestBody::Xml("<a/>".into())),
        BodyMode::Xml
    );
    assert_eq!(
        BodyMode::from_body(&RequestBody::FormUrlEncoded(vec![KeyValue::default()])),
        BodyMode::FormUrlEncoded
    );
    assert_eq!(
        BodyMode::from_body(&RequestBody::Multipart(vec![MultipartField::text(
            "a", "b"
        )])),
        BodyMode::Multipart
    );
    assert_eq!(
        BodyMode::from_body(&RequestBody::Text("hello".into())),
        BodyMode::Text
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_creates_renames_duplicates_and_persists_requests(cx: &mut TestAppContext) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| store.read(cx).active_collection_name() == Some("Personal")
    })
    .await;

    // Create a new collection and verify it becomes active.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.create_collection("Team API", cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Team API") && !s.is_collection_busy()
        }
    })
    .await;

    // Add, edit, autosave, rename, and duplicate a request.
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy() && store.read(cx).active_request_id().is_some()
        }
    })
    .await;

    let first_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request");

    let edited = Request {
        method: Method::POST,
        url: "https://api.example.test/users".to_owned(),
        params: vec![
            KeyValue::enabled("notify", "true"),
            KeyValue {
                enabled: false,
                name: "dryRun".to_owned(),
                value: "1".to_owned(),
            },
        ],
        headers: vec![KeyValue {
            enabled: true,
            name: "Authorization".to_owned(),
            value: "Bearer secret".to_owned(),
        }],
        body: RequestBody::Json("{\"name\":\"alice\"}".to_owned()),
    };

    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&edited, window, cx));
        let collected = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| store.capture_and_autosave(collected, cx));
        store.update(cx, |store, cx| {
            store.rename_request(first_id, "Create User", cx);
        });
    })
    .expect("update window");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| store.duplicate_request(first_id, None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.session()
                    .is_some_and(|session| session.request_items().count() == 2)
        }
    })
    .await;

    let duplicated_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("duplicated active request");
    assert_ne!(first_id, duplicated_id);

    // Delete the duplicate and verify persistence directly in a fresh SQLite handle.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.remove_request(duplicated_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.session()
                    .is_some_and(|session| session.request_items().count() == 1)
        }
    })
    .await;

    let disk_store = CollectionStore::open(&db_path).expect("reopen sqlite db");
    let collections = disk_store.list_collections().expect("list collections");
    let team_api = collections
        .iter()
        .find(|c| c.name == "Team API")
        .expect("Team API collection persisted");
    let nodes = disk_store
        .list_requests(team_api.id)
        .expect("list requests");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].name, "Create User");

    let saved = disk_store.load_request(nodes[0].id).expect("load request");
    assert_eq!(*saved.request, edited);
}

#[gpui_kit::test]
fn request_pane_round_trips_all_request_fields_and_body_modes(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    let cases = vec![
        Request {
            method: Method::GET,
            url: "https://example.test/empty".to_owned(),
            params: vec![
                KeyValue::enabled("filter", "active"),
                KeyValue {
                    enabled: false,
                    name: "filter".to_owned(),
                    value: "archived".to_owned(),
                },
            ],
            headers: vec![
                KeyValue {
                    enabled: true,
                    name: "Accept".to_owned(),
                    value: "application/json".to_owned(),
                },
                KeyValue {
                    enabled: false,
                    name: "Accept".to_owned(),
                    value: "text/plain".to_owned(),
                },
            ],
            body: RequestBody::None,
        },
        Request {
            method: Method::POST,
            url: "https://example.test/json".to_owned(),
            params: vec![KeyValue::default()],
            headers: vec![KeyValue::default()],
            body: RequestBody::Json("{\"a\":1}".to_owned()),
        },
        Request {
            method: Method::PUT,
            url: "https://example.test/xml".to_owned(),
            params: vec![KeyValue::default()],
            headers: vec![KeyValue::default()],
            body: RequestBody::Xml("<root><item/></root>".to_owned()),
        },
        Request {
            method: Method::PATCH,
            url: "https://example.test/form".to_owned(),
            params: vec![KeyValue::default()],
            headers: vec![KeyValue::default()],
            body: RequestBody::FormUrlEncoded(vec![
                KeyValue {
                    enabled: true,
                    name: "tag".to_owned(),
                    value: "rust".to_owned(),
                },
                KeyValue {
                    enabled: false,
                    name: "tag".to_owned(),
                    value: "gpui".to_owned(),
                },
            ]),
        },
        Request {
            method: Method::POST,
            url: "https://example.test/upload".to_owned(),
            params: vec![KeyValue::default()],
            headers: vec![KeyValue::default()],
            body: RequestBody::Multipart(vec![
                MultipartField::text("note", "hello"),
                MultipartField::file("attachment", PathBuf::from("/tmp/sample.bin")),
            ]),
        },
        Request {
            method: Method::DELETE,
            url: "https://example.test/text".to_owned(),
            params: vec![KeyValue::default()],
            headers: vec![KeyValue::default()],
            body: RequestBody::Text("plain body".to_owned()),
        },
    ];

    cx.update_window(window, |_, window, cx| {
        for expected in &cases {
            request_pane.update(cx, |pane, cx| pane.apply_request(expected, window, cx));
            let actual = request_pane.read(cx).collect_request(cx);
            assert_eq!(&actual, expected);
        }
    })
    .expect("round-trip update window");
}

#[gpui_kit::test]
fn format_active_body_supports_json_xml_text_single_undo_and_preserves_invalid_json(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    // 1. JSON format + single-step undo & redo.
    let compact_json = "{\"b\":1,\"a\":[2,3]}";
    let expected_json = "{\n  \"b\": 1,\n  \"a\": [\n    2,\n    3\n  ]\n}";

    cx.update_window(window, |_, window, cx| {
        let req = Request {
            body: RequestBody::Json(compact_json.to_owned()),
            ..Request::default()
        };
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&req, window, cx);
            pane.show_body_tab(cx);
            pane.format_active_body(window, cx);
        });
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json(expected_json.to_owned())
        );

        let editor = request_pane.read(cx).body_editor().clone();
        let focus_handle = editor.focus_handle(cx);
        focus_handle.focus(window, cx);
        window.render_frame(cx);
        focus_handle.dispatch_action(&Undo, window, cx);
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json(compact_json.to_owned())
        );

        focus_handle.dispatch_action(&Redo, window, cx);
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json(expected_json.to_owned())
        );
    })
    .expect("json format and undo");

    // 2. XML format.
    cx.update_window(window, |_, window, cx| {
        let req = Request {
            body: RequestBody::Xml("<root><child>ok</child></root>".to_owned()),
            ..Request::default()
        };
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&req, window, cx);
            pane.format_active_body(window, cx);
        });
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Xml("<root>\n  <child>ok</child>\n</root>".to_owned())
        );
    })
    .expect("xml format");

    // 3. Plain-text auto-detection (JSON).
    cx.update_window(window, |_, window, cx| {
        let req = Request {
            body: RequestBody::Text("{\"k\":true}".to_owned()),
            ..Request::default()
        };
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&req, window, cx);
            pane.format_active_body(window, cx);
        });
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Text("{\n  \"k\": true\n}".to_owned())
        );
    })
    .expect("text format");

    // 4. Invalid JSON preserves text and pushes an error toast.
    let invalid = "{\"broken\":";
    cx.update_window(window, |_, window, cx| {
        let req = Request {
            body: RequestBody::Json(invalid.to_owned()),
            ..Request::default()
        };
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&req, window, cx);
            pane.format_active_body(window, cx);
        });
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json(invalid.to_owned())
        );
        assert!(
            !window.notifications(cx).is_empty(),
            "expected an error toast notification for invalid JSON"
        );
    })
    .expect("invalid json format");
}

#[gpui_kit::test]
async fn workspace_executes_http_request_displays_and_persists_response(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener address");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept connection");
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = "{\"ok\":true,\"count\":3}";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Pakpos: gpui\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });

    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let request = Request {
        method: Method::GET,
        url: format!("http://{addr}/status"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBody::None,
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| store.send_request(request, cx));
    });

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some()
        }
    });

    server.join().expect("server thread exited cleanly");

    cx.update_window(window, |_, _, cx| {
        let pane = response_pane.read(cx);
        let summary = pane.metadata().expect("response summary rendered");
        assert!(summary.contains("200 OK"), "unexpected summary: {summary}");
        assert!(
            pane.headers_text().contains("x-pakpos: gpui")
                || pane.headers_text().contains("X-Pakpos: gpui"),
            "missing response header: {}",
            pane.headers_text()
        );
        assert!(
            pane.info_rows()
                .iter()
                .any(|(label, value)| *label == "Request URL" && value.ends_with("/status"))
        );
        assert!(
            pane.request_header_rows()
                .iter()
                .any(|(name, value)| *name == "user-agent" && *value == "pakpos")
        );
        let body = pane.body_text(cx);
        assert!(body.contains("\"ok\": true"), "unexpected body: {body}");
        assert!(body.contains("\"count\": 3"), "unexpected body: {body}");
    })
    .expect("inspect response pane");

    let active_request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request created on send");
    let disk_store = CollectionStore::open(&db_path).expect("reopen sqlite db");
    let persisted = disk_store
        .load_response(active_request_id)
        .expect("load persisted response")
        .expect("response persisted to sqlite");
    assert_eq!(persisted.status, 200);
    assert_eq!(persisted.info.http_version.as_deref(), Some("HTTP/1.1"));
    assert!(
        persisted
            .request_headers
            .iter()
            .any(|h| h.name == "user-agent" && h.value == "pakpos")
    );
}

#[gpui_kit::test]
async fn workspace_curl_import_export_and_rejection_preserves_state(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let clipboard_events: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let error_toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let clipboard_events = Rc::clone(&clipboard_events);
        let error_toasts = Rc::clone(&error_toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| match event {
            WorkspaceEvent::CopyToClipboard { text, .. } => {
                clipboard_events.borrow_mut().push(text.clone());
            }
            WorkspaceEvent::Toast {
                message,
                is_error: true,
            } => {
                error_toasts.borrow_mut().push(message.to_string());
            }
            _ => {}
        })
        .detach();
    });

    // Import valid cURL command with query parameters.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.import_curl(
                "curl -X POST -H 'X-Test: 1' -d '{\"hello\":\"world\"}' 'https://api.example.test/items?page=2&tag=rust'",
                None,
                cx,
            );
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy() && store.read(cx).active_request_id().is_some()
        }
    })
    .await;

    let imported = cx
        .update_window(window, |_, _, cx| request_pane.read(cx).collect_request(cx))
        .expect("read imported request");
    assert_eq!(imported.method, Method::POST);
    assert_eq!(imported.url, "https://api.example.test/items");
    assert_eq!(
        imported.params,
        vec![
            KeyValue::enabled("page", "2"),
            KeyValue::enabled("tag", "rust")
        ]
    );

    // Export as cURL emits CopyToClipboard with resolved query parameters.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.export_current_as_curl(&imported, cx);
        });
    });
    assert!(
        clipboard_events
            .borrow()
            .iter()
            .any(|cmd| cmd.contains("https://api.example.test/items?page=2&tag=rust")),
        "expected exported cURL command with resolved params"
    );

    // Malformed cURL leaves active request unchanged and emits error toast.
    let before_count = store.read_with(cx, |store, _| {
        store.session().map_or(0, |s| s.request_items().count())
    });
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.import_curl("not-a-curl-command", None, cx);
        });
    });
    let after_count = store.read_with(cx, |store, _| {
        store.session().map_or(0, |s| s.request_items().count())
    });
    assert_eq!(before_count, after_count);
    assert!(
        !error_toasts.borrow().is_empty(),
        "expected error toast for invalid cURL"
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
fn request_editors_support_folding_across_json_xml_text_and_preserve_source(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    // 1. JSON objects and arrays fold, preserve source text, and respond to fold actions.
    let json_source = "\
{
  \"items\": [
    1,
    2
  ]
}";
    let json_request = Request {
        body: RequestBody::Json(json_source.to_owned()),
        ..Request::default()
    };

    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&json_request, window, cx);
            pane.show_body_tab(cx);
        });
        window.render_frame(cx);
    })
    .expect("apply json request");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let editor = request_pane.read(cx).body_editor().clone();
        assert_eq!(
            editor.read(cx).fold_candidates(),
            &[FoldRange::new(0, 5), FoldRange::new(1, 4)]
        );

        let focus_handle = editor.focus_handle(cx);
        focus_handle.focus(window, cx);
        editor.update(cx, |state, cx| {
            state.set_cursor_position(Position::new(2, 4), window, cx);
        });
        window.render_frame(cx);

        // Collapse innermost section containing cursor (`"items": [` on lines 1..=4).
        focus_handle.dispatch_action(&FoldSection, window, cx);
        window.render_frame(cx);
        assert!(editor.read(cx).display_map().is_folded_at(1));
        assert!(!editor.read(cx).display_map().is_folded_at(0));
        assert!(editor.read(cx).display_map().is_buffer_line_hidden(2));
        assert_eq!(editor.read(cx).cursor_position().line, 1);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json(json_source.to_owned()),
            "folding must not alter collected request source"
        );

        // Expand section at cursor.
        focus_handle.dispatch_action(&UnfoldSection, window, cx);
        window.render_frame(cx);
        assert!(!editor.read(cx).display_map().is_folded_at(1));
        assert!(!editor.read(cx).display_map().is_buffer_line_hidden(2));

        // Collapse all, then expand all.
        focus_handle.dispatch_action(&FoldAll, window, cx);
        window.render_frame(cx);
        assert!(editor.read(cx).display_map().is_folded_at(0));
        assert!(editor.read(cx).display_map().is_folded_at(1));

        focus_handle.dispatch_action(&UnfoldAll, window, cx);
        window.render_frame(cx);
        assert_eq!(
            editor.read(cx).display_map().folded_ranges(),
            &[] as &[FoldRange]
        );
    })
    .expect("exercise json folding");

    // 2. Formatting compact JSON updates fold candidates after render.
    let compact_request = Request {
        body: RequestBody::Json("{\"list\":[1,2]}".to_owned()),
        ..Request::default()
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&compact_request, window, cx);
        });
        window.render_frame(cx);
    })
    .expect("apply compact json");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let editor = request_pane.read(cx).body_editor().clone();
        assert_eq!(editor.read(cx).fold_candidates(), &[] as &[FoldRange]);
        request_pane.update(cx, |pane, cx| pane.format_active_body(window, cx));
        window.render_frame(cx);
    })
    .expect("format compact json");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let editor = request_pane.read(cx).body_editor().clone();
        assert_eq!(
            editor.read(cx).fold_candidates(),
            &[FoldRange::new(0, 5), FoldRange::new(1, 4)]
        );
    })
    .expect("verify formatted json fold candidates");

    // 3. XML tags fold after render.
    let xml_request = Request {
        body: RequestBody::Xml("<root>\n  <items>\n    <item>1</item>\n  </items>\n</root>".into()),
        ..Request::default()
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&xml_request, window, cx));
        window.render_frame(cx);
    })
    .expect("apply xml request");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let editor = request_pane.read(cx).body_editor().clone();
        assert_eq!(
            editor.read(cx).fold_candidates(),
            &[FoldRange::new(0, 4), FoldRange::new(1, 3)]
        );
        let focus_handle = editor.focus_handle(cx);
        focus_handle.focus(window, cx);
        focus_handle.dispatch_action(&FoldAll, window, cx);
        window.render_frame(cx);
        assert!(editor.read(cx).display_map().is_folded_at(0));
        assert!(editor.read(cx).display_map().is_buffer_line_hidden(2));
    })
    .expect("verify xml folding");

    // 4. Plain-text indentation folds after render.
    let text_request = Request {
        body: RequestBody::Text("section:\n  line 1\n  line 2\nnext:\n  tail".into()),
        ..Request::default()
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&text_request, window, cx));
        window.render_frame(cx);
    })
    .expect("apply plain-text request");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let editor = request_pane.read(cx).body_editor().clone();
        assert_eq!(editor.read(cx).fold_candidates(), &[FoldRange::new(0, 3)]);
        let focus_handle = editor.focus_handle(cx);
        focus_handle.focus(window, cx);
        focus_handle.dispatch_action(&FoldAll, window, cx);
        window.render_frame(cx);
        assert!(editor.read(cx).display_map().is_folded_at(0));
        assert!(editor.read(cx).display_map().is_buffer_line_hidden(1));
        assert!(!editor.read(cx).display_map().is_buffer_line_hidden(3));

        // Live edits update fold candidates without requiring programmatic reloads.
        editor.update(cx, |state, cx| {
            state.unfold_all(cx);
            state.set_cursor_position(Position::new(4, 6), window, cx);
            state.insert("\n  extra", window, cx);
        });
    })
    .expect("edit plain-text body");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let editor = request_pane.read(cx).body_editor().clone();
        assert!(
            editor
                .read(cx)
                .fold_candidates()
                .contains(&FoldRange::new(3, 5)),
            "expected newly indented section to become foldable after edit: {:?}",
            editor.read(cx).fold_candidates()
        );
    })
    .expect("verify plain-text folding after edit");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn response_viewer_supports_folding_and_ctrl_f_search_with_auto_unfold_and_reset(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener address");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept connection");
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = "{\"first\":{\"tag\":\"needle\"},\"second\":{\"tag\":\"needle\"}}";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Trace: trace-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let request = Request {
        method: Method::GET,
        url: format!("http://{addr}/search"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBody::None,
    };
    cx.update(|cx| {
        store.update(cx, |store, cx| store.send_request(request, cx));
    });

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some()
        }
    });
    server.join().expect("server thread exited cleanly");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render response frame");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let body_editor = response_pane.read(cx).body_editor().clone();
        assert!(
            body_editor.read(cx).fold_candidates().len() >= 3,
            "expected outer + two nested JSON fold candidates, got {:?}",
            body_editor.read(cx).fold_candidates()
        );
        assert!(
            !body_editor.read(cx).is_replaceable(),
            "readonly response editor must not allow search replace"
        );

        // Collapse every JSON block.
        let focus_handle = body_editor.focus_handle(cx);
        focus_handle.focus(window, cx);
        window.render_frame(cx);
        focus_handle.dispatch_action(&FoldAll, window, cx);
        window.render_frame(cx);
        assert!(body_editor.read(cx).display_map().is_folded_at(0));
        assert!(body_editor.read(cx).display_map().is_folded_at(1));
        assert!(body_editor.read(cx).display_map().is_folded_at(4));

        // Open search via Ctrl+F (`Search` action) and search for `"needle"`.
        focus_handle.dispatch_action(&Search, window, cx);
        window.render_frame(cx);
        assert!(body_editor.read(cx).search_session().open);

        body_editor.update(cx, |editor, cx| {
            editor.set_search_query("needle", true, cx);
        });
    })
    .expect("fold and start response search");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let body_editor = response_pane.read(cx).body_editor().clone();
        let (first_line, second_line) = {
            let editor = body_editor.read(cx);
            let session = editor.search_session();
            assert_eq!(session.matcher.len(), 2);
            assert_eq!(session.matcher.label(), "1/2");
            let ranges = session.matcher.matched_ranges();
            let first_line = editor.text().offset_to_position(ranges[0].start).line as usize;
            let second_line = editor.text().offset_to_position(ranges[1].start).line as usize;
            assert!(
                !editor.display_map().is_buffer_line_hidden(first_line),
                "first match line {first_line} should be auto-unfolded"
            );
            assert!(
                editor.display_map().is_buffer_line_hidden(second_line),
                "second match line {second_line} should stay folded until navigated to"
            );
            (first_line, second_line)
        };

        // Navigate to next match -> unfolds the second nested object.
        body_editor.update(cx, |editor, cx| {
            assert!(editor.next_search_match(cx).is_some());
        });
        assert_ne!(first_line, second_line);
    })
    .expect("advance to second response search match");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let body_editor = response_pane.read(cx).body_editor().clone();
        {
            let editor = body_editor.read(cx);
            assert_eq!(editor.search_session().matcher.label(), "2/2");
            let range = editor.search_session().matcher.matched_ranges()[1].clone();
            let second_line = editor.text().offset_to_position(range.start).line as usize;
            assert!(
                !editor.display_map().is_buffer_line_hidden(second_line),
                "second match line {second_line} should be auto-unfolded on next_search_match"
            );
        }

        // Navigate back to previous match.
        body_editor.update(cx, |editor, cx| {
            assert!(editor.previous_search_match(cx).is_some());
        });
        assert_eq!(body_editor.read(cx).search_session().matcher.label(), "1/2");

        // Find is disabled on the Headers tab (body tab only).
        body_editor.update(cx, EditorState::close_search);
        response_pane.update(cx, |pane, cx| {
            pane.show_headers_tab(cx);
            pane.open_active_search(cx);
        });
        window.render_frame(cx);
        assert!(!body_editor.read(cx).search_session().open);
        assert!(
            response_pane
                .read(cx)
                .response_header_rows()
                .iter()
                .any(|(name, value)| *name == "x-trace" && *value == "trace-42")
        );
        response_pane.update(cx, |pane, cx| {
            pane.show_response_tab(cx);
            pane.open_active_search(cx);
        });
        assert!(body_editor.read(cx).search_session().open);
    })
    .expect("verify second match auto-unfold and headers find disabled");

    // Switching to a new request clears and closes active response searches.
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_response().is_none()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let body_editor = response_pane.read(cx).body_editor().clone();
        assert!(!body_editor.read(cx).search_session().open);
        assert!(!body_editor.read(cx).search_session().is_active());
    })
    .expect("verify search closes on response reset");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn dialogs_and_workspace_shortcuts_create_collection_rename_and_confirm_delete(
    cx: &mut TestAppContext,
) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    // 1. Trigger NewCollection via workspace action -> opens modal dialog.
    cx.update_window(window, |_, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        workspace
            .focus_handle(cx)
            .dispatch_action(&NewCollection, window, cx);
        window.render_frame(cx);
    })
    .expect("dispatch NewCollection");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.has_active_dialog(cx),
            "Create collection dialog should be open"
        );
        // Empty input disables Create Collection button.
        let create_btn = window.find("confirm-create-collection");
        assert_eq!(create_btn.disabled(), Some(true));

        // Ctrl+Enter while a modal dialog is open must not trigger sending a request.
        window.press("ctrl-enter", cx);
        assert!(!store.read(cx).is_request_running());

        // Type collection name and confirm with Enter.
        window.input("Work API", cx);
        window.render_frame(cx);
        assert_ne!(
            window.find("confirm-create-collection").disabled(),
            Some(true)
        );
        window.press("enter", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("submit Create collection dialog");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Work API") && !s.is_collection_busy()
        }
    })
    .await;

    // 2. Create a request using the workspace NewRequest action.
    cx.update_window(window, |_, window, cx| {
        workspace.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        workspace
            .focus_handle(cx)
            .dispatch_action(&NewRequest, window, cx);
        window.render_frame(cx);
    })
    .expect("dispatch NewRequest");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.active_request_id().is_some()
        }
    })
    .await;

    let request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("new request active");

    // 3. Open Rename Request dialog, replace text, and click Done.
    cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |view, cx| {
            view.open_rename_request_dialog_for_test(request_id, window, cx);
        });
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.press("ctrl-a", cx);
        window.input("Get Orders", cx);
        window.render_frame(cx);
        window.click("confirm-rename-request", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("rename request via dialog");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.request_name(request_id) == Some("Get Orders")
        }
    })
    .await;

    // 4. Open Delete confirmation dialog -> cancel keeps request, confirm deletes it.
    cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |view, cx| {
            view.open_delete_request_dialog_for_test(request_id, window, cx);
        });
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.click("cancel", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
        assert_eq!(store.read(cx).request_name(request_id), Some("Get Orders"));

        workspace.update(cx, |view, cx| {
            view.open_delete_request_dialog_for_test(request_id, window, cx);
        });
        window.render_frame(cx);
        window.click("ok", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("cancel then confirm delete dialog");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.session()
                    .is_some_and(|session| session.request_items().count() == 0)
        }
    })
    .await;

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    let work_api = disk
        .list_collections()
        .expect("list collections")
        .into_iter()
        .find(|c| c.name == "Work API")
        .expect("Work API persisted");
    assert_eq!(
        disk.list_requests(work_api.id).expect("list requests"),
        Vec::<RequestSummary>::new()
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn sidebar_search_filters_on_enter_and_blur_and_resets_on_collection_switch(
    cx: &mut TestAppContext,
) {
    let primary = CollectionSummary::new("Primary");
    let secondary = CollectionSummary::new("Secondary");
    let list_users = CollectionRequest::new(primary.id, "List Users", 0, Request::default());
    let create_order = CollectionRequest::new(
        primary.id,
        "Create Order",
        1,
        Request {
            method: Method::POST,
            ..Request::default()
        },
    );
    let delete_user = CollectionRequest::new(
        primary.id,
        "Delete User",
        2,
        Request {
            method: Method::DELETE,
            ..Request::default()
        },
    );
    let (id_list, id_order, id_delete) = (
        list_users.summary.id,
        create_order.summary.id,
        delete_user.summary.id,
    );
    let secondary_clone = secondary.clone();

    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |store| {
        let nodes = vec![
            list_users.summary.clone(),
            create_order.summary.clone(),
            delete_user.summary.clone(),
        ];
        let reqs = vec![list_users, create_order, delete_user];
        store
            .save_collection(
                &primary,
                CollectionWrite {
                    changed_summaries: &nodes,
                    changed_requests: &reqs,
                    ..CollectionWrite::default()
                },
            )
            .expect("seed primary collection");
        store
            .save_collection(&secondary, CollectionWrite::default())
            .expect("seed secondary collection");
        store
            .mark_collection_opened(primary.id)
            .expect("mark primary opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Primary") && !s.is_collection_busy()
        }
    })
    .await;

    // 1. Typing without Enter or blur must NOT filter the request list yet.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(id_list)).is_some());
        assert!(window.try_find(request_row_id(id_order)).is_some());
        assert!(window.try_find(request_row_id(id_delete)).is_some());

        let search_input = sidebar.read(cx).search_input().clone();
        search_input.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("user", cx);
        window.render_frame(cx);
        assert!(
            window.try_find(request_row_id(id_order)).is_some(),
            "typing alone should not apply filter before Enter or blur"
        );

        // 2. Pressing Enter applies the filter.
        window.press("enter", cx);
    })
    .expect("type search and press enter");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(id_list)).is_some());
        assert!(window.try_find(request_row_id(id_delete)).is_some());
        assert!(
            window.try_find(request_row_id(id_order)).is_none(),
            "Create Order should be filtered out after Enter"
        );

        // 3. Changing text and blurring applies the new filter.
        window.press("ctrl-a", cx);
        window.input("order", cx);
        window.render_frame(cx);
        assert_eq!(
            sidebar.read(cx).search_input().read(cx).value().as_str(),
            "order",
            "search input should hold new text before blur"
        );
        // Move focus away to blur search input and render so GPUI emits on_blur.
        request_pane
            .read(cx)
            .url_input()
            .focus_handle(cx)
            .focus(window, cx);
        window.render_frame(cx);
    })
    .expect("blur sidebar search");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(request_row_id(id_order)).is_some(),
            "Create Order should be visible after blur; search_input={:?}",
            sidebar.read(cx).search_input().read(cx).value()
        );
        assert!(window.try_find(request_row_id(id_list)).is_none());
        assert!(window.try_find(request_row_id(id_delete)).is_none());
    })
    .expect("verify blur applied search filter");

    // 4. Switching collections clears the sidebar search input and filter.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.load_collection(secondary_clone, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Secondary") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let search_value = sidebar.read(cx).search_input().read(cx).value();
        assert!(
            search_value.is_empty(),
            "collection switch should clear sidebar search, got {search_value:?}"
        );
    })
    .expect("verify search cleared after collection switch");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_cancels_in_flight_request_and_isolates_late_responses_across_request_switch(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let error_toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let error_toasts = Rc::clone(&error_toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast {
                message,
                is_error: true,
            } = event
            {
                error_toasts.borrow_mut().push(message.to_string());
            }
        })
        .detach();
    });

    // Part A: Slow request cancelled via clicking the rendered Cancel button.
    let cancel_listener = TcpListener::bind("127.0.0.1:0").expect("bind cancel server");
    let cancel_addr = cancel_listener.local_addr().expect("cancel server addr");
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let (release_cancel_tx, release_cancel_rx) = mpsc::channel::<()>();
    let cancel_server = thread::spawn(move || {
        let (mut stream, _) = cancel_listener.accept().expect("accept cancel conn");
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = accepted_tx.send(());
        let _ = release_cancel_rx.recv_timeout(Duration::from_secs(5));
    });

    let slow_req = Request {
        method: Method::GET,
        url: format!("http://{cancel_addr}/slow"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBody::None,
    };
    cx.update(|cx| {
        store.update(cx, |store, cx| store.send_request(slow_req, cx));
    });

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| store.read(cx).is_request_running()
    });
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("server accepted request");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("cancel-request").is_some());
        window.click("cancel-request", cx);
        window.render_frame(cx);
    })
    .expect("click Cancel button");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| !store.read(cx).is_request_running()
    });
    let _ = release_cancel_tx.send(());
    cancel_server.join().expect("cancel server thread joined");

    assert!(
        error_toasts
            .borrow()
            .iter()
            .any(|msg| msg.to_lowercase().contains("cancel")),
        "expected cancellation toast, got {:?}",
        error_toasts.borrow()
    );

    // Part B: Switching requests while in flight isolates late response, and
    // switching back restores the persisted response from SQLite.
    let first_request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("first request active");

    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.active_request_id() != Some(first_request_id)
        }
    })
    .await;
    let second_request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("second request active");

    // Select first request again so we send on it.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(first_request_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| !store.read(cx).is_collection_busy()
    })
    .await;

    let late_listener = TcpListener::bind("127.0.0.1:0").expect("bind late server");
    let late_addr = late_listener.local_addr().expect("late server addr");
    let (late_accepted_tx, late_accepted_rx) = mpsc::channel();
    let (late_release_tx, late_release_rx) = mpsc::channel::<()>();
    let late_server = thread::spawn(move || {
        let (mut stream, _) = late_listener.accept().expect("accept late conn");
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = late_accepted_tx.send(());
        late_release_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("release late response");
        let body = "{\"origin\":\"req_a\"}";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).expect("write late resp");
    });

    let req_a = Request {
        method: Method::GET,
        url: format!("http://{late_addr}/late"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBody::None,
    };
    cx.update(|cx| {
        store.update(cx, |store, cx| store.send_request(req_a, cx));
    });
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| store.read(cx).is_request_running()
    });
    late_accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("late server accepted");

    // Switch to second request BEFORE first request's server responds.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(second_request_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_request_id() == Some(second_request_id)
        }
    })
    .await;

    // Release first request's response and wait for completion.
    late_release_tx.send(()).expect("release server");
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| !store.read(cx).is_request_running()
    });
    late_server.join().expect("late server joined");

    // second request must NOT display first request's response.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(store.read(cx).active_response().is_none());
        assert!(response_pane.read(cx).metadata().is_none());
        assert_eq!(response_pane.read(cx).body_text(cx), "");
    })
    .expect("verify req_b unaffected by late req_a response");

    // Switching back to first request loads its persisted response from SQLite.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(first_request_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && s.active_request_id() == Some(first_request_id)
                && s.active_response().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let pane = response_pane.read(cx);
        assert!(pane.metadata().is_some_and(|m| m.contains("200 OK")));
        assert!(pane.body_text(cx).contains("\"origin\": \"req_a\""));
    })
    .expect("verify req_a restored its persisted response");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_flushes_dirty_edits_before_collection_switch_and_window_close(
    cx: &mut TestAppContext,
) {
    let alpha = CollectionSummary::new("Alpha");
    let beta = CollectionSummary::new("Beta");
    let initial_req = CollectionRequest::new(
        alpha.id,
        "Health",
        0,
        Request {
            method: Method::GET,
            url: "https://initial.test/health".to_owned(),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::None,
        },
    );
    let req_id = initial_req.summary.id;
    let alpha_clone = alpha.clone();
    let beta_clone = beta.clone();

    let (_dir, db_path, window, workspace) = open_test_workspace_with_seed(cx, |store| {
        store
            .save_collection(
                &alpha,
                CollectionWrite {
                    changed_summaries: std::slice::from_ref(&initial_req.summary),
                    changed_requests: std::slice::from_ref(&initial_req),
                    ..CollectionWrite::default()
                },
            )
            .expect("seed alpha");
        store
            .save_collection(&beta, CollectionWrite::default())
            .expect("seed beta");
        store
            .mark_collection_opened(alpha.id)
            .expect("mark alpha opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Alpha")
                && s.active_request_id() == Some(req_id)
                && !s.is_collection_busy()
        }
    })
    .await;

    // Edit request in editor WITHOUT triggering autosave, then flush+switch to Beta.
    let edited_before_switch = Request {
        method: Method::PUT,
        url: "https://updated.test/v2/health".to_owned(),
        params: vec![KeyValue::enabled("scope", "switch")],
        headers: vec![KeyValue {
            enabled: true,
            name: "X-Flush".to_owned(),
            value: "switch".to_owned(),
        }],
        body: RequestBody::None,
    };

    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&edited_before_switch, window, cx);
        });
        let captured = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                Some(captured),
                PendingTransition::LoadCollection(beta_clone),
                cx,
            );
        });
    })
    .expect("flush dirty edits and switch to Beta");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Beta") && !s.is_collection_busy()
        }
    })
    .await;

    // Verify Alpha's dirty edits hit SQLite before switching.
    let saved_after_switch = CollectionStore::open(&db_path)
        .expect("open db")
        .load_request(req_id)
        .expect("load flushed request");
    assert_eq!(*saved_after_switch.request, edited_before_switch);

    // Switch back to Alpha and verify flush-on-close persists a second unsaved edit.
    cx.update(|cx| {
        store.update(cx, |store, cx| store.load_collection(alpha_clone, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Alpha") && !s.is_collection_busy()
        }
    })
    .await;

    let ready_to_close = Rc::new(RefCell::new(false));
    cx.update(|cx| {
        let ready_to_close = Rc::clone(&ready_to_close);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if matches!(event, WorkspaceEvent::ReadyToClose) {
                *ready_to_close.borrow_mut() = true;
            }
        })
        .detach();
    });

    let edited_before_close = Request {
        method: Method::PATCH,
        url: "https://updated.test/v3/close-flush".to_owned(),
        params: vec![KeyValue::default()],
        headers: vec![KeyValue::default()],
        body: RequestBody::Text("persisted on close".to_owned()),
    };

    let immediate_close = cx
        .update_window(window, |_, window, cx| {
            request_pane.update(cx, |pane, cx| {
                pane.apply_request(&edited_before_close, window, cx);
            });
            workspace.update(cx, |view, cx| view.request_close_for_test(cx))
        })
        .expect("trigger close guard");
    assert!(
        !immediate_close,
        "close should defer until dirty edits finish flushing"
    );

    // Wait until flush completes and emits ReadyToClose (window removes itself).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !*ready_to_close.borrow() && std::time::Instant::now() < deadline {
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        *ready_to_close.borrow(),
        "expected ReadyToClose after flushing dirty edits"
    );

    let saved_after_close = CollectionStore::open(&db_path)
        .expect("reopen db after close")
        .load_request(req_id)
        .expect("load request after close");
    assert_eq!(*saved_after_close.request, edited_before_close);
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn header_layout_toggle_collection_focus_and_html_xml_head_response_rendering(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind multi-response server");
    let addr = listener.local_addr().expect("server addr");
    let server = thread::spawn(move || {
        // 1. Single-line HTML
        {
            let (mut stream, _) = listener.accept().expect("accept html");
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = "<html><body><div><p>Hello</p></div></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nX-Kind: html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write html");
        }
        // 2. Multi-line XML
        {
            let (mut stream, _) = listener.accept().expect("accept xml");
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = "<feed>\n  <entry>\n    <title>Pakpos</title>\n  </entry>\n</feed>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nX-Kind: xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write xml");
        }
        // 3. HEAD response (no body)
        {
            let (mut stream, _) = listener.accept().expect("accept head");
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let resp = "HTTP/1.1 204 No Content\r\nX-Kind: head\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).expect("write head");
        }
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let header = workspace.read_with(cx, |view, _| view.header().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    // Layout toggle button switches stacked <-> side-by-side; Ctrl+O focuses collection picker.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!workspace.read(cx).is_side_by_side(cx));
        window.click("layout-toggle", cx);
    })
    .expect("click layout toggle to side-by-side");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(workspace.read(cx).is_side_by_side(cx));
        window.click("layout-toggle", cx);
    })
    .expect("click layout toggle back to stacked");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!workspace.read(cx).is_side_by_side(cx));

        workspace.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        workspace
            .focus_handle(cx)
            .dispatch_action(&FocusCollections, window, cx);
        window.render_frame(cx);
        assert!(
            header
                .read(cx)
                .collection_select()
                .focus_handle(cx)
                .is_focused(window),
            "Ctrl+O (FocusCollections) should focus the header collection picker"
        );
    })
    .expect("test layout toggle and Ctrl+O focus");

    // 1. Single-line HTML response formats, folds, and copies body to clipboard.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.send_request(
                Request {
                    method: Method::GET,
                    url: format!("http://{addr}/page"),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::None,
                },
                cx,
            );
        });
    });
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some()
        }
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render html response");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let body = response_pane.read(cx).body_text(cx);
        assert!(
            body.contains('\n') && body.contains("<p>Hello</p>"),
            "single-line HTML should be indented: {body:?}"
        );
        assert!(
            !response_pane
                .read(cx)
                .body_editor()
                .read(cx)
                .fold_candidates()
                .is_empty(),
            "indented HTML response should have tag fold candidates"
        );
        window.click("copy-response-button", cx);
        let clip = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("clipboard populated");
        assert_eq!(clip, body);
    })
    .expect("verify HTML response and copy");

    // 2. XML response folds XML tags and copies headers on Headers tab.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.send_request(
                Request {
                    method: Method::GET,
                    url: format!("http://{addr}/feed.xml"),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::None,
                },
                cx,
            );
        });
    });
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running()
                && s.active_response()
                    .is_some_and(|r| r.content_type() == Some("application/xml"))
        }
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .expect("render xml response");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            response_pane
                .read(cx)
                .body_editor()
                .read(cx)
                .fold_candidates(),
            &[FoldRange::new(0, 4), FoldRange::new(1, 3)]
        );
        response_pane.update(cx, ResponsePaneView::show_headers_tab);
        window.render_frame(cx);
        window.click("copy-response-button", cx);
        let clip = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("headers copied to clipboard");
        assert!(
            clip.to_ascii_lowercase().contains("x-kind: xml"),
            "expected copied headers, got {clip:?}"
        );
        response_pane.update(cx, ResponsePaneView::show_response_tab);
    })
    .expect("verify XML folding and headers copy");

    // 3. HEAD response with no body disables Find and Copy buttons on Response tab.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.send_request(
                Request {
                    method: Method::HEAD,
                    url: format!("http://{addr}/head"),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::None,
                },
                cx,
            );
        });
    });
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some_and(|r| r.status == 204)
        }
    });
    server.join().expect("multi-response server joined");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            response_pane
                .read(cx)
                .metadata()
                .is_some_and(|m| m.contains("204 No Content"))
        );
        assert_eq!(
            response_pane.read(cx).body_text(cx),
            "This response has no body."
        );
    })
    .expect("verify HEAD empty response state");

    // Adding a fresh request clears the response pane and disables Find/Copy buttons.
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_response().is_none()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(response_pane.read(cx).body_text(cx), "");
        assert_eq!(window.find("find-response-button").disabled(), Some(true));
        assert_eq!(window.find("copy-response-button").disabled(), Some(true));
    })
    .expect("verify empty response pane disables find and copy");
}

async fn wait_idle(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    store: &Entity<WorkspaceStore>,
) {
    let store = store.clone();
    cx.wait_for(window, Duration::from_secs(5), move |_, cx| {
        let s = store.read(cx);
        !s.is_collection_busy() && !s.is_dirty()
    })
    .await;
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn request_pane_interactive_rows_and_in_session_body_mode_preservation(
    cx: &mut TestAppContext,
) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    let autosave_count = Rc::new(RefCell::new(0usize));

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.active_request_id().is_some()
        }
    })
    .await;
    let request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request");

    cx.update(|cx| {
        let autosave_count = Rc::clone(&autosave_count);
        cx.subscribe(&request_pane, move |_, event: &RequestPaneEvent, _| {
            if matches!(event, RequestPaneEvent::AutosaveRequested) {
                *autosave_count.borrow_mut() += 1;
            }
        })
        .detach();
    });

    // 0. Typing a URL and blurring the URL field persists it to SQLite automatically.
    cx.update_window(window, |_, window, cx| {
        let url_input = request_pane.read(cx).url_input().clone();
        url_input.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("https://blur-autosave.test/items", cx);
        window.render_frame(cx);
        // Blur URL input by moving focus to sidebar search.
        sidebar
            .read(cx)
            .search_input()
            .focus_handle(cx)
            .focus(window, cx);
        window.render_frame(cx);
    })
    .expect("type url and blur to trigger autosave");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty()
        }
    })
    .await;

    let saved_url = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .load_request(request_id)
        .expect("load blur-saved request")
        .request
        .url
        .clone();
    assert_eq!(saved_url, "https://blur-autosave.test/items");
    assert_eq!(
        *autosave_count.borrow(),
        1,
        "only URL blur should have emitted autosave so far"
    );

    // 1. Params is the default first tab: add, edit, toggle, and remove param rows without syncing URL input.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("add-param").is_some(),
            "Params tab should be active by default"
        );
        assert_eq!(request_pane.read(cx).collect_request(cx).params.len(), 1);
        let first_param_id = request_pane
            .read(cx)
            .first_param_row_id()
            .expect("initial param row");
        let (param_name_input, param_value_input) = request_pane
            .read(cx)
            .first_param_inputs()
            .expect("initial param inputs");
        param_name_input.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("page", cx);
        param_value_input.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("2", cx);
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).url_input().read(cx).value().as_str(),
            "https://blur-autosave.test/items",
            "editing param inputs must not sync with URL input editor"
        );

        window.click("add-param", cx);
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx).params.len(), 2);

        window.click(("param-enabled", first_param_id), cx);
        window.render_frame(cx);
        assert!(!request_pane.read(cx).collect_request(cx).params[0].enabled);
        assert_ne!(
            window.find("send-request").disabled(),
            Some(true),
            "toggling param checkbox must not disable Send button"
        );

        window.click(("param-remove", first_param_id), cx);
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx).params.len(), 1);
        assert_eq!(
            request_pane.read(cx).url_input().read(cx).value().as_str(),
            "https://blur-autosave.test/items",
            "toggling or removing param rows must not modify URL input editor"
        );
    })
    .expect("interact with param rows");
    cx.run_until_parked();

    // 1b. Switch to Headers tab, add a header row via button click, toggle its checkbox, and remove it.
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, RequestPaneView::show_headers_tab);
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx).headers.len(), 1);
        let first_id = request_pane
            .read(cx)
            .first_header_row_id()
            .expect("initial header row");
        window.click("add-header", cx);
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx).headers.len(), 2);

        // Toggle the initial header row's enabled checkbox.
        window.click(("header-enabled", first_id), cx);
        window.render_frame(cx);
        assert!(!request_pane.read(cx).collect_request(cx).headers[0].enabled);
        assert_ne!(
            window.find("send-request").disabled(),
            Some(true),
            "toggling header checkbox must not disable Send button"
        );

        // Remove the first header row.
        window.click(("header-remove", first_id), cx);
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx).headers.len(), 1);
    })
    .expect("interact with header rows");
    cx.run_until_parked();
    assert_eq!(
        *autosave_count.borrow(),
        1,
        "discrete row add/toggle/remove/blur clicks must not emit autosave"
    );

    // 1c. Clicking back to Params tab emits autosave without disabling the Send button.
    cx.update_window(window, |_, window, cx| {
        window.within("request-tabs").click(0usize, cx);
        window.render_frame(cx);
        assert_ne!(
            window.find("send-request").disabled(),
            Some(true),
            "switching request tabs must not disable Send button"
        );
    })
    .expect("click back to Params tab");
    wait_idle(cx, window, &store).await;
    assert_eq!(
        *autosave_count.borrow(),
        2,
        "switching request tabs must emit autosave"
    );

    // 2. Switching body modes persists each mode in SQLite (no in-memory draft cache),
    // and Format button is disabled when empty and formats when populated.
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.show_body_tab(cx);
            pane.set_body_mode_for_test(BodyMode::Json, window, cx);
        });
    })
    .expect("switch to JSON body mode");
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("format-body-button").disabled(), Some(true));

        let body_editor = request_pane.read(cx).body_editor().clone();
        body_editor.update(cx, |editor, cx| {
            editor.set_value("{\"x\":1}", window, cx);
        });
        window.render_frame(cx);
        assert_ne!(window.find("format-body-button").disabled(), Some(true));
        window.click("format-body-button", cx);
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json("{\n  \"x\": 1\n}".to_owned())
        );
    })
    .expect("format JSON body");
    wait_idle(cx, window, &store).await;

    // Switch to XML, enter XML, switch to Plain Text, enter text, then switch back to JSON & XML.
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.set_body_mode_for_test(BodyMode::Xml, window, cx);
        });
    })
    .expect("switch to XML body mode");
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        let body_editor = request_pane.read(cx).body_editor().clone();
        body_editor.update(cx, |editor, cx| {
            editor.set_value("<root/>", window, cx);
        });
        request_pane.update(cx, |pane, cx| {
            pane.set_body_mode_for_test(BodyMode::Text, window, cx);
        });
    })
    .expect("edit XML and switch to Text body mode");
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        let body_editor = request_pane.read(cx).body_editor().clone();
        body_editor.update(cx, |editor, cx| {
            editor.set_value("notes", window, cx);
        });
        request_pane.update(cx, |pane, cx| {
            pane.set_body_mode_for_test(BodyMode::Json, window, cx);
        });
    })
    .expect("edit Text and switch back to JSON body mode");
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Json("{\n  \"x\": 1\n}".to_owned()),
            "JSON body should be restored from SQLite across body mode switches"
        );
        request_pane.update(cx, |pane, cx| {
            pane.set_body_mode_for_test(BodyMode::Xml, window, cx);
        });
    })
    .expect("verify restored JSON and switch back to XML");
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, _, cx| {
        assert_eq!(
            request_pane.read(cx).collect_request(cx).body,
            RequestBody::Xml("<root/>".to_owned()),
            "XML body should be restored from SQLite across body mode switches"
        );
    })
    .expect("verify restored XML body");

    // Verify all three body modes survive reopening SQLite directly.
    let mut reopened = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(
        reopened
            .switch_request_body_mode(request_id, BodyMode::Text)
            .expect("load persisted text body"),
        RequestBody::Text("notes".to_owned())
    );
    assert_eq!(
        reopened
            .switch_request_body_mode(request_id, BodyMode::Json)
            .expect("load persisted json body"),
        RequestBody::Json("{\n  \"x\": 1\n}".to_owned())
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_imports_and_exports_postman_collections_through_store(cx: &mut TestAppContext) {
    let (dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let error_toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let error_toasts = Rc::clone(&error_toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast {
                message,
                is_error: true,
            } = event
            {
                error_toasts.borrow_mut().push(message.to_string());
            }
        })
        .detach();
    });

    // Add a request with headers and JSON body, then export via PendingTransition::ExportCollection.
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.active_request_id().is_some()
        }
    })
    .await;

    let req = Request {
        method: Method::POST,
        url: "https://api.example.test/widgets".to_owned(),
        params: vec![
            KeyValue::enabled("limit", "10"),
            KeyValue {
                enabled: false,
                name: "draft".to_owned(),
                value: "1".to_owned(),
            },
        ],
        headers: vec![
            KeyValue {
                enabled: true,
                name: "X-Api-Key".to_owned(),
                value: "token-1".to_owned(),
            },
            KeyValue {
                enabled: false,
                name: "X-Disabled".to_owned(),
                value: "ignored".to_owned(),
            },
        ],
        body: RequestBody::Json("{\"widget\":true}".to_owned()),
    };
    let export_path = dir.path().join("Personal.postman_collection.json");

    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&req, window, cx));
        let captured = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                Some(captured),
                PendingTransition::ExportCollection(ExportCollectionRequest {
                    destination: export_path.clone(),
                    format: ExportFormat::PostmanV21,
                    encoding: TextEncoding::Json,
                    include_secrets: false,
                }),
                cx,
            );
        });
    })
    .expect("export postman collection");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        let export_path = export_path.clone();
        move |_, cx| !store.read(cx).is_collection_busy() && export_path.exists()
    })
    .await;

    let mode = fs::metadata(&export_path)
        .expect("export metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "Postman export should use 0600 permissions");

    let original_collection_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("original collection id");

    // Re-import the exported Postman file as a brand-new native collection.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                None,
                PendingTransition::ImportCollection(ImportCollectionRequest::File(
                    export_path.clone(),
                )),
                cx,
            );
        });
    });

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && s.active_collection_id().is_some()
                && s.active_collection_id() != Some(original_collection_id)
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx), req);
    })
    .expect("verify imported collection loaded into editor");

    let imported_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("imported collection id");

    // Malformed Postman import must report an error toast and leave active collection unchanged.
    let bad_path = dir.path().join("broken.postman_collection.json");
    fs::write(&bad_path, "{ not valid json").expect("write broken postman file");
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                None,
                PendingTransition::ImportCollection(ImportCollectionRequest::File(bad_path)),
                cx,
            );
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        let error_toasts = Rc::clone(&error_toasts);
        move |_, cx| !store.read(cx).is_collection_busy() && !error_toasts.borrow().is_empty()
    })
    .await;

    assert_eq!(
        store.read_with(cx, |store, _| store.active_collection_id()),
        Some(imported_id)
    );
    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(disk.list_collections().expect("list collections").len(), 2);
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_reports_validation_errors_and_handles_lazy_sidebar_actions(
    cx: &mut TestAppContext,
) {
    let collection = CollectionSummary::new("Lazy");
    let first = CollectionRequest::new(
        collection.id,
        "First",
        0,
        Request {
            method: Method::GET,
            url: "https://example.test/first".to_owned(),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::None,
        },
    );
    let second_request = Request {
        method: Method::POST,
        url: "https://example.test/second".to_owned(),
        params: vec![KeyValue::enabled("lazy", "1")],
        headers: vec![KeyValue {
            enabled: true,
            name: "X-Lazy".to_owned(),
            value: "yes".to_owned(),
        }],
        body: RequestBody::Json("{\"lazy\":true}".to_owned()),
    };
    let second = CollectionRequest::new(collection.id, "Second", 1, second_request.clone());
    let (first_id, second_id) = (first.summary.id, second.summary.id);

    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |store| {
        store
            .save_collection(
                &collection,
                CollectionWrite {
                    changed_summaries: &[first.summary.clone(), second.summary.clone()],
                    changed_requests: &[first, second],
                    ..CollectionWrite::default()
                },
            )
            .expect("seed lazy collection");
        store
            .mark_collection_opened(collection.id)
            .expect("mark lazy opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_request_id() == Some(first_id)
        }
    })
    .await;

    // Confirm second request is still lazy/unloaded in CollectionSession.
    assert!(
        store.read_with(cx, |store, _| {
            store
                .session()
                .and_then(|session| session.shared_request(second_id))
                .is_none()
        }),
        "second request should start unloaded"
    );

    let error_toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let clipboard_events: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let error_toasts = Rc::clone(&error_toasts);
        let clipboard_events = Rc::clone(&clipboard_events);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| match event {
            WorkspaceEvent::Toast {
                message,
                is_error: true,
            } => error_toasts.borrow_mut().push(message.to_string()),
            WorkspaceEvent::CopyToClipboard { text, .. } => {
                clipboard_events.borrow_mut().push(text.clone());
            }
            _ => {}
        })
        .detach();
    });

    // 1. Invalid URL and malformed JSON emit validation error toasts without clearing edits.
    let bad_request = Request {
        method: Method::POST,
        url: "ftp://unsupported.example.test/file".to_owned(),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBody::Json("{\"broken\":".to_owned()),
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&bad_request, window, cx));
        store.update(cx, |store, cx| store.send_request(bad_request.clone(), cx));
    })
    .expect("send invalid request");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        let error_toasts = Rc::clone(&error_toasts);
        move |_, cx| !store.read(cx).is_request_running() && !error_toasts.borrow().is_empty()
    });

    cx.update_window(window, |_, _, cx| {
        assert_eq!(
            request_pane.read(cx).collect_request(cx).url,
            "ftp://unsupported.example.test/file",
            "validation failure must preserve editor edits"
        );
    })
    .expect("verify editor preserved after validation error");

    // 2. Copy as cURL on an unloaded sidebar request loads it lazily and emits cURL command.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.copy_request_as_curl(second_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        let clipboard_events = Rc::clone(&clipboard_events);
        move |_, cx| !store.read(cx).is_collection_busy() && !clipboard_events.borrow().is_empty()
    })
    .await;
    assert!(
        clipboard_events.borrow().iter().any(|cmd| {
            cmd.contains("https://example.test/second?lazy=1") && cmd.contains("X-Lazy: yes")
        }),
        "expected cURL for lazy second request, got {:?}",
        clipboard_events.borrow()
    );

    // 3. Duplicate on an unloaded sidebar request loads it lazily, duplicates, and activates it.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.duplicate_request(second_id, None, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.session()
                    .is_some_and(|session| session.request_items().count() == 3)
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx), second_request);
    })
    .expect("verify duplicated lazy request matches original");
}

#[gpui_kit::test]
async fn workspace_export_dialog_switches_formats_encodings_and_filename_preview(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let dialog_view = cx
        .update_window(window, |_, window, cx| {
            let view = workspace
                .update(cx, |ws, cx| {
                    ws.open_export_collection_dialog_for_test(window, cx)
                })
                .expect("export dialog should open for active collection");
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            view
        })
        .expect("open export dialog");

    cx.update_window(window, |_, window, cx| {
        // Default: Postman v2.1 JSON (YAML requests are ignored/clamped to JSON).
        assert_eq!(dialog_view.read(cx).format(), ExportFormat::PostmanV21);
        assert_eq!(
            dialog_view.read(cx).effective_encoding(),
            TextEncoding::Json
        );
        assert_eq!(
            dialog_view.read(cx).suggested_filename(),
            "Personal.postman_collection.json"
        );

        dialog_view.update(cx, |view, cx| view.set_encoding(TextEncoding::Yaml, cx));
        assert_eq!(
            dialog_view.read(cx).effective_encoding(),
            TextEncoding::Json,
            "Postman v2.1 must stay JSON even if YAML is requested"
        );

        // OpenAPI 3.1 allows YAML and updates suggested filename (clicked via RadioGroup).
        window.within("export-format-group").click(1usize, cx);
        window.render_frame(cx);
        assert_eq!(dialog_view.read(cx).format(), ExportFormat::OpenApi31);
        assert_eq!(
            window.within("export-format-group").find(1usize).checked(),
            Some(true)
        );
        window.within("export-encoding-tabs").click(1usize, cx);
        window.render_frame(cx);
        assert_eq!(
            dialog_view.read(cx).effective_encoding(),
            TextEncoding::Yaml
        );
        assert_eq!(
            dialog_view.read(cx).suggested_filename(),
            "Personal.openapi.yaml"
        );

        // OpenAPI 3.0 JSON updates filename cleanly.
        window.within("export-format-group").click(2usize, cx);
        window.render_frame(cx);
        assert_eq!(dialog_view.read(cx).format(), ExportFormat::OpenApi30);
        window.within("export-encoding-tabs").click(0usize, cx);
        window.render_frame(cx);
        assert_eq!(
            dialog_view.read(cx).suggested_filename(),
            "Personal.openapi.json"
        );

        // Switching back to Postman from OpenAPI YAML resets encoding to JSON.
        window.within("export-encoding-tabs").click(1usize, cx);
        window.render_frame(cx);
        window.within("export-format-group").click(0usize, cx);
        window.render_frame(cx);
        assert_eq!(dialog_view.read(cx).format(), ExportFormat::PostmanV21);
        assert_eq!(
            dialog_view.read(cx).effective_encoding(),
            TextEncoding::Json
        );
        assert_eq!(
            dialog_view.read(cx).suggested_filename(),
            "Personal.postman_collection.json"
        );

        window.click("cancel-export-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("verify export dialog interactions");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_import_dialog_pastes_swagger_yaml_with_overrides_and_persists(
    cx: &mut TestAppContext,
) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let swagger_yaml = r#"
swagger: "2.0"
info:
  title: Legacy Inventory
  version: 1.0.0
host: legacy.example.test
basePath: /api
schemes:
  - https
paths:
  /items/{id}:
    post:
      summary: Update Item
      parameters:
        - name: id
          in: path
          required: true
          type: string
          x-example: "15"
        - name: X-Req
          in: header
          required: true
          type: string
          default: req-val
        - name: X-Opt
          in: header
          required: false
          type: string
          default: opt-val
        - name: body
          in: body
          schema:
            type: object
            properties:
              name:
                type: string
                example: Widget
      responses:
        200:
          description: OK
"#;

    let dialog_view = cx
        .update_window(window, |_, window, cx| {
            let view = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            window.render_frame(cx);
            assert!(window.has_active_dialog(cx));
            assert!(!view.read(cx).is_import_ready(cx));

            view.update(cx, |view, cx| {
                view.select_tab(ImportSourceTab::Paste, window, cx);
                view.paste_input().update(cx, |input, cx| {
                    input.set_value(swagger_yaml.to_owned(), window, cx);
                });
                view.inspect_pasted_now(window, cx);
            });
            view
        })
        .expect("open import dialog and paste swagger yaml");

    cx.wait_for(window, Duration::from_secs(5), {
        let dialog_view = dialog_view.clone();
        move |_, cx| dialog_view.read(cx).parsed_spec().is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let preview = dialog_view
            .read(cx)
            .parsed_spec()
            .expect("parsed spec")
            .preview()
            .clone();
        assert_eq!(preview.format, pakpos::interchange::SpecFormat::Swagger20);
        assert_eq!(preview.encoding, TextEncoding::Yaml);
        assert_eq!(preview.request_count, 1);
        assert_eq!(preview.default_collection_name, "Legacy Inventory");
        assert_eq!(preview.default_base_url, "https://legacy.example.test/api");

        // Override both collection name and base URL before clicking Import.
        let name_input = dialog_view.read(cx).collection_name_input().clone();
        let base_url_input = dialog_view.read(cx).base_url_input().clone();
        name_input.update(cx, |input, cx| {
            input.set_value("Local Inventory".to_owned(), window, cx);
        });
        base_url_input.update(cx, |input, cx| {
            input.set_value("http://localhost:8080/v2".to_owned(), window, cx);
        });
        window.render_frame(cx);
        assert!(dialog_view.read(cx).is_import_ready(cx));

        window.click("confirm-import-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("override options and confirm swagger import");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Local Inventory")
                && !s.is_collection_busy()
                && s.active_request_id().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let req = request_pane.read(cx).collect_request(cx);
        assert_eq!(req.method, Method::POST);
        assert_eq!(req.url, "http://localhost:8080/v2/items/15");
        assert_eq!(
            req.headers,
            vec![
                KeyValue::enabled("X-Req", "req-val"),
                KeyValue {
                    enabled: false,
                    name: "X-Opt".to_owned(),
                    value: "opt-val".to_owned(),
                },
            ]
        );
        assert_eq!(
            req.body,
            RequestBody::Json("{\n  \"name\": \"Widget\"\n}".to_owned())
        );
    })
    .expect("verify imported swagger request in editor");

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(disk.list_collections().expect("list collections").len(), 2);
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_import_dialog_fetches_openapi_from_url_and_handles_invalid_input(
    cx: &mut TestAppContext,
) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let spec_yaml = concat!(
        "openapi: 3.1.0\n",
        "info:\n",
        "  title: Remote Spec\n",
        "  version: 1.0.0\n",
        "servers:\n",
        "  - url: /api/v3\n",
        "paths:\n",
        "  /ping:\n",
        "    get:\n",
        "      summary: Ping Service\n",
        "      responses:\n",
        "        200:\n",
        "          description: OK\n",
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback spec server");
    let address = listener.local_addr().expect("spec server address");
    let body_clone = spec_yaml.to_owned();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept spec request");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = [0_u8; 1024];
        let _ = stream.read(&mut buf);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/yaml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_clone.len(),
            body_clone
        )
        .expect("write spec response");
    });

    let dialog_view = cx
        .update_window(window, |_, window, cx| {
            let view = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            view.update(cx, |view, cx| {
                view.select_tab(ImportSourceTab::Url, window, cx);
                view.url_input().update(cx, |input, cx| {
                    input.set_value(format!("http://{address}/docs/openapi.yaml"), window, cx);
                });
                view.fetch_url(window, cx);
            });
            view
        })
        .expect("start remote spec fetch");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let dialog_view = dialog_view.clone();
        move |_, cx| {
            let state = dialog_view.read(cx);
            !state.is_loading()
                && (state.parsed_spec().is_some() || state.error_message().is_some())
        }
    });
    server.join().expect("spec server thread finished");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(dialog_view.read(cx).error_message(), None);
        let preview = dialog_view
            .read(cx)
            .parsed_spec()
            .expect("remote spec should parse")
            .preview()
            .clone();
        assert_eq!(preview.format, pakpos::interchange::SpecFormat::OpenApi31);
        assert_eq!(preview.default_base_url, format!("http://{address}/api/v3"));
        window.click("confirm-import-collection", cx);
        window.render_frame(cx);
    })
    .expect("confirm remote spec import");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Remote Spec")
                && !s.is_collection_busy()
                && s.active_request_id().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).url,
            format!("http://{address}/api/v3/ping")
        );
    })
    .expect("verify resolved remote server URL in editor");

    // Verify invalid pasted content surfaces inline error and keeps Import disabled.
    let error_dialog = cx
        .update_window(window, |_, window, cx| {
            let view = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            view.update(cx, |view, cx| {
                view.select_tab(ImportSourceTab::Paste, window, cx);
                view.paste_input().update(cx, |input, cx| {
                    input.set_value("{\"not_a_spec\": true}".to_owned(), window, cx);
                });
                view.inspect_pasted_now(window, cx);
            });
            view
        })
        .expect("inspect invalid pasted spec");

    cx.wait_for(window, Duration::from_secs(5), {
        let error_dialog = error_dialog.clone();
        move |_, cx| error_dialog.read(cx).error_message().is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(!error_dialog.read(cx).is_import_ready(cx));
        assert!(
            error_dialog
                .read(cx)
                .error_message()
                .unwrap()
                .contains("Unrecognized specification format")
        );
        window.click("cancel-import-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("verify error dialog state and cancel");

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(disk.list_collections().expect("list collections").len(), 2);
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn workspace_exports_and_reimports_openapi_yaml_and_json_with_private_permissions(
    cx: &mut TestAppContext,
) {
    let (dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.active_request_id().is_some()
        }
    })
    .await;

    let req = Request {
        method: Method::PUT,
        url: "https://api.example.test/v1/items/{id}".to_owned(),
        params: vec![
            KeyValue::enabled("dryRun", "true"),
            KeyValue {
                enabled: false,
                name: "verbose".to_owned(),
                value: "1".to_owned(),
            },
        ],
        headers: vec![
            KeyValue::enabled("X-Token", "abc"),
            KeyValue {
                enabled: false,
                name: "X-Optional".to_owned(),
                value: "off".to_owned(),
            },
        ],
        body: RequestBody::Json("{\n  \"enabled\": true\n}".to_owned()),
    };

    let yaml_path = dir.path().join("Personal.openapi.yaml");
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&req, window, cx));
        let captured = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                Some(captured),
                PendingTransition::ExportCollection(ExportCollectionRequest {
                    destination: yaml_path.clone(),
                    format: ExportFormat::OpenApi31,
                    encoding: TextEncoding::Yaml,
                    include_secrets: false,
                }),
                cx,
            );
        });
    })
    .expect("export OpenAPI 3.1 YAML");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        let yaml_path = yaml_path.clone();
        move |_, cx| !store.read(cx).is_collection_busy() && yaml_path.exists()
    })
    .await;

    let mode = fs::metadata(&yaml_path)
        .expect("yaml export metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "OpenAPI YAML export should use 0600 permissions"
    );

    let json_path = dir.path().join("Personal.openapi.json");
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                None,
                PendingTransition::ExportCollection(ExportCollectionRequest {
                    destination: json_path.clone(),
                    format: ExportFormat::OpenApi30,
                    encoding: TextEncoding::Json,
                    include_secrets: false,
                }),
                cx,
            );
        });
    });

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        let json_path = json_path.clone();
        move |_, cx| !store.read(cx).is_collection_busy() && json_path.exists()
    })
    .await;

    let json_mode = fs::metadata(&json_path)
        .expect("json export metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        json_mode, 0o600,
        "OpenAPI JSON export should use 0600 permissions"
    );

    let original_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("original collection id");

    // Re-import the exported OpenAPI 3.1 YAML file and confirm request fidelity.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.flush_and_transition(
                None,
                PendingTransition::ImportCollection(ImportCollectionRequest::File(
                    yaml_path.clone(),
                )),
                cx,
            );
        });
    });

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && s.active_collection_id().is_some()
                && s.active_collection_id() != Some(original_id)
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(request_pane.read(cx).collect_request(cx), req);
    })
    .expect("verify re-imported OpenAPI 3.1 YAML matches original request");

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(disk.list_collections().expect("list collections").len(), 2);
}

#[gpui_kit::test]
async fn workspace_import_dialog_loads_local_openapi_file_with_multiple_servers(
    cx: &mut TestAppContext,
) {
    let (dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let spec_path = dir.path().join("multi-server.openapi.yaml");
    fs::write(
        &spec_path,
        concat!(
            "openapi: 3.0.3\n",
            "info:\n",
            "  title: Multi Server API\n",
            "  version: 1.0.0\n",
            "servers:\n",
            "  - url: https://prod.example.test/v1\n",
            "    description: Production\n",
            "  - url: https://staging.example.test/v1\n",
            "    description: Staging\n",
            "paths:\n",
            "  /status:\n",
            "    get:\n",
            "      summary: Service Status\n",
            "      responses:\n",
            "        200:\n",
            "          description: OK\n",
        ),
    )
    .expect("write local openapi yaml fixture");

    let dialog_view = cx
        .update_window(window, |_, window, cx| {
            let view = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            view.update(cx, |view, cx| view.load_file(spec_path.clone(), window, cx));
            view
        })
        .expect("open import dialog and load local file");

    cx.wait_for(window, Duration::from_secs(5), {
        let dialog_view = dialog_view.clone();
        move |_, cx| dialog_view.read(cx).parsed_spec().is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let preview = dialog_view
            .read(cx)
            .parsed_spec()
            .expect("parsed local file")
            .preview()
            .clone();
        assert_eq!(preview.format, pakpos::interchange::SpecFormat::OpenApi30);
        assert_eq!(preview.servers.len(), 2);
        assert_eq!(preview.default_base_url, "https://prod.example.test/v1");

        window.click("confirm-import-collection", cx);
        window.render_frame(cx);
    })
    .expect("confirm local file import");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Multi Server API")
                && !s.is_collection_busy()
                && s.active_request_id().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            request_pane.read(cx).collect_request(cx).url,
            "https://prod.example.test/v1/status"
        );
    })
    .expect("verify local file imported request");

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(disk.list_collections().expect("list collections").len(), 2);
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping multi-step assertions inline for readability"
)]
#[gpui_kit::test]
async fn params_tab_is_first_does_not_sync_url_validates_names_and_appends_on_send(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener address");
    let (captured_tx, captured_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept connection");
        let mut buf = [0u8; 4096];
        let read = stream.read(&mut buf).expect("read request");
        captured_tx
            .send(String::from_utf8_lossy(&buf[..read]).into_owned())
            .expect("send captured wire request");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .expect("write response");
    });

    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    let error_toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    cx.update(|cx| {
        let error_toasts = Rc::clone(&error_toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast {
                message,
                is_error: true,
            } = event
            {
                error_toasts.borrow_mut().push(message.to_string());
            }
        })
        .detach();
    });

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    // 1. Verify Params tab renders first (left of Headers) and is active by default,
    // and clicking between Params and Headers tabs switches the rendered panel.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let tabs = window.within("request-tabs").find_all_by_role(Role::Tab);
        assert_eq!(tabs.len(), 3, "expected Params, Headers, and Body tabs");
        let labels: Vec<Option<&str>> = tabs.iter().map(|tab| tab.label()).collect();
        assert_eq!(labels, vec![Some("Params"), Some("Headers"), Some("Body")]);
        assert!(
            tabs[0].bounds().right() <= tabs[1].bounds().left(),
            "Params tab ({:?}) should be to the left of Headers tab ({:?})",
            tabs[0].bounds(),
            tabs[1].bounds()
        );
        assert!(window.try_find("add-param").is_some());
        assert!(window.try_find("add-header").is_none());

        // Click Headers tab, then click back to Params tab.
        window.within("request-tabs").click(1usize, cx);
        window.render_frame(cx);
        assert!(window.try_find("add-header").is_some());
        assert!(window.try_find("add-param").is_none());

        window.within("request-tabs").click(0usize, cx);
        window.render_frame(cx);
        assert!(window.try_find("add-param").is_some());
        assert!(window.try_find("add-header").is_none());
    })
    .expect("verify Params tab placement, default selection, and tab switching");

    // 2. Missing param name triggers header-style validation error toast.
    let invalid_param_req = Request {
        method: Method::GET,
        url: format!("http://{addr}/items"),
        params: vec![KeyValue::enabled("", "orphan-value")],
        headers: Vec::new(),
        body: RequestBody::None,
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(&invalid_param_req, window, cx);
        });
        let collected = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| store.send_request(collected, cx));
    })
    .expect("send request with missing param name");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        let error_toasts = Rc::clone(&error_toasts);
        move |_, cx| !store.read(cx).is_request_running() && !error_toasts.borrow().is_empty()
    });
    assert!(
        error_toasts
            .borrow()
            .iter()
            .any(|msg| msg.contains("Param row 1 needs a name.")),
        "expected missing param name toast, got {:?}",
        error_toasts.borrow()
    );

    // 3. Valid params append to original URL on send without mutating URL input, and persist to SQLite.
    let base_url = format!("http://{addr}/items?existing=1");
    let valid_req = Request {
        method: Method::GET,
        url: base_url.clone(),
        params: vec![
            KeyValue::enabled("tag", "one"),
            KeyValue {
                enabled: false,
                name: "skip".to_owned(),
                value: "ignored".to_owned(),
            },
            KeyValue::enabled("tag", "two words"),
        ],
        headers: vec![KeyValue::default()],
        body: RequestBody::None,
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&valid_req, window, cx));
        assert_eq!(
            request_pane.read(cx).url_input().read(cx).value().as_str(),
            base_url
        );
        let collected = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| store.send_request(collected, cx));
    })
    .expect("send request with valid params");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some()
        }
    });
    let wire = captured_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("captured wire request");
    server.join().expect("server thread joined");

    assert!(
        wire.starts_with("GET /items?existing=1&tag=one&tag=two+words HTTP/1.1\r\n"),
        "unexpected wire request line: {wire}"
    );
    cx.update_window(window, |_, _, cx| {
        assert_eq!(
            request_pane.read(cx).url_input().read(cx).value().as_str(),
            base_url,
            "sending with params must keep URL input unsynced"
        );
    })
    .expect("verify URL input remained unchanged after send");

    let active_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request id");
    let persisted = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .load_request(active_id)
        .expect("load persisted request");
    assert_eq!(persisted.request.url, base_url);
    assert_eq!(persisted.request.params, valid_req.params);
}

#[gpui_kit::test]
async fn response_headers_tab_renders_collapsible_info_request_and_response_cards(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let mut buf = [0_u8; 2048];
        let _ = stream.read(&mut buf);
        let body = r#"{"ok":true}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Reply: alpha\r\nX-Reply: beta\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(reply.as_bytes()).expect("write response");
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    // 1. Before any response, Headers tab renders empty state.
    cx.update_window(window, |_, window, cx| {
        response_pane.update(cx, ResponsePaneView::show_headers_tab);
        window.render_frame(cx);
        assert!(window.try_find("response-headers-empty").is_some());
        assert!(window.try_find("response-info-section").is_none());
    })
    .expect("verify headers tab empty state");

    // 2. Send a request with query params, duplicate headers, and an empty-value header.
    let request = Request {
        method: Method::GET,
        url: format!("http://{addr}/get"),
        params: vec![
            KeyValue::enabled("tag", "one"),
            KeyValue::enabled("limit", "25"),
        ],
        headers: vec![
            KeyValue::enabled("X-Empty-Value", ""),
            KeyValue::enabled("X-Tag", "first"),
            KeyValue::enabled("X-Tag", "second"),
        ],
        body: RequestBody::None,
    };
    cx.update(|cx| {
        store.update(cx, |store, cx| store.send_request(request, cx));
    });
    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_request_running() && s.active_response().is_some()
        }
    });
    server.join().expect("server exited cleanly");

    // 3. Verify Info, Request Headers, and Response Headers cards render and collapse/expand cleanly.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("response-headers-empty").is_none());
        assert!(window.try_find("response-info-section").is_some());
        assert!(
            window
                .try_find("response-request-headers-section")
                .is_some()
        );
        assert!(
            window
                .try_find("response-response-headers-section")
                .is_some()
        );
        assert!(window.try_find("open-response-request-url").is_some());

        let pane = response_pane.read(cx);
        let info = pane.info_rows();
        assert_eq!(
            info.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
            vec!["Sent", "Request URL", "Remote Address", "Version"]
        );
        assert_eq!(info[1].1, format!("http://{addr}/get?tag=one&limit=25"));
        assert_eq!(info[2].1, addr.to_string());
        assert_eq!(info[3].1, "HTTP/1.1");

        let request_headers = pane.request_header_rows();
        assert!(request_headers.contains(&("user-agent", "pakpos")));
        assert!(request_headers.contains(&("accept", "*/*")));
        assert!(request_headers.contains(&("x-empty-value", "")));
        assert_eq!(
            request_headers
                .iter()
                .filter(|(name, _)| *name == "x-tag")
                .map(|(_, value)| *value)
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );

        let response_headers = pane.response_header_rows();
        assert_eq!(
            response_headers
                .iter()
                .filter(|(name, _)| *name == "x-reply")
                .map(|(_, value)| *value)
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );

        // Collapse and expand each section independently.
        assert!(window.try_find(("response-info-row", 0usize)).is_some());
        window.click("response-info-toggle", cx);
        window.render_frame(cx);
        assert!(window.try_find(("response-info-row", 0usize)).is_none());
        window.click("response-info-toggle", cx);
        window.render_frame(cx);
        assert!(window.try_find(("response-info-row", 0usize)).is_some());

        assert!(
            window
                .try_find(("response-request-header-row", 0usize))
                .is_some()
        );
        window.click("response-request-headers-toggle", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("response-request-header-row", 0usize))
                .is_none()
        );
        window.click("response-request-headers-toggle", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("response-request-header-row", 0usize))
                .is_some()
        );

        // Scroll down inside the Headers tab so Response Headers enters the viewport,
        // then collapse and expand it.
        window.scroll(
            "response-request-headers-toggle",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-400.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(("response-response-header-row", 0usize))
                .is_some()
        );
        window.click("response-response-headers-toggle", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("response-response-header-row", 0usize))
                .is_none()
        );
        window.click("response-response-headers-toggle", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("response-response-header-row", 0usize))
                .is_some()
        );

        // Copy button copies Info, Request Headers, and Response Headers summary.
        window.click("copy-response-button", cx);
        let clip = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("headers summary copied");
        assert!(clip.contains("Request URL: "));
        assert!(clip.contains("Request Headers\n"));
        assert!(clip.contains("x-tag: first"));
        assert!(clip.contains("Response Headers\n"));
        assert!(clip.contains("x-reply: alpha"));

        // Find stays disabled on Headers tab.
        window.click("find-response-button", cx);
        window.render_frame(cx);
        assert!(
            !response_pane
                .read(cx)
                .body_editor()
                .read(cx)
                .search_session()
                .open
        );
    })
    .expect("verify headers tab cards, toggles, copy, and disabled find");

    // 4. Switch to a new request and back; SQLite reloads full Info and Request Headers.
    let first_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("first request id");
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_request_id() != Some(first_id)
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("response-headers-empty").is_some());
    })
    .expect("verify empty headers tab on new request");

    cx.update(|cx| {
        store.update(cx, |store, cx| store.select_request(first_id, None, cx));
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && s.active_request_id() == Some(first_id)
                && s.active_response().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("response-info-section").is_some());
        let pane = response_pane.read(cx);
        assert_eq!(pane.info_rows().len(), 4);
        assert!(pane.request_header_rows().contains(&("x-tag", "first")));
        assert!(pane.response_header_rows().contains(&("x-reply", "beta")));
    })
    .expect("verify persisted info and request headers reload after request switch");
}

#[gpui_kit::test]
async fn response_headers_tab_hides_empty_info_card_for_legacy_saved_responses(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        let collection = CollectionSummary::new("Legacy");
        let req = CollectionRequest::new(
            collection.id,
            "Old Response",
            0,
            Request {
                method: Method::GET,
                url: "https://example.com/legacy".to_owned(),
                ..Request::default()
            },
        );
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: std::slice::from_ref(&req.summary),
                changed_requests: std::slice::from_ref(&req),
                ..CollectionWrite::default()
            },
        )
        .expect("save collection");
        disk.mark_collection_opened(collection.id)
            .expect("mark collection opened");
        let legacy_response = pakpos::response::ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: Duration::from_millis(15),
            body_size: 2,
            info: pakpos::response::ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: vec![pakpos::response::ResponseHeader {
                name: "content-type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: pakpos::response::ResponseBody::Text {
                text: "{}".to_owned(),
                kind: pakpos::response::ResponseTextKind::Json,
                truncated: false,
                saved_path: None,
                notices: Vec::new(),
            },
        };
        disk.replace_response(req.summary.id, Some(&legacy_response))
            .expect("save legacy response");
    });
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && s.active_response().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        response_pane.update(cx, ResponsePaneView::show_headers_tab);
        window.render_frame(cx);
        assert!(window.try_find("response-info-section").is_none());
        assert!(
            window
                .try_find("response-request-headers-section")
                .is_some()
        );
        assert!(
            window
                .try_find("response-response-headers-section")
                .is_some()
        );
        assert!(
            window
                .try_find(("response-response-header-row", 0usize))
                .is_some()
        );
    })
    .expect("verify legacy response hides empty Info card");
}

#[gpui_kit::test]
async fn workspace_scales_layout_proportionally_with_theme_rem_size(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.rem_size(), px(16.));
        let header_height_16 = window.find("title-bar").bounds().size.height;
        let selector_width_16 = window.find("collection-picker").bounds().size.width;

        Theme::update(cx, |theme| {
            theme.font_size = px(20.);
        });
        window.refresh();
        window.render_frame(cx);
        window.render_frame(cx);

        assert_eq!(window.rem_size(), px(20.));
        let header_height_20 = window.find("title-bar").bounds().size.height;
        let selector_width_20 = window.find("collection-picker").bounds().size.width;
        let expected_ratio = 20.0 / 16.0;
        let header_ratio = f32::from(header_height_20) / f32::from(header_height_16);
        let selector_ratio = f32::from(selector_width_20) / f32::from(selector_width_16);
        assert!(
            (header_ratio - expected_ratio).abs() < 0.05,
            "header height should scale with rem_size (16px: {header_height_16:?}, 20px: {header_height_20:?})"
        );
        assert!(
            (selector_ratio - expected_ratio).abs() < 0.05,
            "collection selector width should scale with rem_size (16px: {selector_width_16:?}, 20px: {selector_width_20:?})"
        );

        // Open a rem-sized dialog at zoomed font_size to confirm it renders and closes cleanly.
        workspace.update(cx, |ws, cx| {
            let _ = ws.open_export_collection_dialog_for_test(window, cx);
        });
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.click("cancel-export-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("verify zoom scaling with theme font_size");
}

#[gpui_kit::test]
async fn workspace_restores_focus_when_focused_control_unmounts(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-item-button", cx);
        window.render_frame(cx);
        window.within("popup-menu").click(0usize, cx);
    })
    .expect("create request for focus recovery test");

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_request_id().is_some() && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        // Focus the first query param name input so focus lives inside a removable row.
        let (param_name_input, _) = request_pane
            .read(cx)
            .first_param_inputs()
            .expect("default param row exists");
        let row_id = request_pane
            .read(cx)
            .first_param_row_id()
            .expect("default param row id exists");
        param_name_input.read(cx).focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        assert!(
            param_name_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );

        // Remove the focused param row so its FocusHandle unmounts.
        window.click(("param-remove", row_id), cx);
        window.render_frame(cx);
        window.render_frame(cx);

        // Without manually refocusing, workspace-scoped shortcut Ctrl+N must still work
        // because WorkspaceView's on_focus_lost restored focus to a live focusable target.
        assert!(
            window.focused(cx).is_some(),
            "focus must be restored after focused control unmounts"
        );
        window.press("ctrl-n", cx);
        window.render_frame(cx);
    })
    .expect("press Ctrl+N after unmounting focused input");

    cx.wait_for(window, Duration::from_secs(2), |window, cx| {
        window.has_active_dialog(cx)
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        assert!(
            window.try_find("confirm-create-collection").is_some(),
            "Ctrl+N should open Create collection dialog after focus-lost recovery"
        );
        window.click("cancel-create-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("dismiss Create collection dialog");
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end GPUI UI scenario test keeping virtualization and keyboard assertions inline"
)]
#[gpui_kit::test]
async fn sidebar_virtualizes_large_collection_and_supports_keyboard_shortcuts(
    cx: &mut TestAppContext,
) {
    let mut ids = Vec::with_capacity(120);
    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        let collection = CollectionSummary::new("Large");
        let mut summaries = Vec::with_capacity(120);
        let mut requests = Vec::with_capacity(120);
        for ix in 0..120 {
            let req = CollectionRequest::new(
                collection.id,
                format!("Request {ix:03}"),
                u32::try_from(ix).expect("small index"),
                Request {
                    method: Method::GET,
                    url: format!("https://example.com/items/{ix}"),
                    ..Request::default()
                },
            );
            ids.push(req.summary.id);
            summaries.push(req.summary.clone());
            requests.push(req);
        }
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: &summaries,
                changed_requests: &requests,
                ..CollectionWrite::default()
            },
        )
        .expect("seed 120 requests");
        disk.mark_collection_opened(collection.id)
            .expect("mark Large opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Large")
                && s.active_request_id().is_some()
                && !s.is_collection_busy()
        }
    })
    .await;

    let first_id = ids[0];
    let second_id = ids[1];
    let last_id = ids[119];

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);

        // Confirm List virtualization: the first row is mounted, while the 120th row far
        // below the viewport is not materialized in the DOM/observation registry.
        assert!(window.try_find(request_row_id(first_id)).is_some());
        assert!(
            window.try_find(request_row_id(last_id)).is_none(),
            "off-screen 120th sidebar request should be virtualized out"
        );
        assert_eq!(store.read(cx).active_request_id(), Some(first_id));

        // Focus the virtualized tree and navigate down + Enter to activate the second request.
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("down", cx);
        window.render_frame(cx);
        assert_eq!(
            sidebar.read(cx).tree_state().read(cx).selected_index(),
            Some(1),
            "Down key should advance TreeState selection from row 0 to row 1"
        );
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .expect("verify virtualization and tree keyboard navigation");

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_request_id() == Some(second_id) && !s.is_collection_busy()
        }
    })
    .await;

    // F2 opens the Rename request dialog for the focused sidebar item.
    cx.update_window(window, |_, window, cx| {
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("f2", cx);
    })
    .expect("press F2 on focused sidebar tree");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        assert!(window.try_find("confirm-rename-request").is_some());
        window.click("cancel-rename-request", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));

        // Delete opens the destructive AlertDialog confirmation.
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("delete", cx);
    })
    .expect("dismiss rename dialog and press Delete on focused sidebar tree");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        assert!(window.try_find("ok").is_some());
        window.click("cancel", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));

        // Ctrl+D duplicates the selected request.
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("ctrl-d", cx);
        window.render_frame(cx);
    })
    .expect("dismiss delete dialog and press Ctrl+D on focused sidebar tree");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && s.session()
                    .is_some_and(|session| session.request_items().count() == 121)
        }
    })
    .await;
}

#[gpui_kit::test]
async fn response_headers_collapsible_sections_expose_aria_expanded_and_toggle_via_keyboard(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener addr");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept request");
        let mut buf = [0_u8; 4096];
        let _ = stream.read(&mut buf);
        let body = r#"{"ok":true}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Test-Header: alpha\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy()
                && store.read(cx).active_collection_name() == Some("Personal")
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.dispatch_action(NewRequest.boxed_clone(), cx);
    })
    .expect("create request for collapsible headers test");

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy() && store.read(cx).active_request_id().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        let url_input = request_pane.read(cx).url_input().clone();
        url_input.update(cx, |input, cx| {
            input.set_value(format!("http://{addr}/inspect"), window, cx);
        });
        window.render_frame(cx);
        window.click("send-request", cx);
    })
    .expect("send request for collapsible headers test");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_request_running() && store.read(cx).active_response().is_some()
        }
    });
    server.join().expect("server thread exited");

    cx.update_window(window, |_, window, cx| {
        response_pane.update(cx, ResponsePaneView::show_headers_tab);
        window.render_frame(cx);

        assert_eq!(window.find("response-info-toggle").expanded(), Some(true));
        assert!(window.try_find(("response-info-row", 0usize)).is_some());

        // Click collapses Info (desktop buttons intentionally do not steal keyboard focus on click).
        window.click("response-info-toggle", cx);
        window.render_frame(cx);
        assert_eq!(window.find("response-info-toggle").expanded(), Some(false));
        assert!(window.try_find(("response-info-row", 0usize)).is_none());

        // Reach the disclosure button via keyboard Tab traversal from ResponsePaneView.
        response_pane.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        for _ in 0..20 {
            if window.find("response-info-toggle").focused() == Some(true) {
                break;
            }
            window.press("tab", cx);
            window.render_frame(cx);
        }
        assert_eq!(
            window.find("response-info-toggle").focused(),
            Some(true),
            "response-info-toggle must be reachable via keyboard Tab traversal"
        );

        // Pressing Enter re-expands the focused disclosure button.
        window.press("enter", cx);
        window.render_frame(cx);
        assert_eq!(window.find("response-info-toggle").expanded(), Some(true));
        assert!(window.try_find(("response-info-row", 0usize)).is_some());

        // Pressing Space collapses it again.
        window.press("space", cx);
        window.render_frame(cx);
        assert_eq!(window.find("response-info-toggle").expanded(), Some(false));
        assert!(window.try_find(("response-info-row", 0usize)).is_none());
    })
    .expect("verify CollapsibleSection aria_expanded and keyboard toggling");
}

#[gpui_kit::test]
async fn response_pane_shows_loading_state_and_disables_actions_while_in_flight(
    cx: &mut TestAppContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener addr");
    let accepted = Arc::new(AtomicBool::new(false));
    let accepted_server = Arc::clone(&accepted);
    let (release_tx, release_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept request");
        let mut buf = [0_u8; 4096];
        let _ = stream.read(&mut buf);
        accepted_server.store(true, Ordering::Release);
        let _ = release_rx.recv();
        let body = r#"{"status":"ready"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy()
                && store.read(cx).active_collection_name() == Some("Personal")
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.dispatch_action(NewRequest.boxed_clone(), cx);
    })
    .expect("create request for loading state test");

    cx.wait_for(window, Duration::from_secs(2), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_collection_busy() && store.read(cx).active_request_id().is_some()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        let url_input = request_pane.read(cx).url_input().clone();
        url_input.update(cx, |input, cx| {
            input.set_value(format!("http://{addr}/slow"), window, cx);
        });
        window.render_frame(cx);
        window.click("send-request", cx);
    })
    .expect("start slow request");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        let accepted = Arc::clone(&accepted);
        move |_, cx| accepted.load(Ordering::Acquire) && store.read(cx).is_request_running()
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("response-loading").is_some(),
            "response pane must show explicit loading state while active request is in flight"
        );
        assert_eq!(window.find("find-response-button").disabled(), Some(true));
        assert_eq!(window.find("copy-response-button").disabled(), Some(true));
    })
    .expect("verify in-flight loading state");

    release_tx.send(()).expect("release server response");

    wait_for_real(cx, window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            !store.read(cx).is_request_running() && store.read(cx).active_response().is_some()
        }
    });
    server.join().expect("server thread exited");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("response-loading").is_none());
        assert_ne!(window.find("find-response-button").disabled(), Some(true));
        assert_ne!(window.find("copy-response-button").disabled(), Some(true));
    })
    .expect("verify loading clears after response arrives");
}

#[gpui_kit::test]
async fn header_collection_menu_dispatches_shared_new_collection_action(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("collection-actions-menu", cx);
        window.render_frame(cx);

        let new_collection_item = window.within("popup-menu").find_by_label("New collection…");
        assert!(new_collection_item.visible());
        window.within("popup-menu").click(0usize, cx);
        window.render_frame(cx);
    })
    .expect("click New collection item in header collection menu");

    cx.wait_for(window, Duration::from_secs(2), |window, cx| {
        window.has_active_dialog(cx)
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("confirm-create-collection").is_some());
        window.click("cancel-create-collection", cx);
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .expect("verify header collection menu NewCollection action opened Create collection dialog");
}

#[gpui_kit::test]
async fn folder_create_and_rename_via_f2_persists_across_sqlite_reopen(cx: &mut TestAppContext) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-item-button", cx);
        window.render_frame(cx);
        let new_folder_item = window.within("popup-menu").find_by_label("New Folder");
        assert!(new_folder_item.visible());
        window.within("popup-menu").click(1usize, cx);
        window.render_frame(cx);
    })
    .expect("open New Folder dialog from + dropdown");

    cx.wait_for(window, Duration::from_secs(2), |window, cx| {
        window.has_active_dialog(cx)
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("confirm-create-folder").is_some());
        window.input("Auth", cx);
        window.render_frame(cx);
        window.click("confirm-create-folder", cx);
        window.render_frame(cx);
    })
    .expect("submit Auth folder name");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.active_collection_folder_count() == 1
        }
    })
    .await;

    let folder_id = store
        .read_with(cx, |store, _| {
            store
                .session()
                .and_then(|s| s.folder_items().next().map(|f| f.id))
        })
        .expect("created folder id");

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(folder_row_id(folder_id), cx);
        window.render_frame(cx);
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("f2", cx);
        window.render_frame(cx);
    })
    .expect("press F2 on selected folder");

    cx.wait_for(window, Duration::from_secs(2), |window, cx| {
        window.has_active_dialog(cx)
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("confirm-rename-folder").is_some());
        window.press("ctrl-a", cx);
        window.input("Authentication", cx);
        window.render_frame(cx);
        window.click("confirm-rename-folder", cx);
        window.render_frame(cx);
    })
    .expect("confirm folder rename");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.folder_name(folder_id) == Some("Authentication")
        }
    })
    .await;

    let collection_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("active collection id");
    let reopened = CollectionStore::open(&db_path).expect("reopen sqlite");
    let persisted_folders = reopened.list_folders(collection_id).expect("list folders");
    assert_eq!(
        persisted_folders
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        ["Authentication"]
    );
}

#[gpui_kit::test]
async fn duplicating_folder_via_ctrl_d_copies_lazy_unloaded_requests_to_sqlite(
    cx: &mut TestAppContext,
) {
    let collection = CollectionSummary::new("DuplicateFolder");
    let first_folder = FolderSummary::new(collection.id, "Active", 0);
    let auth = FolderSummary::new(collection.id, "Authentication", 1);
    let active_req = CollectionRequest::new(collection.id, "Health", 0, Request::default())
        .with_folder(Some(first_folder.id));
    let token = CollectionRequest::new(
        collection.id,
        "Get Token",
        0,
        Request {
            method: Method::POST,
            url: "https://auth.example.test/token".to_owned(),
            body: RequestBody::Json(r#"{"grant":"client"}"#.to_owned()),
            ..Request::default()
        },
    )
    .with_folder(Some(auth.id));
    let (auth_id, active_id, child_id) = (auth.id, active_req.summary.id, token.summary.id);

    let (_dir, db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_folders: &[first_folder, auth],
                changed_requests: &[active_req, token],
                ..CollectionWrite::default()
            },
        )
        .expect("seed duplicate folder collection");
        disk.mark_collection_opened(collection.id)
            .expect("mark DuplicateFolder opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_request_id() == Some(active_id) && !s.is_collection_busy()
        }
    })
    .await;

    store.read_with(cx, |store, _| {
        let session = store.session().unwrap();
        let (_, loaded) = &session.folder_request_sources(auth_id)[0];
        assert!(loaded.is_none(), "inactive saved child should start lazy");
    });

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(folder_row_id(auth_id), cx);
        window.render_frame(cx);
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("ctrl-d", cx);
        window.render_frame(cx);
    })
    .expect("duplicate folder via Ctrl+D");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.active_collection_folder_count() == 3
                && s.active_collection_request_count() == 3
        }
    })
    .await;

    let reopened = CollectionStore::open(&db_path).expect("reopen sqlite");
    let persisted_folders = reopened.list_folders(collection.id).expect("list folders");
    assert_eq!(
        persisted_folders
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        ["Active", "Authentication", "Authentication copy"]
    );
    let copy_folder_id = persisted_folders[2].id;
    let copied_child = reopened
        .list_requests(collection.id)
        .expect("list requests")
        .into_iter()
        .find(|req| req.folder_id == Some(copy_folder_id))
        .expect("duplicated child persisted inside copy folder");
    assert_ne!(copied_child.id, child_id);
    assert_eq!(copied_child.name, "Get Token");
    let loaded_copy = reopened
        .load_request(copied_child.id)
        .expect("load duplicated child");
    assert_eq!(loaded_copy.request.url, "https://auth.example.test/token");
    assert_eq!(
        loaded_copy.request.body,
        RequestBody::Json(r#"{"grant":"client"}"#.to_owned())
    );
}

#[gpui_kit::test]
async fn folder_requests_expand_collapse_individually_and_via_more_menu(cx: &mut TestAppContext) {
    let collection = CollectionSummary::new("Tree");
    let auth = FolderSummary::new(collection.id, "Auth", 0);
    let users = FolderSummary::new(collection.id, "Users", 1);
    let auth_req = CollectionRequest::new(collection.id, "Login", 0, Request::default())
        .with_folder(Some(auth.id));
    let users_req = CollectionRequest::new(collection.id, "List Users", 0, Request::default())
        .with_folder(Some(users.id));
    let root_req = CollectionRequest::new(collection.id, "Health", 0, Request::default());
    let (auth_id, users_id) = (auth.id, users.id);
    let (auth_req_id, users_req_id, root_req_id) = (
        auth_req.summary.id,
        users_req.summary.id,
        root_req.summary.id,
    );

    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_folders: &[auth, users],
                changed_summaries: &[
                    auth_req.summary.clone(),
                    users_req.summary.clone(),
                    root_req.summary.clone(),
                ],
                changed_requests: &[auth_req, users_req, root_req],
                ..CollectionWrite::default()
            },
        )
        .expect("seed tree collection");
        disk.mark_collection_opened(collection.id)
            .expect("mark Tree opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Tree")
                && s.active_request_id() == Some(auth_req_id)
                && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        // Auth auto-expanded because active request is inside it; Users starts collapsed.
        assert!(window.try_find(folder_row_id(auth_id)).is_some());
        assert!(window.try_find(request_row_id(auth_req_id)).is_some());
        assert!(window.try_find(folder_row_id(users_id)).is_some());
        assert!(window.try_find(request_row_id(users_req_id)).is_none());
        assert!(window.try_find(request_row_id(root_req_id)).is_some());

        // Click Users folder row to expand it.
        window.click(folder_row_id(users_id), cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(users_req_id)).is_some());

        // Left arrow collapses, Right arrow expands, Enter toggles collapsed.
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("left", cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(users_req_id)).is_none());

        window.press("right", cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(users_req_id)).is_some());

        window.press("enter", cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(users_req_id)).is_none());

        // Expand All Folders via the `⋮` three-dot menu.
        window.click("sidebar-more-button", cx);
        window.render_frame(cx);
        window.within("popup-menu").click(0usize, cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(auth_req_id)).is_some());
        assert!(window.try_find(request_row_id(users_req_id)).is_some());
    })
    .expect("verify folder click, keyboard, and expand-all");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        // Collapse All Folders via the `⋮` three-dot menu.
        window.click("sidebar-more-button", cx);
        window.render_frame(cx);
        window.within("popup-menu").click(1usize, cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(auth_req_id)).is_none());
        assert!(window.try_find(request_row_id(users_req_id)).is_none());
        assert!(window.try_find(request_row_id(root_req_id)).is_some());
    })
    .expect("verify collapse-all");
}

#[gpui_kit::test]
async fn drag_and_drop_moves_requests_into_between_and_out_of_folders(cx: &mut TestAppContext) {
    let collection = CollectionSummary::new("DnD");
    let auth = FolderSummary::new(collection.id, "Auth", 0);
    let billing = FolderSummary::new(collection.id, "Billing", 1);
    let health = CollectionRequest::new(collection.id, "Health", 0, Request::default());
    let (auth_id, billing_id, health_id) = (auth.id, billing.id, health.summary.id);

    let (_dir, db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_folders: &[auth, billing],
                changed_summaries: std::slice::from_ref(&health.summary),
                changed_requests: std::slice::from_ref(&health),
                ..CollectionWrite::default()
            },
        )
        .expect("seed DnD collection");
        disk.mark_collection_opened(collection.id)
            .expect("mark DnD opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("DnD")
                && s.active_request_id() == Some(health_id)
                && !s.is_collection_busy()
        }
    })
    .await;

    // 1. Drag root request onto Auth folder -> moves inside, auto-expands, persists.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.drag_to(request_row_id(health_id), folder_row_id(auth_id), cx);
        window.render_frame(cx);
    })
    .expect("drag Health onto Auth folder");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.folder_request_count(auth_id) == 1
        }
    })
    .await;

    {
        let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
        assert_eq!(
            disk.load_request(health_id).unwrap().summary.folder_id,
            Some(auth_id)
        );
    }

    // 2. Drag from Auth folder onto Billing folder -> moves between folders.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(request_row_id(health_id)).is_some(),
            "Auth folder should auto-expand after drop"
        );
        window.drag_to(request_row_id(health_id), folder_row_id(billing_id), cx);
        window.render_frame(cx);
    })
    .expect("drag Health from Auth onto Billing folder");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.folder_request_count(billing_id) == 1
        }
    })
    .await;

    // 3. Drag from Billing folder back to collection root via top sidebar toolbar.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.drag_to(request_row_id(health_id), "sidebar-search", cx);
        window.render_frame(cx);
    })
    .expect("drag Health from Billing back to root toolbar");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy() && !s.is_dirty() && s.folder_request_count(billing_id) == 0
        }
    })
    .await;

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(
        disk.load_request(health_id).unwrap().summary.folder_id,
        None
    );
}

#[gpui_kit::test]
async fn cascade_deleting_non_empty_folder_removes_children_and_falls_back_to_root(
    cx: &mut TestAppContext,
) {
    let collection = CollectionSummary::new("DeleteFolder");
    let auth = FolderSummary::new(collection.id, "Auth", 0);
    let login = CollectionRequest::new(collection.id, "Login", 0, Request::default())
        .with_folder(Some(auth.id));
    let refresh = CollectionRequest::new(collection.id, "Refresh", 1, Request::default())
        .with_folder(Some(auth.id));
    let health = CollectionRequest::new(collection.id, "Health", 0, Request::default());
    let (auth_id, login_id, health_id) = (auth.id, login.summary.id, health.summary.id);

    let (_dir, db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_folders: std::slice::from_ref(&auth),
                changed_summaries: &[
                    login.summary.clone(),
                    refresh.summary.clone(),
                    health.summary.clone(),
                ],
                changed_requests: &[login, refresh, health],
                ..CollectionWrite::default()
            },
        )
        .expect("seed delete folder collection");
        disk.mark_collection_opened(collection.id)
            .expect("mark DeleteFolder opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_request_id() == Some(login_id) && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(folder_row_id(auth_id), cx);
        window.render_frame(cx);
        sidebar.update(cx, |s, cx| s.focus_tree(window, cx));
        window.render_frame(cx);
        window.press("delete", cx);
    })
    .expect("press Delete on selected folder");

    cx.wait_for(window, Duration::from_secs(2), |window, cx| {
        window.has_active_dialog(cx)
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_dialog(cx));
        window.click("ok", cx);
        window.render_frame(cx);
    })
    .expect("confirm cascade folder deletion");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            !s.is_collection_busy()
                && !s.is_dirty()
                && s.active_collection_folder_count() == 0
                && s.active_collection_request_count() == 1
                && s.active_request_id() == Some(health_id)
        }
    })
    .await;

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite");
    assert_eq!(
        disk.list_folders(collection.id).unwrap(),
        Vec::<FolderSummary>::new()
    );
    let remaining = disk.list_requests(collection.id).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, health_id);
}

#[gpui_kit::test]
async fn sidebar_search_auto_expands_matching_folders_and_restores_collapse_state(
    cx: &mut TestAppContext,
) {
    let collection = CollectionSummary::new("SearchFolders");
    let auth = FolderSummary::new(collection.id, "Auth", 0);
    let billing = FolderSummary::new(collection.id, "Billing", 1);
    let token = CollectionRequest::new(collection.id, "OAuth Token", 0, Request::default())
        .with_folder(Some(auth.id));
    let invoice = CollectionRequest::new(collection.id, "Create Invoice", 0, Request::default())
        .with_folder(Some(billing.id));
    let health = CollectionRequest::new(collection.id, "Health", 0, Request::default());
    let (auth_id, billing_id) = (auth.id, billing.id);
    let (token_id, invoice_id, health_id) =
        (token.summary.id, invoice.summary.id, health.summary.id);

    let (_dir, _db_path, window, workspace) = open_test_workspace_with_seed(cx, |disk| {
        disk.save_collection(
            &collection,
            CollectionWrite {
                changed_folders: &[auth, billing],
                changed_summaries: &[
                    token.summary.clone(),
                    invoice.summary.clone(),
                    health.summary.clone(),
                ],
                changed_requests: &[token, invoice, health],
                ..CollectionWrite::default()
            },
        )
        .expect("seed search folders");
        disk.mark_collection_opened(collection.id)
            .expect("mark SearchFolders opened");
    });

    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let sidebar = workspace.read_with(cx, |view, _| view.sidebar().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("SearchFolders") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        // Collapse all folders first.
        window.click("sidebar-more-button", cx);
        window.render_frame(cx);
        window.within("popup-menu").click(1usize, cx);
        window.render_frame(cx);
        assert!(window.try_find(request_row_id(token_id)).is_none());
        assert!(window.try_find(request_row_id(invoice_id)).is_none());

        // Search by child request name -> parent Billing folder auto-expands.
        let search = sidebar.read(cx).search_input().clone();
        search.read(cx).focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("invoice", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("search for invoice");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(folder_row_id(billing_id)).is_some());
        assert!(window.try_find(request_row_id(invoice_id)).is_some());
        assert!(window.try_find(folder_row_id(auth_id)).is_none());
        assert!(window.try_find(request_row_id(health_id)).is_none());

        // Search by folder name -> Auth folder auto-expands showing its children.
        window.press("ctrl-a", cx);
        window.input("auth", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("search for auth folder");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(folder_row_id(auth_id)).is_some());
        assert!(window.try_find(request_row_id(token_id)).is_some());
        assert!(window.try_find(folder_row_id(billing_id)).is_none());

        // Clear search -> original collapsed state is restored.
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .expect("clear folder search");
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(folder_row_id(auth_id)).is_some());
        assert!(window.try_find(folder_row_id(billing_id)).is_some());
        assert!(window.try_find(request_row_id(token_id)).is_none());
        assert!(window.try_find(request_row_id(invoice_id)).is_none());
        assert!(window.try_find(request_row_id(health_id)).is_some());
    })
    .expect("verify folder search auto-expand and collapse restoration");
}

#[gpui_kit::test]
async fn import_dialog_preview_shows_folder_count_for_postman_and_renders_folder(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let postman_json = format!(
        r#"{{
            "info": {{"name": "Postman Folded", "schema": "{}"}},
            "item": [
                {{"name": "Users", "item": [
                    {{"name": "List Users", "request": {{"method": "GET", "url": "https://api.example.test/users"}}}}
                ]}},
                {{"name": "Ping", "request": {{"method": "GET", "url": "https://api.example.test/ping"}}}}
            ]
        }}"#,
        pakpos::config::POSTMAN_COLLECTION_SCHEMA
    );
    let dialog = cx
        .update_window(window, |_, window, cx| {
            let dialog = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            dialog.update(cx, |view, cx| {
                view.select_tab(ImportSourceTab::Paste, window, cx);
                view.paste_input().update(cx, |input, cx| {
                    input.set_value(postman_json, window, cx);
                });
                view.inspect_pasted_now(window, cx);
            });
            dialog
        })
        .expect("open import dialog for Postman");

    cx.wait_for(window, Duration::from_secs(5), {
        let dialog = dialog.clone();
        move |_, cx| dialog.read(cx).parsed_spec().is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        let preview = dialog.read(cx).parsed_spec().unwrap().preview();
        assert_eq!(preview.folder_count, 1);
        assert_eq!(preview.request_count, 2);
        window.render_frame(cx);
        window.click("confirm-import-collection", cx);
        window.render_frame(cx);
    })
    .expect("confirm Postman folder import");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Postman Folded")
                && s.active_collection_folder_count() == 1
                && !s.is_collection_busy()
        }
    })
    .await;

    let postman_folder_id = store
        .read_with(cx, |store, _| {
            store
                .session()
                .and_then(|s| s.folder_items().next().map(|f| f.id))
        })
        .expect("imported Postman folder id");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(folder_row_id(postman_folder_id)).is_some());
    })
    .expect("verify imported Postman folder rendered");
}

#[gpui_kit::test]
async fn import_dialog_preview_shows_folder_count_for_openapi_and_renders_folders(
    cx: &mut TestAppContext,
) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let openapi_yaml = r"
openapi: 3.1.0
info:
  title: Tagged OpenAPI
  version: 1.0.0
servers:
  - url: https://api.example.test
paths:
  /pets:
    get:
      tags: [Pets]
      summary: List Pets
  /orders:
    post:
      tags: [Orders]
      summary: Create Order
";
    let dialog = cx
        .update_window(window, |_, window, cx| {
            let dialog = workspace.update(cx, |_, cx| {
                WorkspaceView::open_import_collection_dialog_for_test(window, cx)
            });
            dialog.update(cx, |view, cx| {
                view.select_tab(ImportSourceTab::Paste, window, cx);
                view.paste_input().update(cx, |input, cx| {
                    input.set_value(openapi_yaml, window, cx);
                });
                view.inspect_pasted_now(window, cx);
            });
            dialog
        })
        .expect("open import dialog for OpenAPI");

    cx.wait_for(window, Duration::from_secs(5), {
        let dialog = dialog.clone();
        move |_, cx| dialog.read(cx).parsed_spec().is_some()
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        let preview = dialog.read(cx).parsed_spec().unwrap().preview();
        assert_eq!(preview.folder_count, 2);
        assert_eq!(preview.request_count, 2);
        window.render_frame(cx);
        window.click("confirm-import-collection", cx);
        window.render_frame(cx);
    })
    .expect("confirm OpenAPI folder import");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Tagged OpenAPI")
                && s.active_collection_folder_count() == 2
                && !s.is_collection_busy()
        }
    })
    .await;

    let openapi_folder_ids: Vec<Uuid> = store.read_with(cx, |store, _| {
        store
            .session()
            .map_or_default(|s| s.folder_items().map(|f| f.id).collect())
    });
    assert_eq!(openapi_folder_ids.len(), 2);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for folder_id in openapi_folder_ids {
            assert!(window.try_find(folder_row_id(folder_id)).is_some());
        }
    })
    .expect("verify imported OpenAPI tag folders rendered");
}

#[gpui_kit::test]
async fn startup_focuses_workspace_root_instead_of_url_input(cx: &mut TestAppContext) {
    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            workspace.read(cx).focus_handle(cx).is_focused(window),
            "startup should focus the workspace root so shortcuts work immediately"
        );
        assert!(
            !request_pane
                .read(cx)
                .url_input()
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
            "startup should not auto-focus the URL input"
        );
    })
    .expect("verify initial startup focus");
}

#[gpui_kit::test]
async fn tab_switch_persists_param_edits_without_disabling_send(cx: &mut TestAppContext) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    let autosave_count = Rc::new(RefCell::new(0usize));

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    wait_idle(cx, window, &store).await;
    let request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request");

    let (first_param_id, param_value) = cx
        .update_window(window, |_, window, cx| {
            let url_input = request_pane.read(cx).url_input().clone();
            url_input.update(cx, |input, cx| {
                input.set_value("https://tab-switch.test/items", window, cx);
            });
            let first_param_id = request_pane
                .read(cx)
                .first_param_row_id()
                .expect("initial param row");
            let (param_name, param_value) = request_pane
                .read(cx)
                .first_param_inputs()
                .expect("initial param inputs");
            param_name.focus_handle(cx).focus(window, cx);
            window.render_frame(cx);
            (first_param_id, param_value)
        })
        .expect("focus initial param input");
    wait_idle(cx, window, &store).await;

    cx.update(|cx| {
        let autosave_count = Rc::clone(&autosave_count);
        cx.subscribe(&request_pane, move |_, event: &RequestPaneEvent, _| {
            if matches!(event, RequestPaneEvent::AutosaveRequested) {
                *autosave_count.borrow_mut() += 1;
            }
        })
        .detach();
    });

    cx.update_window(window, |_, window, cx| {
        window.input("env", cx);
        param_value.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("staging", cx);
        window.render_frame(cx);
        window.click(("param-enabled", first_param_id), cx);
        window.render_frame(cx);
        assert_ne!(window.find("send-request").disabled(), Some(true));
    })
    .expect("edit param and toggle checkbox");
    cx.run_until_parked();
    assert_eq!(*autosave_count.borrow(), 0);

    cx.update_window(window, |_, window, cx| {
        window.within("request-tabs").click(1usize, cx);
        window.render_frame(cx);
        assert_ne!(window.find("send-request").disabled(), Some(true));
    })
    .expect("switch to Headers tab");
    assert_eq!(*autosave_count.borrow(), 1);
    wait_idle(cx, window, &store).await;

    let saved_after_tab = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .load_request(request_id)
        .expect("load request after tab switch")
        .request;
    assert_eq!(
        saved_after_tab.params,
        vec![KeyValue {
            enabled: false,
            name: "env".to_owned(),
            value: "staging".to_owned(),
        }]
    );
}

#[gpui_kit::test]
async fn copy_as_curl_exports_and_persists_header_edits_without_disabling_send(
    cx: &mut TestAppContext,
) {
    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());
    let clipboard_events: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    wait_idle(cx, window, &store).await;
    let request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("active request");

    cx.update(|cx| {
        let clipboard_events = Rc::clone(&clipboard_events);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::CopyToClipboard { text, .. } = event {
                clipboard_events.borrow_mut().push(text.clone());
            }
        })
        .detach();
    });

    cx.update_window(window, |_, window, cx| {
        let url_input = request_pane.read(cx).url_input().clone();
        url_input.update(cx, |input, cx| {
            input.set_value("https://copy-curl.test/items", window, cx);
        });
        request_pane.update(cx, RequestPaneView::show_headers_tab);
        window.render_frame(cx);

        let (header_name, header_value) = request_pane
            .read(cx)
            .first_header_inputs()
            .expect("initial header inputs");
        header_name.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("X-Api-Key", cx);
        header_value.focus_handle(cx).focus(window, cx);
        window.render_frame(cx);
        window.input("secret", cx);
        window.render_frame(cx);

        request_pane.update(cx, |_, cx| cx.emit(RequestPaneEvent::CopyCurl));
        window.render_frame(cx);
        assert_ne!(window.find("send-request").disabled(), Some(true));
    })
    .expect("edit header and copy as cURL");
    wait_idle(cx, window, &store).await;

    assert!(
        clipboard_events
            .borrow()
            .iter()
            .any(|cmd| cmd.contains("X-Api-Key: secret")),
        "expected copied cURL to include edited header, got {:?}",
        clipboard_events.borrow()
    );
    let saved_after_copy = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .load_request(request_id)
        .expect("load request after Copy as cURL")
        .request;
    assert_eq!(
        saved_after_copy.headers,
        vec![KeyValue::enabled("X-Api-Key", "secret")]
    );
}

#[gpui_kit::test]
async fn collection_variables_sheet_persists_and_scopes_per_collection(cx: &mut TestAppContext) {
    use pakpos::variables::CollectionVariable;

    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let personal_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("personal collection id");

    // Open the right-hand Variables Sheet via the header button.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("collection-variables-button", cx);
    })
    .expect("click collection variables button");
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.has_active_sheet(cx));
    })
    .expect("verify variables sheet opened");

    // Update variables directly and confirm autosave persists them.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.update_variables(
                vec![
                    CollectionVariable::enabled("host", "api.personal.test"),
                    CollectionVariable::secret("token", "personal-secret"),
                ],
                cx,
            );
        });
    });
    wait_idle(cx, window, &store).await;

    assert_eq!(
        CollectionStore::open(&db_path)
            .expect("reopen sqlite")
            .list_variables(personal_id)
            .expect("list personal variables"),
        vec![
            CollectionVariable::enabled("host", "api.personal.test"),
            CollectionVariable::secret("token", "personal-secret"),
        ]
    );

    // Create and switch to a second collection; variables must be strictly scoped.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.create_collection("Work", cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Work") && !s.is_collection_busy()
        }
    })
    .await;
    assert!(store.read_with(cx, |s, _| s.active_variables().is_empty()));

    // Switch back to Personal and verify variables reload.
    let personal_summary = store
        .read_with(cx, |s, _| {
            s.collections()
                .iter()
                .find(|c| c.id == personal_id)
                .cloned()
        })
        .expect("personal summary");
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.load_collection(personal_summary, cx);
        });
    });
    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_id() == Some(personal_id) && !s.is_collection_busy()
        }
    })
    .await;
    assert_eq!(store.read_with(cx, |s, _| s.active_variable_count()), 2);
}

#[gpui_kit::test]
async fn request_editor_shows_tokens_preview_popover_and_hover_card_edits_variables(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{Bounds, point, px, size};
    use pakpos::variables::CollectionVariable;

    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    let collection_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("collection id");

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.update_variables(
                vec![CollectionVariable::enabled("host", "api.example.test")],
                cx,
            );
            store.add_request(None, cx);
        });
    });
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| {
            pane.apply_request(
                &Request {
                    method: Method::GET,
                    url: "https://{{host}}/{{missing}}".to_owned(),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::None,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);

        // Raw value() keeps placeholders intact while inline tokens are installed.
        let url_input = request_pane.read(cx).url_input().clone();
        assert_eq!(
            url_input.read(cx).value().as_ref(),
            "https://{{host}}/{{missing}}"
        );
        assert_eq!(url_input.read(cx).tokens().len(), 2);

        // Resolved URL preview output and tab-bar variable popover trigger exist.
        let active_req = request_pane.read(cx).collect_request(cx);
        let active_vars = store.read(cx).active_variables();
        assert_eq!(
            pakpos::variables::preview_resolved_url(&active_req, active_vars).as_deref(),
            Some("https://api.example.test/{{missing}}")
        );
        assert!(window.try_find("request-variables-summary").is_some());

        // Open hover card for the undefined `missing` variable, type a value, and click Add variable.
        let hover_card = request_pane.read(cx).hover_card().clone();
        hover_card.update(cx, |card, cx| {
            card.open_immediately(
                crate::views::variable_editor::HoverTarget {
                    name: "missing".to_owned(),
                    anchor: Bounds::new(point(px(120.), px(80.)), size(px(60.), px(20.))),
                    origin: crate::views::variable_editor::HoverOrigin::Input(
                        url_input.downgrade(),
                    ),
                },
                window,
                cx,
            );
            card.value_input().update(cx, |input, cx| {
                input.set_value("orders", window, cx);
            });
        });
        window.render_frame(cx);
        window.click("variable-hover-add", cx);
        window.render_frame(cx);
    })
    .expect("verify tokens, preview, popover, and hover card add");
    wait_idle(cx, window, &store).await;

    let saved = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .list_variables(collection_id)
        .expect("list vars");
    assert!(
        saved
            .iter()
            .any(|v| v.name == "missing" && v.value == "orders" && v.enabled),
        "expected hover card Add variable to persist `missing=orders`, got {saved:?}"
    );
}

#[gpui_kit::test]
async fn send_resolves_collection_variables_on_wire_while_preserving_raw_templates(
    cx: &mut TestAppContext,
) {
    use pakpos::variables::CollectionVariable;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback server");
    let addr = listener.local_addr().expect("local addr");
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).expect("read request");
        let _ = tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
        let body = r#"{"ok":true}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });

    let (_dir, db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let request_pane = workspace.read_with(cx, |view, _| view.request_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.update_variables(
                vec![
                    CollectionVariable::enabled("host", addr.to_string()),
                    CollectionVariable::secret("token", "wire-secret"),
                    CollectionVariable::enabled("tag", "beta"),
                    CollectionVariable::enabled("count", "9"),
                ],
                cx,
            );
            store.add_request(None, cx);
        });
    });
    wait_idle(cx, window, &store).await;
    let request_id = store
        .read_with(cx, |store, _| store.active_request_id())
        .expect("request id");

    let raw_request = Request {
        method: Method::POST,
        url: "http://{{host}}/items".to_owned(),
        params: vec![KeyValue::enabled("tag", "{{tag}}")],
        headers: vec![KeyValue::enabled("Authorization", "Bearer {{token}}")],
        body: RequestBody::Json(r#"{"count":{{count}}}"#.to_owned()),
    };
    cx.update_window(window, |_, window, cx| {
        request_pane.update(cx, |pane, cx| pane.apply_request(&raw_request, window, cx));
        let captured = request_pane.read(cx).collect_request(cx);
        store.update(cx, |store, cx| store.send_request(captured, cx));
    })
    .expect("send request with variables");

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| store.read(cx).active_response().is_some()
    })
    .await;
    wait_idle(cx, window, &store).await;

    let captured_wire = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("wire payload");
    server.join().expect("server join");
    assert!(captured_wire.contains("POST /items?tag=beta HTTP/1.1"));
    assert!(
        captured_wire
            .to_ascii_lowercase()
            .contains("authorization: bearer wire-secret")
    );
    assert!(captured_wire.contains(r#"{"count":9}"#));

    // Stored request and editor remain untouched with raw `{{...}}` templates.
    let saved = CollectionStore::open(&db_path)
        .expect("reopen sqlite")
        .load_request(request_id)
        .expect("load request")
        .request;
    assert_eq!(saved.url, "http://{{host}}/items");
    assert_eq!(saved.headers[0].value, "Bearer {{token}}");
    assert_eq!(
        saved.body,
        RequestBody::Json(r#"{"count":{{count}}}"#.to_owned())
    );
}

#[gpui_kit::test]
async fn export_dialog_shows_include_secrets_checkbox_only_when_secrets_exist(
    cx: &mut TestAppContext,
) {
    use pakpos::variables::CollectionVariable;

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        let _dialog = workspace
            .update(cx, |view, cx| {
                view.open_export_collection_dialog_for_test(window, cx)
            })
            .expect("open export dialog");
        window.render_frame(cx);
        assert!(window.try_find("export-include-secrets").is_none());
        window.close_dialog(cx);
    })
    .expect("no secret checkbox when no secrets");

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.update_variables(vec![CollectionVariable::secret("token", "s3cr3t")], cx);
        });
    });
    wait_idle(cx, window, &store).await;

    cx.update_window(window, |_, window, cx| {
        let dialog = workspace
            .update(cx, |view, cx| {
                view.open_export_collection_dialog_for_test(window, cx)
            })
            .expect("open export dialog with secrets");
        window.render_frame(cx);
        assert!(window.try_find("export-include-secrets").is_some());
        assert!(!dialog.read(cx).include_secrets());
        window.close_dialog(cx);
    })
    .expect("secret checkbox visible when secret variables exist");
}

#[gpui_kit::test]
fn response_status_color_maps_http_classes_to_theme_tokens(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let theme = cx.theme();
        let expected_muted = theme.muted_foreground;
        let expected_success = theme.success;
        let expected_warning = theme.warning;
        let expected_danger = theme.danger;

        for code in [0, 100, 101, 199, 600, 999] {
            assert_eq!(
                response_status_color(code, cx),
                expected_muted,
                "status {code} should use muted_foreground"
            );
        }
        for code in [200, 204, 299] {
            assert_eq!(
                response_status_color(code, cx),
                expected_success,
                "status {code} should use success"
            );
        }
        for code in [300, 301, 304, 399] {
            assert_eq!(
                response_status_color(code, cx),
                expected_warning,
                "status {code} should use warning"
            );
        }
        for code in [400, 404, 499, 500, 503, 599] {
            assert_eq!(
                response_status_color(code, cx),
                expected_danger,
                "status {code} should use danger"
            );
        }
    });
}

#[gpui_kit::test]
async fn response_pane_colors_status_for_2xx_3xx_4xx_and_5xx(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind status test server");
    let addr = listener.local_addr().expect("status test server addr");
    let server = thread::spawn(move || {
        let responses = [
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing",
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
        ];
        for raw_response in responses {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut buffer = [0_u8; 4096];
            let _ = stream.read(&mut buffer).expect("read request");
            stream
                .write_all(raw_response.as_bytes())
                .expect("write response");
            stream.flush().expect("flush response");
        }
    });

    let (_dir, _db_path, window, workspace) = open_test_workspace(cx);
    let store = workspace.read_with(cx, |view, _| view.store().clone());
    let response_pane = workspace.read_with(cx, |view, _| view.response_pane().clone());

    cx.wait_for(window, Duration::from_secs(5), {
        let store = store.clone();
        move |_, cx| {
            let s = store.read(cx);
            s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
        }
    })
    .await;

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("response-summary").is_none());
        assert!(window.try_find("response-status").is_none());
        assert!(response_pane.read(cx).status_color(cx).is_none());
    })
    .expect("no status badge before first request");

    let cases = [
        (200_u16, "200 OK"),
        (304_u16, "304 Not Modified"),
        (404_u16, "404 Not Found"),
        (500_u16, "500 Internal Server Error"),
    ];

    for (expected_status, expected_label) in cases {
        let request = Request {
            method: Method::GET,
            url: format!("http://{addr}/status/{expected_status}"),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::None,
        };
        cx.update(|cx| {
            store.update(cx, |store, cx| store.send_request(request, cx));
        });

        wait_for_real(cx, window, Duration::from_secs(5), {
            let store = store.clone();
            move |_, cx| {
                let s = store.read(cx);
                !s.is_request_running()
                    && s.active_response()
                        .is_some_and(|r| r.status == expected_status)
            }
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("response-summary").is_some());
            assert!(window.try_find("response-status").is_some());
            let theme = cx.theme();
            let expected_color = match expected_status {
                200..=299 => theme.success,
                300..=399 => theme.warning,
                400..=599 => theme.danger,
                _ => theme.muted_foreground,
            };
            let pane = response_pane.read(cx);
            assert_eq!(pane.status_color(cx), Some(expected_color));
            assert!(
                pane.metadata()
                    .is_some_and(|summary| summary.contains(expected_label))
            );
        })
        .expect("verify status color and summary");
    }

    server.join().expect("status test server exited cleanly");
}
