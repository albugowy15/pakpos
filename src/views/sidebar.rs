//! Collection sidebar: request-name search (Enter/blur), quick new-request
//! action, and flat request list with right-click context menus.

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
    div, px,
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
        let muted_fg = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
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
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::Duration};

    use gpui_kit::{
        Bounds, TestAppContext, WindowBounds, WindowOptions, size,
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

    #[gpui_kit::test]
    async fn sidebar_request_list_fills_bottom_without_status_footer(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let dir = TempDir::new();
        let db_path = dir.0.join("pakpos.sqlite3");
        let collection = CollectionSummary::new("Personal");
        let seeded_requests: Vec<CollectionRequest> = (0..15u32)
            .map(|idx| {
                CollectionRequest::new(
                    collection.id,
                    format!("Request {idx:02}"),
                    idx,
                    Request::default(),
                )
            })
            .collect();
        let seeded_ids: Vec<Uuid> = seeded_requests.iter().map(|req| req.node.id).collect();
        {
            let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
            let nodes: Vec<_> = seeded_requests.iter().map(|req| req.node.clone()).collect();
            db.save_collection(&collection, &nodes, &seeded_requests, &[])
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
                cx.new(|cx| SidebarView::new(store_for_view, window, cx))
            })
            .expect("open headless sidebar window");
            store.update(cx, |store, cx| store.refresh_collections(cx));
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

        let assert_no_footer_clipping = |window: &mut Window,
                                         cx: &mut gpui_kit::App,
                                         ids: &[Uuid]| {
            window.render_frame(cx);
            assert!(window.try_find("sidebar-search").is_some());
            assert!(window.try_find("new-request-button").is_some());

            let bottom_padding = cx.theme().spacing_tokens().md;
            let expected_list_bottom = window.viewport_size().height - bottom_padding;

            let mut visible_in_bottom_band = false;
            let mut clipped_below_bottom = false;
            for &id in ids {
                let row = window.find(("request-row", id.as_u128() as usize));
                let bounds = row.bounds();
                if bounds.top() < expected_list_bottom - px(1.) {
                    assert!(
                        row.visible(),
                        "row {id} at {:?} should remain visible up to sidebar bottom padding {expected_list_bottom:?}",
                        bounds
                    );
                    if bounds.bottom() > expected_list_bottom - px(24.) {
                        visible_in_bottom_band = true;
                    }
                } else if bounds.top() >= expected_list_bottom {
                    assert!(
                        !row.visible(),
                        "overflow row {id} at {:?} should be clipped below {expected_list_bottom:?}",
                        bounds
                    );
                    clipped_below_bottom = true;
                }
            }
            assert!(
                visible_in_bottom_band,
                "expected a visible request row in the bottom area formerly occupied by the status footer"
            );
            assert!(
                clipped_below_bottom,
                "expected overflow rows below the sidebar viewport to confirm clipping bounds"
            );
        };

        cx.update_window(window, |_, window, cx| {
            assert_no_footer_clipping(window, cx, &seeded_ids);
        })
        .expect("inspect initial sidebar layout");

        // Create and autosave a new request, then confirm no status footer steals bottom height.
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
                        .is_some_and(|session| session.request_items().count() == 16)
            }
        })
        .await;

        let new_id = store
            .read_with(cx, |store, _| store.active_request_id())
            .expect("created request id");
        let mut all_ids = seeded_ids;
        all_ids.push(new_id);

        cx.update_window(window, |_, window, cx| {
            assert_no_footer_clipping(window, cx, &all_ids);
        })
        .expect("inspect sidebar layout after autosave");
    }
}
