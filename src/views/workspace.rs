//! Top-level GPUI window view composing header, sidebar, request editor,
//! response viewer, keyboard shortcuts, theme synchronization, and close-flush
//! coordination.

use std::ops::Range;

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Styled as _,
    Subscription, Window,
    component::{
        ActiveTheme as _, ResizableState, Theme, WindowExt as _, h_resizable, resizable_panel,
        v_flex, v_resizable,
    },
    px,
};
use uuid::Uuid;

use crate::{
    store::{PendingTransition, WorkspaceEvent, WorkspaceStore},
    views::{
        CopyCurl, ExportPostman, FocusCollections, ImportPostman, NewCollection, NewRequest,
        PasteCurl, SendRequest, WORKSPACE_KEY_CONTEXT,
        dialogs::{
            open_create_collection_dialog, open_delete_request_dialog, open_rename_request_dialog,
            prompt_export_postman_file, prompt_import_postman_file,
        },
        header::{HeaderBarView, HeaderEvent},
        push_toast,
        request_pane::{RequestPaneEvent, RequestPaneView},
        response_pane::{ResponsePaneEvent, ResponsePaneView},
        sanitize_export_filename,
        sidebar::{SidebarEvent, SidebarView},
    },
};

const SIDEBAR_INITIAL_WIDTH: Pixels = px(260.);
const SIDEBAR_MIN_WIDTH: Pixels = px(200.);
const SIDEBAR_MAX_WIDTH_RATIO: f32 = 0.70;

/// Resolves the available horizontal width for `workspace-root-split`.
///
/// Prefers the split container's last measured width (which excludes any
/// Wayland client-side shadow/border insets), caps it by the current viewport
/// width on shrink frames before prepaint updates bounds, and falls back to the
/// viewport width before the first prepaint.
fn available_root_split_width(container_width: Pixels, viewport_width: Pixels) -> Pixels {
    let has_container = container_width.as_f32().is_finite() && container_width > px(0.);
    let has_viewport = viewport_width.as_f32().is_finite() && viewport_width > px(0.);
    match (has_container, has_viewport) {
        (true, true) => container_width.min(viewport_width),
        (true, false) => container_width,
        (false, true) => viewport_width,
        (false, false) => px(0.),
    }
}

/// Computes the allowed resize width range for the left sidebar panel.
///
/// Caps the sidebar at 70% of the available root-split width while ensuring
/// `end >= start` so narrow or uninitialized viewports never produce an
/// inverted range.
fn sidebar_size_range(available_width: Pixels) -> Range<Pixels> {
    let raw_max = available_width * SIDEBAR_MAX_WIDTH_RATIO;
    let max_width = if raw_max.as_f32().is_finite() {
        raw_max.max(SIDEBAR_MIN_WIDTH)
    } else {
        SIDEBAR_MIN_WIDTH
    };
    SIDEBAR_MIN_WIDTH..max_width
}

pub struct WorkspaceView {
    store: Entity<WorkspaceStore>,
    header: Entity<HeaderBarView>,
    sidebar: Entity<SidebarView>,
    request_pane: Entity<RequestPaneView>,
    response_pane: Entity<ResponsePaneView>,
    root_split_state: Entity<ResizableState>,
    side_by_side: bool,
    allow_close: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkspaceView {
    pub fn new(store: Entity<WorkspaceStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let header = cx.new(|cx| HeaderBarView::new(store.clone(), window, cx));
        let sidebar = cx.new(|cx| SidebarView::new(store.clone(), window, cx));
        let request_pane = cx.new(|cx| RequestPaneView::new(store.clone(), window, cx));
        let response_pane = cx.new(|cx| ResponsePaneView::new(store.clone(), window, cx));
        let root_split_state = cx.new(|_| ResizableState::default());
        let focus_handle = cx.focus_handle();

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&root_split_state, |_, _, cx| cx.notify()));

        subscriptions.push(window.observe_window_appearance(|window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        }));

        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.handle_window_close(window, cx))
                .unwrap_or(true)
        });

        subscriptions.push(cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| match event {
                WorkspaceEvent::Toast { message, is_error } => {
                    push_toast(window, cx, message.clone(), *is_error);
                }
                WorkspaceEvent::CopyToClipboard { text, toast } => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    push_toast(window, cx, toast.clone(), false);
                }
                WorkspaceEvent::OpenCreateCollectionDialog => {
                    this.open_create_collection(window, cx);
                }
                WorkspaceEvent::ReadyToClose => {
                    this.allow_close = true;
                    window.remove_window();
                }
                WorkspaceEvent::CollectionOpened
                | WorkspaceEvent::RequestActivated(_)
                | WorkspaceEvent::ResponseUpdated => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &header,
            window,
            |this, _, event: &HeaderEvent, window, cx| match event {
                HeaderEvent::NewCollection => this.trigger_new_collection(window, cx),
                HeaderEvent::ImportPostman => this.trigger_import_postman(window, cx),
                HeaderEvent::ExportPostman => this.trigger_export_postman(window, cx),
                HeaderEvent::SelectCollection(collection) => {
                    let active = this.capture_editor_if_active(cx);
                    this.store.update(cx, |store, cx| {
                        store.flush_and_transition(
                            active,
                            PendingTransition::LoadCollection(collection.clone()),
                            cx,
                        );
                    });
                }
                HeaderEvent::ToggleLayout => {
                    this.side_by_side = !this.side_by_side;
                    let side_by_side = this.side_by_side;
                    this.header.update(cx, |header, cx| {
                        header.set_side_by_side(side_by_side, cx);
                    });
                    cx.notify();
                }
                HeaderEvent::CloseWindow => {
                    if this.handle_window_close(window, cx) {
                        window.remove_window();
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &sidebar,
            window,
            |this, _, event: &SidebarEvent, window, cx| match event {
                SidebarEvent::NewRequest => this.trigger_new_request(cx),
                SidebarEvent::SelectRequest(id) => {
                    let active = this.capture_editor_if_active(cx);
                    this.store.update(cx, |store, cx| {
                        store.select_request(*id, active, cx);
                    });
                }
                SidebarEvent::RenameRequest(id) => this.open_rename_request(*id, window, cx),
                SidebarEvent::DuplicateRequest(id) => {
                    let active = this.capture_editor_if_active(cx);
                    this.store.update(cx, |store, cx| {
                        store.duplicate_request(*id, active, cx);
                    });
                }
                SidebarEvent::CopyRequestAsCurl(id) => {
                    let active = this.capture_editor_if_active(cx);
                    this.store.update(cx, |store, cx| {
                        store.copy_request_as_curl(*id, active, cx);
                    });
                }
                SidebarEvent::DeleteRequest(id) => this.open_delete_request(*id, window, cx),
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &request_pane,
            window,
            |this, _, event: &RequestPaneEvent, window, cx| match event {
                RequestPaneEvent::AutosaveRequested => {
                    if let Some(request) = this.capture_editor_if_active(cx) {
                        this.store.update(cx, |store, cx| {
                            store.capture_and_autosave(request, cx);
                        });
                    }
                }
                RequestPaneEvent::SendRequested => {
                    if !window.has_active_dialog(cx) {
                        this.trigger_send(cx);
                    }
                }
                RequestPaneEvent::CancelRequested => {
                    this.store.update(cx, |store, cx| store.cancel_request(cx));
                }
                RequestPaneEvent::CopyCurl => this.trigger_copy_curl(cx),
                RequestPaneEvent::PasteCurl => this.trigger_paste_curl(window, cx),
                RequestPaneEvent::Toast { message, is_error } => {
                    push_toast(window, cx, message.clone(), *is_error);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &response_pane,
            window,
            |_, _, event: &ResponsePaneEvent, window, cx| match event {
                ResponsePaneEvent::Toast { message, is_error } => {
                    push_toast(window, cx, message.clone(), *is_error);
                }
            },
        ));

        store.update(cx, |store, cx| store.refresh_collections(cx));
        request_pane.update(cx, |pane, cx| pane.focus_url(window, cx));

        Self {
            store,
            header,
            sidebar,
            request_pane,
            response_pane,
            root_split_state,
            side_by_side: false,
            allow_close: false,
            focus_handle,
            _subscriptions: subscriptions,
        }
    }

    fn capture_editor_if_active(&self, cx: &gpui_kit::App) -> Option<pakpos::models::Request> {
        self.store
            .read(cx)
            .active_request_id()
            .map(|_| self.request_pane.read(cx).collect_request(cx))
    }

    fn handle_window_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.allow_close {
            self.store.update(cx, |store, cx| store.cancel_request(cx));
            return true;
        }
        let active = self.capture_editor_if_active(cx);
        let needs_flush = self.store.update(cx, |store, cx| {
            if let Some(request) = active {
                store.capture_active(request, cx);
            }
            if store.is_dirty() || store.is_collection_busy() {
                store.flush_and_transition(None, PendingTransition::CloseWindow, cx);
                true
            } else {
                store.cancel_request(cx);
                false
            }
        });
        !needs_flush
    }

    fn trigger_send(&mut self, cx: &mut Context<Self>) {
        let request = self.request_pane.read(cx).collect_request(cx);
        self.store.update(cx, |store, cx| {
            store.send_request(request, cx);
        });
    }

    fn trigger_new_collection(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.flush_and_transition(active, PendingTransition::CreateCollection, cx);
        });
    }

    fn trigger_new_request(&mut self, cx: &mut Context<Self>) {
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.add_request(active, cx);
        });
    }

    fn trigger_copy_curl(&mut self, cx: &mut Context<Self>) {
        let request = self.request_pane.read(cx).collect_request(cx);
        self.store.update(cx, |store, cx| {
            store.export_current_as_curl(request, cx);
        });
    }

    fn trigger_paste_curl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            push_toast(window, cx, "The clipboard has no text.", true);
            return;
        };
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.import_curl(&text, active, cx);
        });
    }

    fn trigger_import_postman(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        prompt_import_postman_file(window, cx, |this, path, _, cx| {
            let active = this.capture_editor_if_active(cx);
            this.store.update(cx, |store, cx| {
                store.flush_and_transition(active, PendingTransition::ImportPostman(path), cx);
            });
        });
    }

    fn trigger_export_postman(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(collection_name) = self
            .store
            .read(cx)
            .active_collection_name()
            .map(str::to_owned)
        else {
            push_toast(window, cx, "Create or select a collection first.", true);
            return;
        };
        let suggested = sanitize_export_filename(&collection_name);
        prompt_export_postman_file(suggested, window, cx, |this, path, _, cx| {
            let active = this.capture_editor_if_active(cx);
            this.store.update(cx, |store, cx| {
                store.flush_and_transition(active, PendingTransition::ExportPostman(path), cx);
            });
        });
    }

    fn open_create_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        open_create_collection_dialog(window, cx, move |name, _, cx| {
            store.update(cx, |store, cx| store.create_collection(name, cx));
        });
    }

    fn open_rename_request(
        &mut self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current_name) = self
            .store
            .read(cx)
            .request_name(request_id)
            .map(str::to_owned)
        else {
            return;
        };
        let store = self.store.clone();
        open_rename_request_dialog(current_name, window, cx, move |new_name, _, cx| {
            store.update(cx, |store, cx| {
                store.rename_request(request_id, new_name, cx);
            });
        });
    }

    fn open_delete_request(
        &mut self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request_name) = self
            .store
            .read(cx)
            .request_name(request_id)
            .map(str::to_owned)
        else {
            return;
        };
        let weak = cx.entity().downgrade();
        open_delete_request_dialog(request_name, window, cx, move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                let active = this.capture_editor_if_active(cx);
                this.store.update(cx, |store, cx| {
                    store.remove_request(request_id, active, cx);
                });
            });
        });
    }

    #[cfg(test)]
    pub(crate) fn store(&self) -> &Entity<WorkspaceStore> {
        &self.store
    }

    #[cfg(test)]
    pub(crate) fn header(&self) -> &Entity<HeaderBarView> {
        &self.header
    }

    #[cfg(test)]
    pub(crate) fn sidebar(&self) -> &Entity<SidebarView> {
        &self.sidebar
    }

    #[cfg(test)]
    pub(crate) fn request_pane(&self) -> &Entity<RequestPaneView> {
        &self.request_pane
    }

    #[cfg(test)]
    pub(crate) fn response_pane(&self) -> &Entity<ResponsePaneView> {
        &self.response_pane
    }

    #[cfg(test)]
    pub(crate) fn is_side_by_side(&self) -> bool {
        self.side_by_side
    }

    #[cfg(test)]
    pub(crate) fn open_rename_request_dialog_for_test(
        &mut self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_rename_request(request_id, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn open_delete_request_dialog_for_test(
        &mut self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_delete_request(request_id, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn request_close_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_window_close(window, cx)
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar_range = sidebar_size_range(available_root_split_width(
            self.root_split_state.read(cx).container_size(),
            window.viewport_size().width,
        ));

        let main_split = if self.side_by_side {
            h_resizable("main-split-horizontal")
                .child(
                    resizable_panel()
                        .size_range(px(280.)..px(2000.))
                        .child(self.request_pane.clone()),
                )
                .child(
                    resizable_panel()
                        .size_range(px(240.)..px(2000.))
                        .child(self.response_pane.clone()),
                )
        } else {
            v_resizable("main-split-vertical")
                .child(
                    resizable_panel()
                        .size(px(350.))
                        .size_range(px(200.)..px(1600.))
                        .child(self.request_pane.clone()),
                )
                .child(
                    resizable_panel()
                        .size_range(px(180.)..px(1600.))
                        .child(self.response_pane.clone()),
                )
        };

        v_flex()
            .id("pakpos-workspace")
            .key_context(WORKSPACE_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.trigger_send(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusCollections, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.header
                        .update(cx, |header, cx| header.focus_collection_picker(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &NewCollection, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.trigger_new_collection(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewRequest, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.trigger_new_request(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyCurl, _, cx| {
                this.trigger_copy_curl(cx);
            }))
            .on_action(cx.listener(|this, _: &PasteCurl, window, cx| {
                this.trigger_paste_curl(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ImportPostman, window, cx| {
                this.trigger_import_postman(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExportPostman, window, cx| {
                this.trigger_export_postman(window, cx);
            }))
            .child(self.header.clone())
            .child(
                gpui_kit::div().flex_1().min_h_0().w_full().child(
                    h_resizable("workspace-root-split")
                        .with_state(&self.root_split_state)
                        .child(
                            resizable_panel()
                                .size(SIDEBAR_INITIAL_WIDTH)
                                .size_range(sidebar_range)
                                .child(self.sidebar.clone()),
                        )
                        .child(resizable_panel().child(main_split)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Entity, TestAppContext, WindowBounds,
        WindowOptions, point, px, size, test::TestWindowExt as _,
    };
    use pakpos::{collections::CollectionSummary, storage::CollectionStore};
    use uuid::Uuid;

    use super::{
        SIDEBAR_INITIAL_WIDTH, SIDEBAR_MIN_WIDTH, WorkspaceView, available_root_split_width,
        sidebar_size_range,
    };
    use crate::{
        store::{StoreTarget, WorkspaceStore},
        views::register_keybindings,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("pakpos-workspace-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn open_workspace_with_width(
        cx: &mut TestAppContext,
        width: gpui_kit::Pixels,
        height: gpui_kit::Pixels,
    ) -> (TempDir, AnyWindowHandle, Entity<WorkspaceView>) {
        cx.background_executor.allow_parking();
        let dir = TempDir::new();
        let db_path = dir.0.join("pakpos.sqlite3");
        {
            let mut store = CollectionStore::open(&db_path).expect("seed test sqlite db");
            store
                .save_collection(&CollectionSummary::new("Personal"), &[], &[], &[])
                .expect("seed default Personal collection");
        }
        let target = StoreTarget::Path(db_path);

        let (window, workspace) = cx.update(|cx| {
            gpui_kit::init(cx);
            register_keybindings(cx);
            let bounds = Bounds::centered(None, size(width, height), cx);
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
        for _ in 0..3 {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
            })
            .expect("render initial frames");
            cx.run_until_parked();
        }
        (dir, window, workspace)
    }

    #[test]
    fn sidebar_size_range_tracks_70_percent_for_normal_and_wide_viewports() {
        assert_eq!(sidebar_size_range(px(1000.)), SIDEBAR_MIN_WIDTH..px(700.));
        assert_eq!(sidebar_size_range(px(760.)), SIDEBAR_MIN_WIDTH..px(532.));
        assert_eq!(sidebar_size_range(px(1600.)), SIDEBAR_MIN_WIDTH..px(1120.));
        assert_eq!(sidebar_size_range(px(2560.)), SIDEBAR_MIN_WIDTH..px(1792.));
    }

    #[test]
    fn sidebar_size_range_clamps_narrow_and_invalid_viewports_to_min_width() {
        for width in [
            px(285.),
            px(200.),
            px(100.),
            px(0.),
            px(-100.),
            px(f32::NAN),
            px(f32::INFINITY),
            px(f32::NEG_INFINITY),
        ] {
            let range = sidebar_size_range(width);
            assert_eq!(
                range,
                SIDEBAR_MIN_WIDTH..SIDEBAR_MIN_WIDTH,
                "unexpected range for width {width:?}"
            );
            assert!(range.start <= range.end);
        }

        let just_above_threshold = sidebar_size_range(px(300.));
        assert_eq!(just_above_threshold, SIDEBAR_MIN_WIDTH..px(210.));
    }

    #[test]
    fn available_root_split_width_prefers_measured_container_and_handles_shrink_and_startup() {
        assert_eq!(available_root_split_width(px(0.), px(1000.)), px(1000.));
        assert_eq!(available_root_split_width(px(958.), px(1000.)), px(958.));
        assert_eq!(available_root_split_width(px(1000.), px(1000.)), px(1000.));
        assert_eq!(available_root_split_width(px(1000.), px(600.)), px(600.));
        assert_eq!(available_root_split_width(px(800.), px(0.)), px(800.));
        assert_eq!(
            available_root_split_width(px(f32::NAN), px(1000.)),
            px(1000.)
        );
        assert_eq!(available_root_split_width(px(0.), px(0.)), px(0.));
    }

    #[gpui_kit::test]
    async fn sidebar_resizes_up_to_70_percent_in_stacked_and_side_by_side_layouts(
        cx: &mut TestAppContext,
    ) {
        let (_dir, window, workspace) = open_workspace_with_width(cx, px(1000.), px(700.));
        let split_state = workspace.read_with(cx, |view, _| view.root_split_state.clone());

        cx.update_window(window, |_, window, cx| {
            let sizes = split_state.read(cx).sizes().clone();
            assert_eq!(sizes[0], SIDEBAR_INITIAL_WIDTH);
            assert_eq!(split_state.read(cx).container_size(), px(1000.));

            let initial_btn_right = window.find("new-request-button").bounds().right();
            assert!(
                initial_btn_right <= SIDEBAR_INITIAL_WIDTH,
                "initial button right {initial_btn_right:?} should fit inside initial sidebar"
            );

            // Drag the resize handle past 70%: should clamp cleanly at 700px (70%).
            window.drag(point(px(260.), px(200.)), point(px(900.), px(200.)), cx);
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(700.));

            // Confirm the laid-out sidebar actually expanded to ~700px (not stuck at 440px).
            let expanded_btn_right = window.find("new-request-button").bounds().right();
            assert!(
                expanded_btn_right > px(650.) && expanded_btn_right <= px(700.),
                "expected sidebar button right near 700px, got {expanded_btn_right:?}"
            );

            // Drag below minimum width: should clamp at 200px.
            window.drag(point(px(700.), px(200.)), point(px(100.), px(200.)), cx);
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], SIDEBAR_MIN_WIDTH);
        })
        .expect("verify stacked sidebar resize bounds");

        // Switch to side-by-side layout and verify 70% sidebar resize still works cleanly.
        cx.update_window(window, |_, window, cx| {
            window.click("layout-toggle", cx);
        })
        .expect("toggle side-by-side layout");
        cx.run_until_parked();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(workspace.read(cx).is_side_by_side());

            window.drag(point(px(200.), px(200.)), point(px(900.), px(200.)), cx);
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(700.));

            // Verify actual rendered sidebar width in side-by-side layout too.
            let side_by_side_btn_right = window.find("new-request-button").bounds().right();
            assert!(
                side_by_side_btn_right > px(650.) && side_by_side_btn_right <= px(700.),
                "expected side-by-side sidebar button right near 700px, got {side_by_side_btn_right:?}"
            );
        })
        .expect("verify side-by-side sidebar resize bounds");
    }

    #[gpui_kit::test]
    async fn sidebar_max_resize_updates_dynamically_when_window_resizes(cx: &mut TestAppContext) {
        let (_dir, window, workspace) = open_workspace_with_width(cx, px(1000.), px(700.));
        let split_state = workspace.read_with(cx, |view, _| view.root_split_state.clone());

        let settle_frames = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            for _ in 0..3 {
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                })
                .expect("render settle frame");
                cx.run_until_parked();
            }
        };

        // Grow the window to 1400px: max sidebar width should track 70% = 980px.
        cx.simulate_window_resize(window, size(px(1400.), px(700.)));
        settle_frames(cx);

        cx.update_window(window, |_, window, cx| {
            assert_eq!(split_state.read(cx).container_size(), px(1400.));
            split_state.update(cx, |state, cx| {
                state.resize_panel(0, px(1300.), window, cx);
            });
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(980.));
        })
        .expect("verify grown window 70% sidebar limit");

        // Shrink the window to 800px: sidebar should scale and clamp at 70% = 560px.
        cx.simulate_window_resize(window, size(px(800.), px(700.)));
        settle_frames(cx);

        cx.update_window(window, |_, window, cx| {
            assert_eq!(split_state.read(cx).container_size(), px(800.));
            assert_eq!(split_state.read(cx).sizes()[0], px(560.));
            split_state.update(cx, |state, cx| {
                state.resize_panel(0, px(750.), window, cx);
            });
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(560.));
        })
        .expect("verify shrunk window 70% sidebar limit");

        // Shrink the window to the app's minimum width (760px): 70% = 532px.
        cx.simulate_window_resize(window, size(px(760.), px(500.)));
        settle_frames(cx);

        cx.update_window(window, |_, window, cx| {
            assert_eq!(split_state.read(cx).container_size(), px(760.));
            split_state.update(cx, |state, cx| {
                state.resize_panel(0, px(700.), window, cx);
            });
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(532.));
        })
        .expect("verify minimum-width window 70% sidebar limit");
    }

    #[gpui_kit::test]
    async fn sidebar_max_resize_tracks_wide_and_narrow_windows(cx: &mut TestAppContext) {
        let (_wide_dir, wide_window, wide_workspace) =
            open_workspace_with_width(cx, px(1600.), px(700.));
        let wide_state = wide_workspace.read_with(cx, |view, _| view.root_split_state.clone());

        cx.update_window(wide_window, |_, window, cx| {
            wide_state.update(cx, |state, cx| {
                state.resize_panel(0, px(1500.), window, cx);
            });
            window.render_frame(cx);
            assert_eq!(wide_state.read(cx).sizes()[0], px(1120.));
        })
        .expect("verify wide viewport 70% sidebar limit");

        let (_narrow_dir, narrow_window, narrow_workspace) =
            open_workspace_with_width(cx, px(260.), px(500.));
        let narrow_state = narrow_workspace.read_with(cx, |view, _| view.root_split_state.clone());

        cx.update_window(narrow_window, |_, window, cx| {
            narrow_state.update(cx, |state, cx| {
                state.resize_panel(0, px(250.), window, cx);
            });
            window.render_frame(cx);
            assert!(narrow_state.read(cx).sizes()[0] <= SIDEBAR_MIN_WIDTH);
        })
        .expect("verify narrow viewport never panics or exceeds min clamp");
    }
}
