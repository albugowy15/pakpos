use std::time::Duration;

use gpui_kit::{
    AppContext as _, TestAppContext,
    component::WindowExt as _,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    models::{KeyValue, Method, Request, RequestBody},
    storage::CollectionStore,
};

use super::{open_test_workspace, wait_idle};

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
                crate::app::views::editor::variables::HoverTarget {
                    name: "missing".to_owned(),
                    anchor: Bounds::new(point(px(120.), px(80.)), size(px(60.), px(20.))),
                    origin: crate::app::views::editor::variables::HoverOrigin::Input(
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
