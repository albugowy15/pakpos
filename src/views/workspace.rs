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
    store::{
        ExportCollectionRequest, ImportCollectionRequest, PendingTransition, WorkspaceEvent,
        WorkspaceStore,
    },
    views::{
        FocusCollections, NewCollection, NewFolder, NewRequest, OpenVariables, SendRequest,
        TOAST_PLACEMENT, WORKSPACE_KEY_CONTEXT,
        dialogs::{
            ExportDialogMetadata, open_create_collection_dialog, open_create_folder_dialog,
            open_delete_folder_dialog, open_delete_request_dialog, open_export_collection_dialog,
            open_import_collection_dialog, open_rename_folder_dialog, open_rename_request_dialog,
            prompt_export_file,
        },
        header::{HeaderBarView, HeaderEvent},
        push_toast,
        request_pane::{RequestPaneEvent, RequestPaneView},
        response_pane::ResponsePaneView,
        sidebar::{SidebarEvent, SidebarView},
        variables_sheet::open_variables_sheet,
    },
};

const SIDEBAR_INITIAL_WIDTH_REMS: f32 = 16.25;
const SIDEBAR_MIN_WIDTH_REMS: f32 = 12.5;
const SIDEBAR_MAX_WIDTH_RATIO: f32 = 0.70;
const REQUEST_PANE_MIN_WIDTH_REMS: f32 = 17.5;
const RESPONSE_PANE_MIN_WIDTH_REMS: f32 = 15.0;
const REQUEST_PANE_INITIAL_HEIGHT_REMS: f32 = 21.875;
const REQUEST_PANE_MIN_HEIGHT_REMS: f32 = 12.5;
const RESPONSE_PANE_MIN_HEIGHT_REMS: f32 = 11.25;

#[cfg(test)]
const SIDEBAR_INITIAL_WIDTH: Pixels = px(260.);
#[cfg(test)]
const SIDEBAR_MIN_WIDTH: Pixels = px(200.);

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
fn sidebar_size_range(available_width: Pixels, min_width: Pixels) -> Range<Pixels> {
    let raw_max = available_width * SIDEBAR_MAX_WIDTH_RATIO;
    let max_width = if raw_max.as_f32().is_finite() {
        raw_max.max(min_width)
    } else {
        min_width
    };
    min_width..max_width
}

pub struct WorkspaceView {
    store: Entity<WorkspaceStore>,
    header: Entity<HeaderBarView>,
    sidebar: Entity<SidebarView>,
    request_pane: Entity<RequestPaneView>,
    response_pane: Entity<ResponsePaneView>,
    root_split_state: Entity<ResizableState>,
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
        if cx.theme().notification.placement != TOAST_PLACEMENT {
            Theme::update(cx, |theme| {
                theme.notification.placement = TOAST_PLACEMENT;
            });
        }

        let focus_handle = cx.focus_handle();
        let header =
            cx.new(|cx| HeaderBarView::new(store.clone(), focus_handle.clone(), window, cx));
        let sidebar =
            cx.new(|cx| SidebarView::new(store.clone(), focus_handle.clone(), window, cx));
        let request_pane = cx.new(|cx| RequestPaneView::new(store.clone(), window, cx));
        let response_pane = cx.new(|cx| ResponsePaneView::new(store.clone(), window, cx));
        let root_split_state = cx.new(|_| ResizableState::default());

        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            weak.update(cx, |this, cx| this.handle_window_close(cx))
                .unwrap_or(true)
        });

        let subscriptions = Self::wire_subscriptions(
            &store,
            &header,
            &sidebar,
            &request_pane,
            &root_split_state,
            window,
            cx,
        );

        store.update(cx, WorkspaceStore::refresh_collections);
        focus_handle.focus(window, cx);

        Self {
            store,
            header,
            sidebar,
            request_pane,
            response_pane,
            root_split_state,
            allow_close: false,
            focus_handle,
            _subscriptions: subscriptions,
        }
    }

    fn wire_subscriptions(
        store: &Entity<WorkspaceStore>,
        header: &Entity<HeaderBarView>,
        sidebar: &Entity<SidebarView>,
        request_pane: &Entity<RequestPaneView>,
        root_split_state: &Entity<ResizableState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let request_pane_for_theme = request_pane.clone();
        vec![
            cx.observe(root_split_state, |_, _, cx| cx.notify()),
            window.observe_window_appearance(move |window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
                request_pane_for_theme.update(cx, RequestPaneView::refresh_variable_decorations);
            }),
            cx.on_focus_lost(window, |this, window, cx| {
                let target = window
                    .focus_lost_restore_target(cx)
                    .unwrap_or_else(|| this.focus_handle.clone());
                target.focus(window, cx);
            }),
            cx.subscribe_in(store, window, |this, _, event, window, cx| {
                this.handle_store_event(event, window, cx);
            }),
            cx.subscribe_in(header, window, |this, _, event, window, cx| {
                this.handle_header_event(event, window, cx);
            }),
            cx.subscribe_in(sidebar, window, |this, _, event, window, cx| {
                this.handle_sidebar_event(event, window, cx);
            }),
            cx.subscribe_in(request_pane, window, |this, _, event, window, cx| {
                this.handle_request_pane_event(event, window, cx);
            }),
        ]
    }

    fn handle_store_event(
        &mut self,
        event: &WorkspaceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WorkspaceEvent::LayoutChanged => cx.notify(),
            WorkspaceEvent::Toast { message, is_error } => {
                push_toast(window, cx, message.clone(), *is_error);
            }
            WorkspaceEvent::CopyToClipboard { text, toast } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                push_toast(window, cx, toast.clone(), false);
            }
            WorkspaceEvent::OpenCreateCollectionDialog => {
                self.open_create_collection(window, cx);
            }
            WorkspaceEvent::ReadyToClose => {
                self.allow_close = true;
                window.remove_window();
            }
            WorkspaceEvent::CollectionsUpdated
            | WorkspaceEvent::CollectionOpened
            | WorkspaceEvent::FolderCreated(_)
            | WorkspaceEvent::RequestActivated(_)
            | WorkspaceEvent::ResponseUpdated
            | WorkspaceEvent::VariablesUpdated => {}
        }
    }

    fn handle_header_event(
        &self,
        event: &HeaderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            HeaderEvent::ImportCollection => {
                let _ = Self::open_import_collection(window, cx);
            }
            HeaderEvent::ExportCollection => {
                let _ = self.open_export_collection(window, cx);
            }
            HeaderEvent::OpenVariables => {
                self.toggle_variables_sheet(window, cx);
            }
            HeaderEvent::SelectCollection(collection) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.flush_and_transition(
                        active,
                        PendingTransition::LoadCollection(collection.clone()),
                        cx,
                    );
                });
            }
            HeaderEvent::CloseWindow => {
                if self.handle_window_close(cx) {
                    window.remove_window();
                }
            }
        }
    }

    fn handle_sidebar_event(
        &self,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::NewRequest(folder_id) => {
                self.trigger_new_request_in_folder(*folder_id, cx);
            }
            SidebarEvent::SelectRequest(id) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.select_request(*id, active, cx);
                });
            }
            SidebarEvent::RenameRequest(id) => self.open_rename_request(*id, window, cx),
            SidebarEvent::DuplicateRequest(id) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.duplicate_request(*id, active, cx);
                });
            }
            SidebarEvent::CopyRequestAsCurl(id) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.copy_request_as_curl(*id, active, cx);
                });
            }
            SidebarEvent::DeleteRequest(id) => self.open_delete_request(*id, window, cx),
            SidebarEvent::RenameFolder(id) => self.open_rename_folder(*id, window, cx),
            SidebarEvent::DuplicateFolder(id) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.duplicate_folder(*id, active, cx);
                });
            }
            SidebarEvent::DeleteFolder(id) => self.open_delete_folder(*id, window, cx),
            SidebarEvent::MoveRequestToFolder {
                request_id,
                target_folder_id,
            } => {
                self.store.update(cx, |store, cx| {
                    store.move_request_to_folder(*request_id, *target_folder_id, cx);
                });
            }
        }
    }

    fn handle_request_pane_event(
        &self,
        event: &RequestPaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RequestPaneEvent::AutosaveRequested => {
                if let Some(request) = self.capture_editor_if_active(cx) {
                    self.store.update(cx, |store, cx| {
                        store.capture_and_autosave(request, cx);
                    });
                }
            }
            RequestPaneEvent::BodyModeChanged(mode) => {
                let active = self.capture_editor_if_active(cx);
                self.store.update(cx, |store, cx| {
                    store.flush_and_transition(
                        active,
                        PendingTransition::SwitchBodyMode(*mode),
                        cx,
                    );
                });
            }
            RequestPaneEvent::SendRequested => {
                if !window.has_active_dialog(cx) {
                    self.trigger_send(cx);
                }
            }
            RequestPaneEvent::CopyCurl => self.trigger_copy_curl(cx),
            RequestPaneEvent::PasteCurl => self.trigger_paste_curl(window, cx),
            RequestPaneEvent::OpenVariables => self.toggle_variables_sheet(window, cx),
        }
    }

    fn capture_editor_if_active(&self, cx: &gpui_kit::App) -> Option<pakpos::models::Request> {
        self.store
            .read(cx)
            .active_request_id()
            .map(|_| self.request_pane.read(cx).collect_request(cx))
    }

    fn handle_window_close(&self, cx: &mut Context<Self>) -> bool {
        if self.allow_close {
            self.store.update(cx, WorkspaceStore::cancel_request);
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

    fn trigger_send(&self, cx: &mut Context<Self>) {
        let request = self.request_pane.read(cx).collect_request(cx);
        self.store.update(cx, |store, cx| {
            store.send_request(request, cx);
        });
    }

    fn trigger_new_collection(&self, cx: &mut Context<Self>) {
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.flush_and_transition(active, PendingTransition::CreateCollection, cx);
        });
    }

    fn trigger_new_request(&self, cx: &mut Context<Self>) {
        self.trigger_new_request_in_folder(None, cx);
    }

    fn trigger_new_request_in_folder(&self, folder_id: Option<Uuid>, cx: &mut Context<Self>) {
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.add_request_in_folder(folder_id, active, cx);
        });
    }

    fn trigger_copy_curl(&self, cx: &mut Context<Self>) {
        let request = self.request_pane.read(cx).collect_request(cx);
        self.store.update(cx, |store, cx| {
            store.export_current_as_curl(&request, cx);
            if store.active_request_id().is_some() {
                store.capture_and_autosave(request, cx);
            }
        });
    }

    fn toggle_variables_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_sheet(cx) {
            window.close_sheet(cx);
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        if self.store.read(cx).active_collection_id().is_none() {
            push_toast(window, cx, "Create or select a collection first.", true);
            return;
        }
        let _ = open_variables_sheet(self.store.clone(), window, cx);
    }

    fn trigger_paste_curl(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            push_toast(window, cx, "The clipboard has no text.", true);
            return;
        };
        let active = self.capture_editor_if_active(cx);
        self.store.update(cx, |store, cx| {
            store.import_curl(&text, active, cx);
        });
    }

    fn open_import_collection(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::views::import_dialog::ImportCollectionDialogView> {
        let weak = cx.entity().downgrade();
        open_import_collection_dialog(window, cx, move |spec, options, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                let active = this.capture_editor_if_active(cx);
                this.store.update(cx, |store, cx| {
                    store.flush_and_transition(
                        active,
                        PendingTransition::ImportCollection(ImportCollectionRequest::Prepared {
                            spec,
                            options,
                        }),
                        cx,
                    );
                });
            });
        })
    }

    fn open_export_collection(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::views::export_dialog::ExportCollectionDialogView>> {
        let (collection_name, request_count, folder_count, variable_count, secret_variable_count) = {
            let store = self.store.read(cx);
            let Some(name) = store.active_collection_name().map(str::to_owned) else {
                push_toast(window, cx, "Create or select a collection first.", true);
                return None;
            };
            (
                name,
                store.active_collection_request_count(),
                store.active_collection_folder_count(),
                store.active_variable_count(),
                store.active_secret_variable_count(),
            )
        };
        let weak = cx.entity().downgrade();
        Some(open_export_collection_dialog(
            ExportDialogMetadata {
                collection_name,
                request_count,
                folder_count,
                variable_count,
                secret_variable_count,
            },
            window,
            cx,
            move |format, encoding, include_secrets, suggested, window, cx| {
                let _ = weak.update(cx, |_, cx| {
                    prompt_export_file(&suggested, window, cx, move |this, destination, _, cx| {
                        let active = this.capture_editor_if_active(cx);
                        this.store.update(cx, |store, cx| {
                            store.flush_and_transition(
                                active,
                                PendingTransition::ExportCollection(ExportCollectionRequest {
                                    destination,
                                    format,
                                    encoding,
                                    include_secrets,
                                }),
                                cx,
                            );
                        });
                    });
                });
            },
        ))
    }

    fn open_create_collection(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        open_create_collection_dialog(window, cx, move |name, _, cx| {
            store.update(cx, |store, cx| store.create_collection(&name, cx));
        });
    }

    fn open_create_folder(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.read(cx).active_collection_id().is_none() {
            push_toast(window, cx, "Create or select a collection first.", true);
            return;
        }
        let store = self.store.clone();
        open_create_folder_dialog(window, cx, move |name, _, cx| {
            store.update(cx, |store, cx| store.add_folder(&name, cx));
        });
    }

    fn open_rename_folder(&self, folder_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current_name) = self
            .store
            .read(cx)
            .folder_name(folder_id)
            .map(str::to_owned)
        else {
            return;
        };
        let store = self.store.clone();
        open_rename_folder_dialog(current_name, window, cx, move |new_name, _, cx| {
            store.update(cx, |store, cx| {
                store.rename_folder(folder_id, &new_name, cx);
            });
        });
    }

    fn open_delete_folder(&self, folder_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let (folder_name, request_count) = {
            let store = self.store.read(cx);
            let Some(name) = store.folder_name(folder_id).map(str::to_owned) else {
                return;
            };
            (name, store.folder_request_count(folder_id))
        };
        let weak = cx.entity().downgrade();
        open_delete_folder_dialog(&folder_name, request_count, window, cx, move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                let active = this.capture_editor_if_active(cx);
                this.store.update(cx, |store, cx| {
                    store.remove_folder(folder_id, active, cx);
                });
            });
        });
    }

    fn open_rename_request(&self, request_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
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
                store.rename_request(request_id, &new_name, cx);
            });
        });
    }

    fn open_delete_request(&self, request_id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request_name) = self
            .store
            .read(cx)
            .request_name(request_id)
            .map(str::to_owned)
        else {
            return;
        };
        let weak = cx.entity().downgrade();
        open_delete_request_dialog(&request_name, window, cx, move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                let active = this.capture_editor_if_active(cx);
                this.store.update(cx, |store, cx| {
                    store.remove_request(request_id, active, cx);
                });
            });
        });
    }

    #[cfg(test)]
    pub(crate) const fn store(&self) -> &Entity<WorkspaceStore> {
        &self.store
    }

    #[cfg(test)]
    pub(crate) const fn header(&self) -> &Entity<HeaderBarView> {
        &self.header
    }

    #[cfg(test)]
    pub(crate) const fn sidebar(&self) -> &Entity<SidebarView> {
        &self.sidebar
    }

    #[cfg(test)]
    pub(crate) const fn request_pane(&self) -> &Entity<RequestPaneView> {
        &self.request_pane
    }

    #[cfg(test)]
    pub(crate) const fn response_pane(&self) -> &Entity<ResponsePaneView> {
        &self.response_pane
    }

    #[cfg(test)]
    pub(crate) fn is_side_by_side(&self, cx: &gpui_kit::App) -> bool {
        self.store.read(cx).is_side_by_side()
    }

    #[cfg(test)]
    pub(crate) fn open_import_collection_dialog_for_test(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::views::import_dialog::ImportCollectionDialogView> {
        Self::open_import_collection(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn open_export_collection_dialog_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::views::export_dialog::ExportCollectionDialogView>> {
        self.open_export_collection(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn open_rename_request_dialog_for_test(
        &self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_rename_request(request_id, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn open_delete_request_dialog_for_test(
        &self,
        request_id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_delete_request(request_id, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn request_close_for_test(&self, cx: &mut Context<Self>) -> bool {
        self.handle_window_close(cx)
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rem_size = window.rem_size();
        let sidebar_initial = rem_size * SIDEBAR_INITIAL_WIDTH_REMS;
        let sidebar_min = rem_size * SIDEBAR_MIN_WIDTH_REMS;
        let sidebar_range = sidebar_size_range(
            available_root_split_width(
                self.root_split_state.read(cx).container_size(),
                window.viewport_size().width,
            ),
            sidebar_min,
        );

        let main_split = if self.store.read(cx).is_side_by_side() {
            h_resizable("main-split-horizontal")
                .child(
                    resizable_panel()
                        .size_range((rem_size * REQUEST_PANE_MIN_WIDTH_REMS)..Pixels::MAX)
                        .child(self.request_pane.clone()),
                )
                .child(
                    resizable_panel()
                        .size_range((rem_size * RESPONSE_PANE_MIN_WIDTH_REMS)..Pixels::MAX)
                        .child(self.response_pane.clone()),
                )
        } else {
            v_resizable("main-split-vertical")
                .child(
                    resizable_panel()
                        .size(rem_size * REQUEST_PANE_INITIAL_HEIGHT_REMS)
                        .size_range((rem_size * REQUEST_PANE_MIN_HEIGHT_REMS)..Pixels::MAX)
                        .child(self.request_pane.clone()),
                )
                .child(
                    resizable_panel()
                        .size_range((rem_size * RESPONSE_PANE_MIN_HEIGHT_REMS)..Pixels::MAX)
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
                    this.trigger_new_collection(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewRequest, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.trigger_new_request(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_create_folder(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenVariables, window, cx| {
                this.toggle_variables_sheet(window, cx);
            }))
            .child(self.header.clone())
            .child(
                gpui_kit::div().flex_1().min_h_0().w_full().child(
                    h_resizable("workspace-root-split")
                        .with_state(&self.root_split_state)
                        .child(
                            resizable_panel()
                                .size(sidebar_initial)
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
    use std::{fs, path::PathBuf, time::Duration};

    use gpui_kit::{
        Anchor, AnyWindowHandle, AppContext as _, Bounds, Entity, Role, TestAppContext,
        WindowBounds, WindowOptions,
        component::{ActiveTheme as _, Theme, ThemeMode, WindowExt as _},
        point, px, size,
        test::{TestQueryExt as _, TestWindowExt as _},
    };
    use pakpos::{
        collections::CollectionSummary,
        models::{Method, Request, RequestBody},
        storage::{CollectionStore, CollectionWrite},
    };
    use uuid::Uuid;

    use super::{
        SIDEBAR_INITIAL_WIDTH, SIDEBAR_MIN_WIDTH, WorkspaceView, available_root_split_width,
        sidebar_size_range,
    };
    use crate::{
        store::{StoreTarget, WorkspaceStore},
        views::{push_toast, register_keybindings},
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
                .save_collection(
                    &CollectionSummary::new("Personal"),
                    CollectionWrite::default(),
                )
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
        assert_eq!(
            sidebar_size_range(px(1000.), SIDEBAR_MIN_WIDTH),
            SIDEBAR_MIN_WIDTH..px(700.)
        );
        assert_eq!(
            sidebar_size_range(px(760.), SIDEBAR_MIN_WIDTH),
            SIDEBAR_MIN_WIDTH..px(532.)
        );
        assert_eq!(
            sidebar_size_range(px(1600.), SIDEBAR_MIN_WIDTH),
            SIDEBAR_MIN_WIDTH..px(1120.)
        );
        assert_eq!(
            sidebar_size_range(px(2560.), SIDEBAR_MIN_WIDTH),
            SIDEBAR_MIN_WIDTH..px(1792.)
        );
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
            let range = sidebar_size_range(width, SIDEBAR_MIN_WIDTH);
            assert_eq!(
                range,
                SIDEBAR_MIN_WIDTH..SIDEBAR_MIN_WIDTH,
                "unexpected range for width {width:?}"
            );
            assert!(range.start <= range.end);
        }

        let just_above_threshold = sidebar_size_range(px(300.), SIDEBAR_MIN_WIDTH);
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
    fn sidebar_resizes_up_to_70_percent_in_stacked_and_side_by_side_layouts(
        cx: &mut TestAppContext,
    ) {
        let (_dir, window, workspace) = open_workspace_with_width(cx, px(1000.), px(700.));
        let split_state = workspace.read_with(cx, |view, _| view.root_split_state.clone());

        cx.update_window(window, |_, window, cx| {
            let sizes = split_state.read(cx).sizes().clone();
            assert_eq!(sizes[0], SIDEBAR_INITIAL_WIDTH);
            assert_eq!(split_state.read(cx).container_size(), px(1000.));

            let initial_btn_right = window.find("sidebar-more-button").bounds().right();
            assert!(
                initial_btn_right <= SIDEBAR_INITIAL_WIDTH,
                "initial button right {initial_btn_right:?} should fit inside initial sidebar"
            );

            // Drag the resize handle past 70%: should clamp cleanly at 700px (70%).
            window.drag(point(px(260.), px(200.)), point(px(900.), px(200.)), cx);
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(700.));

            // Confirm the laid-out sidebar actually expanded to ~700px (not stuck at 440px).
            let expanded_btn_right = window.find("sidebar-more-button").bounds().right();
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
            assert!(workspace.read(cx).is_side_by_side(cx));

            window.drag(point(px(200.), px(200.)), point(px(900.), px(200.)), cx);
            window.render_frame(cx);
            assert_eq!(split_state.read(cx).sizes()[0], px(700.));

            // Verify actual rendered sidebar width in side-by-side layout too.
            let side_by_side_btn_right = window.find("sidebar-more-button").bounds().right();
            assert!(
                side_by_side_btn_right > px(650.) && side_by_side_btn_right <= px(700.),
                "expected side-by-side sidebar button right near 700px, got {side_by_side_btn_right:?}"
            );
        })
        .expect("verify side-by-side sidebar resize bounds");
    }

    #[gpui_kit::test]
    fn sidebar_max_resize_updates_dynamically_when_window_resizes(cx: &mut TestAppContext) {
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
    fn sidebar_max_resize_tracks_wide_and_narrow_windows(cx: &mut TestAppContext) {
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

    fn settle_toast_frames(cx: &mut TestAppContext, window: AnyWindowHandle) {
        // Measure the toast on the first frame, then advance past the 400ms
        // enter animation and spring settle time (staying well under the 5s
        // auto-hide timeout).
        for step_ms in [0, 200, 400, 400] {
            if step_ms > 0 {
                cx.background_executor
                    .advance_clock(Duration::from_millis(step_ms));
            }
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
            })
            .expect("render toast settle frame");
            cx.run_until_parked();
        }
    }

    fn assert_toast_in_bottom_right_corner(window: &gpui_kit::Window, cx: &gpui_kit::App) {
        let viewport = window.viewport_size();
        let margins = &cx.theme().notification.margins;
        let toast = window.find("notification");
        let bounds = toast.bounds();

        assert!(toast.visible(), "toast should be visible");
        assert_eq!(toast.role(), Some(Role::Alert));
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "toast bounds should have non-zero size, got {bounds:?}"
        );
        assert!(
            bounds.left() >= px(0.)
                && bounds.center().x > viewport.width / 2.
                && bounds.right() <= viewport.width,
            "toast {bounds:?} should be in the right half of viewport {viewport:?}"
        );
        assert!(
            bounds.top() > viewport.height / 2. && bounds.bottom() <= viewport.height,
            "toast {bounds:?} should be in the bottom half of viewport {viewport:?}"
        );

        let expected_right = viewport.width - margins.right;
        let expected_bottom = viewport.height - margins.bottom;
        assert!(
            (bounds.right() - expected_right).abs() <= px(1.),
            "toast right edge {:?} should align with viewport right - margin {:?} (viewport {viewport:?})",
            bounds.right(),
            expected_right
        );
        assert!(
            (bounds.bottom() - expected_bottom).abs() <= px(1.),
            "toast bottom edge {:?} should align with viewport bottom - margin {:?} (viewport {viewport:?})",
            bounds.bottom(),
            expected_bottom
        );
    }

    #[gpui_kit::test]
    fn toast_notifications_render_in_bottom_right_corner_and_track_window_resize(
        cx: &mut TestAppContext,
    ) {
        let (_dir, window, workspace) = open_workspace_with_width(cx, px(1000.), px(700.));
        let store = workspace.read_with(cx, |view, _| view.store().clone());

        cx.update_window(window, |_, _, cx| {
            assert_eq!(cx.theme().notification.placement, Anchor::BottomRight);
        })
        .expect("verify bottom-right notification theme default");

        // Trigger an info toast through WorkspaceStore -> WorkspaceEvent::CopyToClipboard.
        let sample = Request {
            method: Method::GET,
            url: "https://api.example.test/health".to_owned(),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::None,
        };
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.export_current_as_curl(&sample, cx);
            });
        });
        settle_toast_frames(cx, window);

        cx.update_window(window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(window.find_all_by_role(Role::Alert).len(), 1);
            assert_toast_in_bottom_right_corner(window, cx);

            // Overlay must not block pointer interactions on workspace controls outside the toast.
            assert!(!workspace.read(cx).is_side_by_side(cx));
            window.click("layout-toggle", cx);
        })
        .expect("verify initial bottom-right toast placement and click workspace control");
        cx.run_until_parked();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(workspace.read(cx).is_side_by_side(cx));
            assert_toast_in_bottom_right_corner(window, cx);
        })
        .expect("verify workspace control click succeeded with toast visible");

        // Growing the window keeps the toast anchored to the new bottom-right corner.
        cx.simulate_window_resize(window, size(px(1400.), px(900.)));
        cx.run_until_parked();
        for _ in 0..3 {
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .expect("render resized frame");
            cx.run_until_parked();
        }
        cx.update_window(window, |_, window, cx| {
            assert_toast_in_bottom_right_corner(window, cx);
        })
        .expect("verify bottom-right toast after growing window");

        // Shrinking to the app's minimum window size and toggling dark mode keeps bottom-right placement intact.
        cx.update(|cx| Theme::change(ThemeMode::Dark, None, cx));
        cx.simulate_window_resize(window, size(px(760.), px(500.)));
        cx.run_until_parked();
        for _ in 0..3 {
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .expect("render shrunk dark-mode frame");
            cx.run_until_parked();
        }
        cx.update_window(window, |_, window, cx| {
            assert_eq!(cx.theme().notification.placement, Anchor::BottomRight);
            assert_toast_in_bottom_right_corner(window, cx);
        })
        .expect("verify bottom-right toast after shrinking window and switching theme");
    }

    #[gpui_kit::test]
    fn toast_notifications_support_info_error_replacement_and_dismissal(cx: &mut TestAppContext) {
        let (_dir, window, workspace) = open_workspace_with_width(cx, px(1000.), px(700.));
        let store = workspace.read_with(cx, |view, _| view.store().clone());

        // 1. Info toast displays in bottom-right corner.
        cx.update_window(window, |_, window, cx| {
            push_toast(window, cx, "Copied response.", false);
        })
        .expect("push info toast");
        settle_toast_frames(cx, window);

        let first_id = cx
            .update_window(window, |_, window, cx| {
                let notes = window.notifications(cx);
                assert_eq!(notes.len(), 1);
                assert_toast_in_bottom_right_corner(window, cx);
                notes[0].entity_id()
            })
            .expect("verify info toast");

        // 2. Error toast via WorkspaceEvent::Toast replaces the previous toast cleanly.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.import_curl("not-a-curl-command", None, cx);
            });
        });
        settle_toast_frames(cx, window);

        let second_id = cx
            .update_window(window, |_, window, cx| {
                let notes = window.notifications(cx);
                assert_eq!(
                    notes.len(),
                    1,
                    "PakposToast marker must replace the prior toast instead of stacking"
                );
                assert_eq!(window.find_all_by_role(Role::Alert).len(), 1);
                assert_toast_in_bottom_right_corner(window, cx);
                notes[0].entity_id()
            })
            .expect("verify error toast replacement");
        assert_ne!(first_id, second_id);

        // 3. Manual dismissal via the toast close button removes it cleanly.
        cx.update_window(window, |_, window, cx| {
            window.hover("notification", cx);
            window.within("notification").click("close", cx);
        })
        .expect("click toast close button");

        cx.background_executor
            .advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.notifications(cx).is_empty(),
                "manual close should dismiss toast"
            );
            assert!(window.try_find("notification").is_none());
        })
        .expect("verify manual toast dismissal");

        // 4. Auto-dismiss removes a subsequent toast after its timeout elapses.
        cx.update_window(window, |_, window, cx| {
            push_toast(window, cx, "Request failed.", true);
        })
        .expect("push auto-hide error toast");
        settle_toast_frames(cx, window);

        // Move pointer away from the bottom-right toast so hover does not pause auto-hide.
        cx.update_window(window, |_, window, cx| {
            window.hover("layout-toggle", cx);
            assert_toast_in_bottom_right_corner(window, cx);
        })
        .expect("verify auto-hide toast visible in bottom-right");

        cx.background_executor.advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.notifications(cx).is_empty(),
                "toast should auto-dismiss after timeout"
            );
            assert!(window.try_find("notification").is_none());
        })
        .expect("verify auto-dismiss removes toast");
    }
}
