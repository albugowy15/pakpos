//! HTTP execution worker, cURL import/export, and collection specification
//! import/export workflows for [`WorkspaceStore`].

use std::{
    fmt::Write as _,
    fs::{self, OpenOptions},
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
};

use gpui_kit::Context;
#[cfg(test)]
use pakpos::interchange::{ImportOptions, ImportSourceContext};
use pakpos::{
    curl::{from_command, to_command_with_variables},
    interchange::{self, ExportOptions},
    models::Request,
    net::{ResponseData, execute},
    session::CollectionSession,
    storage::{CollectionStore, CollectionWrite, StorageError},
    variables::{CollectionVariable, SecretResolutionMode, resolve_request_in_place},
};
use uuid::Uuid;

#[cfg(test)]
use crate::app::read_spec_file;
use crate::app::{format_collection_counts, run_on_current_thread_tokio, spawn_cancellable_worker};

use super::{
    BUSY_COLLECTION_OP_MESSAGE, CollectionOpKind, ExportCollectionRequest, ImportCollectionRequest,
    ImportedCollectionData, InFlightRequest, NO_ACTIVE_COLLECTION_MESSAGE, PendingTransition,
    StoreTarget, WorkspaceEvent, WorkspaceStore,
};

impl WorkspaceStore {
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

    pub(super) fn execute_active_request(&mut self, mut request: Request, cx: &mut Context<Self>) {
        if self.in_flight.is_some() {
            return;
        }
        let Some(request_id) = self.active_request_id() else {
            return;
        };
        let variables = self.shared_active_variables();

        let target = self.target.clone();
        let (cancel, done_rx) = match spawn_cancellable_worker("pakpos-http", move |cancel_rx| {
            let _ = replace_stored_response(&target, request_id, None);
            resolve_request_in_place(&mut request, &variables, SecretResolutionMode::Expand);
            let result = run_on_current_thread_tokio(execute(request, cancel_rx))
                .map_err(|error| format!("Could not start the request worker: {error}"))
                .and_then(|res| res.map_err(|error| error.to_string()));
            let response_storage_error =
                replace_stored_response(&target, request_id, result.as_ref().ok())
                    .err()
                    .map(|error| error.to_string());
            (result, response_storage_error)
        }) {
            Ok(handles) => handles,
            Err(error) => {
                Self::emit_toast(
                    format!("Could not start the request worker: {error}"),
                    true,
                    cx,
                );
                return;
            }
        };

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
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub fn cancel_request(&mut self, cx: &mut Context<Self>) {
        if let Some(in_flight) = self.in_flight.as_mut() {
            in_flight.cancel.cancel();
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
            Self::emit_toast(NO_ACTIVE_COLLECTION_MESSAGE, true, cx);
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

    pub(super) fn import_collection(
        &mut self,
        request: ImportCollectionRequest,
        cx: &mut Context<Self>,
    ) {
        if self.collection_op.is_some() {
            return;
        }
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |store| import_collection_into_store(request, store),
            |this, result, cx| match result {
                Ok(imported) => {
                    let format_label = imported.format.short_label();
                    let counts = format_collection_counts(
                        imported.summaries.len(),
                        imported.folders.len(),
                        imported.variables.len(),
                        ", ",
                    );
                    let mut toast = format!(
                        "Imported ‘{}’ ({counts}) from {format_label}.",
                        imported.collection.name,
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
                Err(error) => this.fail_collection_op(error, cx),
            },
        );
    }

    pub(super) fn export_collection(
        &mut self,
        request: ExportCollectionRequest,
        cx: &mut Context<Self>,
    ) {
        if self.collection_op.is_some() {
            return;
        }
        let Some(collection_id) = self.active_collection_id() else {
            Self::emit_toast(NO_ACTIVE_COLLECTION_MESSAGE, true, cx);
            return;
        };
        let reported_destination = request.destination.clone();
        let format = request.format;
        let encoding = format.effective_encoding(request.encoding);
        cx.notify();

        self.run_collection_op(
            CollectionOpKind::Blocking,
            cx,
            move |store| {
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
                Ok::<_, String>(outcome.warnings)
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

pub(super) fn import_collection_into_store(
    request: ImportCollectionRequest,
    store: &mut CollectionStore,
) -> Result<ImportedCollectionData, String> {
    let outcome = match request {
        #[cfg(test)]
        ImportCollectionRequest::File(source) => {
            let (text, directory) = read_spec_file(&source)?;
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
