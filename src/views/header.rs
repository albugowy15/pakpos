//! Window header bar: collection menu, centered collection selector, and
//! stacked/side-by-side layout toggle.

use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, IconName, IndexPath, Selectable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    },
    div, px,
};
use pakpos::collections::CollectionSummary;
use uuid::Uuid;

use crate::store::WorkspaceStore;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectionChoice {
    pub(crate) id: Uuid,
    pub(crate) name: SharedString,
}

impl From<&CollectionSummary> for CollectionChoice {
    fn from(summary: &CollectionSummary) -> Self {
        Self {
            id: summary.id,
            name: summary.name.clone().into(),
        }
    }
}

impl SelectItem for CollectionChoice {
    type Value = Uuid;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

#[derive(Debug, Clone)]
pub(crate) enum HeaderEvent {
    NewCollection,
    ImportPostman,
    ExportPostman,
    SelectCollection(CollectionSummary),
    ToggleLayout,
    CloseWindow,
}

pub(crate) struct HeaderBarView {
    store: Entity<WorkspaceStore>,
    collection_select: Entity<SelectState<SearchableVec<CollectionChoice>>>,
    cached_choices: Vec<CollectionChoice>,
    side_by_side: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HeaderEvent> for HeaderBarView {}

impl HeaderBarView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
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
                    this.sync_from_store(window, cx);
                }
            },
        );

        let store_sub = cx.observe_in(&store, window, |this, _, window, cx| {
            this.sync_from_store(window, cx);
            cx.notify();
        });

        let mut view = Self {
            store,
            collection_select,
            cached_choices: Vec::new(),
            side_by_side: false,
            _subscriptions: vec![select_sub, store_sub],
        };
        view.sync_from_store(window, cx);
        view
    }

    pub(crate) fn set_side_by_side(&mut self, side_by_side: bool, cx: &mut Context<Self>) {
        self.side_by_side = side_by_side;
        cx.notify();
    }

    pub(crate) fn focus_collection_picker(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.collection_select
            .update(cx, |select, cx| select.focus(window, cx));
    }

    #[cfg(test)]
    pub(crate) fn collection_select(
        &self,
    ) -> &Entity<SelectState<SearchableVec<CollectionChoice>>> {
        &self.collection_select
    }

    fn sync_from_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (choices, active_id) = {
            let store = self.store.read(cx);
            let choices: Vec<CollectionChoice> = store
                .collections()
                .iter()
                .map(CollectionChoice::from)
                .collect();
            (choices, store.active_collection_id())
        };

        if choices != self.cached_choices {
            self.cached_choices = choices.clone();
            self.collection_select.update(cx, |select, cx| {
                select.set_items(SearchableVec::new(choices), window, cx);
            });
        }

        let current_selected = self.collection_select.read(cx).selected_value().copied();
        if current_selected != active_id {
            self.collection_select
                .update(cx, |select, cx| match active_id {
                    Some(id) => select.set_selected_value(&id, window, cx),
                    None => select.set_selected_index(None::<IndexPath>, window, cx),
                });
        }
    }
}

impl Render for HeaderBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let has_collections = !self.cached_choices.is_empty();
        let side_by_side = self.side_by_side;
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

        let spacing = cx.theme().spacing_tokens();
        TitleBar::new()
            .h(px(46.))
            .px(spacing.md)
            .on_close_window({
                let weak = weak.clone();
                move |_, _, cx| {
                    let _ = weak.update(cx, |_, cx| cx.emit(HeaderEvent::CloseWindow));
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(spacing.md)
                    .child(
                        h_flex().items_center().gap(spacing.sm).child(
                            Button::new("collection-actions-menu")
                                .ghost()
                                .icon(IconName::Menu)
                                .tooltip("Collection actions")
                                .accessibility_label("Collection actions")
                                .dropdown_menu({
                                    let weak = weak.clone();
                                    move |menu, _, _| {
                                        let w_new = weak.clone();
                                        let w_imp = weak.clone();
                                        let w_exp = weak.clone();
                                        menu.item(
                                            PopupMenuItem::new("New Collection…")
                                                .icon(IconName::Plus)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w_new.update(cx, |_, cx| {
                                                        cx.emit(HeaderEvent::NewCollection);
                                                    });
                                                }),
                                        )
                                        .separator()
                                        .item(
                                            PopupMenuItem::new("Import Postman Collection…")
                                                .icon(IconName::FolderOpen)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w_imp.update(cx, |_, cx| {
                                                        cx.emit(HeaderEvent::ImportPostman);
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("Export Postman Collection…")
                                                .icon(IconName::ExternalLink)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w_exp.update(cx, |_, cx| {
                                                        cx.emit(HeaderEvent::ExportPostman);
                                                    });
                                                }),
                                        )
                                    }
                                }),
                        ),
                    )
                    .child(
                        div().w(px(260.)).child(
                            Select::new(&self.collection_select)
                                .id("collection-picker")
                                .placeholder("No collections")
                                .accessibility_label("Active collection")
                                .disabled(!has_collections),
                        ),
                    )
                    .child(
                        h_flex().items_center().gap(spacing.sm).child(
                            Button::new("layout-toggle")
                                .ghost()
                                .selected(side_by_side)
                                .icon(layout_icon)
                                .tooltip(layout_tooltip)
                                .accessibility_label(layout_tooltip)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(HeaderEvent::ToggleLayout);
                                })),
                        ),
                    ),
            )
    }
}
