//! Top-level GPUI window view composing header, sidebar, request editor,
//! response viewer, keyboard shortcuts, theme synchronization, and close-flush
//! coordination.

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Window,
    component::{
        ActiveTheme as _, Theme, WindowExt as _, h_resizable, resizable_panel, v_flex, v_resizable,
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

pub struct WorkspaceView {
    store: Entity<WorkspaceStore>,
    header: Entity<HeaderBarView>,
    sidebar: Entity<SidebarView>,
    request_pane: Entity<RequestPaneView>,
    response_pane: Entity<ResponsePaneView>,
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
        let focus_handle = cx.focus_handle();

        let mut subscriptions = Vec::new();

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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                        .child(
                            resizable_panel()
                                .size(px(260.))
                                .size_range(px(200.)..px(440.))
                                .child(self.sidebar.clone()),
                        )
                        .child(resizable_panel().child(main_split)),
                ),
            )
    }
}
