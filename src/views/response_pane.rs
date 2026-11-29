//! Response inspector view: status/elapsed/size metadata summary, find & copy
//! actions, read-only syntax-highlighted foldable/searchable response body, and
//! searchable response headers tab.

use std::ops::Range;

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, IconName, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, RopeExt as _, Search},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        FoldAll, FoldSection, RESPONSE_PANE_KEY_CONTEXT, UnfoldAll, UnfoldSection,
        folding::{
            FoldSync, build_editor_context_menu, configure_foldable_editor, fold_all_sections,
            fold_section_at_cursor, unfold_all_sections, unfold_section_at_cursor,
        },
        response_language_for_content_type,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResponseTab {
    #[default]
    Response,
    Headers,
}

#[derive(Debug, Clone)]
pub(crate) enum ResponsePaneEvent {
    Toast {
        message: SharedString,
        is_error: bool,
    },
}

pub(crate) struct ResponsePaneView {
    store: Entity<WorkspaceStore>,
    active_tab: ResponseTab,
    metadata: Option<SharedString>,
    body_editor: Entity<EditorState>,
    body_folds: FoldSync,
    headers_editor: Entity<EditorState>,
    last_revealed_search_match: Option<(String, Option<Range<usize>>)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResponsePaneEvent> for ResponsePaneView {}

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
        let headers_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(false)
                .soft_wrap(true)
                .folding(false)
                .searchable(true)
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
            headers_editor,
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
                response.display_headers(),
            )
        });

        self.last_revealed_search_match = None;

        match snapshot {
            Some((summary, language, body, headers)) => {
                self.metadata = Some(summary);
                self.body_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
                    editor.unfold_all(cx);
                    editor.set_highlighter(language, cx);
                    editor.set_value(body, window, cx);
                });
                self.headers_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
                    editor.set_value(headers, window, cx);
                });
            }
            None => {
                self.metadata = None;
                self.body_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
                    editor.unfold_all(cx);
                    editor.set_highlighter("text", cx);
                    editor.set_value("", window, cx);
                });
                self.headers_editor.update(cx, |editor, cx| {
                    editor.close_search(cx);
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
        let editor = match self.active_tab {
            ResponseTab::Response => &self.body_editor,
            ResponseTab::Headers => &self.headers_editor,
        };
        editor.update(cx, |editor, cx| {
            editor.open_search(false, cx);
        });
    }

    fn copy_displayed_text(&mut self, cx: &mut Context<Self>) {
        let text = match self.active_tab {
            ResponseTab::Response => self.body_editor.read(cx).value(),
            ResponseTab::Headers => self.headers_editor.read(cx).value(),
        };
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        let label = match self.active_tab {
            ResponseTab::Response => "Copied the response body.",
            ResponseTab::Headers => "Copied the response headers.",
        };
        cx.emit(ResponsePaneEvent::Toast {
            message: label.into(),
            is_error: false,
        });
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
    pub(crate) fn headers_text(&self, cx: &gpui_kit::App) -> String {
        self.headers_editor.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(crate) fn body_editor(&self) -> &Entity<EditorState> {
        &self.body_editor
    }

    #[cfg(test)]
    pub(crate) fn headers_editor(&self) -> &Entity<EditorState> {
        &self.headers_editor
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
        let active_text_empty = match self.active_tab {
            ResponseTab::Response => self.body_editor.read(cx).value().is_empty(),
            ResponseTab::Headers => self.headers_editor.read(cx).value().is_empty(),
        };
        let metadata = self.metadata.clone();

        let spacing = cx.theme().spacing_tokens();
        let body_menu_editor = self.body_editor.clone();
        let headers_menu_editor = self.headers_editor.clone();
        let fold_editor = self.body_editor.clone();
        let unfold_editor = self.body_editor.clone();
        let fold_all_editor = self.body_editor.clone();
        let unfold_all_editor = self.body_editor.clone();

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
                                            .disabled(active_text_empty)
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
                                            .disabled(active_text_empty)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_displayed_text(cx);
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
                        ResponseTab::Response => div()
                            .size_full()
                            .on_action(move |_: &FoldSection, window, cx| {
                                if !window.has_active_dialog(cx) {
                                    fold_editor.update(cx, |state, cx| {
                                        fold_section_at_cursor(state, window, cx);
                                    });
                                }
                            })
                            .on_action(move |_: &UnfoldSection, window, cx| {
                                if !window.has_active_dialog(cx) {
                                    unfold_editor.update(cx, |state, cx| {
                                        unfold_section_at_cursor(state, cx);
                                    });
                                }
                            })
                            .on_action(move |_: &FoldAll, window, cx| {
                                if !window.has_active_dialog(cx) {
                                    fold_all_editor.update(cx, |state, cx| {
                                        fold_all_sections(state, window, cx);
                                    });
                                }
                            })
                            .on_action(move |_: &UnfoldAll, window, cx| {
                                if !window.has_active_dialog(cx) {
                                    unfold_all_editor.update(cx, |state, cx| {
                                        unfold_all_sections(state, cx);
                                    });
                                }
                            })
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
                            .into_any_element(),
                        ResponseTab::Headers => Editor::new(&self.headers_editor)
                            .readonly(true)
                            .h_full()
                            .aria_label("Response headers")
                            .context_menu(move |_, _, cx| {
                                build_editor_context_menu(
                                    &headers_menu_editor,
                                    false,
                                    true,
                                    false,
                                    cx,
                                )
                            })
                            .into_any_element(),
                    }),
            )
    }
}
