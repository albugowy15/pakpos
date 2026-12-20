//! Composable GPUI view entities, actions, keybindings, and UI helpers.

mod dialogs;
mod editor;
mod header;
mod request;
mod response_pane;
mod sidebar;
mod workspace;

#[cfg(test)]
mod tests;

use gpui_kit::{
    Anchor, App, ClipboardItem, Div, EventEmitter, Hsla, KeyBinding, SharedString, Styled as _,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Icon, WindowExt as _, input::Search, menu::PopupMenuItem,
        notification::Notification,
    },
    div,
};
use pakpos::models::Method;

pub use workspace::WorkspaceView;

pub(crate) const WORKSPACE_KEY_CONTEXT: &str = "PakposWorkspace";
pub(crate) const SIDEBAR_LIST_KEY_CONTEXT: &str = "PakposSidebarList";
pub(crate) const RESPONSE_PANE_KEY_CONTEXT: &str = "PakposResponsePane";

gpui_kit::actions!(
    pakpos,
    [
        SendRequest,
        FocusCollections,
        NewCollection,
        NewRequest,
        NewFolder,
        OpenVariables,
        ActivateSidebarItem,
        RenameSelectedSidebarItem,
        DuplicateSelectedSidebarItem,
        DeleteSelectedSidebarItem,
        FoldSection,
        UnfoldSection,
        FoldAll,
        UnfoldAll,
    ]
);

pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-enter", SendRequest, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-o", FocusCollections, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-n", NewCollection, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-n", NewRequest, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-f", NewFolder, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-v", OpenVariables, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-alt-left", FoldSection, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-alt-right", UnfoldSection, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-alt-shift-left", FoldAll, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new(
            "ctrl-alt-shift-right",
            UnfoldAll,
            Some(WORKSPACE_KEY_CONTEXT),
        ),
        KeyBinding::new("enter", ActivateSidebarItem, Some(SIDEBAR_LIST_KEY_CONTEXT)),
        KeyBinding::new(
            "f2",
            RenameSelectedSidebarItem,
            Some(SIDEBAR_LIST_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "ctrl-d",
            DuplicateSelectedSidebarItem,
            Some(SIDEBAR_LIST_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "delete",
            DeleteSelectedSidebarItem,
            Some(SIDEBAR_LIST_KEY_CONTEXT),
        ),
        KeyBinding::new("ctrl-f", Search, Some(RESPONSE_PANE_KEY_CONTEXT)),
    ]);
}

/// Marker type ensuring Pakpos shows at most one transient toast at a time.
struct PakposToast;

pub(crate) const TOAST_PLACEMENT: Anchor = Anchor::BottomRight;

pub(crate) fn push_toast(
    window: &mut Window,
    cx: &mut App,
    message: impl Into<SharedString>,
    is_error: bool,
) {
    let note = if is_error {
        Notification::error(message)
    } else {
        Notification::info(message)
    }
    .id::<PakposToast>()
    .placement(TOAST_PLACEMENT);
    window.push_notification(note, cx);
}

/// Builds a [`PopupMenuItem`] that emits `event` on a weak GPUI entity handle.
pub(crate) fn emit_menu_item<V, E>(
    label: impl Into<SharedString>,
    icon: impl Into<Icon>,
    weak: &WeakEntity<V>,
    event: E,
) -> PopupMenuItem
where
    V: EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    let weak = weak.clone();
    PopupMenuItem::new(label)
        .icon(icon)
        .on_click(move |_, _, cx| {
            let event = event.clone();
            let _ = weak.update(cx, |_, cx| {
                cx.emit(event);
            });
        })
}

/// Builds a danger-colored [`PopupMenuItem`] that emits `event` on a weak GPUI entity handle.
pub(crate) fn danger_menu_item<V, E>(
    label: &'static str,
    icon: impl Into<Icon>,
    danger: Hsla,
    weak: &WeakEntity<V>,
    event: E,
) -> PopupMenuItem
where
    V: EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    use gpui_kit::ParentElement as _;
    use gpui_kit::component::h_flex;
    let weak = weak.clone();
    let icon: Icon = icon.into();
    PopupMenuItem::element(move |_, _| {
        h_flex()
            .items_center()
            .gap_2()
            .text_color(danger)
            .child(icon.clone())
            .child(label)
    })
    .on_click(move |_, _, cx| {
        let event = event.clone();
        let _ = weak.update(cx, |_, cx| {
            cx.emit(event);
        });
    })
}

/// Builds a [`PopupMenuItem`] that copies `text` to the clipboard and shows an info toast.
pub(crate) fn copy_menu_item(
    label: &'static str,
    text: SharedString,
    toast: &'static str,
) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        push_toast(window, cx, toast, false);
    })
}

/// Styled secondary inset box used for readonly values, file paths, and previews.
pub(crate) fn inset_box(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .px_2()
        .py_1()
        .rounded(theme.radius)
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
}

/// Returns a zero-allocation `SharedString` label for standard HTTP methods.
pub(crate) fn method_shared_label(method: &Method) -> SharedString {
    match method.as_str() {
        "GET" => SharedString::new_static("GET"),
        "POST" => SharedString::new_static("POST"),
        "PUT" => SharedString::new_static("PUT"),
        "PATCH" => SharedString::new_static("PATCH"),
        "DELETE" => SharedString::new_static("DELETE"),
        "HEAD" => SharedString::new_static("HEAD"),
        other => other.to_owned().into(),
    }
}

/// Extracts the bare MIME media type without parameters (e.g. `charset=utf-8`).
pub(crate) fn response_mime_type(content_type: &str) -> Option<&str> {
    let mime_type = content_type.split(';').next()?.trim();
    (!mime_type.is_empty()).then_some(mime_type)
}

fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|start| text.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

/// Maps an HTTP `Content-Type` header to a `syntect` highlighter language name.
pub(crate) fn response_language_for_content_type(content_type: Option<&str>) -> &'static str {
    let Some(mime) = content_type.and_then(response_mime_type) else {
        return "text";
    };
    if mime.eq_ignore_ascii_case("application/json") || ends_with_ignore_ascii_case(mime, "+json") {
        "json"
    } else if mime.eq_ignore_ascii_case("text/html")
        || mime.eq_ignore_ascii_case("application/xhtml+xml")
    {
        "html"
    } else if mime.eq_ignore_ascii_case("application/xml")
        || mime.eq_ignore_ascii_case("text/xml")
        || ends_with_ignore_ascii_case(mime, "+xml")
    {
        "xml"
    } else if mime.eq_ignore_ascii_case("text/css") {
        "css"
    } else if mime.eq_ignore_ascii_case("text/javascript")
        || mime.eq_ignore_ascii_case("application/javascript")
    {
        "javascript"
    } else {
        "text"
    }
}

/// Case-insensitive substring check against the normalized sidebar search term.
pub(crate) fn matches_request_search(request_name: &str, applied_search: &str) -> bool {
    applied_search.is_empty() || request_name.to_lowercase().contains(applied_search)
}

#[cfg(test)]
pub(crate) fn open_test_window<V: gpui_kit::Render>(
    cx: &mut gpui_kit::TestAppContext,
    window_size: gpui_kit::Size<gpui_kit::Pixels>,
    build: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> gpui_kit::Entity<V>,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<V>) {
    let mut content = None;
    let window = cx.open_window(window_size, |window, cx| {
        window.activate_window();
        let view = build(window, cx);
        content = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    (window.into(), content.expect("the window ran its builder"))
}
