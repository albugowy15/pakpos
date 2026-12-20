//! Shared test harness and helper unit tests for headless GPUI UI tests.

mod interchange;
mod request_response;
mod sidebar;
mod variables;
mod workspace;

use std::{path::PathBuf, thread, time::Duration};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, px, size,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    collections::CollectionSummary,
    interchange::{ExportFormat, TextEncoding, suggested_export_filename},
    models::{BodyMode, KeyValue, MultipartField, RequestBody},
    storage::{CollectionStore, CollectionWrite},
};

use super::{
    WorkspaceView, matches_request_search, open_test_window, register_keybindings,
    response_language_for_content_type, response_mime_type,
};
use crate::app::{
    TestTempDir,
    store::{StoreTarget, WorkspaceStore},
};

pub(super) fn open_test_workspace(
    cx: &mut TestAppContext,
) -> (TestTempDir, PathBuf, AnyWindowHandle, Entity<WorkspaceView>) {
    open_test_workspace_with_seed(cx, |store| {
        store
            .save_collection(
                &CollectionSummary::new("Personal"),
                CollectionWrite::default(),
            )
            .expect("seed default Personal collection");
    })
}

pub(super) fn open_test_workspace_with_seed(
    cx: &mut TestAppContext,
    seed: impl FnOnce(&mut CollectionStore),
) -> (TestTempDir, PathBuf, AnyWindowHandle, Entity<WorkspaceView>) {
    cx.background_executor.allow_parking();
    let dir = TestTempDir::new("pakpos-ui-test");
    let db_path = dir.path().join("pakpos.sqlite3");
    {
        let mut store = CollectionStore::open(&db_path).expect("seed test sqlite db");
        seed(&mut store);
    }
    let target = StoreTarget::Path(db_path.clone());

    cx.update(|cx| {
        gpui_kit::init(cx);
        register_keybindings(cx);
    });
    let (window, workspace) = open_test_window(cx, size(px(1000.), px(700.)), |window, cx| {
        let store = cx.new(|_| WorkspaceStore::new(target));
        cx.new(|cx| WorkspaceView::new(store, window, cx))
    });

    cx.run_until_parked();
    (dir, db_path, window, workspace)
}

/// Polls GPUI and real wall-clock time until `predicate` returns `true` or
/// `timeout` elapses. Unlike `TestAppContextExt::wait_for` (which advances
/// GPUI's simulated test clock), this waits safely for real OS loopback HTTP
/// threads without racing the simulated clock.
pub(super) fn wait_for_real(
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

pub(super) async fn wait_idle(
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
