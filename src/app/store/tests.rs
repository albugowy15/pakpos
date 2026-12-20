use std::{cell::RefCell, fs, rc::Rc};

use gpui_kit::{AppContext as _, Entity, TestAppContext};
use pakpos::{collections::CollectionSummary, models::KeyValue};

use super::{transfer::import_collection_into_store, *};
use crate::app::TestTempDir;

#[test]
fn malformed_spec_import_preserves_existing_storage() {
    let mut store = CollectionStore::open_in_memory().unwrap();
    let existing = CollectionSummary::new("Existing");
    store
        .save_collection(&existing, CollectionWrite::default())
        .unwrap();
    let before = store.list_collections().unwrap();

    let bad_postman =
        std::env::temp_dir().join(format!("pakpos-invalid-postman-{}.json", Uuid::new_v4()));
    fs::write(
        &bad_postman,
        r#"{"info":{"name":"Invalid","schema":"v2.0"},"item":[]}"#,
    )
    .unwrap();
    let result = import_collection_into_store(
        ImportCollectionRequest::File(bad_postman.clone()),
        &mut store,
    );
    fs::remove_file(bad_postman).unwrap();
    assert!(result.is_err());

    let bad_openapi =
        std::env::temp_dir().join(format!("pakpos-invalid-openapi-{}.yaml", Uuid::new_v4()));
    fs::write(&bad_openapi, "openapi: 9.9.9\ninfo:\n  title: Bad\n").unwrap();
    let result = import_collection_into_store(
        ImportCollectionRequest::File(bad_openapi.clone()),
        &mut store,
    );
    fs::remove_file(bad_openapi).unwrap();
    assert!(result.is_err());

    assert_eq!(store.list_collections().unwrap(), before);
}

#[gpui_kit::test]
fn refresh_collections_failure_emits_error_toast(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let dir = TestTempDir::new("pakpos-store-refresh-err");
    // Passing a directory path forces SQLite open to fail cleanly.
    let target = StoreTarget::Path(dir.path().to_path_buf());
    let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));

    let store = cx.update(|cx| {
        let store = cx.new(|_| WorkspaceStore::new(target));
        let toasts = Rc::clone(&toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast { message, is_error } = event {
                toasts.borrow_mut().push((message.to_string(), *is_error));
            }
        })
        .detach();
        store.update(cx, WorkspaceStore::refresh_collections);
        store
    });

    cx.run_until_parked();

    assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
    let recorded = toasts.borrow();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].1, "refresh failure should emit an error toast");
    assert!(
        !recorded[0].0.is_empty(),
        "error toast should include the storage failure details"
    );
}

#[gpui_kit::test]
fn busy_transition_emits_toast_and_autosave_succeeds_without_toasts(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    let dir = TestTempDir::new("pakpos-store-busy-autosave");
    let db_path = dir.path().join("pakpos.sqlite3");
    {
        let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
        db.save_collection(
            &CollectionSummary::new("Personal"),
            CollectionWrite::default(),
        )
        .expect("save seeded collection");
    }

    let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let store = cx.update(|cx| {
        let store = cx.new(|_| WorkspaceStore::new(StoreTarget::Path(db_path.clone())));
        let toasts = Rc::clone(&toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast { message, is_error } = event {
                toasts.borrow_mut().push((message.to_string(), *is_error));
            }
        })
        .detach();

        store.update(cx, |store, cx| {
            store.refresh_collections(cx);
            assert!(store.is_collection_busy());
            store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
        });
        store
    });

    assert_eq!(
        toasts.borrow().as_slice(),
        &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
    );

    cx.run_until_parked();
    assert_eq!(
        store.read_with(cx, |store, _| store
            .active_collection_name()
            .map(str::to_owned)),
        Some("Personal".to_owned())
    );

    toasts.borrow_mut().clear();
    cx.update(|cx| {
        store.update(cx, |store, cx| store.add_request(None, cx));
    });
    cx.run_until_parked();

    assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
    assert!(!store.read_with(cx, |store, _| store.is_dirty()));
    assert!(
        toasts.borrow().is_empty(),
        "adding and autosaving a request should not emit status toasts: {:?}",
        toasts.borrow()
    );

    let disk = CollectionStore::open(&db_path).expect("reopen sqlite db");
    let collection_id = store
        .read_with(cx, |store, _| store.active_collection_id())
        .expect("active collection id");
    assert_eq!(
        disk.list_requests(collection_id)
            .expect("list persisted requests")
            .len(),
        1
    );
}

struct SeededStore {
    _dir: TestTempDir,
    db_path: PathBuf,
    store: Entity<WorkspaceStore>,
    request_ids: Vec<Uuid>,
    toasts: Rc<RefCell<Vec<(String, bool)>>>,
}

fn open_seeded_store(cx: &mut TestAppContext, prefix: &str, request_names: &[&str]) -> SeededStore {
    cx.background_executor.allow_parking();
    let dir = TestTempDir::new(prefix);
    let db_path = dir.path().join("pakpos.sqlite3");
    let collection = CollectionSummary::new("Personal");
    let requests: Vec<CollectionRequest> = request_names
        .iter()
        .enumerate()
        .map(|(position, name)| {
            CollectionRequest::new(
                collection.id,
                *name,
                u32::try_from(position).expect("test index fits u32"),
                Request::default(),
            )
        })
        .collect();
    let summaries: Vec<RequestSummary> = requests.iter().map(|req| req.summary.clone()).collect();
    let request_ids: Vec<Uuid> = summaries.iter().map(|summary| summary.id).collect();
    {
        let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
        db.save_collection(
            &collection,
            CollectionWrite {
                changed_summaries: &summaries,
                changed_requests: &requests,
                ..CollectionWrite::default()
            },
        )
        .expect("save seeded collection");
    }

    let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let store = cx.update(|cx| {
        let store = cx.new(|_| WorkspaceStore::new(StoreTarget::Path(db_path.clone())));
        let toasts = Rc::clone(&toasts);
        cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
            if let WorkspaceEvent::Toast { message, is_error } = event {
                toasts.borrow_mut().push((message.to_string(), *is_error));
            }
        })
        .detach();
        store.update(cx, WorkspaceStore::refresh_collections);
        store
    });
    cx.run_until_parked();
    toasts.borrow_mut().clear();

    SeededStore {
        _dir: dir,
        db_path,
        store,
        request_ids,
        toasts,
    }
}

fn wait_until_send_finishes(
    cx: &mut TestAppContext,
    store: &Entity<WorkspaceStore>,
    toasts: &Rc<RefCell<Vec<(String, bool)>>>,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let done = store.read_with(cx, |store, _| {
            !store.is_collection_busy() && !store.is_request_running()
        }) && !toasts.borrow().is_empty();
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "queued send_request timed out; toasts={:?}",
            toasts.borrow()
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[gpui_kit::test]
fn select_request_defers_while_collection_op_is_busy_and_completes_after(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-deferred-select", &["First", "Second"]);
    let (first_id, second_id) = (seeded.request_ids[0], seeded.request_ids[1]);
    let store = &seeded.store;

    assert_eq!(
        store.read_with(cx, |store, _| store.active_request_id()),
        Some(first_id)
    );

    // Start a save on the first request and immediately select the second while busy.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.rename_request(first_id, "First Renamed", cx);
            assert!(store.is_collection_busy());
            store.select_request(second_id, None, cx);
        });
    });
    cx.run_until_parked();

    assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
    assert!(!store.read_with(cx, |store, _| store.is_dirty()));
    assert_eq!(
        store.read_with(cx, |store, _| store.active_request_id()),
        Some(second_id)
    );
}

#[gpui_kit::test]
fn send_request_defers_while_autosave_is_in_flight_without_busy_toast(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-send-during-autosave", &["First"]);
    let request_id = seeded.request_ids[0];
    let store = &seeded.store;

    let edited = Request {
        url: "https://autosave-first.test/items".to_owned(),
        ..Request::default()
    };
    let sent = Request {
        url: "ftp://unsupported.example.test/items".to_owned(),
        ..Request::default()
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.capture_and_autosave(edited, cx);
            assert!(store.is_collection_busy());
            assert!(!store.is_blocking_collection_op());
            store.send_request(sent.clone(), cx);
        });
    });

    wait_until_send_finishes(cx, store, &seeded.toasts);

    assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
    assert!(!store.read_with(cx, |store, _| store.is_dirty()));
    let recorded = seeded.toasts.borrow();
    assert!(
        recorded
            .iter()
            .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE),
        "send_request during autosave must not emit busy toast: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|(_, is_error)| *is_error),
        "expected queued send_request to execute and emit validation toast, got {recorded:?}"
    );

    let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
    assert_eq!(
        *disk
            .load_request(request_id)
            .expect("load sent request")
            .request,
        sent
    );
}

#[gpui_kit::test]
fn select_request_persists_dirty_edits_when_switching(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-select-saves-dirty", &["First", "Second"]);
    let (first_id, second_id) = (seeded.request_ids[0], seeded.request_ids[1]);
    let store = &seeded.store;

    // Load second into session memory, then switch back to first.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(second_id, None, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(first_id, None, cx);
        });
    });
    cx.run_until_parked();

    let edited_first = Request {
        url: "https://edited-before-switch.test".to_owned(),
        params: vec![KeyValue::enabled("tab", "params")],
        ..Request::default()
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(second_id, Some(edited_first.clone()), cx);
        });
    });
    cx.run_until_parked();

    assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
    assert!(!store.read_with(cx, |store, _| store.is_dirty()));
    assert_eq!(
        store.read_with(cx, |store, _| store.active_request_id()),
        Some(second_id)
    );

    let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
    assert_eq!(
        *disk
            .load_request(first_id)
            .expect("load persisted first request")
            .request,
        edited_first
    );
}

#[gpui_kit::test]
fn flush_and_transition_defers_during_autosave(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-defer-transition", &["First"]);
    let store = &seeded.store;
    let dialog_opened = Rc::new(RefCell::new(false));
    cx.update(|cx| {
        let dialog_opened = Rc::clone(&dialog_opened);
        cx.subscribe(store, move |_, event: &WorkspaceEvent, _| {
            if matches!(event, WorkspaceEvent::OpenCreateCollectionDialog) {
                *dialog_opened.borrow_mut() = true;
            }
        })
        .detach();
    });

    let edited = Request {
        url: "https://autosave-before-dialog.test".to_owned(),
        ..Request::default()
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.capture_and_autosave(edited, cx);
            assert!(store.is_collection_busy());
            assert!(!store.is_blocking_collection_op());
            store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
        });
    });
    cx.run_until_parked();

    assert!(*dialog_opened.borrow());
    assert!(
        seeded
            .toasts
            .borrow()
            .iter()
            .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE)
    );
}

#[gpui_kit::test]
fn flush_and_transition_rejects_second_transition_while_one_is_pending(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-reject-second-transition", &["First"]);
    let store = &seeded.store;

    let edited = Request {
        url: "https://autosave-queued.test".to_owned(),
        ..Request::default()
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.capture_and_autosave(edited, cx);
            store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
            store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
        });
    });

    assert_eq!(
        seeded.toasts.borrow().as_slice(),
        &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
    );
    cx.run_until_parked();
}

#[gpui_kit::test]
fn send_request_rejects_with_busy_toast_during_blocking_op(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(
        cx,
        "pakpos-store-send-during-blocking",
        &["First", "Second"],
    );
    let second_id = seeded.request_ids[1];
    let store = &seeded.store;

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(second_id, None, cx);
            assert!(store.is_blocking_collection_op());
            store.send_request(
                Request {
                    url: "ftp://unsupported.example.test/items".to_owned(),
                    ..Request::default()
                },
                cx,
            );
        });
    });

    assert_eq!(
        seeded.toasts.borrow().as_slice(),
        &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
    );
    cx.run_until_parked();
}

#[gpui_kit::test]
fn send_request_rejects_with_busy_toast_when_another_transition_is_pending(
    cx: &mut TestAppContext,
) {
    let seeded = open_seeded_store(cx, "pakpos-store-send-pending-transition", &["First"]);
    let store = &seeded.store;

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.capture_and_autosave(
                Request {
                    url: "https://autosave.test".to_owned(),
                    ..Request::default()
                },
                cx,
            );
            store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
            store.send_request(
                Request {
                    url: "ftp://unsupported.example.test/items".to_owned(),
                    ..Request::default()
                },
                cx,
            );
        });
    });

    assert_eq!(
        seeded.toasts.borrow().as_slice(),
        &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
    );
    cx.run_until_parked();
}

#[gpui_kit::test]
fn send_request_ignores_duplicate_call_while_send_is_pending(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-ignore-dup-send", &["First"]);
    let request_id = seeded.request_ids[0];
    let store = &seeded.store;

    let first = Request {
        url: "ftp://first-queued.example.test/items".to_owned(),
        ..Request::default()
    };
    let second = Request {
        url: "ftp://second-ignored.example.test/items".to_owned(),
        ..Request::default()
    };

    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.capture_and_autosave(
                Request {
                    url: "https://autosave-first.test".to_owned(),
                    ..Request::default()
                },
                cx,
            );
            store.send_request(first.clone(), cx);
            store.send_request(second, cx);
        });
    });

    wait_until_send_finishes(cx, store, &seeded.toasts);

    assert!(
        seeded
            .toasts
            .borrow()
            .iter()
            .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE)
    );
    let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
    assert_eq!(
        *disk
            .load_request(request_id)
            .expect("load persisted request")
            .request,
        first
    );
}

#[gpui_kit::test]
fn load_response_only_skips_stale_response_when_send_is_pending(cx: &mut TestAppContext) {
    let seeded = open_seeded_store(cx, "pakpos-store-skip-stale-response-on-send", &["First"]);
    let first_id = seeded.request_ids[0];
    let store = &seeded.store;

    let stored_response = ResponseData {
        status: 200,
        reason: "OK".to_owned(),
        elapsed: std::time::Duration::from_millis(5),
        body_size: 0,
        info: pakpos::response::ResponseInfo::default(),
        request_headers: Vec::new(),
        headers: Vec::new(),
        body: pakpos::response::ResponseBody::Empty,
    };
    CollectionStore::open(&seeded.db_path)
        .expect("reopen sqlite db")
        .replace_response(first_id, Some(&stored_response))
        .expect("seed stored response");

    let saw_non_empty_response = Rc::new(RefCell::new(false));
    cx.update(|cx| {
        let saw_non_empty_response = Rc::clone(&saw_non_empty_response);
        cx.subscribe(store, move |store, event: &WorkspaceEvent, cx| {
            if matches!(event, WorkspaceEvent::ResponseUpdated)
                && store.read(cx).active_response().is_some()
            {
                *saw_non_empty_response.borrow_mut() = true;
            }
        })
        .detach();
    });

    // Re-selecting the already-loaded active request triggers LoadResponse without blocking.
    cx.update(|cx| {
        store.update(cx, |store, cx| {
            store.select_request(first_id, None, cx);
            assert!(store.is_collection_busy());
            assert!(!store.is_blocking_collection_op());
            store.send_request(
                Request {
                    url: "ftp://unsupported.example.test/items".to_owned(),
                    ..Request::default()
                },
                cx,
            );
        });
    });

    wait_until_send_finishes(cx, store, &seeded.toasts);
    assert!(!*saw_non_empty_response.borrow());
    assert!(store.read_with(cx, |store, _| store.active_response().is_none()));
}
