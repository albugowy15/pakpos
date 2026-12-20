//! Window header bar: collection menu, centered collection selector, and
//! stacked/side-by-side layout toggle.

use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        Disableable as _, IconName, IndexPath, Selectable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    },
    div, rems,
};
use pakpos::collections::CollectionSummary;
use uuid::Uuid;

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{NewCollection, OpenVariables, WORKSPACE_KEY_CONTEXT},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectionChoice(CollectionSummary);

impl SelectItem for CollectionChoice {
    type Value = Uuid;

    fn title(&self) -> SharedString {
        self.0.name.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.0.id
    }
}

#[derive(Debug, Clone)]
pub(crate) enum HeaderEvent {
    ImportCollection,
    ExportCollection,
    OpenVariables,
    SelectCollection(CollectionSummary),
    CloseWindow,
}

pub(crate) struct HeaderBarView {
    store: Entity<WorkspaceStore>,
    workspace_focus: FocusHandle,
    collection_select: Entity<SelectState<SearchableVec<CollectionChoice>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HeaderEvent> for HeaderBarView {}

impl HeaderBarView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        workspace_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let collection_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::<CollectionChoice>::new(Vec::new()),
                None,
                window,
                cx,
            )
        });

        let select_sub = cx.subscribe_in(
            &collection_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<CollectionChoice>>, window, cx| {
                let SelectEvent::Confirm(Some(collection_id)) = event else {
                    return;
                };
                let (is_active, chosen) = {
                    let store = this.store.read(cx);
                    (
                        store.active_collection_id() == Some(*collection_id),
                        store
                            .collections()
                            .iter()
                            .find(|c| c.id == *collection_id)
                            .cloned(),
                    )
                };
                if is_active {
                    return;
                }
                if let Some(collection) = chosen {
                    cx.emit(HeaderEvent::SelectCollection(collection));
                } else {
                    this.sync_selected(window, cx);
                }
            },
        );

        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| match event {
                WorkspaceEvent::CollectionsUpdated => {
                    this.sync_items(window, cx);
                    this.sync_selected(window, cx);
                    cx.notify();
                }
                WorkspaceEvent::CollectionOpened => {
                    this.sync_selected(window, cx);
                    cx.notify();
                }
                WorkspaceEvent::LayoutChanged | WorkspaceEvent::VariablesUpdated => cx.notify(),
                _ => {}
            },
        );

        let view = Self {
            store,
            workspace_focus,
            collection_select,
            _subscriptions: vec![select_sub, store_sub],
        };
        view.sync_items(window, cx);
        view.sync_selected(window, cx);
        view
    }

    pub(crate) fn focus_collection_picker(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.collection_select
            .update(cx, |select, cx| select.focus(window, cx));
    }

    #[cfg(test)]
    pub(crate) const fn collection_select(
        &self,
    ) -> &Entity<SelectState<SearchableVec<CollectionChoice>>> {
        &self.collection_select
    }

    fn sync_items(&self, window: &mut Window, cx: &mut Context<Self>) {
        let choices: Vec<CollectionChoice> = self
            .store
            .read(cx)
            .collections()
            .iter()
            .cloned()
            .map(CollectionChoice)
            .collect();
        self.collection_select.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(choices), window, cx);
        });
    }

    fn sync_selected(&self, window: &mut Window, cx: &mut Context<Self>) {
        let active_id = self.store.read(cx).active_collection_id();
        let current_selected = self.collection_select.read(cx).selected_value().copied();
        if current_selected != active_id {
            self.collection_select
                .update(cx, |select, cx| match active_id {
                    Some(id) => select.set_selected_value(&id, window, cx),
                    None => select.set_selected_index(None::<IndexPath>, window, cx),
                });
        }
    }

    fn render_collection_menu(
        &self,
        has_active_collection: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let workspace_focus = self.workspace_focus.clone();
        Button::new("collection-actions-menu")
            .ghost()
            .icon(IconName::Menu)
            .tooltip("Collection actions")
            .accessibility_label("Collection actions")
            .dropdown_menu(move |menu, _, _| {
                let w_imp = weak.clone();
                let w_exp = weak.clone();
                menu.action_context(workspace_focus.clone())
                    .item(
                        PopupMenuItem::new("New collection…")
                            .icon(IconName::Plus)
                            .action(Box::new(NewCollection)),
                    )
                    .item(
                        PopupMenuItem::new("Collection variables…")
                            .icon(LucideIcon::Braces)
                            .disabled(!has_active_collection)
                            .action(Box::new(OpenVariables)),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Import collection…")
                            .icon(IconName::FolderOpen)
                            .on_click(move |_, _, cx| {
                                let _ = w_imp.update(cx, |_, cx| {
                                    cx.emit(HeaderEvent::ImportCollection);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Export collection…")
                            .icon(IconName::ExternalLink)
                            .disabled(!has_active_collection)
                            .on_click(move |_, _, cx| {
                                let _ = w_exp.update(cx, |_, cx| {
                                    cx.emit(HeaderEvent::ExportCollection);
                                });
                            }),
                    )
            })
    }
}

impl Render for HeaderBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (has_collections, has_active_collection, side_by_side) = {
            let store = self.store.read(cx);
            (
                !store.collections().is_empty(),
                store.active_collection_id().is_some(),
                store.is_side_by_side(),
            )
        };
        let layout_icon = if side_by_side {
            IconName::PanelBottom
        } else {
            IconName::PanelRight
        };
        let layout_tooltip = if side_by_side {
            "Stack the request and response panels vertically"
        } else {
            "Show the request and response panels side by side"
        };

        TitleBar::new()
            .h(rems(2.875))
            .px_3()
            .on_close_window(cx.listener(|_, _, _, cx| {
                cx.emit(HeaderEvent::CloseWindow);
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(self.render_collection_menu(has_active_collection, cx)),
                    )
                    .child(
                        div().w_64().child(
                            Select::new(&self.collection_select)
                                .id("collection-picker")
                                .placeholder("No collections")
                                .accessibility_label("Active collection")
                                .disabled(!has_collections),
                        ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("collection-variables-button")
                                    .ghost()
                                    .icon(LucideIcon::Braces)
                                    .disabled(!has_active_collection)
                                    .tooltip_with_action(
                                        "Collection variables",
                                        &OpenVariables,
                                        Some(WORKSPACE_KEY_CONTEXT),
                                    )
                                    .accessibility_label("Collection variables")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(HeaderEvent::OpenVariables);
                                    })),
                            )
                            .child(
                                Button::new("layout-toggle")
                                    .ghost()
                                    .selected(side_by_side)
                                    .toggled(side_by_side)
                                    .icon(layout_icon)
                                    .tooltip(layout_tooltip)
                                    .accessibility_label(layout_tooltip)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, WorkspaceStore::toggle_layout);
                                    })),
                            ),
                    ),
            )
    }
}
