//! Persistent collection domain values shared across application and storage.
//!
//! [`CollectionSummary`] identifies a collection, [`FolderSummary`] identifies a
//! single-level folder inside a collection, [`RequestSummary`] carries the
//! lightweight metadata needed by the sidebar, and [`CollectionRequest`] pairs a
//! summary with lazily loaded request details. UUIDs, rather than display names or
//! list positions, are the stable identities.
//!
//! `RequestSummary::method` is a read-side cache used for list rendering. It is
//! intentionally excluded from equality because method changes belong to the
//! request detail record, not summary-metadata dirty tracking.

use std::sync::Arc;

use uuid::Uuid;

use crate::models::{Method, Request};

/// Stable identifier and display name for a persisted request collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionSummary {
    /// Stable collection UUID.
    pub id: Uuid,
    /// User-visible collection name.
    pub name: String,
}

impl CollectionSummary {
    /// Creates a new collection summary with a freshly generated v4 UUID.
    ///
    /// # Examples
    ///
    /// ```
    /// use pakpos::collections::CollectionSummary;
    ///
    /// let summary = CollectionSummary::new("Payments API");
    /// assert_eq!(summary.name, "Payments API");
    /// ```
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
        }
    }
}

/// Lightweight metadata for a single-level folder belonging to a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSummary {
    /// Stable folder UUID.
    pub id: Uuid,
    /// Owning collection UUID.
    pub collection_id: Uuid,
    /// User-visible folder name in the sidebar.
    pub name: String,
    /// Zero-based ordering index within the collection.
    pub position: u32,
}

impl FolderSummary {
    /// Creates lightweight metadata for a new folder with a fresh v4 UUID.
    ///
    /// # Examples
    ///
    /// ```
    /// use pakpos::collections::{CollectionSummary, FolderSummary};
    ///
    /// let collection = CollectionSummary::new("Payments API");
    /// let folder = FolderSummary::new(collection.id, "Auth", 0);
    /// assert_eq!(folder.collection_id, collection.id);
    /// assert_eq!(folder.name, "Auth");
    /// ```
    #[must_use]
    pub fn new(collection_id: Uuid, name: impl Into<String>, position: u32) -> Self {
        Self {
            id: Uuid::new_v4(),
            collection_id,
            name: name.into(),
            position,
        }
    }

    /// Returns the deterministic ordering key `(position, id)` for this folder.
    #[must_use]
    pub const fn sort_key(&self) -> (u32, Uuid) {
        (self.position, self.id)
    }
}

/// Lightweight metadata for a request belonging to a collection.
#[derive(Debug, Clone)]
pub struct RequestSummary {
    /// Stable request UUID.
    pub id: Uuid,
    /// Owning collection UUID.
    pub collection_id: Uuid,
    /// Optional owning folder UUID within the same collection.
    pub folder_id: Option<Uuid>,
    /// User-visible request title in the sidebar.
    pub name: String,
    /// Zero-based ordering index within the collection root or owning folder.
    pub position: u32,
    /// Request method metadata used by the sidebar without loading request bodies.
    pub method: Method,
}

impl PartialEq for RequestSummary {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.collection_id == other.collection_id
            && self.folder_id == other.folder_id
            && self.name == other.name
            && self.position == other.position
    }
}

impl Eq for RequestSummary {}

impl RequestSummary {
    /// Creates lightweight metadata for a new root request with a fresh v4 UUID.
    #[must_use]
    pub fn new(
        collection_id: Uuid,
        name: impl Into<String>,
        position: u32,
        method: Method,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            collection_id,
            folder_id: None,
            name: name.into(),
            position,
            method,
        }
    }

    /// Assigns an optional folder membership to this request summary.
    #[must_use]
    pub const fn with_folder(mut self, folder_id: Option<Uuid>) -> Self {
        self.folder_id = folder_id;
        self
    }

    /// Returns the deterministic ordering key `(position, id)` for this request.
    #[must_use]
    pub const fn sort_key(&self) -> (u32, Uuid) {
        (self.position, self.id)
    }
}

/// A collection request pairing sidebar metadata with its lazily loaded body details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionRequest {
    /// Lightweight sidebar metadata.
    pub summary: RequestSummary,
    /// Immutable details shared by the editor baseline and in-flight saves.
    pub request: Arc<Request>,
}

impl CollectionRequest {
    /// Creates a new root request entry whose summary caches `request.method`.
    #[must_use]
    pub fn new(
        collection_id: Uuid,
        name: impl Into<String>,
        position: u32,
        request: impl Into<Arc<Request>>,
    ) -> Self {
        let request = request.into();
        let method = request.method.clone();
        Self {
            summary: RequestSummary::new(collection_id, name, position, method),
            request,
        }
    }

    /// Assigns an optional folder membership to this collection request.
    #[must_use]
    pub const fn with_folder(mut self, folder_id: Option<Uuid>) -> Self {
        self.summary.folder_id = folder_id;
        self
    }
}
