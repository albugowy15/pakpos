//! Request composer view: HTTP method selector, URL input, Send/Cancel split
//! button, Headers tab, and Body tab (None, JSON, XML, Form URL Encoded,
//! Multipart, Plain Text).

use std::path::PathBuf;

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window,
    assets::IconName as LucideIcon,
    component::{
        ActiveTheme as _, Disableable as _, IconName, WindowExt as _,
        button::{Button, ButtonVariants as _, DropdownButton},
        checkbox::Checkbox,
        h_flex,
        input::{Editor, EditorState, Input, InputEvent, InputState, TabSize},
        menu::PopupMenuItem,
        scroll::{Scrollable, ScrollableElement as _},
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use pakpos::{
    body_format::{BodyFormat, format_body},
    config::{EDITOR_INDENT_WIDTH, EDITOR_TAB_WIDTH, SUPPORTED_METHODS},
    models::{FormField, HeaderRow, Method, MultipartField, MultipartValue, Request, RequestBody},
};

use crate::{
    store::{WorkspaceEvent, WorkspaceStore},
    views::{
        FoldAll, FoldSection, UnfoldAll, UnfoldSection,
        dialogs::prompt_multipart_file,
        folding::{
            FoldSync, build_editor_context_menu, configure_foldable_editor, fold_all_sections,
            fold_section_at_cursor, unfold_all_sections, unfold_section_at_cursor,
        },
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MethodChoice(pub(crate) Method);

impl SelectItem for MethodChoice {
    type Value = Method;

    fn title(&self) -> SharedString {
        self.0.as_str().to_owned().into()
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BodyMode {
    #[default]
    None,
    Json,
    Xml,
    FormUrlEncoded,
    Multipart,
    Text,
}

impl BodyMode {
    pub(crate) const ALL: [Self; 6] = [
        Self::None,
        Self::Json,
        Self::Xml,
        Self::FormUrlEncoded,
        Self::Multipart,
        Self::Text,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::FormUrlEncoded => "Form Url Encoded",
            Self::Multipart => "Form Multipart",
            Self::Text => "Plain Text",
        }
    }

    pub(crate) fn from_body(body: &RequestBody) -> Self {
        match body {
            RequestBody::None => Self::None,
            RequestBody::Json(_) => Self::Json,
            RequestBody::Xml(_) => Self::Xml,
            RequestBody::FormUrlEncoded(_) => Self::FormUrlEncoded,
            RequestBody::Multipart(_) => Self::Multipart,
            RequestBody::Text(_) => Self::Text,
        }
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
    Headers,
    Body,
}

struct KeyValueRow {
    id: u64,
    enabled: bool,
    name: Entity<InputState>,
    value: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

struct MultipartRow {
    id: u64,
    enabled: bool,
    name: Entity<InputState>,
    kind_select: Entity<SelectState<SearchableVec<MultipartKindChoice>>>,
    kind: MultipartKind,
    value: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

type FoldSyncGetter = fn(&mut RequestPaneView) -> &mut FoldSync;

#[derive(Debug, Clone)]
pub(crate) enum RequestPaneEvent {
    AutosaveRequested,
    SendRequested,
    CancelRequested,
    CopyCurl,
    PasteCurl,
    Toast {
        message: SharedString,
        is_error: bool,
    },
}

pub(crate) struct RequestPaneView {
    store: Entity<WorkspaceStore>,
    method_select: Entity<SelectState<SearchableVec<MethodChoice>>>,
    url_input: Entity<InputState>,
    active_tab: RequestTab,
    next_row_id: u64,
    headers: Vec<KeyValueRow>,
    body_mode_select: Entity<SelectState<SearchableVec<BodyModeChoice>>>,
    body_mode: BodyMode,
    json_editor: Entity<EditorState>,
    xml_editor: Entity<EditorState>,
    text_editor: Entity<EditorState>,
    json_folds: FoldSync,
    xml_folds: FoldSync,
    text_folds: FoldSync,
    form_rows: Vec<KeyValueRow>,
    multipart_rows: Vec<MultipartRow>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RequestPaneEvent> for RequestPaneView {}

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

        let body_mode_items = SearchableVec::new(
            BodyMode::ALL
                .into_iter()
                .map(BodyModeChoice)
                .collect::<Vec<_>>(),
        );
        let body_mode_select = cx.new(|cx| {
            let mut state = SelectState::new(body_mode_items, None, window, cx);
            state.set_selected_value(&BodyMode::None, window, cx);
            state
        });

        let json_editor = build_body_editor("json", window, cx);
        let xml_editor = build_body_editor("xml", window, cx);
        let text_editor = build_body_editor("text", window, cx);

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&store, |_, _, cx| cx.notify()));

        subscriptions.push(cx.subscribe_in(
            &store,
            window,
            |this, _, event: &WorkspaceEvent, window, cx| {
                if let WorkspaceEvent::RequestActivated(request) = event {
                    match request {
                        Some(request) => this.apply_request(request, window, cx),
                        None => this.apply_request(&Request::default(), window, cx),
                    }
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &method_select,
            window,
            |_, _, event: &SelectEvent<SearchableVec<MethodChoice>>, _, cx| {
                if matches!(event, SelectEvent::Confirm(Some(_))) {
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &url_input,
            window,
            |_, _, event: &InputEvent, _, cx| match event {
                InputEvent::Blur => cx.emit(RequestPaneEvent::AutosaveRequested),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => cx.emit(RequestPaneEvent::SendRequested),
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &body_mode_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<BodyModeChoice>>, _, cx| {
                if let SelectEvent::Confirm(Some(mode)) = event {
                    this.body_mode = *mode;
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                }
            },
        ));

        let editor_bindings: [(&Entity<EditorState>, FoldSyncGetter); 3] = [
            (&json_editor, Self::json_folds_mut),
            (&xml_editor, Self::xml_folds_mut),
            (&text_editor, Self::text_folds_mut),
        ];
        for (editor, get_sync) in editor_bindings {
            subscriptions.push(cx.subscribe_in(
                editor,
                window,
                move |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        get_sync(this).refresh_after_edit(get_sync, cx);
                        cx.notify();
                    }
                    InputEvent::Blur => cx.emit(RequestPaneEvent::AutosaveRequested),
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => cx.emit(RequestPaneEvent::SendRequested),
                    _ => {}
                },
            ));
            subscriptions.push(cx.observe(editor, move |this, _, cx| {
                get_sync(this).enforce_cached_candidates(cx);
            }));
        }

        let json_folds = FoldSync::new(json_editor.clone());
        let xml_folds = FoldSync::new(xml_editor.clone());
        let text_folds = FoldSync::new(text_editor.clone());

        let mut view = Self {
            store,
            method_select,
            url_input,
            active_tab: RequestTab::Headers,
            next_row_id: 1,
            headers: Vec::new(),
            body_mode_select,
            body_mode: BodyMode::None,
            json_editor,
            xml_editor,
            text_editor,
            json_folds,
            xml_folds,
            text_folds,
            form_rows: Vec::new(),
            multipart_rows: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.push_header_row(true, "", "", window, cx);
        view.push_form_row(true, "", "", window, cx);
        view.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
        view
    }

    pub(crate) fn focus_url(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_input.focus_handle(cx).focus(window, cx);
    }

    fn alloc_row_id(&mut self) -> u64 {
        let id = self.next_row_id;
        self.next_row_id = self.next_row_id.wrapping_add(1);
        id
    }

    fn subscribe_row_input(
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            input,
            window,
            |_, _, event: &InputEvent, _, cx| match event {
                InputEvent::Blur => cx.emit(RequestPaneEvent::AutosaveRequested),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => cx.emit(RequestPaneEvent::SendRequested),
                _ => {}
            },
        )
    }

    fn push_header_row(
        &mut self,
        enabled: bool,
        name_text: &str,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_row_id();
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Header name");
            if !name_text.is_empty() {
                input.set_value(name_text.to_owned(), window, cx);
            }
            input
        });
        let value = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Value");
            if !value_text.is_empty() {
                input.set_value(value_text.to_owned(), window, cx);
            }
            input
        });
        let subs = vec![
            Self::subscribe_row_input(&name, window, cx),
            Self::subscribe_row_input(&value, window, cx),
        ];
        self.headers.push(KeyValueRow {
            id,
            enabled,
            name,
            value,
            _subscriptions: subs,
        });
    }

    fn push_form_row(
        &mut self,
        enabled: bool,
        name_text: &str,
        value_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_row_id();
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Key");
            if !name_text.is_empty() {
                input.set_value(name_text.to_owned(), window, cx);
            }
            input
        });
        let value = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Value");
            if !value_text.is_empty() {
                input.set_value(value_text.to_owned(), window, cx);
            }
            input
        });
        let subs = vec![
            Self::subscribe_row_input(&name, window, cx),
            Self::subscribe_row_input(&value, window, cx),
        ];
        self.form_rows.push(KeyValueRow {
            id,
            enabled,
            name,
            value,
            _subscriptions: subs,
        });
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
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Field name");
            if !name_text.is_empty() {
                input.set_value(name_text.to_owned(), window, cx);
            }
            input
        });
        let placeholder = match kind {
            MultipartKind::Text => "Text value",
            MultipartKind::File => "File path",
        };
        let value = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(placeholder);
            if !value_text.is_empty() {
                input.set_value(value_text.to_owned(), window, cx);
            }
            input
        });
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
                if let Some(row) = this.multipart_rows.iter_mut().find(|r| r.id == id) {
                    row.kind = *new_kind;
                    let placeholder = match new_kind {
                        MultipartKind::Text => "Text value",
                        MultipartKind::File => "File path",
                    };
                    row.value.update(cx, |input, cx| {
                        input.set_placeholder(placeholder, window, cx);
                    });
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                }
            },
        );
        let subs = vec![
            Self::subscribe_row_input(&name, window, cx),
            Self::subscribe_row_input(&value, window, cx),
            kind_sub,
        ];
        self.multipart_rows.push(MultipartRow {
            id,
            enabled,
            name,
            kind_select,
            kind,
            value,
            _subscriptions: subs,
        });
    }

    pub(crate) fn collect_request(&self, cx: &App) -> Request {
        let method = self
            .method_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or(Method::GET);
        let url = self.url_input.read(cx).value().to_string();
        let headers = self
            .headers
            .iter()
            .map(|row| HeaderRow {
                enabled: row.enabled,
                name: row.name.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
            })
            .collect();
        let body = match self.body_mode {
            BodyMode::None => RequestBody::None,
            BodyMode::Json => RequestBody::Json(self.json_editor.read(cx).value().to_string()),
            BodyMode::Xml => RequestBody::Xml(self.xml_editor.read(cx).value().to_string()),
            BodyMode::FormUrlEncoded => RequestBody::FormUrlEncoded(
                self.form_rows
                    .iter()
                    .map(|row| FormField {
                        enabled: row.enabled,
                        name: row.name.read(cx).value().to_string(),
                        value: row.value.read(cx).value().to_string(),
                    })
                    .collect(),
            ),
            BodyMode::Multipart => RequestBody::Multipart(
                self.multipart_rows
                    .iter()
                    .map(|row| MultipartField {
                        enabled: row.enabled,
                        name: row.name.read(cx).value().to_string(),
                        value: match row.kind {
                            MultipartKind::Text => {
                                MultipartValue::Text(row.value.read(cx).value().to_string())
                            }
                            MultipartKind::File => MultipartValue::File(PathBuf::from(
                                row.value.read(cx).value().as_str(),
                            )),
                        },
                    })
                    .collect(),
            ),
            BodyMode::Text => RequestBody::Text(self.text_editor.read(cx).value().to_string()),
        };

        Request {
            method,
            url,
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
            input.set_value(request.url.clone(), window, cx);
        });

        self.headers.clear();
        if request.headers.is_empty() {
            self.push_header_row(true, "", "", window, cx);
        } else {
            for header in &request.headers {
                self.push_header_row(header.enabled, &header.name, &header.value, window, cx);
            }
        }

        let mode = BodyMode::from_body(&request.body);
        self.body_mode = mode;
        self.body_mode_select.update(cx, |select, cx| {
            select.set_selected_value(&mode, window, cx);
        });

        let (json_text, xml_text, text_text, form_fields, multipart_fields) = match &request.body {
            RequestBody::None => ("", "", "", &[][..], &[][..]),
            RequestBody::Json(body) => (body.as_str(), "", "", &[][..], &[][..]),
            RequestBody::Xml(body) => ("", body.as_str(), "", &[][..], &[][..]),
            RequestBody::Text(body) => ("", "", body.as_str(), &[][..], &[][..]),
            RequestBody::FormUrlEncoded(fields) => ("", "", "", fields.as_slice(), &[][..]),
            RequestBody::Multipart(fields) => ("", "", "", &[][..], fields.as_slice()),
        };

        self.json_editor.update(cx, |editor, cx| {
            editor.unfold_all(cx);
            editor.set_value(json_text, window, cx);
        });
        self.xml_editor.update(cx, |editor, cx| {
            editor.unfold_all(cx);
            editor.set_value(xml_text, window, cx);
        });
        self.text_editor.update(cx, |editor, cx| {
            editor.unfold_all(cx);
            editor.set_value(text_text, window, cx);
        });
        self.json_folds
            .refresh_after_programmatic_update(Self::json_folds_mut, cx);
        self.xml_folds
            .refresh_after_programmatic_update(Self::xml_folds_mut, cx);
        self.text_folds
            .refresh_after_programmatic_update(Self::text_folds_mut, cx);

        self.form_rows.clear();
        if form_fields.is_empty() {
            self.push_form_row(true, "", "", window, cx);
        } else {
            for field in form_fields {
                self.push_form_row(field.enabled, &field.name, &field.value, window, cx);
            }
        }

        self.multipart_rows.clear();
        if multipart_fields.is_empty() {
            self.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
        } else {
            for field in multipart_fields {
                let (kind, value) = match &field.value {
                    MultipartValue::Text(text) => (MultipartKind::Text, text.clone()),
                    MultipartValue::File(path) => {
                        (MultipartKind::File, path.to_string_lossy().into_owned())
                    }
                };
                self.push_multipart_row(field.enabled, &field.name, kind, &value, window, cx);
            }
        }

        cx.notify();
    }

    pub(crate) fn format_active_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (editor, format, get_sync): (Entity<EditorState>, BodyFormat, FoldSyncGetter) =
            match self.body_mode {
                BodyMode::Json => (
                    self.json_editor.clone(),
                    BodyFormat::Json,
                    Self::json_folds_mut,
                ),
                BodyMode::Xml => (
                    self.xml_editor.clone(),
                    BodyFormat::Xml,
                    Self::xml_folds_mut,
                ),
                BodyMode::Text => (
                    self.text_editor.clone(),
                    BodyFormat::Auto,
                    Self::text_folds_mut,
                ),
                _ => return,
            };
        let current = editor.read(cx).value();
        match format_body(current.as_str(), format, EDITOR_INDENT_WIDTH) {
            Ok(formatted) => {
                if formatted != current.as_str() {
                    editor.update(cx, |state, cx| {
                        state.unfold_all(cx);
                        state.replace_all(formatted, window, cx);
                    });
                    get_sync(self).refresh_after_programmatic_update(get_sync, cx);
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                }
            }
            Err(error) => {
                cx.emit(RequestPaneEvent::Toast {
                    message: format!("Could not format body: {error}").into(),
                    is_error: true,
                });
            }
        }
    }

    fn json_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.json_folds
    }

    fn xml_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.xml_folds
    }

    fn text_folds_mut(&mut self) -> &mut FoldSync {
        &mut self.text_folds
    }

    #[cfg(test)]
    pub(crate) fn json_editor(&self) -> &Entity<EditorState> {
        &self.json_editor
    }

    #[cfg(test)]
    pub(crate) fn xml_editor(&self) -> &Entity<EditorState> {
        &self.xml_editor
    }

    #[cfg(test)]
    pub(crate) fn text_editor(&self) -> &Entity<EditorState> {
        &self.text_editor
    }

    #[cfg(test)]
    pub(crate) fn show_body_tab(&mut self, cx: &mut Context<Self>) {
        self.active_tab = RequestTab::Body;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn url_input(&self) -> &Entity<InputState> {
        &self.url_input
    }

    #[cfg(test)]
    pub(crate) fn first_header_row_id(&self) -> Option<u64> {
        self.headers.first().map(|row| row.id)
    }

    #[cfg(test)]
    pub(crate) fn set_body_mode_for_test(
        &mut self,
        mode: BodyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.body_mode = mode;
        self.body_mode_select.update(cx, |select, cx| {
            select.set_selected_value(&mode, window, cx);
        });
        cx.notify();
    }

    fn render_headers_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        v_flex().size_full().p_3().child(render_key_value_list(
            "headers-rows-scroll",
            !self.headers.is_empty(),
            self.headers.iter().map(|row| {
                let row_id = row.id;
                let enabled = row.enabled;
                h_flex()
                    .id(("header-row", row_id as usize))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Checkbox::new(("header-enabled", row_id as usize))
                            .checked(enabled)
                            .tooltip("Send this header")
                            .accessibility_label("Send this header")
                            .on_click(cx.listener(move |this, checked, _, cx| {
                                if let Some(item) = this.headers.iter_mut().find(|r| r.id == row_id)
                                {
                                    item.enabled = *checked;
                                    cx.emit(RequestPaneEvent::AutosaveRequested);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.name)
                                .font_family(mono_font.clone())
                                .aria_label("Header name"),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.value)
                                .font_family(mono_font.clone())
                                .aria_label("Header value"),
                        ),
                    )
                    .child(
                        Button::new(("header-remove", row_id as usize))
                            .ghost()
                            .icon(LucideIcon::Trash)
                            .tooltip("Remove header")
                            .accessibility_label("Remove header")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.headers.retain(|r| r.id != row_id);
                                cx.emit(RequestPaneEvent::AutosaveRequested);
                                cx.notify();
                            })),
                    )
            }),
            Button::new("add-header")
                .outline()
                .icon(IconName::Plus)
                .label("Add header")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.push_header_row(true, "", "", window, cx);
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                })),
        ))
    }

    fn render_body_editor(
        &self,
        editor: &Entity<EditorState>,
        aria_label: &'static str,
        format_label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_empty = editor.read(cx).value().is_empty();
        let spacing = cx.theme().spacing_tokens();
        let fold_editor = editor.clone();
        let unfold_editor = editor.clone();
        let fold_all_editor = editor.clone();
        let unfold_all_editor = editor.clone();
        let menu_editor = editor.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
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
                Editor::new(editor)
                    .h_full()
                    .aria_label(aria_label)
                    .context_menu(move |_, _, cx| {
                        build_editor_context_menu(&menu_editor, true, false, true, cx)
                    }),
            )
            .child(
                div().absolute().bottom(spacing.md).right(spacing.lg).child(
                    Button::new("format-body-button")
                        .outline()
                        .icon(IconName::FileText)
                        .label("Format")
                        .tooltip(format_label)
                        .accessibility_label(format_label)
                        .disabled(is_empty)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.format_active_body(window, cx);
                        })),
                ),
            )
    }

    fn render_form_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        render_key_value_list(
            "form-rows-scroll",
            !self.form_rows.is_empty(),
            self.form_rows.iter().map(|row| {
                let row_id = row.id;
                let enabled = row.enabled;
                h_flex()
                    .id(("form-row", row_id as usize))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Checkbox::new(("form-enabled", row_id as usize))
                            .checked(enabled)
                            .tooltip("Send this form field")
                            .accessibility_label("Send this form field")
                            .on_click(cx.listener(move |this, checked, _, cx| {
                                if let Some(item) =
                                    this.form_rows.iter_mut().find(|r| r.id == row_id)
                                {
                                    item.enabled = *checked;
                                    cx.emit(RequestPaneEvent::AutosaveRequested);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.name)
                                .font_family(mono_font.clone())
                                .aria_label("Form field key"),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.value)
                                .font_family(mono_font.clone())
                                .aria_label("Form field value"),
                        ),
                    )
                    .child(
                        Button::new(("form-remove", row_id as usize))
                            .ghost()
                            .icon(LucideIcon::Trash)
                            .tooltip("Remove form field")
                            .accessibility_label("Remove form field")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.form_rows.retain(|r| r.id != row_id);
                                cx.emit(RequestPaneEvent::AutosaveRequested);
                                cx.notify();
                            })),
                    )
            }),
            Button::new("add-form-field")
                .outline()
                .icon(IconName::Plus)
                .label("Add field")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.push_form_row(true, "", "", window, cx);
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                })),
        )
    }

    fn render_multipart_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        render_key_value_list(
            "multipart-rows-scroll",
            !self.multipart_rows.is_empty(),
            self.multipart_rows.iter().map(|row| {
                let row_id = row.id;
                let enabled = row.enabled;
                let is_file = row.kind == MultipartKind::File;
                let value_input = row.value.clone();
                h_flex()
                    .id(("multipart-row", row_id as usize))
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        Checkbox::new(("multipart-enabled", row_id as usize))
                            .checked(enabled)
                            .tooltip("Send this multipart field")
                            .accessibility_label("Send this multipart field")
                            .on_click(cx.listener(move |this, checked, _, cx| {
                                if let Some(item) =
                                    this.multipart_rows.iter_mut().find(|r| r.id == row_id)
                                {
                                    item.enabled = *checked;
                                    cx.emit(RequestPaneEvent::AutosaveRequested);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.name)
                                .font_family(mono_font.clone())
                                .aria_label("Multipart field name"),
                        ),
                    )
                    .child(
                        div().w(px(96.)).flex_shrink_0().child(
                            Select::new(&row.kind_select)
                                .id(("multipart-kind", row_id as usize))
                                .accessibility_label("Multipart field type"),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.value)
                                .font_family(mono_font.clone())
                                .aria_label("Multipart field value"),
                        ),
                    )
                    .when(is_file, |this| {
                        this.child(
                            Button::new(("multipart-choose", row_id as usize))
                                .outline()
                                .label("Choose…")
                                .accessibility_label("Choose multipart file")
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    let value_input = value_input.clone();
                                    prompt_multipart_file(window, cx, move |path, window, cx| {
                                        value_input.update(cx, |input, cx| {
                                            input.set_value(
                                                path.to_string_lossy().into_owned(),
                                                window,
                                                cx,
                                            );
                                        });
                                        cx.emit(RequestPaneEvent::AutosaveRequested);
                                    });
                                })),
                        )
                    })
                    .child(
                        Button::new(("multipart-remove", row_id as usize))
                            .ghost()
                            .icon(LucideIcon::Trash)
                            .tooltip("Remove multipart field")
                            .accessibility_label("Remove multipart field")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.multipart_rows.retain(|r| r.id != row_id);
                                cx.emit(RequestPaneEvent::AutosaveRequested);
                                cx.notify();
                            })),
                    )
            }),
            Button::new("add-multipart-field")
                .outline()
                .icon(IconName::Plus)
                .label("Add field")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
                    cx.emit(RequestPaneEvent::AutosaveRequested);
                    cx.notify();
                })),
        )
    }

    fn render_body_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted_fg = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .child(
                h_flex().items_center().child(
                    div().w(px(210.)).child(
                        Select::new(&self.body_mode_select)
                            .id("body-mode-select")
                            .accessibility_label("Request body type"),
                    ),
                ),
            )
            .child(match self.body_mode {
                BodyMode::None => div()
                    .flex_1()
                    .px_1()
                    .py_2()
                    .text_sm()
                    .text_color(muted_fg)
                    .child("This request has no body.")
                    .into_any_element(),
                BodyMode::Json => self
                    .render_body_editor(&self.json_editor, "JSON request body", "Format JSON", cx)
                    .into_any_element(),
                BodyMode::Xml => self
                    .render_body_editor(&self.xml_editor, "XML request body", "Format XML", cx)
                    .into_any_element(),
                BodyMode::Text => self
                    .render_body_editor(
                        &self.text_editor,
                        "Text request body",
                        "Format body (JSON or XML)",
                        cx,
                    )
                    .into_any_element(),
                BodyMode::FormUrlEncoded => self.render_form_tab(cx).into_any_element(),
                BodyMode::Multipart => self.render_multipart_tab(cx).into_any_element(),
            })
    }
}

fn render_key_value_list<R>(
    scroll_id: &'static str,
    has_rows: bool,
    rows: impl IntoIterator<Item = R>,
    add_button: Button,
) -> Scrollable<Div>
where
    R: IntoElement,
{
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .id(scroll_id)
        .child(
            v_flex().w_full().gap_2().pb_1().children(rows).child(
                h_flex()
                    .when(has_rows, |this| this.pt_1())
                    .child(add_button),
            ),
        )
}

fn build_body_editor(
    language: &'static str,
    window: &mut Window,
    cx: &mut Context<RequestPaneView>,
) -> Entity<EditorState> {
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
        configure_foldable_editor(&mut editor, cx);
        editor
    })
}

impl Render for RequestPaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active_tab == RequestTab::Body {
            match self.body_mode {
                BodyMode::Json => {
                    self.json_folds
                        .schedule_post_render_if_needed(Self::json_folds_mut, window, cx)
                }
                BodyMode::Xml => {
                    self.xml_folds
                        .schedule_post_render_if_needed(Self::xml_folds_mut, window, cx)
                }
                BodyMode::Text => {
                    self.text_folds
                        .schedule_post_render_if_needed(Self::text_folds_mut, window, cx)
                }
                BodyMode::None | BodyMode::FormUrlEncoded | BodyMode::Multipart => {}
            }
        }
        let is_running = self.store.read(cx).is_request_running();
        let weak = cx.entity().downgrade();
        let border = cx.theme().border;
        let mono_font = cx.theme().mono_font_family.clone();
        let selected_tab = match self.active_tab {
            RequestTab::Headers => 0,
            RequestTab::Body => 1,
        };

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .items_center()
                    .child(
                        div().w(px(116.)).flex_shrink_0().child(
                            Select::new(&self.method_select)
                                .id("method-select")
                                .accessibility_label("HTTP request method"),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.url_input)
                                .id("url-input")
                                .font_family(mono_font)
                                .aria_label("Request URL"),
                        ),
                    )
                    .child(if is_running {
                        Button::new("cancel-request")
                            .danger()
                            .icon(IconName::Close)
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(RequestPaneEvent::CancelRequested);
                            }))
                            .into_any_element()
                    } else {
                        DropdownButton::new("send-split-button")
                            .primary()
                            .menu_accessibility_label("More request actions")
                            .button(
                                Button::new("send-request")
                                    .label("Send")
                                    .tooltip("Send request (Ctrl+Enter)")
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
                    }),
            )
            .child(
                div()
                    .w_full()
                    .px_3()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        TabBar::new("request-tabs")
                            .underline()
                            .selected_index(selected_tab)
                            .on_click(cx.listener(|this, index, _, cx| {
                                this.active_tab = if *index == 1 {
                                    RequestTab::Body
                                } else {
                                    RequestTab::Headers
                                };
                                cx.notify();
                            }))
                            .child(Tab::new().label("Headers"))
                            .child(Tab::new().label("Body")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(match self.active_tab {
                        RequestTab::Headers => self.render_headers_tab(cx).into_any_element(),
                        RequestTab::Body => self.render_body_tab(cx).into_any_element(),
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AnyWindowHandle, Bounds, ElementId, ScrollDelta, TestAppContext, WindowBounds,
        WindowOptions, point, size, test::TestWindowExt as _,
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
        row_ids: fn(&RequestPaneView) -> Vec<u64>,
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
            let row1_id = ids[0] as usize;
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
            let row2_id = ids[1] as usize;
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
            assert!((spec.row_ids)(pane.read(cx)).is_empty());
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
            let readded_bounds = window.find((spec.remove_prefix, ids[0] as usize)).bounds();
            let add_readded = window.find(spec.add_button_id);
            assert_button_directly_below_row(
                readded_bounds,
                add_readded.bounds(),
                "after re-adding from empty state",
            );

            // 5. Overflowing list: button stays directly below the last row and scrolls with rows.
            pane.update(cx, |view, cx| {
                for _ in 0..19 {
                    (spec.push_row)(view, window, cx);
                }
                cx.notify();
            });
            window.render_frame(cx);

            let ids = (spec.row_ids)(pane.read(cx));
            assert_eq!(ids.len(), 20);
            let first_id = ids[0] as usize;
            let last_id = *ids.last().expect("last row") as usize;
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
        })
        .expect("verify key-value add button layout");
    }

    #[gpui_kit::test]
    async fn headers_add_button_renders_below_last_row(cx: &mut TestAppContext) {
        let (window, pane) = open_request_pane(cx);
        verify_add_button_tracks_last_row(
            cx,
            window,
            &pane,
            &KeyValueEditorSpec {
                scroll_id: "headers-rows-scroll",
                add_button_id: "add-header",
                enabled_prefix: "header-enabled",
                remove_prefix: "header-remove",
                row_ids: |view| view.headers.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| view.push_header_row(true, "", "", window, cx),
            },
        );
    }

    #[gpui_kit::test]
    async fn form_urlencoded_add_button_renders_below_last_row(cx: &mut TestAppContext) {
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
                row_ids: |view| view.form_rows.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| view.push_form_row(true, "", "", window, cx),
            },
        );
    }

    #[gpui_kit::test]
    async fn multipart_add_button_renders_below_last_row(cx: &mut TestAppContext) {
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
                row_ids: |view| view.multipart_rows.iter().map(|row| row.id).collect(),
                push_row: |view, window, cx| {
                    view.push_multipart_row(true, "", MultipartKind::Text, "", window, cx);
                },
            },
        );
    }
}
