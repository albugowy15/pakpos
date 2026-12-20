use std::{
    cell::RefCell,
    fs,
    io::{Read as _, Write as _},
    net::TcpListener,
    os::unix::fs::PermissionsExt as _,
    rc::Rc,
    thread,
    time::Duration,
};

use gpui_kit::{
    AppContext as _, Focusable as _, TestAppContext,
    component::WindowExt as _,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    interchange::{ExportFormat, TextEncoding},
    models::{KeyValue, Method, Request, RequestBody},
    storage::CollectionStore,
};
use uuid::Uuid;

use super::{open_test_workspace, wait_for_real, wait_idle};
use crate::app::{
    store::{ExportCollectionRequest, ImportCollectionRequest, PendingTransition, WorkspaceEvent},
    views::{
        WorkspaceView,
        dialogs::import::ImportSourceTab,
        request::{RequestPaneEvent, RequestPaneView},
        sidebar::folder_row_id,
    },
};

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
        window
            .within("export-format-group")
            .click("export-format-openapi-31", cx);
        window.render_frame(cx);
        assert_eq!(dialog_view.read(cx).format(), ExportFormat::OpenApi31);
        assert_eq!(
            window
                .within("export-format-group")
                .find("export-format-openapi-31")
                .checked(),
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
        window
            .within("export-format-group")
            .click("export-format-openapi-30", cx);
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
        window
            .within("export-format-group")
            .click("export-format-postman-v21", cx);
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
