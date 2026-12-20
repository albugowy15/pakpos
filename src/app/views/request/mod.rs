//! Request composer view: HTTP method selector, URL input, Send/Cancel split
//! button, Params tab, Headers tab, and Body tab (None, JSON, XML, Form URL
//! Encoded, Multipart, Plain Text).

use std::{borrow::Cow, path::PathBuf, rc::Rc, sync::Arc};

use self::rows::{
    FORM_SPEC, HEADERS_SPEC, KeyValueList, KeyValueRow, ListTopPadding, MultipartKind,
    MultipartKindChoice, MultipartRow, PARAMS_SPEC, render_key_value_list,
};

use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, MouseMoveEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _, DropdownButton},
        checkbox::Checkbox,
        collapsible::Collapsible,
        h_flex,
        input::{Editor, EditorState, InputEvent, InputState, TabSize},
        list::ListState,
        popover::Popover,
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};
use pakpos::{
    body_format::{BodyFormat, format_body},
    config::{EDITOR_INDENT_WIDTH, EDITOR_TAB_WIDTH, SUPPORTED_METHODS},
    models::{
        BodyMode, DefaultHeader, KeyValue, Method, MultipartField, MultipartValue, Request,
        RequestBody, default_headers,
    },
    variables::{
        CollectionVariable, PlaceholderSpan, VariableStatus, inspect_request_variables,
        preview_resolved_url,
    },
};

use crate::app::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        SendRequest, WORKSPACE_KEY_CONTEXT,
        dialogs::prompt_single_file,
        editor::folding::{
            EditorMenuOptions, FoldSync, attach_fold_actions, build_editor_context_menu,
            configure_foldable_editor,
        },
        editor::variables::{
            HoverOrigin, HoverTarget, VariableBodyDecorations, VariableCompletionDelegate,
            VariableCompletionProvider, VariableHoverCard, VariableHoverCardEvent,
            VariableInputContext, VariablePreviewRow, content_with_variable_tokens, status_colors,
            sync_variable_tokens, variable_input,
        },
        emit_menu_item, inset_box, method_shared_label, push_toast,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MethodChoice(pub(crate) Method);

impl SelectItem for MethodChoice {
    type Value = Method;

    fn title(&self) -> SharedString {
        method_shared_label(&self.0)
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BodyModeChoice(BodyMode);

impl SelectItem for BodyModeChoice {
    type Value = BodyMode;

    fn title(&self) -> SharedString {
        self.0.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RequestTab {
    #[default]
    Params,
    Headers,
    Body,
}

#[derive(Debug, Clone)]
pub(crate) enum RequestPaneEvent {
    AutosaveRequested,
    BodyModeChanged(BodyMode),
    SendRequested,
    CopyCurl,
    PasteCurl,
    OpenVariables,
}

pub(crate) struct RequestPaneView {
    store: Entity<WorkspaceStore>,
    last_is_running: bool,
    method_select: Entity<SelectState<SearchableVec<MethodChoice>>>,
    url_input: Entity<InputState>,
    url_completion: Entity<ListState<VariableCompletionDelegate>>,
    active_tab: RequestTab,
    next_row_id: usize,
    params: KeyValueList,
    headers: KeyValueList,
    default_headers_expanded: bool,
    body_mode_select: Entity<SelectState<SearchableVec<BodyModeChoice>>>,
    body_mode: BodyMode,
    body_editor: Entity<EditorState>,
    body_folds: FoldSync,
    body_var_decorations: VariableBodyDecorations,
    body_var_spans: Vec<PlaceholderSpan>,
    hover_card: Entity<VariableHoverCard>,
    variables_popover_open: bool,
    form_rows: KeyValueList,
    multipart_rows: Vec<MultipartRow>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RequestPaneEvent> for RequestPaneView {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextBodyMode {
    Json,
    Xml,
    Text,
}

#[derive(Debug)]
struct TextBodyConfig {
    language: &'static str,
    format: BodyFormat,
    aria_label: &'static str,
    format_label: &'static str,
}

impl TextBodyMode {
    const fn from_body_mode(mode: BodyMode) -> Option<Self> {
        match mode {
            BodyMode::Json => Some(Self::Json),
            BodyMode::Xml => Some(Self::Xml),
            BodyMode::Text => Some(Self::Text),
            BodyMode::None | BodyMode::FormUrlEncoded | BodyMode::Multipart => None,
        }
    }

    const fn config(self) -> &'static TextBodyConfig {
        const JSON: TextBodyConfig = TextBodyConfig {
            language: "json",
            format: BodyFormat::Json,
            aria_label: "JSON request body",
            format_label: "Format JSON",
        };
        const XML: TextBodyConfig = TextBodyConfig {
            language: "xml",
            format: BodyFormat::Xml,
            aria_label: "XML request body",
            format_label: "Format XML",
        };
        const TEXT: TextBodyConfig = TextBodyConfig {
            language: "text",
            format: BodyFormat::Auto,
            aria_label: "Text request body",
            format_label: "Format body (JSON or XML)",
        };
        match self {
            Self::Json => &JSON,
            Self::Xml => &XML,
            Self::Text => &TEXT,
        }
    }
}

impl RequestPaneView {
    pub(crate) fn new(
        store: Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let method_items = SearchableVec::new(
            SUPPORTED_METHODS
                .iter()
                .cloned()
                .map(MethodChoice)
                .collect::<Vec<_>>(),
        );
        let method_select = cx.new(|cx| {
            let mut state = SelectState::new(method_items, None, window, cx);
            state.set_selected_value(&Method::GET, window, cx);
            state
        });

        let url_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/resource"));
        let url_completion = cx.new(|cx| {
            ListState::new(
                VariableCompletionDelegate::new(url_input.downgrade(), store.downgrade()),
                window,
                cx,
            )
        });

        let body_mode_items = SearchableVec::new(
            BodyMode::ALL
                .iter()
                .copied()
                .map(BodyModeChoice)
                .collect::<Vec<_>>(),
        );
        let body_mode_select = cx.new(|cx| {
            let mut state = SelectState::new(body_mode_items, None, window, cx);
            state.set_selected_value(&BodyMode::None, window, cx);
            state
        });

        let body_editor = build_body_editor("text", &store, window, cx);
        let body_folds = FoldSync::new(body_editor.clone());
        let body_var_decorations = VariableBodyDecorations::new(&body_editor, cx);
        let hover_card = cx.new(|cx| VariableHoverCard::new(store.clone(), window, cx));
        let subscriptions = Self::wire_subscriptions(
            &store,
            &method_select,
            &url_input,
            &body_mode_select,
            &body_editor,
            &hover_card,
            window,
            cx,
        );

        let initial_is_running = store.read(cx).is_request_running();

        let mut view = Self {
            store,
            last_is_running: initial_is_running,
            method_select,
            url_input,
            url_completion,
            active_tab: RequestTab::Params,
            next_row_id: 1,
            params: KeyValueList::new(&PARAMS_SPEC),
            headers: KeyValueList::new(&HEADERS_SPEC),
            default_headers_expanded: true,
            body_mode_select,
            body_mode: BodyMode::None,
            body_editor,
            body_folds,
            body_var_decorations,
            body_var_spans: Vec::new(),
            hover_card,
            variables_popover_open: false,
            form_rows: KeyValueList::new(&FORM_SPEC),
            multipart_rows: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.push_kv_row(Self::params_mut, true, "", "", window, cx);
        view.push_kv_row(Self::headers_mut, true, "", "", window, cx);
        view
    }

    pub(crate) fn refresh_variable_decorations(&mut self, cx: &mut Context<Self>) {
        let variables = self.store.read(cx).shared_active_variables();
        self.body_var_spans = self
            .body_var_decorations
            .sync(&self.body_editor, &variables, cx);
    }

    const fn alloc_row_id(&mut self) -> usize {
        let id = self.next_row_id;
        self.next_row_id = self.next_row_id.wrapping_add(1);
        id
    }

    const fn params_mut(&mut self) -> &mut KeyValueList {
        &mut self.params
    }

    const fn headers_mut(&mut self) -> &mut KeyValueList {
        &mut self.headers
    }

    const fn form_rows_mut(&mut self) -> &mut KeyValueList {
        &mut self.form_rows
    }

    const fn body_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.body_folds
    }

    pub(super) fn subscribe_row_input(
        input: &Entity<InputState>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            input,
            window,
            |_, entity, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    sync_variable_tokens(entity, cx);
                    cx.notify();
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => cx.emit(RequestPaneEvent::SendRequested),
                _ => {}
            },
        )
    }

    fn current_default_headers(&self, cx: &App) -> Vec<DefaultHeader> {
        let active_names = self.headers.rows.iter().filter_map(|row| {
            if !row.enabled {
                return None;
            }
            let name = row.name.read(cx).value();
            let value = row.value.read(cx).value();
            if name.trim().is_empty() && value.is_empty() {
                None
            } else {
                Some(name)
            }
        });
        default_headers(self.body_mode, active_names)
    }

    fn push_kv_row(
        &mut self,
        get_list: fn(&mut Self) -> &mut KeyValueList,
        enabled: bool,
        name_text: &str,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_row_id();
        let store = self.store.clone();
        get_list(self).push_row(id, enabled, name_text, value_text, &store, window, cx);
    }

    fn apply_kv_list(
        &mut self,
        get_list: fn(&mut Self) -> &mut KeyValueList,
        items: &[KeyValue],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        get_list(self).rows.clear();
        if items.is_empty() {
            self.push_kv_row(get_list, true, "", "", window, cx);
        } else {
            for item in items {
                self.push_kv_row(get_list, item.enabled, &item.name, &item.value, window, cx);
            }
        }
    }

    fn push_multipart_row(
        &mut self,
        enabled: bool,
        name_text: &str,
        kind: MultipartKind,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_row_id();
        let store = self.store.clone();
        let row = KeyValueRow::new(
            id,
            enabled,
            ("Field name", kind.value_placeholder()),
            (name_text, value_text),
            &store,
            window,
            cx,
        );
        let kind_select = cx.new(|cx| {
            let items = SearchableVec::new(vec![
                MultipartKindChoice(MultipartKind::Text),
                MultipartKindChoice(MultipartKind::File),
            ]);
            let mut state = SelectState::new(items, None, window, cx);
            state.set_selected_value(&kind, window, cx);
            state
        });
        let kind_sub = cx.subscribe_in(
            &kind_select,
            window,
            move |this, _, event: &SelectEvent<SearchableVec<MultipartKindChoice>>, window, cx| {
                let SelectEvent::Confirm(Some(new_kind)) = event else {
                    return;
                };
                if let Some(item) = this.multipart_rows.iter().find(|r| r.row.id == id) {
                    let placeholder = new_kind.value_placeholder();
                    item.row.value.update(cx, |input, cx| {
                        input.set_placeholder(placeholder, window, cx);
                    });
                    cx.notify();
                }
            },
        );
        self.multipart_rows.push(MultipartRow {
            row,
            kind_select,
            _kind_sub: kind_sub,
        });
    }

    fn handle_body_mode_selected(
        &mut self,
        next_mode: BodyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if next_mode == self.body_mode {
            return;
        }
        if self.store.read(cx).active_request_id().is_some() {
            // Keep `self.body_mode` at the outgoing mode until WorkspaceStore
            // collects and persists the outgoing body and loads `next_mode`.
            cx.emit(RequestPaneEvent::BodyModeChanged(next_mode));
        } else {
            self.apply_local_body_mode(next_mode, window, cx);
        }
    }

    /// Switches body mode locally when no persisted request is active (such as
    /// in an empty collection or standalone pane tests).
    fn apply_local_body_mode(
        &mut self,
        mode: BodyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body_mode = mode;
        if let Some(text_mode) = TextBodyMode::from_body_mode(mode) {
            let config = text_mode.config();
            self.body_editor.update(cx, |editor, cx| {
                editor.unfold_all(cx);
                editor.set_highlighter(config.language, cx);
            });
            self.body_folds
                .refresh_after_programmatic_update(Self::body_folds_mut, cx);
        }
        if mode == BodyMode::FormUrlEncoded && self.form_rows.rows.is_empty() {
            self.push_kv_row(Self::form_rows_mut, true, "", "", window, cx);
        }
        if mode == BodyMode::Multipart && self.multipart_rows.is_empty() {
            self.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
        }
        cx.notify();
    }

    pub(crate) fn collect_request(&self, cx: &App) -> Request {
        let method = self
            .method_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or(Method::GET);
        let url = self.url_input.read(cx).value().to_string();
        let params = self.params.collect(cx);
        let headers = self.headers.collect(cx);
        let body = match self.body_mode {
            BodyMode::None => RequestBody::None,
            BodyMode::Json => RequestBody::Json(self.body_editor.read(cx).value().to_string()),
            BodyMode::Xml => RequestBody::Xml(self.body_editor.read(cx).value().to_string()),
            BodyMode::Text => RequestBody::Text(self.body_editor.read(cx).value().to_string()),
            BodyMode::FormUrlEncoded => RequestBody::FormUrlEncoded(self.form_rows.collect(cx)),
            BodyMode::Multipart => RequestBody::Multipart(
                self.multipart_rows
                    .iter()
                    .map(|item| MultipartField {
                        enabled: item.row.enabled,
                        name: item.row.name.read(cx).value().to_string(),
                        value: match item.kind(cx) {
                            MultipartKind::Text => {
                                MultipartValue::Text(item.row.value.read(cx).value().to_string())
                            }
                            MultipartKind::File => MultipartValue::File(PathBuf::from(
                                item.row.value.read(cx).value().as_str(),
                            )),
                        },
                    })
                    .collect(),
            ),
        };

        Request {
            method,
            url,
            params,
            headers,
            body,
        }
    }

    pub(crate) fn apply_request(
        &mut self,
        request: &Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.method_select.update(cx, |select, cx| {
            select.set_selected_value(&request.method, window, cx);
        });
        self.url_input.update(cx, |input, cx| {
            input.set_value(content_with_variable_tokens(&request.url), window, cx);
        });

        self.apply_kv_list(Self::params_mut, &request.params, window, cx);
        self.apply_kv_list(Self::headers_mut, &request.headers, window, cx);

        let mode = request.body.mode();
        self.body_mode = mode;
        self.body_mode_select.update(cx, |select, cx| {
            select.set_selected_value(&mode, window, cx);
        });

        let (editor_lang, editor_text) = match &request.body {
            RequestBody::Json(body) => ("json", body.as_str()),
            RequestBody::Xml(body) => ("xml", body.as_str()),
            RequestBody::Text(body) => ("text", body.as_str()),
            RequestBody::None | RequestBody::FormUrlEncoded(_) | RequestBody::Multipart(_) => {
                ("text", "")
            }
        };
        self.body_editor.update(cx, |editor, cx| {
            editor.unfold_all(cx);
            editor.set_highlighter(editor_lang, cx);
            editor.set_value(editor_text, window, cx);
        });
        self.body_folds
            .refresh_after_programmatic_update(Self::body_folds_mut, cx);
        self.refresh_variable_decorations(cx);

        match &request.body {
            RequestBody::FormUrlEncoded(fields) => {
                self.apply_kv_list(Self::form_rows_mut, fields, window, cx);
            }
            _ => {
                self.form_rows.rows.clear();
            }
        }

        self.multipart_rows.clear();
        if let RequestBody::Multipart(fields) = &request.body {
            if fields.is_empty() {
                self.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
            } else {
                for field in fields {
                    let (kind, value) = match &field.value {
                        MultipartValue::Text(text) => {
                            (MultipartKind::Text, Cow::Borrowed(text.as_str()))
                        }
                        MultipartValue::File(path) => (MultipartKind::File, path.to_string_lossy()),
                    };
                    self.push_multipart_row(field.enabled, &field.name, kind, &value, window, cx);
                }
            }
        }

        cx.notify();
    }

    pub(crate) fn format_active_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text_mode) = TextBodyMode::from_body_mode(self.body_mode) else {
            return;
        };
        let format = text_mode.config().format;
        let current = self.body_editor.read(cx).value();
        match format_body(current.as_str(), format, EDITOR_INDENT_WIDTH) {
            Ok(formatted) => {
                if formatted != current.as_str() {
                    self.body_editor.update(cx, |state, cx| {
                        state.unfold_all(cx);
                        state.replace_all(formatted, window, cx);
                    });
                    self.body_folds
                        .refresh_after_programmatic_update(Self::body_folds_mut, cx);
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                }
            }
            Err(error) => {
                push_toast(window, cx, format!("Could not format body: {error}"), true);
            }
        }
    }

    #[cfg(test)]
    pub(crate) const fn body_editor(&self) -> &Entity<EditorState> {
        &self.body_editor
    }

    #[cfg(test)]
    pub(crate) fn show_headers_tab(&mut self, cx: &mut Context<Self>) {
        self.active_tab = RequestTab::Headers;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn show_body_tab(&mut self, cx: &mut Context<Self>) {
        self.active_tab = RequestTab::Body;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) const fn url_input(&self) -> &Entity<InputState> {
        &self.url_input
    }

    #[cfg(test)]
    pub(crate) const fn hover_card(&self) -> &Entity<VariableHoverCard> {
        &self.hover_card
    }

    #[cfg(test)]
    pub(crate) fn first_param_row_id(&self) -> Option<usize> {
        self.params.rows.first().map(|row| row.id)
    }

    #[cfg(test)]
    pub(crate) fn first_param_inputs(&self) -> Option<(Entity<InputState>, Entity<InputState>)> {
        self.params
            .rows
            .first()
            .map(|row| (row.name.clone(), row.value.clone()))
    }

    #[cfg(test)]
    pub(crate) fn first_header_row_id(&self) -> Option<usize> {
        self.headers.rows.first().map(|row| row.id)
    }

    #[cfg(test)]
    pub(crate) fn first_header_inputs(&self) -> Option<(Entity<InputState>, Entity<InputState>)> {
        self.headers
            .rows
            .first()
            .map(|row| (row.name.clone(), row.value.clone()))
    }

    #[cfg(test)]
    pub(crate) fn set_body_mode_for_test(
        &mut self,
        mode: BodyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body_mode_select.update(cx, |select, cx| {
            select.set_selected_value(&mode, window, cx);
        });
        self.handle_body_mode_selected(mode, window, cx);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "wires initial entity subscriptions before RequestPaneView is constructed"
    )]
    fn wire_subscriptions(
        store: &Entity<WorkspaceStore>,
        method_select: &Entity<SelectState<SearchableVec<MethodChoice>>>,
        url_input: &Entity<InputState>,
        body_mode_select: &Entity<SelectState<SearchableVec<BodyModeChoice>>>,
        body_editor: &Entity<EditorState>,
        hover_card: &Entity<VariableHoverCard>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![
            cx.observe(store, |this, store, cx| {
                let is_running = store.read(cx).is_request_running();
                if is_running != this.last_is_running {
                    this.last_is_running = is_running;
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                store,
                window,
                |this, _, event: &WorkspaceEvent, window, cx| match event {
                    WorkspaceEvent::RequestActivated(request) => match request {
                        Some(request) => this.apply_request(request, window, cx),
                        None => this.apply_request(&Request::default(), window, cx),
                    },
                    WorkspaceEvent::CollectionOpened | WorkspaceEvent::VariablesUpdated => {
                        this.refresh_variable_decorations(cx);
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                hover_card,
                window,
                |_, _, event: &VariableHoverCardEvent, _, cx| {
                    let VariableHoverCardEvent::OpenVariables = event;
                    cx.emit(RequestPaneEvent::OpenVariables);
                },
            ),
            cx.subscribe_in(
                method_select,
                window,
                |_, _, event: &SelectEvent<SearchableVec<MethodChoice>>, _, cx| {
                    if matches!(event, SelectEvent::Confirm(Some(_))) {
                        cx.emit(RequestPaneEvent::AutosaveRequested);
                    }
                },
            ),
            cx.subscribe_in(
                url_input,
                window,
                |_, entity, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        sync_variable_tokens(entity, cx);
                        cx.notify();
                    }
                    InputEvent::Blur => cx.emit(RequestPaneEvent::AutosaveRequested),
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => cx.emit(RequestPaneEvent::SendRequested),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                body_mode_select,
                window,
                |this, _, event: &SelectEvent<SearchableVec<BodyModeChoice>>, window, cx| {
                    if let SelectEvent::Confirm(Some(mode)) = event {
                        this.handle_body_mode_selected(*mode, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                body_editor,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        this.body_folds.refresh_after_edit(Self::body_folds_mut, cx);
                        this.refresh_variable_decorations(cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => cx.emit(RequestPaneEvent::SendRequested),
                    _ => {}
                },
            ),
            cx.observe(body_editor, |this, _, cx| {
                this.body_folds.enforce_cached_candidates(cx);
            }),
        ]
    }

    fn render_key_value_tab(
        get_list: fn(&mut Self) -> &mut KeyValueList,
        list: &KeyValueList,
        header: Option<AnyElement>,
        variables: &Arc<Vec<CollectionVariable>>,
        hover_card: &gpui_kit::WeakEntity<VariableHoverCard>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let spec = list.spec;
        let frame = VariableFieldFrame::new(variables, hover_card, cx);
        render_key_value_list(
            spec.scroll_id,
            spec.top_padding,
            header,
            list.rows.iter().map(|row| {
                let row_id = row.id;
                let enabled = row.enabled;
                h_flex()
                    .id((spec.row_prefix, row_id))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Checkbox::new((spec.enabled_prefix, row_id))
                            .checked(enabled)
                            .tooltip(spec.enabled_label)
                            .accessibility_label(spec.enabled_label)
                            .on_change(cx.listener(move |this, checked, _, cx| {
                                if let Some(item) =
                                    get_list(this).rows.iter_mut().find(|r| r.id == row_id)
                                {
                                    item.enabled = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(frame.cell(&row.name, &row.name_completion, spec.name_aria))
                    .child(frame.cell(&row.value, &row.value_completion, spec.value_aria))
                    .child(
                        Button::new((spec.remove_prefix, row_id))
                            .ghost()
                            .icon(LucideIcon::Trash)
                            .tooltip(spec.remove_label)
                            .accessibility_label(spec.remove_label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                get_list(this).rows.retain(|r| r.id != row_id);
                                cx.notify();
                            })),
                    )
            }),
            Button::new(spec.add_button_id)
                .outline()
                .icon(IconName::Plus)
                .label(spec.add_label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.push_kv_row(get_list, true, "", "", window, cx);
                    cx.notify();
                })),
        )
    }

    fn render_default_headers_section(&self, cx: &Context<Self>) -> AnyElement {
        let defaults = self.current_default_headers(cx);
        let toggle_label = format!("Default headers ({})", defaults.len());

        let theme = cx.theme();
        let border = theme.border;
        let mono_font = theme.mono_font_family.clone();
        let expanded = self.default_headers_expanded;

        Collapsible::new()
            .open(expanded)
            .w_full()
            .pb_2()
            .mb_1()
            .border_b_1()
            .border_color(border)
            .gap_1p5()
            .child(
                h_flex().w_full().items_center().child(
                    Button::new("default-headers-toggle")
                        .ghost()
                        .xsmall()
                        .aria_expanded(expanded)
                        .icon(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(toggle_label)
                        .tooltip("Headers sent automatically; add a matching header below to override (except User-Agent)")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.default_headers_expanded = !this.default_headers_expanded;
                            cx.notify();
                        })),
                ),
            )
            .content(
                v_flex()
                    .id("default-headers-list")
                    .w_full()
                    .gap_1()
                    .children(defaults.into_iter().enumerate().map(|(ix, header)| {
                        let overridden = header.overridden;
                        h_flex()
                            .id(("default-header-row", ix))
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(default_header_cell(
                                header.name,
                                overridden,
                                mono_font.clone(),
                                cx,
                            ))
                            .child(default_header_cell(
                                header.value,
                                overridden,
                                mono_font.clone(),
                                cx,
                            ))
                    })),
            )
            .into_any_element()
    }

    fn render_body_editor(&self, text_mode: TextBodyMode, cx: &Context<Self>) -> impl IntoElement {
        let config = text_mode.config();
        let is_empty = self.body_editor.read(cx).value().is_empty();
        let menu_editor = self.body_editor.clone();
        let hover_editor = self.body_editor.clone();
        let hover_card = self.hover_card.clone();
        let spans = self.body_var_spans.clone();

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .px_3()
            .pb_3()
            .pt_1()
            .child(
                attach_fold_actions(div().relative().size_full(), &self.body_editor)
                    .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                        let position = event.position;
                        let hit = hover_editor.read_with(cx, |editor, _| {
                            spans.iter().find_map(|span| {
                                let bounds = editor.range_to_bounds(&span.range)?;
                                bounds
                                    .contains(&position)
                                    .then(|| (span.name.clone(), bounds))
                            })
                        });
                        if let Some((name, anchor)) = hit {
                            let origin = HoverOrigin::Body(hover_editor.downgrade());
                            hover_card.update(cx, |card, cx| {
                                card.on_trigger_hover(
                                    HoverTarget {
                                        name,
                                        anchor,
                                        origin,
                                    },
                                    window,
                                    cx,
                                );
                            });
                        } else {
                            hover_card.update(cx, |card, cx| {
                                card.on_trigger_leave(cx);
                            });
                        }
                    })
                    .child(
                        Editor::new(&self.body_editor)
                            .h_full()
                            .aria_label(config.aria_label)
                            .context_menu(move |_, _, cx| {
                                build_editor_context_menu(
                                    &menu_editor,
                                    EditorMenuOptions::REQUEST_BODY,
                                    cx,
                                )
                            }),
                    )
                    .child(
                        div().absolute().bottom_3().right_4().child(
                            Button::new("format-body-button")
                                .outline()
                                .icon(IconName::FileText)
                                .label("Format")
                                .tooltip(config.format_label)
                                .accessibility_label(config.format_label)
                                .disabled(is_empty)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.format_active_body(window, cx);
                                })),
                        ),
                    ),
            )
    }

    fn render_multipart_row(
        item: &MultipartRow,
        frame: &VariableFieldFrame<'_>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let row_id = item.row.id;
        let enabled = item.row.enabled;
        let is_file = item.kind(cx) == MultipartKind::File;
        let value_input = item.row.value.clone();
        h_flex()
            .id(("multipart-row", row_id))
            .w_full()
            .items_center()
            .gap_2()
            .child(
                Checkbox::new(("multipart-enabled", row_id))
                    .checked(enabled)
                    .tooltip("Send this multipart field")
                    .accessibility_label("Send this multipart field")
                    .on_change(cx.listener(move |this, checked, _, cx| {
                        if let Some(entry) =
                            this.multipart_rows.iter_mut().find(|r| r.row.id == row_id)
                        {
                            entry.row.enabled = *checked;
                            cx.notify();
                        }
                    })),
            )
            .child(frame.cell(
                &item.row.name,
                &item.row.name_completion,
                "Multipart field name",
            ))
            .child(
                div().w_24().flex_shrink_0().child(
                    Select::new(&item.kind_select)
                        .id(("multipart-kind", row_id))
                        .accessibility_label("Multipart field type"),
                ),
            )
            .child(frame.cell(
                &item.row.value,
                &item.row.value_completion,
                "Multipart field value",
            ))
            .when(is_file, |this| {
                this.child(
                    Button::new(("multipart-choose", row_id))
                        .outline()
                        .label("Choose…")
                        .accessibility_label("Choose multipart file")
                        .on_click(cx.listener(move |_, _, window, cx| {
                            let value_input = value_input.clone();
                            prompt_single_file(
                                "Choose multipart file",
                                window,
                                cx,
                                move |_, path, window, cx| {
                                    let raw_path = path.to_string_lossy().into_owned();
                                    value_input.update(cx, |input, cx| {
                                        input.set_value(
                                            content_with_variable_tokens(&raw_path),
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            );
                        })),
                )
            })
            .child(
                Button::new(("multipart-remove", row_id))
                    .ghost()
                    .icon(LucideIcon::Trash)
                    .tooltip("Remove multipart field")
                    .accessibility_label("Remove multipart field")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.multipart_rows.retain(|r| r.row.id != row_id);
                        cx.notify();
                    })),
            )
    }

    fn render_multipart_tab(
        &self,
        variables: &Arc<Vec<CollectionVariable>>,
        hover_card: &gpui_kit::WeakEntity<VariableHoverCard>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let frame = VariableFieldFrame::new(variables, hover_card, cx);
        render_key_value_list(
            "multipart-rows-scroll",
            ListTopPadding::Compact,
            None,
            self.multipart_rows
                .iter()
                .map(|item| Self::render_multipart_row(item, &frame, cx)),
            Button::new("add-multipart-field")
                .outline()
                .icon(IconName::Plus)
                .label("Add field")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
                    cx.notify();
                })),
        )
    }

    fn render_body_tab(
        &self,
        variables: &Arc<Vec<CollectionVariable>>,
        hover_card: &gpui_kit::WeakEntity<VariableHoverCard>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let muted_fg = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex().items_center().px_3().pt_3().pb_2().child(
                    div().w(rems(13.25)).child(
                        Select::new(&self.body_mode_select)
                            .id("body-mode-select")
                            .accessibility_label("Request body type"),
                    ),
                ),
            )
            .child(match self.body_mode {
                BodyMode::None => div()
                    .flex_1()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(muted_fg)
                    .child("This request has no body.")
                    .into_any_element(),
                BodyMode::Json => self
                    .render_body_editor(TextBodyMode::Json, cx)
                    .into_any_element(),
                BodyMode::Xml => self
                    .render_body_editor(TextBodyMode::Xml, cx)
                    .into_any_element(),
                BodyMode::Text => self
                    .render_body_editor(TextBodyMode::Text, cx)
                    .into_any_element(),
                BodyMode::FormUrlEncoded => Self::render_key_value_tab(
                    Self::form_rows_mut,
                    &self.form_rows,
                    None,
                    variables,
                    hover_card,
                    cx,
                )
                .into_any_element(),
                BodyMode::Multipart => self
                    .render_multipart_tab(variables, hover_card, cx)
                    .into_any_element(),
            })
    }
}

struct VariableFieldFrame<'a> {
    variables: &'a Arc<Vec<CollectionVariable>>,
    hover_card: &'a gpui_kit::WeakEntity<VariableHoverCard>,
    mono_font: SharedString,
}

impl<'a> VariableFieldFrame<'a> {
    fn new(
        variables: &'a Arc<Vec<CollectionVariable>>,
        hover_card: &'a gpui_kit::WeakEntity<VariableHoverCard>,
        cx: &App,
    ) -> Self {
        Self {
            variables,
            hover_card,
            mono_font: cx.theme().mono_font_family.clone(),
        }
    }

    fn cell(
        &self,
        input: &Entity<InputState>,
        completion: &Entity<ListState<VariableCompletionDelegate>>,
        aria_label: &'static str,
    ) -> gpui_kit::Div {
        div().flex_1().min_w_0().child(variable_input(
            input,
            VariableInputContext {
                variables: self.variables,
                completion,
                hover_card: self.hover_card,
                mono_font: self.mono_font.clone(),
                aria_label,
            },
        ))
    }
}

fn default_header_cell(
    text: &'static str,
    overridden: bool,
    mono_font: SharedString,
    cx: &App,
) -> gpui_kit::Div {
    let muted_fg = cx.theme().muted_foreground;
    inset_box(cx)
        .flex_1()
        .min_w_0()
        .font_family(mono_font)
        .text_xs()
        .text_color(muted_fg)
        .truncate()
        .when(overridden, |el| el.line_through().opacity(0.6))
        .child(text)
}

fn build_body_editor(
    language: &'static str,
    store: &Entity<WorkspaceStore>,
    window: &mut Window,
    cx: &mut Context<RequestPaneView>,
) -> Entity<EditorState> {
    let weak_store = store.downgrade();
    cx.new(|cx| {
        let mut editor = EditorState::new(window, cx)
            .language(language)
            .line_number(true)
            .soft_wrap(false)
            .tab_size(TabSize {
                tab_size: EDITOR_TAB_WIDTH,
                hard_tabs: false,
            })
            .folding(true)
            .searchable(false);
        editor.lsp_mut().completion_provider =
            Some(Rc::new(VariableCompletionProvider::new(weak_store)));
        configure_foldable_editor(&mut editor, cx);
        editor
    })
}

impl RequestPaneView {
    fn render_url_bar(
        &self,
        variables: &Arc<Vec<CollectionVariable>>,
        hover_card: &gpui_kit::WeakEntity<VariableHoverCard>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let is_running = self.store.read(cx).is_request_running();
        let weak = cx.entity().downgrade();
        let mono_font = cx.theme().mono_font_family.clone();

        h_flex()
            .w_full()
            .px_3()
            .pt_3()
            .pb_2()
            .gap_2()
            .items_center()
            .child(
                div().w(rems(7.25)).flex_shrink_0().child(
                    Select::new(&self.method_select)
                        .id("method-select")
                        .accessibility_label("HTTP request method"),
                ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    variable_input(
                        &self.url_input,
                        VariableInputContext {
                            variables,
                            completion: &self.url_completion,
                            hover_card,
                            mono_font,
                            aria_label: "Request URL",
                        },
                    )
                    .id("url-input"),
                ),
            )
            .child(if is_running {
                Button::new("cancel-request")
                    .danger()
                    .icon(IconName::Close)
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, WorkspaceStore::cancel_request);
                    }))
                    .into_any_element()
            } else {
                DropdownButton::new("send-split-button")
                    .primary()
                    .menu_accessibility_label("More request actions")
                    .button(
                        Button::new("send-request")
                            .label("Send")
                            .tooltip_with_action(
                                "Send request",
                                &SendRequest,
                                Some(WORKSPACE_KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(RequestPaneEvent::SendRequested);
                            })),
                    )
                    .dropdown_menu(move |menu, _, _| {
                        menu.item(emit_menu_item(
                            "Copy as cURL",
                            IconName::Copy,
                            &weak,
                            RequestPaneEvent::CopyCurl,
                        ))
                        .item(emit_menu_item(
                            "Paste cURL",
                            IconName::SquareTerminal,
                            &weak,
                            RequestPaneEvent::PasteCurl,
                        ))
                    })
                    .into_any_element()
            })
    }
    fn render_resolved_url_preview(
        preview: String,
        has_undefined: bool,
        has_disabled: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let color = if has_undefined {
            theme.danger
        } else if has_disabled {
            theme.warning
        } else {
            theme.muted_foreground
        };
        let mono_font = theme.mono_font_family.clone();
        h_flex()
            .id("resolved-url-preview")
            .role(Role::Status)
            .aria_label(format!("Resolved URL: {preview}"))
            .w_full()
            .px_3()
            .pb_2()
            .gap_1p5()
            .items_center()
            .text_xs()
            .text_color(color)
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font.clone())
                    .child("→"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font)
                    .child(preview),
            )
    }

    fn render_variables_popover_row(
        var: &pakpos::variables::ReferencedVariable,
        mono_font: &SharedString,
        muted_fg: gpui_kit::Hsla,
        cx: &gpui_kit::App,
    ) -> impl IntoElement {
        let (fg, _) = status_colors(var.status, cx);
        let detail = match var.status {
            VariableStatus::Resolved => var.display_value.clone().unwrap_or_default(),
            VariableStatus::Disabled => "Disabled".to_owned(),
            VariableStatus::Undefined => "Undefined".to_owned(),
        };
        let value_color = if var.status == VariableStatus::Resolved {
            muted_fg
        } else {
            fg
        };
        let display_detail = if detail.is_empty() {
            "empty".to_owned()
        } else {
            detail
        };
        let _ = mono_font;
        VariablePreviewRow::new(
            var.name.clone(),
            display_detail,
            fg,
            value_color,
            var.secret,
        )
    }

    fn render_variables_popover(
        &self,
        referenced: Vec<pakpos::variables::ReferencedVariable>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let undefined_count = referenced
            .iter()
            .filter(|var| var.status == VariableStatus::Undefined)
            .count();
        let disabled_count = referenced
            .iter()
            .filter(|var| var.status == VariableStatus::Disabled)
            .count();
        let unresolved_count = undefined_count + disabled_count;
        let total = referenced.len();
        let label = if unresolved_count > 0 {
            format!("{unresolved_count} unresolved")
        } else if total == 1 {
            "1 var".to_owned()
        } else {
            format!("{total} vars")
        };
        let theme = cx.theme();
        let trigger_color = if undefined_count > 0 {
            theme.danger
        } else if disabled_count > 0 {
            theme.warning
        } else {
            theme.muted_foreground
        };
        let mono_font = theme.mono_font_family.clone();
        let weak = cx.entity().downgrade();
        let open_weak = cx.entity().downgrade();
        let is_open = self.variables_popover_open;

        Popover::new("request-variables-popover")
            .anchor(Anchor::BottomRight)
            .open(is_open)
            .on_open_change(move |open, _, cx| {
                let _ = open_weak.update(cx, |this, cx| {
                    this.variables_popover_open = *open;
                    cx.notify();
                });
            })
            .trigger(
                Button::new("request-variables-summary")
                    .ghost()
                    .xsmall()
                    .text_color(trigger_color)
                    .icon(LucideIcon::Braces)
                    .label(label)
                    .accessibility_label("Request variables status"),
            )
            .content(move |_, _, cx| {
                let theme = cx.theme();
                let muted_fg = theme.muted_foreground;
                let border = theme.border;
                let manage_weak = weak.clone();

                v_flex()
                    .w(rems(20.0))
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("Variables used in this request"),
                    )
                    .child(v_flex().gap_1p5().children(referenced.iter().map(|var| {
                        Self::render_variables_popover_row(var, &mono_font, muted_fg, cx)
                    })))
                    .child(
                        h_flex().pt_2().border_t_1().border_color(border).child(
                            Button::new("popover-manage-variables")
                                .outline()
                                .small()
                                .icon(LucideIcon::Braces)
                                .label("Manage variables")
                                .on_click(move |_, _, cx| {
                                    let _ = manage_weak.update(cx, |this, cx| {
                                        this.variables_popover_open = false;
                                        cx.emit(RequestPaneEvent::OpenVariables);
                                        cx.notify();
                                    });
                                }),
                        ),
                    )
            })
    }

    fn render_tab_bar(
        &self,
        referenced_vars: Vec<pakpos::variables::ReferencedVariable>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().border;
        let selected_tab = match self.active_tab {
            RequestTab::Params => 0,
            RequestTab::Headers => 1,
            RequestTab::Body => 2,
        };
        h_flex()
            .w_full()
            .px_3()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(border)
            .child(
                TabBar::new("request-tabs")
                    .underline()
                    .selected_index(selected_tab)
                    .on_click(cx.listener(|this, index, _, cx| {
                        let next_tab = match *index {
                            1 => RequestTab::Headers,
                            2 => RequestTab::Body,
                            _ => RequestTab::Params,
                        };
                        if next_tab != this.active_tab {
                            this.active_tab = next_tab;
                            cx.emit(RequestPaneEvent::AutosaveRequested);
                            cx.notify();
                        }
                    }))
                    .child(Tab::new().label("Params"))
                    .child(Tab::new().label("Headers"))
                    .child(Tab::new().label("Body")),
            )
            .when(!referenced_vars.is_empty(), |this| {
                this.child(self.render_variables_popover(referenced_vars, cx))
            })
    }
}

impl Render for RequestPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == RequestTab::Body
            && TextBodyMode::from_body_mode(self.body_mode).is_some()
        {
            self.body_folds
                .schedule_post_render_if_needed(Self::body_folds_mut, window, cx);
        }
        let variables = self.store.read(cx).shared_active_variables();
        let hover_card = self.hover_card.downgrade();
        let current_request = self.collect_request(cx);
        let url_preview = preview_resolved_url(&current_request, &variables);
        let url_vars = if url_preview.is_some() {
            let url_only = Request {
                url: current_request.url.clone(),
                params: current_request.params.clone(),
                ..Request::default()
            };
            inspect_request_variables(&url_only, &variables)
        } else {
            Vec::new()
        };
        let referenced_vars = inspect_request_variables(&current_request, &variables);
        let preview_has_undefined = url_vars
            .iter()
            .any(|v| v.status == VariableStatus::Undefined);
        let preview_has_disabled = url_vars
            .iter()
            .any(|v| v.status == VariableStatus::Disabled);

        v_flex()
            .size_full()
            .min_h_0()
            .child(self.render_url_bar(&variables, &hover_card, cx))
            .when_some(url_preview, |this, preview| {
                this.child(Self::render_resolved_url_preview(
                    preview,
                    preview_has_undefined,
                    preview_has_disabled,
                    cx,
                ))
            })
            .child(self.render_tab_bar(referenced_vars, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(match self.active_tab {
                        RequestTab::Params => Self::render_key_value_tab(
                            Self::params_mut,
                            &self.params,
                            None,
                            &variables,
                            &hover_card,
                            cx,
                        )
                        .into_any_element(),
                        RequestTab::Headers => Self::render_key_value_tab(
                            Self::headers_mut,
                            &self.headers,
                            Some(self.render_default_headers_section(cx)),
                            &variables,
                            &hover_card,
                            cx,
                        )
                        .into_any_element(),
                        RequestTab::Body => self
                            .render_body_tab(&variables, &hover_card, cx)
                            .into_any_element(),
                    }),
            )
            .child(self.hover_card.clone())
    }
}

mod rows;

#[cfg(test)]
mod tests;
