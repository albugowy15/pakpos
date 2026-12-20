//! Swagger 2.0 and OpenAPI 3.0 / 3.1 interoperability.
//!
//! Converts Swagger 2.0 and OpenAPI 3.0.x / 3.1.x specifications (parsed into
//! order-preserving `serde_json::Value` trees) into Pakpos's single-level folder
//! collection model (mapping operation `tags` into folders), and exports native
//! collections (with folder tags) to schema-valid OpenAPI 3.0.3 or 3.1.0
//! documents.
//!
//! Only local JSON Pointer `$ref` references (`#/...`) are resolved; external
//! file or network `$ref`s are never fetched automatically.

mod export;
mod import;
mod schema;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use percent_encoding::{AsciiSet, CONTROLS};
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary},
    config::{OPENAPI_3_0_VERSION, OPENAPI_3_1_VERSION},
    models::Method,
    postman::ImportedCollection,
    variables::CollectionVariable,
};

use self::{
    export::{
        ParsedExportUrl, build_export_operation, parse_url_for_export, push_unique_variables,
        resolve_requests_for_export,
    },
    import::{
        ImportContext, assign_tag_folders, collect_initial_server_variables, extract_oas3_servers,
        extract_primary_tag, extract_servers, import_path_item,
    },
    schema::resolve_object_ref,
};

/// Characters percent-encoded when substituting a path parameter value into a
/// single URL path segment.
pub(super) const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

const DEFAULT_FALLBACK_BASE_URL: &str = "http://localhost";

/// Supported OpenAPI / Swagger specification versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenApiVersion {
    /// Swagger 2.0 specification.
    Swagger20,
    /// OpenAPI 3.0.x specification.
    V30,
    /// OpenAPI 3.1.x specification.
    V31,
}

impl OpenApiVersion {
    /// Returns the human-readable version label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Swagger20 => "Swagger 2.0",
            Self::V30 => "OpenAPI 3.0",
            Self::V31 => "OpenAPI 3.1",
        }
    }
}

/// Target OpenAPI version when exporting a Pakpos collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenApiExportVersion {
    /// Export as OpenAPI 3.0.3.
    V30,
    /// Export as OpenAPI 3.1.0.
    V31,
}

impl OpenApiExportVersion {
    /// Returns the exact OpenAPI patch version string written to the document root.
    #[must_use]
    pub const fn version_string(self) -> &'static str {
        match self {
            Self::V30 => OPENAPI_3_0_VERSION,
            Self::V31 => OPENAPI_3_1_VERSION,
        }
    }
}

/// A resolved server option discovered in an OpenAPI or Swagger specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerChoice {
    /// Server base URL (OpenAPI 3 server variables preserved as `{{name}}` and relative URLs resolved).
    pub url: String,
    /// Optional human-readable server description from the specification.
    pub description: Option<String>,
    /// Collection variables extracted from this server's `variables` map.
    pub variables: Vec<CollectionVariable>,
}

/// User-supplied overrides applied when converting a specification into a
/// Pakpos collection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenApiImportOptions {
    /// Optional replacement collection name overriding `info.title`.
    pub collection_name: Option<String>,
    /// Optional replacement server base URL overriding document/path/operation servers.
    pub base_url: Option<String>,
}

/// Lightweight inspection metadata extracted from an OpenAPI / Swagger document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiInspection {
    /// Detected OpenAPI / Swagger version family.
    pub version: OpenApiVersion,
    /// Exact version string from the `openapi` or `swagger` field.
    pub raw_version: String,
    /// Specification title from `info.title`.
    pub title: String,
    /// Number of single-level folders derived from unique primary operation tags.
    pub folder_count: usize,
    /// Number of operations using HTTP methods supported by Pakpos.
    pub request_count: usize,
    /// Number of operations skipped due to unsupported HTTP methods.
    pub skipped_method_count: usize,
    /// Number of collection variables that will be created from server variables on default import.
    pub variable_count: usize,
    /// Resolved server choices declared in the specification.
    pub servers: Vec<ServerChoice>,
    /// Default base URL used if the user does not supply an override.
    pub default_base_url: String,
    /// Non-fatal warnings discovered during inspection.
    pub warnings: Vec<String>,
}

/// Result of importing an OpenAPI or Swagger specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiImportResult {
    /// Imported Pakpos collection and ordered requests.
    pub collection: ImportedCollection,
    /// Non-fatal warnings encountered during import.
    pub warnings: Vec<String>,
}

/// Result of exporting a Pakpos collection to OpenAPI 3.0 / 3.1 JSON value form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenApiExportDocument {
    /// Order-preserving JSON value representing the exported OpenAPI document.
    pub value: Value,
    /// Non-fatal warnings (such as skipped duplicate path+method operations).
    pub warnings: Vec<String>,
}

/// Errors produced when inspecting, importing, or exporting Swagger/OpenAPI specifications.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct OpenApiError(String);

impl OpenApiError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Detects whether a parsed JSON/YAML document is Swagger 2.0, OpenAPI 3.0, or
/// OpenAPI 3.1. Returns `Ok(None)` if neither `openapi` nor `swagger` keys are
/// present at the document root.
///
/// # Errors
///
/// Returns [`OpenApiError`] if the `openapi` or `swagger` key is present with
/// a non-string value or an unsupported specification version.
///
/// # Examples
///
/// ```
/// use pakpos::openapi::{OpenApiVersion, detect_version};
///
/// let doc = serde_json::json!({ "openapi": "3.1.0" });
/// assert_eq!(detect_version(&doc).unwrap(), Some((OpenApiVersion::V31, "3.1.0".to_owned())));
/// ```
pub fn detect_version(root: &Value) -> Result<Option<(OpenApiVersion, String)>, OpenApiError> {
    let Some(object) = root.as_object() else {
        return Ok(None);
    };
    if let Some(version_val) = object.get("openapi") {
        let Some(version) = version_val.as_str() else {
            return Err(OpenApiError::new(
                "The OpenAPI specification has a non-string ‘openapi’ version field.",
            ));
        };
        let trimmed = version.trim();
        if trimmed == "3.1" || trimmed.starts_with("3.1.") {
            return Ok(Some((OpenApiVersion::V31, trimmed.to_owned())));
        }
        if trimmed == "3.0" || trimmed.starts_with("3.0.") {
            return Ok(Some((OpenApiVersion::V30, trimmed.to_owned())));
        }
        return Err(OpenApiError::new(format!(
            "OpenAPI version ‘{trimmed}’ is not supported. Supported versions: OpenAPI 3.0, OpenAPI 3.1, and Swagger 2.0."
        )));
    }
    if let Some(version_val) = object.get("swagger") {
        let Some(version) = version_val.as_str() else {
            return Err(OpenApiError::new(
                "The Swagger specification has a non-string ‘swagger’ version field.",
            ));
        };
        let trimmed = version.trim();
        if trimmed == "2.0" {
            return Ok(Some((OpenApiVersion::Swagger20, trimmed.to_owned())));
        }
        return Err(OpenApiError::new(format!(
            "Swagger version ‘{trimmed}’ is not supported. Supported versions: Swagger 2.0, OpenAPI 3.0, and OpenAPI 3.1."
        )));
    }
    Ok(None)
}

struct ParsedDocumentHeader<'a> {
    version: OpenApiVersion,
    raw_version: String,
    object: &'a Map<String, Value>,
    title: String,
    paths: Option<&'a Map<String, Value>>,
    servers: Vec<ServerChoice>,
    default_base_url: String,
    missing_server: bool,
}

fn parse_document_header<'a>(
    root: &'a Value,
    origin_url: Option<&Url>,
) -> Result<ParsedDocumentHeader<'a>, OpenApiError> {
    let (version, raw_version) = detect_version(root)?.ok_or_else(|| {
        OpenApiError::new("Document is not a Swagger 2.0 or OpenAPI 3.0/3.1 specification.")
    })?;
    let object = root
        .as_object()
        .ok_or_else(|| OpenApiError::new("An OpenAPI specification must be an object."))?;
    let title = extract_title(object)?;
    let paths = extract_paths(object, version)?;
    let (servers, default_base_url, missing_server) = extract_servers(object, version, origin_url);
    Ok(ParsedDocumentHeader {
        version,
        raw_version,
        object,
        title,
        paths,
        servers,
        default_base_url,
        missing_server,
    })
}

/// Inspects an OpenAPI / Swagger document to populate preview metadata and
/// available server choices before importing.
///
/// # Errors
///
/// Returns [`OpenApiError`] if the document is not a supported Swagger/OpenAPI
/// specification or is missing required root metadata (`info.title`, `paths`).
pub fn inspect_document(
    root: &Value,
    origin_url: Option<&Url>,
) -> Result<OpenApiInspection, OpenApiError> {
    let ParsedDocumentHeader {
        version,
        raw_version,
        object: _,
        title,
        paths,
        servers,
        default_base_url,
        missing_server,
    } = parse_document_header(root, origin_url)?;

    let mut request_count = 0usize;
    let mut used_tags: HashSet<&str> = HashSet::new();
    let mut skipped_methods: Vec<String> = Vec::new();
    let mut external_ref_count = 0usize;
    let mut collected_variables: Vec<CollectionVariable> = Vec::new();
    let mut seen_variable_names: HashSet<String> = HashSet::new();
    if let Some(first_server) = servers.first() {
        push_unique_variables(
            &mut collected_variables,
            &mut seen_variable_names,
            &first_server.variables,
        );
    }

    if let Some(paths_map) = paths {
        for (_path_str, raw_path_item) in paths_map {
            let Some(path_item) = resolve_object_ref(root, raw_path_item, &mut external_ref_count)
            else {
                continue;
            };
            let path_servers = if version == OpenApiVersion::Swagger20 {
                Vec::new()
            } else {
                extract_oas3_servers(path_item.get("servers"), origin_url)
            };
            for (key, value) in path_item {
                let Some(operation) = value.as_object() else {
                    continue;
                };
                match classify_path_method(key) {
                    PathMethodKind::Supported(_) => {
                        request_count += 1;
                        if let Some(tag) = extract_primary_tag(operation) {
                            used_tags.insert(tag);
                        }
                        if version != OpenApiVersion::Swagger20 {
                            let op_servers =
                                extract_oas3_servers(operation.get("servers"), origin_url);
                            if let Some(server) =
                                op_servers.first().or_else(|| path_servers.first())
                            {
                                push_unique_variables(
                                    &mut collected_variables,
                                    &mut seen_variable_names,
                                    &server.variables,
                                );
                            }
                        }
                    }
                    PathMethodKind::Unsupported(upper) => skipped_methods.push(upper),
                    PathMethodKind::NotAMethod => {}
                }
            }
        }
    }

    let mut warnings = Vec::new();
    if missing_server {
        warnings.push(format!(
            "No server URL is defined in this specification; defaulting to {default_base_url}."
        ));
    }
    if !skipped_methods.is_empty() {
        warnings.push(format_skipped_methods_warning(&skipped_methods));
    }
    if external_ref_count > 0 {
        warnings.push(format_external_ref_warning(external_ref_count));
    }
    if request_count == 0 {
        warnings.push("No supported HTTP operations were found in this specification.".to_owned());
    }

    Ok(OpenApiInspection {
        version,
        raw_version,
        title,
        folder_count: used_tags.len(),
        request_count,
        skipped_method_count: skipped_methods.len(),
        variable_count: collected_variables.len(),
        servers,
        default_base_url,
        warnings,
    })
}

/// Converts a parsed Swagger 2.0 or OpenAPI 3.0/3.1 document into Pakpos's
/// single-level folder collection model.
///
/// # Errors
///
/// Returns [`OpenApiError`] if the document is not a supported Swagger/OpenAPI
/// specification, lacks required root metadata, or exceeds the maximum number
/// of folders or operations.
pub fn import_document(
    root: &Value,
    origin_url: Option<&Url>,
    options: &OpenApiImportOptions,
) -> Result<OpenApiImportResult, OpenApiError> {
    let ParsedDocumentHeader {
        version,
        raw_version: _,
        object,
        title: default_title,
        paths,
        servers,
        default_base_url,
        missing_server,
    } = parse_document_header(root, origin_url)?;

    let collection_name = options
        .collection_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&default_title);
    let user_base_url = options
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());

    let (mut collected_variables, mut seen_variable_names) =
        collect_initial_server_variables(&servers, user_base_url);

    let summary = CollectionSummary::new(collection_name);
    let mut imported_ops: Vec<(Option<&str>, CollectionRequest)> = Vec::new();
    let mut skipped_methods: Vec<String> = Vec::new();
    let mut external_ref_count = 0usize;

    let root_consumes = string_array(object.get("consumes"));
    let root_security = object
        .get("security")
        .and_then(Value::as_array)
        .map(Vec::as_slice);
    let import_ctx = ImportContext {
        root,
        collection_id: summary.id,
        version,
        origin_url,
        user_base_url,
        default_base_url: &default_base_url,
        root_consumes: &root_consumes,
        root_security,
    };

    if let Some(paths_map) = paths {
        for (path_template, raw_path_item) in paths_map {
            let Some(path_item) = resolve_object_ref(root, raw_path_item, &mut external_ref_count)
            else {
                continue;
            };
            import_path_item(
                &import_ctx,
                path_template,
                path_item,
                &mut imported_ops,
                &mut skipped_methods,
                &mut external_ref_count,
                &mut collected_variables,
                &mut seen_variable_names,
            )?;
        }
    }

    let (folders, requests) = assign_tag_folders(summary.id, object, imported_ops)?;

    let mut warnings = Vec::new();
    if missing_server && user_base_url.is_none() {
        warnings.push(format!(
            "No server URL was defined in this specification; defaulted to {default_base_url}."
        ));
    }
    if !skipped_methods.is_empty() {
        warnings.push(format_skipped_methods_warning(&skipped_methods));
    }
    if external_ref_count > 0 {
        warnings.push(format_external_ref_warning(external_ref_count));
    }

    Ok(OpenApiImportResult {
        collection: ImportedCollection {
            summary,
            folders,
            requests,
            variables: collected_variables,
        },
        warnings,
    })
}

/// Exports a Pakpos collection, its folders, and its requests into a schema-valid
/// OpenAPI 3.0.3 or 3.1.0 document (returned as an insertion-order-preserving
/// `serde_json::Value`).
///
/// Enabled collection variables are resolved before generating OpenAPI paths,
/// parameters, and bodies. Secret variables are left as raw `{{name}}`
/// placeholders unless `include_secrets` is `true`, and a non-fatal notice is
/// emitted whenever the collection defines non-blank variables.
#[must_use]
pub fn export_document(
    collection: &CollectionSummary,
    folders: &[FolderSummary],
    requests: &[CollectionRequest],
    variables: &[CollectionVariable],
    include_secrets: bool,
    version: OpenApiExportVersion,
) -> OpenApiExportDocument {
    let mut warnings = Vec::new();
    let resolved_requests =
        resolve_requests_for_export(requests, variables, include_secrets, &mut warnings);

    let mut origins: Vec<String> = Vec::new();
    let mut parsed_urls: Vec<ParsedExportUrl> = Vec::with_capacity(resolved_requests.len());

    let folder_names: HashMap<Uuid, &str> = folders
        .iter()
        .map(|folder| (folder.id, folder.name.as_str()))
        .collect();
    let mut used_folder_ids: HashSet<Uuid> = HashSet::new();

    for request in &resolved_requests {
        let parsed = parse_url_for_export(&request.request.url);
        if let Some(origin) = &parsed.origin
            && !origins.contains(origin)
        {
            origins.push(origin.clone());
        }
        parsed_urls.push(parsed);
    }

    let primary_origin = origins.first().cloned();
    let mut paths = Map::new();

    for (request, parsed_url) in resolved_requests.iter().zip(parsed_urls) {
        let method_key = request.request.method.as_str().to_ascii_lowercase();
        let path_entry = paths
            .entry(parsed_url.path.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(path_object) = path_entry.as_object_mut() else {
            continue;
        };

        if path_object.contains_key(&method_key) {
            warnings.push(format!(
                "Skipped duplicate {} {} (‘{}’) because OpenAPI paths allow one operation per HTTP method.",
                request.request.method.as_str(),
                parsed_url.path,
                request.summary.name,
            ));
            continue;
        }

        let folder_name = request.summary.folder_id.and_then(|folder_id| {
            let name = folder_names.get(&folder_id).copied()?;
            used_folder_ids.insert(folder_id);
            Some(name)
        });
        let operation = build_export_operation(
            request,
            folder_name,
            &parsed_url,
            primary_origin.as_deref(),
            version,
        );
        path_object.insert(method_key, Value::Object(operation));
    }

    let mut root = Map::new();
    root.insert(
        "openapi".to_owned(),
        Value::String(version.version_string().to_owned()),
    );
    root.insert(
        "info".to_owned(),
        json!({
            "title": collection.name,
            "version": "1.0.0",
        }),
    );
    if !origins.is_empty() {
        let server_values = origins
            .into_iter()
            .map(|url| json!({ "url": url }))
            .collect();
        root.insert("servers".to_owned(), Value::Array(server_values));
    }
    if !used_folder_ids.is_empty() {
        let mut sorted_folders: Vec<&FolderSummary> = folders
            .iter()
            .filter(|folder| used_folder_ids.contains(&folder.id))
            .collect();
        sorted_folders.sort_unstable_by_key(|folder| folder.sort_key());
        let mut seen_tag_names: HashSet<&str> = HashSet::with_capacity(sorted_folders.len());
        let tag_values: Vec<Value> = sorted_folders
            .into_iter()
            .filter(|folder| seen_tag_names.insert(folder.name.as_str()))
            .map(|folder| json!({ "name": folder.name }))
            .collect();
        if !tag_values.is_empty() {
            root.insert("tags".to_owned(), Value::Array(tag_values));
        }
    }
    root.insert("paths".to_owned(), Value::Object(paths));

    OpenApiExportDocument {
        value: Value::Object(root),
        warnings,
    }
}

pub(super) enum PathMethodKind {
    Supported(Method),
    Unsupported(String),
    NotAMethod,
}

pub(super) fn classify_path_method(key: &str) -> PathMethodKind {
    if key.eq_ignore_ascii_case("get") {
        PathMethodKind::Supported(Method::GET)
    } else if key.eq_ignore_ascii_case("post") {
        PathMethodKind::Supported(Method::POST)
    } else if key.eq_ignore_ascii_case("put") {
        PathMethodKind::Supported(Method::PUT)
    } else if key.eq_ignore_ascii_case("patch") {
        PathMethodKind::Supported(Method::PATCH)
    } else if key.eq_ignore_ascii_case("delete") {
        PathMethodKind::Supported(Method::DELETE)
    } else if key.eq_ignore_ascii_case("head") {
        PathMethodKind::Supported(Method::HEAD)
    } else if key.eq_ignore_ascii_case("options")
        || key.eq_ignore_ascii_case("trace")
        || key.eq_ignore_ascii_case("query")
    {
        PathMethodKind::Unsupported(key.to_ascii_uppercase())
    } else {
        PathMethodKind::NotAMethod
    }
}

fn extract_title(root: &Map<String, Value>) -> Result<String, OpenApiError> {
    let info = root
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(|| OpenApiError::new("The specification is missing its info object."))?;
    let title = info
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .ok_or_else(|| OpenApiError::new("The specification needs an info.title."))?;
    Ok(title.to_owned())
}

fn extract_paths(
    root: &Map<String, Value>,
    version: OpenApiVersion,
) -> Result<Option<&Map<String, Value>>, OpenApiError> {
    match root.get("paths") {
        Some(Value::Object(paths)) => Ok(Some(paths)),
        Some(_) => Err(OpenApiError::new(
            "The specification ‘paths’ field must be an object.",
        )),
        None if version == OpenApiVersion::V31 => Ok(None),
        None => Err(OpenApiError::new(
            "The specification is missing its paths object.",
        )),
    }
}

pub(super) fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn format_skipped_methods_warning(skipped: &[String]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for method in skipped {
        if !unique.contains(&method.as_str()) {
            unique.push(method.as_str());
        }
    }
    let count = skipped.len();
    let noun = if count == 1 {
        "operation"
    } else {
        "operations"
    };
    format!(
        "Skipped {count} {noun} with unsupported HTTP methods ({}).",
        unique.join(", ")
    )
}

fn format_external_ref_warning(count: usize) -> String {
    let noun = if count == 1 {
        "external $ref was"
    } else {
        "external $refs were"
    };
    format!("{count} {noun} skipped because only local document references are resolved.")
}
