//! Unified Import Collection modal dialog view.
//!
//! Supports auto-detected imports of Postman Collection v2.1, Swagger 2.0,
//! OpenAPI 3.0, and OpenAPI 3.1 (JSON or YAML) from three sources:
//! - a local file picked via Linux XDG Desktop Portal;
//! - an HTTP(S) specification URL fetched on a dedicated worker thread;
//! - raw JSON or YAML pasted directly into the dialog.
//!
//! Displays a live format preview with editable collection name, OpenAPI/Swagger
//! server & base-URL selection, and non-fatal warnings before saving to SQLite.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        form::{Field, Form},
        h_flex,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        label::Label,
        scroll::{ScrollableElement as _, Scrollbar},
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
        spinner::Spinner,
        tab::{Tab, TabBar},
        tag::Tag,
        v_flex,
    },
    div, rems,
};
use pakpos::{
    config::SPEC_IMPORT_MAX_BYTES,
    interchange::{self, ImportOptions, ImportSourceContext, ParsedSpec, SpecFormat},
    net::fetch_spec_text,
    openapi::ServerChoice,
};
use tokio::sync::oneshot;

use crate::views::dialogs::prompt_single_file;

const PASTE_PARSE_DEBOUNCE: Duration = Duration::from_millis(160);
const PASTE_INPUT_HEIGHT_REMS: f32 = 8.75;
const DIALOG_BODY_MAX_HEIGHT_REMS: f32 = 28.75;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ImportSourceTab {
    #[default]
    File,
    Url,
    Paste,
}

impl ImportSourceTab {
    const fn index(self) -> usize {
        match self {
            Self::File => 0,
            Self::Url => 1,
            Self::Paste => 2,
        }
    }

    const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Url,
            2 => Self::Paste,
            _ => Self::File,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ServerOptionChoice(ServerChoice);

impl SelectItem for ServerOptionChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.0.description.as_ref().map_or_else(
            || self.0.url.clone().into(),
            |description| format!("{} — {description}", self.0.url).into(),
        )
    }

    fn value(&self) -> &Self::Value {
        &self.0.url
    }
}

struct ActiveImportOp {
    cancel_tx: Option<oneshot::Sender<()>>,
    _task: Task<()>,
}

impl Drop for ActiveImportOp {
    fn drop(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub(crate) struct ImportCollectionDialogView {
    active_tab: ImportSourceTab,
    selected_file_path: Option<PathBuf>,
    url_input: Entity<InputState>,
    paste_input: Entity<TextareaState>,
    collection_name_input: Entity<InputState>,
    base_url_input: Entity<InputState>,
    server_select: Entity<SelectState<SearchableVec<ServerOptionChoice>>>,
    loading_message: Option<SharedString>,
    error_message: Option<SharedString>,
    parsed_spec: Option<Arc<ParsedSpec>>,
    op_generation: u64,
    active_op: Option<ActiveImportOp>,
    paste_debounce_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ImportCollectionDialogView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("https://api.example.com/openapi.json")
        });
        let paste_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(
                "Paste Postman v2.1 JSON, OpenAPI 3.0/3.1, or Swagger 2.0 (JSON or YAML)…",
            )
        });
        let collection_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Collection name"));
        let base_url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://api.example.com"));
        let server_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::<ServerOptionChoice>::new(Vec::new()),
                None,
                window,
                cx,
            )
        });

        let mut subscriptions = Vec::new();

        subscriptions.push(cx.subscribe_in(
            &url_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.fetch_url(window, cx);
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &paste_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.schedule_paste_inspect(window, cx),
                InputEvent::Blur => this.inspect_pasted_now(window, cx),
                _ => {}
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &collection_name_input,
            window,
            |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        subscriptions.push(cx.subscribe_in(
            &server_select,
            window,
            |this, _, event: &SelectEvent<SearchableVec<ServerOptionChoice>>, window, cx| {
                if let SelectEvent::Confirm(Some(server_url)) = event {
                    this.base_url_input.update(cx, |input, cx| {
                        input.set_value(server_url.clone(), window, cx);
                    });
                    cx.notify();
                }
            },
        ));

        Self {
            active_tab: ImportSourceTab::File,
            selected_file_path: None,
            url_input,
            paste_input,
            collection_name_input,
            base_url_input,
            server_select,
            loading_message: None,
            error_message: None,
            parsed_spec: None,
            op_generation: 0,
            active_op: None,
            paste_debounce_task: None,
            _subscriptions: subscriptions,
        }
    }

    const fn next_op_generation(&mut self) -> u64 {
        self.op_generation = self.op_generation.wrapping_add(1);
        self.op_generation
    }

    pub(crate) fn is_import_ready(&self, cx: &App) -> bool {
        self.loading_message.is_none()
            && self.parsed_spec.is_some()
            && !self
                .collection_name_input
                .read(cx)
                .value()
                .trim()
                .is_empty()
    }

    pub(crate) fn build_submission(&self, cx: &App) -> Option<(Arc<ParsedSpec>, ImportOptions)> {
        if !self.is_import_ready(cx) {
            return None;
        }
        let spec = Arc::clone(self.parsed_spec.as_ref()?);
        let name = self
            .collection_name_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let base_url = if spec.preview().format.is_openapi_family() {
            let trimmed = self.base_url_input.read(cx).value().trim().to_owned();
            (!trimmed.is_empty()).then_some(trimmed)
        } else {
            None
        };
        Some((
            spec,
            ImportOptions {
                collection_name: Some(name),
                base_url,
            },
        ))
    }

    pub(crate) fn select_tab(
        &mut self,
        tab: ImportSourceTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == tab {
            return;
        }
        self.cancel_active_op(cx);
        self.paste_debounce_task = None;
        self.active_tab = tab;
        self.error_message = None;
        self.parsed_spec = None;

        match tab {
            ImportSourceTab::File => {
                if let Some(path) = self.selected_file_path.clone() {
                    self.load_file(path, window, cx);
                }
            }
            ImportSourceTab::Url => {
                self.url_input.focus_handle(cx).focus(window, cx);
            }
            ImportSourceTab::Paste => {
                self.paste_input.focus_handle(cx).focus(window, cx);
                if !self.paste_input.read(cx).value().trim().is_empty() {
                    self.inspect_pasted_now(window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_active_op(&mut self, cx: &mut Context<Self>) {
        self.next_op_generation();
        self.active_op = None;
        if self.loading_message.is_some() {
            self.loading_message = None;
            cx.notify();
        }
    }

    pub(crate) fn browse_file(window: &Window, cx: &Context<Self>) {
        prompt_single_file(
            "Select collection or API specification",
            window,
            cx,
            |this, path, window, cx| {
                this.load_file(path, window, cx);
            },
        );
    }

    pub(crate) fn load_file(&mut self, path: PathBuf, window: &Window, cx: &mut Context<Self>) {
        self.cancel_active_op(cx);
        self.paste_debounce_task = None;
        let generation = self.next_op_generation();
        self.active_tab = ImportSourceTab::File;
        self.selected_file_path = Some(path.clone());
        self.loading_message = Some("Reading file…".into());
        self.error_message = None;
        self.parsed_spec = None;
        cx.notify();

        let bg = cx.background_executor().spawn(async move {
            let metadata = fs::metadata(&path)
                .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
            if metadata.len() > SPEC_IMPORT_MAX_BYTES as u64 {
                return Err(format!(
                    "The specification exceeds the {} MiB import limit.",
                    SPEC_IMPORT_MAX_BYTES / (1024 * 1024)
                ));
            }
            let text = fs::read_to_string(&path)
                .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
            let directory = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            interchange::inspect_spec(&text, ImportSourceContext::File { directory })
                .map_err(|error| error.to_string())
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.op_generation != generation {
                    return;
                }
                this.active_op = None;
                this.loading_message = None;
                this.apply_inspection_result(result, window, cx);
            });
        });

        self.active_op = Some(ActiveImportOp {
            cancel_tx: None,
            _task: task,
        });
    }

    pub(crate) fn fetch_url(&mut self, window: &Window, cx: &mut Context<Self>) {
        let raw_url = self.url_input.read(cx).value().trim().to_owned();
        if raw_url.is_empty() {
            self.error_message = Some("Enter an HTTP or HTTPS specification URL.".into());
            self.parsed_spec = None;
            cx.notify();
            return;
        }

        self.cancel_active_op(cx);
        self.paste_debounce_task = None;
        let generation = self.next_op_generation();
        self.active_tab = ImportSourceTab::Url;
        self.loading_message = Some("Fetching specification…".into());
        self.error_message = None;
        self.parsed_spec = None;
        cx.notify();

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();

        if let Err(error) = std::thread::Builder::new()
            .name("pakpos-spec-fetch".to_owned())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("Could not start the fetch worker: {error}"))
                    .and_then(|runtime| {
                        runtime
                            .block_on(fetch_spec_text(&raw_url, cancel_rx))
                            .map_err(|error| error.to_string())
                    })
                    .and_then(|(text, final_url)| {
                        interchange::inspect_spec(&text, ImportSourceContext::Url(final_url))
                            .map_err(|error| error.to_string())
                    });
                let _ = done_tx.send(result);
            })
        {
            self.loading_message = None;
            self.error_message = Some(format!("Could not start the fetch worker: {error}").into());
            cx.notify();
            return;
        }

        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = done_rx.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.op_generation != generation {
                    return;
                }
                this.active_op = None;
                this.loading_message = None;
                this.apply_inspection_result(result, window, cx);
            });
        });

        self.active_op = Some(ActiveImportOp {
            cancel_tx: Some(cancel_tx),
            _task: task,
        });
    }

    fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.error_message = Some("The clipboard has no text.".into());
            cx.notify();
            return;
        };
        self.paste_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
        });
        self.inspect_pasted_now(window, cx);
    }

    fn schedule_paste_inspect(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.active_tab != ImportSourceTab::Paste {
            return;
        }
        if self.paste_input.read(cx).value().trim().is_empty() {
            self.paste_debounce_task = None;
            self.cancel_active_op(cx);
            self.error_message = None;
            self.parsed_spec = None;
            cx.notify();
            return;
        }

        let timer = cx.background_executor().timer(PASTE_PARSE_DEBOUNCE);
        self.paste_debounce_task = Some(cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.paste_debounce_task = None;
                this.inspect_pasted_now(window, cx);
            });
        }));
    }

    pub(crate) fn inspect_pasted_now(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.active_tab != ImportSourceTab::Paste {
            return;
        }
        self.paste_debounce_task = None;
        let text = {
            let value = self.paste_input.read(cx).value();
            if value.trim().is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        };
        let Some(text) = text else {
            self.cancel_active_op(cx);
            self.error_message = None;
            self.parsed_spec = None;
            cx.notify();
            return;
        };

        self.cancel_active_op(cx);
        let generation = self.next_op_generation();
        let bg = cx.background_executor().spawn(async move {
            interchange::inspect_spec(&text, ImportSourceContext::Pasted)
                .map_err(|error| error.to_string())
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = bg.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.op_generation != generation || this.active_tab != ImportSourceTab::Paste {
                    return;
                }
                this.active_op = None;
                this.apply_inspection_result(result, window, cx);
            });
        });

        self.active_op = Some(ActiveImportOp {
            cancel_tx: None,
            _task: task,
        });
    }

    fn apply_inspection_result(
        &mut self,
        result: Result<ParsedSpec, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(spec) => {
                let preview = spec.preview();
                let default_name = preview.default_collection_name.clone();
                let is_openapi = preview.format.is_openapi_family();

                self.collection_name_input.update(cx, |input, cx| {
                    input.set_value(default_name, window, cx);
                });
                if is_openapi {
                    let default_base_url = preview.default_base_url.clone();
                    let server_choices: Vec<ServerOptionChoice> = preview
                        .servers
                        .iter()
                        .cloned()
                        .map(ServerOptionChoice)
                        .collect();
                    let first_server = preview.servers.first().map(|s| s.url.clone());
                    self.base_url_input.update(cx, |input, cx| {
                        input.set_value(default_base_url, window, cx);
                    });
                    self.server_select.update(cx, |select, cx| {
                        select.set_items(SearchableVec::new(server_choices), window, cx);
                        match first_server {
                            Some(url) => select.set_selected_value(&url, window, cx),
                            None => select.set_selected_index(None::<IndexPath>, window, cx),
                        }
                    });
                }
                self.error_message = None;
                self.parsed_spec = Some(Arc::new(spec));
            }
            Err(error) => {
                self.error_message = Some(error.into());
                self.parsed_spec = None;
            }
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) const fn url_input(&self) -> &Entity<InputState> {
        &self.url_input
    }

    #[cfg(test)]
    pub(crate) const fn paste_input(&self) -> &Entity<TextareaState> {
        &self.paste_input
    }

    #[cfg(test)]
    pub(crate) const fn collection_name_input(&self) -> &Entity<InputState> {
        &self.collection_name_input
    }

    #[cfg(test)]
    pub(crate) const fn base_url_input(&self) -> &Entity<InputState> {
        &self.base_url_input
    }

    #[cfg(test)]
    pub(crate) fn parsed_spec(&self) -> Option<&ParsedSpec> {
        self.parsed_spec.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    #[cfg(test)]
    pub(crate) const fn is_loading(&self) -> bool {
        self.loading_message.is_some()
    }
}

fn format_tag(format: SpecFormat) -> Tag {
    Tag::secondary()
        .outline()
        .small()
        .child(format.short_label())
}

fn source_tab(icon: IconName, label: &'static str, aria_label: &'static str) -> Tab {
    Tab::new().aria_label(aria_label).child(
        h_flex()
            .items_center()
            .gap_1p5()
            .child(Icon::new(icon).size_3p5())
            .child(label),
    )
}

impl ImportCollectionDialogView {
    fn render_file_source_tab(&self, is_loading: bool, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let radius = theme.radius;
        let muted_fg = theme.muted_foreground;
        let fg = theme.foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;
        let mono_font = theme.mono_font_family.clone();
        let has_selected_file = self.selected_file_path.is_some();
        let path_display = self.selected_file_path.as_ref().map_or_else(
            || SharedString::new_static("No file selected"),
            |path| SharedString::from(path.display().to_string()),
        );

        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted_fg).child(
                "Auto-detects Postman v2.1, OpenAPI 3.0 / 3.1, and Swagger 2.0 (JSON or YAML).",
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("import-selected-file")
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded(radius)
                            .bg(secondary_bg)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .font_family(mono_font)
                            .text_color(if has_selected_file { fg } else { muted_fg })
                            .truncate()
                            .child(path_display),
                    )
                    .child(
                        Button::new("import-browse-file")
                            .outline()
                            .icon(IconName::FolderOpen)
                            .label("Browse file…")
                            .disabled(is_loading)
                            .on_click(cx.listener(|_, _, window, cx| {
                                Self::browse_file(window, cx);
                            })),
                    ),
            )
    }

    fn render_url_source_tab(&self, is_loading: bool, cx: &Context<Self>) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        let url_empty = self.url_input.read(cx).value().trim().is_empty();

        Form::new().child(
            Field::new()
                .label("Specification URL")
                .description("Fetches an HTTP or HTTPS JSON/YAML spec (up to 10 MiB).")
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.url_input)
                                    .id("import-spec-url")
                                    .font_family(mono_font)
                                    .aria_label("Specification URL")
                                    .disabled(is_loading),
                            ),
                        )
                        .child(if is_loading {
                            Button::new("import-cancel-fetch")
                                .outline()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_active_op(cx);
                                }))
                        } else {
                            Button::new("import-fetch-url")
                                .outline()
                                .icon(IconName::Globe)
                                .label("Fetch")
                                .disabled(url_empty)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.fetch_url(window, cx);
                                }))
                        }),
                ),
        )
    }

    fn render_paste_source_tab(&self, cx: &Context<Self>) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(Label::new("Specification JSON or YAML"))
                    .child(
                        Button::new("import-paste-clipboard")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .label("Paste from clipboard")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.paste_from_clipboard(window, cx);
                            })),
                    ),
            )
            .child(
                Textarea::new(&self.paste_input)
                    .h(rems(PASTE_INPUT_HEIGHT_REMS))
                    .font_family(mono_font)
                    .aria_label("Specification JSON or YAML"),
            )
    }

    fn render_spec_preview(&self, parsed: &ParsedSpec, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let radius = theme.radius;
        let muted_fg = theme.muted_foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;

        let preview = parsed.preview();
        let req_noun = if preview.request_count == 1 {
            "request"
        } else {
            "requests"
        };
        let mut request_summary = if preview.folder_count > 0 {
            let folder_noun = if preview.folder_count == 1 {
                "folder"
            } else {
                "folders"
            };
            format!(
                "{} {req_noun} · {} {folder_noun}",
                preview.request_count, preview.folder_count
            )
        } else {
            format!("{} {req_noun}", preview.request_count)
        };
        if preview.variable_count > 0 {
            let var_noun = if preview.variable_count == 1 {
                "variable"
            } else {
                "variables"
            };
            let _ = write!(request_summary, " · {} {var_noun}", preview.variable_count);
        }
        let is_openapi = preview.format.is_openapi_family();
        let has_multiple_servers = preview.servers.len() > 1;

        let mut form = Form::new().child(
            Field::new().label("Collection name").child(
                Input::new(&self.collection_name_input)
                    .id("import-collection-name")
                    .aria_label("Collection name"),
            ),
        );

        if is_openapi {
            if has_multiple_servers {
                form = form.child(
                    Field::new().label("Server").child(
                        Select::new(&self.server_select)
                            .id("import-server-select")
                            .accessibility_label("Specification server"),
                    ),
                );
            }
            let mono_font = theme.mono_font_family.clone();
            form = form.child(
                Field::new().label("Base URL").child(
                    Input::new(&self.base_url_input)
                        .id("import-base-url")
                        .font_family(mono_font)
                        .aria_label("Base URL"),
                ),
            );
        }

        let mut preview_box = v_flex()
            .id("import-spec-preview")
            .w_full()
            .gap_2()
            .p_3()
            .rounded(radius)
            .bg(secondary_bg)
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(format_tag(preview.format))
                            .child(
                                Tag::secondary()
                                    .outline()
                                    .small()
                                    .child(preview.encoding.label()),
                            ),
                    )
                    .child(div().text_xs().text_color(muted_fg).child(request_summary)),
            )
            .child(form);

        if !preview.warnings.is_empty() {
            preview_box = preview_box
                .child(Alert::warning("import-spec-warnings", preview.warnings.join(" ")).small());
        }

        preview_box
    }
}

impl Render for ImportCollectionDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let radius = theme.radius;
        let muted_fg = theme.muted_foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;

        let is_loading = self.loading_message.is_some();

        let source_section = match self.active_tab {
            ImportSourceTab::File => self
                .render_file_source_tab(is_loading, cx)
                .into_any_element(),
            ImportSourceTab::Url => self
                .render_url_source_tab(is_loading, cx)
                .into_any_element(),
            ImportSourceTab::Paste => self.render_paste_source_tab(cx).into_any_element(),
        };

        let mut inner = v_flex()
            .w_full()
            .pr(Scrollbar::width())
            .gap_3()
            .child(
                TabBar::new("import-source-tabs")
                    .segmented()
                    .selected_index(self.active_tab.index())
                    .on_click(cx.listener(|this, index, window, cx| {
                        let next = ImportSourceTab::from_index(*index);
                        this.select_tab(next, window, cx);
                    }))
                    .child(source_tab(IconName::File, "File", "Import from file"))
                    .child(source_tab(IconName::Globe, "URL", "Import from URL"))
                    .child(source_tab(
                        IconName::Copy,
                        "Paste",
                        "Import from pasted text",
                    )),
            )
            .child(source_section);

        if let Some(message) = &self.loading_message {
            inner = inner.child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(radius)
                    .bg(secondary_bg)
                    .border_1()
                    .border_color(border)
                    .child(Spinner::new().small())
                    .child(div().text_xs().text_color(muted_fg).child(message.clone())),
            );
        }

        if let Some(error) = &self.error_message {
            inner = inner.child(Alert::error("import-spec-error", error.clone()).small());
        }

        if let Some(parsed) = &self.parsed_spec {
            inner = inner.child(self.render_spec_preview(parsed, cx));
        }

        div()
            .id("import-dialog-body")
            .w_full()
            .max_h(rems(DIALOG_BODY_MAX_HEIGHT_REMS))
            .overflow_y_scrollbar()
            .child(inner)
    }
}
