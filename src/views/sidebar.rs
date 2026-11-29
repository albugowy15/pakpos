//! Collection sidebar: request-name search (Enter/blur), quick new-request
//! action, flat request list with right-click context menus, and operation status.

use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, IconName, StyledExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        list::ListItem,
        menu::{ContextMenuExt as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use pakpos::models::Method;
use uuid::Uuid;

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::matches_request_search,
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

pub(crate) struct SidebarView {
    store: Entity<WorkspaceStore>,
    search_input: Entity<InputState>,
    applied_search: String,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for SidebarView {}

impl SidebarView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search requests"));

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.apply_search(cx);
                }
            },
        );

        let store_observe = cx.observe(&store, |_, _, cx| cx.notify());
        let store_events = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| {
                if matches!(event, WorkspaceEvent::CollectionOpened) {
                    this.applied_search.clear();
                    this.search_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                    cx.notify();
                }
            },
        );

        Self {
            store,
            search_input,
            applied_search: String::new(),
            _subscriptions: vec![search_sub, store_observe, store_events],
        }
    }

    fn apply_search(&mut self, cx: &mut Context<Self>) {
        let next = self.search_input.read(cx).value().trim().to_lowercase();
        if self.applied_search != next {
            self.applied_search = next;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn search_input(&self) -> &Entity<InputState> {
        &self.search_input
    }
}

fn method_badge_color(method: &Method, cx: &gpui_kit::App) -> gpui_kit::Hsla {
    let theme = cx.theme();
    match method.as_str() {
        "GET" => theme.success,
        "POST" => theme.info,
        "PUT" | "PATCH" => theme.warning,
        "DELETE" => theme.danger,
        _ => theme.muted_foreground,
    }
}

struct SidebarRow {
    id: Uuid,
    method: Method,
    name: SharedString,
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let store = self.store.read(cx);
        let status = store.status().cloned();

        let (empty_message, active_request, items) = match store.session() {
            None => (
                Some("Select a collection to view requests."),
                None,
                Vec::new(),
            ),
            Some(session) => {
                let mut rows: Vec<_> = session
                    .request_items()
                    .filter(|item| matches_request_search(item.name, &self.applied_search))
                    .map(|item| {
                        (
                            item.position,
                            SidebarRow {
                                id: item.id,
                                method: item.method.clone(),
                                name: SharedString::from(item.name.to_owned()),
                            },
                        )
                    })
                    .collect();
                rows.sort_by_key(|(position, _)| *position);
                let empty = if rows.is_empty() {
                    Some(if self.applied_search.is_empty() {
                        "No requests yet. Use + to create an HTTP request."
                    } else {
                        "No requests match this search."
                    })
                } else {
                    None
                };
                let items: Vec<SidebarRow> = rows.into_iter().map(|(_, row)| row).collect();
                (empty, session.active_request(), items)
            }
        };

        let bg = cx.theme().sidebar;
        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        let danger = cx.theme().danger;
        let mono_font = cx.theme().mono_font_family.clone();
        let radius = cx.theme().radius;
        let spacing = cx.theme().spacing_tokens();

        v_flex()
            .size_full()
            .bg(bg)
            .p(spacing.md)
            .gap(spacing.md)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(spacing.sm)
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
                            .tooltip("Create HTTP request (Ctrl+Shift+N)")
                            .accessibility_label("Create HTTP request")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SidebarEvent::NewRequest);
                            })),
                    ),
            )
            .child(
                div()
                    .id("sidebar-request-list")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .context_menu({
                        let weak = weak.clone();
                        move |menu, _, _| {
                            let weak = weak.clone();
                            menu.item(
                                PopupMenuItem::new("New HTTP Request")
                                    .icon(IconName::Plus)
                                    .on_click(move |_, _, cx| {
                                        let _ = weak.update(cx, |_, cx| {
                                            cx.emit(SidebarEvent::NewRequest);
                                        });
                                    }),
                            )
                        }
                    })
                    .child(v_flex().w_full().gap(spacing.xs).children(
                        if let Some(msg) = empty_message {
                            vec![
                                div()
                                    .px(spacing.md)
                                    .py(spacing.lg)
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(msg)
                                    .into_any_element(),
                            ]
                        } else {
                            items
                                .into_iter()
                                .map(|row| {
                                    let request_id = row.id;
                                    let is_active = active_request == Some(request_id);
                                    let badge_color = method_badge_color(&row.method, cx);
                                    let method_label: SharedString =
                                        row.method.as_str().to_owned().into();
                                    let accessible_name: SharedString =
                                        format!("{} {}", row.method.as_str(), row.name).into();
                                    let name = row.name;
                                    let row_weak = weak.clone();
                                    let menu_weak = weak.clone();

                                    ListItem::new(("request-row", request_id.as_u128() as usize))
                                        .selected(is_active)
                                        .accessibility_label(accessible_name)
                                        .rounded(radius)
                                        .cursor_pointer()
                                        .on_click(move |_, _, cx| {
                                            let _ = row_weak.update(cx, |_, cx| {
                                                cx.emit(SidebarEvent::SelectRequest(request_id));
                                            });
                                        })
                                        .context_menu(move |menu, _, _| {
                                            let w_rename = menu_weak.clone();
                                            let w_dup = menu_weak.clone();
                                            let w_curl = menu_weak.clone();
                                            let w_del = menu_weak.clone();
                                            menu.item(
                                                PopupMenuItem::new("Rename")
                                                    .icon(LucideIcon::Pencil)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_rename.update(cx, |_, cx| {
                                                            cx.emit(SidebarEvent::RenameRequest(
                                                                request_id,
                                                            ));
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new("Duplicate")
                                                    .icon(IconName::Copy)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_dup.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SidebarEvent::DuplicateRequest(
                                                                    request_id,
                                                                ),
                                                            );
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new("Copy as cURL")
                                                    .icon(IconName::SquareTerminal)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = w_curl.update(cx, |_, cx| {
                                                            cx.emit(
                                                                SidebarEvent::CopyRequestAsCurl(
                                                                    request_id,
                                                                ),
                                                            );
                                                        });
                                                    }),
                                            )
                                            .separator()
                                            .item(
                                                PopupMenuItem::element(move |_, cx| {
                                                    div()
                                                        .text_color(cx.theme().danger)
                                                        .child("Delete")
                                                })
                                                .icon(LucideIcon::Trash)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w_del.update(cx, |_, cx| {
                                                        cx.emit(SidebarEvent::DeleteRequest(
                                                            request_id,
                                                        ));
                                                    });
                                                }),
                                            )
                                        })
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .gap(spacing.sm)
                                                .child(
                                                    div()
                                                        .w(px(52.))
                                                        .flex_shrink_0()
                                                        .font_family(mono_font.clone())
                                                        .text_xs()
                                                        .font_semibold()
                                                        .text_color(badge_color)
                                                        .child(method_label),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_sm()
                                                        .text_color(fg)
                                                        .child(name),
                                                ),
                                        )
                                        .into_any_element()
                                })
                                .collect()
                        },
                    )),
            )
            .when_some(status, |this, status| {
                this.child(
                    div()
                        .w_full()
                        .pt(spacing.sm)
                        .px(spacing.xs)
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(if status.is_error { danger } else { muted_fg })
                        .child(status.text),
                )
            })
    }
}
