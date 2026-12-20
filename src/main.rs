//! Pakpos desktop executable and GPUI composition root.
//!
//! Launches a Wayland-native GPUI application via `gpui-kit`, mounts the
//! [`app::store::WorkspaceStore`] model entity and [`app::views::WorkspaceView`] root
//! view, and syncs the UI theme with the Linux system appearance.

#![forbid(unsafe_code)]

mod app;

use std::borrow::Cow;

use gpui_kit::{
    AppContext as _, AssetSource, Bounds, Result, SharedString, Size, WindowBounds, WindowOptions,
    assets::{Assets, icon_assets},
    component::{Theme, TitleBar},
    px, size,
};
use pakpos::config::APPLICATION_ID;

// Extra Lucide icons not included in `gpui_kit::assets::Assets` (used for
// rename, delete, new-folder, and collection-variables actions).
icon_assets!(
    ExtraIcons,
    [Pencil, Trash, FolderPlus, Braces, Lock, LockOpen]
);

/// Composite GPUI [`AssetSource`] combining `gpui-kit`'s default component
/// [`Assets`] with only the extra Lucide icons Pakpos uses ([`ExtraIcons`]).
///
/// GPUI accepts a single asset source, and composing these two avoids embedding
/// the entire `AllAssets` icon catalog in the binary while keeping all built-in
/// `gpui-kit` component icons available.
struct PakposAssets;

impl AssetSource for PakposAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        // Check `ExtraIcons` first: it returns `Ok(None)` on a miss, whereas
        // `Assets::load` returns `Err` for paths outside the default bundle.
        if let Some(data) = ExtraIcons.load(path)? {
            return Ok(Some(data));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = Assets.list(path)?;
        items.extend(ExtraIcons.list(path)?);
        Ok(items)
    }
}

fn main() {
    gpui_kit::application().with_assets(PakposAssets).run(|cx| {
        gpui_kit::init(cx);
        cx.set_app_identity(APPLICATION_ID, "Pakpos");
        app::views::register_keybindings(cx);

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        let options = WindowOptions {
            app_id: Some(APPLICATION_ID.to_owned()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(Size {
                width: px(760.),
                height: px(500.),
            }),
            ..TitleBar::window_options()
        };

        let open_task = gpui_kit::open_window(options, cx, |window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
            let store =
                cx.new(|_| app::store::WorkspaceStore::new(app::store::StoreTarget::Default));
            cx.new(|cx| app::views::WorkspaceView::new(store, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = open_task.await {
                eprintln!("Failed to open Pakpos window: {error}");
                cx.update(|cx| cx.quit());
                return;
            }
            cx.update(|cx| cx.activate(true));
        })
        .detach();
    });
}
