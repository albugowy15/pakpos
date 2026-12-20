//! In-memory aggregate for the single open collection.
//!
//! A session loads request-list metadata eagerly but request details lazily. Each
//! entry keeps current and last-saved values so it can build a minimal
//! [`CollectionChanges`] snapshot, reconcile an older completed save, and retain
//! edits made while that save was in flight. Request details use immutable
//! [`Arc`] values to share large bodies without copying them.
//!
//! Clean inactive details are evicted to bound memory; dirty inactive details are
//! retained until a save succeeds. This module contains no UI or persistence
//! code—the GPUI workspace model updates it and the storage adapter consumes its
//! change snapshots.

use std::{collections::HashMap, sync::Arc};

use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary, RequestSummary},
    models::{Method, Request, RequestBody},
    storage::CollectionWrite,
    variables::CollectionVariable,
};

#[derive(Debug, Clone)]
struct SessionFolder {
    summary: FolderSummary,
    saved_summary: Option<FolderSummary>,
}

impl SessionFolder {
    fn is_dirty(&self) -> bool {
        self.saved_summary.as_ref() != Some(&self.summary)
    }
}

#[derive(Debug, Clone)]
struct SessionRequest {
    summary: RequestSummary,
    request: Option<Arc<Request>>,
    saved_summary: Option<RequestSummary>,
    saved_request: Option<Arc<Request>>,
}

impl SessionRequest {
    fn summary_is_dirty(&self) -> bool {
        self.saved_summary.as_ref() != Some(&self.summary)
    }

    fn request_is_dirty(&self) -> bool {
        self.saved_request.as_ref() != self.request.as_ref()
    }

    fn is_dirty(&self) -> bool {
        self.summary_is_dirty() || self.request_is_dirty()
    }
}

/// Minimal delta snapshot captured from a dirty [`CollectionSession`] for atomic persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionChanges {
    /// Collection metadata to upsert.
    pub summary: CollectionSummary,
    /// Folder summaries whose metadata changed since the last saved baseline.
    pub changed_folders: Vec<FolderSummary>,
    /// Previously persisted folder UUIDs removed from the collection.
    pub deleted_folders: Vec<Uuid>,
    /// Request summaries whose metadata changed since the last saved baseline.
    pub changed_summaries: Vec<RequestSummary>,
    /// Full request details whose payload changed since the last saved baseline.
    pub changed_requests: Vec<CollectionRequest>,
    /// Previously persisted request UUIDs removed from the collection.
    pub deleted_requests: Vec<Uuid>,
    /// Updated collection variables when dirty, or `None` if unchanged since last save.
    pub variables: Option<Arc<Vec<CollectionVariable>>>,
}

impl CollectionChanges {
    /// Borrows this delta as a zero-allocation [`CollectionWrite`] for SQLite persistence.
    #[must_use]
    pub fn as_write(&self) -> CollectionWrite<'_> {
        CollectionWrite {
            changed_folders: &self.changed_folders,
            deleted_folders: &self.deleted_folders,
            changed_summaries: &self.changed_summaries,
            changed_requests: &self.changed_requests,
            deleted_requests: &self.deleted_requests,
            variables: self.variables.as_deref().map(Vec::as_slice),
        }
    }
}

/// Borrowed view of one folder row for sidebar rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderListItem<'a> {
    /// Stable folder UUID.
    pub id: Uuid,
    /// Display name in the sidebar.
    pub name: &'a str,
    /// Zero-based ordering position within the collection.
    pub position: u32,
}

/// Borrowed view of one request row for sidebar rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestListItem<'a> {
    /// Stable request UUID.
    pub id: Uuid,
    /// Optional owning folder UUID within the collection.
    pub folder_id: Option<Uuid>,
    /// Display title in the sidebar.
    pub name: &'a str,
    /// Zero-based ordering position.
    pub position: u32,
    /// Effective HTTP method (live editor method when loaded, cached summary method otherwise).
    pub method: &'a Method,
}

/// Outcome of removing a request from a [`CollectionSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveRequestResult {
    /// `true` if the removed request was the currently active selection.
    pub removed_active: bool,
}

/// Outcome of cascade-removing a folder from a [`CollectionSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveFolderResult {
    /// `true` if the target folder existed and was removed.
    pub removed_folder: bool,
    /// Number of child requests removed with the folder.
    pub removed_request_count: usize,
    /// `true` if the active request lived inside the removed folder.
    pub removed_active: bool,
}

/// In-memory aggregate tracking the open collection's selection, baselines, and dirty state.
///
/// # Examples
///
/// ```
/// use pakpos::{collections::CollectionSummary, session::CollectionSession};
///
/// let mut session = CollectionSession::empty(CollectionSummary::new("Demo"));
/// let request_id = session.add_request();
/// assert_eq!(session.active_request(), Some(request_id));
/// assert!(session.is_dirty());
/// ```
#[derive(Debug, Clone)]
pub struct CollectionSession {
    summary: CollectionSummary,
    folders: Vec<SessionFolder>,
    deleted_folders: Vec<Uuid>,
    requests: Vec<SessionRequest>,
    deleted_requests: Vec<Uuid>,
    active_request: Option<Uuid>,
    variables: Arc<Vec<CollectionVariable>>,
    saved_variables: Arc<Vec<CollectionVariable>>,
}

impl CollectionSession {
    /// Creates an empty session for a newly created collection.
    #[must_use]
    pub fn empty(summary: CollectionSummary) -> Self {
        let variables = Arc::new(Vec::new());
        Self {
            summary,
            folders: Vec::new(),
            deleted_folders: Vec::new(),
            requests: Vec::new(),
            deleted_requests: Vec::new(),
            active_request: None,
            saved_variables: Arc::clone(&variables),
            variables,
        }
    }

    /// Creates a session initialized from persisted request summaries, selecting the first request if any.
    #[must_use]
    pub fn from_requests(summary: CollectionSummary, summaries: Vec<RequestSummary>) -> Self {
        Self::from_items_with_variables(summary, Vec::new(), summaries, Vec::new())
    }

    /// Creates a session initialized from persisted folder and request summaries,
    /// selecting the first request in visual tree order if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use pakpos::{
    ///     collections::{CollectionSummary, FolderSummary, RequestSummary},
    ///     models::Method,
    ///     session::CollectionSession,
    /// };
    ///
    /// let collection = CollectionSummary::new("API");
    /// let folder = FolderSummary::new(collection.id, "Auth", 0);
    /// let login = RequestSummary::new(collection.id, "Login", 0, Method::POST)
    ///     .with_folder(Some(folder.id));
    /// let login_id = login.id;
    /// let session = CollectionSession::from_items(collection, vec![folder], vec![login]);
    /// assert_eq!(session.active_request(), Some(login_id));
    /// ```
    #[must_use]
    pub fn from_items(
        summary: CollectionSummary,
        folders: Vec<FolderSummary>,
        summaries: Vec<RequestSummary>,
    ) -> Self {
        Self::from_items_with_variables(summary, folders, summaries, Vec::new())
    }

    /// Creates a session initialized from persisted folder summaries, request summaries,
    /// and collection variables, selecting the first request in visual tree order if any.
    #[must_use]
    pub fn from_items_with_variables(
        summary: CollectionSummary,
        mut folders: Vec<FolderSummary>,
        summaries: Vec<RequestSummary>,
        variables: Vec<CollectionVariable>,
    ) -> Self {
        folders.sort_unstable_by_key(|folder| (folder.position, folder.id));
        let folders = folders
            .into_iter()
            .map(|summary| SessionFolder {
                saved_summary: Some(summary.clone()),
                summary,
            })
            .collect::<Vec<_>>();
        let requests = summaries
            .into_iter()
            .map(|summary| SessionRequest {
                saved_summary: Some(summary.clone()),
                summary,
                request: None,
                saved_request: None,
            })
            .collect::<Vec<_>>();
        let variables = Arc::new(variables);
        let mut session = Self {
            summary,
            folders,
            deleted_folders: Vec::new(),
            requests,
            deleted_requests: Vec::new(),
            active_request: None,
            saved_variables: Arc::clone(&variables),
            variables,
        };
        session.active_request = session.first_request();
        session
    }

    /// Returns the active collection's variables slice.
    #[must_use]
    pub fn variables(&self) -> &[CollectionVariable] {
        &self.variables
    }

    /// Returns a cheap [`Arc`] clone of the active collection's variables.
    #[must_use]
    pub fn shared_variables(&self) -> Arc<Vec<CollectionVariable>> {
        Arc::clone(&self.variables)
    }

    /// Replaces the active collection's variables, returning `true` when changed.
    ///
    /// Reuses the saved baseline allocation when an edit reverts back to the last
    /// persisted state so the session becomes clean again without cloning.
    pub fn set_variables(&mut self, variables: Vec<CollectionVariable>) -> bool {
        if *self.variables == variables {
            return false;
        }
        self.variables = if *self.saved_variables == variables {
            Arc::clone(&self.saved_variables)
        } else {
            Arc::new(variables)
        };
        true
    }

    /// Returns the open collection's metadata summary.
    #[must_use]
    pub const fn summary(&self) -> &CollectionSummary {
        &self.summary
    }

    /// Returns the UUID of the currently selected request, if any.
    #[must_use]
    pub const fn active_request(&self) -> Option<Uuid> {
        self.active_request
    }

    /// Returns the UUID of the first request in visual tree order:
    /// first request inside the first non-empty folder (ordered by folder `(position, id)`
    /// then request `(position, id)`), falling back to the first root request.
    #[must_use]
    pub fn first_request(&self) -> Option<Uuid> {
        select_first_request(
            self.folders.iter().map(|folder| &folder.summary),
            self.requests.iter().map(|request| &request.summary),
        )
    }

    /// Computes the first request UUID in visual tree order from borrowed folder and request
    /// summaries without cloning metadata or constructing a [`CollectionSession`].
    #[must_use]
    pub fn first_request_in_tree_order(
        folders: &[FolderSummary],
        summaries: &[RequestSummary],
    ) -> Option<Uuid> {
        select_first_request(folders, summaries)
    }

    /// Returns the number of folders in this session.
    #[must_use]
    pub const fn folder_count(&self) -> usize {
        self.folders.len()
    }

    /// Returns the display name of `folder_id`, if it exists in this session.
    #[must_use]
    pub fn folder_name(&self, folder_id: Uuid) -> Option<&str> {
        self.folders
            .iter()
            .find(|folder| folder.summary.id == folder_id)
            .map(|folder| folder.summary.name.as_str())
    }

    /// Returns the number of requests currently inside `folder_id`.
    #[must_use]
    pub fn folder_request_count(&self, folder_id: Uuid) -> usize {
        self.requests
            .iter()
            .filter(|request| request.summary.folder_id == Some(folder_id))
            .count()
    }

    /// Returns the owning folder UUID for `request_id`, if the request exists and is inside a folder.
    #[must_use]
    pub fn request_folder_id(&self, request_id: Uuid) -> Option<Uuid> {
        self.requests
            .iter()
            .find(|request| request.summary.id == request_id)
            .and_then(|request| request.summary.folder_id)
    }

    /// Returns ordered `(summary, loaded_request)` sources for all child requests of `folder_id`.
    #[must_use]
    pub fn folder_request_sources(
        &self,
        folder_id: Uuid,
    ) -> Vec<(RequestSummary, Option<Arc<Request>>)> {
        let mut children: Vec<(RequestSummary, Option<Arc<Request>>)> = self
            .requests
            .iter()
            .filter(|request| request.summary.folder_id == Some(folder_id))
            .map(|request| {
                (
                    request.summary.clone(),
                    request.request.as_ref().map(Arc::clone),
                )
            })
            .collect();
        children.sort_unstable_by_key(|(summary, _)| (summary.position, summary.id));
        children
    }

    /// Iterates over lightweight sidebar entries for all folders in collection order.
    pub fn folder_items(&self) -> impl Iterator<Item = FolderListItem<'_>> {
        self.folders.iter().map(|folder| FolderListItem {
            id: folder.summary.id,
            name: &folder.summary.name,
            position: folder.summary.position,
        })
    }

    /// Returns the display name of `request_id`, if it exists in this session.
    #[must_use]
    pub fn request_name(&self, request_id: Uuid) -> Option<&str> {
        self.requests
            .iter()
            .find(|request| request.summary.id == request_id)
            .map(|request| request.summary.name.as_str())
    }

    /// Returns a reference to the loaded [`Request`] details for `request_id`, if resident in memory.
    #[must_use]
    pub fn request(&self, request_id: Uuid) -> Option<&Request> {
        self.requests
            .iter()
            .find(|request| request.summary.id == request_id)
            .and_then(|request| request.request.as_deref())
    }

    /// Returns a cheap [`Arc`] clone of the loaded [`Request`] details for `request_id`, if resident.
    #[must_use]
    pub fn shared_request(&self, request_id: Uuid) -> Option<Arc<Request>> {
        self.requests
            .iter()
            .find(|entry| entry.summary.id == request_id)
            .and_then(|entry| entry.request.as_ref().map(Arc::clone))
    }

    /// Returns the summary and optionally loaded request details for `request_id`.
    #[must_use]
    pub fn request_source(
        &self,
        request_id: Uuid,
    ) -> Option<(RequestSummary, Option<Arc<Request>>)> {
        self.requests
            .iter()
            .find(|request| request.summary.id == request_id)
            .map(|request| {
                (
                    request.summary.clone(),
                    request.request.as_ref().map(Arc::clone),
                )
            })
    }

    /// Iterates over lightweight sidebar entries for all requests in collection order.
    pub fn request_items(&self) -> impl Iterator<Item = RequestListItem<'_>> {
        self.requests.iter().map(|request| RequestListItem {
            id: request.summary.id,
            folder_id: request.summary.folder_id,
            name: &request.summary.name,
            position: request.summary.position,
            method: request
                .request
                .as_ref()
                .map_or(&request.summary.method, |request| &request.method),
        })
    }

    /// Returns `true` when any folder, request summary, loaded detail, variable, or deletion awaits persistence.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        !self.deleted_folders.is_empty()
            || !self.deleted_requests.is_empty()
            || self.variables != self.saved_variables
            || self.folders.iter().any(SessionFolder::is_dirty)
            || self.requests.iter().any(SessionRequest::is_dirty)
    }

    /// Records the latest editor state for the active request without cloning unchanged baselines.
    pub fn capture_active(&mut self, request: Request) {
        let Some(active_id) = self.active_request else {
            return;
        };
        let Some(entry) = self
            .requests
            .iter_mut()
            .find(|entry| entry.summary.id == active_id)
        else {
            return;
        };
        // Reuse the saved allocation when an edit is reverted, and keep the
        // existing allocation when the view captures an unchanged editor.
        entry.summary.method = request.method.clone();
        if entry.request.as_deref() == Some(&request) {
            return;
        }
        entry.request = Some(match &entry.saved_request {
            Some(saved) if **saved == request => Arc::clone(saved),
            _ => Arc::new(request),
        });
    }

    /// Selects `request_id`, evicts clean inactive details, and reports whether its details are loaded.
    pub fn select_request(&mut self, request_id: Uuid) -> Option<bool> {
        let request = self
            .requests
            .iter()
            .find(|request| request.summary.id == request_id)?;
        let loaded = request.request.is_some();
        self.active_request = Some(request_id);
        self.release_inactive_requests();
        Some(loaded)
    }

    /// Merges request details loaded from SQLite without overwriting newer local metadata edits.
    pub fn apply_loaded_request(&mut self, loaded: CollectionRequest) -> bool {
        let request_id = loaded.summary.id;
        let Some(request) = self
            .requests
            .iter_mut()
            .find(|request| request.summary.id == request_id)
        else {
            return false;
        };
        // The load may finish after a local rename. Refresh saved metadata, but
        // never overwrite a newer summary edit with the older database value.
        if !request.summary_is_dirty() {
            request.summary = loaded.summary.clone();
        }
        request.summary.method = loaded.request.method.clone();
        request.saved_summary = Some(loaded.summary);
        request.request = Some(Arc::clone(&loaded.request));
        request.saved_request = Some(loaded.request);
        true
    }

    /// Reconciles an already-persisted body-mode switch from SQLite without
    /// marking the request dirty again.
    pub fn apply_body_mode_switch(
        &mut self,
        request_id: Uuid,
        body: RequestBody,
    ) -> Option<Arc<Request>> {
        let entry = self
            .requests
            .iter_mut()
            .find(|entry| entry.summary.id == request_id)?;
        let existing = entry.request.as_deref()?;
        // Build the replacement request directly so switching away from a large
        // body never clones the outgoing payload just to overwrite it.
        let updated = Request {
            method: existing.method.clone(),
            url: existing.url.clone(),
            params: existing.params.clone(),
            headers: existing.headers.clone(),
            body,
        };
        let shared = Arc::new(updated);
        entry.request = Some(Arc::clone(&shared));
        entry.saved_request = Some(Arc::clone(&shared));
        Some(shared)
    }

    /// Appends a new folder at the end of the collection's folder list and returns its UUID.
    pub fn add_folder(&mut self, name: impl Into<String>) -> Uuid {
        let folder = FolderSummary::new(self.summary.id, name, self.next_folder_position());
        let folder_id = folder.id;
        self.push_folder(folder);
        folder_id
    }

    /// Renames `folder_id` if it exists and the new name differs, returning whether a change occurred.
    pub fn rename_folder(&mut self, folder_id: Uuid, name: impl Into<String>) -> bool {
        let Some(folder) = self
            .folders
            .iter_mut()
            .find(|folder| folder.summary.id == folder_id)
        else {
            return false;
        };
        let name = name.into();
        if folder.summary.name == name {
            return false;
        }
        folder.summary.name = name;
        true
    }

    /// Creates a duplicated folder named `"{source_folder_name} copy"` containing fresh
    /// request entries that share the provided `Arc<Request>` payloads without cloning bodies.
    pub fn duplicate_folder(
        &mut self,
        source_folder_name: &str,
        child_requests: impl IntoIterator<Item = (String, Arc<Request>)>,
    ) -> Uuid {
        let folder = FolderSummary::new(
            self.summary.id,
            format!("{source_folder_name} copy"),
            self.next_folder_position(),
        );
        let folder_id = folder.id;
        self.push_folder(folder);
        for (index, (name, request)) in child_requests.into_iter().enumerate() {
            let position = u32::try_from(index).unwrap_or(u32::MAX);
            let duplicated = CollectionRequest::new(self.summary.id, name, position, request)
                .with_folder(Some(folder_id));
            self.requests.push(SessionRequest {
                summary: duplicated.summary,
                request: Some(duplicated.request),
                saved_summary: None,
                saved_request: None,
            });
        }
        folder_id
    }

    /// Removes `folder_id` and cascade-removes all requests inside it.
    pub fn remove_folder(&mut self, folder_id: Uuid) -> RemoveFolderResult {
        let Some(index) = self
            .folders
            .iter()
            .position(|folder| folder.summary.id == folder_id)
        else {
            return RemoveFolderResult {
                removed_folder: false,
                removed_request_count: 0,
                removed_active: false,
            };
        };
        let removed_folder = self.folders.remove(index);
        if removed_folder.saved_summary.is_some() {
            self.deleted_folders.push(folder_id);
        }

        let mut removed_request_count = 0;
        let mut removed_active = false;
        let active_request = self.active_request;
        self.requests.retain(|request| {
            if request.summary.folder_id == Some(folder_id) {
                removed_request_count += 1;
                if active_request == Some(request.summary.id) {
                    removed_active = true;
                }
                if request.saved_summary.is_some() {
                    self.deleted_requests.push(request.summary.id);
                }
                false
            } else {
                true
            }
        });

        if removed_active {
            self.active_request = self.first_request();
        }
        RemoveFolderResult {
            removed_folder: true,
            removed_request_count,
            removed_active,
        }
    }

    /// Appends a new default HTTP request at the collection root, selects it, and returns its UUID.
    pub fn add_request(&mut self) -> Uuid {
        self.add_request_in_folder(None)
    }

    /// Appends a new default HTTP request inside `folder_id` (or root when `None`), selects it,
    /// and returns its UUID.
    pub fn add_request_in_folder(&mut self, folder_id: Option<Uuid>) -> Uuid {
        self.add_request_with_folder(folder_id, Request::default())
    }

    /// Appends a new root request initialized with `request`, selects it, and returns its UUID.
    pub fn add_request_with(&mut self, request: Request) -> Uuid {
        self.add_request_with_folder(None, request)
    }

    /// Appends a new request initialized with `request` inside `folder_id` (or root when `None`),
    /// selects it, and returns its UUID.
    pub fn add_request_with_folder(&mut self, folder_id: Option<Uuid>, request: Request) -> Uuid {
        let folder_id = folder_id.filter(|id| self.has_folder(*id));
        let position = self.next_request_position(folder_id);
        let request = CollectionRequest::new(self.summary.id, "HTTP Request", position, request)
            .with_folder(folder_id);
        let request_id = request.summary.id;
        self.requests.push(SessionRequest {
            summary: request.summary,
            request: Some(request.request),
            saved_summary: None,
            saved_request: None,
        });
        self.active_request = Some(request_id);
        self.release_inactive_requests();
        request_id
    }

    /// Duplicates `source_summary` and its shared `request` payload into the same folder as a new
    /// active request.
    pub fn duplicate_request(
        &mut self,
        source_summary: &RequestSummary,
        request: Arc<Request>,
    ) -> Uuid {
        let folder_id = source_summary.folder_id.filter(|id| self.has_folder(*id));
        let duplicate = CollectionRequest::new(
            self.summary.id,
            format!("{} copy", source_summary.name),
            self.next_request_position(folder_id),
            request,
        )
        .with_folder(folder_id);
        let request_id = duplicate.summary.id;
        self.requests.push(SessionRequest {
            summary: duplicate.summary,
            request: Some(duplicate.request),
            saved_summary: None,
            saved_request: None,
        });
        self.active_request = Some(request_id);
        self.release_inactive_requests();
        request_id
    }

    /// Moves `request_id` into `target_folder_id` (or collection root when `None`) without loading
    /// or cloning its request body, returning `true` when membership changed.
    pub fn move_request_to_folder(
        &mut self,
        request_id: Uuid,
        target_folder_id: Option<Uuid>,
    ) -> bool {
        if let Some(folder_id) = target_folder_id
            && !self.has_folder(folder_id)
        {
            return false;
        }
        let Some(index) = self
            .requests
            .iter()
            .position(|request| request.summary.id == request_id)
        else {
            return false;
        };
        if self.requests[index].summary.folder_id == target_folder_id {
            return false;
        }
        let position = self.next_request_position(target_folder_id);
        self.requests[index].summary.folder_id = target_folder_id;
        self.requests[index].summary.position = position;
        true
    }

    /// Renames `request_id` if it exists and the new name differs, returning whether a change occurred.
    pub fn rename_request(&mut self, request_id: Uuid, name: impl Into<String>) -> bool {
        let name = name.into();
        let Some(request) = self
            .requests
            .iter_mut()
            .find(|request| request.summary.id == request_id)
        else {
            return false;
        };
        if request.summary.name == name {
            return false;
        }
        request.summary.name = name;
        true
    }

    /// Removes `request_id` from the session, recording a pending deletion if it was previously saved.
    pub fn remove_request(&mut self, request_id: Uuid) -> RemoveRequestResult {
        let removed_active = self.active_request == Some(request_id);
        if let Some(index) = self
            .requests
            .iter()
            .position(|request| request.summary.id == request_id)
        {
            let removed = self.requests.remove(index);
            if removed.saved_summary.is_some() {
                self.deleted_requests.push(removed.summary.id);
            }
        }
        if removed_active {
            self.active_request = self.first_request();
        }
        RemoveRequestResult { removed_active }
    }

    /// Builds a minimal [`CollectionChanges`] delta for persistence, or returns `None` if clean.
    #[must_use]
    pub fn pending_changes(&self) -> Option<CollectionChanges> {
        if !self.is_dirty() {
            return None;
        }
        let changed_folders = self
            .folders
            .iter()
            .filter(|folder| folder.is_dirty())
            .map(|folder| folder.summary.clone())
            .collect();
        let changed_summaries = self
            .requests
            .iter()
            .filter(|request| request.summary_is_dirty())
            .map(|request| request.summary.clone())
            .collect();
        let changed_requests = self
            .requests
            .iter()
            .filter(|request| request.request_is_dirty())
            .filter_map(|request| {
                Some(CollectionRequest {
                    summary: request.summary.clone(),
                    request: request.request.as_ref().map(Arc::clone)?,
                })
            })
            .collect();
        let variables =
            (self.variables != self.saved_variables).then(|| Arc::clone(&self.variables));
        Some(CollectionChanges {
            summary: self.summary.clone(),
            changed_folders,
            deleted_folders: self.deleted_folders.clone(),
            changed_summaries,
            changed_requests,
            deleted_requests: self.deleted_requests.clone(),
            variables,
        })
    }

    /// Reconciles saved baselines against a completed [`CollectionChanges`] snapshot and evicts clean inactive details.
    pub fn apply_saved(&mut self, saved: &CollectionChanges) {
        if self.summary.id != saved.summary.id {
            return;
        }
        let saved_folders = saved
            .changed_folders
            .iter()
            .map(|folder| (folder.id, folder))
            .collect::<HashMap<_, _>>();
        let saved_summaries = saved
            .changed_summaries
            .iter()
            .map(|summary| (summary.id, summary))
            .collect::<HashMap<_, _>>();
        let saved_requests = saved
            .changed_requests
            .iter()
            .map(|request| (request.summary.id, &request.request))
            .collect::<HashMap<_, _>>();
        self.deleted_folders
            .retain(|id| !saved.deleted_folders.contains(id));
        self.deleted_requests
            .retain(|id| !saved.deleted_requests.contains(id));
        // Reconcile against the exact snapshot that completed. Current values
        // are deliberately untouched, so edits made during the save stay dirty.
        for folder in &mut self.folders {
            if let Some(saved_folder) = saved_folders.get(&folder.summary.id) {
                folder.saved_summary = Some((*saved_folder).clone());
            }
        }
        for request in &mut self.requests {
            if let Some(saved_summary) = saved_summaries.get(&request.summary.id) {
                request.saved_summary = Some((*saved_summary).clone());
            }
            if let Some(saved_request) = saved_requests.get(&request.summary.id) {
                request.saved_request = Some(Arc::clone(saved_request));
            }
        }
        if let Some(saved_vars) = &saved.variables {
            self.saved_variables = Arc::clone(saved_vars);
        }
        self.release_inactive_requests();
    }

    fn release_inactive_requests(&mut self) {
        for entry in &mut self.requests {
            if Some(entry.summary.id) != self.active_request && !entry.request_is_dirty() {
                // Method metadata must survive eviction for the sidebar.
                if let Some(request) = &entry.request {
                    entry.summary.method = request.method.clone();
                }
                entry.request = None;
                entry.saved_request = None;
            }
        }
    }

    fn push_folder(&mut self, folder: FolderSummary) {
        let needs_sort = self.folders.last().is_some_and(|last| {
            (last.summary.position, last.summary.id) > (folder.position, folder.id)
        });
        self.folders.push(SessionFolder {
            summary: folder,
            saved_summary: None,
        });
        if needs_sort {
            self.folders
                .sort_unstable_by_key(|entry| (entry.summary.position, entry.summary.id));
        }
    }

    fn has_folder(&self, folder_id: Uuid) -> bool {
        self.folders
            .iter()
            .any(|folder| folder.summary.id == folder_id)
    }

    fn next_folder_position(&self) -> u32 {
        self.folders
            .iter()
            .map(|folder| folder.summary.position)
            .max()
            .map_or(0, |position| position.saturating_add(1))
    }

    fn next_request_position(&self, folder_id: Option<Uuid>) -> u32 {
        self.requests
            .iter()
            .filter(|request| request.summary.folder_id == folder_id)
            .map(|request| request.summary.position)
            .max()
            .map_or(0, |position| position.saturating_add(1))
    }
}

fn select_first_request<'a>(
    folders: impl IntoIterator<Item = &'a FolderSummary>,
    summaries: impl IntoIterator<Item = &'a RequestSummary>,
) -> Option<Uuid> {
    let folder_positions: HashMap<Uuid, u32> = folders
        .into_iter()
        .map(|folder| (folder.id, folder.position))
        .collect();

    let mut best_in_folder: Option<(u32, Uuid, u32, Uuid)> = None;
    let mut best_root: Option<(u32, Uuid)> = None;
    let mut best_orphan: Option<(u32, Uuid)> = None;

    for summary in summaries {
        if let Some(folder_id) = summary.folder_id {
            if let Some(&folder_pos) = folder_positions.get(&folder_id) {
                let key = (folder_pos, folder_id, summary.position, summary.id);
                if best_in_folder.is_none_or(|best_key| key < best_key) {
                    best_in_folder = Some(key);
                }
            } else if best_in_folder.is_none() && best_root.is_none() {
                let key = (summary.position, summary.id);
                if best_orphan.is_none_or(|best_key| key < best_key) {
                    best_orphan = Some(key);
                }
            }
        } else if best_in_folder.is_none() {
            let key = (summary.position, summary.id);
            if best_root.is_none_or(|best_key| key < best_key) {
                best_root = Some(key);
            }
        }
    }

    best_in_folder
        .map(|(_, _, _, id)| id)
        .or_else(|| best_root.map(|(_, id)| id))
        .or_else(|| best_orphan.map(|(_, id)| id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_session() -> (CollectionSession, Uuid) {
        let summary = CollectionSummary::new("API");
        let saved = CollectionRequest::new(summary.id, "List users", 0, Request::default());
        let id = saved.summary.id;
        let mut session = CollectionSession::from_requests(summary, vec![saved.summary.clone()]);
        assert!(session.apply_loaded_request(saved));
        (session, id)
    }

    #[test]
    fn snapshots_share_payloads_and_unchanged_captures_keep_the_baseline() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let original = session.shared_request(id).unwrap();
        assert!(Arc::ptr_eq(
            &original,
            session.requests[0].saved_request.as_ref().unwrap()
        ));
        session.capture_active((*original).clone());
        assert!(Arc::ptr_eq(&original, &session.shared_request(id).unwrap()));
        let edit = Request {
            url: "https://example.com".into(),
            ..Request::default()
        };
        session.capture_active(edit);
        let current = session.shared_request(id).unwrap();
        let changes = session.pending_changes().unwrap();
        assert!(Arc::ptr_eq(&current, &changes.changed_requests[0].request));
        session.apply_saved(&changes);
        assert!(Arc::ptr_eq(
            &current,
            session.requests[0].saved_request.as_ref().unwrap()
        ));
        assert!(!session.is_dirty());
    }

    #[test]
    fn navigation_evicts_clean_details_but_retains_dirty_edits_until_saved() {
        let (mut session, first) = saved_session();
        session.select_request(first);
        let original = Arc::downgrade(&session.shared_request(first).unwrap());
        let second = session.add_request();
        assert!(session.request(first).is_none());
        assert!(original.upgrade().is_none());
        assert_eq!(
            session
                .request_items()
                .find(|item| item.id == first)
                .unwrap()
                .method,
            Method::GET
        );
        session.capture_active(Request {
            method: Method::POST,
            url: "https://example.com".into(),
            ..Request::default()
        });
        let changes = session.pending_changes().unwrap();
        session.select_request(first);
        assert!(
            session.request(second).is_some(),
            "unsaved edits must survive navigation and save failures"
        );
        session.apply_saved(&changes);
        assert!(session.request(second).is_none());
        assert_eq!(
            session
                .request_items()
                .find(|item| item.id == second)
                .unwrap()
                .method,
            Method::POST
        );
        assert!(!session.is_dirty());
    }

    #[test]
    fn reloading_evicted_details_preserves_an_unsaved_rename() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let stored = CollectionRequest {
            summary: session.requests[0].summary.clone(),
            request: session.shared_request(id).unwrap(),
        };
        session.rename_request(id, "Pending rename");
        session.add_request();
        assert!(session.request(id).is_none());
        session.select_request(id);
        session.apply_loaded_request(stored);
        assert_eq!(session.request_name(id), Some("Pending rename"));
        assert!(
            session
                .pending_changes()
                .unwrap()
                .changed_summaries
                .iter()
                .any(|summary| summary.id == id && summary.name == "Pending rename")
        );
    }

    #[test]
    fn duplicated_details_are_shared_until_an_edit_replaces_them() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let (summary, Some(source)) = session.request_source(id).unwrap() else {
            panic!("loaded request");
        };
        let duplicate = session.duplicate_request(&summary, Arc::clone(&source));
        assert!(Arc::ptr_eq(
            &source,
            &session.shared_request(duplicate).unwrap()
        ));
        session.capture_active(Request {
            url: "https://changed.example".into(),
            ..Request::default()
        });
        assert_ne!(source.url, session.request(duplicate).unwrap().url);
    }

    #[test]
    fn reverting_an_edit_reuses_the_saved_payload() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let original = session.shared_request(id).unwrap();
        session.capture_active(Request {
            url: "https://changed.example".into(),
            ..Request::default()
        });
        session.capture_active((*original).clone());
        assert!(Arc::ptr_eq(&original, &session.shared_request(id).unwrap()));
        assert!(!session.is_dirty());
    }

    #[test]
    fn loaded_session_starts_clean_and_request_bodies_stay_lazy() {
        let summary = CollectionSummary::new("API");
        let item = RequestSummary::new(summary.id, "List users", 0, Method::GET);
        let id = item.id;
        let session = CollectionSession::from_requests(summary, vec![item]);

        assert!(!session.is_dirty());
        assert!(session.request(id).is_none());
        assert_eq!(session.active_request(), Some(id));
    }

    #[test]
    fn removing_the_active_request_selects_the_first_remaining_request() {
        let summary = CollectionSummary::new("API");
        let mut session = CollectionSession::empty(summary);
        let first = session.add_request();
        let removed = session.add_request();
        session.add_request();
        session.select_request(removed);

        let result = session.remove_request(removed);

        assert!(result.removed_active);
        assert_eq!(session.active_request(), Some(first));
    }

    #[test]
    fn adding_renaming_and_deleting_are_tracked_as_changes() {
        let summary = CollectionSummary::new("API");
        let mut session = CollectionSession::empty(summary);
        let id = session.add_request();
        assert!(session.rename_request(id, "Create user"));

        let changes = session.pending_changes().unwrap();
        assert_eq!(changes.changed_summaries[0].name, "Create user");
        assert_eq!(changes.changed_requests.len(), 1);
        assert_eq!(changes.deleted_requests, Vec::<Uuid>::new());

        session.apply_saved(&changes);
        assert!(!session.is_dirty());
        let removed = session.remove_request(id);
        assert!(removed.removed_active);
        assert_eq!(
            session.pending_changes().unwrap().deleted_requests,
            vec![id]
        );
    }

    #[test]
    fn edit_during_save_remains_dirty_after_older_snapshot_succeeds() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let first_edit = Request {
            url: "https://first.example".into(),
            ..Request::default()
        };
        session.capture_active(first_edit);
        let pending = session.pending_changes().unwrap();

        let second_edit = Request {
            url: "https://second.example".into(),
            ..Request::default()
        };
        session.capture_active(second_edit);
        session.apply_saved(&pending);

        assert!(session.is_dirty());
        assert_eq!(
            session.pending_changes().unwrap().changed_requests[0]
                .request
                .url,
            "https://second.example"
        );
    }

    #[test]
    fn applying_a_save_for_another_collection_does_nothing() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let edit = Request {
            url: "https://example.com".into(),
            ..Request::default()
        };
        session.capture_active(edit);
        let mut pending = session.pending_changes().unwrap();
        pending.summary = CollectionSummary::new("Other");

        session.apply_saved(&pending);

        assert!(session.is_dirty());
    }

    #[test]
    fn applying_body_mode_switch_updates_current_and_saved_baselines() {
        let (mut session, id) = saved_session();
        session.select_request(id);
        let switched = session
            .apply_body_mode_switch(id, RequestBody::Xml("<ok/>".to_owned()))
            .expect("active request loaded");
        assert_eq!(switched.body, RequestBody::Xml("<ok/>".to_owned()));
        assert!(!session.is_dirty());
    }

    #[test]
    fn folder_crud_and_in_flight_rename_reconcile_cleanly() {
        let summary = CollectionSummary::new("API");
        let mut session = CollectionSession::empty(summary);
        let folder_id = session.add_folder("Auth");
        assert_eq!(session.folder_name(folder_id), Some("Auth"));
        assert!(session.is_dirty());

        let first_save = session.pending_changes().unwrap();
        assert_eq!(first_save.changed_folders.len(), 1);
        assert_eq!(first_save.changed_folders[0].name, "Auth");

        // Rename while first save is in flight.
        assert!(session.rename_folder(folder_id, "Authentication"));
        assert!(!session.rename_folder(folder_id, "Authentication"));
        session.apply_saved(&first_save);

        assert!(session.is_dirty());
        let second_save = session.pending_changes().unwrap();
        assert_eq!(second_save.changed_folders.len(), 1);
        assert_eq!(second_save.changed_folders[0].name, "Authentication");
        session.apply_saved(&second_save);
        assert!(!session.is_dirty());
    }

    #[test]
    fn duplicating_folder_shares_request_payloads_and_evicts_after_save() {
        let (mut session, root_id) = saved_session();
        let folder_id = session.add_folder("Users");
        let child_id = session.add_request_in_folder(Some(folder_id));
        assert!(session.rename_request(child_id, "List users"));
        session.capture_active(Request {
            url: "https://example.com/users".into(),
            ..Request::default()
        });
        let source_arc = session.shared_request(child_id).unwrap();

        let copy_folder = session.duplicate_folder(
            "Users",
            vec![("List users".to_owned(), Arc::clone(&source_arc))],
        );
        assert_eq!(session.folder_name(copy_folder), Some("Users copy"));
        assert_eq!(session.folder_request_count(copy_folder), 1);

        let copy_sources = session.folder_request_sources(copy_folder);
        assert_eq!(copy_sources.len(), 1);
        let (copy_summary, Some(copy_arc)) = &copy_sources[0] else {
            panic!("duplicated child request must be resident until saved");
        };
        assert!(Arc::ptr_eq(&source_arc, copy_arc));
        assert_eq!(copy_summary.folder_id, Some(copy_folder));
        assert_eq!(copy_summary.position, 0);

        // Select root so duplicated child is inactive; saving evicts its payload.
        session.select_request(root_id);
        let changes = session.pending_changes().unwrap();
        assert_eq!(changes.changed_folders.len(), 2);
        session.apply_saved(&changes);
        assert!(!session.is_dirty());
        assert!(session.request(copy_summary.id).is_none());
    }

    #[test]
    fn removing_folder_cascades_children_including_active_and_moved_into_unsaved_folder() {
        let (mut session, saved_root) = saved_session();
        let fallback_root = session.add_request();
        assert!(session.rename_request(fallback_root, "Fallback"));
        let save = session.pending_changes().unwrap();
        session.apply_saved(&save);

        // Move a previously saved request into a brand-new unsaved folder, then delete the folder.
        let unsaved_folder = session.add_folder("Temp");
        assert!(session.move_request_to_folder(saved_root, Some(unsaved_folder)));
        let active_in_folder = session.add_request_in_folder(Some(unsaved_folder));
        assert_eq!(session.active_request(), Some(active_in_folder));

        let removed = session.remove_folder(unsaved_folder);
        assert_eq!(
            removed,
            RemoveFolderResult {
                removed_folder: true,
                removed_request_count: 2,
                removed_active: true,
            }
        );
        assert_eq!(session.active_request(), Some(fallback_root));

        let changes = session.pending_changes().unwrap();
        // Unsaved folder does not need a SQL DELETE, but the previously saved request moved into it does.
        assert_eq!(changes.deleted_folders, Vec::<Uuid>::new());
        assert_eq!(changes.deleted_requests, vec![saved_root]);
    }

    #[test]
    fn moving_unloaded_request_to_folder_does_not_load_body_and_marks_summary_dirty() {
        let summary = CollectionSummary::new("API");
        let folder = FolderSummary::new(summary.id, "Auth", 0);
        let req = RequestSummary::new(summary.id, "Login", 0, Method::POST);
        let req_id = req.id;
        let mut session = CollectionSession::from_items(summary, vec![folder.clone()], vec![req]);

        assert!(session.request(req_id).is_none());
        assert!(session.move_request_to_folder(req_id, Some(folder.id)));
        assert!(!session.move_request_to_folder(req_id, Some(folder.id)));
        assert!(session.request(req_id).is_none());
        assert_eq!(session.request_folder_id(req_id), Some(folder.id));

        let changes = session.pending_changes().unwrap();
        assert_eq!(changes.changed_requests, Vec::<CollectionRequest>::new());
        assert_eq!(changes.changed_summaries.len(), 1);
        assert_eq!(changes.changed_summaries[0].folder_id, Some(folder.id));
    }

    #[test]
    fn duplicate_request_preserves_folder_and_first_request_follows_tree_order() {
        let summary = CollectionSummary::new("API");
        let folder_a = FolderSummary::new(summary.id, "Empty", 0);
        let folder_b = FolderSummary::new(summary.id, "Auth", 1);
        let root_req = RequestSummary::new(summary.id, "Root", 0, Method::GET);
        let folder_req = RequestSummary::new(summary.id, "Login", 0, Method::POST)
            .with_folder(Some(folder_b.id));
        let folder_req_id = folder_req.id;
        let session = CollectionSession::from_items(
            summary,
            vec![folder_b.clone(), folder_a],
            vec![root_req, folder_req],
        );
        // Folder items appear above loose root requests.
        assert_eq!(session.first_request(), Some(folder_req_id));
        assert_eq!(session.active_request(), Some(folder_req_id));

        let mut session = session;
        let (source_summary, _) = session.request_source(folder_req_id).unwrap();
        let dup_id = session.duplicate_request(&source_summary, Arc::new(Request::default()));
        assert_eq!(session.request_folder_id(dup_id), Some(folder_b.id));
        assert_eq!(session.folder_request_count(folder_b.id), 2);
    }

    #[test]
    fn variable_edits_track_dirty_state_reconcile_concurrent_saves_and_reuse_baseline() {
        use crate::variables::CollectionVariable;

        let summary = CollectionSummary::new("Vars API");
        let initial = vec![CollectionVariable::enabled("host", "api.example")];
        let mut session = CollectionSession::from_items_with_variables(
            summary,
            Vec::new(),
            Vec::new(),
            initial.clone(),
        );
        assert!(!session.is_dirty());
        let baseline_ptr = session.shared_variables();

        assert!(!session.set_variables(initial.clone()));
        assert!(!session.is_dirty());

        let updated = vec![CollectionVariable::enabled("host", "staging.example")];
        assert!(session.set_variables(updated.clone()));
        assert!(session.is_dirty());

        // Reverting to the saved baseline clears dirty state and reuses the baseline Arc.
        assert!(session.set_variables(initial));
        assert!(!session.is_dirty());
        assert!(Arc::ptr_eq(&baseline_ptr, &session.shared_variables()));

        // Edit -> capture snapshot -> make concurrent edit -> apply older snapshot stays dirty.
        assert!(session.set_variables(updated.clone()));
        let snapshot = session.pending_changes().unwrap();
        assert_eq!(snapshot.variables.as_deref(), Some(&updated));

        let concurrent = vec![
            CollectionVariable::enabled("host", "prod.example"),
            CollectionVariable::secret("token", "s3cr3t"),
        ];
        assert!(session.set_variables(concurrent.clone()));
        session.apply_saved(&snapshot);
        assert!(session.is_dirty());
        assert_eq!(session.variables(), concurrent.as_slice());

        let follow_up = session.pending_changes().unwrap();
        session.apply_saved(&follow_up);
        assert!(!session.is_dirty());
    }
}
