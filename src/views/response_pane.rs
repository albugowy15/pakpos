//! Response inspector view: status/elapsed/size metadata summary, find & copy
//! actions, readonly syntax-highlighted foldable/searchable response body,
//! in-flight loading state, and structured collapsible Info / Request Headers /
//! Response Headers cards.

use std::ops::Range;

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, ElementId, Entity,
    FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    RenderOnce, SharedString, Styled as _, Subscription, Window,
    base::{StyledExt as _, TestSupportExt as _},
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _,
        button::{Button, ButtonRounded, ButtonVariants as _},
        collapsible::Collapsible,
        h_flex,
        input::{Editor, EditorState, RopeExt as _, Search},
        menu::{ContextMenuExt as _, PopupMenuItem},
        scroll::{ScrollableElement as _, Scrollbar},
        spinner::Spinner,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    relative, rems,
};
use pakpos::response::{ResponseData, ResponseHeader};

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        RESPONSE_PANE_KEY_CONTEXT,
        folding::{
            EditorMenuOptions, FoldSync, attach_fold_actions, build_editor_context_menu,
            configure_foldable_editor,
        },
        push_toast, response_language_for_content_type,
    },
};

const LABEL_COL_MIN_WIDTH_REMS: f32 = 7.0;
const LABEL_COL_MAX_WIDTH_REMS: f32 = 20.0;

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

fn cmp_ascii_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
}

fn sorted_header_pairs(headers: &[ResponseHeader]) -> Vec<(SharedString, SharedString)> {
    let mut indices: Vec<usize> = (0..headers.len()).collect();
    indices.sort_by(|&a, &b| cmp_ascii_case_insensitive(&headers[a].name, &headers[b].name));
    indices
        .into_iter()
        .map(|ix| {
            (
                SharedString::from(headers[ix].name.clone()),
                SharedString::from(headers[ix].value.clone()),
            )
        })
        .collect()
}

/// Keyboard-accessible collapsible card built on GPUI Kit's [`Collapsible`]
/// and [`Button`] primitives without clipping outward focus rings.
#[derive(IntoElement)]
struct CollapsibleSection<F, C>
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    C: IntoElement + 'static,
{
    section_id: ElementId,
    toggle_id: ElementId,
    title: SharedString,
    expanded: bool,
    on_toggle: F,
    content: C,
}

impl<F, C> CollapsibleSection<F, C>
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    C: IntoElement + 'static,
{
    fn new(
        section_id: impl Into<ElementId>,
        toggle_id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        expanded: bool,
        on_toggle: F,
        content: C,
    ) -> Self {
        Self {
            section_id: section_id.into(),
            toggle_id: toggle_id.into(),
            title: title.into(),
            expanded,
            on_toggle,
            content,
        }
    }
}

impl<F, C> RenderOnce for CollapsibleSection<F, C>
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    C: IntoElement + 'static,
{
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let radius = theme.radius;
        let expanded = self.expanded;
        let title = self.title;

        v_flex()
            .id(self.section_id)
            .w_full()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .test_support()
            .child(
                Collapsible::new()
                    .open(expanded)
                    .w_full()
                    .child(
                        Button::new(self.toggle_id)
                            .ghost()
                            .rounded(ButtonRounded::Size(radius))
                            .w_full()
                            .h_auto()
                            .px_3()
                            .py_2()
                            .aria_expanded(expanded)
                            .accessibility_label(title.clone())
                            .on_click(self.on_toggle)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap_2()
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
                                        div().text_sm().font_medium().text_color(fg).child(title),
                                    ),
                            ),
                    )
                    .content(self.content),
            )
    }
}

struct HeaderSectionsExpanded {
    info: bool,
    request_headers: bool,
    response_headers: bool,
}

impl Default for HeaderSectionsExpanded {
    fn default() -> Self {
        Self {
            info: true,
            request_headers: true,
            response_headers: true,
        }
    }
}

pub(crate) fn response_status_color(status: u16, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        200..=299 => theme.success,
        300..=399 => theme.warning,
        400..=599 => theme.danger,
        _ => theme.muted_foreground,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResponseMetadata {
    status: u16,
    status_label: SharedString,
    elapsed: SharedString,
    body_size: SharedString,
}

impl ResponseMetadata {
    fn from_response(response: &ResponseData) -> Self {
        Self {
            status: response.status,
            status_label: SharedString::from(response.status_label()),
            elapsed: SharedString::from(response.elapsed_label()),
            body_size: SharedString::from(response.body_size_label()),
        }
    }
}

pub(crate) struct ResponsePaneView {
    store: Entity<WorkspaceStore>,
    focus_handle: FocusHandle,
    active_tab: ResponseTab,
    is_loading: bool,
    metadata: Option<ResponseMetadata>,
    body_editor: Entity<EditorState>,
    body_folds: FoldSync,
    headers_snapshot: Option<HeadersSnapshot>,
    sections_expanded: HeaderSectionsExpanded,
    last_revealed_search_match: Option<(String, Option<Range<usize>>)>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for ResponsePaneView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ResponsePaneView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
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

        let store_observe = cx.observe(&store, |this, store, cx| {
            let is_loading = Self::active_request_loading(store.read(cx));
            if is_loading != this.is_loading {
                this.is_loading = is_loading;
                cx.notify();
            }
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
        let initial_loading = Self::active_request_loading(store.read(cx));

        let mut view = Self {
            store,
            focus_handle,
            active_tab: ResponseTab::Response,
            is_loading: initial_loading,
            metadata: None,
            body_editor,
            body_folds,
            headers_snapshot: None,
            sections_expanded: HeaderSectionsExpanded::default(),
            last_revealed_search_match: None,
            _subscriptions: vec![store_observe, store_sub, body_observe],
        };
        view.sync_response(window, cx);
        view
    }

    fn active_request_loading(store: &WorkspaceStore) -> bool {
        store
            .active_request_id()
            .is_some_and(|id| store.is_request_running_for(id))
    }

    const fn body_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.body_folds
    }

    fn sync_response(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (snapshot, is_loading) = {
            let store = self.store.read(cx);
            let snapshot = store.active_response().map(|response| {
                (
                    ResponseMetadata::from_response(response),
                    response_language_for_content_type(response.content_type()),
                    response.display_body().into_owned(),
                    HeadersSnapshot::from_response(response),
                )
            });
            (snapshot, Self::active_request_loading(store))
        };

        self.is_loading = is_loading;
        self.last_revealed_search_match = None;

        if let Some((summary, language, body, headers)) = snapshot {
            self.metadata = Some(summary);
            self.headers_snapshot = Some(headers);
            self.body_editor.update(cx, |editor, cx| {
                editor.close_search(cx);
                editor.unfold_all(cx);
                editor.set_highlighter(language, cx);
                editor.set_value(body, window, cx);
            });
        } else {
            self.metadata = None;
            self.headers_snapshot = None;
            self.body_editor.update(cx, |editor, cx| {
                editor.close_search(cx);
                editor.unfold_all(cx);
                editor.set_highlighter("text", cx);
                editor.set_value("", window, cx);
            });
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
                    .and_then(|ix| session.matcher.matched_ranges().get(ix).cloned());
                Some((session.query.clone(), range))
            } else {
                None
            }
        };

        if current == self.last_revealed_search_match {
            return;
        }
        let match_range = current.as_ref().and_then(|(_, range)| range.clone());
        self.last_revealed_search_match = current;

        let Some(range) = match_range else {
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

    pub(crate) fn open_active_search(&self, cx: &mut Context<Self>) {
        if self.active_tab != ResponseTab::Response || self.is_loading {
            return;
        }
        if self.body_editor.read(cx).value().is_empty() {
            return;
        }
        self.body_editor.update(cx, |editor, cx| {
            editor.open_search(false, cx);
        });
    }

    fn copy_displayed_text(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        let text = match self.active_tab {
            ResponseTab::Response => self.body_editor.read(cx).value(),
            ResponseTab::Headers => self
                .headers_snapshot
                .as_ref()
                .map_or_else(SharedString::default, |snapshot| snapshot.copy_text.clone()),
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

    fn render_loading_state(cx: &Context<Self>) -> AnyElement {
        h_flex()
            .id("response-loading")
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(Spinner::new().small())
            .child("Sending request…")
            .test_support()
            .into_any_element()
    }

    fn render_headers_tab(&self, cx: &Context<Self>) -> AnyElement {
        if self.is_loading {
            return Self::render_loading_state(cx);
        }

        let muted_fg = cx.theme().muted_foreground;

        let Some(snapshot) = self.headers_snapshot.as_ref() else {
            return div()
                .id("response-headers-empty")
                .size_full()
                .p_3()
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
        sections.push(Self::render_headers_section(
            &HeaderSectionSpec {
                section_id: "response-request-headers-section",
                toggle_id: "response-request-headers-toggle",
                row_prefix: "response-request-header-row",
                title: "Request Headers",
                empty_label: "No request headers recorded.",
                expanded: self.sections_expanded.request_headers,
            },
            &snapshot.request_headers,
            |this| {
                this.sections_expanded.request_headers = !this.sections_expanded.request_headers;
            },
            cx,
        ));
        sections.push(Self::render_headers_section(
            &HeaderSectionSpec {
                section_id: "response-response-headers-section",
                toggle_id: "response-response-headers-toggle",
                row_prefix: "response-response-header-row",
                title: "Response Headers",
                empty_label: "No response headers.",
                expanded: self.sections_expanded.response_headers,
            },
            &snapshot.response_headers,
            |this| {
                this.sections_expanded.response_headers = !this.sections_expanded.response_headers;
            },
            cx,
        ));

        div()
            .id("response-headers-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(
                div()
                    .w_full()
                    .pr(Scrollbar::width())
                    .child(v_flex().w_full().p_3().gap_3().children(sections)),
            )
            .into_any_element()
    }

    fn render_info_section(&self, rows: &[InfoRow], cx: &Context<Self>) -> AnyElement {
        CollapsibleSection::new(
            "response-info-section",
            "response-info-toggle",
            "Info",
            self.sections_expanded.info,
            cx.listener(|this, _, _, cx| {
                this.sections_expanded.info = !this.sections_expanded.info;
                cx.notify();
            }),
            v_flex().w_full().pb_1p5().children(
                rows.iter()
                    .enumerate()
                    .map(|(ix, row)| Self::render_info_row(ix, row, cx)),
            ),
        )
        .into_any_element()
    }

    fn render_info_row(ix: usize, row: &InfoRow, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let row_border = theme.table_row_border;
        let list_hover = theme.list_hover;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let mono_font = theme.mono_font_family.clone();

        let label = row.label;
        let value = row.value.clone();
        let external_url = row.external_url.clone();
        let copy_value = value.clone();
        let copy_row = SharedString::from(format!("{label}: {value}"));

        h_flex()
            .id(("response-info-row", ix))
            .w_full()
            .items_center()
            .gap_3()
            .px_3()
            .py_1p5()
            .when(ix > 0, |el| el.border_t_1().border_color(row_border))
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
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_row.to_string()));
                            push_toast(window, cx, "Copied row.", false);
                        }),
                )
            })
            .child(
                div()
                    .w(relative(0.35))
                    .min_w(rems(LABEL_COL_MIN_WIDTH_REMS))
                    .max_w(rems(LABEL_COL_MAX_WIDTH_REMS))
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
                            .font_family(mono_font)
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
                                .accessibility_label("Open request URL in browser")
                                .on_click(move |_, _, cx| {
                                    cx.open_url(url.as_ref());
                                }),
                        )
                    }),
            )
    }

    fn render_headers_section(
        spec: &HeaderSectionSpec,
        headers: &[(SharedString, SharedString)],
        toggle: fn(&mut Self),
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted_fg = cx.theme().muted_foreground;
        let content =
            if headers.is_empty() {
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
                    .children(headers.iter().enumerate().map(|(ix, (name, value))| {
                        Self::render_header_row(spec, ix, name, value, cx)
                    }))
                    .into_any_element()
            };

        CollapsibleSection::new(
            spec.section_id,
            spec.toggle_id,
            spec.title,
            spec.expanded,
            cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }),
            content,
        )
        .into_any_element()
    }

    fn render_header_row(
        spec: &HeaderSectionSpec,
        ix: usize,
        name: &SharedString,
        value: &SharedString,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let row_border = theme.table_row_border;
        let list_hover = theme.list_hover;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let mono_font = theme.mono_font_family.clone();

        let name = name.clone();
        let value = value.clone();
        let copy_value = value.clone();
        let copy_header = SharedString::from(format!("{name}: {value}"));

        h_flex()
            .id((spec.row_prefix, ix))
            .w_full()
            .items_start()
            .gap_3()
            .px_3()
            .py_1p5()
            .when(ix > 0, |el| el.border_t_1().border_color(row_border))
            .hover(move |style| style.bg(list_hover))
            .test_support()
            .context_menu(move |menu, _, _| {
                let copy_value = copy_value.clone();
                let copy_header = copy_header.clone();
                let menu = if copy_value.is_empty() {
                    menu
                } else {
                    menu.item(
                        PopupMenuItem::new("Copy value")
                            .icon(IconName::Copy)
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copy_value.to_string(),
                                ));
                                push_toast(window, cx, "Copied header value.", false);
                            }),
                    )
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
                    .min_w(rems(LABEL_COL_MIN_WIDTH_REMS))
                    .max_w(rems(LABEL_COL_MAX_WIDTH_REMS))
                    .flex_shrink_0()
                    .font_family(mono_font.clone())
                    .text_xs()
                    .font_medium()
                    .text_color(muted_fg)
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(mono_font)
                    .text_xs()
                    .text_color(fg)
                    .child(value),
            )
    }

    #[cfg(test)]
    pub(crate) fn metadata(&self) -> Option<String> {
        self.metadata.as_ref().map(|metadata| {
            format!(
                "{}  •  {}  •  {}",
                metadata.status_label, metadata.elapsed, metadata.body_size
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn status_color(&self, cx: &App) -> Option<Hsla> {
        self.metadata
            .as_ref()
            .map(|metadata| response_status_color(metadata.status, cx))
    }

    #[cfg(test)]
    pub(crate) fn body_text(&self, cx: &App) -> String {
        self.body_editor.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(crate) fn headers_text(&self) -> &str {
        self.headers_snapshot
            .as_ref()
            .map_or("", |snapshot| snapshot.copy_text.as_ref())
    }

    #[cfg(test)]
    pub(crate) fn info_rows(&self) -> Vec<(&'static str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| {
                snapshot
                    .info_rows
                    .iter()
                    .map(|row| (row.label, row.value.as_ref()))
                    .collect()
            })
    }

    #[cfg(test)]
    pub(crate) fn request_header_rows(&self) -> Vec<(&str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| {
                snapshot
                    .request_headers
                    .iter()
                    .map(|(name, value)| (name.as_ref(), value.as_ref()))
                    .collect()
            })
    }

    #[cfg(test)]
    pub(crate) fn response_header_rows(&self) -> Vec<(&str, &str)> {
        self.headers_snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| {
                snapshot
                    .response_headers
                    .iter()
                    .map(|(name, value)| (name.as_ref(), value.as_ref()))
                    .collect()
            })
    }

    #[cfg(test)]
    pub(crate) const fn body_editor(&self) -> &Entity<EditorState> {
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

    fn render_tab_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono_font = theme.mono_font_family.clone();
        let selected_tab = match self.active_tab {
            ResponseTab::Response => 0,
            ResponseTab::Headers => 1,
        };
        let body_empty = self.body_editor.read(cx).value().is_empty();
        let find_disabled =
            self.is_loading || self.active_tab != ResponseTab::Response || body_empty;
        let copy_disabled = self.is_loading
            || match self.active_tab {
                ResponseTab::Response => body_empty,
                ResponseTab::Headers => self
                    .headers_snapshot
                    .as_ref()
                    .is_none_or(|snapshot| snapshot.copy_text.is_empty()),
            };
        let metadata = self.metadata.clone();

        div()
            .w_full()
            .px_3()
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
                            .gap_2()
                            .when_some(metadata, |this, metadata| {
                                let status_color = response_status_color(metadata.status, cx);
                                this.child(
                                    h_flex()
                                        .id("response-summary")
                                        .items_center()
                                        .gap_1p5()
                                        .pr_1()
                                        .font_family(mono_font)
                                        .text_xs()
                                        .test_support()
                                        .child(
                                            div()
                                                .id("response-status")
                                                .font_medium()
                                                .text_color(status_color)
                                                .test_support()
                                                .child(metadata.status_label),
                                        )
                                        .child(div().text_color(muted_fg).child("•"))
                                        .child(div().text_color(muted_fg).child(metadata.elapsed))
                                        .child(div().text_color(muted_fg).child("•"))
                                        .child(
                                            div().text_color(muted_fg).child(metadata.body_size),
                                        ),
                                )
                            })
                            .child(
                                Button::new("find-response-button")
                                    .ghost()
                                    .icon(IconName::Search)
                                    .tooltip_with_action(
                                        "Find in response",
                                        &Search,
                                        Some(RESPONSE_PANE_KEY_CONTEXT),
                                    )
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
            )
    }
}

struct HeaderSectionSpec {
    section_id: &'static str,
    toggle_id: &'static str,
    row_prefix: &'static str,
    title: &'static str,
    empty_label: &'static str,
    expanded: bool,
}

impl Render for ResponsePaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == ResponseTab::Response && !self.is_loading {
            self.body_folds
                .schedule_post_render_if_needed(Self::body_folds_mut, window, cx);
        }

        v_flex()
            .id("response-pane")
            .key_context(RESPONSE_PANE_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if !window.has_active_dialog(cx) {
                    this.open_active_search(cx);
                }
            }))
            .child(self.render_tab_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(match self.active_tab {
                        ResponseTab::Response if self.is_loading => Self::render_loading_state(cx),
                        ResponseTab::Response => {
                            let body_menu_editor = self.body_editor.clone();
                            div()
                                .size_full()
                                .p_3()
                                .child(
                                    attach_fold_actions(div().size_full(), &self.body_editor)
                                        .child(
                                            Editor::new(&self.body_editor)
                                                .readonly(true)
                                                .h_full()
                                                .aria_label("Response body")
                                                .context_menu(move |_, _, cx| {
                                                    build_editor_context_menu(
                                                        &body_menu_editor,
                                                        EditorMenuOptions::RESPONSE_BODY,
                                                        cx,
                                                    )
                                                }),
                                        ),
                                )
                                .into_any_element()
                        }
                        ResponseTab::Headers => self.render_headers_tab(cx),
                    }),
            )
    }
}
