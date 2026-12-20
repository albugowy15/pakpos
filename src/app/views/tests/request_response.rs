use std::{
    cell::RefCell,
    io::{Read as _, Write as _},
    net::TcpListener,
    path::PathBuf,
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
    Action as _, AppContext as _, Focusable as _, Role, TestAppContext,
    component::{
        ActiveTheme as _, WindowExt as _,
        input::{EditorState, FoldRange, Position, Redo, RopeExt as _, Search, Undo},
    },
    px,
    test::{TestAppContextExt as _, TestWindowExt as _},
};
use pakpos::{
    collections::{CollectionRequest, CollectionSummary},
    models::{BodyMode, KeyValue, Method, MultipartField, Request, RequestBody},
    storage::{CollectionStore, CollectionWrite},
};

use super::{open_test_workspace, open_test_workspace_with_seed, wait_for_real, wait_idle};
use crate::app::{
    store::WorkspaceEvent,
    views::{
        FocusCollections, FoldAll, FoldSection, NewRequest, UnfoldAll, UnfoldSection,
        request::{RequestPaneEvent, RequestPaneView},
        response_pane::{ResponsePaneView, response_status_color},
    },
};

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
