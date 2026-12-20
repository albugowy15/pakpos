//! Counts Rust heap allocation traffic on this test's thread, excluding fixtures.
//! SQLite/GPUI allocations and process RSS are deliberately not measured here.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use pakpos::{
    collections::CollectionSummary,
    curl::to_command,
    models::{Request, RequestBody},
    response::{ResponseBody, ResponseData, ResponseInfo, ResponseTextKind},
    session::CollectionSession,
};

#[derive(Clone, Copy, Debug, Default)]
struct Allocations {
    calls: usize,
    bytes: usize,
}

thread_local! {
    static TRACKING: Cell<Option<Allocations>> = const { Cell::new(None) };
}

struct TrackingAllocator;

fn record(size: usize) {
    let _ = TRACKING.try_with(|tracking| {
        if let Some(mut counts) = tracking.get() {
            counts.calls += 1;
            counts.bytes += size;
            tracking.set(Some(counts));
        }
    });
}

// SAFETY: Every operation delegates the unchanged pointer/layout contract to
// System. Tracking uses const-initialized thread-local Cells and never allocates.
unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(size);
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

fn measure<T>(f: impl FnOnce() -> T) -> (T, Allocations) {
    struct StopTracking;
    impl Drop for StopTracking {
        fn drop(&mut self) {
            TRACKING.set(None);
        }
    }
    let stop = StopTracking;
    TRACKING.set(Some(Allocations::default()));
    let value = f();
    let counts = TRACKING.get().unwrap();
    drop(stop);
    (value, counts)
}

#[test]
fn large_payloads_do_not_get_copied_by_bookkeeping_or_display() {
    const BODY_BYTES: usize = 2 * 1024 * 1024;
    let request = || Request {
        url: "https://example.com".into(),
        body: RequestBody::Json(format!("\"{}\"", "x".repeat(BODY_BYTES))),
        ..Request::default()
    };
    let mut session = CollectionSession::empty(CollectionSummary::new("API"));
    session.add_request();
    session.capture_active(request());
    let (snapshot, snapshot_allocations) = measure(|| session.pending_changes().unwrap());
    let ((), reconcile_allocations) = measure(|| session.apply_saved(&snapshot));

    let outbound = request();
    let (validated, validation_allocations) = measure(|| outbound.validated().unwrap());
    let (command, export_allocations) = measure(|| to_command(validated).unwrap());
    assert!(command.contains("--data-raw"));

    let response = ResponseData {
        status: 200,
        reason: "OK".into(),
        elapsed: std::time::Duration::default(),
        body_size: BODY_BYTES as u64,
        info: ResponseInfo::default(),
        request_headers: Vec::new(),
        headers: Vec::new(),
        body: ResponseBody::Text {
            text: "x".repeat(BODY_BYTES),
            kind: ResponseTextKind::Plain,
            truncated: false,
            saved_path: None,
            notices: Vec::new(),
        },
    };
    let (displayed, display_allocations) = measure(|| response.display_body());
    assert_eq!(displayed.len(), BODY_BYTES);

    eprintln!(
        "2 MiB payload — snapshot: {snapshot_allocations:?}; reconciliation: {reconcile_allocations:?}; validation: {validation_allocations:?}; cURL export: {export_allocations:?}; plain display: {display_allocations:?}"
    );
    // Budgets allow small metadata changes while rejecting payload-sized copies.
    assert!(snapshot_allocations.bytes < 4096);
    assert!(reconcile_allocations.bytes < 4096);
    assert!(validation_allocations.bytes < 4096);
    assert!(export_allocations.bytes < BODY_BYTES + 4096);
    assert_eq!(display_allocations.bytes, 0);
}

#[test]
fn folder_duplication_and_moves_do_not_copy_large_request_payloads() {
    use std::sync::Arc;

    const BODY_BYTES: usize = 2 * 1024 * 1024;
    let mut session = CollectionSession::empty(CollectionSummary::new("API"));
    let auth_id = session.add_folder("Auth");
    let billing_id = session.add_folder("Billing");
    let req_id = session.add_request_in_folder(Some(auth_id));
    session.capture_active(Request {
        url: "https://example.com/upload".into(),
        body: RequestBody::Json(format!("\"{}\"", "x".repeat(BODY_BYTES))),
        ..Request::default()
    });
    let shared_payload = session.shared_request(req_id).unwrap();

    let (moved, move_allocations) =
        measure(|| session.move_request_to_folder(req_id, Some(billing_id)));
    assert!(moved);

    let (copy_id, duplicate_allocations) = measure(|| {
        session.duplicate_folder(
            "Billing",
            std::iter::once(("Upload".to_owned(), Arc::clone(&shared_payload))),
        )
    });
    let (snapshot, snapshot_allocations) = measure(|| session.pending_changes().unwrap());

    eprintln!(
        "2 MiB folder ops — move: {move_allocations:?}; duplicate_folder: {duplicate_allocations:?}; pending_changes: {snapshot_allocations:?}"
    );
    assert_eq!(session.folder_request_count(copy_id), 1);
    assert_eq!(move_allocations.bytes, 0);
    assert!(duplicate_allocations.bytes < 4096);
    assert!(snapshot_allocations.bytes < 4096);
    drop(snapshot);
}

#[test]
fn variable_resolution_does_not_copy_large_body_without_placeholders() {
    use std::borrow::Cow;

    use pakpos::variables::{
        CollectionVariable, SecretResolutionMode, resolve_request_cloned, resolve_request_in_place,
    };

    const BODY_BYTES: usize = 2 * 1024 * 1024;
    let variables = vec![CollectionVariable::enabled("host", "api.example.test")];
    let request = Request {
        url: "https://plain.example.test/upload".into(),
        body: RequestBody::Json(format!("\"{}\"", "x".repeat(BODY_BYTES))),
        ..Request::default()
    };

    let (cloned, cloned_allocs) =
        measure(|| resolve_request_cloned(&request, &variables, SecretResolutionMode::Expand));
    assert!(matches!(cloned, Cow::Borrowed(_)));
    assert!(cloned_allocs.bytes < 4096);

    let mut target = request;
    let (changed, in_place_allocs) =
        measure(|| resolve_request_in_place(&mut target, &variables, SecretResolutionMode::Expand));
    assert!(!changed);
    assert!(in_place_allocs.bytes < 4096);
}
