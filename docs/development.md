# Pakpos development

Pakpos is a native Rust and GPUI (`gpui-kit`) desktop application for Linux Wayland.
The interface and `syntect`-highlighted code editors follow the system light or dark
preference via `Theme::sync_system_appearance`.

The source dependency boundaries and rules for the headless library, `WorkspaceStore`
GPUI model, views, and storage adapters are documented in
[`ARCHITECTURE.md`](../ARCHITECTURE.md) and [`architecture.md`](architecture.md).

## Native build dependencies

Pakpos targets Linux Wayland only (no GTK or X11 development libraries are required).
Install the native Wayland, font, and graphics build tools before building:

```sh
# Arch Linux
sudo pacman -S --needed base-devel wayland libxkbcommon fontconfig freetype2 pkgconf

# Debian / Ubuntu
sudo apt install build-essential libwayland-dev libxkbcommon-dev libfontconfig1-dev libfreetype-dev pkg-config

# Fedora
sudo dnf install gcc wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel pkgconf-pkg-config
```

At runtime, a Wayland compositor, Vulkan/GPU driver, and `xdg-desktop-portal` (for
native open/save file dialogs) are expected.

Then run:

```sh
cargo run
```

## Implemented capabilities

The current implementation supports GET, POST, PUT, PATCH, DELETE, and HEAD; ordered
enabled headers; None, JSON, XML, URL-encoded form, plain-text, and multipart bodies;
URL, header, and JSON validation; 30-second request timeouts; cancellation; redirects
disabled; and a response view with headers and a bounded 5 MiB body preview. Completed
responses show their HTTP status, adaptively formatted elapsed time, and adaptively
formatted body size. Validation and transport failures use transient overlay
notifications instead of a permanent response status label. The dropdown attached to
Send can copy the current request as cURL or create a request from a pasted cURL
command without invoking a shell. Multipart rows support enabled/disabled text and file
values, repeated names, native XDG portal file selection, validation, inferred media
types, and streamed file reads.

URL-encoded forms use ordered, enableable key/value rows and are encoded only at the
send boundary. JSON, XML, and plain-text bodies use `gpui-kit` `Editor` views with
`syntect` syntax highlighting, line numbers, 2-space soft tabs, undo/redo, language-aware
code folding (gutter chevrons, clickable `⋯` fold placeholders, context menus, and
`Ctrl+Alt+Left`/`Right` + `Shift` shortcuts), and a bottom-right Format button recorded as
a single undoable edit (`EditorState::replace_all`). The response viewer provides code
folding for the response body and built-in `Ctrl+F` search (with automatic fold expansion
for hidden matches) across both response body and headers.

Response handling classifies JSON, XML, text, HTML source, attachments, and binary data.
Supported text charsets are decoded with visible replacement/unsupported-charset
notices. Attachments, binary bodies, and text exceeding the 5 MiB preview limit are
streamed through collision-safe partial files into the OS-configured Downloads
directory. SQLite stores the latest empty or in-memory text response for each request
and loads it on demand when that request becomes active; downloads and file-backed
previews are excluded. Flat SQLite collections and Postman v2.1 import/export are
implemented.

Collection persistence uses one application-managed embedded SQLite database in the
platform user-data directory (`$XDG_DATA_HOME/pakpos/pakpos.sqlite3`, falling back to
`~/.local/share/pakpos/pakpos.sqlite3`). Collection metadata and the selected request
are loaded on demand from SQLite on GPUI's background executor. Postman conversion reads
or writes JSON only for explicit import and export, flattening folders on import and
writing requests at the export root. See [`storage.md`](storage.md) for the schema,
transaction, initialization, and performance requirements.

The centered header dropdown selects saved collections. The left header menu opens the
modal collection-creation dialog and the Postman import/export actions. Request creation
and management live in the `+` button and right-click context menus, while request-name
search applies on Enter or when the search field loses focus. Collection request
free-text edits autosave on focus loss, while discrete and contextual mutations save
immediately. There is no timer-based debounce or explicit Save action.

`Request` is the single editable and persistable HTTP request model. It may contain
temporarily incomplete URLs or JSON while the user types. Sending moves a copy into a
dedicated `"pakpos-http"` worker thread (keeping GPUI's background executor pool free for
SQLite and syntax highlighting), where `net::execute` validates it once before any network
work. Collection state (`CollectionSession`) shares immutable `Arc<Request>` payloads
with saved baselines and in-flight save snapshots; clean inactive details are evicted
while pending edits remain until saved.

## Verification

Run the full headless verification suite (formatting, strict Clippy, unit/storage/Postman/
allocation tests, headless `#[gpui_kit::test]` UI integration tests, and release build):

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
```

Local HTTP integration tests and the headless GPUI request-execution test require
permission to bind loopback sockets. No display server or X11 is required to run
`cargo test`.

Verify that the release binary remains Wayland-only and free of GTK or X11 linkage:

```sh
ldd target/release/pakpos | grep -E 'gtk|adwaita|gtksource|libX11|libxcb|xkbcommon-x11'
```

That command should return no matches.

Current release RSS measurements on GPUI, large-collection storage measurements, and
manual import and execution in the Postman desktop application remain release checklist
items.
