//! GPUI application model owning collections, active request/response state,
//! layout mode, and serialized async storage and HTTP workflows.
//!
//! [`WorkspaceStore`] is an App-owned GPUI entity (`Entity<WorkspaceStore>`).
//! Views observe it via `cx.observe` and subscribe to typed [`WorkspaceEvent`]
//! notifications via `cx.subscribe`. All SQLite, filesystem, and HTTP work runs
//! off the UI thread on GPUI's background executor (or a dedicated HTTP worker
//! thread); SQLite connections are opened per task and never cross threads.

use std::{collections::HashMap, fmt, path::PathBuf, sync::Arc};

use gpui_kit::{Context, EventEmitter, SharedString, Task};
use pakpos::interchange::TextEncoding;
use pakpos::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary, RequestSummary},
    interchange::{ExportFormat, ImportOptions, ParsedSpec, SpecFormat},
    models::{BodyMode, Request},
    net::ResponseData,
    session::CollectionSession,
    storage::{CollectionStore, CollectionWrite, StorageError},
    variables::{CollectionVariable, VariableEdit, apply_variable_edit},
};
use uuid::Uuid;

use crate::app::CancelSignal;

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

pub(crate) const NO_ACTIVE_COLLECTION_MESSAGE: &str = "Create or select a collection first.";
pub(super) const BUSY_COLLECTION_OP_MESSAGE: &str =
    "Wait for the current collection operation to finish.";

/// Classifies asynchronous collection tasks so non-blocking background work
/// (autosaving edits or loading a cached response) can defer new user
/// transitions instead of rejecting them with a busy toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CollectionOpKind {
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

pub(super) struct ActiveCollectionOp {
    kind: CollectionOpKind,
    _task: Task<()>,
}

pub(super) struct InFlightRequest {
    generation: u64,
    request_id: Uuid,
    cancel: CancelSignal,
    _task: Task<()>,
}

struct CollectionListData {
    collections: Vec<CollectionSummary>,
    most_recently_opened: Option<CollectionSummary>,
}

struct LoadedRequestData {
    request: CollectionRequest,
    response: Option<ResponseData>,
}

pub(super) struct ImportedCollectionData {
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

    pub(super) const fn bump_session_revision(&mut self) {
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

    pub(super) const fn is_blocking_collection_op(&self) -> bool {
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

    pub(super) fn emit_toast(
        message: impl Into<SharedString>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        cx.emit(WorkspaceEvent::Toast {
            message: message.into(),
            is_error,
        });
    }

    pub(super) fn set_active_response(
        &mut self,
        response: Option<(Uuid, ResponseData)>,
        cx: &mut Context<Self>,
    ) {
        self.active_response = response;
        cx.emit(WorkspaceEvent::ResponseUpdated);
    }

    pub(super) fn run_collection_op<T: Send + 'static, E: fmt::Display + Send + 'static>(
        &mut self,
        kind: CollectionOpKind,
        cx: &Context<Self>,
        work: impl FnOnce(&mut CollectionStore) -> Result<T, E> + Send + 'static,
        on_done: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
    ) {
        let target = self.target.clone();
        let bg = cx.background_executor().spawn(async move {
            let mut store = target.open().map_err(|error| error.to_string())?;
            work(&mut store).map_err(|error| error.to_string())
        });
        let task = cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |this, cx| {
                this.collection_op = None;
                on_done(this, result, cx);
            });
        });
        self.collection_op = Some(ActiveCollectionOp { kind, _task: task });
    }

    pub(super) fn fail_collection_op(&mut self, error: String, cx: &mut Context<Self>) {
        Self::emit_toast(error, true, cx);
        cx.notify();
        self.drain_pending_collection_work(cx);
    }

    fn active_shared_request(&self) -> Option<Arc<Request>> {
        let id = self.active_request_id()?;
        self.session
            .as_ref()
            .and_then(|session| session.shared_request(id))
    }

    fn handle_active_request_removed(&mut self, cx: &mut Context<Self>) {
        self.set_active_response(None, cx);
        if let Some(next_id) = self.active_request_id() {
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
            |store| {
                Ok::<_, StorageError>(CollectionListData {
                    collections: store.list_collections()?,
                    most_recently_opened: store.most_recently_opened_collection()?,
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
                    let current = self.active_shared_request();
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

    pub(super) fn start_autosave(&mut self, cx: &mut Context<Self>) {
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
            move |store| store.save_collection(&worker_changes.summary, worker_changes.as_write()),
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

    pub(super) fn drain_pending_collection_work(&mut self, cx: &mut Context<Self>) {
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
            move |store| {
                store.save_collection(&worker_collection, CollectionWrite::default())?;
                store.mark_collection_opened(worker_collection.id)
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
                Err(error) => this.fail_collection_op(error, cx),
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
            move |store| {
                let folders = store.list_folders(collection_id)?;
                let summaries = store.list_requests(collection_id)?;
                let variables = store.list_variables(collection_id)?;
                store.mark_collection_opened(collection_id)?;
                Ok::<_, StorageError>((folders, summaries, variables))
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
                Err(error) => this.fail_collection_op(error, cx),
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
            move |store| {
                let request = store.load_request(request_id)?;
                let response = if skip_response {
                    None
                } else {
                    store.load_response(request_id)?
                };
                Ok::<_, StorageError>(LoadedRequestData { request, response })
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
            move |store| store.load_response(request_id),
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
            move |store| store.switch_request_body_mode(request_id, mode),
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
                        let current = this.active_shared_request();
                        cx.emit(WorkspaceEvent::RequestActivated(current));
                    }
                }
                cx.notify();
                this.drain_pending_collection_work(cx);
            },
        );
    }

    pub(super) fn with_loaded_request(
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
            move |store| store.load_request(request_id),
            move |this, result, cx| match result {
                Ok(loaded) => on_ready(this, loaded.summary, loaded.request, cx),
                Err(error) => this.fail_collection_op(error, cx),
            },
        );
    }

    pub fn add_folder(&mut self, name: &str, cx: &mut Context<Self>) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            Self::emit_toast(NO_ACTIVE_COLLECTION_MESSAGE, true, cx);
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
            move |store| {
                let mut loaded = HashMap::with_capacity(unloaded_ids.len());
                for request_id in unloaded_ids {
                    let record = store.load_request(request_id)?;
                    loaded.insert(request_id, record.request);
                }
                Ok::<_, StorageError>(loaded)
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
                Err(error) => this.fail_collection_op(error, cx),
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
            self.handle_active_request_removed(cx);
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
            Self::emit_toast(NO_ACTIVE_COLLECTION_MESSAGE, true, cx);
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
            self.handle_active_request_removed(cx);
        }
        cx.notify();
        self.request_autosave(cx);
    }
}

mod transfer;

#[cfg(test)]
mod tests;
