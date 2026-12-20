# Repository Guidelines

## Skills

- **`rust-best-practices`** (`.agents/skills/rust-best-practices/SKILL.md`): Always required. Apply to every Rust change across the entire codebase (library, binary shell, storage, examples, and tests).
- **`gpui-kit`** (`.agents/skills/gpui-kit/SKILL.md`): Load only when changing GPUI-related code (`src/main.rs`, `src/app/`, or `#[gpui_kit::test]` UI tests).

## Project Structure & Module Organization

Pakpos is a native Linux Wayland HTTP client written in Rust 2024 with GPUI (`gpui-kit`). The executable starts in `src/main.rs`; reusable headless exports live in `src/lib.rs` and re-export all public module paths (`models`, `collections`, `session`, `variables`, `net`, `response`, `curl`, `postman`, `openapi`, `interchange`, `body_format`, `storage`, `config`) from grouped subdirectories:

- `src/domain/`: `models.rs`, `collections.rs`, `session.rs`, and `variables.rs`.
- `src/format/`: `body.rs` (re-exported as `body_format`) and internal `html.rs`.
- `src/http/`: `net.rs` and `response.rs`.
- `src/interchange/`: `mod.rs`, `curl.rs`, `postman.rs`, and `openapi/{mod,schema,import,export,tests}.rs`.
- `src/storage/`: transactional SQLite persistence (`mod.rs`, `schema.rs`, `error.rs`, `tests.rs`); keep schema initialization and collection saves transactional, and open short-lived `CollectionStore` connections inside background tasks.

The desktop binary layers live under `src/app/` and follow GPUI / GPUI Kit Entity-Model-View conventions:

- `src/app/mod.rs` holds shared binary helpers (`CancelSignal`, `spawn_cancellable_worker`, `run_on_current_thread_tokio`, `format_collection_counts`, `read_spec_file`, and `#[cfg(test)] TestTempDir`).
- `src/app/store/` owns `Entity<WorkspaceStore>` (`mod.rs`), HTTP/cURL/spec transfer workflows (`transfer.rs`), and store tests (`tests.rs`).
- `src/app/views/` owns composable GPUI `Render` views: `workspace.rs`, `header.rs`, `sidebar.rs`, `response_pane.rs`, `request/{mod,rows,tests}.rs`, `editor/{mod,folding,variables}.rs`, `dialogs/{mod,import,export,variables_sheet}.rs`, and themed headless UI tests under `tests/{mod,workspace,sidebar,request_response,interchange,variables}.rs`.

See `ARCHITECTURE.md` before changing these boundaries.

## Build, Test, and Development Commands

A Linux Wayland build environment (`libwayland-dev`, `libxkbcommon-dev`, `libfontconfig1-dev`, `libfreetype-dev`, `pkg-config`) and a Wayland + Vulkan session at runtime are required. Keep `gpui-kit` configured with `default-features = false` (omitting `x11`) so X11 / `libxkbcommon-x11` is never linked. Use the standard Cargo workflow:

```sh
cargo run                                               # build and launch a debug build
cargo run --release                                     # launch an optimized build
cargo fmt --all -- --check                              # verify Rust formatting
cargo clippy --all-targets --all-features -- -D warnings # lint strictly
cargo test                                              # run headless unit, SQLite, HTTP, and GPUI UI tests
cargo build --release                                   # verify the release build
```

## Coding Style & Architecture

Use `cargo fmt`; do not hand-format around it. Follow idiomatic Rust naming: `PascalCase` for types and traits, `snake_case` for functions, modules, and variables, and `SCREAMING_SNAKE_CASE` for constants.

Follow GPUI and GPUI Kit best practices:

- Keep state and async I/O orchestration in `Entity<WorkspaceStore>`, not inside `Render` implementations.
- Keep `src/lib.rs` completely independent of GPUI so domain, session, storage, HTTP, and interchange logic stay directly testable as plain Rust.
- Communicate across entities with `cx.observe`, `EventEmitter`, and `cx.subscribe`; hold `Subscription` and `Task` handles on owning entities so teardown cleans up automatically.
- Run SQLite and filesystem/Postman work off the GPUI foreground thread via `cx.background_executor().spawn(...)`, and run Reqwest/Tokio HTTP execution on its dedicated `"pakpos-http"` worker thread bridged back via `tokio::sync::oneshot`.

## Testing Guidelines

Place focused unit tests in each module's `#[cfg(test)] mod tests`; storage tests live in `src/storage/tests.rs` and use temporary SQLite databases. Use `#[tokio::test]` for async network behavior and `#[gpui_kit::test]` with `StoreTarget::Path(...)` for headless GPUI UI integration tests (requiring no display server or X11). Run the full formatting, Clippy, test, and release-build commands before requesting review.

## Commit & Pull Request Guidelines

Use concise, imperative Conventional Commit-style subjects, as in `feat: add multipart request support`, `fix: clippy error`, or `docs: update readme`. Keep each commit single-purpose. Pull requests should state the user-facing change, note validation performed, link the related issue when applicable, and include screenshots for UI changes. Call out schema migrations, storage-format changes, or new system dependencies.
