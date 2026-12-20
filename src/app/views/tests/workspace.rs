use std::{
    cell::RefCell,
    io::{Read as _, Write as _},
    net::TcpListener,
    rc::Rc,
    sync::mpsc,
    thread,
    time::Duration,
};

use gpui_kit::{
    AppContext as _, Focusable as _, TestAppContext,
    component::{Theme, WindowExt as _},
    px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    collections::{CollectionRequest, CollectionSummary, RequestSummary},
    models::{KeyValue, Method, Request, RequestBody},
    storage::{CollectionStore, CollectionWrite},
};

use super::{open_test_workspace, open_test_workspace_with_seed, wait_for_real, wait_idle};
use crate::app::{
    store::{PendingTransition, WorkspaceEvent},
    views::{NewCollection, NewRequest},
};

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
