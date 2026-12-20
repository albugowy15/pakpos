//! GPUI application model owning collections, active request/response state,
//! layout mode, and serialized async storage and HTTP workflows.
//!
//! [`WorkspaceStore`] is an App-owned GPUI entity (`Entity<WorkspaceStore>`).
//! Views observe it via `cx.observe` and subscribe to typed [`WorkspaceEvent`]
//! notifications via `cx.subscribe`. All SQLite, filesystem, and HTTP work runs
//! off the UI thread on GPUI's background executor (or a dedicated HTTP worker
//! thread); SQLite connections are opened per task and never cross threads.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::{Context, EventEmitter, SharedString, Task};
use pakpos::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary, RequestSummary},
    curl::{from_command, to_command_with_variables},
    interchange::{
        self, ExportFormat, ExportOptions, ImportOptions, ParsedSpec, SpecFormat, TextEncoding,
    },
    models::{BodyMode, Request},
    net::{ResponseData, execute},
    session::CollectionSession,
    storage::{CollectionStore, CollectionWrite, StorageError},
    variables::{
        CollectionVariable, SecretResolutionMode, VariableEdit, apply_variable_edit,
        resolve_request_in_place,
    },
};
#[cfg(test)]
use pakpos::{config::SPEC_IMPORT_MAX_BYTES, interchange::ImportSourceContext};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Selects which SQLite database [`WorkspaceStore`] opens in background tasks.
#[derive(Debug, Clone, Default)]
pub enum StoreTarget {
    #[default]
    Default,
    #[cfg(test)]
    Path(PathBuf),
}

impl StoreTarget {
    fn open(&self) -> Result<CollectionStore, StorageError> {
        match self {
            Self::Default => CollectionStore::open_default(),
            #[cfg(test)]
            Self::Path(path) => CollectionStore::open(path),
        }
    }
}

/// Typed events emitted by [`WorkspaceStore`] for subscribed views.
#[derive(Debug, Clone)]
pub enum WorkspaceEvent {
    CollectionsUpdated,
    CollectionOpened,
    VariablesUpdated,
    FolderCreated(Uuid),
    LayoutChanged,
    RequestActivated(Option<Arc<Request>>),
    ResponseUpdated,
    Toast {
        message: SharedString,
        is_error: bool,
    },
    CopyToClipboard {
        text: String,
        toast: SharedString,
    },
    OpenCreateCollectionDialog,
    ReadyToClose,
}

/// Input for an asynchronous collection import executed by [`WorkspaceStore`].
#[derive(Debug, Clone)]
pub enum ImportCollectionRequest {
    #[cfg(test)]
    File(PathBuf),
    Prepared {
        spec: Arc<ParsedSpec>,
        options: ImportOptions,
    },
}

/// Parameters for an asynchronous collection export executed by [`WorkspaceStore`].
#[derive(Debug, Clone)]
pub struct ExportCollectionRequest {
    pub destination: PathBuf,
    pub format: ExportFormat,
    pub encoding: TextEncoding,
    pub include_secrets: bool,
}

/// A transition deferred until pending dirty collection edits finish saving.
#[derive(Debug, Clone)]
pub enum PendingTransition {
    CreateCollection,
    LoadCollection(CollectionSummary),
    LoadRequest(Uuid),
    SelectRequest(Uuid),
    SwitchBodyMode(BodyMode),
    SendRequest(Request),
    ImportCollection(ImportCollectionRequest),
    ExportCollection(ExportCollectionRequest),
    CloseWindow,
}

const BUSY_COLLECTION_OP_MESSAGE: &str = "Wait for the current collection operation to finish.";

/// Classifies asynchronous collection tasks so non-blocking background work
/// (autosaving edits or loading a cached response) can defer new user
/// transitions instead of rejecting them with a busy toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionOpKind {
    Autosave,
    LoadResponse,
    Blocking,
}

impl CollectionOpKind {
    const fn is_blocking(self) -> bool {
        match self {
            Self::Autosave | Self::LoadResponse => false,
            Self::Blocking => true,
        }
    }
}

struct ActiveCollectionOp {
    kind: CollectionOpKind,
    _task: Task<()>,
}

struct InFlightRequest {
    generation: u64,
    request_id: Uuid,
    cancel_tx: Option<oneshot::Sender<()>>,
    _task: Task<()>,
}

impl Drop for InFlightRequest {
    fn drop(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }
}

struct CollectionListData {
    collections: Vec<CollectionSummary>,
    most_recently_opened: Option<CollectionSummary>,
}

struct LoadedRequestData {
    request: CollectionRequest,
    response: Option<ResponseData>,
}

struct ImportedCollectionData {
    collection: CollectionSummary,
    folders: Vec<FolderSummary>,
    summaries: Vec<RequestSummary>,
    variables: Vec<CollectionVariable>,
    first_request: Option<CollectionRequest>,
    format: SpecFormat,
    warnings: Vec<String>,
}

/// Central GPUI state model for a Pakpos window.
pub struct WorkspaceStore {
    target: StoreTarget,
    collections: Vec<CollectionSummary>,
    session: Option<CollectionSession>,
    session_revision: u64,
    active_response: Option<(Uuid, ResponseData)>,
    side_by_side: bool,
    request_generation: u64,
    in_flight: Option<InFlightRequest>,
    collection_op: Option<ActiveCollectionOp>,
    autosave_pending: bool,
    pending_transition: Option<PendingTransition>,
}

impl EventEmitter<WorkspaceEvent> for WorkspaceStore {}

impl WorkspaceStore {
    pub const fn new(target: StoreTarget) -> Self {
        Self {
            target,
            collections: Vec::new(),
            session: None,
            session_revision: 0,
            active_response: None,
            side_by_side: false,
            request_generation: 0,
            in_flight: None,
            collection_op: None,
            autosave_pending: false,
            pending_transition: None,
        }
    }

    const fn bump_session_revision(&mut self) {
        self.session_revision = self.session_revision.wrapping_add(1);
    }

    pub const fn session_revision(&self) -> u64 {
        self.session_revision
    }

    pub const fn collections(&self) -> &[CollectionSummary] {
        self.collections.as_slice()
    }

    pub const fn session(&self) -> Option<&CollectionSession> {
        self.session.as_ref()
    }

    pub const fn is_loading_collections(&self) -> bool {
        self.session.is_none() && self.collection_op.is_some()
    }

    pub const fn is_side_by_side(&self) -> bool {
        self.side_by_side
    }

    pub fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        self.side_by_side = !self.side_by_side;
        cx.emit(WorkspaceEvent::LayoutChanged);
        cx.notify();
    }

    pub fn active_collection_id(&self) -> Option<Uuid> {
        self.session.as_ref().map(|session| session.summary().id)
    }

    pub fn active_collection_name(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|session| session.summary().name.as_str())
    }

    pub fn active_collection_request_count(&self) -> usize {
        self.session
            .as_ref()
            .map_or(0, |session| session.request_items().count())
    }

    pub fn active_collection_folder_count(&self) -> usize {
        self.session
            .as_ref()
            .map_or(0, CollectionSession::folder_count)
    }

    pub fn folder_name(&self, folder_id: Uuid) -> Option<&str> {
        self.session
            .as_ref()
            .and_then(|session| session.folder_name(folder_id))
    }

    pub fn folder_request_count(&self, folder_id: Uuid) -> usize {
        self.session
            .as_ref()
            .map_or(0, |session| session.folder_request_count(folder_id))
    }

    pub fn active_request_id(&self) -> Option<Uuid> {
        self.session
            .as_ref()
            .and_then(CollectionSession::active_request)
    }

    pub fn active_response(&self) -> Option<&ResponseData> {
        let active_id = self.active_request_id()?;
        self.active_response
            .as_ref()
            .and_then(|(id, response)| (*id == active_id).then_some(response))
    }

    pub const fn is_request_running(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn is_request_running_for(&self, request_id: Uuid) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|in_flight| in_flight.request_id == request_id)
    }

    pub const fn is_collection_busy(&self) -> bool {
        self.collection_op.is_some()
    }

    const fn is_blocking_collection_op(&self) -> bool {
        matches!(&self.collection_op, Some(op) if op.kind.is_blocking())
    }

    pub fn is_dirty(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(CollectionSession::is_dirty)
    }

    pub fn request_name(&self, request_id: Uuid) -> Option<&str> {
        self.session
            .as_ref()
            .and_then(|session| session.request_name(request_id))
    }

    fn emit_toast(message: impl Into<SharedString>, is_error: bool, cx: &mut Context<Self>) {
        cx.emit(WorkspaceEvent::Toast {
            message: message.into(),
            is_error,
        });
    }

    fn set_active_response(
        &mut self,
        response: Option<(Uuid, ResponseData)>,
        cx: &mut Context<Self>,
    ) {
        self.active_response = response;
        cx.emit(WorkspaceEvent::ResponseUpdated);
    }

    fn run_collection_op<T: Send + 'static>(
        &mut self,
        kind: CollectionOpKind,
        cx: &Context<Self>,
        work: impl FnOnce(StoreTarget) -> Result<T, String> + Send + 'static,
        on_done: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
    ) {
        let target = self.target.clone();
        let bg = cx.background_executor().spawn(async move { work(target) });
        let task = cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |this, cx| {
                this.collection_op = None;
                on_done(this, result, cx);
            });
        });
        self.collection_op = Some(ActiveCollectionOp { kind, _task: task });
    }

    /// Loads collection metadata and opens the last-opened (or first) collection
    /// if no collection is currently open.
    pub fn refresh_collections(&mut self, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        cx.notify();
        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                Ok(CollectionListData {
                    collections: store
                        .list_collections()
                        .map_err(|error| error.to_string())?,
                    most_recently_opened: store
                        .most_recently_opened_collection()
                        .map_err(|error| error.to_string())?,
                })
            },
            |this, result, cx| {
                match result {
                    Ok(list) => {
                        let active_id = this.active_collection_id();
                        let selected = active_id
                            .and_then(|id| list.collections.iter().find(|c| c.id == id).cloned())
                            .or(list.most_recently_opened)
                            .or_else(|| list.collections.first().cloned());
                        this.collections = list.collections;
                        cx.emit(WorkspaceEvent::CollectionsUpdated);
                        cx.notify();
                        if this.session.is_none()
                            && let Some(collection) = selected
                        {
                            this.load_collection(collection, cx);
                            return;
                        }
                    }
                    Err(error) => {
                        Self::emit_toast(error, true, cx);
                        cx.notify();
                    }
                }
                this.drain_pending_collection_work(cx);
            },
        );
    }

    /// Captures the active editor snapshot into the open [`CollectionSession`].
    pub fn capture_active(&mut self, request: Request, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let active_id = session.active_request();
        let method_changed = active_id.is_some_and(|id| {
            session
                .request_items()
                .find(|item| item.id == id)
                .is_some_and(|item| *item.method != request.method)
        });
        session.capture_active(request);
        if method_changed {
            self.bump_session_revision();
        }
        cx.notify();
    }

    /// Captures the active editor snapshot and requests an immediate autosave.
    pub fn capture_and_autosave(&mut self, request: Request, cx: &mut Context<Self>) {
        self.capture_active(request, cx);
        self.request_autosave(cx);
    }

    /// Requests an autosave of any pending changes in the open collection.
    pub fn request_autosave(&mut self, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            self.autosave_pending = true;
            return;
        }
        self.start_autosave(cx);
    }

    /// Flushes dirty collection changes before running a transition (switching
    /// collections, creating a collection, switching body mode, importing/exporting,
    /// or closing).
    pub fn flush_and_transition(
        &mut self,
        active_editor_request: Option<Request>,
        transition: PendingTransition,
        cx: &mut Context<Self>,
    ) {
        let is_close = matches!(transition, PendingTransition::CloseWindow);
        let is_body_switch = matches!(transition, PendingTransition::SwitchBodyMode(_));
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        if self.collection_op.is_some() {
            if is_close {
                self.pending_transition = Some(transition);
            } else if !self.is_blocking_collection_op() && self.pending_transition.is_none() {
                self.pending_transition = Some(transition);
                cx.notify();
            } else {
                Self::emit_toast(BUSY_COLLECTION_OP_MESSAGE, true, cx);
                if is_body_switch {
                    let current = self.active_request_id().and_then(|id| {
                        self.session
                            .as_ref()
                            .and_then(|session| session.shared_request(id))
                    });
                    cx.emit(WorkspaceEvent::RequestActivated(current));
                }
                cx.notify();
            }
            return;
        }
        if !self.is_dirty() {
            self.perform_transition(transition, cx);
            return;
        }
        self.pending_transition = Some(transition);
        self.start_autosave(cx);
    }

    fn perform_transition(&mut self, transition: PendingTransition, cx: &mut Context<Self>) {
        match transition {
            PendingTransition::CreateCollection => {
                cx.emit(WorkspaceEvent::OpenCreateCollectionDialog);
            }
            PendingTransition::LoadCollection(collection) => {
                self.load_collection(collection, cx);
            }
            PendingTransition::LoadRequest(request_id) => {
                self.load_request_and_response(request_id, cx);
            }
            PendingTransition::SelectRequest(request_id) => {
                self.select_request(request_id, None, cx);
            }
            PendingTransition::SwitchBodyMode(mode) => {
                self.switch_body_mode(mode, cx);
            }
            PendingTransition::SendRequest(request) => {
                self.execute_active_request(request, cx);
            }
            PendingTransition::ImportCollection(request) => {
                self.import_collection(request, cx);
            }
            PendingTransition::ExportCollection(request) => {
                self.export_collection(request, cx);
            }
            PendingTransition::CloseWindow => {
                self.cancel_request(cx);
                cx.emit(WorkspaceEvent::ReadyToClose);
            }
        }
    }

    fn start_autosave(&mut self, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            self.autosave_pending = true;
            return;
        }
        self.autosave_pending = false;
        let Some(pending) = self
            .session
            .as_ref()
            .and_then(CollectionSession::pending_changes)
        else {
            if let Some(transition) = self.pending_transition.take() {
                self.perform_transition(transition, cx);
            }
            return;
        };

        let changes = Arc::new(pending);
        let worker_changes = Arc::clone(&changes);
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Autosave,
            cx,
            move |target| {
                let mut store = target.open().map_err(|error| error.to_string())?;
                store
                    .save_collection(&worker_changes.summary, worker_changes.as_write())
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| {
                let changes = Arc::unwrap_or_clone(changes);
                match result {
                    Ok(()) => {
                        if let Some(session) = this.session.as_mut()
                            && session.summary().id == changes.summary.id
                        {
                            session.apply_saved(&changes);
                        }
                        cx.notify();
                        this.drain_pending_collection_work(cx);
                    }
                    Err(error) => {
                        this.pending_transition = None;
                        this.autosave_pending = false;
                        let message = format!("Could not autosave collection changes: {error}");
                        Self::emit_toast(message, true, cx);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn drain_pending_collection_work(&mut self, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        if self.autosave_pending || self.is_dirty() {
            self.start_autosave(cx);
            return;
        }
        if let Some(transition) = self.pending_transition.take() {
            self.perform_transition(transition, cx);
        }
    }

    pub fn create_collection(&mut self, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim();
        if trimmed.is_empty() || self.collection_op.is_some() {
            return;
        }
        let collection = CollectionSummary::new(trimmed.to_owned());
        let worker_collection = collection.clone();
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let mut store = target.open().map_err(|error| error.to_string())?;
                store
                    .save_collection(&worker_collection, CollectionWrite::default())
                    .map_err(|error| error.to_string())?;
                store
                    .mark_collection_opened(worker_collection.id)
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| match result {
                Ok(()) => {
                    this.session = Some(CollectionSession::empty(collection));
                    this.bump_session_revision();
                    this.set_active_response(None, cx);
                    cx.emit(WorkspaceEvent::CollectionOpened);
                    cx.emit(WorkspaceEvent::RequestActivated(None));
                    cx.notify();
                    this.refresh_collections(cx);
                }
                Err(error) => {
                    Self::emit_toast(error, true, cx);
                    cx.notify();
                    this.drain_pending_collection_work(cx);
                }
            },
        );
    }

    pub fn active_variables(&self) -> &[CollectionVariable] {
        self.session
            .as_ref()
            .map_or(&[], CollectionSession::variables)
    }

    pub fn shared_active_variables(&self) -> Arc<Vec<CollectionVariable>> {
        self.session
            .as_ref()
            .map_or_else(|| Arc::new(Vec::new()), CollectionSession::shared_variables)
    }

    pub fn active_variable_count(&self) -> usize {
        self.active_variables()
            .iter()
            .filter(|var| !var.is_blank())
            .count()
    }

    pub fn active_secret_variable_count(&self) -> usize {
        self.active_variables()
            .iter()
            .filter(|var| !var.is_blank() && var.secret)
            .count()
    }

    pub fn update_variables(&mut self, variables: Vec<CollectionVariable>, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if !session.set_variables(variables) {
            return;
        }
        cx.emit(WorkspaceEvent::VariablesUpdated);
        cx.notify();
        self.request_autosave(cx);
    }

    pub fn apply_variable_edit(&mut self, edit: VariableEdit, cx: &mut Context<Self>) {
        let mut variables = self.active_variables().to_vec();
        if !apply_variable_edit(&mut variables, edit) {
            return;
        }
        self.update_variables(variables, cx);
    }

    pub fn load_collection(&mut self, collection: CollectionSummary, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        let collection_id = collection.id;
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let mut store = target.open().map_err(|error| error.to_string())?;
                let folders = store
                    .list_folders(collection_id)
                    .map_err(|error| error.to_string())?;
                let summaries = store
                    .list_requests(collection_id)
                    .map_err(|error| error.to_string())?;
                let variables = store
                    .list_variables(collection_id)
                    .map_err(|error| error.to_string())?;
                store
                    .mark_collection_opened(collection_id)
                    .map_err(|error| error.to_string())?;
                Ok((folders, summaries, variables))
            },
            move |this, result, cx| match result {
                Ok((folders, summaries, variables)) => {
                    let session = CollectionSession::from_items_with_variables(
                        collection, folders, summaries, variables,
                    );
                    let first_request = session.first_request();
                    this.session = Some(session);
                    this.bump_session_revision();
                    this.set_active_response(None, cx);
                    cx.emit(WorkspaceEvent::CollectionOpened);
                    if let Some(request_id) = first_request {
                        cx.notify();
                        this.load_request_and_response(request_id, cx);
                    } else {
                        cx.emit(WorkspaceEvent::RequestActivated(None));
                        cx.notify();
                        this.drain_pending_collection_work(cx);
                    }
                }
                Err(error) => {
                    Self::emit_toast(error, true, cx);
                    cx.notify();
                    this.drain_pending_collection_work(cx);
                }
            },
        );
    }

    pub fn select_request(
        &mut self,
        request_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        let already_active = self.active_request_id() == Some(request_id);
        if !already_active && let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        if self.collection_op.is_some() {
            if !matches!(
                self.pending_transition,
                Some(PendingTransition::CloseWindow)
            ) {
                self.pending_transition = Some(PendingTransition::SelectRequest(request_id));
            }
            cx.notify();
            return;
        }
        let Some(loaded) = self
            .session
            .as_mut()
            .and_then(|session| session.select_request(request_id))
        else {
            return;
        };
        self.bump_session_revision();
        self.set_active_response(None, cx);
        cx.notify();

        if loaded {
            let request = self
                .session
                .as_ref()
                .and_then(|session| session.shared_request(request_id));
            cx.emit(WorkspaceEvent::RequestActivated(request));
            self.load_response_only(request_id, cx);
            if self.is_dirty() {
                self.request_autosave(cx);
            }
        } else {
            self.load_request_and_response(request_id, cx);
        }
    }

    fn load_request_and_response(&mut self, request_id: Uuid, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        let skip_response = self.is_request_running_for(request_id);
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                let request = store
                    .load_request(request_id)
                    .map_err(|error| error.to_string())?;
                let response = if skip_response {
                    None
                } else {
                    store
                        .load_response(request_id)
                        .map_err(|error| error.to_string())?
                };
                Ok(LoadedRequestData { request, response })
            },
            move |this, result, cx| {
                match result {
                    Ok(loaded) => {
                        if this.active_request_id() == Some(request_id) {
                            if let Some(session) = this.session.as_mut() {
                                session.apply_loaded_request(loaded.request);
                            }
                            let shared = this
                                .session
                                .as_ref()
                                .and_then(|session| session.shared_request(request_id));
                            cx.emit(WorkspaceEvent::RequestActivated(shared));
                            if !this.is_request_running_for(request_id) {
                                this.set_active_response(
                                    loaded.response.map(|response| (request_id, response)),
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        Self::emit_toast(error, true, cx);
                        cx.emit(WorkspaceEvent::RequestActivated(None));
                        cx.notify();
                    }
                }
                this.drain_pending_collection_work(cx);
            },
        );
    }

    fn load_response_only(&mut self, request_id: Uuid, cx: &Context<Self>) {
        if self.is_request_running_for(request_id) || self.collection_op.is_some() {
            return;
        }
        self.run_collection_op(
            CollectionOpKind::LoadResponse,
            cx,
            move |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                store
                    .load_response(request_id)
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| {
                let still_active = this.active_request_id() == Some(request_id)
                    && !this.is_request_running_for(request_id)
                    && !matches!(
                        this.pending_transition,
                        Some(PendingTransition::SendRequest(_))
                    );
                if still_active {
                    match result {
                        Ok(response) => {
                            this.set_active_response(response.map(|resp| (request_id, resp)), cx);
                        }
                        Err(error) => {
                            Self::emit_toast(error, true, cx);
                            this.set_active_response(None, cx);
                        }
                    }
                    cx.notify();
                }
                this.drain_pending_collection_work(cx);
            },
        );
    }

    fn switch_body_mode(&mut self, mode: BodyMode, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        let Some(request_id) = self.active_request_id() else {
            return;
        };
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let mut store = target.open().map_err(|error| error.to_string())?;
                store
                    .switch_request_body_mode(request_id, mode)
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| {
                match result {
                    Ok(body) => {
                        if this.active_request_id() == Some(request_id) {
                            let shared = this.session.as_mut().and_then(|session| {
                                session.apply_body_mode_switch(request_id, body)
                            });
                            cx.emit(WorkspaceEvent::RequestActivated(shared));
                        }
                    }
                    Err(error) => {
                        Self::emit_toast(error, true, cx);
                        let current = this.active_request_id().and_then(|id| {
                            this.session
                                .as_ref()
                                .and_then(|session| session.shared_request(id))
                        });
                        cx.emit(WorkspaceEvent::RequestActivated(current));
                    }
                }
                cx.notify();
                this.drain_pending_collection_work(cx);
            },
        );
    }

    fn with_loaded_request(
        &mut self,
        request_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
        on_ready: impl FnOnce(&mut Self, RequestSummary, Arc<Request>, &mut Context<Self>) + 'static,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let Some((summary, loaded)) = self
            .session
            .as_ref()
            .and_then(|session| session.request_source(request_id))
        else {
            return;
        };
        if let Some(request) = loaded {
            on_ready(self, summary, request, cx);
            return;
        }
        if self.collection_op.is_some() {
            Self::emit_toast(BUSY_COLLECTION_OP_MESSAGE, true, cx);
            return;
        }
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                store
                    .load_request(request_id)
                    .map_err(|error| error.to_string())
            },
            move |this, result, cx| match result {
                Ok(loaded) => on_ready(this, loaded.summary, loaded.request, cx),
                Err(error) => {
                    Self::emit_toast(error, true, cx);
                    cx.notify();
                    this.drain_pending_collection_work(cx);
                }
            },
        );
    }

    pub fn add_folder(&mut self, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            Self::emit_toast("Create or select a collection first.", true, cx);
            return;
        };
        let folder_id = session.add_folder(trimmed);
        self.bump_session_revision();
        cx.emit(WorkspaceEvent::FolderCreated(folder_id));
        cx.notify();
        self.request_autosave(cx);
    }

    pub fn rename_folder(&mut self, folder_id: Uuid, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let changed = self
            .session
            .as_mut()
            .is_some_and(|session| session.rename_folder(folder_id, trimmed));
        if changed {
            self.bump_session_revision();
            cx.notify();
            self.request_autosave(cx);
        }
    }

    pub fn duplicate_folder(
        &mut self,
        folder_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let Some((collection_id, source_name, sources)) =
            self.session.as_ref().and_then(|session| {
                let name = session.folder_name(folder_id)?.to_owned();
                Some((
                    session.summary().id,
                    name,
                    session.folder_request_sources(folder_id),
                ))
            })
        else {
            return;
        };

        let unloaded_ids: Vec<Uuid> = sources
            .iter()
            .filter_map(|(summary, loaded)| loaded.is_none().then_some(summary.id))
            .collect();

        if unloaded_ids.is_empty() {
            let children = sources
                .into_iter()
                .filter_map(|(summary, loaded)| Some((summary.name, loaded?)));
            self.finish_duplicate_folder(&source_name, children, cx);
            return;
        }

        if self.collection_op.is_some() {
            Self::emit_toast(BUSY_COLLECTION_OP_MESSAGE, true, cx);
            return;
        }
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                let mut loaded = HashMap::with_capacity(unloaded_ids.len());
                for request_id in unloaded_ids {
                    let record = store
                        .load_request(request_id)
                        .map_err(|error| error.to_string())?;
                    loaded.insert(request_id, record.request);
                }
                Ok(loaded)
            },
            move |this, result, cx| match result {
                Ok(mut loaded_map) => {
                    if this.active_collection_id() != Some(collection_id) {
                        this.drain_pending_collection_work(cx);
                        return;
                    }
                    let children: Vec<(String, Arc<Request>)> = sources
                        .into_iter()
                        .filter_map(|(summary, resident)| {
                            let req = this
                                .session
                                .as_ref()
                                .and_then(|session| session.shared_request(summary.id))
                                .or(resident)
                                .or_else(|| loaded_map.remove(&summary.id))?;
                            Some((summary.name, req))
                        })
                        .collect();
                    this.finish_duplicate_folder(&source_name, children, cx);
                }
                Err(error) => {
                    Self::emit_toast(error, true, cx);
                    cx.notify();
                    this.drain_pending_collection_work(cx);
                }
            },
        );
    }

    fn finish_duplicate_folder(
        &mut self,
        source_name: &str,
        children: impl IntoIterator<Item = (String, Arc<Request>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let new_folder_id = session.duplicate_folder(source_name, children);
        self.bump_session_revision();
        cx.emit(WorkspaceEvent::FolderCreated(new_folder_id));
        cx.notify();
        self.request_autosave(cx);
    }

    pub fn remove_folder(
        &mut self,
        folder_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let Some(removal) = self
            .session
            .as_mut()
            .map(|session| session.remove_folder(folder_id))
        else {
            return;
        };
        if !removal.removed_folder {
            return;
        }
        self.bump_session_revision();
        if removal.removed_active {
            self.set_active_response(None, cx);
            let next_active = self.active_request_id();
            if let Some(next_id) = next_active {
                let loaded = self
                    .session
                    .as_ref()
                    .and_then(|session| session.shared_request(next_id));
                if loaded.is_some() {
                    cx.emit(WorkspaceEvent::RequestActivated(loaded));
                } else {
                    cx.emit(WorkspaceEvent::RequestActivated(None));
                    self.pending_transition = Some(PendingTransition::LoadRequest(next_id));
                }
            } else {
                cx.emit(WorkspaceEvent::RequestActivated(None));
            }
        }
        cx.notify();
        self.request_autosave(cx);
    }

    #[cfg(test)]
    pub fn add_request(&mut self, active_editor_request: Option<Request>, cx: &mut Context<Self>) {
        self.add_request_in_folder(None, active_editor_request, cx);
    }

    pub fn add_request_in_folder(
        &mut self,
        folder_id: Option<Uuid>,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let Some(session) = self.session.as_mut() else {
            Self::emit_toast("Create or select a collection first.", true, cx);
            return;
        };
        let request_id = session.add_request_in_folder(folder_id);
        let request = session.shared_request(request_id);
        self.bump_session_revision();
        self.set_active_response(None, cx);
        cx.emit(WorkspaceEvent::RequestActivated(request));
        cx.notify();
        self.request_autosave(cx);
    }

    pub fn move_request_to_folder(
        &mut self,
        request_id: Uuid,
        target_folder_id: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let changed = self
            .session
            .as_mut()
            .is_some_and(|session| session.move_request_to_folder(request_id, target_folder_id));
        if changed {
            self.bump_session_revision();
            cx.notify();
            self.request_autosave(cx);
        }
    }

    pub fn duplicate_request(
        &mut self,
        source_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        self.with_loaded_request(
            source_id,
            active_editor_request,
            cx,
            |this, summary, request, cx| {
                let Some(session) = this.session.as_mut() else {
                    return;
                };
                let request_id = session.duplicate_request(&summary, request);
                let shared = session.shared_request(request_id);
                this.bump_session_revision();
                this.set_active_response(None, cx);
                cx.emit(WorkspaceEvent::RequestActivated(shared));
                cx.notify();
                this.request_autosave(cx);
            },
        );
    }

    pub fn rename_request(&mut self, request_id: Uuid, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let changed = self
            .session
            .as_mut()
            .is_some_and(|session| session.rename_request(request_id, trimmed.to_owned()));
        if changed {
            self.bump_session_revision();
            cx.notify();
            self.request_autosave(cx);
        }
    }

    pub fn remove_request(
        &mut self,
        request_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let Some(removal) = self
            .session
            .as_mut()
            .map(|session| session.remove_request(request_id))
        else {
            return;
        };
        self.bump_session_revision();
        if removal.removed_active {
            self.set_active_response(None, cx);
            let next_active = self.active_request_id();
            if let Some(next_id) = next_active {
                let loaded = self
                    .session
                    .as_ref()
                    .and_then(|session| session.shared_request(next_id));
                if loaded.is_some() {
                    cx.emit(WorkspaceEvent::RequestActivated(loaded));
                } else {
                    cx.emit(WorkspaceEvent::RequestActivated(None));
                    self.pending_transition = Some(PendingTransition::LoadRequest(next_id));
                }
            } else {
                cx.emit(WorkspaceEvent::RequestActivated(None));
            }
        }
        cx.notify();
        self.request_autosave(cx);
    }

    pub fn send_request(&mut self, request: Request, cx: &mut Context<Self>) {
        let is_send_pending = matches!(
            self.pending_transition,
            Some(PendingTransition::SendRequest(_))
        );
        if self.in_flight.is_some() || is_send_pending {
            return;
        }
        if self.is_blocking_collection_op() || self.pending_transition.is_some() {
            Self::emit_toast(BUSY_COLLECTION_OP_MESSAGE, true, cx);
            return;
        }
        let request_added = {
            let Some(session) = self.session.as_mut() else {
                Self::emit_toast("Create or select a request first.", true, cx);
                return;
            };
            match session.active_request() {
                Some(_) => {
                    session.capture_active(request.clone());
                    false
                }
                None if session.first_request().is_none() => {
                    session.add_request_with(request.clone());
                    true
                }
                None => {
                    Self::emit_toast("Create or select a request first.", true, cx);
                    return;
                }
            }
        };
        self.bump_session_revision();

        self.set_active_response(None, cx);

        if self.collection_op.is_some() {
            self.pending_transition = Some(PendingTransition::SendRequest(request));
            cx.notify();
            return;
        }

        if request_added || self.is_dirty() {
            self.pending_transition = Some(PendingTransition::SendRequest(request));
            self.start_autosave(cx);
            return;
        }

        self.execute_active_request(request, cx);
    }

    fn execute_active_request(&mut self, mut request: Request, cx: &mut Context<Self>) {
        if self.in_flight.is_some() {
            return;
        }
        let Some(request_id) = self.active_request_id() else {
            return;
        };
        let variables = self.shared_active_variables();

        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        let target = self.target.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("pakpos-http".to_owned())
            .spawn(move || {
                let _ = replace_stored_response(&target, request_id, None);
                resolve_request_in_place(&mut request, &variables, SecretResolutionMode::Expand);
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("Could not start the request worker: {error}"))
                    .and_then(|runtime| {
                        runtime
                            .block_on(execute(request, cancel_rx))
                            .map_err(|error| error.to_string())
                    });
                let response_storage_error =
                    replace_stored_response(&target, request_id, result.as_ref().ok())
                        .err()
                        .map(|error| error.to_string());
                let _ = done_tx.send((result, response_storage_error));
            })
        {
            Self::emit_toast(
                format!("Could not start the request worker: {error}"),
                true,
                cx,
            );
            return;
        }

        self.request_generation = self.request_generation.wrapping_add(1);
        let generation = self.request_generation;

        let task = cx.spawn(async move |this, cx| {
            let Ok((result, response_storage_error)) = done_rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .in_flight
                    .as_ref()
                    .is_none_or(|flight| flight.generation != generation)
                {
                    return;
                }
                this.in_flight = None;
                let is_selected = this.active_request_id() == Some(request_id);
                match result {
                    Ok(response) => {
                        if is_selected {
                            this.set_active_response(Some((request_id, response)), cx);
                        }
                    }
                    Err(error) => {
                        Self::emit_toast(error, true, cx);
                        if is_selected {
                            this.set_active_response(None, cx);
                        }
                    }
                }
                if let Some(storage_error) = response_storage_error {
                    Self::emit_toast(
                        format!("Could not save the response: {storage_error}"),
                        true,
                        cx,
                    );
                }
                cx.notify();
            });
        });

        self.in_flight = Some(InFlightRequest {
            generation,
            request_id,
            cancel_tx: Some(cancel_tx),
            _task: task,
        });
        cx.notify();
    }

    pub fn cancel_request(&mut self, cx: &mut Context<Self>) {
        if let Some(in_flight) = self.in_flight.as_mut()
            && let Some(tx) = in_flight.cancel_tx.take()
        {
            let _ = tx.send(());
            cx.notify();
        }
    }

    fn emit_curl(
        request: impl std::borrow::Borrow<Request>,
        variables: &[CollectionVariable],
        toast: &'static str,
        cx: &mut Context<Self>,
    ) {
        match to_command_with_variables(request.borrow(), variables) {
            Ok(command) => cx.emit(WorkspaceEvent::CopyToClipboard {
                text: command,
                toast: toast.into(),
            }),
            Err(error) => Self::emit_toast(error.to_string(), true, cx),
        }
        cx.notify();
    }

    pub fn export_current_as_curl(&self, request: &Request, cx: &mut Context<Self>) {
        Self::emit_curl(
            request,
            self.active_variables(),
            "Copied the current request as cURL.",
            cx,
        );
    }

    pub fn copy_request_as_curl(
        &mut self,
        request_id: Uuid,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        self.with_loaded_request(
            request_id,
            active_editor_request,
            cx,
            |this, _, request, cx| {
                let variables = this.shared_active_variables();
                Self::emit_curl(request, &variables, "Copied the request as cURL.", cx);
                this.drain_pending_collection_work(cx);
            },
        );
    }

    pub fn import_curl(
        &mut self,
        command: &str,
        active_editor_request: Option<Request>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = active_editor_request {
            self.capture_active(request, cx);
        }
        let imported = match from_command(command) {
            Ok(imported) => imported,
            Err(error) => {
                Self::emit_toast(error.to_string(), true, cx);
                return;
            }
        };
        let Some(session) = self.session.as_mut() else {
            Self::emit_toast("Create or select a collection first.", true, cx);
            return;
        };
        let request_id = session.add_request_with(imported.request);
        let shared = session.shared_request(request_id);
        self.bump_session_revision();
        self.set_active_response(None, cx);
        cx.emit(WorkspaceEvent::RequestActivated(shared));
        let message = if imported.warnings.is_empty() {
            "Created a request from cURL.".to_owned()
        } else {
            format!(
                "Created a request from cURL. {}",
                imported.warnings.join(" ")
            )
        };
        Self::emit_toast(message, false, cx);
        cx.notify();
        self.request_autosave(cx);
    }

    fn import_collection(&mut self, request: ImportCollectionRequest, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let mut store = target.open().map_err(|error| error.to_string())?;
                import_collection_into_store(request, &mut store)
            },
            |this, result, cx| match result {
                Ok(imported) => {
                    let count = imported.summaries.len();
                    let folder_count = imported.folders.len();
                    let variable_count = imported.variables.len();
                    let noun = if count == 1 { "request" } else { "requests" };
                    let format_label = imported.format.short_label();
                    let mut details = vec![format!("{count} {noun}")];
                    if folder_count > 0 {
                        let folder_noun = if folder_count == 1 {
                            "folder"
                        } else {
                            "folders"
                        };
                        details.push(format!("{folder_count} {folder_noun}"));
                    }
                    if variable_count > 0 {
                        let var_noun = if variable_count == 1 {
                            "variable"
                        } else {
                            "variables"
                        };
                        details.push(format!("{variable_count} {var_noun}"));
                    }
                    let mut toast = format!(
                        "Imported ‘{}’ ({}) from {format_label}.",
                        imported.collection.name,
                        details.join(", ")
                    );
                    if let Some(first_warning) = imported.warnings.first() {
                        toast.push(' ');
                        toast.push_str(first_warning);
                    }
                    let mut session = CollectionSession::from_items_with_variables(
                        imported.collection,
                        imported.folders,
                        imported.summaries,
                        imported.variables,
                    );
                    let first_id = imported.first_request.as_ref().map(|req| req.summary.id);
                    if let Some(request) = imported.first_request {
                        session.apply_loaded_request(request);
                    }
                    if let Some(request_id) = first_id {
                        session.select_request(request_id);
                    }
                    let shared_first =
                        first_id.and_then(|request_id| session.shared_request(request_id));
                    this.session = Some(session);
                    this.bump_session_revision();
                    this.set_active_response(None, cx);
                    Self::emit_toast(toast, false, cx);
                    cx.emit(WorkspaceEvent::CollectionOpened);
                    cx.emit(WorkspaceEvent::RequestActivated(shared_first));
                    cx.notify();
                    this.refresh_collections(cx);
                }
                Err(error) => {
                    Self::emit_toast(error, true, cx);
                    cx.notify();
                    this.drain_pending_collection_work(cx);
                }
            },
        );
    }

    fn export_collection(&mut self, request: ExportCollectionRequest, cx: &mut Context<Self>) {
        if self.collection_op.is_some() {
            return;
        }
        let Some(collection_id) = self.active_collection_id() else {
            Self::emit_toast("Create or select a collection first.", true, cx);
            return;
        };
        let reported_destination = request.destination.clone();
        let format = request.format;
        let encoding = format.effective_encoding(request.encoding);
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |target| {
                let store = target.open().map_err(|error| error.to_string())?;
                let snapshot = store
                    .load_collection_for_export(collection_id)
                    .map_err(|error| error.to_string())?;
                let directory = request
                    .destination
                    .parent()
                    .unwrap_or_else(|| Path::new("."));
                let outcome = interchange::export_collection(
                    &snapshot.summary,
                    &snapshot.folders,
                    &snapshot.requests,
                    &snapshot.variables,
                    ExportOptions {
                        format: request.format,
                        encoding: request.encoding,
                        include_secrets: request.include_secrets,
                    },
                    directory,
                )
                .map_err(|error| error.to_string())?;
                write_atomic(&request.destination, outcome.content.as_bytes())?;
                Ok(outcome.warnings)
            },
            move |this, result, cx| {
                match result {
                    Ok(warnings) => {
                        let mut message = if format.supports_yaml() {
                            format!(
                                "Exported {} ({}) to {}.",
                                format.label(),
                                encoding.label(),
                                reported_destination.display()
                            )
                        } else {
                            format!(
                                "Exported {} to {}.",
                                format.label(),
                                reported_destination.display()
                            )
                        };
                        for warning in warnings {
                            let _ = write!(message, " {warning}");
                        }
                        Self::emit_toast(message, false, cx);
                    }
                    Err(error) => {
                        Self::emit_toast(error, true, cx);
                    }
                }
                cx.notify();
                this.drain_pending_collection_work(cx);
            },
        );
    }
}

fn replace_stored_response(
    target: &StoreTarget,
    request_id: Uuid,
    response: Option<&ResponseData>,
) -> Result<bool, StorageError> {
    let mut store = target.open()?;
    store.replace_response(request_id, response)
}

fn import_collection_into_store(
    request: ImportCollectionRequest,
    store: &mut CollectionStore,
) -> Result<ImportedCollectionData, String> {
    let outcome = match request {
        #[cfg(test)]
        ImportCollectionRequest::File(source) => {
            let metadata = fs::metadata(&source)
                .map_err(|error| format!("Could not read {}: {error}", source.display()))?;
            if metadata.len() > SPEC_IMPORT_MAX_BYTES as u64 {
                return Err(format!(
                    "The specification exceeds the {} MiB import limit.",
                    SPEC_IMPORT_MAX_BYTES / (1024 * 1024)
                ));
            }
            let text = fs::read_to_string(&source)
                .map_err(|error| format!("Could not read {}: {error}", source.display()))?;
            let directory = source
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            interchange::import_spec(
                &text,
                ImportSourceContext::File { directory },
                &ImportOptions::default(),
            )
            .map_err(|error| error.to_string())?
        }
        ImportCollectionRequest::Prepared { spec, options } => {
            interchange::convert_parsed_spec(&spec, &options).map_err(|error| error.to_string())?
        }
    };

    let summaries = outcome
        .collection
        .requests
        .iter()
        .map(|request| request.summary.clone())
        .collect::<Vec<_>>();
    store
        .save_collection(
            &outcome.collection.summary,
            CollectionWrite {
                changed_folders: &outcome.collection.folders,
                changed_requests: &outcome.collection.requests,
                variables: Some(&outcome.collection.variables),
                ..CollectionWrite::default()
            },
        )
        .map_err(|error| error.to_string())?;
    store
        .mark_collection_opened(outcome.collection.summary.id)
        .map_err(|error| error.to_string())?;
    let first_id =
        CollectionSession::first_request_in_tree_order(&outcome.collection.folders, &summaries);
    let first_request = first_id.and_then(|id| {
        outcome
            .collection
            .requests
            .into_iter()
            .find(|req| req.summary.id == id)
    });
    Ok(ImportedCollectionData {
        collection: outcome.collection.summary,
        folders: outcome.collection.folders,
        summaries,
        variables: outcome.collection.variables,
        first_request,
        format: outcome.format,
        warnings: outcome.warnings,
    })
}

/// Writes a complete export without exposing a partially written destination.
fn write_atomic(destination: &Path, contents: &[u8]) -> Result<(), String> {
    let directory = destination
        .parent()
        .ok_or_else(|| "The export destination has no parent directory.".to_owned())?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "The export destination needs a valid file name.".to_owned())?;
    let temporary = directory.join(format!(".{name}.{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| format!("Could not create the export file: {error}"))?;
        file.write_all(contents)
            .map_err(|error| format!("Could not write the export file: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("Could not finish the export file: {error}"))?;
        fs::rename(&temporary, destination)
            .map_err(|error| format!("Could not replace the export destination: {error}"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use pakpos::{collections::CollectionSummary, models::KeyValue};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn malformed_spec_import_preserves_existing_storage() {
        let mut store = CollectionStore::open_in_memory().unwrap();
        let existing = CollectionSummary::new("Existing");
        store
            .save_collection(&existing, CollectionWrite::default())
            .unwrap();
        let before = store.list_collections().unwrap();

        let bad_postman =
            std::env::temp_dir().join(format!("pakpos-invalid-postman-{}.json", Uuid::new_v4()));
        fs::write(
            &bad_postman,
            r#"{"info":{"name":"Invalid","schema":"v2.0"},"item":[]}"#,
        )
        .unwrap();
        let result = import_collection_into_store(
            ImportCollectionRequest::File(bad_postman.clone()),
            &mut store,
        );
        fs::remove_file(bad_postman).unwrap();
        assert!(result.is_err());

        let bad_openapi =
            std::env::temp_dir().join(format!("pakpos-invalid-openapi-{}.yaml", Uuid::new_v4()));
        fs::write(&bad_openapi, "openapi: 9.9.9\ninfo:\n  title: Bad\n").unwrap();
        let result = import_collection_into_store(
            ImportCollectionRequest::File(bad_openapi.clone()),
            &mut store,
        );
        fs::remove_file(bad_openapi).unwrap();
        assert!(result.is_err());

        assert_eq!(store.list_collections().unwrap(), before);
    }

    #[gpui_kit::test]
    fn refresh_collections_failure_emits_error_toast(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let dir = TempDir::new("pakpos-store-refresh-err");
        // Passing a directory path forces SQLite open to fail cleanly.
        let target = StoreTarget::Path(dir.path().to_path_buf());
        let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));

        let store = cx.update(|cx| {
            let store = cx.new(|_| WorkspaceStore::new(target));
            let toasts = Rc::clone(&toasts);
            cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
                if let WorkspaceEvent::Toast { message, is_error } = event {
                    toasts.borrow_mut().push((message.to_string(), *is_error));
                }
            })
            .detach();
            store.update(cx, WorkspaceStore::refresh_collections);
            store
        });

        cx.run_until_parked();

        assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
        let recorded = toasts.borrow();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0].1, "refresh failure should emit an error toast");
        assert!(
            !recorded[0].0.is_empty(),
            "error toast should include the storage failure details"
        );
    }

    #[gpui_kit::test]
    fn busy_transition_emits_toast_and_autosave_succeeds_without_toasts(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let dir = TempDir::new("pakpos-store-busy-autosave");
        let db_path = dir.path().join("pakpos.sqlite3");
        {
            let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
            db.save_collection(
                &CollectionSummary::new("Personal"),
                CollectionWrite::default(),
            )
            .expect("save seeded collection");
        }

        let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
        let store = cx.update(|cx| {
            let store = cx.new(|_| WorkspaceStore::new(StoreTarget::Path(db_path.clone())));
            let toasts = Rc::clone(&toasts);
            cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
                if let WorkspaceEvent::Toast { message, is_error } = event {
                    toasts.borrow_mut().push((message.to_string(), *is_error));
                }
            })
            .detach();

            store.update(cx, |store, cx| {
                store.refresh_collections(cx);
                assert!(store.is_collection_busy());
                store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
            });
            store
        });

        assert_eq!(
            toasts.borrow().as_slice(),
            &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
        );

        cx.run_until_parked();
        assert_eq!(
            store.read_with(cx, |store, _| store
                .active_collection_name()
                .map(str::to_owned)),
            Some("Personal".to_owned())
        );

        toasts.borrow_mut().clear();
        cx.update(|cx| {
            store.update(cx, |store, cx| store.add_request(None, cx));
        });
        cx.run_until_parked();

        assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
        assert!(!store.read_with(cx, |store, _| store.is_dirty()));
        assert!(
            toasts.borrow().is_empty(),
            "adding and autosaving a request should not emit status toasts: {:?}",
            toasts.borrow()
        );

        let disk = CollectionStore::open(&db_path).expect("reopen sqlite db");
        let collection_id = store
            .read_with(cx, |store, _| store.active_collection_id())
            .expect("active collection id");
        assert_eq!(
            disk.list_requests(collection_id)
                .expect("list persisted requests")
                .len(),
            1
        );
    }

    struct SeededStore {
        _dir: TempDir,
        db_path: PathBuf,
        store: Entity<WorkspaceStore>,
        request_ids: Vec<Uuid>,
        toasts: Rc<RefCell<Vec<(String, bool)>>>,
    }

    fn open_seeded_store(
        cx: &mut TestAppContext,
        prefix: &str,
        request_names: &[&str],
    ) -> SeededStore {
        cx.background_executor.allow_parking();
        let dir = TempDir::new(prefix);
        let db_path = dir.path().join("pakpos.sqlite3");
        let collection = CollectionSummary::new("Personal");
        let requests: Vec<CollectionRequest> = request_names
            .iter()
            .enumerate()
            .map(|(position, name)| {
                CollectionRequest::new(
                    collection.id,
                    *name,
                    u32::try_from(position).expect("test index fits u32"),
                    Request::default(),
                )
            })
            .collect();
        let summaries: Vec<RequestSummary> =
            requests.iter().map(|req| req.summary.clone()).collect();
        let request_ids: Vec<Uuid> = summaries.iter().map(|summary| summary.id).collect();
        {
            let mut db = CollectionStore::open(&db_path).expect("seed test sqlite db");
            db.save_collection(
                &collection,
                CollectionWrite {
                    changed_summaries: &summaries,
                    changed_requests: &requests,
                    ..CollectionWrite::default()
                },
            )
            .expect("save seeded collection");
        }

        let toasts: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
        let store = cx.update(|cx| {
            let store = cx.new(|_| WorkspaceStore::new(StoreTarget::Path(db_path.clone())));
            let toasts = Rc::clone(&toasts);
            cx.subscribe(&store, move |_, event: &WorkspaceEvent, _| {
                if let WorkspaceEvent::Toast { message, is_error } = event {
                    toasts.borrow_mut().push((message.to_string(), *is_error));
                }
            })
            .detach();
            store.update(cx, WorkspaceStore::refresh_collections);
            store
        });
        cx.run_until_parked();
        toasts.borrow_mut().clear();

        SeededStore {
            _dir: dir,
            db_path,
            store,
            request_ids,
            toasts,
        }
    }

    fn wait_until_send_finishes(
        cx: &mut TestAppContext,
        store: &Entity<WorkspaceStore>,
        toasts: &Rc<RefCell<Vec<(String, bool)>>>,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let done = store.read_with(cx, |store, _| {
                !store.is_collection_busy() && !store.is_request_running()
            }) && !toasts.borrow().is_empty();
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "queued send_request timed out; toasts={:?}",
                toasts.borrow()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[gpui_kit::test]
    fn select_request_defers_while_collection_op_is_busy_and_completes_after(
        cx: &mut TestAppContext,
    ) {
        let seeded = open_seeded_store(cx, "pakpos-store-deferred-select", &["First", "Second"]);
        let (first_id, second_id) = (seeded.request_ids[0], seeded.request_ids[1]);
        let store = &seeded.store;

        assert_eq!(
            store.read_with(cx, |store, _| store.active_request_id()),
            Some(first_id)
        );

        // Start a save on the first request and immediately select the second while busy.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.rename_request(first_id, "First Renamed", cx);
                assert!(store.is_collection_busy());
                store.select_request(second_id, None, cx);
            });
        });
        cx.run_until_parked();

        assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
        assert!(!store.read_with(cx, |store, _| store.is_dirty()));
        assert_eq!(
            store.read_with(cx, |store, _| store.active_request_id()),
            Some(second_id)
        );
    }

    #[gpui_kit::test]
    fn send_request_defers_while_autosave_is_in_flight_without_busy_toast(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(cx, "pakpos-store-send-during-autosave", &["First"]);
        let request_id = seeded.request_ids[0];
        let store = &seeded.store;

        let edited = Request {
            url: "https://autosave-first.test/items".to_owned(),
            ..Request::default()
        };
        let sent = Request {
            url: "ftp://unsupported.example.test/items".to_owned(),
            ..Request::default()
        };

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.capture_and_autosave(edited, cx);
                assert!(store.is_collection_busy());
                assert!(!store.is_blocking_collection_op());
                store.send_request(sent.clone(), cx);
            });
        });

        wait_until_send_finishes(cx, store, &seeded.toasts);

        assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
        assert!(!store.read_with(cx, |store, _| store.is_dirty()));
        let recorded = seeded.toasts.borrow();
        assert!(
            recorded
                .iter()
                .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE),
            "send_request during autosave must not emit busy toast: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|(_, is_error)| *is_error),
            "expected queued send_request to execute and emit validation toast, got {recorded:?}"
        );

        let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
        assert_eq!(
            *disk
                .load_request(request_id)
                .expect("load sent request")
                .request,
            sent
        );
    }

    #[gpui_kit::test]
    fn select_request_persists_dirty_edits_when_switching(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(cx, "pakpos-store-select-saves-dirty", &["First", "Second"]);
        let (first_id, second_id) = (seeded.request_ids[0], seeded.request_ids[1]);
        let store = &seeded.store;

        // Load second into session memory, then switch back to first.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.select_request(second_id, None, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.select_request(first_id, None, cx);
            });
        });
        cx.run_until_parked();

        let edited_first = Request {
            url: "https://edited-before-switch.test".to_owned(),
            params: vec![KeyValue::enabled("tab", "params")],
            ..Request::default()
        };

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.select_request(second_id, Some(edited_first.clone()), cx);
            });
        });
        cx.run_until_parked();

        assert!(!store.read_with(cx, |store, _| store.is_collection_busy()));
        assert!(!store.read_with(cx, |store, _| store.is_dirty()));
        assert_eq!(
            store.read_with(cx, |store, _| store.active_request_id()),
            Some(second_id)
        );

        let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
        assert_eq!(
            *disk
                .load_request(first_id)
                .expect("load persisted first request")
                .request,
            edited_first
        );
    }

    #[gpui_kit::test]
    fn flush_and_transition_defers_during_autosave(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(cx, "pakpos-store-defer-transition", &["First"]);
        let store = &seeded.store;
        let dialog_opened = Rc::new(RefCell::new(false));
        cx.update(|cx| {
            let dialog_opened = Rc::clone(&dialog_opened);
            cx.subscribe(store, move |_, event: &WorkspaceEvent, _| {
                if matches!(event, WorkspaceEvent::OpenCreateCollectionDialog) {
                    *dialog_opened.borrow_mut() = true;
                }
            })
            .detach();
        });

        let edited = Request {
            url: "https://autosave-before-dialog.test".to_owned(),
            ..Request::default()
        };

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.capture_and_autosave(edited, cx);
                assert!(store.is_collection_busy());
                assert!(!store.is_blocking_collection_op());
                store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
            });
        });
        cx.run_until_parked();

        assert!(*dialog_opened.borrow());
        assert!(
            seeded
                .toasts
                .borrow()
                .iter()
                .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE)
        );
    }

    #[gpui_kit::test]
    fn flush_and_transition_rejects_second_transition_while_one_is_pending(
        cx: &mut TestAppContext,
    ) {
        let seeded = open_seeded_store(cx, "pakpos-store-reject-second-transition", &["First"]);
        let store = &seeded.store;

        let edited = Request {
            url: "https://autosave-queued.test".to_owned(),
            ..Request::default()
        };

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.capture_and_autosave(edited, cx);
                store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
                store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
            });
        });

        assert_eq!(
            seeded.toasts.borrow().as_slice(),
            &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
        );
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn send_request_rejects_with_busy_toast_during_blocking_op(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(
            cx,
            "pakpos-store-send-during-blocking",
            &["First", "Second"],
        );
        let second_id = seeded.request_ids[1];
        let store = &seeded.store;

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.select_request(second_id, None, cx);
                assert!(store.is_blocking_collection_op());
                store.send_request(
                    Request {
                        url: "ftp://unsupported.example.test/items".to_owned(),
                        ..Request::default()
                    },
                    cx,
                );
            });
        });

        assert_eq!(
            seeded.toasts.borrow().as_slice(),
            &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
        );
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn send_request_rejects_with_busy_toast_when_another_transition_is_pending(
        cx: &mut TestAppContext,
    ) {
        let seeded = open_seeded_store(cx, "pakpos-store-send-pending-transition", &["First"]);
        let store = &seeded.store;

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.capture_and_autosave(
                    Request {
                        url: "https://autosave.test".to_owned(),
                        ..Request::default()
                    },
                    cx,
                );
                store.flush_and_transition(None, PendingTransition::CreateCollection, cx);
                store.send_request(
                    Request {
                        url: "ftp://unsupported.example.test/items".to_owned(),
                        ..Request::default()
                    },
                    cx,
                );
            });
        });

        assert_eq!(
            seeded.toasts.borrow().as_slice(),
            &[(BUSY_COLLECTION_OP_MESSAGE.to_owned(), true)]
        );
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn send_request_ignores_duplicate_call_while_send_is_pending(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(cx, "pakpos-store-ignore-dup-send", &["First"]);
        let request_id = seeded.request_ids[0];
        let store = &seeded.store;

        let first = Request {
            url: "ftp://first-queued.example.test/items".to_owned(),
            ..Request::default()
        };
        let second = Request {
            url: "ftp://second-ignored.example.test/items".to_owned(),
            ..Request::default()
        };

        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.capture_and_autosave(
                    Request {
                        url: "https://autosave-first.test".to_owned(),
                        ..Request::default()
                    },
                    cx,
                );
                store.send_request(first.clone(), cx);
                store.send_request(second, cx);
            });
        });

        wait_until_send_finishes(cx, store, &seeded.toasts);

        assert!(
            seeded
                .toasts
                .borrow()
                .iter()
                .all(|(message, _)| message != BUSY_COLLECTION_OP_MESSAGE)
        );
        let disk = CollectionStore::open(&seeded.db_path).expect("reopen sqlite db");
        assert_eq!(
            *disk
                .load_request(request_id)
                .expect("load persisted request")
                .request,
            first
        );
    }

    #[gpui_kit::test]
    fn load_response_only_skips_stale_response_when_send_is_pending(cx: &mut TestAppContext) {
        let seeded = open_seeded_store(cx, "pakpos-store-skip-stale-response-on-send", &["First"]);
        let first_id = seeded.request_ids[0];
        let store = &seeded.store;

        let stored_response = ResponseData {
            status: 200,
            reason: "OK".to_owned(),
            elapsed: std::time::Duration::from_millis(5),
            body_size: 0,
            info: pakpos::response::ResponseInfo::default(),
            request_headers: Vec::new(),
            headers: Vec::new(),
            body: pakpos::response::ResponseBody::Empty,
        };
        CollectionStore::open(&seeded.db_path)
            .expect("reopen sqlite db")
            .replace_response(first_id, Some(&stored_response))
            .expect("seed stored response");

        let saw_non_empty_response = Rc::new(RefCell::new(false));
        cx.update(|cx| {
            let saw_non_empty_response = Rc::clone(&saw_non_empty_response);
            cx.subscribe(store, move |store, event: &WorkspaceEvent, cx| {
                if matches!(event, WorkspaceEvent::ResponseUpdated)
                    && store.read(cx).active_response().is_some()
                {
                    *saw_non_empty_response.borrow_mut() = true;
                }
            })
            .detach();
        });

        // Re-selecting the already-loaded active request triggers LoadResponse without blocking.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.select_request(first_id, None, cx);
                assert!(store.is_collection_busy());
                assert!(!store.is_blocking_collection_op());
                store.send_request(
                    Request {
                        url: "ftp://unsupported.example.test/items".to_owned(),
                        ..Request::default()
                    },
                    cx,
                );
            });
        });

        wait_until_send_finishes(cx, store, &seeded.toasts);
        assert!(!*saw_non_empty_response.borrow());
        assert!(store.read_with(cx, |store, _| store.active_response().is_none()));
    }
}
