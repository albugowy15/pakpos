//! Modal dialogs (Create Collection, Create/Rename/Delete Folder, Rename/Delete
//! Request, Import Collection, Export Collection) and XDG Desktop Portal file
//! pickers.

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, ParentElement as _, PathPromptOptions,
    SharedString, Window,
    component::{
        Disableable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        form::{Field, Form},
        input::{Input, InputEvent, InputState},
    },
};
use pakpos::interchange::{ExportFormat, ImportOptions, ParsedSpec, TextEncoding};

use crate::views::{
    export_dialog::ExportCollectionDialogView, import_dialog::ImportCollectionDialogView,
};

const IMPORT_DIALOG_WIDTH_REMS: f32 = 35.0;
const EXPORT_DIALOG_WIDTH_REMS: f32 = 28.75;

type DialogSubmit = Rc<dyn Fn(&mut Window, &mut App)>;

struct NameDialogSpec {
    title: &'static str,
    label: &'static str,
    placeholder: &'static str,
    input_id: &'static str,
    cancel_id: &'static str,
    confirm_id: &'static str,
    confirm_label: &'static str,
}

fn open_name_dialog(
    spec: &'static NameDialogSpec,
    initial_value: Option<String>,
    window: &mut Window,
    cx: &mut App,
    on_submit: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let name_input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder(spec.placeholder);
        if let Some(initial) = initial_value {
            input.set_value(initial, window, cx);
        }
        input
    });
    let submit: DialogSubmit = Rc::new({
        let name_input = name_input.clone();
        move |window, cx| {
            let trimmed = name_input.read(cx).value().trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            window.close_dialog(cx);
            on_submit(trimmed, window, cx);
        }
    });

    window
        .subscribe(&name_input, cx, {
            let submit = Rc::clone(&submit);
            move |_, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    submit(window, cx);
                }
            }
        })
        .detach();

    let initial_focus = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            name_input.focus_handle(cx).focus(window, cx);
        }
        let is_empty = name_input.read(cx).value().trim().is_empty();
        let submit = Rc::clone(&submit);
        dialog
            .title(spec.title)
            .child(
                Form::new().child(
                    Field::new().label(spec.label).child(
                        Input::new(&name_input)
                            .id(spec.input_id)
                            .aria_label(spec.label),
                    ),
                ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new(spec.cancel_id)
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new(spec.confirm_id)
                            .primary()
                            .label(spec.confirm_label)
                            .disabled(is_empty)
                            .on_click(move |_, window, cx| submit(window, cx)),
                    ),
            )
    });
}

/// Opens the modal Create Collection dialog.
pub(crate) fn open_create_collection_dialog(
    window: &mut Window,
    cx: &mut App,
    on_create: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    const SPEC: NameDialogSpec = NameDialogSpec {
        title: "Create collection",
        label: "Collection name",
        placeholder: "Collection name",
        input_id: "create-collection-name",
        cancel_id: "cancel-create-collection",
        confirm_id: "confirm-create-collection",
        confirm_label: "Create",
    };
    open_name_dialog(&SPEC, None, window, cx, on_create);
}

/// Opens the modal Create Folder dialog.
pub(crate) fn open_create_folder_dialog(
    window: &mut Window,
    cx: &mut App,
    on_create: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    const SPEC: NameDialogSpec = NameDialogSpec {
        title: "Create folder",
        label: "Folder name",
        placeholder: "Folder name",
        input_id: "create-folder-name",
        cancel_id: "cancel-create-folder",
        confirm_id: "confirm-create-folder",
        confirm_label: "Create",
    };
    open_name_dialog(&SPEC, None, window, cx, on_create);
}

/// Opens the modal Rename Folder dialog pre-filled with `current_name`.
pub(crate) fn open_rename_folder_dialog(
    current_name: String,
    window: &mut Window,
    cx: &mut App,
    on_rename: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    const SPEC: NameDialogSpec = NameDialogSpec {
        title: "Rename folder",
        label: "Folder name",
        placeholder: "Folder name",
        input_id: "rename-folder-name",
        cancel_id: "cancel-rename-folder",
        confirm_id: "confirm-rename-folder",
        confirm_label: "Rename",
    };
    open_name_dialog(&SPEC, Some(current_name), window, cx, on_rename);
}

fn delete_folder_description(request_count: usize) -> SharedString {
    match request_count {
        0 => SharedString::new_static("This folder will be permanently deleted."),
        1 => SharedString::new_static("This folder and its 1 request will be permanently deleted."),
        n => format!("This folder and its {n} requests will be permanently deleted.").into(),
    }
}

/// Opens the delete-folder confirmation alert dialog with child request count.
pub(crate) fn open_delete_folder_dialog(
    folder_name: &str,
    request_count: usize,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let title: SharedString = format!("Delete “{folder_name}”?").into();
    let description = delete_folder_description(request_count);
    let on_confirm = Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_confirm = Rc::clone(&on_confirm);
        alert
            .confirm()
            .title(title.clone())
            .description(description.clone())
            .ok_text("Delete")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                on_confirm(window, cx);
                true
            })
    });
}

/// Opens the modal Rename Request dialog pre-filled with `current_name`.
pub(crate) fn open_rename_request_dialog(
    current_name: String,
    window: &mut Window,
    cx: &mut App,
    on_rename: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    const SPEC: NameDialogSpec = NameDialogSpec {
        title: "Rename request",
        label: "Request name",
        placeholder: "Request name",
        input_id: "rename-request-name",
        cancel_id: "cancel-rename-request",
        confirm_id: "confirm-rename-request",
        confirm_label: "Rename",
    };
    open_name_dialog(&SPEC, Some(current_name), window, cx, on_rename);
}

/// Opens the delete-request confirmation alert dialog.
pub(crate) fn open_delete_request_dialog(
    request_name: &str,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let title: SharedString = format!("Delete “{request_name}”?").into();
    let on_confirm = Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_confirm = Rc::clone(&on_confirm);
        alert
            .confirm()
            .title(title.clone())
            .description("This request will be permanently deleted.")
            .ok_text("Delete")
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                on_confirm(window, cx);
                true
            })
    });
}

fn default_file_dialog_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Prompts via the Linux XDG Desktop Portal for a single existing file.
pub(crate) fn prompt_single_file<V: 'static>(
    prompt: &'static str,
    window: &Window,
    cx: &Context<V>,
    on_selected: impl FnOnce(&mut V, PathBuf, &mut Window, &mut Context<V>) + 'static,
) {
    let receiver = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    cx.spawn_in(window, async move |view, cx| {
        if let Ok(Ok(Some(mut paths))) = receiver.await
            && let Some(path) = paths.pop()
        {
            let _ = view.update_in(cx, |view, window, cx| {
                on_selected(view, path, window, cx);
            });
        }
    })
    .detach();
}

/// Opens the unified modal Import Collection dialog (File, URL, or Paste).
pub(crate) fn open_import_collection_dialog(
    window: &mut Window,
    cx: &mut App,
    on_import: impl Fn(Arc<ParsedSpec>, ImportOptions, &mut Window, &mut App) + 'static,
) -> Entity<ImportCollectionDialogView> {
    let view = cx.new(|cx| ImportCollectionDialogView::new(window, cx));
    let on_import = Rc::new(on_import);
    let view_for_dialog = view.clone();

    window.open_dialog(cx, move |dialog, window, cx| {
        let is_ready = view_for_dialog.read(cx).is_import_ready(cx);
        let view_for_confirm = view_for_dialog.clone();
        let on_import = Rc::clone(&on_import);
        let view_for_cancel = view_for_dialog.clone();
        let view_for_on_close = view_for_dialog.clone();

        dialog
            .title("Import collection")
            .w(window.rem_size() * IMPORT_DIALOG_WIDTH_REMS)
            .on_close(move |_, _, cx| {
                view_for_on_close.update(cx, ImportCollectionDialogView::cancel_active_op);
            })
            .child(view_for_dialog.clone())
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-import-collection")
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                view_for_cancel
                                    .update(cx, ImportCollectionDialogView::cancel_active_op);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("confirm-import-collection")
                            .primary()
                            .label("Import")
                            .disabled(!is_ready)
                            .on_click(move |_, window, cx| {
                                let Some((spec, options)) =
                                    view_for_confirm.read(cx).build_submission(cx)
                                else {
                                    return;
                                };
                                window.close_dialog(cx);
                                on_import(spec, options, window, cx);
                            }),
                    ),
            )
    });

    view
}

/// Summary counts passed when opening the Export Collection modal dialog.
pub(crate) struct ExportDialogMetadata {
    pub(crate) collection_name: String,
    pub(crate) request_count: usize,
    pub(crate) folder_count: usize,
    pub(crate) variable_count: usize,
    pub(crate) secret_variable_count: usize,
}

/// Opens the unified modal Export Collection dialog (format, encoding, and secret policy picker).
pub(crate) fn open_export_collection_dialog(
    meta: ExportDialogMetadata,
    window: &mut Window,
    cx: &mut App,
    on_export: impl Fn(ExportFormat, TextEncoding, bool, String, &mut Window, &mut App) + 'static,
) -> Entity<ExportCollectionDialogView> {
    let view = cx.new(|_| {
        ExportCollectionDialogView::new(
            meta.collection_name,
            meta.request_count,
            meta.folder_count,
            meta.variable_count,
            meta.secret_variable_count,
        )
    });
    let on_export = Rc::new(on_export);
    let view_for_dialog = view.clone();

    window.open_dialog(cx, move |dialog, window, _| {
        let view_for_confirm = view_for_dialog.clone();
        let on_export = Rc::clone(&on_export);

        dialog
            .title("Export collection")
            .w(window.rem_size() * EXPORT_DIALOG_WIDTH_REMS)
            .child(view_for_dialog.clone())
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-export-collection")
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("confirm-export-collection")
                            .primary()
                            .label("Export…")
                            .on_click(move |_, window, cx| {
                                let (format, encoding, include_secrets, suggested) = {
                                    let state = view_for_confirm.read(cx);
                                    (
                                        state.format(),
                                        state.effective_encoding(),
                                        state.include_secrets(),
                                        state.suggested_filename(),
                                    )
                                };
                                window.close_dialog(cx);
                                on_export(format, encoding, include_secrets, suggested, window, cx);
                            }),
                    ),
            )
    });

    view
}

/// Prompts via the Linux XDG Desktop Portal for a destination path to export a
/// collection file.
pub(crate) fn prompt_export_file<V: 'static>(
    suggested_filename: &str,
    window: &Window,
    cx: &Context<V>,
    on_selected: impl FnOnce(&mut V, PathBuf, &mut Window, &mut Context<V>) + 'static,
) {
    let directory = default_file_dialog_dir();
    let receiver = cx.prompt_for_new_path(&directory, Some(suggested_filename));
    cx.spawn_in(window, async move |view, cx| {
        if let Ok(Ok(Some(path))) = receiver.await {
            let _ = view.update_in(cx, |view, window, cx| {
                on_selected(view, path, window, cx);
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::delete_folder_description;

    #[test]
    fn delete_folder_description_omits_request_count_when_empty() {
        assert_eq!(
            delete_folder_description(0),
            "This folder will be permanently deleted."
        );
    }

    #[test]
    fn delete_folder_description_uses_singular_for_one_request() {
        assert_eq!(
            delete_folder_description(1),
            "This folder and its 1 request will be permanently deleted."
        );
    }

    #[test]
    fn delete_folder_description_uses_plural_for_multiple_requests() {
        assert_eq!(
            delete_folder_description(3),
            "This folder and its 3 requests will be permanently deleted."
        );
    }
}
