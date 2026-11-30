//! Modal dialogs (Create Collection, Rename Request, Delete Confirmation) and
//! XDG Desktop Portal file pickers.

use std::{cell::Cell, path::PathBuf, rc::Rc};

use gpui_kit::{
    App, AppContext as _, Context, Focusable as _, ParentElement as _, PathPromptOptions,
    Styled as _, Window,
    component::{
        Disableable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputEvent, InputState},
        label::Label,
        v_flex,
    },
};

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
    spec: NameDialogSpec,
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
    let on_submit = Rc::new(on_submit);

    let submit: DialogSubmit = Rc::new({
        let name_input = name_input.clone();
        let on_submit = Rc::clone(&on_submit);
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
                v_flex().gap_2().child(Label::new(spec.label)).child(
                    Input::new(&name_input)
                        .id(spec.input_id)
                        .aria_label(spec.label),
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
    open_name_dialog(
        NameDialogSpec {
            title: "Create collection",
            label: "Collection name",
            placeholder: "Collection name",
            input_id: "create-collection-name",
            cancel_id: "cancel-create-collection",
            confirm_id: "confirm-create-collection",
            confirm_label: "Create Collection",
        },
        None,
        window,
        cx,
        on_create,
    );
}

/// Opens the modal Rename Request dialog pre-filled with `current_name`.
pub(crate) fn open_rename_request_dialog(
    current_name: String,
    window: &mut Window,
    cx: &mut App,
    on_rename: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    open_name_dialog(
        NameDialogSpec {
            title: "Rename request",
            label: "Request name",
            placeholder: "Request name",
            input_id: "rename-request-name",
            cancel_id: "cancel-rename-request",
            confirm_id: "confirm-rename-request",
            confirm_label: "Done",
        },
        Some(current_name),
        window,
        cx,
        on_rename,
    );
}

/// Opens the delete-request confirmation alert dialog.
pub(crate) fn open_delete_request_dialog(
    request_name: String,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let on_confirm = Rc::clone(&on_confirm);
        alert
            .confirm()
            .title(format!("Delete ‘{request_name}’?"))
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
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Prompts via the Linux XDG Desktop Portal for a single existing file.
pub(crate) fn prompt_single_file<V: 'static>(
    prompt: &'static str,
    window: &mut Window,
    cx: &mut Context<V>,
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

/// Prompts via the Linux XDG Desktop Portal for a destination path to export a
/// Postman collection JSON file.
pub(crate) fn prompt_export_postman_file<V: 'static>(
    suggested_filename: String,
    window: &mut Window,
    cx: &mut Context<V>,
    on_selected: impl FnOnce(&mut V, PathBuf, &mut Window, &mut Context<V>) + 'static,
) {
    let directory = default_file_dialog_dir();
    let receiver = cx.prompt_for_new_path(&directory, Some(&suggested_filename));
    cx.spawn_in(window, async move |view, cx| {
        if let Ok(Ok(Some(path))) = receiver.await {
            let _ = view.update_in(cx, |view, window, cx| {
                on_selected(view, path, window, cx);
            });
        }
    })
    .detach();
}
