//! Request composer view: HTTP method selector, URL input, Send/Cancel split
//! button, Params tab, Headers tab, and Body tab (None, JSON, XML, Form URL
//! Encoded, Multipart, Plain Text).

use std::{borrow::Cow, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter,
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
        menu::PopupMenuItem,
        popover::Popover,
        scroll::{Scrollable, ScrollableElement as _, Scrollbar},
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

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        SendRequest, WORKSPACE_KEY_CONTEXT,
        dialogs::prompt_single_file,
        folding::{
            EditorMenuOptions, FoldSync, attach_fold_actions, build_editor_context_menu,
            configure_foldable_editor,
        },
        method_shared_label, push_toast,
        variable_editor::{
            HoverOrigin, HoverTarget, VariableBodyDecorations, VariableCompletionDelegate,
            VariableCompletionProvider, VariableHoverCard, VariableHoverCardEvent,
            VariableInputContext, content_with_variable_tokens, status_colors,
            sync_variable_tokens, variable_input,
        },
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
enum MultipartKind {
    #[default]
    Text,
    File,
}

impl MultipartKind {
    const fn value_placeholder(self) -> &'static str {
        match self {
            Self::Text => "Text value",
            Self::File => "File path",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MultipartKindChoice(MultipartKind);

impl SelectItem for MultipartKindChoice {
    type Value = MultipartKind;

    fn title(&self) -> SharedString {
        match self.0 {
            MultipartKind::Text => "Text".into(),
            MultipartKind::File => "File".into(),
        }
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

struct KeyValueRow {
    id: usize,
    enabled: bool,
    name: Entity<InputState>,
    name_completion: Entity<ListState<VariableCompletionDelegate>>,
    value: Entity<InputState>,
    value_completion: Entity<ListState<VariableCompletionDelegate>>,
    _subscriptions: [Subscription; 2],
}

impl KeyValueRow {
    fn new(
        id: usize,
        enabled: bool,
        placeholders: (&'static str, &'static str),
        initial: (&str, &str),
        store: &Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<RequestPaneView>,
    ) -> Self {
        let (name_placeholder, value_placeholder) = placeholders;
        let (name_text, value_text) = initial;
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(name_placeholder);
            if !name_text.is_empty() {
                input.set_value(content_with_variable_tokens(name_text), window, cx);
            }
            input
        });
        let value = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(value_placeholder);
            if !value_text.is_empty() {
                input.set_value(content_with_variable_tokens(value_text), window, cx);
            }
            input
        });
        let weak_store = store.downgrade();
        let name_completion = cx.new(|cx| {
            ListState::new(
                VariableCompletionDelegate::new(name.downgrade(), weak_store.clone()),
                window,
                cx,
            )
        });
        let value_completion = cx.new(|cx| {
            ListState::new(
                VariableCompletionDelegate::new(value.downgrade(), weak_store),
                window,
                cx,
            )
        });
        let subscriptions = [
            RequestPaneView::subscribe_row_input(&name, window, cx),
            RequestPaneView::subscribe_row_input(&value, window, cx),
        ];
        Self {
            id,
            enabled,
            name,
            name_completion,
            value,
            value_completion,
            _subscriptions: subscriptions,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListTopPadding {
    Standard,
    Compact,
}

struct KeyValueListSpec {
    scroll_id: &'static str,
    row_prefix: &'static str,
    enabled_prefix: &'static str,
    remove_prefix: &'static str,
    add_button_id: &'static str,
    add_label: &'static str,
    name_placeholder: &'static str,
    name_aria: &'static str,
    value_aria: &'static str,
    enabled_label: &'static str,
    remove_label: &'static str,
    top_padding: ListTopPadding,
}

const PARAMS_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "params-rows-scroll",
    row_prefix: "param-row",
    enabled_prefix: "param-enabled",
    remove_prefix: "param-remove",
    add_button_id: "add-param",
    add_label: "Add param",
    name_placeholder: "Param name",
    name_aria: "Query parameter name",
    value_aria: "Query parameter value",
    enabled_label: "Send this query parameter",
    remove_label: "Remove query parameter",
    top_padding: ListTopPadding::Standard,
};

const HEADERS_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "headers-rows-scroll",
    row_prefix: "header-row",
    enabled_prefix: "header-enabled",
    remove_prefix: "header-remove",
    add_button_id: "add-header",
    add_label: "Add header",
    name_placeholder: "Header name",
    name_aria: "Header name",
    value_aria: "Header value",
    enabled_label: "Send this header",
    remove_label: "Remove header",
    top_padding: ListTopPadding::Standard,
};

const FORM_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "form-rows-scroll",
    row_prefix: "form-row",
    enabled_prefix: "form-enabled",
    remove_prefix: "form-remove",
    add_button_id: "add-form-field",
    add_label: "Add field",
    name_placeholder: "Key",
    name_aria: "Form field key",
    value_aria: "Form field value",
    enabled_label: "Send this form field",
    remove_label: "Remove form field",
    top_padding: ListTopPadding::Compact,
};

struct KeyValueList {
    spec: &'static KeyValueListSpec,
    rows: Vec<KeyValueRow>,
}

impl KeyValueList {
    const fn new(spec: &'static KeyValueListSpec) -> Self {
        Self {
            spec,
            rows: Vec::new(),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal row constructor threads UI metadata and owning store"
    )]
    fn push_row(
        &mut self,
        id: usize,
        enabled: bool,
        name_text: &str,
        value_text: &str,
        store: &Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<RequestPaneView>,
    ) {
        self.rows.push(KeyValueRow::new(
            id,
            enabled,
            (self.spec.name_placeholder, "Value"),
            (name_text, value_text),
            store,
            window,
            cx,
        ));
    }

    fn collect(&self, cx: &App) -> Vec<KeyValue> {
        self.rows
            .iter()
            .map(|row| KeyValue {
                enabled: row.enabled,
                name: row.name.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
            })
            .collect()
    }
}

struct MultipartRow {
    row: KeyValueRow,
    kind_select: Entity<SelectState<SearchableVec<MultipartKindChoice>>>,
    _kind_sub: Subscription,
}

impl MultipartRow {
    fn kind(&self, cx: &App) -> MultipartKind {
        self.kind_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_default()
    }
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

    fn subscribe_row_input(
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
        let mono_font = cx.theme().mono_font_family.clone();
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
                    .child(div().flex_1().min_w_0().child(variable_input(
                        &row.name,
                        VariableInputContext {
                            variables,
                            completion: &row.name_completion,
                            hover_card,
                            mono_font: mono_font.clone(),
                            aria_label: spec.name_aria,
                        },
                    )))
                    .child(div().flex_1().min_w_0().child(variable_input(
                        &row.value,
                        VariableInputContext {
                            variables,
                            completion: &row.value_completion,
                            hover_card,
                            mono_font: mono_font.clone(),
                            aria_label: spec.value_aria,
                        },
                    )))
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
        let muted_fg = theme.muted_foreground;
        let secondary_bg = theme.secondary;
        let radius = theme.radius;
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
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded(radius)
                                    .bg(secondary_bg)
                                    .border_1()
                                    .border_color(border)
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .truncate()
                                    .when(overridden, |el| el.line_through().opacity(0.6))
                                    .child(header.name),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded(radius)
                                    .bg(secondary_bg)
                                    .border_1()
                                    .border_color(border)
                                    .font_family(mono_font.clone())
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .truncate()
                                    .when(overridden, |el| el.line_through().opacity(0.6))
                                    .child(header.value),
                            )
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
        mono_font: &SharedString,
        variables: &Arc<Vec<CollectionVariable>>,
        hover_card: &gpui_kit::WeakEntity<VariableHoverCard>,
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
            .child(div().flex_1().min_w_0().child(variable_input(
                &item.row.name,
                VariableInputContext {
                    variables,
                    completion: &item.row.name_completion,
                    hover_card,
                    mono_font: mono_font.clone(),
                    aria_label: "Multipart field name",
                },
            )))
            .child(
                div().w_24().flex_shrink_0().child(
                    Select::new(&item.kind_select)
                        .id(("multipart-kind", row_id))
                        .accessibility_label("Multipart field type"),
                ),
            )
            .child(div().flex_1().min_w_0().child(variable_input(
                &item.row.value,
                VariableInputContext {
                    variables,
                    completion: &item.row.value_completion,
                    hover_card,
                    mono_font: mono_font.clone(),
                    aria_label: "Multipart field value",
                },
            )))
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
        let mono_font = cx.theme().mono_font_family.clone();
        render_key_value_list(
            "multipart-rows-scroll",
            ListTopPadding::Compact,
            None,
            self.multipart_rows.iter().map(|item| {
                Self::render_multipart_row(item, &mono_font, variables, hover_card, cx)
            }),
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

fn render_key_value_list<R>(
    scroll_id: &'static str,
    top_padding: ListTopPadding,
    header: Option<AnyElement>,
    rows: impl IntoIterator<Item = R>,
    add_button: Button,
) -> Scrollable<Div>
where
    R: IntoElement,
{
    let mut rows = rows.into_iter().peekable();
    let has_rows = rows.peek().is_some();
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .id(scroll_id)
        .child(
            div().w_full().pr(Scrollbar::width()).child(
                v_flex()
                    .w_full()
                    .px_3()
                    .pb_3()
                    .map(|el| match top_padding {
                        ListTopPadding::Standard => el.pt_3(),
                        ListTopPadding::Compact => el.pt_1(),
                    })
                    .gap_2()
                    .children(header)
                    .children(rows)
                    .child(
                        h_flex()
                            .when(has_rows, gpui_kit::Styled::pt_1)
                            .child(add_button),
                    ),
            ),
        )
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
                        let w_copy = weak.clone();
                        let w_paste = weak.clone();
                        menu.item(
                            PopupMenuItem::new("Copy as cURL")
                                .icon(IconName::Copy)
                                .on_click(move |_, _, cx| {
                                    let _ = w_copy.update(cx, |_, cx| {
                                        cx.emit(RequestPaneEvent::CopyCurl);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Paste cURL")
                                .icon(IconName::SquareTerminal)
                                .on_click(move |_, _, cx| {
                                    let _ = w_paste.update(cx, |_, cx| {
                                        cx.emit(RequestPaneEvent::PasteCurl);
                                    });
                                }),
                        )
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
                    .font_family(mono_font.clone())
                    .text_color(fg)
                    .child(format!("{{{{{}}}}}", var.name)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(if var.status == VariableStatus::Resolved {
                        muted_fg
                    } else {
                        fg
                    })
                    .when(var.secret, gpui_kit::Styled::italic)
                    .child(if detail.is_empty() {
                        "empty".to_owned()
                    } else {
                        detail
                    }),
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

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AnyWindowHandle, Bounds, ElementId, ScrollDelta, TestAppContext, WindowBounds,
        WindowOptions, point, px, size, test::TestWindowExt as _,
    };

    use super::*;
    use crate::store::StoreTarget;

    fn open_request_pane(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<RequestPaneView>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let bounds = Bounds::centered(None, size(px(800.), px(600.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                window.activate_window();
                let store = cx.new(|_| {
                    WorkspaceStore::new(StoreTarget::Path(PathBuf::from(
                        "pakpos-request-pane-test.sqlite3",
                    )))
                });
                cx.new(|cx| RequestPaneView::new(store, window, cx))
            })
            .expect("open headless request pane window")
        })
    }

    fn assert_button_directly_below_row(
        row_bounds: Bounds<gpui_kit::Pixels>,
        button_bounds: Bounds<gpui_kit::Pixels>,
        context: &str,
    ) {
        let gap = button_bounds.top() - row_bounds.bottom();
        assert!(
            gap >= px(0.) && gap <= px(20.),
            "{context}: expected add button directly below last row (gap 0..=20px), got gap {gap:?} (row bottom {:?}, button top {:?})",
            row_bounds.bottom(),
            button_bounds.top()
        );
    }

    struct KeyValueEditorSpec {
        scroll_id: &'static str,
        add_button_id: &'static str,
        enabled_prefix: &'static str,
        remove_prefix: &'static str,
        row_ids: fn(&RequestPaneView) -> Vec<usize>,
        push_row: fn(&mut RequestPaneView, &mut Window, &mut Context<RequestPaneView>),
    }

    fn verify_add_button_tracks_last_row(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        pane: &Entity<RequestPaneView>,
        spec: &KeyValueEditorSpec,
    ) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            // 1. Initial single row: button sits directly below row 1 inside the scroll container.
            let body_select_initial = window.try_find("body-mode-select").map(|s| s.bounds());
            let ids = (spec.row_ids)(pane.read(cx));
            assert_eq!(ids.len(), 1);
            let row1_id = ids[0];
            let row1_checkbox_bounds = window.find((spec.enabled_prefix, row1_id)).bounds();
            let row1_bounds = window.find((spec.remove_prefix, row1_id)).bounds();
            let add1 = window.find(spec.add_button_id);
            assert!(add1.visible(), "add button must be visible with 1 row");
            assert!(
                add1.path().contains(&ElementId::from(spec.scroll_id)),
                "add button should be nested inside {:?}, path was {:?}",
                spec.scroll_id,
                add1.path()
            );
            assert!(
                (add1.bounds().left() - row1_checkbox_bounds.left()).abs() <= px(2.),
                "add button left ({:?}) should align with row start ({:?})",
                add1.bounds().left(),
                row1_checkbox_bounds.left()
            );
            assert_button_directly_below_row(row1_bounds, add1.bounds(), "initial single row");

            // 2. Clicking the add button appends a second row and moves the button below row 2.
            window.click(spec.add_button_id, cx);
            window.render_frame(cx);
            let ids = (spec.row_ids)(pane.read(cx));
            assert_eq!(ids.len(), 2);
            let row2_id = ids[1];
            let row2_bounds = window.find((spec.remove_prefix, row2_id)).bounds();
            let add2 = window.find(spec.add_button_id);
            assert!(add2.visible());
            assert!(row2_bounds.top() > row1_bounds.bottom());
            assert!(add2.bounds().top() > add1.bounds().top());
            assert_button_directly_below_row(row2_bounds, add2.bounds(), "after adding second row");

            // 3. Removing the last row moves the button back directly below row 1.
            window.click((spec.remove_prefix, row2_id), cx);
            window.render_frame(cx);
            assert_eq!((spec.row_ids)(pane.read(cx)).len(), 1);
            let add_after_remove = window.find(spec.add_button_id);
            assert_eq!(add_after_remove.bounds().top(), add1.bounds().top());

            // 4. Removing the final row leaves 0 rows; button moves to the top of the empty area
            // and clicking it inserts a row directly above the button again.
            window.click((spec.remove_prefix, row1_id), cx);
            window.render_frame(cx);
            assert_eq!((spec.row_ids)(pane.read(cx)), Vec::<usize>::new());
            let add_empty = window.find(spec.add_button_id);
            assert!(
                add_empty.visible(),
                "add button must remain visible with 0 rows"
            );
            assert!(
                add_empty.bounds().top() < add1.bounds().top(),
                "with 0 rows, add button ({:?}) should sit above its 1-row position ({:?})",
                add_empty.bounds().top(),
                add1.bounds().top()
            );
            assert!(
                (add_empty.bounds().top() - row1_bounds.top()).abs() <= px(4.),
                "with 0 rows, add button ({:?}) should align near top of rows area ({:?})",
                add_empty.bounds().top(),
                row1_bounds.top()
            );

            window.click(spec.add_button_id, cx);
            window.render_frame(cx);
            let ids = (spec.row_ids)(pane.read(cx));
            assert_eq!(ids.len(), 1);
            let readded_bounds = window.find((spec.remove_prefix, ids[0])).bounds();
            let add_readded = window.find(spec.add_button_id);
            assert_button_directly_below_row(
                readded_bounds,
                add_readded.bounds(),
                "after re-adding from empty state",
            );

            // 5. Overflowing list: button stays directly below the last row and scrolls with rows.
            verify_add_button_scrolls_with_overflow(window, cx, pane, spec, body_select_initial);
        })
        .expect("verify key-value add button layout");
    }

    fn verify_add_button_scrolls_with_overflow(
        window: &mut Window,
        cx: &mut gpui_kit::App,
        pane: &Entity<RequestPaneView>,
        spec: &KeyValueEditorSpec,
        body_select_initial: Option<gpui_kit::Bounds<gpui_kit::Pixels>>,
    ) {
        pane.update(cx, |view, cx| {
            for _ in 0..19 {
                (spec.push_row)(view, window, cx);
            }
            cx.notify();
        });
        window.render_frame(cx);

        let ids = (spec.row_ids)(pane.read(cx));
        assert_eq!(ids.len(), 20);
        let first_id = ids[0];
        let last_id = *ids.last().expect("last row");
        let last_before_scroll = window.find((spec.remove_prefix, last_id)).bounds();
        let add_before_scroll = window.find(spec.add_button_id);
        assert_button_directly_below_row(
            last_before_scroll,
            add_before_scroll.bounds(),
            "overflowing list before scroll",
        );
        assert!(
            add_before_scroll.bounds().bottom() > px(600.),
            "with 20 rows in a 600px window, add button ({:?}) should be below viewport fold",
            add_before_scroll.bounds()
        );

        window.scroll(
            (spec.enabled_prefix, first_id),
            ScrollDelta::Pixels(point(px(0.), px(-1200.))),
            cx,
        );
        window.render_frame(cx);

        let last_after_scroll = window.find((spec.remove_prefix, last_id)).bounds();
        let add_after_scroll = window.find(spec.add_button_id);
        assert!(
            add_after_scroll.bounds().top() < add_before_scroll.bounds().top(),
            "scrolling should move add button up with rows (before {:?}, after {:?})",
            add_before_scroll.bounds().top(),
            add_after_scroll.bounds().top()
        );
        assert!(
            add_after_scroll.visible(),
            "add button should become visible after scrolling to bottom"
        );
        assert_button_directly_below_row(
            last_after_scroll,
            add_after_scroll.bounds(),
            "overflowing list after scroll",
        );

        window.click(spec.add_button_id, cx);
        window.render_frame(cx);
        assert_eq!((spec.row_ids)(pane.read(cx)).len(), 21);

        if let Some(expected_select_bounds) = body_select_initial {
            let select_after = window.find("body-mode-select");
            assert!(
                select_after.visible(),
                "body mode selector must remain visible after scrolling rows"
            );
            assert_eq!(
                select_after.bounds(),
                expected_select_bounds,
                "body mode selector must stay anchored while rows scroll"
            );
        }
    }

    #[gpui_kit::test]
    fn params_add_button_renders_below_last_row(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        verify_add_button_tracks_last_row(
            cx,
            window,
            &pane,
            &KeyValueEditorSpec {
                scroll_id: "params-rows-scroll",
                add_button_id: "add-param",
                enabled_prefix: "param-enabled",
                remove_prefix: "param-remove",
                row_ids: |view| view.params.rows.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| {
                    view.push_kv_row(RequestPaneView::params_mut, true, "", "", window, cx);
                },
            },
        );
    }

    #[gpui_kit::test]
    fn headers_add_button_renders_below_last_row(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        cx.update_window(window, |_, _, cx| {
            pane.update(cx, RequestPaneView::show_headers_tab);
        })
        .expect("switch to headers tab");
        verify_add_button_tracks_last_row(
            cx,
            window,
            &pane,
            &KeyValueEditorSpec {
                scroll_id: "headers-rows-scroll",
                add_button_id: "add-header",
                enabled_prefix: "header-enabled",
                remove_prefix: "header-remove",
                row_ids: |view| view.headers.rows.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| {
                    view.push_kv_row(RequestPaneView::headers_mut, true, "", "", window, cx);
                },
            },
        );
    }

    #[gpui_kit::test]
    fn form_urlencoded_add_button_renders_below_last_row(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        cx.update_window(window, |_, window, cx| {
            pane.update(cx, |view, cx| {
                view.show_body_tab(cx);
                view.set_body_mode_for_test(BodyMode::FormUrlEncoded, window, cx);
            });
        })
        .expect("switch to form urlencoded body mode");
        verify_add_button_tracks_last_row(
            cx,
            window,
            &pane,
            &KeyValueEditorSpec {
                scroll_id: "form-rows-scroll",
                add_button_id: "add-form-field",
                enabled_prefix: "form-enabled",
                remove_prefix: "form-remove",
                row_ids: |view| view.form_rows.rows.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| {
                    view.push_kv_row(RequestPaneView::form_rows_mut, true, "", "", window, cx);
                },
            },
        );
    }

    #[gpui_kit::test]
    fn multipart_add_button_renders_below_last_row(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        cx.update_window(window, |_, window, cx| {
            pane.update(cx, |view, cx| {
                view.show_body_tab(cx);
                view.set_body_mode_for_test(BodyMode::Multipart, window, cx);
            });
        })
        .expect("switch to multipart body mode");
        verify_add_button_tracks_last_row(
            cx,
            window,
            &pane,
            &KeyValueEditorSpec {
                scroll_id: "multipart-rows-scroll",
                add_button_id: "add-multipart-field",
                enabled_prefix: "multipart-enabled",
                remove_prefix: "multipart-remove",
                row_ids: |view| view.multipart_rows.iter().map(|item| item.row.id).collect(),
                push_row: |view, window, cx| {
                    view.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
                },
            },
        );
    }

    #[gpui_kit::test]
    fn default_headers_render_above_editor_collapse_and_reflect_overrides(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        cx.update_window(window, |_, window, cx| {
            pane.update(cx, RequestPaneView::show_headers_tab);
            window.render_frame(cx);

            // Default headers sit above the editable headers key-value editor with no
            // Override buttons or Overridden status badges.
            let toggle_bounds = window.find("default-headers-toggle").bounds();
            let first_row_id = pane.read(cx).headers.rows[0].id;
            let row1_expanded_bounds = window.find(("header-enabled", first_row_id)).bounds();
            assert!(
                toggle_bounds.bottom() < row1_expanded_bounds.top(),
                "default headers toggle ({toggle_bounds:?}) must sit above first editable row ({row1_expanded_bounds:?})"
            );
            assert!(
                window
                    .try_find(("override-default-header", 0_usize))
                    .is_none()
            );
            assert!(
                window
                    .try_find(("default-header-overridden", 0_usize))
                    .is_none()
            );
            // Defaults are not persisted into the request's user headers.
            assert_eq!(pane.read(cx).collect_request(cx).headers.len(), 1);
            assert_eq!(pane.read(cx).collect_request(cx).headers[0].name, "");

            // Clicking the toggle collapses the default headers list and shifts row 1 upward.
            window.click("default-headers-toggle", cx);
            window.render_frame(cx);
            let row1_collapsed_bounds = window.find(("header-enabled", first_row_id)).bounds();
            assert!(
                row1_collapsed_bounds.top() < row1_expanded_bounds.top(),
                "collapsing default headers should move row 1 up (expanded {:?}, collapsed {:?})",
                row1_expanded_bounds.top(),
                row1_collapsed_bounds.top()
            );

            // Re-expanding restores row 1 to its original vertical position.
            window.click("default-headers-toggle", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find(("header-enabled", first_row_id)).bounds().top(),
                row1_expanded_bounds.top()
            );

            // Adding a header matching Accept marks Accept overridden; unchecking restores it.
            let row1_name = pane.read(cx).headers.rows[0].name.clone();
            row1_name.update(cx, |input, cx| {
                input.insert("accept", window, cx);
            });
            window.render_frame(cx);
            assert!(pane.read(cx).current_default_headers(cx)[1].overridden);

            window.click(("header-enabled", first_row_id), cx);
            window.render_frame(cx);
            assert!(!pane.read(cx).current_default_headers(cx)[1].overridden);

            // Adding a User-Agent row never marks the protected User-Agent default overridden.
            window.click("add-header", cx);
            window.render_frame(cx);
            let row2_name = pane.read(cx).headers.rows[1].name.clone();
            row2_name.update(cx, |input, cx| {
                input.insert("user-agent", window, cx);
            });
            window.render_frame(cx);
            assert!(!pane.read(cx).current_default_headers(cx)[0].overridden);

            // Switching body modes updates the Content-Type default header row.
            pane.update(cx, |view, cx| {
                view.set_body_mode_for_test(BodyMode::Json, window, cx);
            });
            window.render_frame(cx);
            let defaults = pane.read(cx).current_default_headers(cx);
            assert_eq!(defaults.len(), 3);
            assert_eq!(defaults[2].name, "Content-Type");
            assert_eq!(defaults[2].value, "application/json");
            assert!(!defaults[2].overridden);

            pane.update(cx, |view, cx| {
                view.set_body_mode_for_test(BodyMode::Multipart, window, cx);
            });
            window.render_frame(cx);
            let defaults = pane.read(cx).current_default_headers(cx);
            assert_eq!(defaults.len(), 3);
            assert_eq!(defaults[2].name, "Content-Type");
            assert_eq!(defaults[2].value, "multipart/form-data; boundary=<auto>");
        })
        .expect("verify default headers UI behavior");
    }
}
