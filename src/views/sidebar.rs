//! Collection sidebar: request-name search (Enter/blur), quick new-request
//! action, and virtualized keyboard-navigable request list with context menus.

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, RenderOnce, SharedString, Styled as _, Subscription,
    WeakEntity, Window,
    assets::IconName as LucideIcon,
    base::StyledExt as _,
    component::{
        ActiveTheme as _, Icon, IconName, IndexPath, Selectable, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        list::{List, ListDelegate, ListEvent, ListItem, ListState},
        menu::{ContextMenuExt as _, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    div, rems,
};
use pakpos::models::Method;
use uuid::Uuid;

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        DeleteSelectedRequest, DuplicateSelectedRequest, NewRequest, RenameSelectedRequest,
        SIDEBAR_LIST_KEY_CONTEXT, WORKSPACE_KEY_CONTEXT, matches_request_search,
        method_shared_label,
    },
};

#[derive(Debug, Clone)]
pub(crate) enum SidebarEvent {
    NewRequest,
    SelectRequest(Uuid),
    RenameRequest(Uuid),
    DuplicateRequest(Uuid),
    CopyRequestAsCurl(Uuid),
    DeleteRequest(Uuid),
}

/// Stable element ID tuple for a sidebar request row.
pub(crate) const fn request_row_id(request_id: Uuid) -> (&'static str, usize) {
    ("request-row", request_id.as_u128() as usize)
}

#[derive(Clone)]
struct SidebarRow {
    id: Uuid,
    position: u32,
    method: Method,
    name: SharedString,
    accessible_name: SharedString,
}

struct VisibleRows {
    loading: bool,
    empty_message: &'static str,
    active_request: Option<Uuid>,
    rows: Vec<SidebarRow>,
}

fn method_badge_color(method: &Method, cx: &App) -> gpui_kit::Hsla {
    let theme = cx.theme();
    match method.as_str() {
        "GET" => theme.success,
        "POST" => theme.info,
        "PUT" | "PATCH" => theme.warning,
        "DELETE" => theme.danger,
        _ => theme.muted_foreground,
    }
}

/// Presentational HTTP method column badge with a fixed rem-scaled lane width.
#[derive(IntoElement)]
struct MethodBadge {
    method: Method,
}

impl MethodBadge {
    const fn new(method: Method) -> Self {
        Self { method }
    }
}

impl RenderOnce for MethodBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let badge_color = method_badge_color(&self.method, cx);
        let label = method_shared_label(&self.method);

        div()
            .w(rems(3.25))
            .flex_shrink_0()
            .font_family(mono_font)
            .text_xs()
            .font_semibold()
            .text_color(badge_color)
            .child(label)
    }
}

/// Virtualized sidebar request row wrapping [`ListItem`] with per-row context
/// actions while keeping [`Selectable`] compatibility for [`ListDelegate`].
#[derive(IntoElement)]
pub(crate) struct SidebarListItem {
    row: SidebarRow,
    selected: bool,
    secondary_selected: bool,
    weak_sidebar: WeakEntity<SidebarView>,
}

impl SidebarListItem {
    const fn new(row: SidebarRow, weak_sidebar: WeakEntity<SidebarView>) -> Self {
        Self {
            row,
            selected: false,
            secondary_selected: false,
            weak_sidebar,
        }
    }
}

impl Selectable for SidebarListItem {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn secondary_selected(mut self, selected: bool) -> Self {
        self.secondary_selected = selected;
        self
    }
}

impl RenderOnce for SidebarListItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let radius = theme.radius;
        let request_id = self.row.id;
        let menu_weak = self.weak_sidebar;

        ListItem::new(request_row_id(request_id))
            .selected(self.selected)
            .secondary_selected(self.secondary_selected)
            .accessibility_label(self.row.accessible_name)
            .rounded(radius)
            .context_menu(move |menu, _, cx| {
                let danger = cx.theme().danger;
                let w_rename = menu_weak.clone();
                let w_dup = menu_weak.clone();
                let w_curl = menu_weak.clone();
                let w_del = menu_weak.clone();
                menu.item(
                    PopupMenuItem::new("Rename…")
                        .icon(LucideIcon::Pencil)
                        .on_click(move |_, _, cx| {
                            let _ = w_rename.update(cx, |_, cx| {
                                cx.emit(SidebarEvent::RenameRequest(request_id));
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Duplicate")
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| {
                            let _ = w_dup.update(cx, |_, cx| {
                                cx.emit(SidebarEvent::DuplicateRequest(request_id));
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy as cURL")
                        .icon(IconName::SquareTerminal)
                        .on_click(move |_, _, cx| {
                            let _ = w_curl.update(cx, |_, cx| {
                                cx.emit(SidebarEvent::CopyRequestAsCurl(request_id));
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::element(move |_, cx| {
                        div().text_color(cx.theme().danger).child("Delete")
                    })
                    .icon(Icon::new(LucideIcon::Trash).text_color(danger))
                    .on_click(move |_, _, cx| {
                        let _ = w_del.update(cx, |_, cx| {
                            cx.emit(SidebarEvent::DeleteRequest(request_id));
                        });
                    }),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(MethodBadge::new(self.row.method))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(fg)
                            .child(self.row.name),
                    ),
            )
    }
}

/// Snapshot-backed [`ListDelegate`] powering the virtualized sidebar list.
///
/// Holds pre-filtered, pre-sorted [`SidebarRow`] snapshots so `render_item`
/// never reads external entities or clones/sorts the collection on paint frames.
pub(crate) struct RequestListDelegate {
    rows: Vec<SidebarRow>,
    empty_message: &'static str,
    loading: bool,
    weak_sidebar: WeakEntity<SidebarView>,
}

impl RequestListDelegate {
    const fn new(weak_sidebar: WeakEntity<SidebarView>) -> Self {
        Self {
            rows: Vec::new(),
            empty_message: "Select a collection to view requests.",
            loading: false,
            weak_sidebar,
        }
    }

    fn row_id_at(&self, ix: IndexPath) -> Option<Uuid> {
        self.rows.get(ix.row).map(|row| row.id)
    }

    fn index_of(&self, request_id: Uuid) -> Option<IndexPath> {
        self.rows
            .iter()
            .position(|row| row.id == request_id)
            .map(IndexPath::new)
    }
}

impl ListDelegate for RequestListDelegate {
    type Item = SidebarListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.rows.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let row = self.rows.get(ix.row)?.clone();
        Some(SidebarListItem::new(row, self.weak_sidebar.clone()))
    }

    fn loading(&self, _cx: &App) -> bool {
        self.loading
    }

    fn render_loading(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .px_3()
            .py_4()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(Spinner::new().small())
            .child("Loading collection…")
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        div()
            .w_full()
            .px_3()
            .py_4()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.empty_message)
    }

    fn set_selected_index(
        &mut self,
        _ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
    }
}

pub(crate) struct SidebarView {
    store: Entity<WorkspaceStore>,
    workspace_focus: FocusHandle,
    search_input: Entity<InputState>,
    list_state: Entity<ListState<RequestListDelegate>>,
    applied_search: String,
    last_session_revision: u64,
    last_loading: bool,
    last_active_request: Option<Uuid>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for SidebarView {}

impl SidebarView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        workspace_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search requests"));
        let weak_self = cx.entity().downgrade();
        let list_state = cx.new(|cx| {
            ListState::new(RequestListDelegate::new(weak_self), window, cx).searchable(false)
        });

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.apply_search(window, cx);
                }
            },
        );

        let list_sub = cx.subscribe_in(
            &list_state,
            window,
            |this, state, event: &ListEvent, window, cx| match event {
                ListEvent::Confirm(ix) => {
                    let row_id = state.read(cx).delegate().row_id_at(*ix);
                    state.update(cx, |list, cx| list.focus(window, cx));
                    if let Some(id) = row_id {
                        cx.emit(SidebarEvent::SelectRequest(id));
                    }
                }
                ListEvent::Cancel => {
                    this.sync_selected_row(window, cx);
                }
                ListEvent::Select(_) => {}
            },
        );

        let store_observe = cx.observe_in(&store, window, |this, store, window, cx| {
            let (revision, loading) = {
                let s = store.read(cx);
                (s.session_revision(), s.is_loading_collections())
            };
            if revision != this.last_session_revision || loading != this.last_loading {
                this.last_session_revision = revision;
                this.last_loading = loading;
                this.sync_list(window, cx);
            }
        });

        let store_events = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| {
                if matches!(event, WorkspaceEvent::CollectionOpened) {
                    this.applied_search.clear();
                    this.search_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    this.sync_list(window, cx);
                }
            },
        );

        let (initial_revision, initial_loading) = {
            let s = store.read(cx);
            (s.session_revision(), s.is_loading_collections())
        };

        let mut view = Self {
            store,
            workspace_focus,
            search_input,
            list_state,
            applied_search: String::new(),
            last_session_revision: initial_revision,
            last_loading: initial_loading,
            last_active_request: None,
            _subscriptions: vec![search_sub, list_sub, store_observe, store_events],
        };
        view.sync_list(window, cx);
        view
    }

    fn apply_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.search_input.read(cx).value().trim().to_lowercase();
        if self.applied_search != next {
            self.applied_search = next;
            self.sync_list(window, cx);
        }
    }

    fn sync_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (revision, visible) = {
            let store = self.store.read(cx);
            (store.session_revision(), self.collect_visible_rows(store))
        };
        self.last_session_revision = revision;
        self.last_loading = visible.loading;
        let active_changed = visible.active_request != self.last_active_request;
        self.last_active_request = visible.active_request;
        self.list_state.update(cx, |list, cx| {
            let current_selected = list.selected_index();
            let active_ix = {
                let delegate = list.delegate_mut();
                delegate.loading = visible.loading;
                delegate.empty_message = visible.empty_message;
                delegate.rows = visible.rows;
                let current_valid =
                    current_selected.is_some_and(|ix| delegate.row_id_at(ix).is_some());
                (active_changed || !current_valid)
                    .then(|| visible.active_request.and_then(|id| delegate.index_of(id)))
            };
            if let Some(ix) = active_ix {
                list.set_selected_index(ix, window, cx);
            }
            cx.notify();
        });
    }

    fn sync_selected_row(&self, window: &mut Window, cx: &mut Context<Self>) {
        let active_request = self.store.read(cx).active_request_id();
        self.list_state.update(cx, |list, cx| {
            let active_ix = active_request.and_then(|id| list.delegate().index_of(id));
            list.set_selected_index(active_ix, window, cx);
            cx.notify();
        });
    }

    fn selected_request_id(&self, cx: &App) -> Option<Uuid> {
        let list = self.list_state.read(cx);
        list.selected_index()
            .and_then(|ix| list.delegate().row_id_at(ix))
            .or_else(|| self.store.read(cx).active_request_id())
    }

    fn emit_for_selected(
        &self,
        event: fn(Uuid) -> SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.has_active_dialog(cx)
            && let Some(id) = self.selected_request_id(cx)
        {
            cx.emit(event(id));
        }
    }

    fn collect_visible_rows(&self, store: &WorkspaceStore) -> VisibleRows {
        if store.is_loading_collections() {
            return VisibleRows {
                loading: true,
                empty_message: "Loading collection…",
                active_request: None,
                rows: Vec::new(),
            };
        }
        let Some(session) = store.session() else {
            return VisibleRows {
                loading: false,
                empty_message: "Select a collection to view requests.",
                active_request: None,
                rows: Vec::new(),
            };
        };
        let mut rows: Vec<SidebarRow> = session
            .request_items()
            .filter(|item| matches_request_search(item.name, &self.applied_search))
            .map(|item| SidebarRow {
                id: item.id,
                position: item.position,
                accessible_name: format!("{} {}", item.method.as_str(), item.name).into(),
                method: item.method.clone(),
                name: SharedString::from(item.name.to_owned()),
            })
            .collect();
        rows.sort_unstable_by_key(|row| row.position);
        let empty_message = if self.applied_search.is_empty() {
            "No requests yet. Use + to create an HTTP request."
        } else {
            "No requests match this search."
        };
        VisibleRows {
            loading: false,
            empty_message,
            active_request: session.active_request(),
            rows,
        }
    }

    #[cfg(test)]
    pub(crate) const fn search_input(&self) -> &Entity<InputState> {
        &self.search_input
    }

    #[cfg(test)]
    pub(crate) const fn list_state(&self) -> &Entity<ListState<RequestListDelegate>> {
        &self.list_state
    }
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().sidebar;
        let workspace_focus = self.workspace_focus.clone();

        v_flex()
            .size_full()
            .bg(bg)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .p_3()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search_input)
                                .id("sidebar-search")
                                .aria_label("Search request names"),
                        ),
                    )
                    .child(
                        Button::new("new-request-button")
                            .outline()
                            .icon(IconName::Plus)
                            .tooltip_with_action(
                                "Create HTTP request",
                                &NewRequest,
                                Some(WORKSPACE_KEY_CONTEXT),
                            )
                            .accessibility_label("Create HTTP request")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SidebarEvent::NewRequest);
                            })),
                    ),
            )
            .child(
                div()
                    .id("sidebar-request-list")
                    .key_context(SIDEBAR_LIST_KEY_CONTEXT)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_action(cx.listener(|this, _: &RenameSelectedRequest, window, cx| {
                        this.emit_for_selected(SidebarEvent::RenameRequest, window, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &DuplicateSelectedRequest, window, cx| {
                            this.emit_for_selected(SidebarEvent::DuplicateRequest, window, cx);
                        }),
                    )
                    .on_action(cx.listener(|this, _: &DeleteSelectedRequest, window, cx| {
                        this.emit_for_selected(SidebarEvent::DeleteRequest, window, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        menu.action_context(workspace_focus.clone()).item(
                            PopupMenuItem::new("New HTTP request")
                                .icon(IconName::Plus)
                                .action(Box::new(NewRequest)),
                        )
                    })
                    .child(List::new(&self.list_state).px_3().pb_3().size_full()),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::Duration};

    use gpui_kit::{
        Bounds, ScrollDelta, TestAppContext, WindowBounds, WindowOptions, point, px, size,
        test::{TestAppContextExt as _, TestWindowExt as _},
    };
    use pakpos::{
        collections::{CollectionRequest, CollectionSummary},
        models::Request,
        storage::CollectionStore,
    };

    use super::*;
    use crate::store::StoreTarget;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("pakpos-sidebar-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_virtualized_list_fills_bottom(window: &mut Window, cx: &mut App, ids: &[Uuid]) {
        window.render_frame(cx);
        assert!(window.try_find("sidebar-search").is_some());
        assert!(window.try_find("new-request-button").is_some());

        let viewport_bottom = window.viewport_size().height;
        let mut mounted_count = 0usize;
        let mut visible_in_bottom_band = false;
        for &id in ids {
            if let Some(row) = window.try_find(request_row_id(id)) {
                mounted_count += 1;
                let bounds = row.bounds();
                if row.visible() && bounds.bottom() > viewport_bottom - px(32.) {
                    visible_in_bottom_band = true;
                }
            }
        }
        assert!(
            mounted_count < ids.len(),
            "virtualized sidebar should not mount all {} rows in a short viewport (mounted {mounted_count})",
            ids.len()
        );
        assert!(
            visible_in_bottom_band,
            "expected a visible request row near the bottom edge {viewport_bottom:?} without a status footer"
        );
    }

    #[gpui_kit::test]
    async fn sidebar_request_list_virtualizes_and_fills_bottom_without_status_footer(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let dir = TempDir::new();
        let db_path = dir.0.join("pakpos.sqlite3");
        let collection = CollectionSummary::new("Personal");
        let seeded_requests: Vec<CollectionRequest> = (0..30u32)
            .map(|ix| {
                CollectionRequest::new(
                    collection.id,
                    format!("Request {ix:02}"),
                    ix,
                    Request::default(),
                )
            })
            .collect();
        let seeded_ids: Vec<Uuid> = seeded_requests.iter().map(|req| req.summary.id).collect();
        {
            let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
            let summaries: Vec<_> = seeded_requests
                .iter()
                .map(|req| req.summary.clone())
                .collect();
            db.save_collection(&collection, &summaries, &seeded_requests, &[])
                .expect("save seeded collection");
        }

        let window_height = px(240.);
        let (window, store) = cx.update(|cx| {
            gpui_kit::init(cx);
            let bounds = Bounds::centered(None, size(px(300.), window_height), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let store = cx.new(|_| WorkspaceStore::new(StoreTarget::Path(db_path.clone())));
            let store_for_view = store.clone();
            let (window, _sidebar) = gpui_kit::open_window(options, cx, |window, cx| {
                window.activate_window();
                let focus = cx.focus_handle();
                cx.new(|cx| SidebarView::new(store_for_view, focus, window, cx))
            })
            .expect("open headless sidebar window");
            store.update(cx, WorkspaceStore::refresh_collections);
            (window, store)
        });

        cx.wait_for(window, Duration::from_secs(5), {
            let store = store.clone();
            move |_, cx| {
                let s = store.read(cx);
                s.active_collection_name() == Some("Personal") && !s.is_collection_busy()
            }
        })
        .await;

        cx.update_window(window, |_, window, cx| {
            assert_virtualized_list_fills_bottom(window, cx, &seeded_ids);
        })
        .expect("inspect initial virtualized sidebar layout");

        // Create and autosave a new request, then confirm scrolling reveals it at the bottom.
        cx.update(|cx| {
            store.update(cx, |store, cx| store.add_request(None, cx));
        });
        cx.wait_for(window, Duration::from_secs(5), {
            let store = store.clone();
            move |_, cx| {
                let s = store.read(cx);
                !s.is_collection_busy()
                    && !s.is_dirty()
                    && s.session()
                        .is_some_and(|session| session.request_items().count() == 31)
            }
        })
        .await;

        let new_id = store
            .read_with(cx, |store, _| store.active_request_id())
            .expect("created request id");
        let mut all_ids = seeded_ids;
        all_ids.push(new_id);

        cx.update_window(window, |_, window, cx| {
            assert_virtualized_list_fills_bottom(window, cx, &all_ids);
            window.scroll(
                request_row_id(all_ids[0]),
                ScrollDelta::Pixels(point(px(0.), px(-2400.))),
                cx,
            );
            window.render_frame(cx);
            let last_row = window.find(request_row_id(new_id));
            assert!(
                last_row.visible(),
                "scrolling to the end should render and show the newly created row"
            );
        })
        .expect("inspect virtualized sidebar layout after autosave and scroll");
    }
}
