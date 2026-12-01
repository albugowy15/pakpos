//! Unified Export Collection modal dialog view.
//!
//! Lets the user pick an export format (Postman Collection v2.1, OpenAPI 3.1,
//! or OpenAPI 3.0) and wire encoding (JSON or YAML for OpenAPI) with a live
//! suggested filename preview before invoking the native XDG Desktop Portal
//! save dialog.

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
    component::{
        ActiveTheme as _, h_flex,
        label::Label,
        radio::{Radio, RadioGroup},
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
};
use pakpos::interchange::{ExportFormat, TextEncoding, suggested_export_filename};

pub(crate) struct ExportCollectionDialogView {
    collection_name: String,
    request_count: usize,
    format: ExportFormat,
    encoding: TextEncoding,
}

impl ExportCollectionDialogView {
    pub(crate) fn new(collection_name: String, request_count: usize) -> Self {
        Self {
            collection_name,
            request_count,
            format: ExportFormat::PostmanV21,
            encoding: TextEncoding::Json,
        }
    }

    pub(crate) fn format(&self) -> ExportFormat {
        self.format
    }

    pub(crate) fn effective_encoding(&self) -> TextEncoding {
        self.format.effective_encoding(self.encoding)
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
}

impl Render for ExportCollectionDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let spacing = theme.spacing_tokens();
        let radius = theme.radius;
        let muted_fg = theme.muted_foreground;
        let fg = theme.foreground;
        let border = theme.border;
        let secondary_bg = theme.secondary;
        let mono_font = theme.mono_font_family.clone();

        let noun = if self.request_count == 1 {
            "request"
        } else {
            "requests"
        };
        let summary = format!(
            "Exporting ‘{}’ ({} {noun})",
            self.collection_name, self.request_count
        );

        let selected_format_index = ExportFormat::ALL
            .iter()
            .position(|format| *format == self.format)
            .unwrap_or(0);
        let effective_encoding = self.effective_encoding();
        let selected_encoding_index = match effective_encoding {
            TextEncoding::Json => 0,
            TextEncoding::Yaml => 1,
        };
        let supports_yaml = self.format.supports_yaml();
        let suggested = self.suggested_filename();

        let entity = cx.entity().downgrade();
        let format_entity = entity.clone();
        let encoding_entity = entity;

        v_flex()
            .w_full()
            .gap(spacing.md)
            .child(div().text_xs().text_color(muted_fg).child(summary))
            .child(
                v_flex().gap(spacing.sm).child(Label::new("Format")).child(
                    RadioGroup::vertical("export-format-group")
                        .selected_index(Some(selected_format_index))
                        .on_click(move |index, _, cx| {
                            if let Some(&chosen) = ExportFormat::ALL.get(*index) {
                                let _ = format_entity.update(cx, |this, cx| {
                                    this.set_format(chosen, cx);
                                });
                            }
                        })
                        .children(ExportFormat::ALL.into_iter().map(|format| {
                            Radio::new(format.label()).label(format.label()).child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format.description()),
                            )
                        })),
                ),
            )
            .child(
                v_flex()
                    .gap(spacing.xs)
                    .child(Label::new("File encoding"))
                    .child(
                        TabBar::new("export-encoding-tabs")
                            .segmented()
                            .selected_index(selected_encoding_index)
                            .on_click(move |index, _, cx| {
                                let chosen = match *index {
                                    1 => TextEncoding::Yaml,
                                    _ => TextEncoding::Json,
                                };
                                let _ = encoding_entity.update(cx, |this, cx| {
                                    this.set_encoding(chosen, cx);
                                });
                            })
                            .child(Tab::new().label("JSON").aria_label("Export as JSON"))
                            .child(
                                Tab::new()
                                    .label("YAML")
                                    .aria_label("Export as YAML")
                                    .disabled(!supports_yaml),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(if supports_yaml {
                                "Choose JSON or YAML for the exported OpenAPI document."
                            } else {
                                "Postman Collection v2.1 files are always exported as JSON."
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(spacing.sm)
                    .px(spacing.sm)
                    .py(spacing.xs)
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
