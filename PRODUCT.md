# Pakpos product specification

Status: Approved for implementation on 2026-09-07. The native SQLite storage
direction was approved on 2026-09-09. The UI stack transitioned from GTK4/libadwaita
to GPUI (`gpui-kit`, Linux Wayland-only) on 2026-11-27.

## Implementation progress

The core HTTP workflow, multipart uploads, response classification/downloads, cURL
sharing, JSON/XML/plain-text source editing, autosaved flat SQLite collections, and
Postman v2.1 import/export are implemented on top of GPUI (`gpui-kit` with
`component`, `assets`, and `syntect` features). Collection UI includes creation and
selection, request search, and request creation, duplication, renaming, and confirmed
deletion. Request details load on selection; clean inactive details are released while
unsaved edits are retained.

Domain models, `CollectionSession`, SQLite storage, HTTP networking, response
classification, cURL/Postman conversion, and body formatting remain GPUI-independent in
`src/lib.rs`. The desktop shell uses an idiomatic GPUI architecture: `Entity<WorkspaceStore>`
coordinates collections, requests, responses, and background tasks, while modular
`Render` view entities in `src/views/` observe the store and emit user actions.
Allocation work shares immutable `Arc<Request>` payloads across save snapshots and
reduces validation/export/response copies. Measurements and historical allocation notes
are recorded in the [allocation audit](docs/memory-allocation-audit.md).

Request and response code editors use `gpui-kit`'s `Editor` with `syntect` syntax
highlighting, line numbers, 2-space soft tabs, single-step undoable formatting,
language-aware code folding (JSON objects/arrays, XML/HTML tags, CSS/JS blocks, and
plain-text indentation, via gutter chevrons, inline fold badges, context menus, and
`Ctrl+Alt+Left`/`Right` shortcuts), response `Ctrl+F` search with automatic fold reveal,
and system light/dark theme synchronization.

Postman interoperability coverage uses a representative v2.1 fixture and a vendored
copy of the official schema. It verifies folder flattening, supported-field round
trips, ignored Postman-only behavior, export schema validity, and equivalent JSON
and multipart requests against a local HTTP server before and after export.

The opt-in storage performance harness measures isolated release-mode operations
against 100 collections and a 1,000-request collection. Initial runs record stable
statement counts, timings, and peak RSS in
[storage performance verification](docs/storage-performance.md).

Headless UI integration tests run via `#[gpui_kit::test]` (`gpui-kit/test-support`)
without requiring X11 or a display server, covering collection/request CRUD persistence,
all six body modes, single-undoable-edit formatting, language-aware code folding,
response `Ctrl+F` search with automatic fold reveal, cURL import/export, and live
loopback HTTP request/response display and SQLite persistence.

Remaining release work:

- Import a representative export into the Postman desktop application and verify
  its requests against the local server; automated fixture, schema, and Pakpos
  round-trip coverage is complete.
- Measure GPUI release-build peak and settled RSS for idle, everyday use,
  1 GiB transfers, and repeated requests against the budgets below.
- Perform a manual Wayland desktop pass covering light/dark appearance switching,
  XDG Desktop Portal file pickers, keyboard navigation, and 900 × 600 layout checks.

## Purpose

Pakpos is a minimal desktop HTTP API testing tool: the convenience of a GUI around
curl-style requests, with local collections. A user should be able to enter a URL,
configure a request, send it, inspect the result, and save requests for later without
creating an account or connecting to a hosted service.

**Low memory usage on Linux is a primary product goal and the reason Pakpos exists.**
The owner reports Postman consuming almost 2 GB of memory in their workflow. This
is motivation from their experience, not a measured universal Postman baseline.
Pakpos should make everyday API testing practical with a small memory footprint
through a native Rust and GPUI application. Minimalism applies to resource consumption
as well as the visible feature set; a small-looking UI alone does not meet this goal.

Keep the initial release focused on this workflow. Do not add features simply
because Postman provides them. “A wrapper for curl” describes the product experience;
it does not require invoking the curl executable.

## Required technology and project direction

- Use Rust, edition 2024, and continue the existing Cargo project.
- Use GPUI via `gpui-kit` (Linux Wayland-only, with `component`, `assets`, and `syntect`
  features) for the desktop UI. GPUI supersedes the earlier GTK4/libadwaita and Iced
  guidance. Do not introduce a web-based UI or re-introduce X11/GTK dependencies.
- Use embedded SQLite as Pakpos's native collection store. SQLite runs in-process;
  do not introduce a database server or one file per request. Postman JSON is an
  interchange format, not Pakpos's working storage format.
- Run as a native Linux desktop application. Do not embed Electron, Chromium, a
  WebView, or a browser-based editor, including for JSON editing or HTML responses.
- Use `gpui-kit`'s native styling and synchronize automatically with the system
  light/dark appearance (`Theme::sync_system_appearance`). Adjust spacing, sizing, and
  typography where useful.
- The project separates GPUI-independent domain models, session logic, HTTP/response
  adapters, and SQLite storage (`src/lib.rs`) from the GPUI application model
  (`src/store.rs`) and composable views (`src/views/`).
- Pakpos supports Linux Wayland desktop only. Follow Linux and XDG conventions directly
  (including XDG Desktop Portal file pickers); do not add Windows or macOS compatibility
  branches or packaging.

The concrete defaults below resolve unspecified behavior for the initial implementation.
They can be changed through owner review; agents should otherwise implement them consistently.

## Memory efficiency requirements

Treat memory usage as a release criterion, not an optimization deferred until after
feature completion. Native GPUI rendering is an architectural choice supporting this goal;
agents must measure the resulting application rather than assume it is lightweight.

The following are the initial engineering budgets. They were not measurements of
the scaffold that preceded implementation:

| Scenario | Target |
| --- | --- |
| Fresh launch, empty editor, idle for 10 seconds | At most 200 MiB resident memory |
| Collection of 100 requests, each with at most 10 KiB of body/header data; editing JSON and displaying a response of up to 1 MiB | At most 200 MiB resident memory, including request execution peaks |
| Streaming a 1 GiB binary download or multipart file upload | At most 50 MiB additional peak resident memory above the same session's pre-transfer baseline |

Measure a release build on a documented Linux reference environment. Record the
distribution, Wayland compositor/desktop session, GPU/Vulkan driver, hardware, build
revision, fixtures, and measurement tool. Sample resident memory (RSS) throughout each
scenario and include any application-owned child processes; do not substitute executable
size or virtual address space for resident memory. Report peak and settled usage across at
least three runs. These are absolute Pakpos targets and do not require installing Postman
or reproducing the owner's reported usage.

Implementation constraints:

- Stream file uploads and downloads with bounded buffers; do not load entire files
  into memory. Increasing transfer size must not cause proportional memory growth.
- Enforce the response preview limit before building a full string, JSON parse tree,
  or editor text buffer. Avoid retaining redundant raw, formatted, and widget copies
  where possible, and release temporary parsing/formatting allocations promptly.
- Persist at most the latest eligible response for each request in SQLite so
  switching requests restores its response without retaining response bodies in an
  application cache. Store empty and in-memory text responses only; never persist
  downloads, blobs, or file-backed text previews. Replace the row on a new send and
  delete it through the request's foreign-key cascade. Release abandoned tasks and
  transfer buffers after completion or cancellation. Response data must never enter
  Postman exports.
- Keep JSON editing native; do not introduce a language server or browser runtime.
- Avoid unbounded caches, background services, and duplicate collection models.
  Load collection and request-list metadata without eagerly loading every request body.
  Load the active request on demand, and do not keep the full imported Postman
  document after converting its supported requests.
- Verify repeated use: run 100 sequential requests returning a 1 MiB body, replacing
  the response each time. Compare settled memory after the first 10 requests and
  after the final request; investigate growth above 20 MiB and any continuing upward
  trend. Allow allocator reuse rather than requiring exact return to startup RSS.

If a budget is missed, profile allocations and resolve the cause before calling the
release complete. Document the measurements and any proposed budget adjustment for
owner review; do not silently weaken limits or remove required features to meet them.

## Initial scope

| Area | Required capability |
| --- | --- |
| Requests | GET, POST, PUT, PATCH, DELETE, HEAD over HTTP and HTTPS |
| Headers | Editable, ordered headers with enable/disable controls |
| Request body | None, JSON, XML, application/x-www-form-urlencoded, text/plain, and multipart/form-data with text and file fields |
| Responses | Headers and readable body, with validation and transport errors shown as toasts |
| Response formats | JSON, XML source, plain text, HTML source, and automatic file downloads |
| Collections | Create, name, organize, autosave locally, and reopen saved requests |
| Interoperability | Import and export Postman Collection v2.1 JSON; copy and paste cURL commands |

Out of scope: Pakpos accounts, sign-in, cloud storage, synchronization, real-time
collaboration, workspaces for teams, billing, telemetry, authentication helpers
(OAuth flows, token generation, etc.), scripts, automated test assertions, runners,
environments, variable substitution, mock servers, API documentation generation,
GraphQL-specific tooling, WebSockets, request history, and plugin systems.

Users must still be able to test authenticated APIs by manually entering headers
such as `Authorization: Bearer …`, `Cookie`, or an API key. There is no persistent
cookie jar or automatic authentication workflow in the initial release.

## Request workflow

1. Start with an empty request or select a saved request from a collection.
2. Select a method and enter an absolute `http://` or `https://` URL. Query parameters
   are edited directly in the URL; a separate query editor is unnecessary.
3. Edit headers and optionally choose a body mode.
4. Select Send. Display an in-progress state and provide Cancel.
5. Show the response or an actionable error toast. Allow editing and sending again.
6. When editing a request in a collection, persist changes automatically. Sending a
   scratch request does not require creating a collection.

### cURL sharing

Allow copying the current request as a shell-safe cURL command containing the URL,
explicit method, enabled headers, and selected body. Manually entered authorization
values are included because they are part of the request; copying is always an
explicit user action.

Allow pasting a cURL command from the system clipboard into the current editor. Parse
the command as data and never execute it through a shell. Populate all behavior that
Pakpos supports, preserve repeated headers and request body text, and leave the current
editor unchanged if parsing or validation fails. Reject unsupported options when
ignoring them could alter the request. Harmless output-only options may be ignored;
disclose ignored redirect behavior because Pakpos does not follow redirects.

### Request rules

- Support every listed method explicitly, preserving the selected method.
- Reject missing/invalid URLs and unsupported schemes before sending. Preserve URL
  query parameters and their order; do not silently rewrite user values.
- Header rows contain an enabled checkbox, name, value, and remove action. Users
  can add rows. Preserve ordering and duplicate names where the transport permits.
- Ignore a completely empty header row. Report invalid enabled headers, including
  missing names or embedded newlines, before sending. Empty values are allowed.
- Send only enabled headers. Treat names case-insensitively when checking conflicts.
- Do not hide or replace manually supplied authorization values.
- Move a copy of the current `Request` into the Send worker. Later edits must not
  change an in-flight request. Permit one in-flight request in the window for the
  initial release.
- Default to a 30-second total timeout, including response transfer. Cancellation
  and timeout must stop ongoing work and leave the editor usable.
- Verify HTTPS certificates. Do not include a TLS verification bypass in this release.
- Display redirect responses directly; do not automatically follow redirects in
  the initial release. Do not automatically retry requests.
- HTTP error statuses such as 400 or 500 are valid responses, not transport failures.
  Distinguish validation, DNS, connection, TLS, timeout, cancellation, and disk errors.

### Body modes

**None:** Send no body and add no body-related Content-Type automatically.

**JSON:** Provide a multiline plain text editor using a monospace font. Validate
nonempty JSON before sending and point out invalid input. Any valid JSON value is
allowed, including arrays and scalar values. Send the editor's UTF-8 text unchanged;
do not reformat it when sending. Add `Content-Type: application/json` unless the user
supplies an enabled Content-Type header.

The JSON editor uses `gpui-kit`'s `Editor` with `syntect` JSON syntax highlighting.
It shows line numbers, uses 2-space soft-tab indentation, supports language-aware code
folding, and adds no Pakpos-specific completion or pair-deletion handling.
Pasting or loading JSON preserves the supplied text.
An icon button at the editor's bottom-right formats JSON on demand using the
editor's indentation width. Formatting changes only whitespace outside strings,
preserving key order, duplicate keys, and numeric and string spellings. It is one
undoable edit and requests autosave. Invalid JSON stays unchanged and displays
the parse error. The button is disabled for an empty body.

**XML:** Provide the same multiline `gpui-kit` `Editor` experience using `syntect`
XML syntax highlighting and tag-aware code folding. Preserve and send the UTF-8 source unchanged
with `Content-Type: application/xml` unless the user supplies an enabled
Content-Type header. Do not require well-formed XML before sending.
Provide the same small format icon at the editor's bottom-right. Formatting
requires well-formed XML and indents element-only content while retaining raw
attributes, namespace prefixes, entities, comments, declarations, and CDATA.
Preserve mixed text/element content and subtrees with `xml:space="preserve"`.
Malformed XML stays unchanged and displays its parse error. Formatting is one
undoable edit and requests autosave.

**Form URL Encoded:** Provide ordered rows with an enabled checkbox, key, value,
and remove action. Allow repeated and empty keys or values, ignore blank placeholder
rows, and encode enabled rows as `application/x-www-form-urlencoded` only when
sending.

**Multipart:** Provide ordered rows with an enabled checkbox, field name, text/file
type, value or file picker, and remove action. Allow repeated field names and empty
text values. Require a name for enabled nonempty rows and a readable file for every
enabled file row. Ignore blank placeholder rows. Support multiple files by adding
multiple file rows, including rows with the same name. Generate the multipart
boundary through the HTTP library. Block sending with a clear correction message
if a manually enabled Content-Type conflicts with generated multipart framing;
do not silently send an invalid boundary. Include file names and use an appropriate
MIME type when known, otherwise `application/octet-stream`.

**Plain Text:** Provide a multiline `gpui-kit` `Editor` with a monospace,
theme-aware presentation, line numbers, 2-space soft-tab indentation,
indentation-based code folding, and undo/redo support.
Do not apply JSON syntax validation or a JSON language definition. Send
the UTF-8 source unchanged with `Content-Type: text/plain` unless overridden.
The format button detects JSON or XML and uses the corresponding formatter.
Other plain text remains unchanged and shows a message explaining the supported
formats. Formatting does not switch the body mode or its Content-Type.

Body selection is independent of method; do not silently discard a configured body.
Changing modes must retain edits during the current editing session, but only the
selected mode is sent and saved. Multipart file contents are read when sending and
are never embedded in the collection database or Postman exports.

## Response behavior

Show response headers and the readable or downloaded body in the response tabs.
Associate each retained response with its request UUID and restore it when that
request becomes active. A request without a retained response shows an empty response
area; a late completion must update only the request that originated it.
Above the tabs, show the HTTP status code and reason, elapsed response time with an
adaptive unit (milliseconds, seconds, minutes, hours, days, or weeks), and response
body size with an adaptive unit from bytes through exabytes.
Present validation, transport, and disk failures as transient, dismissible toasts
rather than reserving permanent response space for a status label. Preserve repeated
response headers. A HEAD response or response with no body shows a clear empty state
without trying to parse JSON or creating an empty download.

Classify the body using Content-Type without case sensitivity and ignoring parameters:

| Response | Display/action |
| --- | --- |
| `application/json` or a subtype ending in `+json` | Pretty-print valid JSON |
| `application/xml` or a subtype ending in `+xml` | Display XML source as highlighted text |
| `text/plain` or other `text/*` except HTML | Display selectable plain text |
| `text/html` or `application/xhtml+xml` | Display HTML source; indent complete single-line bodies |
| `Content-Disposition: attachment` with a nonempty body | Automatically save as a file, regardless of media type |
| Other media types | Automatically save as a file |
| Missing Content-Type | Display valid UTF-8 without binary control bytes as text; otherwise save as a file |

Malformed JSON must remain visible as raw text with a parse-error indication.
Honor a supported declared text charset, default to UTF-8, and disclose decoding
replacement or an unsupported charset. Never render HTML in a browser engine,
execute scripts, fetch embedded assets, or automatically open downloaded files.
Provide a simple way to copy displayed response text.
For complete single-line HTML, insert line breaks and indentation around block
elements. Preserve original tags, attributes, entities, inline text spacing,
scripts, styles, and preformatted text. Retain the unmodified decoded source for
persistence. Already multiline HTML stays as supplied. Fall back to raw source
when formatting exceeds the preview byte budget or nesting limit.

Keep memory bounded: stream binary responses to disk. Limit the text preview to
5 MiB of decoded body bytes; if exceeded, preserve the full body in Downloads and
show a labeled truncated raw preview and saved path. Do not attempt to pretty-print
truncated JSON or HTML. Keep the UI responsive during large responses.

### Automatic downloads

- Resolve the user's OS-configured Downloads directory rather than assuming an
  English `~/Downloads` path. If no configured location exists, use the home
  directory's `Downloads` subdirectory and create it when possible.
- Prefer a filename from Content-Disposition, then the final URL path segment, then
  a generated name such as `pakpos-response-<timestamp>` with an extension inferred
  from media type when possible.
- Treat server filenames as untrusted: remove path components, traversal sequences,
  invalid characters, and reserved names. The output must stay inside Downloads.
- Never overwrite an existing file silently. Use a unique suffix and collision-safe
  file creation.
- Write to a temporary partial file and finalize only on successful completion.
  Remove partial files on cancellation or failure.
- Show download completion and the full saved path in the response area. On a disk
  error, retain available response metadata and report that saving failed; never
  claim the download succeeded.

## Collections and local persistence

A collection is a named, ordered group of saved requests. Support creating and
renaming collections; adding, renaming, editing, duplicating, and removing requests;
and reopening saved collections. Each collection contains requests directly in a
flat list; folders and parent relationships are not supported. Preserve request order.

Use one application-managed embedded SQLite database as Pakpos's native working
store. Resolve it through the platform user-data directory; on Linux this is
`$XDG_DATA_HOME/pakpos/pakpos.sqlite3` when `XDG_DATA_HOME` is an absolute path,
otherwise `~/.local/share/pakpos/pakpos.sqlite3`. Create the parent directory when
needed and restrict access to the current Linux user.
Do not store each collection or request as a separate filesystem file, and do not
scan a directory tree to reconstruct application state.

Store collections, ordered request metadata, request data, ordered headers, and
ordered multipart fields as addressable records. Collections and nodes use stable,
persisted identifiers such as UUIDs; display names need not be unique and must not
serve as identifiers. The exact normalized schema is an implementation detail, but
it must allow one request to be updated without serializing or rewriting unrelated
collections or request bodies.

Pakpos is unpublished: initialize the current schema directly in a transaction,
without schema versions, migrations, or backward compatibility with older development
databases. Recreate outdated local development databases when the schema changes.
A failed initialization, unreadable database, or integrity error must be reported without
deleting, recreating, or silently replacing the user's database. Use SQLite
transactions and durability guarantees for multi-record changes. Do not add an
external database service, implicit cloud backup, or synchronization.

Define the actions consistently:

- **New collection:** Open a modal containing a required collection-name input and
  a Create Collection button that remains disabled while the trimmed name is empty.
  A successful confirmation creates the collection in the native database and makes
  it the active collection immediately.
- **Open collection:** Select a saved collection from the header collection
  dropdown. Do not interpret this action as opening a Postman JSON file.
- **Import Postman collection:** Parse and validate an external v2.1 JSON file, then
  commit it atomically as a new native collection. Never modify the source file as a
  consequence of importing it.
- **Export Postman collection:** Write a snapshot, including current edits, to a
  user-chosen `.postman_collection.json` destination. Export does not change the
  native collection's identity or autosave state.

Support one open collection and one active request editor at a time. Request edits
update the in-memory collection and autosave without a timer-based debounce. Persist
free-text edits when their input loses focus. Persist discrete changes immediately,
including method/body-mode selection, enabled-state toggles, row addition/removal,
file selection, creating, duplicating, renaming, and confirming deletion of a request.
Before switching collections or closing, flush pending collection changes without a
manual confirmation prompt. Confirm deletion of a request. No recent-file system is required.

Persist request names, methods, URLs, ordered headers and enabled states, selected
body mode, textual body source, URL-encoded fields/enabled states, multipart
fields/types/enabled states, and file references.
Persist only the latest eligible response for each request: metadata, ordered headers,
notices, and an empty or in-memory text body. Do not persist binary bodies, downloaded
contents, or file-backed text previews. On Postman import, resolve a relative
multipart file reference against the imported file's directory and retain enough
source context to target the same file later. On export to another directory, rebase
file references when possible so they continue to identify the same files.
File references are not portable attachments; explain this and allow users to
reselect missing files before sending.

Autosave only records changed by the operation and commit all related changes together.
A failed autosave must leave the last committed collection intact, keep current edits
in memory, report the error, and retry after a later edit or explicit transition.
Confirm before overwriting a separately selected Postman export
destination. Report malformed imports, unsupported versions, invalid structure,
database failures, initialization failures, and permissions errors without replacing
current in-memory work or corrupting committed data.

The SQLite database and Postman exports contain plaintext request values, including
manually entered secrets. Mention this briefly in collection persistence and export
help, restrict native storage permissions where possible, and never log those values.

### Storage performance requirements

- Listing collections reads collection metadata only. It must not deserialize all
  request headers, bodies, or multipart fields.
- Opening a collection loads the ordered request list needed by the sidebar,
  but request details are loaded on selection. Keep only the open collection's
  necessary metadata and active editing state in memory.
- Saving an edited request updates that request and its dependent ordered rows in a
  transaction; it must not rewrite unrelated requests or collections.
- Index the relationships and ordering fields used to list collections, build a
  collection request list, and fetch an active request. Avoid unbounded application caches;
  rely on bounded SQLite behavior and measured queries.
- Keep database work off the GPUI foreground thread. A large collection, import, export,
  initialization, or durability sync must not freeze the interface.
- Add storage benchmarks or instrumentation for listing 100 collections, opening a
  1,000-request collection, selecting requests, and saving one edited request. Record
  timings and peak memory on the documented reference environment before release;
  investigate query-count or memory growth that scales with unrelated request bodies.

## Postman interoperability contract

Target **Postman Collection v2.1.0** for import and export, using its published
schema as the interchange contract. It is not the native database schema. Exports
set `info.name` and `info.schema`, and serialize requests directly under `item`. See
the [official v2.1 schema documentation](https://schema.postman.com/json/collection/v2.1.0/docs/index.html).

The supported mapping includes request names, the six methods,
URLs represented as strings or structured objects, headers and disabled flags,
raw JSON/XML/plain-text bodies, URL-encoded forms, and form-data text/file entries.
Export JSON and plain text as `raw`, URL-encoded bodies as `urlencoded`, and
multipart as `formdata`. Preserve effective
query strings, repeated fields, ordering, and disabled flags across round trips.
Normalize structured URLs without dropping query entries or changing escaping.
Flatten imported folders into the collection request list in source order. Export
requests at the collection root; folder structure and folder-only metadata do not
round-trip.

Compatibility is for the supported request subset, not the entire Postman runtime.
Imports may include authentication configuration, scripts, variables, unsupported
methods, or other body modes. Ignore and discard Postman-only behavior and unknown
fields rather than storing a second compatibility model. Do not execute scripts,
resolve variables, or apply Postman authentication. Skip requests whose HTTP method
Pakpos does not support. Import a supported request with no body when its body mode
is unsupported.

Parse and validate imports fully before changing application state, then apply
native persistence in one transaction before activating the imported collection.
Reject other collection
versions with a message asking the user to export v2.1. A failed import must neither
change the open collection nor partially populate the database. Do not claim
compatibility with every Postman feature.

## Minimal interface

- A native window with a compact collection sidebar and main request/response area.
- Center the saved-collection dropdown in the header. Put New Collection, Import
  Postman, and Export Postman in the collection menu on the header's left side. Do
  not show a persistent collection-name input. Attach cURL copy/paste actions to the
  Send control as a compact drop-down menu.
- Place a request-name search input above the request list. Apply its filter only
  when the user presses Enter or the input loses focus; do not add a submit button.
- Do not show persistent Duplicate, Remove, or request-name input controls.
  A compact `+` button beside the search bar (along with `Ctrl+Shift+N` and
  right-clicking empty request-list space) offers **New HTTP Request**, creating a
  request named `HTTP Request` with method GET. Right-clicking a request offers
  **Duplicate**, **Delete**, **Rename**, and **Copy as cURL**. Delete requires
  confirmation, and Rename uses a focused dialog rather than a persistent input.
- Request area: method selector, URL entry, and Send/Cancel control on one row;
  Headers and Body sections below. Body mode controls expose only relevant inputs.
- Response area: Body and Headers views, empty states, `Ctrl+F` search, code folding
  on the body, and download results when applicable. Show errors as overlay toasts.
- Use resizable panes and scrollable editors instead of a dense dashboard. The UI
  should remain usable at approximately 900 × 600 without clipping core controls.
- Use standard `gpui-kit` components, labels, focus behavior, XDG Desktop Portal file
  dialogs, and system light/dark theme styling. Monospace text is appropriate for URLs,
  bodies, and header values.
- Ensure keyboard access, accessible control labels, visible focus, and messages
  that do not rely on color alone. Support `Ctrl+Enter` to send, `Ctrl+O` to focus the
  header collection dropdown, `Ctrl+N` / `Ctrl+Shift+N` to create collections/requests,
  `Ctrl+F` to search the response viewer, and `Ctrl+Alt+Left`/`Right` (plus `Shift` for
  all) to fold/unfold editor sections when no modal dialog is active.

## Guidance for implementation agents

After product approval, inspect the repository and implement in small coherent steps.
Separate request/collection models, HTTP execution, response classification and
downloads, native SQLite persistence, Postman conversion, `WorkspaceStore` (`src/store.rs`),
and GPUI views (`src/views/`). Keep models, database initialization, persistence
operations, and conversion logic testable without a display server, and test UI
workflows headlessly with `#[gpui_kit::test]`. Prefer mature, focused Rust libraries
for HTTP and embedded SQLite; use direct APIs rather than building shell command strings.
Select dependencies deliberately and record native build prerequisites in the
implementation README.

Keep network and SQLite/file work off the GPUI foreground thread (SQLite/file work on
`cx.background_executor().spawn(...)`, HTTP transfers on a dedicated `"pakpos-http"`
worker thread bridged back via `tokio::sync::oneshot`). Update GPUI entities on the
foreground thread and associate results with their originating request so stale results
cannot replace another request's response. Hold owned `Task<()>` and `Subscription`
handles on owning entities so teardown cleans up automatically. Avoid panics for user
input, HTTP failures, and filesystem failures.

Suggested sequence:

1. GPUI shell, models, method/URL editor, and basic request/response flow.
2. Header and body editing, multipart upload, cancellation, and error states.
3. Response classification, bounded previews, and automatic downloads.
4. Collection editing, native SQLite persistence, and Postman import/export.
5. Interoperability fixtures, integration checks, memory profiling against the budgets,
   accessibility pass, and build docs. Measure memory from the first working GPUI shell
   onward so regressions are caught while each feature is introduced.

Do not add deferred features or start implementation until the owner approves this
specification. Implementation decisions must not expand the product scope silently.

## Acceptance and verification

The initial release is complete when the following are demonstrated:

- Each supported method reaches a local test server with the expected URL, enabled
  headers, and body. HEAD correctly displays no response body.
- Manual Authorization headers reach the server unchanged; disabled headers do not.
- JSON scalars/objects/arrays send correctly; malformed JSON is reported before send.
- JSON editing uses `syntect` JSON highlighting in `gpui-kit`'s `Editor`, shows line
  numbers and 2-space soft tabs, supports code folding, and does not install custom
  completion or pair-deletion handling.
- Multipart text, repeated names, and file bytes arrive correctly; missing files and
  Content-Type conflicts give actionable errors.
- JSON, text, HTML source, malformed JSON, empty responses, 4xx/5xx, binary responses,
  attachment responses, and oversized text follow the specified presentation rules.
- Automatic downloads land in the resolved Downloads directory, preserve exact body
  bytes, resist path traversal, avoid collisions, and clean up partial transfers.
- The UI stays responsive during a slow request or large transfer. Cancel and timeout
  work, and failures do not erase request edits or misattribute response results.
- Multiple collections saved into native SQLite storage and reopened after an
  application restart retain their identities, ordering, and supported
  request data. Autosaving one edited request does not rewrite unrelated request bodies.
- Autosave and failed database writes behave as specified. Transaction
  rollback, failed schema initialization, and an unreadable/corrupt database do not
  silently erase or replace previously committed data.
- A representative Postman v2.1 fixture flattens nested folders into requests in
  source order, with structured URLs,
  disabled headers, JSON, and multipart files. Supported values survive a round trip.
- Exports validate against the v2.1 schema and can actually be imported into Postman;
  representative supported requests behave equivalently against a local test server.
- Postman-only behavior is ignored on import, unsupported methods are skipped, and
  unsupported body modes become empty bodies. Invalid imports preserve current work.
- Collection listing and request selection follow the lazy-loading and storage
  performance requirements without blocking the GPUI foreground thread.
- System light/dark appearance sync (`Theme::sync_system_appearance`) and keyboard
  navigation remain usable across all panes and dialogs.
- Release-build memory measurements meet the documented idle, everyday-use, and
  large-transfer budgets. Repeated requests demonstrate stable memory reuse without
  accumulating responses or tasks. Record results and investigate regressions.

Use focused unit tests for models, database initialization and transactions, Postman
conversion, classification, and filename handling; use a temporary SQLite database
for persistence tests, a local HTTP server for integration tests without depending
on public APIs, and `#[gpui_kit::test]` for headless UI integration tests.
Run `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
`cargo test`, and `cargo build --release`. Include a manual Wayland desktop pass and
actual Postman desktop import checks; schema validation alone does not prove
interoperability. Report any unverified acceptance criteria explicitly.
