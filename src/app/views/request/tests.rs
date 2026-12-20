use gpui_kit::{
    AnyWindowHandle, Bounds, ElementId, ScrollDelta, TestAppContext, point, px, size,
    test::TestWindowExt as _,
};

use super::rows::MultipartKind;
use super::*;
use crate::app::store::StoreTarget;

fn open_request_pane(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<RequestPaneView>) {
    cx.update(gpui_kit::init);
    crate::app::views::open_test_window(cx, size(px(800.), px(600.)), |window, cx| {
        let store = cx.new(|_| {
            WorkspaceStore::new(StoreTarget::Path(PathBuf::from(
                "pakpos-request-pane-test.sqlite3",
            )))
        });
        cx.new(|cx| RequestPaneView::new(store, window, cx))
    })
}

fn assert_button_directly_below_row(
    row_bounds: Bounds<gpui_kit::Pixels>,
    button_bounds: Bounds<gpui_kit::Pixels>,
    context: &str,
) {
    let gap = button_bounds.top() - row_bounds.bottom();
    assert!(
        gap >= px(0.) && gap <= px(20.),
        "{context}: expected add button directly below last row (gap 0..=20px), got gap {gap:?} (row bottom {:?}, button top {:?})",
        row_bounds.bottom(),
        button_bounds.top()
    );
}

struct KeyValueEditorSpec {
    scroll_id: &'static str,
    add_button_id: &'static str,
    enabled_prefix: &'static str,
    remove_prefix: &'static str,
    row_ids: fn(&RequestPaneView) -> Vec<usize>,
    push_row: fn(&mut RequestPaneView, &mut Window, &mut Context<RequestPaneView>),
}

fn verify_add_button_tracks_last_row(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    pane: &Entity<RequestPaneView>,
    spec: &KeyValueEditorSpec,
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        // 1. Initial single row: button sits directly below row 1 inside the scroll container.
        let body_select_initial = window.try_find("body-mode-select").map(|s| s.bounds());
        let ids = (spec.row_ids)(pane.read(cx));
        assert_eq!(ids.len(), 1);
        let row1_id = ids[0];
        let row1_checkbox_bounds = window.find((spec.enabled_prefix, row1_id)).bounds();
        let row1_bounds = window.find((spec.remove_prefix, row1_id)).bounds();
        let add1 = window.find(spec.add_button_id);
        assert!(add1.visible(), "add button must be visible with 1 row");
        assert!(
            add1.path().contains(&ElementId::from(spec.scroll_id)),
            "add button should be nested inside {:?}, path was {:?}",
            spec.scroll_id,
            add1.path()
        );
        assert!(
            (add1.bounds().left() - row1_checkbox_bounds.left()).abs() <= px(2.),
            "add button left ({:?}) should align with row start ({:?})",
            add1.bounds().left(),
            row1_checkbox_bounds.left()
        );
        assert_button_directly_below_row(row1_bounds, add1.bounds(), "initial single row");

        // 2. Clicking the add button appends a second row and moves the button below row 2.
        window.click(spec.add_button_id, cx);
        window.render_frame(cx);
        let ids = (spec.row_ids)(pane.read(cx));
        assert_eq!(ids.len(), 2);
        let row2_id = ids[1];
        let row2_bounds = window.find((spec.remove_prefix, row2_id)).bounds();
        let add2 = window.find(spec.add_button_id);
        assert!(add2.visible());
        assert!(row2_bounds.top() > row1_bounds.bottom());
        assert!(add2.bounds().top() > add1.bounds().top());
        assert_button_directly_below_row(row2_bounds, add2.bounds(), "after adding second row");

        // 3. Removing the last row moves the button back directly below row 1.
        window.click((spec.remove_prefix, row2_id), cx);
        window.render_frame(cx);
        assert_eq!((spec.row_ids)(pane.read(cx)).len(), 1);
        let add_after_remove = window.find(spec.add_button_id);
        assert_eq!(add_after_remove.bounds().top(), add1.bounds().top());

        // 4. Removing the final row leaves 0 rows; button moves to the top of the empty area
        // and clicking it inserts a row directly above the button again.
        window.click((spec.remove_prefix, row1_id), cx);
        window.render_frame(cx);
        assert_eq!((spec.row_ids)(pane.read(cx)), Vec::<usize>::new());
        let add_empty = window.find(spec.add_button_id);
        assert!(
            add_empty.visible(),
            "add button must remain visible with 0 rows"
        );
        assert!(
            add_empty.bounds().top() < add1.bounds().top(),
            "with 0 rows, add button ({:?}) should sit above its 1-row position ({:?})",
            add_empty.bounds().top(),
            add1.bounds().top()
        );
        assert!(
            (add_empty.bounds().top() - row1_bounds.top()).abs() <= px(4.),
            "with 0 rows, add button ({:?}) should align near top of rows area ({:?})",
            add_empty.bounds().top(),
            row1_bounds.top()
        );

        window.click(spec.add_button_id, cx);
        window.render_frame(cx);
        let ids = (spec.row_ids)(pane.read(cx));
        assert_eq!(ids.len(), 1);
        let readded_bounds = window.find((spec.remove_prefix, ids[0])).bounds();
        let add_readded = window.find(spec.add_button_id);
        assert_button_directly_below_row(
            readded_bounds,
            add_readded.bounds(),
            "after re-adding from empty state",
        );

        // 5. Overflowing list: button stays directly below the last row and scrolls with rows.
        verify_add_button_scrolls_with_overflow(window, cx, pane, spec, body_select_initial);
    })
    .expect("verify key-value add button layout");
}

fn verify_add_button_scrolls_with_overflow(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    pane: &Entity<RequestPaneView>,
    spec: &KeyValueEditorSpec,
    body_select_initial: Option<gpui_kit::Bounds<gpui_kit::Pixels>>,
) {
    pane.update(cx, |view, cx| {
        for _ in 0..19 {
            (spec.push_row)(view, window, cx);
        }
        cx.notify();
    });
    window.render_frame(cx);

    let ids = (spec.row_ids)(pane.read(cx));
    assert_eq!(ids.len(), 20);
    let first_id = ids[0];
    let last_id = *ids.last().expect("last row");
    let last_before_scroll = window.find((spec.remove_prefix, last_id)).bounds();
    let add_before_scroll = window.find(spec.add_button_id);
    assert_button_directly_below_row(
        last_before_scroll,
        add_before_scroll.bounds(),
        "overflowing list before scroll",
    );
    assert!(
        add_before_scroll.bounds().bottom() > px(600.),
        "with 20 rows in a 600px window, add button ({:?}) should be below viewport fold",
        add_before_scroll.bounds()
    );

    window.scroll(
        (spec.enabled_prefix, first_id),
        ScrollDelta::Pixels(point(px(0.), px(-1200.))),
        cx,
    );
    window.render_frame(cx);

    let last_after_scroll = window.find((spec.remove_prefix, last_id)).bounds();
    let add_after_scroll = window.find(spec.add_button_id);
    assert!(
        add_after_scroll.bounds().top() < add_before_scroll.bounds().top(),
        "scrolling should move add button up with rows (before {:?}, after {:?})",
        add_before_scroll.bounds().top(),
        add_after_scroll.bounds().top()
    );
    assert!(
        add_after_scroll.visible(),
        "add button should become visible after scrolling to bottom"
    );
    assert_button_directly_below_row(
        last_after_scroll,
        add_after_scroll.bounds(),
        "overflowing list after scroll",
    );

    window.click(spec.add_button_id, cx);
    window.render_frame(cx);
    assert_eq!((spec.row_ids)(pane.read(cx)).len(), 21);

    if let Some(expected_select_bounds) = body_select_initial {
        let select_after = window.find("body-mode-select");
        assert!(
            select_after.visible(),
            "body mode selector must remain visible after scrolling rows"
        );
        assert_eq!(
            select_after.bounds(),
            expected_select_bounds,
            "body mode selector must stay anchored while rows scroll"
        );
    }
}

#[gpui_kit::test]
fn params_add_button_renders_below_last_row(cx: &mut TestAppContext) {
    let (window, pane) = open_request_pane(cx);
    verify_add_button_tracks_last_row(
        cx,
        window,
        &pane,
        &KeyValueEditorSpec {
            scroll_id: "params-rows-scroll",
            add_button_id: "add-param",
            enabled_prefix: "param-enabled",
            remove_prefix: "param-remove",
            row_ids: |view| view.params.rows.iter().map(|row| row.id).collect(),
            push_row: |view, window, cx| {
                view.push_kv_row(RequestPaneView::params_mut, true, "", "", window, cx);
            },
        },
    );
}

#[gpui_kit::test]
fn headers_add_button_renders_below_last_row(cx: &mut TestAppContext) {
    let (window, pane) = open_request_pane(cx);
    cx.update_window(window, |_, _, cx| {
        pane.update(cx, RequestPaneView::show_headers_tab);
    })
    .expect("switch to headers tab");
    verify_add_button_tracks_last_row(
        cx,
        window,
        &pane,
        &KeyValueEditorSpec {
            scroll_id: "headers-rows-scroll",
            add_button_id: "add-header",
            enabled_prefix: "header-enabled",
            remove_prefix: "header-remove",
            row_ids: |view| view.headers.rows.iter().map(|row| row.id).collect(),
            push_row: |view, window, cx| {
                view.push_kv_row(RequestPaneView::headers_mut, true, "", "", window, cx);
            },
        },
    );
}

#[gpui_kit::test]
fn form_urlencoded_add_button_renders_below_last_row(cx: &mut TestAppContext) {
    let (window, pane) = open_request_pane(cx);
    cx.update_window(window, |_, window, cx| {
        pane.update(cx, |view, cx| {
            view.show_body_tab(cx);
            view.set_body_mode_for_test(BodyMode::FormUrlEncoded, window, cx);
        });
    })
    .expect("switch to form urlencoded body mode");
    verify_add_button_tracks_last_row(
        cx,
        window,
        &pane,
        &KeyValueEditorSpec {
            scroll_id: "form-rows-scroll",
            add_button_id: "add-form-field",
            enabled_prefix: "form-enabled",
            remove_prefix: "form-remove",
            row_ids: |view| view.form_rows.rows.iter().map(|row| row.id).collect(),
            push_row: |view, window, cx| {
                view.push_kv_row(RequestPaneView::form_rows_mut, true, "", "", window, cx);
            },
        },
    );
}

#[gpui_kit::test]
fn multipart_add_button_renders_below_last_row(cx: &mut TestAppContext) {
    let (window, pane) = open_request_pane(cx);
    cx.update_window(window, |_, window, cx| {
        pane.update(cx, |view, cx| {
            view.show_body_tab(cx);
            view.set_body_mode_for_test(BodyMode::Multipart, window, cx);
        });
    })
    .expect("switch to multipart body mode");
    verify_add_button_tracks_last_row(
        cx,
        window,
        &pane,
        &KeyValueEditorSpec {
            scroll_id: "multipart-rows-scroll",
            add_button_id: "add-multipart-field",
            enabled_prefix: "multipart-enabled",
            remove_prefix: "multipart-remove",
            row_ids: |view| view.multipart_rows.iter().map(|item| item.row.id).collect(),
            push_row: |view, window, cx| {
                view.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
            },
        },
    );
}

#[gpui_kit::test]
fn default_headers_render_above_editor_collapse_and_reflect_overrides(cx: &mut TestAppContext) {
    let (window, pane) = open_request_pane(cx);
    cx.update_window(window, |_, window, cx| {
        pane.update(cx, RequestPaneView::show_headers_tab);
        window.render_frame(cx);

        // Default headers sit above the editable headers key-value editor with no
        // Override buttons or Overridden status badges.
        let toggle_bounds = window.find("default-headers-toggle").bounds();
        let first_row_id = pane.read(cx).headers.rows[0].id;
        let row1_expanded_bounds = window.find(("header-enabled", first_row_id)).bounds();
        assert!(
            toggle_bounds.bottom() < row1_expanded_bounds.top(),
            "default headers toggle ({toggle_bounds:?}) must sit above first editable row ({row1_expanded_bounds:?})"
        );
        assert!(
            window
                .try_find(("override-default-header", 0_usize))
                .is_none()
        );
        assert!(
            window
                .try_find(("default-header-overridden", 0_usize))
                .is_none()
        );
        // Defaults are not persisted into the request's user headers.
        assert_eq!(pane.read(cx).collect_request(cx).headers.len(), 1);
        assert_eq!(pane.read(cx).collect_request(cx).headers[0].name, "");

        // Clicking the toggle collapses the default headers list and shifts row 1 upward.
        window.click("default-headers-toggle", cx);
        window.render_frame(cx);
        let row1_collapsed_bounds = window.find(("header-enabled", first_row_id)).bounds();
        assert!(
            row1_collapsed_bounds.top() < row1_expanded_bounds.top(),
            "collapsing default headers should move row 1 up (expanded {:?}, collapsed {:?})",
            row1_expanded_bounds.top(),
            row1_collapsed_bounds.top()
        );

        // Re-expanding restores row 1 to its original vertical position.
        window.click("default-headers-toggle", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find(("header-enabled", first_row_id)).bounds().top(),
            row1_expanded_bounds.top()
        );

        // Adding a header matching Accept marks Accept overridden; unchecking restores it.
        let row1_name = pane.read(cx).headers.rows[0].name.clone();
        row1_name.update(cx, |input, cx| {
            input.insert("accept", window, cx);
        });
        window.render_frame(cx);
        assert!(pane.read(cx).current_default_headers(cx)[1].overridden);

        window.click(("header-enabled", first_row_id), cx);
        window.render_frame(cx);
        assert!(!pane.read(cx).current_default_headers(cx)[1].overridden);

        // Adding a User-Agent row never marks the protected User-Agent default overridden.
        window.click("add-header", cx);
        window.render_frame(cx);
        let row2_name = pane.read(cx).headers.rows[1].name.clone();
        row2_name.update(cx, |input, cx| {
            input.insert("user-agent", window, cx);
        });
        window.render_frame(cx);
        assert!(!pane.read(cx).current_default_headers(cx)[0].overridden);

        // Switching body modes updates the Content-Type default header row.
        pane.update(cx, |view, cx| {
            view.set_body_mode_for_test(BodyMode::Json, window, cx);
        });
        window.render_frame(cx);
        let defaults = pane.read(cx).current_default_headers(cx);
        assert_eq!(defaults.len(), 3);
        assert_eq!(defaults[2].name, "Content-Type");
        assert_eq!(defaults[2].value, "application/json");
        assert!(!defaults[2].overridden);

        pane.update(cx, |view, cx| {
            view.set_body_mode_for_test(BodyMode::Multipart, window, cx);
        });
        window.render_frame(cx);
        let defaults = pane.read(cx).current_default_headers(cx);
        assert_eq!(defaults.len(), 3);
        assert_eq!(defaults[2].name, "Content-Type");
        assert_eq!(defaults[2].value, "multipart/form-data; boundary=<auto>");
    })
    .expect("verify default headers UI behavior");
}
