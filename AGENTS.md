# Repository Guidelines

## Skills

- **`rust-best-practices`** (`.agents/skills/rust-best-practices/SKILL.md`): Always required. Apply to every Rust change across the entire codebase (library, binary shell, storage, examples, and tests).
- **`gpui-kit`** (`.agents/skills/gpui-kit/SKILL.md`): Load only when changing GPUI-related code (`src/main.rs`, `src/store.rs`, `src/views/`, or `#[gpui_kit::test]` UI tests).

## Project Structure & Module Organization

Pakpos is a native Linux Wayland HTTP client written in Rust 2024 with GPUI (`gpui-kit`).
The executable starts in `src/main.rs`; reusable headless exports live in `src/lib.rs`.
Keep domain models, session bookkeeping, and request/response handling in library modules:
`src/models.rs`, `src/collections.rs`, `src/session.rs`, `src/net.rs`, `src/response.rs`,
`src/curl.rs`, `src/postman.rs`, `src/body_format.rs`, and `src/html_format.rs`.

The desktop binary layers follow GPUI / GPUI Kit Entity-Model-View conventions:
- `src/store.rs` owns the `Entity<WorkspaceStore>` application model (collections,
  `CollectionSession`, active response, serialized async `Task<()>` workflows on
  `cx.background_executor()`, and typed `EventEmitter<WorkspaceEvent>` events).
- `src/views/` owns composable GPUI `Render` views (`WorkspaceView`, `HeaderBarView`,
  `SidebarView`, `RequestPaneView`, `ResponsePaneView`, `folding.rs`, and `dialogs.rs`).
- Persistence belongs in `src/storage/`; keep schema initialization and collection saves
  transactional, and open short-lived `CollectionStore` connections inside background tasks.

See `ARCHITECTURE.md` before changing these boundaries.

## Build, Test, and Development Commands

A Linux Wayland build environment (`libwayland-dev`, `libxkbcommon-dev`,
`libfontconfig1-dev`, `libfreetype-dev`, `pkg-config`) and a Wayland + Vulkan session at
runtime are required. Keep `gpui-kit` configured with `default-features = false` (omitting
`x11`) so X11 / `libxkbcommon-x11` is never linked. Use the standard Cargo workflow:

```sh
cargo run                                               # build and launch a debug build
cargo run --release                                     # launch an optimized build
cargo fmt --all -- --check                              # verify Rust formatting
cargo clippy --all-targets --all-features -- -D warnings # lint strictly
cargo test                                              # run headless unit, SQLite, HTTP, and GPUI UI tests
cargo build --release                                   # verify the release build
```

## Coding Style & Architecture

Use `cargo fmt`; do not hand-format around it. Follow idiomatic Rust naming:
`PascalCase` for types and traits, `snake_case` for functions, modules, and variables,
and `SCREAMING_SNAKE_CASE` for constants.

Follow GPUI and GPUI Kit best practices:
- Keep state and async I/O orchestration in `Entity<WorkspaceStore>`, not inside `Render`
  implementations.
- Keep `src/lib.rs` completely independent of GPUI so domain, session, storage, HTTP, and
  interchange logic stay directly testable as plain Rust.
- Communicate across entities with `cx.observe`, `EventEmitter`, and `cx.subscribe`; hold
  `Subscription` and `Task` handles on owning entities so teardown cleans up automatically.
- Run SQLite and filesystem/Postman work off the GPUI foreground thread via
  `cx.background_executor().spawn(...)`, and run Reqwest/Tokio HTTP execution on its
  dedicated `"pakpos-http"` worker thread bridged back via `tokio::sync::oneshot`.

## Testing Guidelines

Place focused unit tests in each module's `#[cfg(test)] mod tests`; storage tests live in
`src/storage/tests.rs` and use temporary SQLite databases. Use `#[tokio::test]` for async
network behavior and `#[gpui_kit::test]` with `StoreTarget::Path(...)` for headless GPUI
UI integration tests (requiring no display server or X11). Run the full formatting, Clippy,
test, and release-build commands before requesting review.

## Commit & Pull Request Guidelines

Use concise, imperative Conventional Commit-style subjects, as in `feat: add multipart
request support`, `fix: clippy error`, or `docs: update readme`. Keep each commit
single-purpose. Pull requests should state the user-facing change, note validation
performed, link the related issue when applicable, and include screenshots for UI changes.
Call out schema migrations, storage-format changes, or new system dependencies.
