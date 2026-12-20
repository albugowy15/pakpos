//! Shared collection-variable assistance for single-line inputs, the Body
//! code editor, and the editable `VariableHoverCard`.

use std::{sync::Arc, time::Duration};

use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UnderlineStyle, WeakEntity, Window, anchored,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{
            CompletionProvider, EditorState, InlineToken, Input, InputContent, InputEvent,
            InputState, InputToken, RangeDecoration, RangeDecorationCollection,
            RangeDecorationStyle, Rope, RopeExt as _, TextDecoration, TextDecorationCollection,
        },
        list::{ListDelegate, ListItem, ListState},
        v_flex,
    },
    deferred, div,
    prelude::FluentBuilder as _,
    px, rems,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};
use pakpos::{
    config::SECRET_VALUE_MASK,
    variables::{
        CollectionVariable, CompletionQuery, PlaceholderSpan, VariableEdit, VariableStatus,
        completion_query, filter_completions, find_placeholders, lookup_variable_display,
    },
};

use crate::app::store::WorkspaceStore;

/// Skip live body decorations above 512 KiB to protect interactive frame budgets.
const BODY_DECORATION_MAX_BYTES: usize = 512 * 1024;
const HOVER_OPEN_DELAY: Duration = Duration::from_millis(150);
const HOVER_CLOSE_DELAY: Duration = Duration::from_millis(200);

/// Semantic `(foreground, fill)` colors shared across single-line tokens,
/// Body editor decorations, status summaries, and the hover card.
pub(crate) fn status_colors(status: VariableStatus, cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    match status {
        VariableStatus::Resolved => (theme.info, theme.info.opacity(0.14)),
        VariableStatus::Disabled => (theme.warning, theme.warning.opacity(0.16)),
        VariableStatus::Undefined => (theme.danger, theme.danger.opacity(0.16)),
    }
}

fn build_variable_token_content(
    base: InputContent,
    text: &str,
    mut should_skip: impl FnMut(&PlaceholderSpan) -> bool,
) -> InputContent {
    let mut content = base;
    if text.contains("{{") {
        for span in find_placeholders(text) {
            if should_skip(&span) {
                continue;
            }
            let Some(raw) = text.get(span.range.clone()) else {
                continue;
            };
            let token = InlineToken::new(span.name, raw.to_owned()).with_label(raw.to_owned());
            if let Ok(updated) = content.clone().with_token(span.range, token) {
                content = updated;
            }
        }
    }
    content
}

/// Builds an [`InputContent`] with atomic inline tokens attached to every valid
/// `{{name}}` placeholder in `text`. Used for programmatic loads (`set_value`).
pub(crate) fn content_with_variable_tokens(text: &str) -> InputContent {
    build_variable_token_content(InputContent::new(text.to_owned()), text, |_| false)
}

/// Re-synchronizes inline variable tokens on a single-line `InputState` after
/// user edits, skipping any placeholder that strictly contains the caret or a
/// selection edge so unfinished edits never raise `SplitsSelection`.
pub(crate) fn sync_variable_tokens(input: &Entity<InputState>, cx: &mut App) {
    input.update(cx, |state, cx| {
        let value = state.value();
        let text = value.as_ref();
        let cursor = state.cursor();
        let selection = state.selected_range();
        let content =
            build_variable_token_content(InputContent::new(value.clone()), text, |span| {
                let splits_caret = span.range.start < cursor && cursor < span.range.end;
                let splits_sel_start =
                    span.range.start < selection.start && selection.start < span.range.end;
                let splits_sel_end =
                    span.range.start < selection.end && selection.end < span.range.end;
                splits_caret || splits_sel_start || splits_sel_end
            });
        // `set_tokens` is a no-op when spans are unchanged and never emits
        // `InputEvent::Change`, avoiding feedback loops and preserving undo.
        let _ = state.set_tokens(content, cx);
    });
}

/// Shared two-column `{{name}}` + truncated value preview row used in the
/// completion popup and request variables popover.
#[derive(gpui_kit::IntoElement)]
pub(crate) struct VariablePreviewRow {
    name: SharedString,
    value: SharedString,
    name_color: Hsla,
    value_color: Hsla,
    secret: bool,
}

impl VariablePreviewRow {
    pub(crate) fn new(
        name: impl Into<SharedString>,
        value: impl Into<SharedString>,
        name_color: Hsla,
        value_color: Hsla,
        secret: bool,
    ) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            name_color,
            value_color,
            secret,
        }
    }
}

impl gpui_kit::RenderOnce for VariablePreviewRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_family(mono_font)
                    .text_color(self.name_color)
                    .child(format!("{{{{{}}}}}", self.name)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(self.value_color)
                    .when(self.secret, gpui_kit::Styled::italic)
                    .child(self.value),
            )
    }
}

/// Origin input or editor that triggered [`VariableHoverCard`] (used to restore
/// focus when dismissed via `Escape`).
#[derive(Debug, Clone)]
pub(crate) enum HoverOrigin {
    Input(WeakEntity<InputState>),
    Body(WeakEntity<EditorState>),
}

/// Frame-local context passed to [`variable_input`] so every single-line field
/// recolors tokens cleanly whenever collection variables change.
pub(crate) struct VariableInputContext<'a> {
    pub(crate) variables: &'a Arc<Vec<CollectionVariable>>,
    pub(crate) completion: &'a Entity<ListState<VariableCompletionDelegate>>,
    pub(crate) hover_card: &'a WeakEntity<VariableHoverCard>,
    pub(crate) mono_font: SharedString,
    pub(crate) aria_label: &'static str,
}

/// Builds a single-line `Input` with semantic status token styling, hover-to-edit
/// forwarding, and `{{` completion popup attachment.
pub(crate) fn variable_input(input: &Entity<InputState>, ctx: VariableInputContext<'_>) -> Input {
    let variables = Arc::clone(ctx.variables);
    let hover_card = ctx.hover_card.clone();
    let origin_input = input.downgrade();

    Input::new(input)
        .font_family(ctx.mono_font)
        .aria_label(ctx.aria_label)
        .list(ctx.completion)
        .token(move |token_ctx, _, cx| {
            let info = lookup_variable_display(token_ctx.token().id().as_ref(), &variables);
            let (fg, fill) = status_colors(info.status, cx);
            let mono = cx.theme().mono_font_family.clone();
            InputToken::new(token_ctx)
                .font_family(mono)
                .bg(fill)
                .text_color(fg)
                .border_color(if token_ctx.is_selected() {
                    fg
                } else {
                    fg.opacity(0.65)
                })
                .when(info.status == VariableStatus::Undefined, |this| {
                    this.underline()
                })
        })
        .on_token_hover(move |event, window, cx| {
            let hovered = event.is_hovered();
            let name = event.token().id().to_string();
            let anchor = event.bounds();
            let origin = HoverOrigin::Input(origin_input.clone());
            let _ = hover_card.update(cx, |card, cx| {
                if hovered {
                    card.on_trigger_hover(
                        HoverTarget {
                            name,
                            anchor,
                            origin,
                        },
                        window,
                        cx,
                    );
                } else {
                    card.on_trigger_leave(cx);
                }
            });
        })
}

#[derive(Clone, Debug)]
struct CompletionRow {
    name: String,
    preview: String,
    secret: bool,
}

/// `ListDelegate` backing `Input::list` autocomplete for single-line fields.
pub(crate) struct VariableCompletionDelegate {
    input: WeakEntity<InputState>,
    store: WeakEntity<WorkspaceStore>,
    active_query: Option<CompletionQuery>,
    items: Vec<CompletionRow>,
    selected_index: Option<IndexPath>,
}

impl VariableCompletionDelegate {
    pub(crate) fn new(input: WeakEntity<InputState>, store: WeakEntity<WorkspaceStore>) -> Self {
        Self {
            input,
            store,
            active_query: None,
            items: Vec::new(),
            selected_index: None,
        }
    }

    fn clear(&mut self, cx: &mut Context<ListState<Self>>) {
        self.active_query = None;
        self.items.clear();
        self.selected_index = None;
        cx.notify();
    }
}

impl ListDelegate for VariableCompletionDelegate {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        _query: &str,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        let Some((text, cursor)) = self
            .input
            .read_with(cx, |input, _| (input.value().to_string(), input.cursor()))
            .ok()
        else {
            self.clear(cx);
            return Task::ready(());
        };
        let Some(query) = completion_query(&text, cursor) else {
            self.clear(cx);
            return Task::ready(());
        };
        let variables = self
            .store
            .read_with(cx, |store, _| store.shared_active_variables())
            .unwrap_or_default();
        self.items = filter_completions(&query.prefix, &variables)
            .into_iter()
            .map(|variable| {
                let preview = if variable.secret {
                    SECRET_VALUE_MASK.to_owned()
                } else {
                    variable.value.clone()
                };
                CompletionRow {
                    name: variable.name.trim().to_owned(),
                    preview,
                    secret: variable.secret,
                }
            })
            .collect();
        self.active_query = Some(query);
        self.selected_index = None;
        cx.notify();
        Task::ready(())
    }

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.items.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let row = self.items.get(ix.row)?;
        let selected = self.selected_index == Some(ix);
        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let info = theme.info;
        let preview = if row.preview.is_empty() {
            "empty".to_owned()
        } else {
            row.preview.clone()
        };

        Some(
            ListItem::new(ix)
                .selected(selected)
                .child(VariablePreviewRow::new(
                    row.name.clone(),
                    preview,
                    info,
                    muted_fg,
                    row.secret,
                )),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }

    fn confirm(
        &mut self,
        _secondary: bool,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        let Some(ix) = self.selected_index else {
            return;
        };
        let Some(row) = self.items.get(ix.row).cloned() else {
            return;
        };
        let Some(query) = self.active_query.take() else {
            return;
        };
        let raw = format!("{{{{{}}}}}", row.name);
        let token = InlineToken::new(row.name, raw.clone()).with_label(raw);
        let _ = self.input.update(cx, |input, cx| {
            let _ = input.replace_range_with_token(query.replace, token, window, cx);
        });
        self.items.clear();
        self.selected_index = None;
        cx.notify();
    }

    fn cancel(&mut self, _window: &mut Window, cx: &mut Context<ListState<Self>>) {
        self.active_query = None;
        self.items.clear();
        self.selected_index = None;
        cx.notify();
    }
}

/// Manages background fill and foreground/underline decorations for `{{name}}`
/// placeholders inside the Body `EditorState`.
pub(crate) struct VariableBodyDecorations {
    fills: RangeDecorationCollection,
    texts: TextDecorationCollection,
}

impl VariableBodyDecorations {
    pub(crate) fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let fills = editor.update(cx, |state, cx| {
            state.create_range_decorations_collection(Vec::new(), cx)
        });
        let texts = editor.update(cx, |state, cx| {
            state.create_decorations_collection(Vec::new(), cx)
        });
        Self { fills, texts }
    }

    /// Recomputes placeholder decorations for `editor` and returns the scanned
    /// spans for pointer hover hit-testing.
    pub(crate) fn sync(
        &self,
        editor: &Entity<EditorState>,
        variables: &[CollectionVariable],
        cx: &mut App,
    ) -> Vec<PlaceholderSpan> {
        let text = editor.read(cx).value();
        if text.len() > BODY_DECORATION_MAX_BYTES || !text.contains("{{") {
            self.fills.set(Vec::new(), cx);
            self.texts.set(Vec::new(), cx);
            return Vec::new();
        }
        let spans = find_placeholders(text.as_ref());
        let mut fills = Vec::with_capacity(spans.len());
        let mut texts = Vec::with_capacity(spans.len());
        for span in &spans {
            let info = lookup_variable_display(&span.name, variables);
            let (fg, fill) = status_colors(info.status, cx);
            fills.push(
                RangeDecoration::new(span.range.clone())
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(fill),
            );
            let underline = (info.status == VariableStatus::Undefined).then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(fg),
                wavy: true,
            });
            texts.push(TextDecoration::new(
                span.range.clone(),
                HighlightStyle {
                    color: Some(fg),
                    underline,
                    ..HighlightStyle::default()
                },
            ));
        }
        self.fills.set(fills, cx);
        self.texts.set(texts, cx);
        spans
    }
}

/// LSP `CompletionProvider` offering active collection variables inside the Body editor.
pub(crate) struct VariableCompletionProvider {
    store: WeakEntity<WorkspaceStore>,
}

impl VariableCompletionProvider {
    pub(crate) const fn new(store: WeakEntity<WorkspaceStore>) -> Self {
        Self { store }
    }
}

impl CompletionProvider for VariableCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui_kit::Result<CompletionResponse>> {
        let content = text.to_string();
        let Some(query) = completion_query(&content, offset) else {
            return Task::ready(Ok(CompletionResponse::Array(Vec::new())));
        };
        let variables = self
            .store
            .read_with(cx, |store, _| store.shared_active_variables())
            .unwrap_or_default();
        let start = text.offset_to_position(query.replace.start);
        let end = text.offset_to_position(query.replace.end);
        let edit_range = lsp_types::Range { start, end };
        let items: Vec<CompletionItem> = filter_completions(&query.prefix, &variables)
            .into_iter()
            .map(|variable| {
                let name = variable.name.trim();
                let inserted = format!("{{{{{name}}}}}");
                let detail = if variable.secret {
                    "Secret".to_owned()
                } else {
                    variable.value.clone()
                };
                CompletionItem {
                    label: inserted.clone(),
                    kind: Some(CompletionItemKind::VARIABLE),
                    detail: Some(detail),
                    filter_text: Some(format!("{{{{{name}}}}}")),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range: edit_range,
                        new_text: inserted,
                    })),
                    ..CompletionItem::default()
                }
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text.contains('{')
    }
}

/// Active trigger metadata for [`VariableHoverCard`].
#[derive(Debug, Clone)]
pub(crate) struct HoverTarget {
    pub(crate) name: String,
    pub(crate) anchor: Bounds<Pixels>,
    pub(crate) origin: HoverOrigin,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum VariableHoverCardEvent {
    OpenVariables,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DraftState {
    #[default]
    Clean,
    Dirty,
    Syncing,
}

#[derive(Default)]
struct HoverPresence {
    card_hovered: bool,
    trigger_hovered: bool,
}

/// Single-per-window floating card allowing users to inspect, edit, enable, or
/// create a collection variable directly from a hovered `{{name}}` placeholder.
pub(crate) struct VariableHoverCard {
    store: Entity<WorkspaceStore>,
    target: Option<HoverTarget>,
    value_input: Entity<InputState>,
    enabled: bool,
    status: VariableStatus,
    secret: bool,
    draft: DraftState,
    hover: HoverPresence,
    open_task: Option<Task<()>>,
    close_task: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<VariableHoverCardEvent> for VariableHoverCard {}

impl VariableHoverCard {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        let input_sub = cx.subscribe_in(
            &value_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if this.draft != DraftState::Syncing {
                        this.draft = DraftState::Dirty;
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.commit_and_close(window, cx);
                }
                InputEvent::Blur => {
                    this.schedule_close(cx);
                }
                InputEvent::Focus => {
                    this.close_task = None;
                }
            },
        );
        let store_sub = cx.subscribe_in(
            &store,
            window,
            |this, _, event: &crate::app::store::WorkspaceEvent, window, cx| match event {
                crate::app::store::WorkspaceEvent::CollectionOpened => {
                    this.close_without_commit(false, window, cx);
                }
                crate::app::store::WorkspaceEvent::VariablesUpdated => {
                    this.resync_open_target(window, cx);
                }
                _ => {}
            },
        );
        Self {
            store,
            target: None,
            value_input,
            enabled: true,
            status: VariableStatus::Undefined,
            secret: false,
            draft: DraftState::Clean,
            hover: HoverPresence::default(),
            open_task: None,
            close_task: None,
            _subscriptions: [input_sub, store_sub],
        }
    }

    pub(crate) fn on_trigger_hover(
        &mut self,
        target: HoverTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hover.trigger_hovered = true;
        self.close_task = None;
        if let Some(current) = &self.target
            && current.name == target.name
        {
            self.target = Some(target);
            cx.notify();
            return;
        }
        self.open_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOVER_OPEN_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.hover.trigger_hovered {
                    this.open_target(target, window, cx);
                }
            });
        }));
    }

    pub(crate) fn on_trigger_leave(&mut self, cx: &mut Context<Self>) {
        self.hover.trigger_hovered = false;
        self.open_task = None;
        self.schedule_close(cx);
    }

    #[cfg(test)]
    pub(crate) fn open_immediately(
        &mut self,
        target: HoverTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_target(target, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn value_input(&self) -> &Entity<InputState> {
        &self.value_input
    }

    fn open_target(&mut self, target: HoverTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft == DraftState::Dirty {
            self.commit_current(cx);
        }
        self.target = Some(target);
        self.sync_fields_from_store(window, cx);
        cx.notify();
    }

    fn resync_open_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.target.is_none() || self.draft == DraftState::Dirty {
            return;
        }
        self.sync_fields_from_store(window, cx);
        cx.notify();
    }

    fn sync_fields_from_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.target.as_ref().map(|t| t.name.clone()) else {
            return;
        };
        let variables = self.store.read(cx).active_variables();
        let info = lookup_variable_display(&name, variables);
        let winning_raw_value = variables
            .iter()
            .rev()
            .find(|var| var.enabled && var.name.trim() == name.trim())
            .or_else(|| {
                variables
                    .iter()
                    .rev()
                    .find(|var| !var.enabled && var.name.trim() == name.trim())
            })
            .map_or_default(|var| var.value.clone());

        self.status = info.status;
        self.secret = info.secret;
        self.enabled = info.status != VariableStatus::Disabled;
        self.draft = DraftState::Syncing;
        self.value_input.update(cx, |input, cx| {
            input.set_masked(self.secret, window, cx);
            input.set_value(winning_raw_value, window, cx);
        });
        self.draft = DraftState::Clean;
    }

    fn schedule_close(&mut self, cx: &mut Context<Self>) {
        if self.target.is_none() {
            return;
        }
        self.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_CLOSE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.hover.trigger_hovered || this.hover.card_hovered {
                    return;
                }
                if this.draft == DraftState::Dirty {
                    this.commit_current(cx);
                }
                this.target = None;
                cx.notify();
            });
        }));
    }

    fn commit_current(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.target.as_ref().map(|t| t.name.clone()) else {
            return;
        };
        let value = self.value_input.read(cx).value().to_string();
        let enabled = self.enabled;
        self.draft = DraftState::Clean;
        self.store.update(cx, |store, cx| {
            store.apply_variable_edit(
                VariableEdit {
                    name,
                    value,
                    enabled,
                },
                cx,
            );
        });
    }

    fn commit_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_current(cx);
        self.close_without_commit(true, window, cx);
    }

    fn close_without_commit(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = self.target.take().map(|t| t.origin);
        self.draft = DraftState::Clean;
        self.hover.card_hovered = false;
        self.hover.trigger_hovered = false;
        self.close_task = None;
        self.open_task = None;
        if restore_focus && let Some(origin) = origin {
            restore_origin_focus(&origin, window, cx);
        }
        cx.notify();
    }

    fn render_footer(is_undefined: bool, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_1()
            .child(
                Button::new("variable-hover-manage")
                    .ghost()
                    .small()
                    .icon(LucideIcon::Braces)
                    .label("Manage variables")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_without_commit(false, window, cx);
                        cx.emit(VariableHoverCardEvent::OpenVariables);
                    })),
            )
            .when(is_undefined, |this| {
                this.child(
                    Button::new("variable-hover-add")
                        .primary()
                        .small()
                        .label("Add variable")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.enabled = true;
                            this.commit_and_close(window, cx);
                        })),
                )
            })
    }
}

fn restore_origin_focus(origin: &HoverOrigin, window: &mut Window, cx: &mut App) {
    match origin {
        HoverOrigin::Input(weak) => {
            let _ = weak.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        }
        HoverOrigin::Body(weak) => {
            let _ = weak.update(cx, |editor, cx| {
                let handle: FocusHandle = editor.focus_handle(cx);
                handle.focus(window, cx);
            });
        }
    }
}

impl Render for VariableHoverCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(target) = self.target.clone() else {
            return div().into_any_element();
        };
        let (fg, _fill) = status_colors(self.status, cx);
        let status_label = match self.status {
            VariableStatus::Resolved => "Resolved",
            VariableStatus::Disabled => "Disabled",
            VariableStatus::Undefined => "Undefined",
        };
        let theme = cx.theme();
        let bg = theme.popover;
        let popover_fg = theme.popover_foreground;
        let border = theme.border;
        let radius = theme.radius;
        let mono_font = theme.mono_font_family.clone();
        let is_disabled = self.status == VariableStatus::Disabled;
        let is_undefined = self.status == VariableStatus::Undefined;
        let is_secret = self.secret;
        let name = target.name;

        deferred(
            anchored()
                .position(target.anchor.bottom_left())
                .snap_to_window_with_margin(window.rem_size() * 0.5)
                .child(
                    v_flex()
                        .id(SharedString::from(format!("variable-hover-card-{name}")))
                        .occlude()
                        .w(rems(18.0))
                        .p_3()
                        .gap_2()
                        .bg(bg)
                        .text_color(popover_fg)
                        .border_1()
                        .border_color(border)
                        .rounded(radius)
                        .shadow_md()
                        .on_hover(cx.listener(|this, hovered, _, cx| {
                            this.hover.card_hovered = *hovered;
                            if *hovered {
                                this.close_task = None;
                            } else {
                                this.schedule_close(cx);
                            }
                        }))
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.close_without_commit(true, window, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_family(mono_font.clone())
                                        .text_color(fg)
                                        .child(format!("{{{{{name}}}}}")),
                                )
                                .child(div().text_xs().text_color(fg).child(status_label)),
                        )
                        .child(
                            Input::new(&self.value_input)
                                .id("variable-hover-value")
                                .small()
                                .font_family(mono_font)
                                .when(is_secret, Input::mask_toggle)
                                .aria_label("Variable value"),
                        )
                        .when(is_disabled, |this| {
                            this.child(
                                Checkbox::new("variable-hover-enable")
                                    .checked(self.enabled)
                                    .label("Enable")
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.enabled = *checked;
                                        this.draft = DraftState::Dirty;
                                        this.commit_current(cx);
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(Self::render_footer(is_undefined, cx)),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }
}
