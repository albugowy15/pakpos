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

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::PathBuf,
};

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde_json::{Map, Number, Value, json};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary},
    config::{OPENAPI_3_0_VERSION, OPENAPI_3_1_VERSION, SPEC_SCHEMA_MAX_DEPTH},
    models::{
        KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody,
        split_url_and_query_params,
    },
    postman::ImportedCollection,
    variables::{
        CollectionVariable, SecretResolutionMode, find_placeholders, resolve_request_cloned,
    },
};

/// Characters percent-encoded when substituting a path parameter value into a
/// single URL path segment.
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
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
    let (version, raw_version) = detect_version(root)?.ok_or_else(|| {
        OpenApiError::new("Document is not a Swagger 2.0 or OpenAPI 3.0/3.1 specification.")
    })?;
    let object = root
        .as_object()
        .ok_or_else(|| OpenApiError::new("An OpenAPI specification must be an object."))?;
    let title = extract_title(object)?;
    let paths = extract_paths(object, version)?;
    let (servers, default_base_url, missing_server) = extract_servers(object, version, origin_url);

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
    let (version, _raw_version) = detect_version(root)?.ok_or_else(|| {
        OpenApiError::new("Document is not a Swagger 2.0 or OpenAPI 3.0/3.1 specification.")
    })?;
    let object = root
        .as_object()
        .ok_or_else(|| OpenApiError::new("An OpenAPI specification must be an object."))?;
    let default_title = extract_title(object)?;
    let paths = extract_paths(object, version)?;
    let (servers, default_base_url, missing_server) = extract_servers(object, version, origin_url);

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

fn assign_tag_folders<'a>(
    collection_id: Uuid,
    root: &'a Map<String, Value>,
    imported_ops: Vec<(Option<&'a str>, CollectionRequest)>,
) -> Result<(Vec<FolderSummary>, Vec<CollectionRequest>), OpenApiError> {
    let used_tags: HashSet<&'a str> = imported_ops.iter().filter_map(|(tag, _)| *tag).collect();

    let mut ordered_tags: Vec<&'a str> = Vec::with_capacity(used_tags.len());
    let mut seen_tags: HashSet<&'a str> = HashSet::with_capacity(used_tags.len());

    // 1. Respect top-level `tags` declaration order first.
    if let Some(root_tags) = root.get("tags").and_then(Value::as_array) {
        for tag_obj in root_tags {
            let Some(name) = tag_obj
                .as_object()
                .and_then(|obj| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            if used_tags.contains(name) && seen_tags.insert(name) {
                ordered_tags.push(name);
            }
        }
    }

    // 2. Append any remaining tags in first-appearance order across `paths`.
    for (tag, _) in &imported_ops {
        if let Some(tag) = *tag
            && seen_tags.insert(tag)
        {
            ordered_tags.push(tag);
        }
    }

    let mut folders = Vec::with_capacity(ordered_tags.len());
    let mut tag_to_folder_id: HashMap<&'a str, Uuid> = HashMap::with_capacity(ordered_tags.len());
    for (index, tag_name) in ordered_tags.into_iter().enumerate() {
        let position = u32::try_from(index)
            .map_err(|_| OpenApiError::new("The specification contains too many tags."))?;
        let folder = FolderSummary::new(collection_id, tag_name, position);
        tag_to_folder_id.insert(tag_name, folder.id);
        folders.push(folder);
    }

    let mut root_position = 0u32;
    let mut folder_positions: HashMap<Uuid, u32> = HashMap::with_capacity(folders.len());
    let mut requests = Vec::with_capacity(imported_ops.len());
    for (tag, mut request) in imported_ops {
        if let Some(folder_id) = tag.and_then(|tag| tag_to_folder_id.get(tag).copied()) {
            let counter = folder_positions.entry(folder_id).or_insert(0);
            let position = *counter;
            *counter = position.checked_add(1).ok_or_else(|| {
                OpenApiError::new("The specification contains too many operations.")
            })?;
            request.summary.folder_id = Some(folder_id);
            request.summary.position = position;
        } else {
            let position = root_position;
            root_position = position.checked_add(1).ok_or_else(|| {
                OpenApiError::new("The specification contains too many operations.")
            })?;
            request.summary.folder_id = None;
            request.summary.position = position;
        }
        requests.push(request);
    }

    Ok((folders, requests))
}

struct ImportContext<'a> {
    root: &'a Value,
    collection_id: Uuid,
    version: OpenApiVersion,
    origin_url: Option<&'a Url>,
    user_base_url: Option<&'a str>,
    default_base_url: &'a str,
    root_consumes: &'a [String],
    root_security: Option<&'a [Value]>,
}

struct PathItemContext<'a> {
    template: &'a str,
    params: Vec<&'a Map<String, Value>>,
    servers: Vec<ServerChoice>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal path-item walker threads import context and variable deduplication buffers"
)]
fn import_path_item<'a>(
    ctx: &ImportContext<'a>,
    path_template: &'a str,
    path_item: &'a Map<String, Value>,
    imported_ops: &mut Vec<(Option<&'a str>, CollectionRequest)>,
    skipped_methods: &mut Vec<String>,
    external_ref_count: &mut usize,
    collected_variables: &mut Vec<CollectionVariable>,
    seen_variable_names: &mut HashSet<String>,
) -> Result<(), OpenApiError> {
    let path_ctx = PathItemContext {
        template: path_template,
        params: collect_parameters(ctx.root, path_item.get("parameters"), external_ref_count),
        servers: if ctx.version == OpenApiVersion::Swagger20 {
            Vec::new()
        } else {
            extract_oas3_servers(path_item.get("servers"), ctx.origin_url)
        },
    };

    for (key, value) in path_item {
        let Some(operation) = value.as_object() else {
            continue;
        };
        let method = match classify_path_method(key) {
            PathMethodKind::Supported(method) => method,
            PathMethodKind::Unsupported(upper) => {
                skipped_methods.push(upper);
                continue;
            }
            PathMethodKind::NotAMethod => continue,
        };

        u32::try_from(imported_ops.len())
            .map_err(|_| OpenApiError::new("The specification contains too many operations."))?;
        let primary_tag = extract_primary_tag(operation);
        let built = import_operation(
            ctx,
            &path_ctx,
            method,
            operation,
            external_ref_count,
            collected_variables,
            seen_variable_names,
        );
        imported_ops.push((primary_tag, built));
    }
    Ok(())
}

fn import_operation<'a>(
    ctx: &ImportContext<'a>,
    path: &PathItemContext<'a>,
    method: Method,
    operation: &'a Map<String, Value>,
    external_ref_count: &mut usize,
    collected_variables: &mut Vec<CollectionVariable>,
    seen_variable_names: &mut HashSet<String>,
) -> CollectionRequest {
    let op_params = collect_parameters(ctx.root, operation.get("parameters"), external_ref_count);
    let merged_params = merge_parameters(&path.params, op_params);

    let op_servers = if ctx.version == OpenApiVersion::Swagger20 {
        Vec::new()
    } else {
        extract_oas3_servers(operation.get("servers"), ctx.origin_url)
    };
    if ctx.user_base_url.is_none()
        && let Some(selected_server) = op_servers.first().or_else(|| path.servers.first())
    {
        push_unique_variables(
            collected_variables,
            seen_variable_names,
            &selected_server.variables,
        );
    }
    let base_url = ctx
        .user_base_url
        .or_else(|| op_servers.first().map(|server| server.url.as_str()))
        .or_else(|| path.servers.first().map(|server| server.url.as_str()))
        .unwrap_or(ctx.default_base_url);

    let (body, custom_content_type) = match ctx.version {
        OpenApiVersion::Swagger20 => build_swagger2_body(
            ctx.root,
            operation,
            &merged_params,
            ctx.root_consumes,
            external_ref_count,
        ),
        OpenApiVersion::V30 | OpenApiVersion::V31 => {
            build_oas3_body(ctx.root, operation, external_ref_count)
        }
    };

    let is_multipart = matches!(body, RequestBody::Multipart(_));
    let (rendered_path, mut params, mut headers) =
        apply_operation_parameters(ctx.root, path.template, &merged_params, external_ref_count);

    if let Some(content_type) = custom_content_type
        && !is_multipart
        && !headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(KeyValue::enabled("Content-Type", content_type));
    }

    apply_security_requirements(
        ctx.root,
        ctx.version,
        operation
            .get("security")
            .and_then(Value::as_array)
            .map(Vec::as_slice),
        ctx.root_security,
        &mut headers,
        &mut params,
        external_ref_count,
    );

    let raw_url = build_request_url(base_url, &rendered_path);
    let (url, mut url_params) = split_url_and_query_params(&raw_url);
    url_params.extend(params);
    let name = operation_display_name(operation, &method, path.template);

    CollectionRequest::new(
        ctx.collection_id,
        name,
        0,
        Request {
            method,
            url,
            params: url_params,
            headers,
            body,
        },
    )
}

fn apply_operation_parameters<'a>(
    root: &'a Value,
    path_template: &str,
    merged_params: &[&'a Map<String, Value>],
    external_ref_count: &mut usize,
) -> (String, Vec<KeyValue>, Vec<KeyValue>) {
    let mut params = Vec::new();
    let mut headers = Vec::new();
    let mut rendered_path = path_template.to_owned();

    for param in merged_params {
        let Some(name) = param.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(location) = param.get("in").and_then(Value::as_str) else {
            continue;
        };
        let required = param
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        match location {
            "path" => {
                if let Some(sample) = extract_explicit_param_sample(root, param, external_ref_count)
                {
                    let encoded = utf8_percent_encode(&sample, PATH_SEGMENT_ENCODE_SET).to_string();
                    rendered_path = rendered_path.replace(&format!("{{{name}}}"), &encoded);
                }
            }
            "query" => {
                let sample = extract_explicit_param_sample(root, param, external_ref_count)
                    .or_else(|| {
                        required
                            .then(|| synthesize_param_sample(root, param, external_ref_count))
                            .flatten()
                    })
                    .unwrap_or_default();
                params.push(KeyValue {
                    enabled: required,
                    name: name.to_owned(),
                    value: sample,
                });
            }
            "header" => {
                let sample = extract_explicit_param_sample(root, param, external_ref_count)
                    .unwrap_or_default();
                headers.push(KeyValue {
                    enabled: required,
                    name: name.to_owned(),
                    value: sample,
                });
            }
            _ => {}
        }
    }

    (rendered_path, params, headers)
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
        sorted_folders.sort_unstable_by_key(|folder| (folder.position, folder.id));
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

fn build_export_operation(
    request: &CollectionRequest,
    folder_name: Option<&str>,
    parsed_url: &ParsedExportUrl,
    primary_origin: Option<&str>,
    version: OpenApiExportVersion,
) -> Map<String, Value> {
    let mut operation = Map::new();
    if let Some(tag_name) = folder_name {
        operation.insert("tags".to_owned(), json!([tag_name]));
    }
    operation.insert(
        "summary".to_owned(),
        Value::String(request.summary.name.clone()),
    );

    if let Some(origin) = &parsed_url.origin
        && primary_origin != Some(origin.as_str())
    {
        operation.insert("servers".to_owned(), json!([{ "url": origin }]));
    }

    let explicit_content_type = request.request.headers.iter().find_map(|header| {
        (header.enabled && header.name.eq_ignore_ascii_case("content-type")).then(|| {
            header
                .value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
    });

    let parameters = build_export_parameters(
        &parsed_url.path,
        &parsed_url.query_pairs,
        &request.request.params,
        &request.request.headers,
        &request.request.body,
    );
    if !parameters.is_empty() {
        operation.insert("parameters".to_owned(), Value::Array(parameters));
    }

    if let Some(request_body) = build_export_request_body(
        &request.request.body,
        explicit_content_type.as_deref(),
        version,
    ) {
        operation.insert("requestBody".to_owned(), request_body);
    }

    operation.insert(
        "responses".to_owned(),
        json!({
            "200": {
                "description": "Successful response"
            }
        }),
    );
    operation
}

// ---------------------------------------------------------------------------
// Internal helpers: inspection & metadata
// ---------------------------------------------------------------------------

fn extract_primary_tag(operation: &Map<String, Value>) -> Option<&str> {
    operation
        .get("tags")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|tag| !tag.is_empty())
}

enum PathMethodKind {
    Supported(Method),
    Unsupported(String),
    NotAMethod,
}

fn classify_path_method(key: &str) -> PathMethodKind {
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

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|start| text.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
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

fn extract_servers(
    root: &Map<String, Value>,
    version: OpenApiVersion,
    origin_url: Option<&Url>,
) -> (Vec<ServerChoice>, String, bool) {
    match version {
        OpenApiVersion::Swagger20 => extract_swagger2_servers(root, origin_url),
        OpenApiVersion::V30 | OpenApiVersion::V31 => {
            let mut servers = extract_oas3_servers(root.get("servers"), origin_url);
            if servers.is_empty()
                && let Some(origin) = origin_url.and_then(url_origin)
            {
                servers.push(ServerChoice {
                    url: origin,
                    description: Some("Specification host".to_owned()),
                    variables: Vec::new(),
                });
            }
            if let Some(first) = servers.first() {
                let first_url = first.url.clone();
                (servers, first_url, false)
            } else {
                (Vec::new(), DEFAULT_FALLBACK_BASE_URL.to_owned(), true)
            }
        }
    }
}

fn extract_swagger2_servers(
    root: &Map<String, Value>,
    origin_url: Option<&Url>,
) -> (Vec<ServerChoice>, String, bool) {
    let host = root
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty());
    let base_path = root
        .get("basePath")
        .and_then(Value::as_str)
        .map_or("", str::trim);
    let normalized_base_path = if base_path.is_empty() || base_path == "/" {
        String::new()
    } else if base_path.starts_with('/') {
        base_path.trim_end_matches('/').to_owned()
    } else {
        format!("/{}", base_path.trim_end_matches('/'))
    };

    let mut schemes: Vec<String> = string_array(root.get("schemes"))
        .into_iter()
        .map(|scheme| scheme.to_ascii_lowercase())
        .filter(|scheme| matches!(scheme.as_str(), "http" | "https"))
        .collect();
    if schemes.is_empty() {
        let fallback_scheme = origin_url
            .map(Url::scheme)
            .filter(|scheme| matches!(*scheme, "http" | "https"))
            .unwrap_or("https");
        schemes.push(fallback_scheme.to_owned());
    }

    if let Some(host) = host {
        let servers: Vec<ServerChoice> = schemes
            .into_iter()
            .map(|scheme| ServerChoice {
                url: format!("{scheme}://{host}{normalized_base_path}"),
                description: None,
                variables: Vec::new(),
            })
            .collect();
        let default = servers[0].url.clone();
        return (servers, default, false);
    }

    if let Some(origin) = origin_url.and_then(url_origin) {
        let url = format!("{origin}{normalized_base_path}");
        let servers = vec![ServerChoice {
            url: url.clone(),
            description: Some("Specification host".to_owned()),
            variables: Vec::new(),
        }];
        return (servers, url, false);
    }

    let fallback = format!("{DEFAULT_FALLBACK_BASE_URL}{normalized_base_path}");
    (Vec::new(), fallback, true)
}

fn extract_oas3_servers(
    servers_value: Option<&Value>,
    origin_url: Option<&Url>,
) -> Vec<ServerChoice> {
    let Some(servers) = servers_value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut resolved = Vec::new();
    for server in servers.iter().filter_map(Value::as_object) {
        let Some(raw_url) = server
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        let (templated, variables) = convert_server_variables(raw_url, server.get("variables"));
        let final_url = resolve_relative_server(&templated, origin_url);
        let description = server
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|desc| !desc.is_empty())
            .map(str::to_owned);
        resolved.push(ServerChoice {
            url: final_url,
            description,
            variables,
        });
    }
    resolved
}

fn convert_server_variables(
    template: &str,
    variables: Option<&Value>,
) -> (String, Vec<CollectionVariable>) {
    let Some(vars) = variables.and_then(Value::as_object) else {
        return (template.to_owned(), Vec::new());
    };
    let mut output = template.to_owned();
    let mut extracted = Vec::with_capacity(vars.len());
    for (name, spec) in vars {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            continue;
        }
        let Some(spec) = spec.as_object() else {
            continue;
        };
        let default_value = spec
            .get("default")
            .and_then(Value::as_str)
            .or_else(|| {
                spec.get("enum")
                    .and_then(Value::as_array)
                    .and_then(|values| values.first())
                    .and_then(Value::as_str)
            })
            .unwrap_or_default();
        output = output.replace(&format!("{{{name}}}"), &format!("{{{{{trimmed_name}}}}}"));
        extracted.push(CollectionVariable::enabled(trimmed_name, default_value));
    }
    (output, extracted)
}

fn collect_initial_server_variables(
    servers: &[ServerChoice],
    user_base_url: Option<&str>,
) -> (Vec<CollectionVariable>, HashSet<String>) {
    let mut collected_variables = Vec::new();
    let mut seen_variable_names = HashSet::new();
    if let Some(custom_url) = user_base_url {
        if let Some(matched) = servers.iter().find(|server| server.url == custom_url) {
            push_unique_variables(
                &mut collected_variables,
                &mut seen_variable_names,
                &matched.variables,
            );
        } else {
            let referenced: HashSet<String> = find_placeholders(custom_url)
                .into_iter()
                .map(|span| span.name)
                .collect();
            for server in servers {
                for var in &server.variables {
                    if referenced.contains(var.name.trim())
                        && seen_variable_names.insert(var.name.trim().to_owned())
                    {
                        collected_variables.push(var.clone());
                    }
                }
            }
        }
    } else if let Some(first_server) = servers.first() {
        push_unique_variables(
            &mut collected_variables,
            &mut seen_variable_names,
            &first_server.variables,
        );
    }
    (collected_variables, seen_variable_names)
}

fn resolve_requests_for_export(
    requests: &[CollectionRequest],
    variables: &[CollectionVariable],
    include_secrets: bool,
    warnings: &mut Vec<String>,
) -> Vec<CollectionRequest> {
    let secret_mode = if include_secrets {
        SecretResolutionMode::Expand
    } else {
        SecretResolutionMode::PreservePlaceholder
    };
    let non_blank_var_count = variables.iter().filter(|var| !var.is_blank()).count();
    let secret_var_names: HashSet<&str> = variables
        .iter()
        .filter(|var| var.enabled && var.secret && !var.name.trim().is_empty())
        .map(|var| var.name.trim())
        .collect();
    let mut preserved_secret_count = 0usize;
    let mut resolved_requests: Vec<CollectionRequest> = Vec::with_capacity(requests.len());
    for request in requests {
        let resolved = resolve_request_cloned(&request.request, variables, secret_mode);
        let effective = match resolved {
            std::borrow::Cow::Borrowed(_) => request.clone(),
            std::borrow::Cow::Owned(req) => CollectionRequest {
                summary: request.summary.clone(),
                request: std::sync::Arc::new(req),
            },
        };
        if !include_secrets && !secret_var_names.is_empty() {
            preserved_secret_count +=
                count_referenced_secrets(&effective.request, &secret_var_names);
        }
        resolved_requests.push(effective);
    }

    if non_blank_var_count > 0 {
        let noun = if non_blank_var_count == 1 {
            "variable"
        } else {
            "variables"
        };
        if preserved_secret_count > 0 {
            let secret_noun = if preserved_secret_count == 1 {
                "placeholder was"
            } else {
                "placeholders were"
            };
            warnings.push(format!(
                "OpenAPI does not store collection variables; enabled values were resolved across {non_blank_var_count} {noun}, and {preserved_secret_count} secret {secret_noun} left unexpanded."
            ));
        } else {
            warnings.push(format!(
                "OpenAPI does not store collection variables; enabled values were resolved across {non_blank_var_count} {noun}."
            ));
        }
    }
    resolved_requests
}

fn push_unique_variables(
    target: &mut Vec<CollectionVariable>,
    seen: &mut HashSet<String>,
    incoming: &[CollectionVariable],
) {
    for variable in incoming {
        let name = variable.name.trim();
        if !name.is_empty() && seen.insert(name.to_owned()) {
            target.push(variable.clone());
        }
    }
}

fn count_referenced_secrets(request: &Request, secret_names: &HashSet<&str>) -> usize {
    let mut seen: HashSet<String> = HashSet::new();
    let mut visit = |text: &str| {
        if !text.contains("{{") {
            return;
        }
        for span in find_placeholders(text) {
            if secret_names.contains(span.name.as_str()) {
                seen.insert(span.name);
            }
        }
    };
    visit(&request.url);
    for row in request.params.iter().filter(|row| row.enabled) {
        visit(&row.name);
        visit(&row.value);
    }
    for row in request.headers.iter().filter(|row| row.enabled) {
        visit(&row.name);
        visit(&row.value);
    }
    match &request.body {
        RequestBody::None => {}
        RequestBody::Json(text) | RequestBody::Xml(text) | RequestBody::Text(text) => visit(text),
        RequestBody::FormUrlEncoded(fields) => {
            for row in fields.iter().filter(|row| row.enabled) {
                visit(&row.name);
                visit(&row.value);
            }
        }
        RequestBody::Multipart(fields) => {
            for row in fields.iter().filter(|row| row.enabled) {
                visit(&row.name);
                if let MultipartValue::Text(text) = &row.value {
                    visit(text);
                } else if let MultipartValue::File(path) = &row.value
                    && let Some(text) = path.to_str()
                {
                    visit(text);
                }
            }
        }
    }
    seen.len()
}

fn resolve_relative_server(server_url: &str, origin_url: Option<&Url>) -> String {
    if starts_with_ignore_ascii_case(server_url, "http://")
        || starts_with_ignore_ascii_case(server_url, "https://")
    {
        return server_url.trim_end_matches('/').to_owned();
    }
    // Avoid `Url::join` when `server_url` contains `{{var}}` because it percent-encodes braces.
    if server_url.contains("{{") {
        let base = origin_url
            .and_then(url_origin)
            .unwrap_or_else(|| DEFAULT_FALLBACK_BASE_URL.to_owned());
        let trimmed = server_url.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" {
            return base;
        }
        if trimmed.starts_with('/') {
            return format!("{base}{trimmed}");
        }
        return format!("{base}/{trimmed}");
    }
    if let Some(origin) = origin_url
        && let Ok(joined) = origin.join(server_url)
    {
        return joined.as_str().trim_end_matches('/').to_owned();
    }
    if server_url == "/" {
        return DEFAULT_FALLBACK_BASE_URL.to_owned();
    }
    if server_url.starts_with('/') {
        return format!(
            "{DEFAULT_FALLBACK_BASE_URL}{}",
            server_url.trim_end_matches('/')
        );
    }
    server_url.trim_end_matches('/').to_owned()
}

fn url_origin(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let mut origin = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        let _ = write!(origin, ":{port}");
    }
    Some(origin)
}

fn string_array(value: Option<&Value>) -> Vec<String> {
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

fn operation_display_name(
    operation: &Map<String, Value>,
    method: &Method,
    path_template: &str,
) -> String {
    operation
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            operation
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .map_or_else(
            || format!("{} {path_template}", method.as_str()),
            str::to_owned,
        )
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

// ---------------------------------------------------------------------------
// Internal helpers: local JSON Pointer `$ref` resolution
// ---------------------------------------------------------------------------

fn resolve_local_ref<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
    let pointer = ref_str.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    let pointer = pointer.strip_prefix('/')?;
    let mut current = root;
    for raw_segment in pointer.split('/') {
        let decoded = percent_decode_str(raw_segment).decode_utf8_lossy();
        let unescaped = decoded.replace("~1", "/").replace("~0", "~");
        match current {
            Value::Object(map) => {
                current = map.get(&unescaped)?;
            }
            Value::Array(items) => {
                let index = unescaped.parse::<usize>().ok()?;
                current = items.get(index)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn resolve_object_ref<'a>(
    root: &'a Value,
    value: &'a Value,
    external_ref_count: &mut usize,
) -> Option<&'a Map<String, Value>> {
    let mut current = value;
    let mut visited: Vec<&str> = Vec::new();
    for _ in 0..SPEC_SCHEMA_MAX_DEPTH {
        let object = current.as_object()?;
        let Some(ref_str) = object.get("$ref").and_then(Value::as_str) else {
            return Some(object);
        };
        if !ref_str.starts_with('#') {
            *external_ref_count += 1;
            return None;
        }
        if visited.contains(&ref_str) {
            return None;
        }
        visited.push(ref_str);
        current = resolve_local_ref(root, ref_str)?;
    }
    None
}

// ---------------------------------------------------------------------------
// Internal helpers: parameters, security, and URL building
// ---------------------------------------------------------------------------

fn collect_parameters<'a>(
    root: &'a Value,
    params_value: Option<&'a Value>,
    external_ref_count: &mut usize,
) -> Vec<&'a Map<String, Value>> {
    let Some(params) = params_value.and_then(Value::as_array) else {
        return Vec::new();
    };
    params
        .iter()
        .filter_map(|param| resolve_object_ref(root, param, external_ref_count))
        .collect()
}

fn merge_parameters<'a>(
    path_params: &[&'a Map<String, Value>],
    op_params: Vec<&'a Map<String, Value>>,
) -> Vec<&'a Map<String, Value>> {
    let mut merged = path_params.to_vec();
    for op_param in op_params {
        let Some(key) = parameter_location_and_name(op_param) else {
            continue;
        };
        if let Some(existing) = merged.iter_mut().find(|candidate| {
            parameter_location_and_name(candidate)
                .is_some_and(|candidate_key| same_parameter_identity(candidate_key, key))
        }) {
            *existing = op_param;
        } else {
            merged.push(op_param);
        }
    }
    merged
}

fn parameter_location_and_name(param: &Map<String, Value>) -> Option<(&str, &str)> {
    let location = param.get("in")?.as_str()?;
    let name = param.get("name")?.as_str()?;
    Some((location, name))
}

fn same_parameter_identity(lhs: (&str, &str), rhs: (&str, &str)) -> bool {
    if !lhs.0.eq_ignore_ascii_case(rhs.0) {
        return false;
    }
    if lhs.0.eq_ignore_ascii_case("header") {
        lhs.1.eq_ignore_ascii_case(rhs.1)
    } else {
        lhs.1 == rhs.1
    }
}

fn extract_explicit_param_sample<'a>(
    root: &'a Value,
    param: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> Option<String> {
    if let Some(value) = param.get("example") {
        return value_as_param_string(value);
    }
    if let Some(value) = first_examples_map_value(root, param.get("examples"), external_ref_count) {
        return value_as_param_string(value);
    }
    if let Some(value) = param.get("default") {
        return value_as_param_string(value);
    }
    if let Some(value) = param.get("x-example") {
        return value_as_param_string(value);
    }
    if let Some(schema) = param.get("schema")
        && let Some(value) =
            extract_explicit_schema_example(root, schema, 0, &mut Vec::new(), external_ref_count)
    {
        return value_as_param_string(&value);
    }
    None
}

fn synthesize_param_sample<'a>(
    root: &'a Value,
    param: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> Option<String> {
    if let Some(schema) = param.get("schema") {
        return synthesize_schema_value(root, schema, 0, &mut Vec::new(), external_ref_count)
            .and_then(|value| value_as_param_string(&value));
    }
    // Swagger 2.0 non-body parameter carries type/enum/default directly on the parameter object.
    synthesize_schema_object(root, param, 0, &mut Vec::new(), external_ref_count)
        .and_then(|value| value_as_param_string(&value))
}

fn value_as_param_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(value_as_param_string).collect();
            Some(parts.join(","))
        }
        Value::Object(_) => serde_json::to_string(value).ok(),
    }
}

fn build_request_url(base_url: &str, path: &str) -> String {
    let trimmed_base = base_url.trim().trim_end_matches('/');
    if trimmed_base.is_empty() {
        path.to_owned()
    } else if path.is_empty() {
        trimmed_base.to_owned()
    } else if path.starts_with('/') {
        format!("{trimmed_base}{path}")
    } else {
        format!("{trimmed_base}/{path}")
    }
}

fn apply_security_requirements(
    root: &Value,
    version: OpenApiVersion,
    op_security: Option<&[Value]>,
    root_security: Option<&[Value]>,
    headers: &mut Vec<KeyValue>,
    params: &mut Vec<KeyValue>,
    external_ref_count: &mut usize,
) {
    let effective = op_security.or(root_security);
    let Some(requirements) = effective else {
        return;
    };
    let Some(first_requirement) = requirements.first().and_then(Value::as_object) else {
        return;
    };

    let schemes_map = match version {
        OpenApiVersion::Swagger20 => root.get("securityDefinitions").and_then(Value::as_object),
        OpenApiVersion::V30 | OpenApiVersion::V31 => root
            .get("components")
            .and_then(Value::as_object)
            .and_then(|components| components.get("securitySchemes"))
            .and_then(Value::as_object),
    };
    let Some(schemes_map) = schemes_map else {
        return;
    };

    for scheme_name in first_requirement.keys() {
        let Some(raw_scheme) = schemes_map.get(scheme_name) else {
            continue;
        };
        let Some(scheme) = resolve_object_ref(root, raw_scheme, external_ref_count) else {
            continue;
        };
        let scheme_type = scheme
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();

        if scheme_type.eq_ignore_ascii_case("http") {
            let http_scheme = scheme
                .get("scheme")
                .and_then(Value::as_str)
                .unwrap_or("bearer");
            let value = if http_scheme.eq_ignore_ascii_case("bearer") {
                "Bearer <token>".to_owned()
            } else if http_scheme.eq_ignore_ascii_case("basic") {
                "Basic <credentials>".to_owned()
            } else {
                format!("{} <credentials>", http_scheme.to_ascii_lowercase())
            };
            push_header_if_absent(headers, "Authorization", value);
        } else if scheme_type.eq_ignore_ascii_case("basic") {
            push_header_if_absent(headers, "Authorization", "Basic <credentials>".to_owned());
        } else if scheme_type.eq_ignore_ascii_case("oauth2")
            || scheme_type.eq_ignore_ascii_case("openidconnect")
        {
            push_header_if_absent(headers, "Authorization", "Bearer <token>".to_owned());
        } else if scheme_type.eq_ignore_ascii_case("apikey") {
            let Some(key_name) = scheme
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let location = scheme.get("in").and_then(Value::as_str).unwrap_or_default();
            if location.eq_ignore_ascii_case("header") {
                push_header_if_absent(headers, key_name, "<api-key>".to_owned());
            } else if location.eq_ignore_ascii_case("query")
                && !params.iter().any(|param| param.name == key_name)
            {
                params.push(KeyValue::enabled(key_name, "<api-key>"));
            }
        }
    }
}

fn push_header_if_absent(headers: &mut Vec<KeyValue>, name: &str, value: String) {
    if !headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(name))
    {
        headers.push(KeyValue::enabled(name, value));
    }
}

// ---------------------------------------------------------------------------
// Internal helpers: request body synthesis
// ---------------------------------------------------------------------------

fn build_oas3_body<'a>(
    root: &'a Value,
    operation: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> (RequestBody, Option<String>) {
    let Some(raw_body) = operation.get("requestBody") else {
        return (RequestBody::None, None);
    };
    let Some(body_obj) = resolve_object_ref(root, raw_body, external_ref_count) else {
        return (RequestBody::None, None);
    };
    let Some(content) = body_obj.get("content").and_then(Value::as_object) else {
        return (RequestBody::None, None);
    };
    let Some((media_type, media_obj)) = select_preferred_media_type(content) else {
        return (RequestBody::None, None);
    };

    let lower = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    if is_json_media_type(&lower) {
        let value = extract_media_type_value(root, media_obj, external_ref_count)
            .unwrap_or_else(|| json!({}));
        let formatted = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned());
        let custom_ct = (lower != "application/json").then_some(lower);
        return (RequestBody::Json(formatted), custom_ct);
    }

    if lower == "application/x-www-form-urlencoded" {
        let fields = extract_form_urlencoded_fields(root, media_obj, external_ref_count);
        return (RequestBody::FormUrlEncoded(fields), None);
    }

    if lower == "multipart/form-data" {
        let fields = extract_multipart_fields(root, media_obj, external_ref_count);
        return (RequestBody::Multipart(fields), None);
    }

    if is_xml_media_type(&lower) {
        let xml = extract_xml_body(root, media_obj, external_ref_count);
        let custom_ct = (lower != "application/xml").then_some(lower);
        return (RequestBody::Xml(xml), custom_ct);
    }

    if lower.starts_with("text/") {
        let text = extract_text_body(root, media_obj, external_ref_count);
        let custom_ct = (lower != "text/plain").then_some(lower);
        return (RequestBody::Text(text), custom_ct);
    }

    if let Some(value) = extract_media_type_value(root, media_obj, external_ref_count)
        && let Some(text) = value_as_param_string(&value)
    {
        return (RequestBody::Text(text), Some(lower));
    }

    (RequestBody::None, None)
}

fn build_swagger2_body<'a>(
    root: &'a Value,
    operation: &'a Map<String, Value>,
    merged_params: &[&'a Map<String, Value>],
    root_consumes: &[String],
    external_ref_count: &mut usize,
) -> (RequestBody, Option<String>) {
    let op_consumes = string_array(operation.get("consumes"));
    let consumes = if op_consumes.is_empty() {
        root_consumes
    } else {
        op_consumes.as_slice()
    };

    if let Some(body_param) = merged_params
        .iter()
        .copied()
        .find(|param| param.get("in").and_then(Value::as_str) == Some("body"))
    {
        return build_swagger2_body_param(root, body_param, consumes, external_ref_count);
    }

    let form_params: Vec<&'a Map<String, Value>> = merged_params
        .iter()
        .copied()
        .filter(|param| param.get("in").and_then(Value::as_str) == Some("formData"))
        .collect();
    if form_params.is_empty() {
        return (RequestBody::None, None);
    }

    build_swagger2_form_body(root, &form_params, consumes, external_ref_count)
}

fn build_swagger2_body_param<'a>(
    root: &'a Value,
    body_param: &'a Map<String, Value>,
    consumes: &[String],
    external_ref_count: &mut usize,
) -> (RequestBody, Option<String>) {
    let preferred_media = consumes
        .iter()
        .find(|ct| is_json_media_type(ct))
        .or_else(|| consumes.iter().find(|ct| is_xml_media_type(ct)))
        .or_else(|| consumes.first())
        .map_or_else(
            || "application/json".to_owned(),
            |ct| ct.to_ascii_lowercase(),
        );

    let schema = body_param.get("schema");
    if is_xml_media_type(&preferred_media) {
        let xml = synthesize_xml_from_schema(root, schema, external_ref_count);
        let custom_ct = (preferred_media != "application/xml").then_some(preferred_media);
        return (RequestBody::Xml(xml), custom_ct);
    }
    if preferred_media.starts_with("text/") {
        let text = schema
            .and_then(|s| synthesize_schema_value(root, s, 0, &mut Vec::new(), external_ref_count))
            .and_then(|val| value_as_param_string(&val))
            .unwrap_or_default();
        let custom_ct = (preferred_media != "text/plain").then_some(preferred_media);
        return (RequestBody::Text(text), custom_ct);
    }

    let value = body_param
        .get("x-examples")
        .and_then(Value::as_object)
        .and_then(|examples| examples.values().next().cloned())
        .or_else(|| {
            schema.and_then(|s| {
                synthesize_schema_value(root, s, 0, &mut Vec::new(), external_ref_count)
            })
        })
        .unwrap_or_else(|| json!({}));
    let formatted = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned());
    let custom_ct = (preferred_media != "application/json").then_some(preferred_media);
    (RequestBody::Json(formatted), custom_ct)
}

fn build_swagger2_form_body<'a>(
    root: &'a Value,
    form_params: &[&'a Map<String, Value>],
    consumes: &[String],
    external_ref_count: &mut usize,
) -> (RequestBody, Option<String>) {
    let has_file = form_params
        .iter()
        .any(|param| param.get("type").and_then(Value::as_str) == Some("file"));
    let prefers_multipart = has_file
        || consumes
            .iter()
            .any(|ct| ct.eq_ignore_ascii_case("multipart/form-data"));
    let any_required = form_params
        .iter()
        .any(|param| param.get("required").and_then(Value::as_bool) == Some(true));

    if prefers_multipart {
        let fields = form_params
            .iter()
            .filter_map(|param| {
                let name = param.get("name")?.as_str()?.to_owned();
                let required = param
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let enabled = if any_required { required } else { true };
                let value = if param.get("type").and_then(Value::as_str) == Some("file") {
                    MultipartValue::File(PathBuf::new())
                } else {
                    let sample = extract_explicit_param_sample(root, param, external_ref_count)
                        .or_else(|| synthesize_param_sample(root, param, external_ref_count))
                        .unwrap_or_default();
                    MultipartValue::Text(sample)
                };
                Some(MultipartField {
                    enabled,
                    name,
                    value,
                })
            })
            .collect();
        (RequestBody::Multipart(fields), None)
    } else {
        let fields = form_params
            .iter()
            .filter_map(|param| {
                let name = param.get("name")?.as_str()?.to_owned();
                let required = param
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let enabled = if any_required { required } else { true };
                let sample = extract_explicit_param_sample(root, param, external_ref_count)
                    .or_else(|| synthesize_param_sample(root, param, external_ref_count))
                    .unwrap_or_default();
                Some(KeyValue {
                    enabled,
                    name,
                    value: sample,
                })
            })
            .collect();
        (RequestBody::FormUrlEncoded(fields), None)
    }
}

fn media_type_priority(media_type: &str) -> u8 {
    let bare = media_type.split(';').next().unwrap_or_default().trim();
    if bare.eq_ignore_ascii_case("application/json") {
        0
    } else if is_json_media_type(bare) {
        1
    } else if bare.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        2
    } else if bare.eq_ignore_ascii_case("multipart/form-data") {
        3
    } else if is_xml_media_type(bare) {
        4
    } else if bare.eq_ignore_ascii_case("text/plain") {
        5
    } else if starts_with_ignore_ascii_case(bare, "text/") {
        6
    } else {
        7
    }
}

fn select_preferred_media_type<'a>(
    content: &'a Map<String, Value>,
) -> Option<(&'a str, &'a Map<String, Value>)> {
    let mut best: Option<(u8, &'a str, &'a Map<String, Value>)> = None;
    for (media_type, value) in content {
        let Some(media_obj) = value.as_object() else {
            continue;
        };
        let rank = media_type_priority(media_type);
        if best.is_none_or(|(best_rank, _, _)| rank < best_rank) {
            best = Some((rank, media_type.as_str(), media_obj));
            if rank == 0 {
                break;
            }
        }
    }
    best.map(|(_, media_type, media_obj)| (media_type, media_obj))
}

fn is_json_media_type(media_type: &str) -> bool {
    media_type.eq_ignore_ascii_case("application/json")
        || ends_with_ignore_ascii_case(media_type, "+json")
}

fn is_xml_media_type(media_type: &str) -> bool {
    media_type.eq_ignore_ascii_case("application/xml")
        || media_type.eq_ignore_ascii_case("text/xml")
        || ends_with_ignore_ascii_case(media_type, "+xml")
}

fn first_examples_map_value<'a>(
    root: &'a Value,
    examples_value: Option<&'a Value>,
    external_ref_count: &mut usize,
) -> Option<&'a Value> {
    let examples = examples_value?.as_object()?;
    for example_entry in examples.values() {
        let Some(resolved) = resolve_object_ref(root, example_entry, external_ref_count) else {
            continue;
        };
        if let Some(value) = resolved.get("value") {
            return Some(value);
        }
    }
    None
}

fn extract_media_type_value<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    if let Some(example) = media_obj.get("example") {
        return Some(example.clone());
    }
    if let Some(value) =
        first_examples_map_value(root, media_obj.get("examples"), external_ref_count)
    {
        return Some(value.clone());
    }
    media_obj.get("schema").and_then(|schema| {
        synthesize_schema_value(root, schema, 0, &mut Vec::new(), external_ref_count)
    })
}

fn extract_form_urlencoded_fields<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> Vec<KeyValue> {
    let example_obj = media_obj
        .get("example")
        .and_then(Value::as_object)
        .or_else(|| {
            first_examples_map_value(root, media_obj.get("examples"), external_ref_count)
                .and_then(Value::as_object)
        });
    if let Some(example_obj) = example_obj {
        return example_obj
            .iter()
            .map(|(key, val)| {
                KeyValue::enabled(key.clone(), value_as_param_string(val).unwrap_or_default())
            })
            .collect();
    }

    let Some(schema) = media_obj.get("schema") else {
        return Vec::new();
    };
    let (properties, required) =
        collect_object_schema_properties(root, schema, 0, &mut Vec::new(), external_ref_count);
    let has_required = !required.is_empty();
    properties
        .into_iter()
        .map(|(name, prop_schema)| {
            let enabled = if has_required {
                required.contains(name)
            } else {
                true
            };
            let value =
                synthesize_schema_value(root, prop_schema, 1, &mut Vec::new(), external_ref_count)
                    .and_then(|val| value_as_param_string(&val))
                    .unwrap_or_default();
            KeyValue {
                enabled,
                name: name.to_owned(),
                value,
            }
        })
        .collect()
}

fn extract_multipart_fields<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> Vec<MultipartField> {
    let Some(schema) = media_obj.get("schema") else {
        if let Some(example_obj) = media_obj.get("example").and_then(Value::as_object) {
            return example_obj
                .iter()
                .map(|(k, v)| {
                    MultipartField::text(k.clone(), value_as_param_string(v).unwrap_or_default())
                })
                .collect();
        }
        return Vec::new();
    };
    let (properties, required) =
        collect_object_schema_properties(root, schema, 0, &mut Vec::new(), external_ref_count);
    let has_required = !required.is_empty();
    properties
        .into_iter()
        .map(|(name, prop_schema)| {
            let enabled = if has_required {
                required.contains(name)
            } else {
                true
            };
            let is_binary = is_binary_file_schema(root, prop_schema, external_ref_count);
            let value = if is_binary {
                MultipartValue::File(PathBuf::new())
            } else {
                let sample = synthesize_schema_value(
                    root,
                    prop_schema,
                    1,
                    &mut Vec::new(),
                    external_ref_count,
                )
                .and_then(|val| value_as_param_string(&val))
                .unwrap_or_default();
                MultipartValue::Text(sample)
            };
            MultipartField {
                enabled,
                name: name.to_owned(),
                value,
            }
        })
        .collect()
}

fn is_binary_file_schema(root: &Value, schema: &Value, external_ref_count: &mut usize) -> bool {
    let Some(obj) = resolve_object_ref(root, schema, external_ref_count) else {
        return false;
    };
    if let Some(format) = obj.get("format").and_then(Value::as_str)
        && matches!(format, "binary" | "base64")
    {
        return true;
    }
    if obj
        .get("contentMediaType")
        .and_then(Value::as_str)
        .is_some()
    {
        return true;
    }
    if obj.get("contentEncoding").and_then(Value::as_str) == Some("base64") {
        return true;
    }
    false
}

fn extract_xml_body<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> String {
    if let Some(example) = media_obj.get("example").and_then(Value::as_str) {
        return example.to_owned();
    }
    if let Some(Value::String(example)) =
        first_examples_map_value(root, media_obj.get("examples"), external_ref_count)
    {
        return example.clone();
    }
    synthesize_xml_from_schema(root, media_obj.get("schema"), external_ref_count)
}

fn synthesize_xml_from_schema<'a>(
    root: &'a Value,
    schema: Option<&'a Value>,
    external_ref_count: &mut usize,
) -> String {
    let Some(schema) = schema else {
        return "<request></request>".to_owned();
    };
    if let Some(Value::String(explicit)) =
        extract_explicit_schema_example(root, schema, 0, &mut Vec::new(), external_ref_count)
    {
        return explicit;
    }
    let tag_name = resolve_object_ref(root, schema, external_ref_count)
        .and_then(|obj| obj.get("xml"))
        .and_then(Value::as_object)
        .and_then(|xml| xml.get("name"))
        .and_then(Value::as_str)
        .filter(|name| is_valid_xml_tag(name))
        .unwrap_or("request");

    let value = synthesize_schema_value(root, schema, 0, &mut Vec::new(), external_ref_count);
    let mut output = String::new();
    render_json_value_as_xml(
        tag_name,
        value.as_ref().unwrap_or(&Value::Null),
        0,
        &mut output,
    );
    output
}

fn is_valid_xml_tag(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

fn push_xml_indent(output: &mut String, depth: usize) {
    output.extend(std::iter::repeat_n(' ', depth.saturating_mul(2)));
}

fn render_json_value_as_xml(tag: &str, value: &Value, depth: usize, output: &mut String) {
    let safe_tag = if is_valid_xml_tag(tag) { tag } else { "item" };
    match value {
        Value::Object(map) if !map.is_empty() => {
            push_xml_indent(output, depth);
            let _ = writeln!(output, "<{safe_tag}>");
            for (child_key, child_val) in map {
                render_json_value_as_xml(child_key, child_val, depth + 1, output);
                output.push('\n');
            }
            push_xml_indent(output, depth);
            let _ = write!(output, "</{safe_tag}>");
        }
        Value::Array(items) if !items.is_empty() => {
            push_xml_indent(output, depth);
            let _ = writeln!(output, "<{safe_tag}>");
            for item in items {
                render_json_value_as_xml("item", item, depth + 1, output);
                output.push('\n');
            }
            push_xml_indent(output, depth);
            let _ = write!(output, "</{safe_tag}>");
        }
        Value::Null => {
            push_xml_indent(output, depth);
            let _ = write!(output, "<{safe_tag}/>");
        }
        scalar => {
            let text = value_as_param_string(scalar).unwrap_or_default();
            let escaped = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            push_xml_indent(output, depth);
            let _ = write!(output, "<{safe_tag}>{escaped}</{safe_tag}>");
        }
    }
}

fn extract_text_body<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> String {
    extract_media_type_value(root, media_obj, external_ref_count)
        .and_then(|val| value_as_param_string(&val))
        .unwrap_or_default()
}

fn extract_explicit_schema_example<'a>(
    root: &'a Value,
    schema: &'a Value,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    if depth >= SPEC_SCHEMA_MAX_DEPTH {
        return None;
    }
    let obj = schema.as_object()?;
    if let Some(example) = obj.get("example") {
        return Some(example.clone());
    }
    if let Some(examples) = obj.get("examples").and_then(Value::as_array)
        && let Some(first) = examples.first()
    {
        return Some(first.clone());
    }
    if let Some(default) = obj.get("default") {
        return Some(default.clone());
    }
    if let Some(const_val) = obj.get("const") {
        return Some(const_val.clone());
    }
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if !ref_str.starts_with('#') {
            *external_ref_count += 1;
            return None;
        }
        if visited.contains(&ref_str) {
            return None;
        }
        let target = resolve_local_ref(root, ref_str)?;
        visited.push(ref_str);
        let resolved =
            extract_explicit_schema_example(root, target, depth + 1, visited, external_ref_count);
        visited.pop();
        return resolved;
    }
    None
}

fn collect_object_schema_properties<'a>(
    root: &'a Value,
    schema: &'a Value,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> (Vec<(&'a str, &'a Value)>, HashSet<&'a str>) {
    let mut properties: Vec<(&'a str, &'a Value)> = Vec::new();
    let mut required: HashSet<&'a str> = HashSet::new();
    collect_object_schema_properties_inner(
        root,
        schema,
        depth,
        visited,
        external_ref_count,
        &mut properties,
        &mut required,
    );
    (properties, required)
}

fn collect_object_schema_properties_inner<'a>(
    root: &'a Value,
    schema: &'a Value,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
    properties: &mut Vec<(&'a str, &'a Value)>,
    required: &mut HashSet<&'a str>,
) {
    if depth >= SPEC_SCHEMA_MAX_DEPTH {
        return;
    }
    let Some(obj) = schema.as_object() else {
        return;
    };

    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if !ref_str.starts_with('#') {
            *external_ref_count += 1;
        } else if !visited.contains(&ref_str)
            && let Some(target) = resolve_local_ref(root, ref_str)
        {
            visited.push(ref_str);
            collect_object_schema_properties_inner(
                root,
                target,
                depth + 1,
                visited,
                external_ref_count,
                properties,
                required,
            );
            visited.pop();
        }
    }

    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for sub in all_of {
            collect_object_schema_properties_inner(
                root,
                sub,
                depth + 1,
                visited,
                external_ref_count,
                properties,
                required,
            );
        }
    }

    if let Some(req) = obj.get("required").and_then(Value::as_array) {
        for name in req.iter().filter_map(Value::as_str) {
            required.insert(name);
        }
    }

    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (name, prop_schema) in props {
            if prop_schema
                .as_object()
                .and_then(|p| p.get("readOnly"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                continue;
            }
            if let Some((_, existing)) = properties.iter_mut().find(|(k, _)| *k == name.as_str()) {
                *existing = prop_schema;
            } else {
                properties.push((name.as_str(), prop_schema));
            }
        }
    }
}

fn extract_schema_literal_sample(obj: &Map<String, Value>) -> Option<Value> {
    // OpenAPI 3.1 allows sibling example/default/const alongside `$ref`.
    if let Some(example) = obj.get("example") {
        return Some(example.clone());
    }
    if let Some(first) = obj
        .get("examples")
        .and_then(Value::as_array)
        .and_then(|examples| examples.first())
    {
        return Some(first.clone());
    }
    if let Some(default) = obj.get("default") {
        return Some(default.clone());
    }
    if let Some(const_val) = obj.get("const") {
        return Some(const_val.clone());
    }
    obj.get("enum")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .cloned()
}

fn synthesize_composite_schema<'a>(
    root: &'a Value,
    obj: &'a Map<String, Value>,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        let mut merged = Map::new();
        let mut fallback: Option<Value> = None;
        for sub in all_of {
            if let Some(val) =
                synthesize_schema_value(root, sub, depth + 1, visited, external_ref_count)
            {
                match val {
                    Value::Object(map) => {
                        for (k, v) in map {
                            merged.insert(k, v);
                        }
                    }
                    other if fallback.is_none() => fallback = Some(other),
                    _ => {}
                }
            }
        }
        if !merged.is_empty() {
            return Some(Value::Object(merged));
        }
        if fallback.is_some() {
            return fallback;
        }
    }

    for branch_key in ["oneOf", "anyOf"] {
        if let Some(branches) = obj.get(branch_key).and_then(Value::as_array) {
            let preferred = branches
                .iter()
                .find(|branch| schema_primary_type(branch) != Some("null"))
                .or_else(|| branches.first());
            if let Some(branch) = preferred {
                return synthesize_schema_value(
                    root,
                    branch,
                    depth + 1,
                    visited,
                    external_ref_count,
                );
            }
        }
    }

    None
}

fn synthesize_schema_value<'a>(
    root: &'a Value,
    schema: &'a Value,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    let obj = schema.as_object()?;
    synthesize_schema_object(root, obj, depth, visited, external_ref_count)
}

fn synthesize_schema_object<'a>(
    root: &'a Value,
    obj: &'a Map<String, Value>,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    if depth >= SPEC_SCHEMA_MAX_DEPTH {
        return None;
    }

    if let Some(literal) = extract_schema_literal_sample(obj) {
        return Some(literal);
    }

    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if !ref_str.starts_with('#') {
            *external_ref_count += 1;
            return None;
        }
        if visited.contains(&ref_str) {
            return None;
        }
        let target = resolve_local_ref(root, ref_str)?;
        visited.push(ref_str);
        let resolved =
            synthesize_schema_value(root, target, depth + 1, visited, external_ref_count);
        visited.pop();
        return resolved;
    }

    if let Some(composite) =
        synthesize_composite_schema(root, obj, depth, visited, external_ref_count)
    {
        return Some(composite);
    }

    synthesize_typed_schema(root, obj, depth, visited, external_ref_count)
}

fn synthesize_typed_schema<'a>(
    root: &'a Value,
    obj: &'a Map<String, Value>,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    let primary_type = schema_primary_type_object(obj).or_else(|| {
        if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
            Some("object")
        } else if obj.contains_key("items") || obj.contains_key("prefixItems") {
            Some("array")
        } else {
            None
        }
    });

    match primary_type {
        Some("object") => {
            let mut result = Map::new();
            if let Some(props) = obj.get("properties").and_then(Value::as_object) {
                for (name, prop_schema) in props {
                    if prop_schema
                        .as_object()
                        .and_then(|p| p.get("readOnly"))
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        continue;
                    }
                    let val = synthesize_schema_value(
                        root,
                        prop_schema,
                        depth + 1,
                        visited,
                        external_ref_count,
                    )
                    .unwrap_or(Value::Null);
                    result.insert(name.clone(), val);
                }
            }
            Some(Value::Object(result))
        }
        Some("array") => {
            if depth + 1 >= SPEC_SCHEMA_MAX_DEPTH {
                return Some(Value::Array(Vec::new()));
            }
            let item_schema = obj.get("items").or_else(|| {
                obj.get("prefixItems")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
            });
            if let Some(item_schema) = item_schema
                && let Some(item_value) = synthesize_schema_value(
                    root,
                    item_schema,
                    depth + 1,
                    visited,
                    external_ref_count,
                )
            {
                return Some(Value::Array(vec![item_value]));
            }
            Some(Value::Array(Vec::new()))
        }
        Some("string") => {
            let format = obj.get("format").and_then(Value::as_str);
            let sample = match format {
                Some("date-time") => "2026-01-01T00:00:00Z",
                Some("date") => "2026-01-01",
                Some("time") => "00:00:00Z",
                Some("email" | "idn-email") => "user@example.com",
                Some("uuid") => "00000000-0000-0000-0000-000000000000",
                Some("uri" | "url" | "iri") => "https://example.com",
                Some("hostname") => "example.com",
                Some("ipv4") => "127.0.0.1",
                Some("ipv6") => "::1",
                _ => "string",
            };
            Some(Value::String(sample.to_owned()))
        }
        Some("integer") => {
            let number = obj.get("minimum").and_then(Value::as_i64).unwrap_or(0);
            Some(Value::Number(Number::from(number)))
        }
        Some("number") => {
            let number = obj
                .get("minimum")
                .and_then(Value::as_f64)
                .and_then(Number::from_f64)
                .unwrap_or_else(|| Number::from(0));
            Some(Value::Number(number))
        }
        Some("boolean") => Some(Value::Bool(false)),
        Some("null") => Some(Value::Null),
        _ => None,
    }
}

fn schema_primary_type(schema: &Value) -> Option<&str> {
    schema_primary_type_object(schema.as_object()?)
}

fn schema_primary_type_object(obj: &Map<String, Value>) -> Option<&str> {
    match obj.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        // OpenAPI 3.1 / JSON Schema 2020-12 type arrays e.g. `["string", "null"]`.
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null")
            .or_else(|| kinds.first().and_then(Value::as_str)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers: OpenAPI 3.0 / 3.1 export
// ---------------------------------------------------------------------------

struct ParsedExportUrl {
    origin: Option<String>,
    path: String,
    query_pairs: Vec<(String, String)>,
}

fn parse_url_for_export(raw_url: &str) -> ParsedExportUrl {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return ParsedExportUrl {
            origin: None,
            path: "/".to_owned(),
            query_pairs: Vec::new(),
        };
    }

    // Preserve `{param}` templates when parsing HTTP/HTTPS URLs so
    // `https://api.example.com/pets/{petId}?limit=5` exports `/pets/{petId}`
    // rather than `/pets/%7BpetId%7D`.
    if let Ok(parsed) = Url::parse(trimmed)
        && matches!(parsed.scheme(), "http" | "https")
        && parsed.host().is_some()
    {
        let origin = url_origin(&parsed);
        let query_pairs = parsed.query().map_or_else(Vec::new, |query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        });
        let path = extract_raw_http_path(trimmed).unwrap_or_else(|| parsed.path().to_owned());
        return ParsedExportUrl {
            origin,
            path: normalize_export_path(&path),
            query_pairs,
        };
    }

    // Relative path or template-only URL (e.g. `{{baseUrl}}/users?active=1` or `/users`).
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let (raw_path, raw_query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_fragment, None),
    };
    let query_pairs = raw_query.map_or_else(Vec::new, |query| {
        url::form_urlencoded::parse(query.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    });

    ParsedExportUrl {
        origin: None,
        path: normalize_export_path(raw_path),
        query_pairs,
    }
}

fn extract_raw_http_path(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://")?.1;
    let without_fragment = after_scheme.split('#').next().unwrap_or(after_scheme);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    match without_query.find('/') {
        Some(slash_index) => Some(without_query[slash_index..].to_owned()),
        None => Some("/".to_owned()),
    }
}

fn normalize_export_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn extract_path_template_params(path: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut name = String::new();
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
                name.push(inner);
            }
            let trimmed = name.trim();
            if !trimmed.is_empty() && !names.iter().any(|existing| existing == trimmed) {
                names.push(trimmed.to_owned());
            }
        }
    }
    names
}

fn build_export_parameter(
    name: String,
    location: &str,
    required: bool,
    mut values: Vec<String>,
) -> Value {
    let mut param = Map::new();
    param.insert("name".to_owned(), Value::String(name));
    param.insert("in".to_owned(), Value::String(location.to_owned()));
    if required {
        param.insert("required".to_owned(), Value::Bool(true));
    }
    if values.len() == 1 {
        param.insert("schema".to_owned(), json!({ "type": "string" }));
        if let Some(only) = values.pop()
            && !only.is_empty()
        {
            param.insert("example".to_owned(), Value::String(only));
        }
    } else {
        param.insert(
            "schema".to_owned(),
            json!({
                "type": "array",
                "items": { "type": "string" },
            }),
        );
        param.insert(
            "example".to_owned(),
            Value::Array(values.into_iter().map(Value::String).collect()),
        );
    }
    Value::Object(param)
}

fn build_export_parameters(
    path: &str,
    query_pairs: &[(String, String)],
    params: &[KeyValue],
    headers: &[KeyValue],
    body: &RequestBody,
) -> Vec<Value> {
    let mut parameters = Vec::new();

    // 1. Path template parameters (always required per OpenAPI spec).
    for name in extract_path_template_params(path) {
        parameters.push(json!({
            "name": name,
            "in": "path",
            "required": true,
            "schema": { "type": "string" },
        }));
    }

    // 2. Query parameters (merge URL query pairs + Request.params, preserve enabled -> required,
    // deduplicate by exact name; repeated names use array schema).
    let mut seen_queries: HashMap<String, usize> = HashMap::new();
    let mut query_entries: Vec<(String, bool, Vec<String>)> = Vec::new();
    for (name, value) in query_pairs {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(&idx) = seen_queries.get(name) {
            let entry = &mut query_entries[idx];
            entry.1 = true;
            entry.2.push(value.clone());
        } else {
            seen_queries.insert(name.to_owned(), query_entries.len());
            query_entries.push((name.to_owned(), true, vec![value.clone()]));
        }
    }
    for param in params {
        let name = param.name.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(&idx) = seen_queries.get(name) {
            let entry = &mut query_entries[idx];
            entry.1 = entry.1 || param.enabled;
            entry.2.push(param.value.clone());
        } else {
            seen_queries.insert(name.to_owned(), query_entries.len());
            query_entries.push((name.to_owned(), param.enabled, vec![param.value.clone()]));
        }
    }
    for (name, required, values) in query_entries {
        parameters.push(build_export_parameter(name, "query", required, values));
    }

    // 3. Header parameters (preserve enabled -> required, deduplicate case-insensitively).
    let has_body = !matches!(body, RequestBody::None);
    let mut seen_headers: HashMap<String, usize> = HashMap::new();
    let mut header_entries: Vec<(String, bool, Vec<String>)> = Vec::new();
    for header in headers {
        let name = header.name.trim();
        if name.is_empty() {
            continue;
        }
        // Content-Type is modeled on `requestBody.content` when a body is present.
        if has_body && name.eq_ignore_ascii_case("content-type") {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if let Some(&idx) = seen_headers.get(&key) {
            let entry = &mut header_entries[idx];
            entry.1 = entry.1 || header.enabled;
            entry.2.push(header.value.clone());
        } else {
            seen_headers.insert(key, header_entries.len());
            header_entries.push((name.to_owned(), header.enabled, vec![header.value.clone()]));
        }
    }
    for (name, required, values) in header_entries {
        parameters.push(build_export_parameter(name, "header", required, values));
    }

    parameters
}

fn build_export_request_body(
    body: &RequestBody,
    explicit_content_type: Option<&str>,
    version: OpenApiExportVersion,
) -> Option<Value> {
    match body {
        RequestBody::None => None,
        RequestBody::Json(source) => {
            let media_type = explicit_content_type
                .filter(|ct| is_json_media_type(ct))
                .unwrap_or("application/json");
            let media_object = match serde_json::from_str::<Value>(source) {
                Ok(parsed) => {
                    let schema = infer_json_schema(&parsed, version);
                    json!({
                        "schema": schema,
                        "example": parsed,
                    })
                }
                Err(_) => json!({
                    "schema": { "type": "string" },
                    "example": source,
                }),
            };
            Some(json!({
                "required": true,
                "content": {
                    media_type: media_object,
                },
            }))
        }
        RequestBody::Xml(source) => {
            let media_type = explicit_content_type
                .filter(|ct| is_xml_media_type(ct))
                .unwrap_or("application/xml");
            Some(json!({
                "required": true,
                "content": {
                    media_type: {
                        "schema": { "type": "string" },
                        "example": source,
                    }
                },
            }))
        }
        RequestBody::Text(source) => {
            let media_type = explicit_content_type
                .filter(|ct| !ct.is_empty())
                .unwrap_or("text/plain");
            Some(json!({
                "required": true,
                "content": {
                    media_type: {
                        "schema": { "type": "string" },
                        "example": source,
                    }
                },
            }))
        }
        RequestBody::FormUrlEncoded(fields) => Some(json!({
            "required": true,
            "content": {
                "application/x-www-form-urlencoded": {
                    "schema": build_export_form_schema(fields),
                }
            },
        })),
        RequestBody::Multipart(fields) => Some(json!({
            "required": true,
            "content": {
                "multipart/form-data": {
                    "schema": build_export_multipart_schema(fields, version),
                }
            },
        })),
    }
}

fn build_export_form_schema(fields: &[KeyValue]) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<Value> = Vec::new();
    for field in fields {
        if field.name.is_empty() {
            continue;
        }
        if !properties.contains_key(&field.name) {
            let mut prop = Map::new();
            prop.insert("type".to_owned(), Value::String("string".to_owned()));
            if !field.value.is_empty() {
                prop.insert("example".to_owned(), Value::String(field.value.clone()));
            }
            properties.insert(field.name.clone(), Value::Object(prop));
        }
        if field.enabled && !required.iter().any(|r| r.as_str() == Some(&field.name)) {
            required.push(Value::String(field.name.clone()));
        }
    }
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::String("object".to_owned()));
    schema.insert("properties".to_owned(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_owned(), Value::Array(required));
    }
    Value::Object(schema)
}

fn build_export_multipart_schema(
    fields: &[MultipartField],
    version: OpenApiExportVersion,
) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<Value> = Vec::new();
    for field in fields {
        if field.name.is_empty() {
            continue;
        }
        if !properties.contains_key(&field.name) {
            let prop = match &field.value {
                MultipartValue::Text(value) => {
                    let mut map = Map::new();
                    map.insert("type".to_owned(), Value::String("string".to_owned()));
                    if !value.is_empty() {
                        map.insert("example".to_owned(), Value::String(value.clone()));
                    }
                    Value::Object(map)
                }
                // Never leak local filesystem paths into exported OpenAPI schemas.
                MultipartValue::File(_) => match version {
                    OpenApiExportVersion::V30 => json!({
                        "type": "string",
                        "format": "binary",
                    }),
                    OpenApiExportVersion::V31 => json!({
                        "type": "string",
                        "contentMediaType": "application/octet-stream",
                    }),
                },
            };
            properties.insert(field.name.clone(), prop);
        }
        if field.enabled && !required.iter().any(|r| r.as_str() == Some(&field.name)) {
            required.push(Value::String(field.name.clone()));
        }
    }
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::String("object".to_owned()));
    schema.insert("properties".to_owned(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_owned(), Value::Array(required));
    }
    Value::Object(schema)
}

fn infer_json_schema(value: &Value, version: OpenApiExportVersion) -> Value {
    match value {
        Value::Null => match version {
            OpenApiExportVersion::V30 => json!({ "nullable": true }),
            OpenApiExportVersion::V31 => json!({ "type": "null" }),
        },
        Value::Bool(_) => json!({ "type": "boolean" }),
        Value::Number(num) => {
            if num.is_i64() || num.is_u64() {
                json!({ "type": "integer" })
            } else {
                json!({ "type": "number" })
            }
        }
        Value::String(_) => json!({ "type": "string" }),
        Value::Array(items) => {
            let item_schema = items
                .first()
                .map_or_else(|| json!({}), |first| infer_json_schema(first, version));
            json!({
                "type": "array",
                "items": item_schema,
            })
        }
        Value::Object(map) => {
            let mut properties = Map::new();
            for (key, val) in map {
                properties.insert(key.clone(), infer_json_schema(val, version));
            }
            json!({
                "type": "object",
                "properties": properties,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn swagger_20_petstore_fixture() -> Value {
        json!({
            "swagger": "2.0",
            "info": { "title": "Legacy Petstore", "version": "1.0" },
            "host": "pets.example.com",
            "basePath": "/v2",
            "schemes": ["https", "http"],
            "consumes": ["application/json"],
            "securityDefinitions": {
                "api_key": { "type": "apiKey", "name": "X-API-Key", "in": "header" }
            },
            "definitions": {
                "Pet": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "readOnly": true },
                        "name": { "type": "string", "example": "Milo" },
                        "vaccinated": { "type": "boolean", "default": true }
                    }
                }
            },
            "paths": {
                "/pets/{petId}": {
                    "parameters": [
                        { "name": "petId", "in": "path", "required": true, "type": "string", "x-example": "42" }
                    ],
                    "get": {
                        "summary": "Get pet",
                        "parameters": [
                            { "name": "expand", "in": "query", "required": true, "type": "string", "default": "owner" },
                            { "name": "debug", "in": "query", "required": false, "type": "boolean" },
                            { "name": "X-Trace", "in": "header", "required": false, "type": "string", "default": "abc" },
                            { "name": "X-Required", "in": "header", "required": true, "type": "string", "default": "yes" }
                        ],
                        "security": [{ "api_key": [] }],
                        "responses": { "200": { "description": "OK" } }
                    },
                    "options": {
                        "summary": "Preflight",
                        "responses": { "204": { "description": "No Content" } }
                    }
                },
                "/pets": {
                    "post": {
                        "operationId": "createPet",
                        "parameters": [
                            { "name": "body", "in": "body", "schema": { "$ref": "#/definitions/Pet" } }
                        ],
                        "responses": { "201": { "description": "Created" } }
                    }
                },
                "/pets/upload": {
                    "post": {
                        "summary": "Upload photo",
                        "consumes": ["multipart/form-data"],
                        "parameters": [
                            { "name": "caption", "in": "formData", "type": "string", "required": true, "default": "cute" },
                            { "name": "file", "in": "formData", "type": "file", "required": true },
                            { "name": "note", "in": "formData", "type": "string", "required": false }
                        ],
                        "responses": { "200": { "description": "OK" } }
                    }
                }
            }
        })
    }

    #[test]
    fn imports_swagger_20_with_refs_params_auth_and_bodies() {
        let doc = swagger_20_petstore_fixture();

        let inspection = inspect_document(&doc, None).unwrap();
        assert_eq!(inspection.version, OpenApiVersion::Swagger20);
        assert_eq!(inspection.title, "Legacy Petstore");
        assert_eq!(inspection.request_count, 3);
        assert_eq!(inspection.skipped_method_count, 1);
        assert_eq!(inspection.servers.len(), 2);
        assert_eq!(inspection.default_base_url, "https://pets.example.com/v2");

        let imported = import_document(&doc, None, &OpenApiImportOptions::default()).unwrap();
        assert_eq!(imported.collection.summary.name, "Legacy Petstore");
        assert_eq!(imported.collection.requests.len(), 3);

        let get_pet = &imported.collection.requests[0];
        assert_eq!(get_pet.summary.name, "Get pet");
        assert_eq!(get_pet.request.url, "https://pets.example.com/v2/pets/42");
        assert_eq!(
            get_pet.request.params,
            vec![
                KeyValue::enabled("expand", "owner"),
                KeyValue {
                    enabled: false,
                    name: "debug".to_owned(),
                    value: String::new(),
                },
            ]
        );
        assert_eq!(
            get_pet.request.headers,
            vec![
                KeyValue {
                    enabled: false,
                    name: "X-Trace".to_owned(),
                    value: "abc".to_owned(),
                },
                KeyValue::enabled("X-Required", "yes"),
                KeyValue::enabled("X-API-Key", "<api-key>"),
            ]
        );

        let create_pet = &imported.collection.requests[1];
        assert_eq!(create_pet.summary.name, "createPet");
        assert_eq!(create_pet.request.method, Method::POST);
        assert_eq!(
            create_pet.request.body,
            RequestBody::Json("{\n  \"name\": \"Milo\",\n  \"vaccinated\": true\n}".to_owned())
        );

        let upload = &imported.collection.requests[2];
        assert_eq!(
            upload.request.body,
            RequestBody::Multipart(vec![
                MultipartField::text("caption", "cute"),
                MultipartField::file("file", PathBuf::new()),
                MultipartField {
                    enabled: false,
                    name: "note".to_owned(),
                    value: MultipartValue::Text("string".to_owned()),
                },
            ])
        );
    }

    #[test]
    fn imports_openapi_31_type_arrays_cycles_and_relative_origin_resolution() {
        let doc = json!({
            "openapi": "3.1.0",
            "info": { "title": "Modern API", "version": "3.1" },
            "servers": [{ "url": "/api/{env}", "variables": { "env": { "default": "v3" } } }],
            "components": {
                "schemas": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "label": { "type": ["string", "null"], "examples": ["root"] },
                            "child": { "$ref": "#/components/schemas/Node" }
                        }
                    }
                }
            },
            "paths": {
                "/nodes": {
                    "post": {
                        "summary": "Create node",
                        "requestBody": {
                            "content": {
                                "application/json": {
                                    "schema": { "$ref": "#/components/schemas/Node" }
                                }
                            }
                        }
                    }
                }
            }
        });

        let origin = Url::parse("https://api.acme.test/docs/openapi.json").unwrap();
        let imported =
            import_document(&doc, Some(&origin), &OpenApiImportOptions::default()).unwrap();
        assert_eq!(
            imported.collection.requests[0].request.url,
            "https://api.acme.test/api/{{env}}/nodes"
        );
        assert_eq!(
            imported.collection.variables,
            vec![CollectionVariable::enabled("env", "v3")]
        );
        assert_eq!(
            imported.collection.requests[0].request.body,
            RequestBody::Json("{\n  \"label\": \"root\",\n  \"child\": null\n}".to_owned())
        );
    }

    fn sample_orders_requests(collection_id: uuid::Uuid) -> Vec<CollectionRequest> {
        vec![
            CollectionRequest::new(
                collection_id,
                "Get Order",
                0,
                Arc::new(Request {
                    method: Method::GET,
                    url: "https://api.orders.test/orders/{orderId}?expand=items".to_owned(),
                    params: vec![KeyValue {
                        enabled: false,
                        name: "verbose".to_owned(),
                        value: "true".to_owned(),
                    }],
                    headers: vec![
                        KeyValue::enabled("Authorization", "Bearer secret"),
                        KeyValue {
                            enabled: false,
                            name: "X-Debug".to_owned(),
                            value: "1".to_owned(),
                        },
                    ],
                    body: RequestBody::None,
                }),
            ),
            CollectionRequest::new(
                collection_id,
                "Duplicate Get Order",
                1,
                Arc::new(Request {
                    method: Method::GET,
                    url: "https://api.orders.test/orders/{orderId}?expand=customer".to_owned(),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::None,
                }),
            ),
            CollectionRequest::new(
                collection_id,
                "Upload Receipt",
                2,
                Arc::new(Request {
                    method: Method::POST,
                    url: "https://uploads.orders.test/receipts".to_owned(),
                    params: Vec::new(),
                    headers: Vec::new(),
                    body: RequestBody::Multipart(vec![
                        MultipartField::text("note", "lunch"),
                        MultipartField::file("receipt", "/home/alice/private/secret.pdf"),
                    ]),
                }),
            ),
        ]
    }

    #[test]
    fn export_and_reimport_round_trips_distinct_operations_and_warns_on_duplicates() {
        let collection = CollectionSummary::new("Orders API");
        let requests = sample_orders_requests(collection.id);

        let exported = export_document(
            &collection,
            &[],
            &requests,
            &[],
            false,
            OpenApiExportVersion::V31,
        );
        assert_eq!(exported.warnings.len(), 1);
        assert!(exported.warnings[0].contains("Duplicate Get Order"));
        let serialized = serde_json::to_string(&exported.value).unwrap();
        assert!(
            !serialized.contains("/home/alice/private/secret.pdf"),
            "OpenAPI export must not leak local filesystem paths"
        );

        let reimported =
            import_document(&exported.value, None, &OpenApiImportOptions::default()).unwrap();
        assert_eq!(reimported.collection.requests.len(), 2);
        assert_eq!(
            reimported.collection.requests[0].request.url,
            "https://api.orders.test/orders/{orderId}"
        );
        assert_eq!(
            reimported.collection.requests[0].request.params,
            vec![
                KeyValue::enabled("expand", "items"),
                KeyValue {
                    enabled: false,
                    name: "verbose".to_owned(),
                    value: "true".to_owned(),
                },
            ]
        );
        assert_eq!(
            reimported.collection.requests[0].request.headers,
            vec![
                KeyValue::enabled("Authorization", "Bearer secret"),
                KeyValue {
                    enabled: false,
                    name: "X-Debug".to_owned(),
                    value: "1".to_owned(),
                },
            ]
        );
        assert_eq!(
            reimported.collection.requests[1].request.url,
            "https://uploads.orders.test/receipts"
        );
        assert_eq!(
            reimported.collection.requests[1].request.body,
            RequestBody::Multipart(vec![
                MultipartField::text("note", "lunch"),
                MultipartField::file("receipt", PathBuf::new()),
            ])
        );
    }

    #[test]
    fn imports_swagger_20_and_openapi_tags_into_ordered_folders_skipping_unused_root_tags() {
        let swagger = json!({
            "swagger": "2.0",
            "info": { "title": "Petstore", "version": "1.0.0" },
            "host": "petstore.example.test",
            "schemes": ["https"],
            "tags": [
                { "name": "Unused" },
                { "name": "Users" },
                { "name": "Pets" }
            ],
            "paths": {
                "/health": {
                    "get": { "summary": "Health" }
                },
                "/pets": {
                    "get": { "tags": ["  ", "Pets", "Secondary"], "summary": "List pets" },
                    "post": { "tags": ["Pets"], "summary": "Create pet" }
                },
                "/users": {
                    "get": { "tags": ["Users"], "summary": "List users" }
                },
                "/billing": {
                    "get": { "tags": ["Billing"], "summary": "List invoices" }
                }
            }
        });

        let inspection = inspect_document(&swagger, None).unwrap();
        assert_eq!(inspection.version, OpenApiVersion::Swagger20);
        assert_eq!(inspection.folder_count, 3);
        assert_eq!(inspection.request_count, 5);

        let imported = import_document(&swagger, None, &OpenApiImportOptions::default()).unwrap();
        let folder_names: Vec<&str> = imported
            .collection
            .folders
            .iter()
            .map(|folder| folder.name.as_str())
            .collect();
        // Root `tags` declaration order ("Users", "Pets"), skipping "Unused", then first-appearance ("Billing").
        assert_eq!(folder_names, ["Users", "Pets", "Billing"]);

        let users_id = imported.collection.folders[0].id;
        let pets_id = imported.collection.folders[1].id;
        let billing_id = imported.collection.folders[2].id;
        let by_name: HashMap<&str, (Option<Uuid>, u32)> = imported
            .collection
            .requests
            .iter()
            .map(|req| {
                (
                    req.summary.name.as_str(),
                    (req.summary.folder_id, req.summary.position),
                )
            })
            .collect();
        assert_eq!(by_name["Health"], (None, 0));
        assert_eq!(by_name["List pets"], (Some(pets_id), 0));
        assert_eq!(by_name["Create pet"], (Some(pets_id), 1));
        assert_eq!(by_name["List users"], (Some(users_id), 0));
        assert_eq!(by_name["List invoices"], (Some(billing_id), 0));
    }

    #[test]
    fn exports_and_round_trips_folders_as_openapi_30_and_31_tags() {
        let collection = CollectionSummary::new("Tagged API");
        let auth = FolderSummary::new(collection.id, "Auth", 0);
        let empty = FolderSummary::new(collection.id, "Empty", 1);
        let users = FolderSummary::new(collection.id, "Users", 2);
        let requests = vec![
            CollectionRequest::new(
                collection.id,
                "Login",
                0,
                Arc::new(Request {
                    method: Method::POST,
                    url: "https://api.example.test/login".to_owned(),
                    ..Request::default()
                }),
            )
            .with_folder(Some(auth.id)),
            CollectionRequest::new(
                collection.id,
                "Get User",
                0,
                Arc::new(Request {
                    method: Method::GET,
                    url: "https://api.example.test/users/1".to_owned(),
                    ..Request::default()
                }),
            )
            .with_folder(Some(users.id)),
            CollectionRequest::new(
                collection.id,
                "Ping",
                0,
                Arc::new(Request {
                    method: Method::GET,
                    url: "https://api.example.test/ping".to_owned(),
                    ..Request::default()
                }),
            ),
        ];

        for version in [OpenApiExportVersion::V30, OpenApiExportVersion::V31] {
            let exported = export_document(
                &collection,
                &[users.clone(), empty.clone(), auth.clone()],
                &requests,
                &[],
                false,
                version,
            );
            assert_eq!(
                exported.value["tags"],
                json!([{ "name": "Auth" }, { "name": "Users" }])
            );
            assert_eq!(
                exported.value["paths"]["/login"]["post"]["tags"],
                json!(["Auth"])
            );
            assert_eq!(
                exported.value["paths"]["/users/1"]["get"]["tags"],
                json!(["Users"])
            );
            assert!(
                exported.value["paths"]["/ping"]["get"]
                    .get("tags")
                    .is_none()
            );

            let reimported =
                import_document(&exported.value, None, &OpenApiImportOptions::default()).unwrap();
            assert_eq!(
                reimported
                    .collection
                    .folders
                    .iter()
                    .map(|folder| folder.name.as_str())
                    .collect::<Vec<_>>(),
                ["Auth", "Users"]
            );
            let auth_id = reimported.collection.folders[0].id;
            let users_id = reimported.collection.folders[1].id;
            assert_eq!(
                reimported.collection.requests[0].summary.folder_id,
                Some(auth_id)
            );
            assert_eq!(
                reimported.collection.requests[1].summary.folder_id,
                Some(users_id)
            );
            assert_eq!(reimported.collection.requests[2].summary.folder_id, None);
        }
    }
}
