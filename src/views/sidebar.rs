//! Collection sidebar: request/folder search (Enter/blur), quick create and
//! folder-toggle menus, and virtualized keyboard-navigable `Tree` with context
//! menus and native drag-and-drop folder organization.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    Anchor, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, RenderOnce, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    assets::IconName as LucideIcon,
    base::StyledExt,
    component::{
        ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        list::ListItem,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
        tree::{TreeEntry, TreeEvent, TreeItem, TreeState, tree},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};
use pakpos::{
    models::Method,
    session::{CollectionSession, FolderListItem, RequestListItem},
};
use uuid::Uuid;

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        ActivateSidebarItem, DeleteSelectedSidebarItem, DuplicateSelectedSidebarItem, NewFolder,
        NewRequest, RenameSelectedSidebarItem, SIDEBAR_LIST_KEY_CONTEXT, matches_request_search,
        method_shared_label,
    },
};

#[derive(Debug, Clone)]
pub(crate) enum SidebarEvent {
    NewRequest(Option<Uuid>),
    SelectRequest(Uuid),
    RenameRequest(Uuid),
    DuplicateRequest(Uuid),
    CopyRequestAsCurl(Uuid),
    DeleteRequest(Uuid),
    RenameFolder(Uuid),
    DuplicateFolder(Uuid),
    DeleteFolder(Uuid),
    MoveRequestToFolder {
        request_id: Uuid,
        target_folder_id: Option<Uuid>,
    },
}

/// Stable element ID tuple for a sidebar request row.
pub(crate) const fn request_row_id(request_id: Uuid) -> (&'static str, usize) {
    ("request-row", request_id.as_u128() as usize)
}

/// Stable element ID tuple for a sidebar folder row.
pub(crate) const fn folder_row_id(folder_id: Uuid) -> (&'static str, usize) {
    ("folder-row", folder_id.as_u128() as usize)
}

fn folder_tree_id(folder_id: Uuid) -> SharedString {
    format!("folder:{folder_id}").into()
}

fn request_tree_id(request_id: Uuid) -> SharedString {
    format!("request:{request_id}").into()
}

fn parse_folder_tree_id(id: &str) -> Option<Uuid> {
    id.strip_prefix("folder:")
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

struct FolderNodeData {
    id: Uuid,
    name: SharedString,
    count_label: Option<SharedString>,
    accessible_name: SharedString,
}

struct RequestNodeData {
    id: Uuid,
    folder_id: Option<Uuid>,
    method: Method,
    name: SharedString,
    accessible_name: SharedString,
}

enum SidebarNodeData {
    Folder(FolderNodeData),
    Request(RequestNodeData),
}

#[derive(Clone, Copy)]
enum SelectedSidebarItem {
    Folder { id: Uuid, has_children: bool },
    Request(Uuid),
}

impl SidebarNodeData {
    const fn target(&self) -> SelectedSidebarItem {
        match self {
            Self::Folder(folder) => SelectedSidebarItem::Folder {
                id: folder.id,
                has_children: folder.count_label.is_some(),
            },
            Self::Request(row) => SelectedSidebarItem::Request(row.id),
        }
    }
}

struct SidebarTreeSnapshot {
    nodes: HashMap<SharedString, SidebarNodeData>,
    loading: bool,
    empty_message: &'static str,
    active_request: Option<Uuid>,
    is_empty: bool,
    has_expandable_folders: bool,
}

impl Default for SidebarTreeSnapshot {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            loading: false,
            empty_message: "Select a collection to view requests.",
            active_request: None,
            is_empty: true,
            has_expandable_folders: false,
        }
    }
}

#[derive(Clone)]
struct DraggedRequest {
    id: Uuid,
    folder_id: Option<Uuid>,
    method: Method,
    name: SharedString,
}

struct DragRequestPreview {
    method: Method,
    name: SharedString,
}

impl Render for DragRequestPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .max_w(rems(16.0))
            .rounded(theme.radius)
            .bg(theme.popover)
            .border_1()
            .border_color(theme.drag_border)
            .shadow_md()
            .child(MethodBadge::new(self.method.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme.popover_foreground)
                    .child(self.name.clone()),
            )
    }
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

fn render_folder_row(
    folder: &FolderNodeData,
    entry: &TreeEntry,
    tree_state: Entity<TreeState>,
    weak_sidebar: WeakEntity<SidebarView>,
    cx: &App,
) -> ListItem {
    let theme = cx.theme();
    let radius = theme.radius;
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let folder_id = folder.id;
    let has_children = folder.count_label.is_some();
    let is_expanded = entry.is_expanded() && has_children;
    let chevron = if is_expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let folder_icon = if is_expanded {
        IconName::FolderOpen
    } else {
        IconName::FolderClosed
    };
    let chevron_color = if has_children {
        muted_fg
    } else {
        muted_fg.opacity(0.45)
    };

    let drop_weak = weak_sidebar;
    ListItem::new(folder_row_id(folder_id))
        .rounded(radius)
        .accessibility_label(folder.accessible_name.clone())
        .on_click(move |_, window, cx| {
            tree_state.update(cx, |tree, cx| tree.focus(window, cx));
        })
        .can_drop(move |drag, _, _| {
            drag.downcast_ref::<DraggedRequest>()
                .is_some_and(|req| req.folder_id != Some(folder_id))
        })
        .drag_over::<DraggedRequest>(move |style, drag, _, cx| {
            if drag.folder_id == Some(folder_id) {
                style
            } else {
                let theme = cx.theme();
                style
                    .bg(theme.drop_target)
                    .border_1()
                    .border_color(theme.drag_border)
            }
        })
        .on_drop::<DraggedRequest>(move |drag, _, cx| {
            if drag.folder_id != Some(folder_id) {
                let _ = drop_weak.update(cx, |this, cx| {
                    this.expanded_folders.insert(folder_id);
                    cx.emit(SidebarEvent::MoveRequestToFolder {
                        request_id: drag.id,
                        target_folder_id: Some(folder_id),
                    });
                });
            }
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .w(rems(1.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(chevron).xsmall().text_color(chevron_color)),
                )
                .child(
                    Icon::new(folder_icon)
                        .small()
                        .flex_shrink_0()
                        .text_color(muted_fg),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(fg)
                        .child(folder.name.clone()),
                )
                .when_some(folder.count_label.clone(), |this, count| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(count),
                    )
                }),
        )
}

fn render_request_row(
    row: &RequestNodeData,
    entry: &TreeEntry,
    is_active: bool,
    tree_state: Entity<TreeState>,
    weak_sidebar: WeakEntity<SidebarView>,
    cx: &App,
) -> ListItem {
    let theme = cx.theme();
    let radius = theme.radius;
    let fg = theme.foreground;
    let request_id = row.id;
    let row_folder_id = row.folder_id;
    let click_weak = weak_sidebar.clone();
    let drop_weak = weak_sidebar;

    let drag_payload = DraggedRequest {
        id: request_id,
        folder_id: row_folder_id,
        method: row.method.clone(),
        name: row.name.clone(),
    };

    ListItem::new(request_row_id(request_id))
        .rounded(radius)
        .accessibility_label(row.accessible_name.clone())
        .when(entry.depth() > 0, |this| this.pl(rems(1.5)))
        .on_click(move |_, window, cx| {
            tree_state.update(cx, |tree, cx| tree.focus(window, cx));
            let _ = click_weak.update(cx, |_, cx| {
                cx.emit(SidebarEvent::SelectRequest(request_id));
            });
        })
        .on_drag(drag_payload, |drag, _, _, cx| {
            let method = drag.method.clone();
            let name = drag.name.clone();
            cx.new(|_| DragRequestPreview { method, name })
        })
        .can_drop(move |drag, _, _| {
            drag.downcast_ref::<DraggedRequest>()
                .is_some_and(|req| req.id != request_id && req.folder_id != row_folder_id)
        })
        .drag_over::<DraggedRequest>(move |style, drag, _, cx| {
            if drag.id != request_id && drag.folder_id != row_folder_id {
                let theme = cx.theme();
                style
                    .bg(theme.drop_target)
                    .border_1()
                    .border_color(theme.drag_border)
            } else {
                style
            }
        })
        .on_drop::<DraggedRequest>(move |drag, _, cx| {
            if drag.id != request_id && drag.folder_id != row_folder_id {
                let _ = drop_weak.update(cx, |this, cx| {
                    if let Some(target_folder) = row_folder_id {
                        this.expanded_folders.insert(target_folder);
                    }
                    cx.emit(SidebarEvent::MoveRequestToFolder {
                        request_id: drag.id,
                        target_folder_id: row_folder_id,
                    });
                });
            }
        })
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(MethodBadge::new(row.method.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(fg)
                        .when(is_active, StyledExt::font_medium)
                        .child(row.name.clone()),
                ),
        )
}

pub(crate) struct SidebarView {
    store: Entity<WorkspaceStore>,
    workspace_focus: FocusHandle,
    search_input: Entity<InputState>,
    tree_state: Entity<TreeState>,
    snapshot: Rc<RefCell<SidebarTreeSnapshot>>,
    expanded_folders: HashSet<Uuid>,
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
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search requests and folders"));
        let tree_state = cx.new(|cx| TreeState::new(cx));
        let snapshot = Rc::new(RefCell::new(SidebarTreeSnapshot::default()));

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.apply_search(window, cx);
                }
            },
        );

        let tree_sub = cx.subscribe(&tree_state, |this, _, event: &TreeEvent, _| {
            if !this.applied_search.is_empty() {
                return;
            }
            match event {
                TreeEvent::Expanded(id) => {
                    if let Some(folder_id) = parse_folder_tree_id(id) {
                        this.expanded_folders.insert(folder_id);
                    }
                }
                TreeEvent::Collapsed(id) => {
                    if let Some(folder_id) = parse_folder_tree_id(id) {
                        this.expanded_folders.remove(&folder_id);
                    }
                }
            }
        });

        let store_observe = cx.observe_in(&store, window, |this, store, _window, cx| {
            let (revision, loading) = {
                let s = store.read(cx);
                (s.session_revision(), s.is_loading_collections())
            };
            if revision != this.last_session_revision || loading != this.last_loading {
                this.last_session_revision = revision;
                this.last_loading = loading;
                this.sync_tree(None, cx);
            }
        });

        let store_events = cx.subscribe_in(
            &store,
            window,
            |this, store, event: &WorkspaceEvent, window, cx| match event {
                WorkspaceEvent::CollectionOpened => {
                    this.applied_search.clear();
                    this.expanded_folders.clear();
                    if let Some(folder_id) = store.read(cx).session().and_then(|session| {
                        session
                            .active_request()
                            .and_then(|id| session.request_folder_id(id))
                    }) {
                        this.expanded_folders.insert(folder_id);
                    }
                    this.search_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    this.sync_tree(None, cx);
                }
                WorkspaceEvent::FolderCreated(folder_id) => {
                    let has_children = store.read(cx).folder_request_count(*folder_id) > 0;
                    if has_children {
                        this.expanded_folders.insert(*folder_id);
                    }
                    let target_id = folder_tree_id(*folder_id);
                    this.sync_tree(Some(&target_id), cx);
                }
                _ => {}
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
            tree_state,
            snapshot,
            expanded_folders: HashSet::new(),
            applied_search: String::new(),
            last_session_revision: initial_revision,
            last_loading: initial_loading,
            last_active_request: None,
            _subscriptions: vec![search_sub, tree_sub, store_observe, store_events],
        };
        view.sync_tree(None, cx);
        view
    }

    fn apply_search(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let next = self.search_input.read(cx).value().trim().to_lowercase();
        if self.applied_search != next {
            self.applied_search = next;
            self.sync_tree(None, cx);
        }
    }

    fn expand_all_folders(&mut self, cx: &mut Context<Self>) {
        if !self.applied_search.is_empty() {
            return;
        }
        if let Some(session) = self.store.read(cx).session() {
            self.expanded_folders
                .extend(session.request_items().filter_map(|item| item.folder_id));
        }
        self.sync_tree(None, cx);
    }

    fn collapse_all_folders(&mut self, cx: &mut Context<Self>) {
        if !self.applied_search.is_empty() {
            return;
        }
        self.expanded_folders.clear();
        self.sync_tree(None, cx);
    }

    fn sync_tree(&mut self, preferred_selection: Option<&SharedString>, cx: &mut Context<Self>) {
        let (revision, loading, active_request, active_folder_id) = {
            let store = self.store.read(cx);
            let active = store.active_request_id();
            let active_folder = active.and_then(|id| {
                store
                    .session()
                    .and_then(|session| session.request_folder_id(id))
            });
            (
                store.session_revision(),
                store.is_loading_collections(),
                active,
                active_folder,
            )
        };
        self.last_session_revision = revision;
        self.last_loading = loading;
        let active_changed = active_request != self.last_active_request;
        self.last_active_request = active_request;
        if active_changed && let Some(folder_id) = active_folder_id {
            self.expanded_folders.insert(folder_id);
        }

        let (tree_items, next_snapshot) = {
            let store = self.store.read(cx);
            self.build_tree_snapshot(store)
        };
        *self.snapshot.borrow_mut() = next_snapshot;

        let scroll_to_preferred = preferred_selection.is_some();
        self.tree_state.update(cx, |tree, cx| {
            let prev_selected_id = tree.selected_item().map(|item| item.id.clone());
            tree.set_items(tree_items, cx);

            let restored_ix = preferred_selection
                .and_then(|id| tree.index_of(id))
                .or_else(|| {
                    active_changed
                        .then(|| {
                            active_request
                                .map(request_tree_id)
                                .and_then(|id| tree.index_of(&id))
                        })
                        .flatten()
                })
                .or_else(|| prev_selected_id.as_ref().and_then(|id| tree.index_of(id)))
                .or_else(|| {
                    active_request
                        .map(request_tree_id)
                        .and_then(|id| tree.index_of(&id))
                });

            tree.set_selected_index(restored_ix, cx);
            if scroll_to_preferred && let Some(ix) = restored_ix {
                tree.scroll_to_item(ix, ScrollStrategy::Nearest);
            }
        });
        cx.notify();
    }

    fn build_tree_snapshot(&self, store: &WorkspaceStore) -> (Vec<TreeItem>, SidebarTreeSnapshot) {
        if store.is_loading_collections() {
            return (
                Vec::new(),
                SidebarTreeSnapshot {
                    loading: true,
                    empty_message: "Loading collection…",
                    is_empty: true,
                    ..SidebarTreeSnapshot::default()
                },
            );
        }
        let Some(session) = store.session() else {
            return (
                Vec::new(),
                SidebarTreeSnapshot {
                    loading: false,
                    empty_message: "Select a collection to view requests.",
                    is_empty: true,
                    ..SidebarTreeSnapshot::default()
                },
            );
        };

        let mut requests_by_folder = group_requests_by_folder(session);
        let search_active = !self.applied_search.is_empty();
        let has_expandable_folders = session.folder_items().any(|folder| {
            requests_by_folder
                .get(&Some(folder.id))
                .is_some_and(|children| !children.is_empty())
        });

        let mut nodes = HashMap::with_capacity(session.folder_count());
        let mut tree_items = Vec::with_capacity(session.folder_count());

        for folder in session.folder_items() {
            let children = requests_by_folder
                .remove(&Some(folder.id))
                .unwrap_or_default();
            if let Some(item) = self.build_folder_tree_item(folder, children, &mut nodes) {
                tree_items.push(item);
            }
        }

        let root_requests = requests_by_folder.remove(&None).unwrap_or_default();
        for entry in root_requests {
            if search_active && !matches_request_search(entry.name, &self.applied_search) {
                continue;
            }
            tree_items.push(insert_request_node(entry, None, &mut nodes));
        }

        let is_empty = tree_items.is_empty();
        let empty_message = if search_active {
            "No requests or folders match this search."
        } else {
            "No requests or folders yet. Use + to get started."
        };

        (
            tree_items,
            SidebarTreeSnapshot {
                nodes,
                loading: false,
                empty_message,
                active_request: session.active_request(),
                is_empty,
                has_expandable_folders,
            },
        )
    }

    fn build_folder_tree_item(
        &self,
        folder: FolderListItem<'_>,
        mut all_children: Vec<RequestListItem<'_>>,
        nodes: &mut HashMap<SharedString, SidebarNodeData>,
    ) -> Option<TreeItem> {
        let search_active = !self.applied_search.is_empty();
        let folder_matches = matches_request_search(folder.name, &self.applied_search);
        if search_active && !folder_matches {
            all_children.retain(|entry| matches_request_search(entry.name, &self.applied_search));
        }

        if search_active && !folder_matches && all_children.is_empty() {
            return None;
        }

        let child_items: Vec<TreeItem> = all_children
            .into_iter()
            .map(|entry| insert_request_node(entry, Some(folder.id), nodes))
            .collect();

        let count = child_items.len();
        let tree_id = folder_tree_id(folder.id);
        let accessible: SharedString = match count {
            0 => format!("Folder {}", folder.name).into(),
            1 => format!("Folder {}, 1 request", folder.name).into(),
            n => format!("Folder {}, {n} requests", folder.name).into(),
        };
        let count_label = (count > 0).then(|| SharedString::from(count.to_string()));
        let expanded = !child_items.is_empty()
            && (search_active || self.expanded_folders.contains(&folder.id));
        nodes.insert(
            tree_id.clone(),
            SidebarNodeData::Folder(FolderNodeData {
                id: folder.id,
                name: SharedString::from(folder.name.to_owned()),
                count_label,
                accessible_name: accessible.clone(),
            }),
        );
        Some(
            TreeItem::new(tree_id, accessible)
                .expanded(expanded)
                .children(child_items),
        )
    }

    fn selected_item(&self, cx: &App) -> Option<SelectedSidebarItem> {
        let selected_id = self
            .tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.id.clone());
        let snapshot = self.snapshot.borrow();
        if let Some(id) = selected_id
            && let Some(node) = snapshot.nodes.get(&id)
        {
            return Some(node.target());
        }
        snapshot
            .active_request
            .map(request_tree_id)
            .and_then(|id| snapshot.nodes.get(&id).map(SidebarNodeData::target))
    }

    fn activate_selected_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(item) = self.selected_item(cx) else {
            return;
        };
        match item {
            SelectedSidebarItem::Folder { id, has_children } => {
                if !has_children || !self.applied_search.is_empty() {
                    return;
                }
                let currently_expanded = self
                    .tree_state
                    .read(cx)
                    .selected_entry()
                    .is_some_and(TreeEntry::is_expanded);
                if currently_expanded {
                    self.expanded_folders.remove(&id);
                } else {
                    self.expanded_folders.insert(id);
                }
                let target_id = folder_tree_id(id);
                self.sync_tree(Some(&target_id), cx);
            }
            SelectedSidebarItem::Request(request_id) => {
                cx.emit(SidebarEvent::SelectRequest(request_id));
            }
        }
    }

    fn emit_for_selected_item(
        &self,
        folder_event: fn(Uuid) -> SidebarEvent,
        request_event: fn(Uuid) -> SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(item) = self.selected_item(cx) else {
            return;
        };
        match item {
            SelectedSidebarItem::Folder { id, .. } => cx.emit(folder_event(id)),
            SelectedSidebarItem::Request(request_id) => cx.emit(request_event(request_id)),
        }
    }

    #[cfg(test)]
    pub(crate) const fn search_input(&self) -> &Entity<InputState> {
        &self.search_input
    }

    #[cfg(test)]
    pub(crate) const fn tree_state(&self) -> &Entity<TreeState> {
        &self.tree_state
    }

    #[cfg(test)]
    pub(crate) fn focus_tree(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.tree_state
            .update(cx, |tree, cx| tree.focus(window, cx));
    }

    fn render_toolbar(&self, can_bulk_toggle: bool, cx: &Context<Self>) -> impl IntoElement {
        let workspace_focus_for_new = self.workspace_focus.clone();
        let weak_for_more = cx.entity().downgrade();

        h_flex()
            .id("sidebar-toolbar")
            .w_full()
            .items_center()
            .gap_1p5()
            .p_3()
            .can_drop(|drag, _, _| {
                drag.downcast_ref::<DraggedRequest>()
                    .is_some_and(|req| req.folder_id.is_some())
            })
            .drag_over::<DraggedRequest>(|style, drag, _, cx| {
                if drag.folder_id.is_some() {
                    let theme = cx.theme();
                    style
                        .bg(theme.drop_target)
                        .border_1()
                        .border_color(theme.drag_border)
                } else {
                    style
                }
            })
            .on_drop::<DraggedRequest>(cx.listener(|_, drag: &DraggedRequest, _, cx| {
                if drag.folder_id.is_some() {
                    cx.emit(SidebarEvent::MoveRequestToFolder {
                        request_id: drag.id,
                        target_folder_id: None,
                    });
                }
            }))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search_input)
                        .id("sidebar-search")
                        .aria_label("Search requests and folders"),
                ),
            )
            .child(
                Button::new("new-item-button")
                    .outline()
                    .icon(IconName::Plus)
                    .tooltip("Create request or folder")
                    .accessibility_label("Create request or folder")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        menu.action_context(workspace_focus_for_new.clone())
                            .item(
                                PopupMenuItem::new("New Request")
                                    .icon(IconName::Plus)
                                    .action(Box::new(NewRequest)),
                            )
                            .item(
                                PopupMenuItem::new("New Folder")
                                    .icon(LucideIcon::FolderPlus)
                                    .action(Box::new(NewFolder)),
                            )
                    }),
            )
            .child(
                Button::new("sidebar-more-button")
                    .ghost()
                    .icon(IconName::EllipsisVertical)
                    .tooltip("Folder actions")
                    .accessibility_label("Folder actions")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let w_expand = weak_for_more.clone();
                        let w_collapse = weak_for_more.clone();
                        menu.item(
                            PopupMenuItem::new("Expand All Folders")
                                .icon(IconName::FolderOpen)
                                .disabled(!can_bulk_toggle)
                                .on_click(move |_, _, cx| {
                                    let _ = w_expand.update(cx, |this, cx| {
                                        this.expand_all_folders(cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Collapse All Folders")
                                .icon(IconName::FolderClosed)
                                .disabled(!can_bulk_toggle)
                                .on_click(move |_, _, cx| {
                                    let _ = w_collapse.update(cx, |this, cx| {
                                        this.collapse_all_folders(cx);
                                    });
                                }),
                        )
                    }),
            )
    }

    fn render_tree_content(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted_fg = cx.theme().muted_foreground;
        let (loading, is_empty, empty_message) = {
            let snap = self.snapshot.borrow();
            (snap.loading, snap.is_empty, snap.empty_message)
        };

        if loading {
            return h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .px_3()
                .py_4()
                .text_xs()
                .text_color(muted_fg)
                .child(Spinner::new().small())
                .child("Loading collection…")
                .into_any_element();
        }
        if is_empty {
            return div()
                .w_full()
                .px_3()
                .py_4()
                .text_xs()
                .text_color(muted_fg)
                .child(empty_message)
                .into_any_element();
        }

        let snapshot_for_render = Rc::clone(&self.snapshot);
        let tree_state_for_render = self.tree_state.clone();
        let weak_for_render = cx.entity().downgrade();
        let snapshot_for_menu = Rc::clone(&self.snapshot);
        let weak_for_menu = weak_for_render.clone();

        tree(
            &self.tree_state,
            move |_ix, entry, _selected, _window, cx| {
                let snap = snapshot_for_render.borrow();
                match snap.nodes.get(&entry.item().id) {
                    Some(SidebarNodeData::Folder(folder)) => render_folder_row(
                        folder,
                        entry,
                        tree_state_for_render.clone(),
                        weak_for_render.clone(),
                        cx,
                    ),
                    Some(SidebarNodeData::Request(row)) => render_request_row(
                        row,
                        entry,
                        snap.active_request == Some(row.id),
                        tree_state_for_render.clone(),
                        weak_for_render.clone(),
                        cx,
                    ),
                    None => ListItem::new(entry.item().id.clone()),
                }
            },
        )
        .context_menu(move |_ix, entry, menu, _window, cx| {
            let target = snapshot_for_menu
                .borrow()
                .nodes
                .get(&entry.item().id)
                .map(SidebarNodeData::target);
            let danger = cx.theme().danger;
            match target {
                Some(SelectedSidebarItem::Folder { id, .. }) => {
                    build_folder_context_menu(id, menu, danger, &weak_for_menu)
                }
                Some(SelectedSidebarItem::Request(id)) => {
                    build_request_context_menu(id, menu, danger, &weak_for_menu)
                }
                None => menu,
            }
        })
        .px_3()
        .pb_3()
        .size_full()
        .into_any_element()
    }
}

fn group_requests_by_folder(
    session: &CollectionSession,
) -> HashMap<Option<Uuid>, Vec<RequestListItem<'_>>> {
    let mut grouped: HashMap<Option<Uuid>, Vec<RequestListItem<'_>>> = HashMap::new();
    for item in session.request_items() {
        grouped.entry(item.folder_id).or_default().push(item);
    }
    for group in grouped.values_mut() {
        group.sort_unstable_by_key(|entry| (entry.position, entry.id));
    }
    grouped
}

fn insert_request_node(
    entry: RequestListItem<'_>,
    folder_id: Option<Uuid>,
    nodes: &mut HashMap<SharedString, SidebarNodeData>,
) -> TreeItem {
    let tree_id = request_tree_id(entry.id);
    let accessible: SharedString = format!("{} {}", entry.method.as_str(), entry.name).into();
    let label: SharedString = entry.name.to_owned().into();
    nodes.insert(
        tree_id.clone(),
        SidebarNodeData::Request(RequestNodeData {
            id: entry.id,
            folder_id,
            method: entry.method.clone(),
            name: label,
            accessible_name: accessible.clone(),
        }),
    );
    TreeItem::new(tree_id, accessible)
}

fn build_folder_context_menu(
    folder_id: Uuid,
    menu: PopupMenu,
    danger: gpui_kit::Hsla,
    weak_sidebar: &WeakEntity<SidebarView>,
) -> PopupMenu {
    let w_new_req = weak_sidebar.clone();
    let w_rename = weak_sidebar.clone();
    let w_dup = weak_sidebar.clone();
    let w_del = weak_sidebar.clone();
    menu.item(
        PopupMenuItem::new("New HTTP request")
            .icon(IconName::Plus)
            .on_click(move |_, _, cx| {
                let _ = w_new_req.update(cx, |this, cx| {
                    this.expanded_folders.insert(folder_id);
                    cx.emit(SidebarEvent::NewRequest(Some(folder_id)));
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new("Rename…")
            .icon(LucideIcon::Pencil)
            .on_click(move |_, _, cx| {
                let _ = w_rename.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::RenameFolder(folder_id));
                });
            }),
    )
    .item(
        PopupMenuItem::new("Duplicate")
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                let _ = w_dup.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::DuplicateFolder(folder_id));
                });
            }),
    )
    .separator()
    .item(
        PopupMenuItem::element(move |_, cx| div().text_color(cx.theme().danger).child("Delete"))
            .icon(Icon::new(LucideIcon::Trash).text_color(danger))
            .on_click(move |_, _, cx| {
                let _ = w_del.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::DeleteFolder(folder_id));
                });
            }),
    )
}

fn build_request_context_menu(
    request_id: Uuid,
    menu: PopupMenu,
    danger: gpui_kit::Hsla,
    weak_sidebar: &WeakEntity<SidebarView>,
) -> PopupMenu {
    let w_rename = weak_sidebar.clone();
    let w_dup = weak_sidebar.clone();
    let w_curl = weak_sidebar.clone();
    let w_del = weak_sidebar.clone();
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
        PopupMenuItem::element(move |_, cx| div().text_color(cx.theme().danger).child("Delete"))
            .icon(Icon::new(LucideIcon::Trash).text_color(danger))
            .on_click(move |_, _, cx| {
                let _ = w_del.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::DeleteRequest(request_id));
                });
            }),
    )
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().sidebar;
        let workspace_focus_for_empty = self.workspace_focus.clone();
        let can_bulk_toggle =
            self.snapshot.borrow().has_expandable_folders && self.applied_search.is_empty();

        v_flex()
            .size_full()
            .bg(bg)
            .child(self.render_toolbar(can_bulk_toggle, cx))
            .child(
                div()
                    .id("sidebar-request-list")
                    .key_context(SIDEBAR_LIST_KEY_CONTEXT)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_action(cx.listener(|this, _: &ActivateSidebarItem, window, cx| {
                        this.activate_selected_item(window, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &RenameSelectedSidebarItem, window, cx| {
                            this.emit_for_selected_item(
                                SidebarEvent::RenameFolder,
                                SidebarEvent::RenameRequest,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_action(
                        cx.listener(|this, _: &DuplicateSelectedSidebarItem, window, cx| {
                            this.emit_for_selected_item(
                                SidebarEvent::DuplicateFolder,
                                SidebarEvent::DuplicateRequest,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_action(
                        cx.listener(|this, _: &DeleteSelectedSidebarItem, window, cx| {
                            this.emit_for_selected_item(
                                SidebarEvent::DeleteFolder,
                                SidebarEvent::DeleteRequest,
                                window,
                                cx,
                            );
                        }),
                    )
                    .can_drop(|drag, _, _| {
                        drag.downcast_ref::<DraggedRequest>()
                            .is_some_and(|req| req.folder_id.is_some())
                    })
                    .on_drop::<DraggedRequest>(cx.listener(|_, drag: &DraggedRequest, _, cx| {
                        if drag.folder_id.is_some() {
                            cx.emit(SidebarEvent::MoveRequestToFolder {
                                request_id: drag.id,
                                target_folder_id: None,
                            });
                        }
                    }))
                    .context_menu(move |menu, _, _| {
                        menu.action_context(workspace_focus_for_empty.clone())
                            .item(
                                PopupMenuItem::new("New Request")
                                    .icon(IconName::Plus)
                                    .action(Box::new(NewRequest)),
                            )
                            .item(
                                PopupMenuItem::new("New Folder")
                                    .icon(LucideIcon::FolderPlus)
                                    .action(Box::new(NewFolder)),
                            )
                    })
                    .child(self.render_tree_content(cx)),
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
        storage::{CollectionStore, CollectionWrite},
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
        assert!(window.try_find("new-item-button").is_some());
        assert!(window.try_find("sidebar-more-button").is_some());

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
            db.save_collection(
                &collection,
                CollectionWrite {
                    changed_summaries: &summaries,
                    changed_requests: &seeded_requests,
                    ..CollectionWrite::default()
                },
            )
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
