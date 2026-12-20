//! Unified Export Collection modal dialog view.
//!
//! Lets the user pick an export format (Postman Collection v2.1, OpenAPI 3.1,
//! or OpenAPI 3.0) and wire encoding (JSON or YAML for OpenAPI) with a live
//! suggested filename preview before invoking the native XDG Desktop Portal
//! save dialog.

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
    component::{
        ActiveTheme as _,
        checkbox::Checkbox,
        form::{Field, Form},
        h_flex,
        radio::{Radio, RadioGroup},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};
use pakpos::interchange::{ExportFormat, TextEncoding, suggested_export_filename};

const fn export_format_id(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::PostmanV21 => "export-format-postman-v21",
        ExportFormat::OpenApi31 => "export-format-openapi-31",
        ExportFormat::OpenApi30 => "export-format-openapi-30",
    }
}

pub(crate) struct ExportCollectionDialogView {
    collection_name: String,
    request_count: usize,
    folder_count: usize,
    variable_count: usize,
    secret_variable_count: usize,
    include_secrets: bool,
    format: ExportFormat,
    encoding: TextEncoding,
}

impl ExportCollectionDialogView {
    pub(crate) const fn new(
        collection_name: String,
        request_count: usize,
        folder_count: usize,
        variable_count: usize,
        secret_variable_count: usize,
    ) -> Self {
        Self {
            collection_name,
            request_count,
            folder_count,
            variable_count,
            secret_variable_count,
            include_secrets: false,
            format: ExportFormat::PostmanV21,
            encoding: TextEncoding::Json,
        }
    }

    pub(crate) const fn format(&self) -> ExportFormat {
        self.format
    }

    pub(crate) const fn effective_encoding(&self) -> TextEncoding {
        self.format.effective_encoding(self.encoding)
    }

    pub(crate) const fn include_secrets(&self) -> bool {
        self.include_secrets
    }

    pub(crate) fn suggested_filename(&self) -> String {
        suggested_export_filename(
            &self.collection_name,
            self.format,
            self.effective_encoding(),
        )
    }

    pub(crate) fn set_format(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        if self.format != format {
            self.format = format;
            if !format.supports_yaml() {
                self.encoding = TextEncoding::Json;
            }
            cx.notify();
        }
    }

    pub(crate) fn set_encoding(&mut self, encoding: TextEncoding, cx: &mut Context<Self>) {
        let next = self.format.effective_encoding(encoding);
        if self.encoding != next {
            self.encoding = next;
            cx.notify();
        }
    }

    fn format_field(&self, cx: &Context<Self>) -> Field {
        let muted_fg = cx.theme().muted_foreground;
        let selected_format_index = ExportFormat::ALL
            .iter()
            .position(|format| *format == self.format)
            .unwrap_or(0);

        Field::new().label("Format").child(
            RadioGroup::vertical("export-format-group")
                .selected_index(Some(selected_format_index))
                .on_change(cx.listener(|this, index, _, cx| {
                    if let Some(&chosen) = ExportFormat::ALL.get(*index) {
                        this.set_format(chosen, cx);
                    }
                }))
                .children(ExportFormat::ALL.iter().copied().map(|format| {
                    Radio::new(export_format_id(format))
                        .label(format.label())
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(format.description()),
                        )
                })),
        )
    }

    fn encoding_field(&self, cx: &Context<Self>) -> Field {
        let selected_encoding_index = match self.effective_encoding() {
            TextEncoding::Json => 0,
            TextEncoding::Yaml => 1,
        };
        let supports_yaml = self.format.supports_yaml();

        Field::new()
            .label("File encoding")
            .description(if supports_yaml {
                "Choose JSON or YAML for the exported OpenAPI document."
            } else {
                "Postman Collection v2.1 files are always exported as JSON."
            })
            .child(
                TabBar::new("export-encoding-tabs")
                    .segmented()
                    .selected_index(selected_encoding_index)
                    .on_click(cx.listener(|this, index, _, cx| {
                        let chosen = match *index {
                            1 => TextEncoding::Yaml,
                            _ => TextEncoding::Json,
                        };
                        this.set_encoding(chosen, cx);
                    }))
                    .child(Tab::new().label("JSON").aria_label("Export as JSON"))
                    .child(
                        Tab::new()
                            .label("YAML")
                            .aria_label("Export as YAML")
                            .disabled(!supports_yaml),
                    ),
            )
    }
}

impl Render for ExportCollectionDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let radius = theme.radius;
        let muted_fg = theme.muted_foreground;
        let fg = theme.foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;
        let mono_font = theme.mono_font_family.clone();

        let req_noun = if self.request_count == 1 {
            "request"
        } else {
            "requests"
        };
        let mut details = vec![format!("{} {req_noun}", self.request_count)];
        if self.folder_count > 0 {
            let folder_noun = if self.folder_count == 1 {
                "folder"
            } else {
                "folders"
            };
            details.push(format!("{} {folder_noun}", self.folder_count));
        }
        if self.variable_count > 0 {
            let var_noun = if self.variable_count == 1 {
                "variable"
            } else {
                "variables"
            };
            details.push(format!("{} {var_noun}", self.variable_count));
        }
        let summary = format!(
            "Exporting “{}” ({})",
            self.collection_name,
            details.join(", ")
        );
        let suggested = self.suggested_filename();
        let is_openapi = self.format.supports_yaml();
        let has_secrets = self.secret_variable_count > 0;
        let show_openapi_var_note = self.variable_count > 0 && is_openapi;
        let secret_help = if is_openapi {
            "When unchecked, secret variable placeholders stay unexpanded as {{name}}."
        } else {
            "When unchecked, secret variable values are exported as empty strings."
        };

        v_flex()
            .w_full()
            .gap_3()
            .child(div().text_xs().text_color(muted_fg).child(summary))
            .child(
                Form::new()
                    .child(self.format_field(cx))
                    .child(self.encoding_field(cx)),
            )
            .when(show_openapi_var_note, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("OpenAPI does not store collection variables; enabled values will be resolved on export."),
                )
            })
            .when(has_secrets, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            Checkbox::new("export-include-secrets")
                                .checked(self.include_secrets)
                                .label("Include secret variable values")
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.include_secrets = *checked;
                                    cx.notify();
                                })),
                        )
                        .child(div().text_xs().text_color(muted_fg).child(secret_help)),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(radius)
                    .bg(secondary_bg)
                    .border_1()
                    .border_color(border)
                    .child(div().text_xs().text_color(muted_fg).child("Suggested file"))
                    .child(
                        div()
                            .id("export-suggested-filename")
                            .text_xs()
                            .font_family(mono_font)
                            .text_color(fg)
                            .truncate()
                            .child(suggested),
                    ),
            )
    }
}
