//! Composable GPUI view entities, actions, keybindings, and UI helpers.

mod dialogs;
mod folding;
mod header;
mod request_pane;
mod response_pane;
mod sidebar;
mod workspace;

#[cfg(test)]
mod tests;

use gpui_kit::{
    Anchor, App, KeyBinding, SharedString, Window,
    component::{WindowExt as _, input::Search, notification::Notification},
};

pub use workspace::WorkspaceView;

pub(crate) const WORKSPACE_KEY_CONTEXT: &str = "PakposWorkspace";
pub(crate) const RESPONSE_PANE_KEY_CONTEXT: &str = "PakposResponsePane";

gpui_kit::actions!(
    pakpos,
    [
        SendRequest,
        FocusCollections,
        NewCollection,
        NewRequest,
        CopyCurl,
        PasteCurl,
        ImportPostman,
        ExportPostman,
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
        KeyBinding::new("ctrl-alt-left", FoldSection, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-alt-right", UnfoldSection, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new("ctrl-alt-shift-left", FoldAll, Some(WORKSPACE_KEY_CONTEXT)),
        KeyBinding::new(
            "ctrl-alt-shift-right",
            UnfoldAll,
            Some(WORKSPACE_KEY_CONTEXT),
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

/// Extracts the bare MIME media type without parameters (e.g. `charset=utf-8`).
pub(crate) fn response_mime_type(content_type: &str) -> Option<&str> {
    let mime_type = content_type.split(';').next()?.trim();
    (!mime_type.is_empty()).then_some(mime_type)
}

/// Maps an HTTP `Content-Type` header to a `syntect` highlighter language name.
pub(crate) fn response_language_for_content_type(content_type: Option<&str>) -> &'static str {
    let Some(mime) = content_type.and_then(response_mime_type) else {
        return "text";
    };
    let lower = mime.to_ascii_lowercase();
    if lower == "application/json" || lower.ends_with("+json") {
        "json"
    } else if lower == "text/html" || lower == "application/xhtml+xml" {
        "html"
    } else if lower == "application/xml" || lower == "text/xml" || lower.ends_with("+xml") {
        "xml"
    } else if lower == "text/css" {
        "css"
    } else if lower == "text/javascript" || lower == "application/javascript" {
        "javascript"
    } else {
        "text"
    }
}

/// Sanitizes a collection name into a safe default Postman export filename.
pub(crate) fn sanitize_export_filename(collection_name: &str) -> String {
    let safe = collection_name.replace(['/', '\\'], "-");
    format!("{safe}.postman_collection.json")
}

/// Case-insensitive substring check against the normalized sidebar search term.
pub(crate) fn matches_request_search(request_name: &str, applied_search: &str) -> bool {
    applied_search.is_empty() || request_name.to_lowercase().contains(applied_search)
}
