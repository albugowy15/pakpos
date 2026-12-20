//! Right-hand resizable `Sheet` for managing collection-scoped variables.

use std::collections::HashSet;

use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, IconName, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::{ScrollableElement as _, Scrollbar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};
use pakpos::variables::{CollectionVariable, duplicate_enabled_names};

use crate::store::{WorkspaceEvent, WorkspaceStore};

struct VariableRow {
    id: usize,
    enabled: bool,
    secret: bool,
    name: Entity<InputState>,
    value: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

/// Editable table of collection variables hosted inside a right-hand `Sheet`.
pub(crate) struct VariablesSheetView {
    store: Entity<WorkspaceStore>,
    rows: Vec<VariableRow>,
    next_row_id: usize,
    last_synced: Vec<CollectionVariable>,
    _store_sub: Subscription,
}

impl VariablesSheetView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| match event {
                WorkspaceEvent::CollectionOpened | WorkspaceEvent::VariablesUpdated => {
                    this.sync_from_store(window, cx);
                }
                _ => {}
            },
        );
        let mut view = Self {
            store,
            rows: Vec::new(),
            next_row_id: 0,
            last_synced: Vec::new(),
            _store_sub: store_sub,
        };
        view.sync_from_store(window, cx);
        view
    }

    pub(crate) fn flush_to_store(&mut self, cx: &mut Context<Self>) {
        let variables = self.collect_variables(cx);
        if variables == self.last_synced {
            return;
        }
        self.last_synced.clone_from(&variables);
        self.store.update(cx, |store, cx| {
            store.update_variables(variables, cx);
        });
    }

    fn sync_from_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.store.read(cx).active_variables().to_vec();
        if current == self.last_synced && !self.rows.is_empty() {
            return;
        }
        self.last_synced.clone_from(&current);
        self.rows.clear();
        if current.is_empty() {
            self.push_row(true, false, "", "", window, cx);
        } else {
            for variable in current {
                self.push_row(
                    variable.enabled,
                    variable.secret,
                    &variable.name,
                    &variable.value,
                    window,
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn push_row(
        &mut self,
        enabled: bool,
        secret: bool,
        name_text: &str,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_row_id;
        self.next_row_id = self.next_row_id.wrapping_add(1);

        let name_text = name_text.to_owned();
        let name = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Variable name");
            if !name_text.is_empty() {
                state.set_value(name_text, window, cx);
            }
            state
        });

        let value_text = value_text.to_owned();
        let value = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("Value")
                .masked(secret);
            if !value_text.is_empty() {
                state.set_value(value_text, window, cx);
            }
            state
        });

        let subscriptions = [
            cx.subscribe_in(&name, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.flush_to_store(cx);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&value, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.flush_to_store(cx);
                    cx.notify();
                }
            }),
        ];

        self.rows.push(VariableRow {
            id,
            enabled,
            secret,
            name,
            value,
            _subscriptions: subscriptions,
        });
    }

    fn collect_variables(&self, cx: &App) -> Vec<CollectionVariable> {
        self.rows
            .iter()
            .map(|row| CollectionVariable {
                enabled: row.enabled,
                name: row.name.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
                secret: row.secret,
            })
            .filter(|variable| !variable.is_blank())
            .collect()
    }
    fn render_row(
        row: &VariableRow,
        snapshot: &CollectionVariable,
        duplicate_names: &HashSet<String>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let row_id = row.id;
        let enabled = row.enabled;
        let secret = row.secret;
        let theme = cx.theme();
        let warning = theme.warning;
        let radius = theme.radius;
        let mono_font = theme.mono_font_family.clone();
        let is_duplicate = enabled
            && !snapshot.name.trim().is_empty()
            && duplicate_names.contains(snapshot.name.trim());
        let secret_icon = if secret {
            LucideIcon::Lock
        } else {
            LucideIcon::LockOpen
        };
        let secret_tooltip = if secret {
            "Marked secret (masked and redacted on export). Click to make plain."
        } else {
            "Mark as secret (masks value and redacts on export)."
        };

        h_flex()
            .id(("variable-row", row_id))
            .w_full()
            .items_center()
            .gap_2()
            .child(
                Checkbox::new(("variable-enabled", row_id))
                    .checked(enabled)
                    .tooltip("Toggle variable")
                    .accessibility_label("Toggle variable")
                    .on_change(cx.listener(move |this, checked, _, cx| {
                        if let Some(item) = this.rows.iter_mut().find(|item| item.id == row_id) {
                            item.enabled = *checked;
                            this.flush_to_store(cx);
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded(radius)
                    .when(is_duplicate, |this| this.border_1().border_color(warning))
                    .child(
                        Input::new(&row.name)
                            .font_family(mono_font.clone())
                            .aria_label("Variable name"),
                    ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&row.value)
                        .font_family(mono_font)
                        .when(secret, Input::mask_toggle)
                        .aria_label("Variable value"),
                ),
            )
            .child(
                Button::new(("variable-secret", row_id))
                    .ghost()
                    .small()
                    .selected(secret)
                    .icon(secret_icon)
                    .tooltip(if is_duplicate {
                        "Duplicate variable name; the last enabled value wins."
                    } else {
                        secret_tooltip
                    })
                    .accessibility_label(secret_tooltip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(item) = this.rows.iter_mut().find(|item| item.id == row_id) {
                            item.secret = !item.secret;
                            let next_secret = item.secret;
                            item.value.update(cx, |input, cx| {
                                input.set_masked(next_secret, window, cx);
                            });
                            this.flush_to_store(cx);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new(("variable-remove", row_id))
                    .ghost()
                    .small()
                    .icon(LucideIcon::Trash)
                    .tooltip("Remove variable")
                    .accessibility_label("Remove variable")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.rows.retain(|item| item.id != row_id);
                        this.flush_to_store(cx);
                        cx.notify();
                    })),
            )
    }
}

impl Render for VariablesSheetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let border = theme.border;
        let scrollbar_gutter = Scrollbar::width();

        let current_vars: Vec<CollectionVariable> = self
            .rows
            .iter()
            .map(|row| CollectionVariable {
                enabled: row.enabled,
                name: row.name.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
                secret: row.secret,
            })
            .collect();
        let duplicate_names: HashSet<String> = duplicate_enabled_names(&current_vars);

        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(
                div().text_xs().text_color(muted_fg).child(
                    "Reference values across requests with {{name}}. Variables are scoped to this collection.",
                ),
            )
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().child(
                    v_flex().w_full().gap_2().pr(scrollbar_gutter).children(
                        self.rows
                            .iter()
                            .zip(current_vars.iter())
                            .map(|(row, snapshot)| {
                                Self::render_row(row, snapshot, &duplicate_names, cx)
                            }),
                    ),
                ),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("add-variable")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add variable")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.push_row(true, false, "", "", window, cx);
                                cx.notify();
                            })),
                    ),
            )
    }
}

/// Opens the right-hand resizable Collection Variables `Sheet`.
///
/// The persistent [`VariablesSheetView`] entity is created before calling
/// `window.open_sheet` so sheet layer rebuilds never discard editing state.
pub(crate) fn open_variables_sheet(
    store: Entity<WorkspaceStore>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<VariablesSheetView> {
    let collection_name = store
        .read(cx)
        .active_collection_name()
        .map_or_default(str::to_owned);
    let title = if collection_name.is_empty() {
        "Collection variables".to_owned()
    } else {
        format!("Variables — {collection_name}")
    };
    let sheet_view = cx.new(|cx| VariablesSheetView::new(store, window, cx));
    let view_for_sheet = sheet_view.clone();
    let view_for_close = sheet_view.clone();
    let width = window.rem_size() * 34.0;

    window.open_sheet(cx, move |sheet, _, _| {
        let on_close_view = view_for_close.clone();
        sheet
            .title(title.clone())
            .size(width)
            .resizable(true)
            .overlay(true)
            .overlay_closable(true)
            .on_close(move |_, _, cx| {
                on_close_view.update(cx, VariablesSheetView::flush_to_store);
            })
            .child(view_for_sheet.clone())
    });

    sheet_view
}
