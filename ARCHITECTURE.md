# Pakpos Architecture

This document is the primary technical map of the Pakpos codebase. It is intended for both human developers and coding agents that need to understand the system before changing it.

Read this document first when deciding:

- which module owns a behavior;
- whether work belongs on GPUI's foreground UI thread or a background executor task;
- whether a change belongs in the headless library target, `WorkspaceStore`, or a view entity;
- how request, collection, persistence, and response data move through the program;
- where tests should be added; and
- which architectural constraints must remain true after a change.

This document describes the implementation as it exists. User-facing overview, platform build prerequisites, and keyboard shortcuts live in [`README.md`](README.md); release steps live in [`RELEASE.md`](RELEASE.md).

## 1. System at a glance

Pakpos is a native Linux Wayland desktop HTTP client built with Rust 2024 and GPUI (`gpui-kit` with `component`, `assets`, and `syntect` features). It stores request collections in an embedded SQLite database and executes HTTP requests with Reqwest. There is no browser runtime, application server, database server, cloud service, or persistent background daemon.

Pakpos separates GPUI-independent domain and persistence logic (`src/lib.rs`) from its Wayland-native GPUI desktop shell (`src/main.rs`, `src/store.rs`, `src/views/`). The dependency direction flows strictly downward:

```text
GPUI views (`src/views/*`)
  |  observes / subscribes / calls commands
  v
WorkspaceStore GPUI model (`src/store.rs`)
  |  spawns owned background Task<()> handles
  +----------------------+----------------------+
  |                      |                      |
  v                      v                      v
Domain & Session      HTTP (`src/net.rs`)   SQLite (`src/storage/`)
(`src/models.rs`,     + `src/response.rs`   + `src/interchange.rs`
 `src/session.rs`,                            (`postman.rs`, `openapi.rs`)
 `src/curl.rs`)
```

At runtime, user interactions and async completions follow idiomatic GPUI Entity-Model-View separation:

```text
User interaction (clicks, inputs, GPUI actions / keybindings)
      |
      v
Composable GPUI views (`src/views/*`)
      |  calls commands / observes Entity / subscribes to WorkspaceEvent
      v
WorkspaceStore GPUI model (`src/store.rs`)
      |  owns CollectionSession + serialized Task<()> handles
      |  spawns SQLite/Postman on cx.background_executor(), HTTP on "pakpos-http" thread
      +------------------------+------------------------+
      |                        |                        |
      v                        v                        v
HTTP adapter (`src/net.rs`)    SQLite (`src/storage/`)  Postman/cURL (`src/postman.rs`, `src/curl.rs`)
      |                        |
      +-----------+------------+
                  |  awaited back on GPUI foreground executor
                  v
WorkspaceStore updates state, notifies observers, emits WorkspaceEvent
      |
      v
Subscribed GPUI views synchronize and re-render
```

Pure conversion and formatting modules sit in the GPUI-independent library crate:

```text
Request <-> cURL text                                   `src/curl.rs`
Native collection <-> Postman v2.1 JSON                 `src/postman.rs`
Native collection <-> Swagger 2.0 / OpenAPI 3.0 & 3.1   `src/openapi.rs`
Auto-detect, JSON/YAML parsing & unified interchange    `src/interchange.rs`
HTTP bytes -> response presentation                     `src/response.rs`
JSON/XML lossless body formatting                       `src/body_format.rs`
Single-line HTML indentation                            `src/html_format.rs`
Open-collection aggregate                               `src/session.rs`
```

The most important separation is:

- the **library crate (`src/lib.rs`)** owns domain models, compile-time defaults, validation, session tracking, SQLite persistence, HTTP execution, response decoding, formatting, and interchange parsers with zero GPUI dependency;
- **`WorkspaceStore` (`src/store.rs`)** owns window-level application state, operation serialization, pending transitions, and background `Task<()>` lifecycles;
- **views (`src/views/`)** render `gpui-kit` widgets, collect/apply editor state, handle dialogs/pickers/clipboard, and observe `WorkspaceStore`.

### Terminology primer

| Term                                   | Meaning in plain language                                                                                                                            | How Pakpos uses it                                                                                                                                                                                                                                                                      |
| -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **GPUI / `gpui-kit`**                  | GPU-accelerated native Rust UI framework (`gpui-pre`, `gpui-component`, `gpui-kit-assets`) using Vulkan/wgpu on Wayland.                             | Renders the Pakpos window, controls, resizable panes, dialogs, notifications, and `syntect`-highlighted code editors without or X11.                                                                                                                                                    |
| **Entity (`Entity<T>`)**               | A GPUI-managed, type-safe handle to application model or view state owned by GPUI's `App` context.                                                   | `Entity<WorkspaceStore>` holds window state; child views (`HeaderBarView`, `SidebarView`, `RequestPaneView`, `ResponsePaneView`) are `Render` entities observing it.                                                                                                                    |
| **`EventEmitter` / `cx.subscribe_in`** | Typed pub-sub between GPUI entities scoped to a `Subscription` lifetime.                                                                             | `WorkspaceStore` emits `WorkspaceEvent`s (`CollectionsUpdated`, `CollectionOpened`, `FolderCreated`, `LayoutChanged`, `RequestActivated`, `ResponseUpdated`, `Toast`, `CopyToClipboard`, `OpenCreateCollectionDialog`, `ReadyToClose`); views emit upward UI events to `WorkspaceView`. |
| **Owned `Task<()>`**                   | A GPUI async task handle that cancels automatically when dropped or replaced.                                                                        | `WorkspaceStore` stores `collection_op: Option<Task<()>>` and `in_flight: Option<InFlightRequest>` so background work is scoped to the store's lifetime.                                                                                                                                |
| **`background_executor()`**            | GPUI's worker thread pool for blocking or async work off the UI thread.                                                                              | Runs SQLite queries/transactions, Postman file I/O, and background syntax/fold parsing for documents over 64 KiB. HTTP transfers run on a dedicated short-lived `"pakpos-http"` OS thread so slow requests never occupy the background pool.                                            |
| **oneshot channel**                    | A single-use async signal channel (`tokio::sync::oneshot`).                                                                                          | Bridges both request cancellation into `net::execute` and completion back from the `"pakpos-http"` worker thread into GPUI's owned foreground `Task<()>`.                                                                                                                               |
| **XDG directories & Portal**           | Linux desktop conventions for user data/downloads (`XDG_DATA_HOME`, `XDG_DOWNLOAD_DIR`) and sandbox-safe native file dialogs (`xdg-desktop-portal`). | Resolves `pakpos.sqlite3`, Downloads destination, and native open/save file dialogs via `cx.prompt_for_paths` / `cx.prompt_for_new_path`.                                                                                                                                               |
| **Unix mode `0700` / `0600`**          | Owner-only directory/file permissions.                                                                                                               | Restricts the managed data directory, SQLite database, and atomic Postman export temporary files because requests may contain secrets.                                                                                                                                                  |

## 2. Architectural invariants

These rules are intentional. Treat a change that violates one of them as an architecture change, not a local implementation detail.

1. `src/lib.rs` and every module it contains (`models`, `collections`, `variables`, `session`, `storage`, `net`, `response`, `curl`, `postman`, `openapi`, `interchange`, `body_format`, `html_format`, `config`) must remain completely independent of GPUI.
2. Pakpos targets Linux Wayland only. Never enable `gpui-kit`'s `x11` feature or link X11 libraries.
3. All SQLite, filesystem, specification import/export, and HTTP work runs off the GPUI foreground thread (SQLite and file/interchange I/O on `cx.background_executor().spawn(...)`, HTTP requests on `"pakpos-http"` and remote spec URL fetches on `"pakpos-spec-fetch"` dedicated worker threads). Views must never open SQLite or invoke `net::execute` / `net::fetch_spec_text` synchronously on the UI thread.
4. No `rusqlite::Connection` crosses threads; every storage task opens its own short-lived `CollectionStore` on its worker thread.
5. The editable, persisted, and send-time request type is the same `Request` domain model. Do not introduce parallel draft/request DTOs without a strong reason.
6. Collection metadata is loaded eagerly only when needed; request details are loaded lazily on selection.
7. Only dirty request details remain resident when inactive. Clean inactive details are evicted.
8. Collection persistence is transactional. `save_collection` is the atomic persistence boundary; do not split request metadata, fields, and bodies into independently committed repositories.
9. Large uploads and downloads must be streamed with bounded memory.
10. The response preview limit (5 MiB) is enforced before constructing an unbounded string, JSON tree, or editor buffer.
11. Only the current response is retained in memory; SQLite stores at most one eligible latest response per request UUID (empty or in-memory text only; never downloads or file-backed previews).
12. cURL imports are parsed as data and are never executed by a shell.
13. Postman JSON and Swagger/OpenAPI JSON/YAML are interchange formats, not the native storage model. Only local JSON Pointer `$ref`s (`#/...`) are resolved during import.
14. Application secrets may exist in request data. Request values must not be logged or uploaded.
15. Programmatic UI updates (such as switching requests) must use `set_value` / `set_selected_value` so they do not synthesize false edit/autosave events or pollute the undo stack.

## 3. Package and binary organization

Pakpos is one Cargo package with both a library target and a binary target.

### Library target (`src/lib.rs`)

Exports all headless, GPUI-independent modules:

```text
body_format
collections
config
curl
interchange
models
net
openapi
postman
response
session
storage
variables
```

`src/lib.rs` also contains the private `html_format` helper module used by `response`. Binary-only modules import core behavior via `pakpos::...` rather than duplicating domain code.

Shared compile-time defaults live in `src/config.rs`, including request timeouts, the 5 MiB response preview limit, supported HTTP methods, SQLite lock waits, download filename byte budgets, and editor tab/indent and formatting depth settings. Runtime models, views, and adapters import those values rather than repeating literals.

### Binary target (`src/main.rs`)

Declares the two GPUI binary modules:

- `store`: `WorkspaceStore` GPUI model entity and async SQLite/HTTP/Postman orchestration;
- `views`: composable GPUI `Render` views, code folding, dialogs, keybindings, and headless `#[gpui_kit::test]` UI integration tests.

`main` initializes `gpui_kit::application().with_assets(PakposAssets)` (combining `gpui_kit::assets::Assets` with extra Lucide icons via `icon_assets!(ExtraIcons, [Pencil, Trash, FolderPlus])`), calls `gpui_kit::init(cx)`, sets the app identity (`com.bughowi.Pakpos`), registers keybindings, opens the main window (`1000 × 700`, minimum `760 × 500`, `..TitleBar::window_options()`) wrapped in `gpui-kit`'s `Root` (required for dialogs and overlay notifications), syncs system light/dark appearance, and exits cleanly when the last window closes.

## 4. Repository map

```text
.
├── AGENTS.md                         repository working rules
├── ARCHITECTURE.md                   this implementation map
├── README.md                         user-facing overview, build prerequisites, and shortcuts
├── RELEASE.md                        release tagging and verification guide
├── CHANGELOG.md                      release history
├── Cargo.toml / Cargo.lock           Rust package and locked dependency graph
├── cliff.toml                        git-cliff changelog configuration
├── install.sh                        release binary installer
├── data/                             Linux desktop entry and SVG application icon
├── examples/
│   └── storage_performance.rs        opt-in storage profiling harness (`--features storage-profiling`)
├── src/
│   ├── main.rs                       GPUI Wayland application entry point and PakposAssets
│   ├── lib.rs                        public headless library module surface (re-exports grouped submodules)
│   ├── config.rs                     shared compile-time defaults and constants
│   ├── domain/
│   │   ├── mod.rs                    domain module declarations
│   │   ├── models.rs                 HTTP request domain model, validation, shared media/header helpers
│   │   ├── collections.rs            persisted collection domain types and `sort_key`
│   │   ├── session.rs                CollectionSession aggregate (lazy load, dirty tracking, Arc sharing)
│   │   └── variables.rs              collection variable model, placeholder scanner, resolver & editor helpers
│   ├── format/
│   │   ├── mod.rs                    formatter module declarations
│   │   ├── body.rs                   lossless JSON/XML request body formatter (re-exported as `body_format`)
│   │   └── html.rs                   private single-line HTML response indenter
│   ├── http/
│   │   ├── mod.rs                    HTTP module declarations
│   │   ├── net.rs                    Reqwest HTTP execution adapter and spec URL fetcher
│   │   └── response.rs               response classification, decoding, downloads
│   ├── storage/
│   │   ├── mod.rs                    public transactional SQLite CollectionStore
│   │   ├── schema.rs                 schema initialization and pragmas
│   │   ├── error.rs                  storage error types
│   │   └── tests.rs                  isolated temporary-SQLite persistence tests
│   ├── interchange/
│   │   ├── mod.rs                    JSON/YAML parsing, format auto-detection, preview & unified dispatch
│   │   ├── curl.rs                   cURL import/export conversion
│   │   ├── postman.rs                Postman v2.1 import/export conversion
│   │   └── openapi/
│   │       ├── mod.rs                public Swagger 2.0 / OpenAPI 3.0 & 3.1 API and document header parsing
│   │       ├── schema.rs             local `$ref` resolution, schema sample synthesis, body extraction
│   │       ├── import.rs             Swagger/OpenAPI import, tag folders, servers, security, media types
│   │       ├── export.rs             OpenAPI 3.0/3.1 export, parameter/schema builders
│   │       └── tests.rs              OpenAPI/Swagger unit tests
│   └── app/
│       ├── mod.rs                    shared binary helpers (`CancelSignal`, Tokio worker, counts, `TestTempDir`)
│       ├── store/
│       │   ├── mod.rs                WorkspaceStore GPUI model entity and serialized SQLite workflows
│       │   ├── transfer.rs           HTTP send/cancel worker, cURL & spec import/export, atomic writes
│       │   └── tests.rs              WorkspaceStore unit tests
│       └── views/
│           ├── mod.rs                actions, keybindings, toasts, menu/box helpers, MIME->syntect mapping
│           ├── workspace.rs          WorkspaceView root layout, rem-scaled splits, focus, shortcuts, close flush
│           ├── header.rs             HeaderBarView (TitleBar, collection menu, picker, Variables button, layout)
│           ├── sidebar.rs            SidebarView (search, +/⋮ menus, virtualized Tree, drag-and-drop, menus)
│           ├── response_pane.rs      ResponsePaneView (Response/Headers tabs, loading, summary, search, copy)
│           ├── request/
│           │   ├── mod.rs            RequestPaneView (method, URL, Send/Cancel, popover, params/headers/body)
│           │   ├── rows.rs           KeyValueRow, KeyValueList, MultipartRow, scrollable row container
│           │   └── tests.rs          RequestPaneView unit and layout tests
│           ├── editor/
│           │   ├── mod.rs            shared editor module declarations
│           │   ├── folding.rs        language-aware FoldRange extraction, FoldSync, actions & context menus
│           │   └── variables.rs      inline variable tokens, completion delegate, Body decorations & hover card
│           ├── dialogs/
│           │   ├── mod.rs            modal dialog launchers, AlertDialog, XDG Desktop Portal file pickers
│           │   ├── import.rs         unified ImportCollectionDialogView (File/URL/Paste + live spec preview)
│           │   ├── export.rs         unified ExportCollectionDialogView (Postman/OpenAPI format & JSON/YAML)
│           │   └── variables_sheet.rs right-hand resizable VariablesSheetView for collection variables
│           └── tests/
│               ├── mod.rs            shared workspace harness, `wait_idle`, `wait_for_real`, helper unit tests
│               ├── workspace.rs      workspace CRUD, shortcuts, dialogs, layout, focus, close flush, HTTP send
│               ├── sidebar.rs        sidebar search, folders, drag-and-drop, virtualization, keyboard shortcuts
│               ├── request_response.rs request rows/formatting/folding, response viewer/headers/status colors
│               ├── interchange.rs    cURL, Postman, OpenAPI/Swagger import/export dialog & store flows
│               └── variables.rs      variables sheet, tokens, popover, hover card, wire resolution, secrets
├── tests/
│   ├── allocation_regressions.rs     allocation-count regression test
│   ├── postman_interoperability.rs   Postman fixture/schema/wire interoperability tests
│   ├── openapi_interoperability.rs   Swagger/OpenAPI fixture/schema/wire interoperability tests
│   └── fixtures/
│       ├── postman/                  offline Postman fixtures and official Draft 4 schema
│       └── openapi/                  offline Swagger/OpenAPI YAML fixtures and official 3.0 & 3.1 schemas
└── .github/workflows/
    ├── ci.yml                        format, Clippy, test, release-build checks
    └── release.yml                   tagged Linux Wayland build and GitHub release workflow
```

## 5. Layer responsibilities

| Layer                                                                                                | May own                                                                                                                                           | Must not own                                               |
| ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| Domain & Session (`src/models.rs`, `collections.rs`, `session.rs`)                                   | Request/collection values, validation rules, dirty/eviction logic, immutable `Arc<Request>` sharing                                               | GPUI types, database connections, threads, HTTP clients    |
| Converters & Formatters (`curl.rs`, `postman.rs`, `body_format.rs`, `html_format.rs`, `response.rs`) | Pure parsing, formatting, response classification, download streaming                                                                             | GPUI types, SQLite connections                             |
| Storage & Network (`storage/`, `net.rs`)                                                             | SQLite transactions/schema, Reqwest execution with Rustls & cancellation                                                                          | GPUI state or view ownership                               |
| Application Model (`src/store.rs`)                                                                   | `WorkspaceStore` entity state, `CollectionSession`, `PendingTransition`, owned background `Task<()>` handles, `WorkspaceEvent` emission           | Widget construction, layout, clipboard/file-dialog UI      |
| Views (`src/views/*`)                                                                                | GPUI `Render` entities, `gpui-kit` widget states (`InputState`, `EditorState`, `SelectState`), modal dialogs, XDG pickers, clipboard, keybindings | Direct SQLite queries, direct `net::execute`, blocking I/O |

## 6. Domain model and `CollectionSession`

### HTTP requests (`src/models.rs`)

`Request` (`method`, `url`, `params`, `headers`, `body`) is the single editable, persistable, and sendable model. Query parameters, HTTP headers, and URL-encoded form fields share one `KeyValue` (`enabled`, `name`, `value`) struct, and `BodyMode` enumerates the six modes of `RequestBody` (`None`, `Json(String)`, `Xml(String)`, `FormUrlEncoded(Vec<KeyValue>)`, `Multipart(Vec<MultipartField>)`, and `Text(String)`). Incomplete inputs are allowed while editing; `Request::validated` validates and normalizes once at the network boundary (and `Request::resolved_url` appends enabled query parameters without mutating `url`) using a streaming Serde JSON visitor that avoids building a `serde_json::Value` tree.

### Collections (`src/collections.rs`) and `CollectionSession` (`src/session.rs`)

Collections contain single-level folders (`FolderSummary`) and ordered requests (`RequestSummary` with optional `folder_id`), all identified by UUIDs. Folders render above loose root requests at the collection root. `CollectionSession` owns the open collection aggregate—active selection, folder/request metadata, lazy request details, dirty and deletion tracking, save snapshots, and reconciliation after a successful save:

1. **Lazy detail loading** — opening a collection loads lightweight `FolderSummary` and `RequestSummary` metadata (including `folder_id` and HTTP `method`) for the sidebar; full `Request` details load only when a request is selected or duplicated. Moving a request between folders updates only its summary without loading its body.
2. **Dirty & deletion tracking** — compares current vs. last-saved folder summaries, request summaries, and `Arc<Request>` baselines, and tracks `deleted_folders` and `deleted_requests` to build a minimal `CollectionChanges` delta (`as_write() -> CollectionWrite`), then reconciles baselines after a successful save (or in-place when SQLite commits a body mode switch).
3. **Safe in-flight saves** — immutable `Arc<Request>` values are shared across current state, saved baselines, duplicated requests/folders, and in-flight save snapshots so edits can continue while a background save transaction runs without cloning or mutating the committed snapshot.
4. **Memory release** — clean inactive request details are evicted on navigation and save completion; unsaved edits stay resident until committed.

## 7. Application model: `src/store.rs`

`WorkspaceStore` is an App-owned GPUI model entity (`Entity<WorkspaceStore>`) that owns collections, `CollectionSession`, `active_response`, and the single source of truth for `side_by_side` layout. Views read state directly from `Entity<WorkspaceStore>`, observe updates via `cx.observe`, and react to typed `WorkspaceEvent` notifications (`CollectionsUpdated`, `CollectionOpened`, `FolderCreated`, `LayoutChanged`, `RequestActivated`, `ResponseUpdated`, `Toast`, `CopyToClipboard`, `OpenCreateCollectionDialog`, `ReadyToClose`) via `cx.subscribe_in`. All blocking and network work runs off the GPUI foreground thread and is awaited by owned `Task<()>` handles (`collection_op`, `in_flight`) stored on the entity; dropping the store automatically cancels pending work.

- **Serialized collection queue:** At most one `collection_op: Option<Task<()>>` runs at a time via `run_collection_op` on `cx.background_executor().spawn(...)`, preventing overlapping SQLite loads, saves, body-mode switches, and spec imports/exports. Every SQLite task opens a short-lived `CollectionStore` on its worker thread so no `rusqlite::Connection` crosses threads. When edits need flushing before switching collections, selecting/loading a request, switching body mode, sending a request, opening the Create Collection dialog, importing/exporting specs, or closing the window, `flush_and_transition` (or `select_request` when a save is already running) records a `PendingTransition` and executes it automatically once the in-flight operation reconciles. A monotonic `session_revision` counter lets `SidebarView` skip unnecessary list rebuilds when only editor-internal fields change.
- **Autosave retry:** If an edit occurs while a save is already in flight, `autosave_pending` triggers a follow-up save upon completion. Failed saves retain edits in memory, surface an error toast, and cancel pending transitions/close.
- **HTTP execution:** `send_request` validates and executes on a dedicated short-lived `"pakpos-http"` worker thread running a per-request current-thread Tokio runtime (so slow transfers never occupy GPUI's background executor pool), persists eligible responses (empty or in-memory text) into SQLite, bridges completion back into an owned GPUI `Task<()>` via a `tokio::sync::oneshot` channel, guards completion with a monotonic `request_generation` token, and updates `active_response` only if the originating request is still selected. `InFlightRequest` also signals its cancellation `oneshot` on `Drop` so dropping or replacing an in-flight request always terminates the worker cleanly.
- **Testability:** `StoreTarget::Default` opens the XDG SQLite database in production; `StoreTarget::Path(PathBuf)` lets headless tests target isolated temporary SQLite databases.

## 8. GPUI views: `src/views/`

`src/views/` composes the window out of focused GPUI `Render` entities built on `gpui-kit` (Wayland-only, with `component`, `assets`, and `syntect` features):

- **`WorkspaceView` (`workspace.rs`):** Owns child view entities, wires all event subscriptions, recovers focus via `cx.on_focus_lost` + `window.focus_lost_restore_target` when focused controls unmount, syncs light/dark theme via `window.observe_window_appearance` -> `Theme::sync_system_appearance`, registers flush-on-close on both `window.on_window_should_close` and `TitleBar::on_close_window`, hosts `rem`-scaled `h_resizable`/`v_resizable` panes driven by `WorkspaceStore::is_side_by_side`, and dispatches workspace GPUI shortcut actions (`SendRequest` / `Ctrl+Enter`, `FocusCollections` / `Ctrl+O`, `NewCollection` / `Ctrl+N`, `NewRequest` / `Ctrl+Shift+N`, `NewFolder` / `Ctrl+Shift+F`).
- **`HeaderBarView` (`header.rs`):** Renders `TitleBar` with the left collection menu (dispatching the shared `NewCollection` action via `PopupMenu::action_context`, plus Import Collection and Export Collection), centered UUID-keyed collection `Select` (updated reactively on `WorkspaceEvent::CollectionsUpdated` / `CollectionOpened`), and right stacked/side-by-side layout toggle (`selected` + `toggled`) bound directly to `WorkspaceStore::toggle_layout`.
- **`SidebarView` (`sidebar.rs`):** Renders the single-row toolbar (`#sidebar-search` Enter/blur search input matching both folder and request names, `+` `#new-item-button` dropdown for New Request / New Folder, and `⋮` `#sidebar-more-button` dropdown for Expand All / Collapse All Folders) above a virtualized `gpui_kit::component::tree::Tree` / `TreeState` backed by a pre-sorted domain snapshot (`MethodBadge` + `ListItem` rows), with loading/empty states, native GPUI drag-and-drop (`on_drag` / `can_drop` / `drag_over` / `on_drop`) to move requests into, between, and out of folders, keyboard navigation + shortcuts (`Enter` activate/toggle, `F2` rename, `Ctrl+D` duplicate, `Delete` delete in `PakposSidebarList`), row context menus via `Tree::context_menu` (folder: New HTTP request, Rename, Duplicate, Delete; request: Rename, Duplicate, Copy as cURL, Delete), and an empty-space context menu dispatching `NewRequest` and `NewFolder`.
- **`RequestPaneView` (`request_pane.rs`):** Owns method `Select`, monospace URL `Input`, Send `DropdownButton` (`tooltip_with_action`, Copy/Paste cURL) or Cancel button, Params/Headers/Body `TabBar` (defaulting to `Params`, without two-way URL syncing), a unified `KeyValueList` UI model (`Checkbox::on_change`, scrollable gutters flush to pane edge) for Params, Headers (with a `Collapsible` read-only Default headers preview above the editable rows showing `User-Agent`, `Accept`, and body-mode `Content-Type`), and Form URL Encoded (with `MultipartRow` composing `KeyValueRow`), and a single `body_editor: Entity<EditorState>` + `FoldSync` that switches `syntect` highlighting dynamically while SQLite persists inactive body modes (`request_bodies` and `request_fields`) so zero inactive drafts or idle rows stay in memory. Includes a bottom-right Format button using `EditorState::replace_all` (single undoable edit). Both `ctrl-enter` on the workspace and `InputEvent::PressEnter { secondary: true, .. }` trigger send when no modal dialog is open.
- **`ResponsePaneView` (`response_pane.rs`):** Tracks its own `FocusHandle` (`PakposResponsePane` key context), renders Response/Headers `TabBar`, status/elapsed/size summary suffix, body-tab Find (`Ctrl+F`, `tooltip_with_action`) and Copy buttons, an explicit in-flight loading state (`Spinner` + disabled actions), a readonly searchable `Editor` view with dynamic MIME-to-`syntect` language selection (`json`, `xml`, `html`, `css`, `javascript`, `text`), language-aware code folding on the response body, automatic unfolding when search navigates to a match inside a collapsed section, search reset when switching or updating responses, and a structured Headers tab with accessible `Collapsible` `Info`, `Request Headers`, and `Response Headers` cards.
- **`folding.rs`:** Computes language-aware `FoldRange` candidates (JSON `{}`/`[]`, XML/HTML tags, CSS/JS blocks, and plain-text indentation), keeps them synchronized with `EditorState` via `FoldSync`, installs inline clickable `⋯` `FoldPlaceholder` (`RenderOnce` using semantic radius/color tokens), shares `attach_fold_actions` across request and response editors (`Ctrl+Alt+Left`/`Right` and `+Shift`), and builds Pakpos's editor right-click `NativeMenu`.
- **`dialogs.rs`, `import_dialog.rs`, `export_dialog.rs`:** Composes modal `Dialog` with `Form`/`Field` layouts via shared `open_name_dialog` (Create Collection, Create Folder, Rename Folder, Rename Request), `AlertDialog` with destructive confirm styling (Delete Request, Cascade Delete Folder with child request count), unified `ImportCollectionDialogView` (File/URL/Paste tabs, generation-guarded off-thread auto-detection & live preview including folder counts, editable collection name, OpenAPI/Swagger server & base URL override), unified `ExportCollectionDialogView` (collection request/folder summary, Postman v2.1 / OpenAPI 3.1 / OpenAPI 3.0 `RadioGroup::on_change` + JSON/YAML selector with live filename preview), and Linux XDG Desktop Portal file pickers (`prompt_single_file`, `prompt_export_file`).

## 9. HTTP, response, storage, and interchange adapters

- **`src/net.rs`:** Races cancellation against a 30-second timeout with `tokio::select!`, validates once, applies default headers (`User-Agent: pakpos` and auto-generated multipart `Content-Type`, omitting manual `User-Agent` and multipart `Content-Type` header rows on send, plus overridable `Accept: */*` and static body-mode `Content-Type`), disables automatic redirects, uses Rustls TLS, streams multipart uploads, and feeds chunks into `ResponseBodyCollector`.
- **`src/response.rs`:** Streams attachments, binary bodies, and text above the 5 MiB preview limit into collision-safe partial files inside XDG Downloads, cleans up abandoned partials on `Drop`, decodes supported text charsets with notices, pretty-prints valid complete JSON, and indents complete single-line HTML while preserving scripts/styles/`<pre>`.
- **`src/storage/`:** Remains one transactional collection repository separating the public SQLite store (`mod.rs`), 8-table `STRICT` schema initialization and in-place upgrades (`schema.rs`: `collections`, `folders`, `requests` with nullable `folder_id REFERENCES folders(id) ON DELETE CASCADE`, `request_bodies`, `request_fields`, `responses`, `application_settings`, `collection_variables`), errors (`error.rs`), and tests (`tests.rs`). Uses embedded SQLite (`rusqlite` `bundled` feature) at `$XDG_DATA_HOME/pakpos/pakpos.sqlite3` (fallback `$HOME/.local/share/pakpos/pakpos.sqlite3`) with `0700`/`0600` permissions, foreign keys enabled, and a 2-second busy timeout. `save_collection` accepts a borrowed `CollectionWrite` batch as the atomic persistence boundary, validates same-collection folder ownership, and writes only the active body mode so inactive modes survive switches and restarts; `switch_request_body_mode` atomically updates `requests.body_mode` and loads the target mode's stored content. `responses` stores at most one eligible latest response per request UUID (empty or in-memory text only; never downloads or file-backed previews) with response/request headers and notices encoded as JSON columns alongside exchange info (`sent_at_ms`, `request_url`, `remote_addr`, `http_version`).
- **`src/curl.rs`, `src/postman.rs`, `src/openapi.rs`, & `src/interchange.rs`:** Shell-free `shell-words` cURL parsing/formatting, Postman Collection v2.1 import/export (single-level top-level folder preservation with nested subfolder flattening, folder `item` group export, relative multipart path resolution/rebasing), Swagger 2.0 & OpenAPI 3.0/3.1 import (JSON & YAML with local `$ref` resolution, schema skeleton synthesis, security schemes, server variable resolution, and operation `tags` mapped to ordered single-level folders), OpenAPI 3.0.3 & 3.1.0 export (emitting folder `tags`, JSON & YAML with `0o600` atomic writes), and offline official-schema verification in tests.

## 10. Crates and native dependencies

### Key runtime crates (`Cargo.toml`)

| Crate                                                                                   | Configuration                                                                                                                   | Role                                                                                                                |
| --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `gpui-kit`                                                                              | `0.11.0`, `default-features = false`, features `component`, `assets`, `syntect`                                                 | Wayland-only GPUI runtime, styled desktop components, bundled Lucide icons, `syntect` highlighting                  |
| `reqwest`                                                                               | `0.13.5`, `default-features = false`, features `brotli`, `deflate`, `gzip`, `multipart`, `rustls`, `stream`, `zstd`             | HTTP/HTTPS client with streaming decompression, multipart uploads, and response bodies                              |
| `tokio`                                                                                 | `1.53.1`, features `macros`, `rt`, `sync`, `time`                                                                               | Per-request current-thread async runtime, timeout, and oneshot cancellation                                         |
| `rusqlite`                                                                              | `0.40.2`, `default-features = false`, feature `bundled`                                                                         | Embedded SQLite storage without a system SQLite requirement                                                         |
| `serde` / `serde_json` (`preserve_order`) / `serde-saphyr`                              | `1.0` / `1.3.0`                                                                                                                 | Domain serialization, streaming JSON validation, order-preserving JSON & pure-Rust budgeted YAML 1.2 parsing/export |
| `uuid`, `url`, `shell-words`, `mime_guess`, `percent-encoding`, `roxmltree`, `html5gum` | locked in `Cargo.lock`                                                                                                          | IDs, URL parsing, shell-free cURL tokenization, MIME inference, URL decoding, XML/HTML parsing and formatting       |

### Development-only crates

- `gpui-kit` with `test-support`: headless `#[gpui_kit::test]` UI integration testing without X11 or a display server.
- `jsonschema`: offline validation of Postman exports against the vendored v2.1 Draft 4 schema.
- `tokio` (`full`): async local-server test helpers.

### Native Linux build/runtime libraries

Wayland-only (no X11/XCB):

- Arch Linux: `wayland`, `libxkbcommon`, `fontconfig`, `freetype2`, `pkgconf` (plus `xdg-desktop-portal` at runtime)
- Debian / Ubuntu: `libwayland-dev`, `libxkbcommon-dev`, `libfontconfig1-dev`, `libfreetype-dev`, `pkg-config` (plus `xdg-desktop-portal` at runtime)
- Fedora: `wayland-devel`, `libxkbcommon-devel`, `fontconfig-devel`, `freetype-devel`, `pkgconf-pkg-config` (plus `xdg-desktop-portal` at runtime)

## 11. Testing architecture and verification gates

- **Library unit tests (`src/*.rs`):** validation, `CollectionSession`, cURL/Postman conversion, body formatting, response classification/decoding/downloads, local HTTP behavior.
- **Storage tests (`src/storage/tests.rs`):** temporary SQLite databases verifying transactions, cascades, lazy reads, persistence across reopen, and minimal saves.
- **Integration & regression tests (`tests/`):** `postman_interoperability.rs` (schema + loopback wire parity) and `allocation_regressions.rs` (tracking allocator enforcing zero payload-sized copies in hot paths).
- **Headless GPUI UI tests (`src/views/tests.rs`, `src/views/folding.rs`, & `src/store.rs`):** Pure unit tests for folding and UI helpers plus `#[gpui_kit::test]` (`gpui-kit/test-support`) integration tests mounting `WorkspaceView` against temporary SQLite databases without requiring a display server or X11 — covering collection/request CRUD persistence, sidebar Enter/blur search, stacked/side-by-side layout toggling, all six body modes, single-undoable-edit formatting, language-aware code folding, response `Ctrl+F` search with automatic fold reveal, cURL import/export, in-flight request cancellation, flush-on-close, and end-to-end loopback HTTP request/response display and SQLite persistence.

Standard verification gates:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
```

## 12. Where to make a change

| Desired change                                                    | Primary location                                                        | Often also touches                                                               |
| ----------------------------------------------------------------- | ----------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| Add/change an HTTP method or validation rule                      | `src/models.rs`, `src/config.rs`                                        | `net.rs`, `request_pane.rs`, `curl.rs`, `postman.rs`                             |
| Add/change a request body mode                                    | `src/models.rs`, `src/views/request_pane.rs`                            | `net.rs`, `storage/`, `curl.rs`, `postman.rs`, tests                             |
| Change send/cancel, autosave, or collection workflow policy       | `src/store.rs`, `src/session.rs`                                        | `views/workspace.rs`, `views/tests.rs`                                           |
| Change header bar, sidebar, request editor, or response inspector | `src/views/{header,sidebar,request_pane,response_pane}.rs`              | `views/workspace.rs`, `views/tests.rs`                                           |
| Change editor code folding or context menus                       | `src/views/folding.rs`                                                  | `views/request_pane.rs`, `views/response_pane.rs`, `views/mod.rs`                |
| Add a modal dialog or XDG file picker                             | `src/views/dialogs.rs`                                                  | `views/workspace.rs` or `views/request_pane.rs`                                  |
| Change HTTP transport or response classification/downloads        | `src/net.rs`, `src/response.rs`                                         | `models.rs`, `views/response_pane.rs`                                            |
| Change SQLite schema or persistence queries                       | `src/storage/schema.rs`, `src/storage/mod.rs`                           | `src/storage/tests.rs`                                                           |
| Change cURL, Postman, or OpenAPI/Swagger interchange              | `src/curl.rs`, `src/postman.rs`, `src/openapi.rs`, `src/interchange.rs` | `tests/{postman,openapi}_interoperability.rs`, `views/{import,export}_dialog.rs` |
