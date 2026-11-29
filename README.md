# Pakpos

Pakpos is a native Linux Wayland desktop app for testing HTTP APIs, built with Rust and GPUI (`gpui-kit`). Compose a request, send it, inspect the response, and save it in a local collection. All without an account, cloud storage, or a browser runtime.

![Pakpos request editor](https://res.cloudinary.com/bughowi-assets/image/upload/v1790502451/pakpos-demo-1.png)
![Pakpos response viewer](https://res.cloudinary.com/bughowi-assets/image/upload/v1790502451/pakpos-demo-2.png)

## Why Pakpos exists

Pakpos exists to make everyday API testing practical on Linux with a small memory footprint. I started Pakpos after Postman used almost 2 GB of memory during my workflow. That experience motivated me to build a focused, native client with the convenience of a graphical cURL-style workflow.

Low memory use is a core design goal. Pakpos uses GPU-accelerated native GPUI views without a web runtime, streams large transfers, limits response previews, and loads saved request details only when needed. It keeps the focus on composing, sending, inspecting, and saving requests.

## Installation

### Install a release

Release binaries support **x86_64 Linux on Wayland** and require a Wayland compositor, Vulkan/GPU graphics driver, `libwayland-client`, `libxkbcommon`, `fontconfig`, `freetype`, and `xdg-desktop-portal` (for native file pickers). Rust is only needed when building from source. Install the runtime libraries through your distribution's package manager:

```sh
# Arch Linux
sudo pacman -S --needed wayland libxkbcommon fontconfig freetype2 xdg-desktop-portal

# Debian / Ubuntu
sudo apt install libwayland-client0 libxkbcommon0 libfontconfig1 libfreetype6 xdg-desktop-portal

# Fedora
sudo dnf install wayland libxkbcommon fontconfig freetype xdg-desktop-portal
```

Then install the latest stable release:

```sh
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh | sh
```

The [installer](install.sh) downloads the release, verifies its SHA-256 checksum, and installs the executable into `~/.local/bin` by default. It also adds a launcher and icon to your desktop application menu. Open Pakpos from that menu, or run `pakpos` in a terminal with the install directory on your `PATH`.

To choose a version, including a prerelease, replace `vX.Y.Z` with a tag from [GitHub Releases](https://github.com/albugowy15/pakpos/releases):

```sh
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh \
  | sh -s -- vX.Y.Z
```

For a custom location, set `PAKPOS_INSTALL_DIR` for the executable and `PAKPOS_DATA_HOME` for desktop integration files. The latter defaults to `$XDG_DATA_HOME` or `~/.local/share`.

### Build from source

Install the latest stable Rust toolchain using `rustup` by following the [official Rust installation guide](https://rust-lang.org/tools/install). This includes Cargo and supports Rust 2024. Then install the native Wayland build dependencies for your distribution:

```sh
# Arch Linux
sudo pacman -S --needed base-devel wayland libxkbcommon fontconfig freetype2 pkgconf

# Debian / Ubuntu
sudo apt install build-essential libwayland-dev libxkbcommon-dev libfontconfig1-dev libfreetype-dev pkg-config

# Fedora
sudo dnf install gcc wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel pkgconf-pkg-config
```

Clone the repository, then build and launch Pakpos:

```sh
git clone https://github.com/albugowy15/pakpos.git
cd pakpos
cargo run --release
```

## Features

### Requests and bodies

Send GET, POST, PUT, PATCH, DELETE, and HEAD requests over HTTP or HTTPS, with query parameters edited directly in the URL. Headers preserve their order and repeated names, and each row can be enabled or disabled. Test authenticated APIs by entering authorization headers, cookies, or API keys yourself.

Choose no body, JSON, XML, plain text, URL-encoded forms, or multipart form-data. Form fields support ordered, repeated names and individual enable/disable controls. Multipart requests accept text and files through the native XDG Desktop Portal file picker, infer file media types, and stream uploads with bounded memory use. Body modes provide default content types when needed.

Pakpos validates URLs, headers, JSON, and upload files before sending. Cancel an in-flight request at any time; requests time out after 30 seconds. HTTPS certificates are verified, and requests use no automatic redirects or retries. Validation and transport errors appear in dismissible notifications.

### Native editing and layout

Request editors provide line numbers, 2-space soft-tab indentation, undo/redo, and `syntect` syntax highlighting for JSON and XML. Format JSON or XML with the editor's format button; plain-text mode can detect either format. Formatting is recorded as a single undoable edit, and sending preserves the editor's text. The GPUI interface and editor colors follow your system light or dark preference, and request and response panels can be stacked or shown side by side with resizable panes.

Collapse and expand sections in request editors and the response viewer using gutter chevrons, inline `⋯` fold badges, context menus, or `Ctrl+Alt+Left` / `Ctrl+Alt+Right` (add `Shift` to collapse or expand all sections). Folding follows JSON objects/arrays, XML/HTML tags, CSS/JavaScript blocks, and plain-text indentation while preserving the full source text.

Keyboard shortcuts:

- `Ctrl+Enter`: send the current request
- `Ctrl+O`: focus the active collection picker
- `Ctrl+N`: create a new collection
- `Ctrl+Shift+N`: create a new HTTP request
- `Ctrl+F`: find text in the response viewer (`Enter` / `Shift+Enter` to move between matches, `Escape` to close)
- `Ctrl+Alt+Left` / `Ctrl+Alt+Right`: collapse or expand the current section (`Ctrl+Alt+Shift+Left` / `Ctrl+Alt+Shift+Right` for all sections)

### Response inspection and downloads

Inspect the HTTP status, elapsed time, body size, response headers, and a body preview of up to 5 MiB. JSON responses are pretty-printed; XML, plain text, HTML, CSS, and JavaScript are shown as source with `syntect` syntax highlighting where supported. Single-line HTML is indented while preserving scripts, styles, and preformatted text. Supported text charsets are decoded, with notices for decoding problems.

Find text in the response body or headers with `Ctrl+F` (or the search button in the response tab bar), automatically expanding folded sections when navigating to hidden matches. Attachments, binary responses, and text exceeding the preview limit stream to your configured Downloads directory without silently overwriting existing files.

### Local collections

Create and reopen local collections, search requests by name, and create, rename, duplicate, or delete requests through their context menus. Collections are flat request lists stored in embedded SQLite. Pakpos creates a Personal collection when none exist and remembers the last collection you opened. Text edits autosave when a field loses focus; discrete changes save immediately. Request details load on selection.

Each saved request can restore its latest empty or in-memory text response. Downloads and file-backed previews remain external. The database lives at `$XDG_DATA_HOME/pakpos/pakpos.sqlite3`, or `~/.local/share/pakpos/pakpos.sqlite3` by default. Saved request values, eligible responses, and Postman exports are plaintext, including any secrets you enter.

### cURL and Postman interchange

Copy the current or a saved request as a shell-safe cURL command, or paste a supported cURL command to fill the editor. Pasting supports methods, URLs, repeated headers, textual bodies, and multipart text/file fields. Commands are parsed as data and never executed through a shell.

Import and export Postman Collection v2.1 files for supported request fields. Imported folders flatten into a request list; exports place requests at the root. Postman authentication configuration, scripts, environments, and variables are ignored. Exports contain request definitions, excluding responses and uploaded file contents. Multipart files remain external references.

## Contributing

Bug reports, documentation improvements, and focused code changes are welcome. For a bug report, include your Linux distribution, Wayland compositor, Pakpos version, steps to reproduce, and the behavior you expected.

Follow the source-build instructions above, then read the [architecture map](ARCHITECTURE.md) (or short [architecture summary](docs/architecture.md)), [development guide](docs/development.md), and [storage design](docs/storage.md). Keep library modules in `src/lib.rs` independent of GPUI and route async SQLite, file, and HTTP work off the UI thread through `WorkspaceStore`. Add focused tests for behavior changes — `cargo test` runs the entire library, storage, Postman, allocation, and headless GPUI UI suite without requiring a display server or X11. Keep commits single-purpose, with subjects such as `fix: handle invalid response charset`.

Before opening a pull request, run:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
```

Describe the user-facing change and the checks you ran. Include screenshots for UI changes, and call out schema changes or new system dependencies. Maintainers can use the [release guide](RELEASE.md) when publishing a version.
