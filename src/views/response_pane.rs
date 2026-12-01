//! Response inspector view: status/elapsed/size metadata summary, find & copy
//! actions, read-only syntax-highlighted foldable/searchable response body, and
//! structured Info / Request Headers / Response Headers cards.

use std::ops::Range;

use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, RopeExt as _, Search},
        menu::{ContextMenuExt as _, PopupMenuItem},
        scroll::{ScrollableElement as _, Scrollbar},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};
use pakpos::response::{ResponseData, ResponseHeader};

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        RESPONSE_PANE_KEY_CONTEXT,
        folding::{
            FoldSync, attach_fold_actions, build_editor_context_menu, configure_foldable_editor,
        },
        push_toast, response_language_for_content_type,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResponseTab {
    #[default]
    Response,
    Headers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InfoRow {
    label: &'static str,
    value: SharedString,
    external_url: Option<SharedString>,
}

struct HeadersSnapshot {
    info_rows: Vec<InfoRow>,
    request_headers: Vec<(SharedString, SharedString)>,
    response_headers: Vec<(SharedString, SharedString)>,
    copy_text: SharedString,
}

impl HeadersSnapshot {
    fn from_response(response: &ResponseData) -> Self {
        let mut info_rows = Vec::with_capacity(4);
        if let Some(sent) = response.info.formatted_sent_at() {
            info_rows.push(InfoRow {
                label: "Sent",
                value: sent.into(),
                external_url: None,
            });
        }
        if let Some(url) = response
            .info
            .request_url
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let url = SharedString::from(url.to_owned());
            info_rows.push(InfoRow {
                label: "Request URL",
                value: url.clone(),
                external_url: Some(url),
            });
        }
        if let Some(remote_addr) = response
            .info
            .remote_addr
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            info_rows.push(InfoRow {
                label: "Remote Address",
                value: remote_addr.to_owned().into(),
                external_url: None,
            });
        }
        if let Some(version) = response
            .info
            .http_version
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            info_rows.push(InfoRow {
                label: "Version",
                value: version.to_owned().into(),
                external_url: None,
            });
        }

        let request_headers = sorted_header_pairs(&response.request_headers);
        let response_headers = sorted_header_pairs(&response.headers);
        let copy_text = SharedString::from(response.display_headers_summary());

        Self {
            info_rows,
            request_headers,
            response_headers,
            copy_text,
        }
    }
}

fn sorted_header_pairs(headers: &[ResponseHeader]) -> Vec<(SharedString, SharedString)> {
    let mut indices: Vec<usize> = (0..headers.len()).collect();
    indices.sort_by(|&a, &b| {
        headers[a]
            .name
            .to_ascii_lowercase()
            .cmp(&headers[b].name.to_ascii_lowercase())
    });
    indices
        .into_iter()
        .map(|idx| {
            (
                SharedString::from(headers[idx].name.clone()),
                SharedString::from(headers[idx].value.clone()),
            )
        })
        .collect()
}

pub(crate) struct ResponsePaneView {
    store: Entity<WorkspaceStore>,
    active_tab: ResponseTab,
    metadata: Option<SharedString>,
    body_editor: Entity<EditorState>,
    body_folds: FoldSync,
    headers_snapshot: Option<HeadersSnapshot>,
    info_expanded: bool,
    request_headers_expanded: bool,
    response_headers_expanded: bool,
    last_revealed_search_match: Option<(String, Option<Range<usize>>)>,
    _subscriptions: Vec<Subscription>,
}

impl ResponsePaneView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let body_editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .soft_wrap(false)
                .folding(true)
                .searchable(true);
            configure_foldable_editor(&mut editor, cx);
            editor
        });

        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| {
                if matches!(event, WorkspaceEvent::ResponseUpdated) {
                    this.sync_response(window, cx);
                }
            },
        );

        let body_observe = cx.observe(&body_editor, |this, _, cx| {
            this.body_folds.enforce_cached_candidates(cx);
            this.reveal_active_search_match(cx);
        });

        let body_folds = FoldSync::new(body_editor.clone());

        let mut view = Self {
            store,
            active_tab: ResponseTab::Response,
            metadata: None,
            body_editor,
            body_folds,
            headers_snapshot: None,
            info_expanded: true,
            request_headers_expanded: true,
            response_headers_expanded: true,
            last_revealed_search_match: None,
            _subscriptions: vec![store_sub, body_observe],
        };
        view.sync_response(window, cx);
        view
    }

    fn body_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.body_folds
    }

    fn sync_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.store.read(cx).active_response().map(|response| {
            (
                SharedString::from(response.summary()),
                response_language_for_content_type(response.content_type()),
                response.display_body().into_owned(),
                HeadersSnapshot::from_response(response),
            )
        });

        self.last_revealed_search_match = None;

        match snapshot {
            Some((summary, language, body, headers)) => {
                self.metadata = Some(summary);
                self.headers_snapshot = Some(headers);
                self.body_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
                    editor.unfold_all(cx);
                    editor.set_highlighter(language, cx);
                    editor.set_value(body, window, cx);
                });
            }
            None => {
                self.metadata = None;
                self.headers_snapshot = None;
                self.body_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
                    editor.unfold_all(cx);
                    editor.set_highlighter("text", cx);
                    editor.set_value("", window, cx);
                });
            }
        }
        self.body_folds
            .refresh_after_programmatic_update(Self::body_folds_mut, cx);
        cx.notify();
    }

    /// Expands any collapsed fold covering the active response search match so
    /// searching inside folded sections reveals the match automatically.
    fn reveal_active_search_match(&mut self, cx: &mut Context<Self>) {
        let current = {
            let editor = self.body_editor.read(cx);
            let session = editor.search_session();
            if session.is_active() && !session.query.is_empty() {
                let range = session
                    .matcher
                    .current()
                    .and_then(|idx| session.matcher.matched_ranges().get(idx).cloned());
                Some((session.query.clone(), range))
            } else {
                None
            }
        };

        if current == self.last_revealed_search_match {
            return;
        }
        self.last_revealed_search_match = current.clone();

        let Some((_, Some(range))) = current else {
            return;
        };

        self.body_editor.update(cx, |editor, cx| {
            let start_pos = editor.text().offset_to_position(range.start);
            editor.unfold_at(start_pos, cx);
            if range.end > range.start {
                let end_pos = editor.text().offset_to_position(range.end - 1);
                editor.unfold_at(end_pos, cx);
            }
        });
    }

    pub(crate) fn open_active_search(&mut self, cx: &mut Context<Self>) {
        if self.active_tab != ResponseTab::Response {
            return;
        }
        if self.body_editor.read(cx).value().is_empty() {
            return;
        }
        self.body_editor.update(cx, |editor, cx| {
            editor.open_search(false, cx);
        });
    }

    fn copy_displayed_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.active_tab {
            ResponseTab::Response => self.body_editor.read(cx).value(),
            ResponseTab::Headers => self
                .headers_snapshot
                .as_ref()
                .map(|snapshot| snapshot.copy_text.clone())
                .unwrap_or_default(),
        };
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        let label = match self.active_tab {
            ResponseTab::Response => "Copied the response body.",
            ResponseTab::Headers => "Copied the response headers.",
        };
        push_toast(window, cx, label, false);
    }

    fn render_headers_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let request_header_color = theme.magenta;
        let response_header_color = theme.blue;
        let spacing = theme.spacing_tokens();

        let Some(snapshot) = self.headers_snapshot.as_ref() else {
            return div()
                .id("response-headers-empty")
                .size_full()
                .px_1()
                .py_2()
                .text_sm()
                .text_color(muted_fg)
                .child("Send a request to inspect headers and metadata.")
                .test_support()
                .into_any_element();
        };

        let mut sections: Vec<AnyElement> = Vec::with_capacity(3);
        if !snapshot.info_rows.is_empty() {
            sections.push(self.render_info_section(&snapshot.info_rows, cx));
        }
        sections.push(self.render_headers_section(
            HeaderSectionSpec {
                section_id: "response-request-headers-section",
                toggle_id: "response-request-headers-toggle",
                row_prefix: "response-request-header-row",
                title: "Request Headers",
                empty_label: "No request headers recorded.",
                name_color: request_header_color,
                expanded: self.request_headers_expanded,
            },
            &snapshot.request_headers,
            |this| {
                this.request_headers_expanded = !this.request_headers_expanded;
            },
            cx,
        ));
        sections.push(self.render_headers_section(
            HeaderSectionSpec {
                section_id: "response-response-headers-section",
                toggle_id: "response-response-headers-toggle",
                row_prefix: "response-response-header-row",
                title: "Response Headers",
                empty_label: "No response headers.",
                name_color: response_header_color,
                expanded: self.response_headers_expanded,
            },
            &snapshot.response_headers,
            |this| {
                this.response_headers_expanded = !this.response_headers_expanded;
            },
            cx,
        ));

        div()
            .id("response-headers-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .pr(Scrollbar::width())
                    .gap(spacing.md)
                    .pb_2()
                    .children(sections),
            )
            .into_any_element()
    }

    fn render_info_section(&self, rows: &[InfoRow], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let row_border = theme.table_row_border;
        let list_hover = theme.list_hover;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let title_fg = fg.opacity(0.82);
        let radius = theme.radius;
        let mono_font = theme.mono_font_family.clone();
        let expanded = self.info_expanded;

        v_flex()
            .id("response-info-section")
            .w_full()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .child(
                h_flex()
                    .id("response-info-toggle")
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(move |style| style.bg(list_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.info_expanded = !this.info_expanded;
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size_3()
                        .text_color(muted_fg),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(title_fg)
                            .child("Info"),
                    )
                    .test_support(),
            )
            .when(expanded, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .pb_1p5()
                        .children(rows.iter().enumerate().map(|(index, row)| {
                            let label = row.label;
                            let value = row.value.clone();
                            let external_url = row.external_url.clone();
                            let copy_value = value.clone();
                            let copy_row = SharedString::from(format!("{label}: {value}"));

                            h_flex()
                                .id(("response-info-row", index))
                                .w_full()
                                .items_center()
                                .gap_3()
                                .px_3()
                                .py_1p5()
                                .when(index > 0, |el| el.border_t_1().border_color(row_border))
                                .hover(move |style| style.bg(list_hover))
                                .test_support()
                                .context_menu(move |menu, _, _| {
                                    let copy_value = copy_value.clone();
                                    let copy_row = copy_row.clone();
                                    menu.item(
                                        PopupMenuItem::new("Copy value")
                                            .icon(IconName::Copy)
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_value.to_string(),
                                                ));
                                                push_toast(window, cx, "Copied value.", false);
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Copy row")
                                            .icon(IconName::Copy)
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_row.to_string(),
                                                ));
                                                push_toast(window, cx, "Copied row.", false);
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .w(relative(0.35))
                                        .min_w(px(110.))
                                        .max_w(px(320.))
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .child(label),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_shrink(1.)
                                                .font_family(mono_font.clone())
                                                .text_xs()
                                                .text_color(fg)
                                                .child(value),
                                        )
                                        .when_some(external_url, |el, url| {
                                            el.child(
                                                Button::new("open-response-request-url")
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::ExternalLink)
                                                    .tooltip("Open URL in browser")
                                                    .accessibility_label(
                                                        "Open request URL in browser",
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        cx.open_url(url.as_ref());
                                                    }),
                                            )
                                        }),
                                )
                        })),
                )
            })
            .test_support()
            .into_any_element()
    }

    fn render_headers_section(
        &self,
        spec: HeaderSectionSpec,
        headers: &[(SharedString, SharedString)],
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let row_border = theme.table_row_border;
        let list_hover = theme.list_hover;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let title_fg = fg.opacity(0.82);
        let radius = theme.radius;
        let mono_font = theme.mono_font_family.clone();

        v_flex()
            .id(spec.section_id)
            .w_full()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .child(
                h_flex()
                    .id(spec.toggle_id)
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(move |style| style.bg(list_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        toggle(this);
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if spec.expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size_3()
                        .text_color(muted_fg),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(title_fg)
                            .child(spec.title),
                    )
                    .test_support(),
            )
            .when(spec.expanded, |this| {
                this.child(if headers.is_empty() {
                    div()
                        .w_full()
                        .px_3()
                        .pb_2p5()
                        .pt_0p5()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(spec.empty_label)
                        .into_any_element()
                } else {
                    v_flex()
                        .w_full()
                        .pb_1p5()
                        .children(headers.iter().enumerate().map(|(index, (name, value))| {
                            let name = name.clone();
                            let value = value.clone();
                            let copy_value = value.clone();
                            let copy_header = SharedString::from(format!("{name}: {value}"));

                            h_flex()
                                .id((spec.row_prefix, index))
                                .w_full()
                                .items_start()
                                .gap_3()
                                .px_3()
                                .py_1p5()
                                .when(index > 0, |el| el.border_t_1().border_color(row_border))
                                .hover(move |style| style.bg(list_hover))
                                .test_support()
                                .context_menu(move |menu, _, _| {
                                    let copy_value = copy_value.clone();
                                    let copy_header = copy_header.clone();
                                    let menu = if !copy_value.is_empty() {
                                        menu.item(
                                            PopupMenuItem::new("Copy value")
                                                .icon(IconName::Copy)
                                                .on_click(move |_, window, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            copy_value.to_string(),
                                                        ),
                                                    );
                                                    push_toast(
                                                        window,
                                                        cx,
                                                        "Copied header value.",
                                                        false,
                                                    );
                                                }),
                                        )
                                    } else {
                                        menu
                                    };
                                    menu.item(
                                        PopupMenuItem::new("Copy header")
                                            .icon(IconName::Copy)
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    copy_header.to_string(),
                                                ));
                                                push_toast(window, cx, "Copied header.", false);
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .w(relative(0.35))
                                        .min_w(px(110.))
                                        .max_w(px(320.))
                                        .flex_shrink_0()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(spec.name_color)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(fg)
                                        .child(value),
                                )
                        }))
                        .into_any_element()
                })
            })
            .test_support()
            .into_any_element()
    }

    #[cfg(test)]
    pub(crate) fn metadata(&self) -> Option<&str> {
        self.metadata.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn body_text(&self, cx: &gpui_kit::App) -> String {
        self.body_editor.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(crate) fn headers_text(&self) -> &str {
        self.headers_snapshot
            .as_ref()
            .map(|snapshot| snapshot.copy_text.as_ref())
            .unwrap_or("")
    }

    #[cfg(test)]
    pub(crate) fn info_rows(&self) -> Vec<(&'static str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .info_rows
                    .iter()
                    .map(|row| (row.label, row.value.as_ref()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn request_header_rows(&self) -> Vec<(&str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .request_headers
                    .iter()
                    .map(|(name, value)| (name.as_ref(), value.as_ref()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn response_header_rows(&self) -> Vec<(&str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .response_headers
                    .iter()
                    .map(|(name, value)| (name.as_ref(), value.as_ref()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn body_editor(&self) -> &Entity<EditorState> {
        &self.body_editor
    }

    #[cfg(test)]
    pub(crate) fn show_headers_tab(&mut self, cx: &mut Context<Self>) {
        self.active_tab = ResponseTab::Headers;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn show_response_tab(&mut self, cx: &mut Context<Self>) {
        self.active_tab = ResponseTab::Response;
        cx.notify();
    }
}

struct HeaderSectionSpec {
    section_id: &'static str,
    toggle_id: &'static str,
    row_prefix: &'static str,
    title: &'static str,
    empty_label: &'static str,
    name_color: Hsla,
    expanded: bool,
}

impl Render for ResponsePaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == ResponseTab::Response {
            self.body_folds
                .schedule_post_render_if_needed(Self::body_folds_mut, window, cx);
        }

        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        let mono_font = cx.theme().mono_font_family.clone();
        let selected_tab = match self.active_tab {
            ResponseTab::Response => 0,
            ResponseTab::Headers => 1,
        };
        let body_empty = self.body_editor.read(cx).value().is_empty();
        let find_disabled = self.active_tab != ResponseTab::Response || body_empty;
        let copy_disabled = match self.active_tab {
            ResponseTab::Response => body_empty,
            ResponseTab::Headers => self
                .headers_snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.copy_text.is_empty()),
        };
        let metadata = self.metadata.clone();

        let spacing = cx.theme().spacing_tokens();
        let body_menu_editor = self.body_editor.clone();

        v_flex()
            .key_context(RESPONSE_PANE_KEY_CONTEXT)
            .size_full()
            .min_h_0()
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_active_search(cx);
                }
            }))
            .child(
                div()
                    .w_full()
                    .px(spacing.md)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        TabBar::new("response-tabs")
                            .underline()
                            .selected_index(selected_tab)
                            .on_click(cx.listener(|this, index, _, cx| {
                                this.active_tab = if *index == 1 {
                                    ResponseTab::Headers
                                } else {
                                    ResponseTab::Response
                                };
                                cx.notify();
                            }))
                            .child(Tab::new().label("Response"))
                            .child(Tab::new().label("Headers"))
                            .suffix(
                                h_flex()
                                    .items_center()
                                    .gap(spacing.sm)
                                    .when_some(metadata, |this, summary| {
                                        this.child(
                                            div()
                                                .pr(spacing.xs)
                                                .font_family(mono_font)
                                                .text_xs()
                                                .text_color(muted_fg)
                                                .child(summary),
                                        )
                                    })
                                    .child(
                                        Button::new("find-response-button")
                                            .ghost()
                                            .icon(IconName::Search)
                                            .tooltip("Find in response (Ctrl+F)")
                                            .accessibility_label("Find in response")
                                            .disabled(find_disabled)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_active_search(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("copy-response-button")
                                            .ghost()
                                            .icon(IconName::Copy)
                                            .tooltip("Copy displayed response")
                                            .accessibility_label("Copy displayed response")
                                            .disabled(copy_disabled)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.copy_displayed_text(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(spacing.md)
                    .child(match self.active_tab {
                        ResponseTab::Response => {
                            attach_fold_actions(div().size_full(), &self.body_editor)
                                .child(
                                    Editor::new(&self.body_editor)
                                        .readonly(true)
                                        .h_full()
                                        .aria_label("Response body")
                                        .context_menu(move |_, _, cx| {
                                            build_editor_context_menu(
                                                &body_menu_editor,
                                                false,
                                                true,
                                                true,
                                                cx,
                                            )
                                        }),
                                )
                                .into_any_element()
                        }
                        ResponseTab::Headers => self.render_headers_tab(cx),
                    }),
            )
    }
}
