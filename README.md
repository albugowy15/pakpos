<div align="center">

<img src="data/com.bughowi.Pakpos.svg" width="96" height="96" alt="Pakpos logo" />

# Pakpos

**A fast, local-first, native Linux Wayland HTTP client built with Rust and GPUI.**

Compose requests, inspect responses, and organize local SQLite collections —<br />
without an account, cloud sync, or a browser runtime.

[![CI](https://github.com/albugowy15/pakpos/actions/workflows/ci.yml/badge.svg)](https://github.com/albugowy15/pakpos/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/albugowy15/pakpos?label=release)](https://github.com/albugowy15/pakpos/releases)
![Platform: Linux Wayland](https://img.shields.io/badge/platform-Linux%20Wayland-2DD4BF?logo=linux&logoColor=white)
![Built with Rust & GPUI](https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-0F766E?logo=rust&logoColor=white)

[Why Pakpos](#why-pakpos) · [Features](#highlights) · [Platform Support](#platform-support) · [Installation](#installation) · [Tech Stack](#tech-stack) · [Shortcuts](#keyboard-shortcuts) · [Contributing](#contributing)

</div>

https://github.com/user-attachments/assets/d585cf9c-fa6e-4035-8ab2-1081c661a39f

## Why Pakpos?

**Pakpos** (_Indonesian for "postman"_) is a focused desktop HTTP client designed to give you the convenience of a graphical interface around a cURL-style workflow while staying native, lightweight, and completely local.

### Why not just stay with Postman?

Pakpos started after Postman consumed **nearly 2 GB of RAM** during my everyday API testing on Linux. For sending HTTP requests, inspecting JSON, and keeping a handful of local collections organized, shipping a full Chromium runtime and requiring cloud sign-in felt like far too much weight for the job.

|                     | Typical Electron API Clients                     | Pakpos                                                          |
| ------------------- | ------------------------------------------------ | --------------------------------------------------------------- |
| **Runtime**         | Bundled Chromium / Node.js web stack             | Native Rust + GPU-accelerated GPUI on Wayland                   |
| **Account & Cloud** | Account prompts, cloud workspaces, sync overhead | **Zero accounts**, zero telemetry, 100% offline-first           |
| **Memory Approach** | Heavy multi-process browser tabs                 | Lazy request loading, bounded 5 MiB preview, streamed transfers |
| **Data Ownership**  | Proprietary or cloud-synced workspaces           | Single local SQLite DB (`0600`) + Postman / OpenAPI / Swagger interchange |
| **Scope**           | All-in-one API platform & collaboration suite    | Fast, distraction-free daily HTTP testing                       |

Pakpos isn't trying to replace an entire enterprise API platform. It is built for developers like me who want an instant, native Linux tool for composing, sending, inspecting, and saving HTTP requests without trading away gigabytes of memory or local control.

![Pakpos low memory footprint on Wayland](https://github.com/user-attachments/assets/87e56f8b-c454-4d35-bf2b-5ef0bbad52ce)

## Highlights

### Compose Any Everyday HTTP Request

- Send **`GET`**, **`POST`**, **`PUT`**, **`PATCH`**, **`DELETE`**, and **`HEAD`** requests over HTTP/HTTPS with query parameters edited directly in the URL.
- **6 request body modes**: `None`, `JSON`, `XML`, `Form URL-Encoded`, `Multipart Form-Data`, and `Plain Text`.
- Ordered, repeatable **headers** and **form fields** with per-row enable/disable toggles.
- Native **XDG Desktop Portal** file picker for multipart uploads with inferred MIME types and bounded-memory streaming.
- Pre-send URL, header, JSON, and file validation, 30-second timeouts, verified HTTPS certificates, and instant **in-flight cancellation**.

![Pakpos request editor json](https://github.com/user-attachments/assets/ffd06474-139d-40f0-b762-adb66086c3b3)
![Pakpos request editor form data](https://github.com/user-attachments/assets/c47971ae-f3c2-4828-bd17-3cabaa6199f2)
![Pakpos request editor xml](https://github.com/user-attachments/assets/897165f7-a48f-42ee-8b8a-6315f2b82e01)

### IDE-Grade Native Editing & Response Inspection

- **`syntect` syntax highlighting** for JSON, XML, HTML, CSS, and JavaScript with line numbers, 2-space soft tabs, and undo/redo.
- **One-click formatting** for JSON and XML recorded as a single undoable edit (plain-text mode auto-detects both).
- **Language-aware code folding** in both request and response editors — collapse JSON objects/arrays, XML/HTML tags, CSS/JS blocks, and indented text via gutter chevrons, inline `⋯` fold badges, context menus, or keyboard shortcuts.
- **Built-in response search (`Ctrl+F`)** across both response body and headers, automatically unfolding collapsed sections when jumping to hidden matches.
- **Smart response handling**: pretty-prints valid JSON, indents single-line HTML, decodes declared text charsets with visible notices, and **streams attachments, binary files, and oversized (>5 MiB) bodies** straight to your Downloads folder without overwriting existing files.
- **Flexible workspace**: switch between stacked and side-by-side resizable panes, with automatic system **light & dark theme** synchronization.

![Pakpos code folding](https://github.com/user-attachments/assets/89acf5ec-9524-496c-9502-54727301f05f)
![Pakpos find search](https://github.com/user-attachments/assets/a763a184-6bce-4923-bb22-7fd3b10756e5)

### Local-First SQLite Collections & Seamless Interchange

- **Embedded SQLite storage** at `$XDG_DATA_HOME/pakpos/pakpos.sqlite3` (defaults to `~/.local/share/pakpos/pakpos.sqlite3`) — transactional incremental writes, lazy request loading, and automatic restoration of each request's latest text response.
- **Collapsible folders & drag-and-drop organization**: group related requests into single-level folders inside each collection, expand/collapse individually or all at once, rename/duplicate/cascade-delete folders, and drag requests directly into, between, or out of folders.
- **Collection variables (`Ctrl+Shift+V`)**: define plain or secret `{{variable}}` placeholders per collection in a resizable right-hand sheet, with live highlighting across every request editor field and body mode, autocomplete, hover-to-edit cards, live resolved URL preview, and a request variable status popover.
- **No Save button required**: text edits autosave on focus loss, while discrete actions (method, toggles, renames, duplicates, deletes, folder moves) persist immediately.
- **Fast at scale**: opening a 1,000-request collection reads metadata in a single query (`~2–3.5 ms` in the [`storage_performance`](examples/storage_performance.rs) benchmark) without loading unrelated request bodies.
- **cURL import & export**: copy any request as a shell-safe cURL command, or paste a cURL command to fill the editor (parsed strictly as data — never executed through a shell).
- **Postman, Swagger 2.0, and OpenAPI 3.0 / 3.1 interoperability**: import collections from local files, HTTP(S) URLs, or pasted JSON/YAML with automatic format detection, live preview, folder/tag preservation, server/base-URL selection, local `$ref` resolution, and schema skeleton synthesis; export any collection (including folders and tags) back to **Postman Collection v2.1 (JSON)** or **OpenAPI 3.1 / 3.0 (JSON or YAML)** with private `0600` file writes.

![Pakpos collections](https://github.com/user-attachments/assets/fbd7a0d0-5f38-41e4-85b9-9ef630aa996a)
![Pakpos context menu](https://github.com/user-attachments/assets/695c23b5-ad19-48f6-875a-1ec775074d0d)

## Platform Support

> [!IMPORTANT]
> **Linux Wayland only:** Pakpos intentionally targets **Linux on Wayland** and does not support X11/Xorg, macOS, or Windows.

| Platform                                       | Status            | Notes                                                                  |
| ---------------------------------------------- | ----------------- | ---------------------------------------------------------------------- |
| **Linux (Wayland, `x86_64`)**                  | Supported         | Prebuilt release binaries via `install.sh` or build from source        |
| **Linux (Wayland, other arch e.g. `aarch64`)** | Build from source | No prebuilt release tarball yet; compile locally with Cargo            |
| **Linux (X11 / Xorg)**                         | Not supported     | X11 (`libX11`, `libxcb`, `libxkbcommon-x11`) is intentionally excluded |
| **macOS**                                      | Not supported     | Not targeted                                                           |
| **Windows**                                    | Not supported     | Not targeted                                                           |

### Why Wayland-only?

Pakpos disables X11 support in `gpui-kit` and avoids X11 compatibility layers altogether to keep the binary lean, dependencies minimal, and maintenance focused on modern Linux Wayland desktops.

### Runtime requirements

- A running **Wayland compositor** (e.g., Hyprland, Sway, GNOME on Wayland, KDE Plasma on Wayland, Niri)
- A **Vulkan-capable GPU driver**
- **`xdg-desktop-portal`** (for native open/save file pickers)

## Installation

### Option 1: Install Script (Recommended)

Run the [installer script](install.sh) to download the latest `x86_64` Linux release, verify its **SHA-256 checksum**, install the `pakpos` binary to `~/.local/bin`, and register the desktop launcher and icon:

```sh
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh | sh
```

Launch **Pakpos** from your desktop application menu, or run `pakpos` in your terminal (ensure `~/.local/bin` is on your `PATH`).

<details>
<summary><strong>Installer options (pin a version, custom paths, quiet mode)</strong></summary>

Install a specific release tag (including prereleases from [GitHub Releases](https://github.com/albugowy15/pakpos/releases)):

```sh
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh \
  | sh -s -- v0.4.3
```

Customize installation locations via flags or environment variables:

```sh
# Using CLI flags
curl --proto '=https' --tlsv1.2 -sSf \
  https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh \
  | sh -s -- --install-dir "$HOME/.local/bin" --data-home "$HOME/.local/share"

# Or using environment variables
PAKPOS_INSTALL_DIR="$HOME/.local/bin" \
PAKPOS_DATA_HOME="$HOME/.local/share" \
  curl --proto '=https' --tlsv1.2 -sSf \
    https://raw.githubusercontent.com/albugowy15/pakpos/main/install.sh | sh
```

Run `sh install.sh --help` to view all supported options (`--version`, `--install-dir`, `--data-home`, `--no-color`, `-q`/`--quiet`).

</details>

### Option 2: Build Locally with Cargo

1. Install the latest stable Rust toolchain via [rustup](https://rust-lang.org/tools/install) (supports Rust 2024 edition).
2. Clone the repository and build/run Pakpos with Cargo:

```sh
git clone https://github.com/albugowy15/pakpos.git
cd pakpos
cargo run --release
```

To build a release binary without launching it (output at `target/release/pakpos`):

```sh
cargo build --release
```

> [!TIP]
> For the smallest possible binary (matching official GitHub Releases), build with the `dist` profile instead — it enables fat LTO and single codegen unit at the cost of a slower build (output at `target/dist/pakpos`):
>
> ```sh
> cargo build --profile dist
> ```

## Tech Stack

Pakpos splits its codebase cleanly into a **GPUI-independent Rust library (`src/lib.rs`)** for HTTP, validation, storage, formatting, and interchange logic, and a **native GPUI Entity-Model-View desktop shell** (`WorkspaceStore` + composable views in `src/views/`).

| Layer                    | Technology                                                                                      | Role in Pakpos                                                                               |
| ------------------------ | ----------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| **Language**             | **Rust** (Edition 2024)                                                                         | Memory safety, zero-cost abstractions, fast native binary                                    |
| **UI & GPU Rendering**   | **GPUI** via [`gpui-kit`](https://crates.io/crates/gpui-kit) (`component`, `assets`, `syntect`) | GPU-accelerated native Wayland UI (Vulkan/wgpu) — zero Electron or X11                       |
| **Syntax Highlighting**  | **`syntect`** (via `gpui-kit`)                                                                  | Fast highlighting for JSON, XML, HTML, CSS, and JavaScript in editors & previews             |
| **HTTP & TLS**           | **`reqwest`** + **`rustls`** (`aws-lc-rs`) + **`tokio`**                                        | Streaming HTTP/HTTPS client & multipart uploads on a dedicated `"pakpos-http"` worker thread |
| **Local Storage**        | **SQLite** via **`rusqlite`** (`bundled`)                                                       | Embedded strict-schema database with transactional writes & lazy loading off the UI thread   |
| **Parsing & Formatting** | **`serde`**, **`serde_json`**, **`serde-saphyr`**, **`roxmltree`**, **`html5gum`**, **`shell-words`** | Lossless JSON/XML formatting, HTML indentation, Postman v2.1 & OpenAPI/Swagger (JSON/YAML) conversion, safe cURL parsing |
| **Linux Integration**    | **XDG Base Dir** & **`xdg-desktop-portal`**                                                     | Standard `~/.local/share/pakpos` paths, Downloads streaming, and native open/save dialogs    |

Want to explore the architecture in depth? Read [`ARCHITECTURE.md`](ARCHITECTURE.md).

## Keyboard Shortcuts

| Shortcut                                       | Action                                                                                   |
| ---------------------------------------------- | ---------------------------------------------------------------------------------------- |
| `Ctrl+Enter`                                   | Send the current request                                                                 |
| `Ctrl+O`                                       | Focus the collection picker                                                              |
| `Ctrl+N`                                       | Create a new collection                                                                  |
| `Ctrl+Shift+N`                                 | Create a new HTTP request                                                                |
| `Ctrl+Shift+F`                                 | Create a new folder                                                                      |
| `Ctrl+Shift+V`                                 | Open or close the Collection Variables sheet                                             |
| `F2` / `Ctrl+D` / `Delete`                     | Rename / duplicate / delete the selected sidebar folder or request                       |
| `Ctrl+F`                                       | Search in response body or headers (`Enter` / `Shift+Enter` to navigate, `Esc` to close) |
| `Ctrl+Alt+Left` / `Ctrl+Alt+Right`             | Collapse / expand the section at cursor                                                  |
| `Ctrl+Alt+Shift+Left` / `Ctrl+Alt+Shift+Right` | Collapse / expand all sections                                                           |

## Local Data & Privacy

- All collections, requests, and eligible latest text responses stay on your machine in `$XDG_DATA_HOME/pakpos/pakpos.sqlite3` (or `~/.local/share/pakpos/pakpos.sqlite3`).
- Pakpos restricts its data directory (`0700`) and database file (`0600`) to the current user, never logs stored request values, and never syncs or uploads your data.
- Note that saved requests, responses, and exported Postman/OpenAPI files are stored as **plaintext** (including any bearer tokens, API keys, or cookies you enter).

## Contributing

Bug reports, documentation improvements, and focused pull requests are welcome! When filing a bug report, please include your Linux distribution, Wayland compositor, Pakpos version, reproduction steps, and expected behavior.

Before opening a pull request, read [`ARCHITECTURE.md`](ARCHITECTURE.md), then verify your changes with the full headless check suite (no display server or X11 required):

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
```

Maintainers can refer to [`RELEASE.md`](RELEASE.md) for tagging and publishing releases.
