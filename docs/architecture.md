# Pakpos architecture

Pakpos separates GPUI-independent domain and persistence logic (`src/lib.rs`) from its
Wayland-native GPUI desktop shell (`src/main.rs`, `src/store.rs`, `src/views/`). The
dependency direction is:

```text
GPUI views (`src/views/*`)
  |  observes / subscribes / calls commands
  v
WorkspaceStore GPUI Model (`src/store.rs`)
  |  spawns owned background Task<()> handles
  +----------------------+----------------------+
  |                      |                      |
  v                      v                      v
Domain & Session      HTTP (`src/net.rs`)   SQLite (`src/storage/`)
(`src/models.rs`,     + `src/response.rs`   + `src/postman.rs`
 `src/session.rs`,
 `src/curl.rs`)
```

Shared compile-time defaults live in `src/config.rs`, including request and preview
limits, supported methods, SQLite lock waits, and editor tab/indent settings. Adapters
import those values rather than repeating literals.

## Headless library target (`src/lib.rs`)

All domain models, persistence, network execution, response decoding, interchange
parsers, and formatting live in the library target with zero GPUI dependency:

- `models.rs` and `collections.rs` define the single editable/persistable `Request` and
  collection metadata types.
- `session.rs` (`CollectionSession`) owns the open collection aggregate: lazy request
  details, selection, dirty tracking, deletion tracking, save snapshots, and
  reconciliation after a successful save. Request details are immutable `Arc<Request>`
  values shared across current state, saved baselines, duplicates, and in-flight
  snapshots. Clean inactive request details are evicted on navigation and save
  completion; unsaved edits survive until committed.
- `storage/` owns the transactional embedded SQLite repository (`save_collection` is
  the atomic persistence boundary).
- `net.rs` and `response.rs` execute Reqwest HTTP transfers with Rustls, 30-second
  timeouts, oneshot cancellation, bounded 5 MiB text previews, and streaming downloads.
- `curl.rs`, `postman.rs`, `body_format.rs`, and `html_format.rs` provide pure
  conversions, lossless JSON/XML formatting, and single-line HTML indentation.

## Application model (`src/store.rs`)

`WorkspaceStore` is an App-owned GPUI model entity (`Entity<WorkspaceStore>`):

- Views read state from `Entity<WorkspaceStore>`, observe it via `cx.observe`, and
  react to typed `WorkspaceEvent` notifications via `cx.subscribe_in`.
- All blocking and network work runs off the GPUI foreground thread and is awaited by
  owned `Task<()>` handles stored on the entity (`collection_op`, `in_flight`). Dropping
  the store automatically cancels pending work.
- Serialized collection operations (`collection_op`) run SQLite and Postman file I/O on
  `cx.background_executor().spawn(...)` to prevent overlapping loads, saves, imports, and
  exports, while `PendingTransition` queues save-before-navigate, save-before-send,
  save-before-import/export, and flush-on-close transitions. Every SQLite task opens a
  short-lived `CollectionStore` on its worker thread; no `rusqlite::Connection` crosses
  threads.
- HTTP execution spawns a short-lived `"pakpos-http"` worker thread running a
  current-thread Tokio runtime (so slow transfers never tie up GPUI's background task
  pool), bridges completion via a `tokio::sync::oneshot` channel into an owned GPUI
  `Task<()>`, and cancels promptly via a Tokio `oneshot` cancellation channel.
- `StoreTarget::Default` opens the XDG SQLite database in production; `StoreTarget::Path`
  lets headless tests target isolated temporary databases.

## GPUI views (`src/views/`)

`src/views/` composes the window out of focused GPUI `Render` entities built on
`gpui-kit` (Wayland-only, with `component`, `assets`, and `syntect` features):

- `workspace.rs` (`WorkspaceView`): root layout (`h_resizable` / `v_resizable`), GPUI
  action handlers (`Ctrl+Enter`, `Ctrl+O`, `Ctrl+N`, `Ctrl+Shift+N`), system light/dark
  theme sync (`observe_window_appearance` -> `Theme::sync_system_appearance`), and
  flush-on-close hooks (`on_window_should_close` and `TitleBar::on_close_window`).
- `header.rs` (`HeaderBarView`): `TitleBar` with collection dropdown menu, centered
  UUID-keyed collection `Select`, and stacked/side-by-side layout toggle.
- `sidebar.rs` (`SidebarView`): Enter/blur-only request search `Input`, `+` button,
  scrollable request list with method badges, row and empty-space context menus, and
  bottom status line.
- `request_pane.rs` (`RequestPaneView`): method `Select`, monospace URL `Input`, Send
  `DropdownButton` (Copy/Paste cURL) or Cancel button, Headers/Body `TabBar`, dynamic
  header/form/multipart rows, and `syntect`-highlighted JSON/XML/Plain Text `Editor`
  views with language-aware code folding and a single-undoable-edit Format button
  (`EditorState::replace_all`).
- `response_pane.rs` (`ResponsePaneView`): Response/Headers `TabBar`, status/elapsed/size
  summary suffix, Find (`Ctrl+F`) and Copy actions, and read-only searchable `Editor`
  views with `syntect` highlighting, language-aware body code folding, and automatic
  unfolding of collapsed sections containing active search matches.
- `folding.rs`: language-aware `FoldRange` extraction (JSON `{}`/`[]`, XML/HTML tags,
  CSS/JS blocks, plain-text indentation), `FoldSync` candidate synchronization, inline
  `⋯` fold placeholders, fold actions (`Ctrl+Alt+Left`/`Right` and `+Shift`), and editor
  context menus.
- `dialogs.rs`: modal `Dialog` (Create Collection, Rename Request), `AlertDialog`
  (Delete confirmation), and Linux XDG Desktop Portal pickers (`prompt_for_paths`,
  `prompt_for_new_path`).

## Storage

`src/storage` remains one transactional collection repository. Its modules separate
the public SQLite store, schema initialization, errors, and tests. Do not split headers,
bodies, and nodes into independently committed repositories: `save_collection` is
the atomic persistence boundary. SQLite stores at most one eligible response per request
UUID (empty or in-memory text only; never downloads or file-backed previews).

## Verification rules

Domain logic, session transitions, storage transactions, Postman interoperability, and
allocation regressions have fast headless tests in `src/` and `tests/`. End-to-end GPUI
view workflows run headlessly via `#[gpui_kit::test]` (`gpui-kit/test-support`) in
`src/views/tests.rs` without requiring a display server or X11. Release builds should
also verify via `ldd target/release/pakpos` that no GTK or X11 libraries are linked.

See [`ARCHITECTURE.md`](../ARCHITECTURE.md) for the complete technical map and
[the allocation audit](memory-allocation-audit.md) for measured allocation traffic,
remaining costs, and regression checks.
