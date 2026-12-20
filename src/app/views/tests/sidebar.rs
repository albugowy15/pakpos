use std::time::Duration;

use gpui_kit::{
    AppContext as _, Focusable as _, TestAppContext,
    component::WindowExt as _,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary},
    models::{Method, Request, RequestBody},
    storage::{CollectionStore, CollectionWrite},
};

use super::{open_test_workspace, open_test_workspace_with_seed};
use crate::app::views::sidebar::{folder_row_id, request_row_id};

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
