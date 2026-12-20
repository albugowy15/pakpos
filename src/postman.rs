//! Postman Collection v2.1 interoperability.
//!
//! The importer reads `serde_json::Value` because Pakpos intentionally supports
//! only a narrow subset of Postman's much larger schema. Top-level folders are
//! preserved as single-level folders while nested subfolders are flattened into
//! their top-level ancestor folder, collection-level `"variable"` entries are
//! preserved as [`CollectionVariable`]s, unsupported methods are skipped,
//! unsupported body modes become empty bodies, and Postman-only scripts,
//! authentication, and saved responses are discarded.
//!
//! Export performs the inverse supported mapping—emitting folder `item` groups
//! followed by root requests and optional top-level `"variable"` entries—and
//! rebases multipart file paths relative to the destination when possible.
//! Structural checks here keep production lightweight; the integration suite
//! validates exports against the vendored official schema.

use std::{collections::HashMap, path::Path};

use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, CollectionSummary, FolderSummary},
    config::POSTMAN_COLLECTION_SCHEMA,
    models::{
        KeyValue, MultipartField, MultipartValue, Request, RequestBody, parse_supported_method,
        split_url_and_query_params, validate_json,
    },
    variables::CollectionVariable,
};

/// A Pakpos collection, its single-level folders, its variables, and its ordered
/// requests produced by an importer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCollection {
    /// Collection metadata.
    pub summary: CollectionSummary,
    /// Ordered single-level folders belonging to the collection.
    pub folders: Vec<FolderSummary>,
    /// Ordered requests belonging to the collection (either at root or inside a folder).
    pub requests: Vec<CollectionRequest>,
    /// Collection-level variables extracted during import.
    pub variables: Vec<CollectionVariable>,
}

/// Serialized Postman Collection v2.1 JSON output along with secret redaction metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostmanExportResult {
    /// Pretty-printed Postman Collection v2.1 JSON document.
    pub json: String,
    /// Number of non-empty secret variable values redacted to `""`.
    pub redacted_secret_count: usize,
}

/// Errors produced when importing or exporting Postman Collection v2.1 JSON.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct PostmanError(String);

impl PostmanError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PostmanInspection {
    pub name: String,
    pub folder_count: usize,
    pub request_count: usize,
    pub skipped_method_count: usize,
    pub variable_count: usize,
    pub ignored_scoped_variable_count: usize,
}

/// Converts a Postman v2.1 collection into Pakpos's single-level folder collection model.
///
/// Top-level folder nodes become [`FolderSummary`] entries; nested subfolders are
/// flattened into their top-level ancestor folder. Unsupported methods are skipped,
/// while unsupported body modes are imported as an empty body. Postman-only behavior
/// and unknown fields are intentionally discarded.
///
/// # Errors
///
/// Returns [`PostmanError`] if `source` is invalid JSON, does not match the
/// Postman Collection v2.1 structure, or exceeds folder/request count limits.
pub fn import_collection(
    source: &str,
    source_directory: &Path,
) -> Result<ImportedCollection, PostmanError> {
    let root: Value = serde_json::from_str(source)
        .map_err(|error| PostmanError::new(format!("Invalid Postman JSON: {error}")))?;
    import_value(&root, source_directory, None)
}

pub(crate) fn inspect_value(root: &Value) -> Result<PostmanInspection, PostmanError> {
    let (name, items) = parse_postman_header(root)?;
    let variable_count = import_variables(root).len();
    let mut folder_count = 0usize;
    let mut request_count = 0usize;
    let mut skipped_method_count = 0usize;
    let mut ignored_scoped_variable_count = 0usize;
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        ignored_scoped_variable_count += count_item_variables(item);
        if let Some(request) = item.get("request") {
            count_request_method(request, &mut request_count, &mut skipped_method_count);
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            folder_count += 1;
            count_nested_items(
                children,
                &mut request_count,
                &mut skipped_method_count,
                &mut ignored_scoped_variable_count,
            );
        }
    }
    Ok(PostmanInspection {
        name: name.to_owned(),
        folder_count,
        request_count,
        skipped_method_count,
        variable_count,
        ignored_scoped_variable_count,
    })
}

pub(crate) fn import_value(
    root: &Value,
    source_directory: &Path,
    name_override: Option<&str>,
) -> Result<ImportedCollection, PostmanError> {
    let (default_name, items) = parse_postman_header(root)?;
    let collection_name = name_override
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(default_name);

    let summary = CollectionSummary::new(collection_name);
    let mut imported = ImportedCollection {
        summary,
        folders: Vec::new(),
        requests: Vec::new(),
        variables: import_variables(root),
    };
    let mut root_position = 0u32;
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        if let Some(request) = item.get("request") {
            if let Some(request) = import_request(
                item,
                request,
                source_directory,
                imported.summary.id,
                None,
                &mut root_position,
            )? {
                imported.requests.push(request);
            }
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            let folder_name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or("Folder");
            let folder_position = u32::try_from(imported.folders.len()).map_err(|_| {
                PostmanError::new("The Postman collection contains too many folders.")
            })?;
            let folder = FolderSummary::new(imported.summary.id, folder_name, folder_position);
            let folder_id = folder.id;
            imported.folders.push(folder);
            let mut folder_request_position = 0u32;
            flatten_folder_items(
                children,
                source_directory,
                folder_id,
                &mut folder_request_position,
                &mut imported,
            )?;
        }
    }
    Ok(imported)
}

fn parse_postman_header(root: &Value) -> Result<(&str, &[Value]), PostmanError> {
    let root = root
        .as_object()
        .ok_or_else(|| PostmanError::new("A Postman collection must be a JSON object."))?;
    let info = root
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(|| PostmanError::new("The Postman collection is missing its info object."))?;
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| PostmanError::new("The Postman collection needs a name."))?;
    let schema = info.get("schema").and_then(Value::as_str).ok_or_else(|| {
        PostmanError::new("The Postman collection is missing its schema version.")
    })?;
    if !is_v21_schema(schema) {
        return Err(PostmanError::new(
            "Only Postman Collection v2.1 files can be imported.",
        ));
    }
    let items = root
        .get("item")
        .and_then(Value::as_array)
        .ok_or_else(|| PostmanError::new("The Postman collection is missing its item list."))?;
    Ok((name, items))
}

fn count_request_method(
    request: &Value,
    request_count: &mut usize,
    skipped_method_count: &mut usize,
) {
    if let Some(method) = request
        .as_object()
        .and_then(|req| req.get("method"))
        .and_then(Value::as_str)
    {
        if parse_supported_method(method).is_ok() {
            *request_count += 1;
        } else {
            *skipped_method_count += 1;
        }
    }
}

fn count_nested_items(
    items: &[Value],
    request_count: &mut usize,
    skipped_method_count: &mut usize,
    ignored_scoped_variable_count: &mut usize,
) {
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        *ignored_scoped_variable_count += count_item_variables(item);
        if let Some(request) = item.get("request") {
            count_request_method(request, request_count, skipped_method_count);
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            count_nested_items(
                children,
                request_count,
                skipped_method_count,
                ignored_scoped_variable_count,
            );
        }
    }
}

fn count_item_variables(item: &Map<String, Value>) -> usize {
    item.get("variable")
        .and_then(Value::as_array)
        .map_or(0, |vars| {
            vars.iter().filter(|entry| entry.is_object()).count()
        })
}

fn import_variables(root: &Value) -> Vec<CollectionVariable> {
    let Some(entries) = root
        .as_object()
        .and_then(|obj| obj.get("variable"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut variables = Vec::new();
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let raw_name = object
            .get("key")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                object
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
            });
        let Some(name) = raw_name.map(str::trim) else {
            continue;
        };
        let value = match object.get("value") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Bool(flag)) => flag.to_string(),
            Some(Value::Number(num)) => num.to_string(),
            Some(Value::Null) | None => String::new(),
            Some(other) => serde_json::to_string(other).unwrap_or_default(),
        };
        let enabled = object.get("disabled").and_then(Value::as_bool) != Some(true);
        let secret = object
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.eq_ignore_ascii_case("secret"));
        variables.push(CollectionVariable {
            enabled,
            name: name.to_owned(),
            value,
            secret,
        });
    }
    variables
}

/// Serializes a Pakpos collection, its single-level folders, its variables, and
/// its requests as Postman Collection v2.1 JSON.
///
/// Folders are emitted first in `(position, id)` order as Postman `item` groups,
/// followed by root requests in `(position, id)` order. Non-blank variables are
/// emitted under the top-level `"variable"` array with `"type": "string"` for
/// strict Postman v2.1 Draft 4 schema compliance; secret values are redacted to
/// `""` unless `include_secrets` is `true`. Multipart file paths are rebased
/// relative to `destination_directory` when possible so exported files remain
/// portable across machines.
///
/// # Errors
///
/// Returns [`PostmanError`] if JSON serialization fails.
///
/// # Examples
///
/// ```
/// use std::path::Path;
/// use pakpos::{collections::CollectionSummary, postman::export_collection};
///
/// let summary = CollectionSummary::new("Demo");
/// let result = export_collection(&summary, &[], &[], &[], false, Path::new(".")).unwrap();
/// assert!(result.json.contains("\"name\": \"Demo\""));
/// ```
pub fn export_collection(
    collection: &CollectionSummary,
    folders: &[FolderSummary],
    requests: &[CollectionRequest],
    variables: &[CollectionVariable],
    include_secrets: bool,
    destination_directory: &Path,
) -> Result<PostmanExportResult, PostmanError> {
    let mut sorted_folders: Vec<&FolderSummary> = folders.iter().collect();
    sorted_folders.sort_unstable_by_key(|folder| (folder.position, folder.id));

    let mut requests_by_folder: HashMap<Uuid, Vec<&CollectionRequest>> = sorted_folders
        .iter()
        .map(|folder| (folder.id, Vec::new()))
        .collect();
    let mut root_requests: Vec<&CollectionRequest> = Vec::new();
    for request in requests {
        if let Some(folder_id) = request.summary.folder_id
            && let Some(bucket) = requests_by_folder.get_mut(&folder_id)
        {
            bucket.push(request);
        } else {
            root_requests.push(request);
        }
    }

    let mut items = Vec::with_capacity(sorted_folders.len() + root_requests.len());
    for folder in sorted_folders {
        let mut folder_requests = requests_by_folder.remove(&folder.id).unwrap_or_default();
        folder_requests
            .sort_unstable_by_key(|request| (request.summary.position, request.summary.id));
        let children = folder_requests
            .into_iter()
            .map(|request| export_request(request, destination_directory))
            .collect::<Vec<_>>();
        items.push(json!({
            "name": folder.name,
            "item": children,
        }));
    }

    root_requests.sort_unstable_by_key(|request| (request.summary.position, request.summary.id));
    for request in root_requests {
        items.push(export_request(request, destination_directory));
    }

    let mut redacted_secret_count = 0usize;
    let exported_variables: Vec<Value> = variables
        .iter()
        .filter(|variable| !variable.is_blank())
        .map(|variable| {
            let value = if variable.secret && !include_secrets {
                if !variable.value.is_empty() {
                    redacted_secret_count += 1;
                }
                ""
            } else {
                variable.value.as_str()
            };
            let mut object = Map::new();
            object.insert("key".to_owned(), Value::String(variable.name.clone()));
            object.insert("value".to_owned(), Value::String(value.to_owned()));
            object.insert("type".to_owned(), Value::String("string".to_owned()));
            if !variable.enabled {
                object.insert("disabled".to_owned(), Value::Bool(true));
            }
            Value::Object(object)
        })
        .collect();

    let mut root = Map::new();
    root.insert(
        "info".to_owned(),
        json!({
            "name": collection.name,
            "schema": POSTMAN_COLLECTION_SCHEMA,
        }),
    );
    root.insert("item".to_owned(), Value::Array(items));
    if !exported_variables.is_empty() {
        root.insert("variable".to_owned(), Value::Array(exported_variables));
    }

    let json = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|error| PostmanError::new(format!("Could not create Postman JSON: {error}")))?;
    Ok(PostmanExportResult {
        json,
        redacted_secret_count,
    })
}

fn is_v21_schema(schema: &str) -> bool {
    schema == POSTMAN_COLLECTION_SCHEMA
        || schema
            .trim_end_matches('/')
            .ends_with("/collection/v2.1.0/collection.json")
}

fn flatten_folder_items(
    items: &[Value],
    source_directory: &Path,
    folder_id: Uuid,
    position_counter: &mut u32,
    imported: &mut ImportedCollection,
) -> Result<(), PostmanError> {
    // Pakpos models single-level folders. Depth-first traversal flattens nested
    // Postman subfolders into their top-level ancestor folder in visible order.
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        if let Some(request) = item.get("request") {
            if let Some(request) = import_request(
                item,
                request,
                source_directory,
                imported.summary.id,
                Some(folder_id),
                position_counter,
            )? {
                imported.requests.push(request);
            }
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            flatten_folder_items(
                children,
                source_directory,
                folder_id,
                position_counter,
                imported,
            )?;
        }
    }
    Ok(())
}

fn import_request(
    item: &Map<String, Value>,
    value: &Value,
    source_directory: &Path,
    collection_id: Uuid,
    folder_id: Option<Uuid>,
    position_counter: &mut u32,
) -> Result<Option<CollectionRequest>, PostmanError> {
    let Some(request) = value.as_object() else {
        return Ok(None);
    };
    let Some(method) = request
        .get("method")
        .and_then(Value::as_str)
        .and_then(|method| parse_supported_method(method).ok())
    else {
        return Ok(None);
    };
    let (url, params) = request
        .get("url")
        .map(import_url_and_params)
        .transpose()?
        .unwrap_or_default();
    let headers = request
        .get("header")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |headers| import_key_values(headers));
    let body = import_body(request.get("body"), &headers, source_directory);
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("HTTP Request");
    let position = *position_counter;
    *position_counter = position
        .checked_add(1)
        .ok_or_else(|| PostmanError::new("The Postman collection contains too many requests."))?;

    Ok(Some(
        CollectionRequest::new(
            collection_id,
            name,
            position,
            Request {
                method,
                url,
                params,
                headers,
                body,
            },
        )
        .with_folder(folder_id),
    ))
}

fn import_url_and_params(value: &Value) -> Result<(String, Vec<KeyValue>), PostmanError> {
    if let Some(url) = value.as_str() {
        return Ok(split_url_and_query_params(url));
    }
    let Some(url) = value.as_object() else {
        return Err(PostmanError::new(
            "A request URL must be a string or structured URL object.",
        ));
    };
    let structured_query = url
        .get("query")
        .and_then(Value::as_array)
        .filter(|query| !query.is_empty())
        .map(|query| import_query_params(query));

    if let Some(raw) = url.get("raw").and_then(Value::as_str) {
        let (base_url, raw_params) = split_url_and_query_params(raw);
        let params = structured_query.unwrap_or(raw_params);
        return Ok((base_url, params));
    }

    let protocol = url
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("http");
    let host = string_or_joined(url.get("host"), ".");
    let path = string_or_joined(url.get("path"), "/");
    if host.is_empty() {
        return Err(PostmanError::new(
            "A structured Postman URL without raw text needs a host.",
        ));
    }
    let mut rendered = format!("{protocol}://{host}");
    if let Some(port) = url
        .get("port")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|port| !port.is_empty())
        && !host.contains(':')
    {
        rendered.push(':');
        rendered.push_str(port);
    }
    if !path.is_empty() {
        rendered.push('/');
        rendered.push_str(path.trim_start_matches('/'));
    }
    if let Some(hash) = url
        .get("hash")
        .and_then(Value::as_str)
        .filter(|hash| !hash.is_empty())
    {
        rendered.push('#');
        rendered.push_str(hash.trim_start_matches('#'));
    }
    let (base_url, mut inline_params) = split_url_and_query_params(&rendered);
    if let Some(query_params) = structured_query {
        inline_params.extend(query_params);
    }
    Ok((base_url, inline_params))
}

fn import_query_params(items: &[Value]) -> Vec<KeyValue> {
    items
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|item| {
            let key = item.get("key")?.as_str()?;
            let raw_value = item
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(KeyValue {
                enabled: item.get("disabled").and_then(Value::as_bool) != Some(true),
                name: percent_decode_str(key).decode_utf8_lossy().into_owned(),
                value: percent_decode_str(raw_value)
                    .decode_utf8_lossy()
                    .into_owned(),
            })
        })
        .collect()
}

fn string_or_joined(value: Option<&Value>, separator: &str) -> String {
    match value {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

fn import_key_values(items: &[Value]) -> Vec<KeyValue> {
    items
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|item| {
            Some(KeyValue {
                enabled: item.get("disabled").and_then(Value::as_bool) != Some(true),
                name: item.get("key")?.as_str()?.to_owned(),
                value: item
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect()
}

fn import_body(body: Option<&Value>, headers: &[KeyValue], source_directory: &Path) -> RequestBody {
    let Some(body) = body.and_then(Value::as_object) else {
        return RequestBody::None;
    };
    match body.get("mode").and_then(Value::as_str) {
        Some("raw") => {
            let raw = body.get("raw").and_then(Value::as_str).unwrap_or_default();
            let language = body
                .get("options")
                .and_then(|options| options.get("raw"))
                .and_then(|raw| raw.get("language"))
                .and_then(Value::as_str);
            let language_is_json =
                language.is_some_and(|language| language.eq_ignore_ascii_case("json"));
            let language_is_xml =
                language.is_some_and(|language| language.eq_ignore_ascii_case("xml"));
            let content_type = headers.iter().find_map(|header| {
                (header.enabled && header.name.eq_ignore_ascii_case("content-type"))
                    .then(|| header.value.split(';').next().unwrap_or_default().trim())
            });
            let content_type_is_json = content_type.is_some_and(|value| {
                value.eq_ignore_ascii_case("application/json")
                    || value
                        .get(value.len().saturating_sub(5)..)
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case("+json"))
            });
            let content_type_is_xml = content_type.is_some_and(|value| {
                value.eq_ignore_ascii_case("application/xml")
                    || value.eq_ignore_ascii_case("text/xml")
                    || value
                        .get(value.len().saturating_sub(4)..)
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case("+xml"))
            });
            if language_is_json
                || content_type_is_json
                || (language.is_none() && content_type.is_none() && validate_json(raw).is_ok())
            {
                RequestBody::Json(raw.to_owned())
            } else if language_is_xml || content_type_is_xml {
                RequestBody::Xml(raw.to_owned())
            } else {
                RequestBody::Text(raw.to_owned())
            }
        }
        Some("urlencoded") => RequestBody::FormUrlEncoded(import_key_values(
            body.get("urlencoded")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice),
        )),
        Some("formdata") => RequestBody::Multipart(
            body.get("formdata")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |fields| import_formdata(fields, source_directory)),
        ),
        // Unsupported Postman body modes (e.g. graphql, file) fall back to None.
        _ => RequestBody::None,
    }
}

fn import_formdata(fields: &[Value], source_directory: &Path) -> Vec<MultipartField> {
    fields
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|field| {
            let name = field.get("key")?.as_str()?.to_owned();
            let enabled = field.get("disabled").and_then(Value::as_bool) != Some(true);
            let value = match field.get("type").and_then(Value::as_str) {
                Some("file") => {
                    let source = match field.get("src") {
                        Some(Value::String(source)) => source.as_str(),
                        Some(Value::Array(sources)) => sources.iter().find_map(Value::as_str)?,
                        _ => return None,
                    };
                    let path = Path::new(source);
                    MultipartValue::File(if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        source_directory.join(path)
                    })
                }
                Some("text") | None => MultipartValue::Text(
                    field
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ),
                _ => return None,
            };
            Some(MultipartField {
                enabled,
                name,
                value,
            })
        })
        .collect()
}

fn export_request(request: &CollectionRequest, destination_directory: &Path) -> Value {
    let headers = request
        .request
        .headers
        .iter()
        .map(export_key_value)
        .collect::<Vec<_>>();
    let mut exported = json!({
        "name": request.summary.name,
        "request": {
            "method": request.request.method.as_str(),
            "header": headers,
            "url": export_url(&request.request),
        }
    });
    let body = match &request.request.body {
        RequestBody::None => None,
        RequestBody::Json(source) => Some(json!({
            "mode": "raw",
            "raw": source,
            "options": { "raw": { "language": "json" } },
        })),
        RequestBody::Xml(source) => Some(json!({
            "mode": "raw",
            "raw": source,
            "options": { "raw": { "language": "xml" } },
        })),
        RequestBody::FormUrlEncoded(fields) => Some(json!({
            "mode": "urlencoded",
            "urlencoded": fields
                .iter()
                .map(export_key_value)
                .collect::<Vec<_>>(),
        })),
        RequestBody::Text(source) => Some(json!({
            "mode": "raw",
            "raw": source,
            "options": { "raw": { "language": "text" } },
        })),
        RequestBody::Multipart(fields) => Some(json!({
            "mode": "formdata",
            "formdata": fields
                .iter()
                .map(|field| export_formdata(field, destination_directory))
                .collect::<Vec<_>>(),
        })),
    };
    if let Some(body) = body {
        exported["request"]["body"] = body;
    }
    exported
}

fn export_formdata(field: &MultipartField, destination_directory: &Path) -> Value {
    let mut exported = match &field.value {
        MultipartValue::Text(value) => json!({
            "key": field.name,
            "value": value,
            "type": "text",
        }),
        MultipartValue::File(path) => {
            let path = path
                .strip_prefix(destination_directory)
                .unwrap_or(path)
                .to_string_lossy();
            json!({
                "key": field.name,
                "src": path,
                "type": "file",
            })
        }
    };
    if !field.enabled {
        exported["disabled"] = Value::Bool(true);
    }
    exported
}

fn export_url(request: &Request) -> Value {
    let has_request_params = request.params.iter().any(|param| !param.is_blank_param());
    if !has_request_params && !request.url.contains('?') {
        return Value::String(request.url.clone());
    }
    let (base_url, mut query_params) = split_url_and_query_params(&request.url);
    query_params.extend(
        request
            .params
            .iter()
            .filter(|param| !param.is_blank_param())
            .cloned(),
    );
    if query_params.is_empty() {
        return Value::String(request.url.clone());
    }

    let raw = build_postman_raw_url(&base_url, &query_params);
    let query = query_params
        .iter()
        .map(export_query_param)
        .collect::<Vec<_>>();

    let mut object = Map::new();
    object.insert("raw".to_owned(), Value::String(raw));
    if let Ok(parsed) = Url::parse(base_url.trim())
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host_str) = parsed.host_str()
    {
        object.insert(
            "protocol".to_owned(),
            Value::String(parsed.scheme().to_owned()),
        );
        let host = if host_str.starts_with('[') {
            vec![Value::String(host_str.to_owned())]
        } else {
            host_str
                .split('.')
                .map(|segment| Value::String(segment.to_owned()))
                .collect()
        };
        object.insert("host".to_owned(), Value::Array(host));
        if let Some(port) = parsed.port() {
            object.insert("port".to_owned(), Value::String(port.to_string()));
        }
        if let Some(segments) = parsed.path_segments() {
            let path: Vec<Value> = segments
                .filter(|segment| !segment.is_empty())
                .map(|segment| Value::String(segment.to_owned()))
                .collect();
            if !path.is_empty() {
                object.insert("path".to_owned(), Value::Array(path));
            }
        }
        if let Some(fragment) = parsed.fragment() {
            object.insert("hash".to_owned(), Value::String(fragment.to_owned()));
        }
    }
    object.insert("query".to_owned(), Value::Array(query));
    Value::Object(object)
}

fn build_postman_raw_url(base_url: &str, query_params: &[KeyValue]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for param in query_params
        .iter()
        .filter(|param| param.enabled && !param.is_blank_param())
    {
        serializer.append_pair(&param.name, &param.value);
    }
    let encoded_query = serializer.finish();
    if encoded_query.is_empty() {
        return base_url.to_owned();
    }
    match base_url.split_once('#') {
        Some((before_hash, fragment)) => format!("{before_hash}?{encoded_query}#{fragment}"),
        None => format!("{base_url}?{encoded_query}"),
    }
}

fn export_query_param(item: &KeyValue) -> Value {
    let mut exported = json!({
        "key": item.name,
        "value": item.value,
    });
    if !item.enabled {
        exported["disabled"] = Value::Bool(true);
    }
    exported
}

fn export_key_value(item: &KeyValue) -> Value {
    let mut exported = json!({
        "key": item.name,
        "value": item.value,
        "type": "text",
    });
    if !item.enabled {
        exported["disabled"] = Value::Bool(true);
    }
    exported
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc};

    use super::*;
    use crate::models::Method;

    #[test]
    fn preserves_top_level_folders_flattens_nested_subfolders_and_round_trips() {
        let source = format!(
            r#"{{
                "info": {{"name": "Example", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "item": [
                    {{"name": "Auth", "item": [
                        {{"name": "First", "request": {{"method": "GET", "url": "https://example.com/first"}}}},
                        {{"name": "OAuth", "item": [
                            {{"name": "Second", "request": {{"method": "POST", "url": "https://example.com/second"}}}}
                        ]}}
                    ]}},
                    {{"name": "Empty", "item": []}},
                    {{"name": "Third", "request": {{"method": "DELETE", "url": "https://example.com/third"}}}}
                ]
            }}"#
        );

        let root: Value = serde_json::from_str(&source).unwrap();
        let inspection = inspect_value(&root).unwrap();
        assert_eq!(inspection.folder_count, 2);
        assert_eq!(inspection.request_count, 3);

        let imported = import_collection(&source, Path::new("/tmp/source")).unwrap();

        assert_eq!(imported.summary.name, "Example");
        assert_eq!(imported.folders.len(), 2);
        assert_eq!(imported.folders[0].name, "Auth");
        assert_eq!(imported.folders[0].position, 0);
        assert_eq!(imported.folders[1].name, "Empty");
        assert_eq!(imported.folders[1].position, 1);

        let auth_id = imported.folders[0].id;
        assert_eq!(
            imported
                .requests
                .iter()
                .map(|request| (
                    request.summary.name.as_str(),
                    request.summary.folder_id,
                    request.summary.position,
                ))
                .collect::<Vec<_>>(),
            [
                ("First", Some(auth_id), 0),
                ("Second", Some(auth_id), 1),
                ("Third", None, 0),
            ]
        );

        let exported = export_collection(
            &imported.summary,
            &imported.folders,
            &imported.requests,
            &imported.variables,
            true,
            Path::new("/tmp/source"),
        )
        .unwrap();
        let exported_value: Value = serde_json::from_str(&exported.json).unwrap();
        assert_eq!(exported_value["item"][0]["name"], "Auth");
        assert_eq!(exported_value["item"][0]["item"][0]["name"], "First");
        assert_eq!(exported_value["item"][0]["item"][1]["name"], "Second");
        assert_eq!(exported_value["item"][1]["name"], "Empty");
        assert_eq!(exported_value["item"][1]["item"], json!([]));
        assert_eq!(exported_value["item"][2]["name"], "Third");

        let round_tripped = import_collection(&exported.json, Path::new("/tmp/source")).unwrap();
        assert_eq!(
            round_tripped
                .folders
                .iter()
                .map(|folder| folder.name.as_str())
                .collect::<Vec<_>>(),
            ["Auth", "Empty"]
        );
        assert_eq!(round_tripped.requests.len(), 3);
        assert_eq!(
            round_tripped.requests[0].summary.folder_id,
            Some(round_tripped.folders[0].id)
        );
        assert_eq!(
            round_tripped.requests[1].summary.folder_id,
            Some(round_tripped.folders[0].id)
        );
        assert_eq!(round_tripped.requests[2].summary.folder_id, None);
    }

    #[test]
    fn imports_supported_fields_and_discards_unsupported_behavior() {
        let source = format!(
            r#"{{
                "info": {{"name": "API", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "variable": [{{"key": "host", "value": "example.com"}}],
                "auth": {{"type": "bearer"}},
                "item": [
                    {{"name": "Skipped", "event": [], "request": {{"method": "OPTIONS", "url": "https://example.com"}}}},
                    {{"name": "Imported", "request": {{
                        "method": "POST",
                        "url": {{
                            "protocol": "https",
                            "host": ["api", "example", "com"],
                            "path": ["v1", "things"],
                            "query": [
                                {{"key": "tag", "value": "one"}},
                                {{"key": "tag", "value": "two"}},
                                {{"key": "hidden", "value": "yes", "disabled": true}}
                            ]
                        }},
                        "header": [
                            {{"key": "X-Test", "value": "one"}},
                            {{"key": "X-Test", "value": "two", "disabled": true}}
                        ],
                        "body": {{"mode": "graphql", "graphql": {{"query": "query X"}}}},
                        "auth": {{"type": "basic"}}
                    }}}}
                ]
            }}"#
        );

        let imported = import_collection(&source, Path::new("/tmp/source")).unwrap();

        assert_eq!(imported.requests.len(), 1);
        let request = &imported.requests[0].request;
        assert_eq!(request.url, "https://api.example.com/v1/things");
        assert_eq!(
            request.params,
            vec![
                KeyValue::enabled("tag", "one"),
                KeyValue::enabled("tag", "two"),
                KeyValue {
                    enabled: false,
                    name: "hidden".to_owned(),
                    value: "yes".to_owned(),
                },
            ]
        );
        assert_eq!(request.headers.len(), 2);
        assert!(!request.headers[1].enabled);
        assert_eq!(request.body, RequestBody::None);
    }

    #[test]
    fn imports_json_and_relative_multipart_files() {
        let source = format!(
            r#"{{
                "info": {{"name": "Bodies", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "item": [
                    {{"name": "JSON", "request": {{
                        "method": "POST", "url": "https://example.com/json",
                        "body": {{"mode": "raw", "raw": "{{\"ok\":true}}", "options": {{"raw": {{"language": "json"}}}}}}
                    }}}},
                    {{"name": "Upload", "request": {{
                        "method": "POST", "url": "https://example.com/upload",
                        "body": {{"mode": "formdata", "formdata": [
                            {{"key": "label", "value": "avatar", "type": "text"}},
                            {{"key": "asset", "src": "files/avatar.png", "type": "file", "disabled": true}}
                        ]}}
                    }}}}
                ]
            }}"#
        );

        let imported = import_collection(&source, Path::new("/data/collection")).unwrap();

        assert_eq!(
            imported.requests[0].request.body,
            RequestBody::Json(r#"{"ok":true}"#.to_owned())
        );
        let RequestBody::Multipart(fields) = &imported.requests[1].request.body else {
            panic!("expected multipart body");
        };
        assert_eq!(fields[0], MultipartField::text("label", "avatar"));
        assert_eq!(
            fields[1],
            MultipartField {
                enabled: false,
                name: "asset".to_owned(),
                value: MultipartValue::File(PathBuf::from("/data/collection/files/avatar.png")),
            }
        );
    }

    #[test]
    fn imports_and_exports_form_plain_text_and_xml_bodies() {
        let source = format!(
            r#"{{
                "info": {{"name": "Text bodies", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "item": [
                    {{"name": "Form", "request": {{
                        "method": "POST", "url": "https://example.com/form",
                        "body": {{"mode": "urlencoded", "urlencoded": [
                            {{"key": "name", "value": "Pakpos", "type": "text"}},
                            {{"key": "tag", "value": "one two", "type": "text"}},
                            {{"key": "ignored", "value": "value", "type": "text", "disabled": true}}
                        ]}}
                    }}}},
                    {{"name": "Text", "request": {{
                        "method": "POST", "url": "https://example.com/text",
                        "body": {{"mode": "raw", "raw": "42", "options": {{"raw": {{"language": "text"}}}}}}
                    }}}},
                    {{"name": "XML", "request": {{
                        "method": "POST", "url": "https://example.com/xml",
                        "header": [{{"key": "Content-Type", "value": "application/soap+xml"}}],
                        "body": {{"mode": "raw", "raw": "<message>hello</message>"}}
                    }}}}
                ]
            }}"#
        );

        let imported = import_collection(&source, Path::new("/tmp")).unwrap();
        assert_eq!(
            imported.requests[0].request.body,
            RequestBody::FormUrlEncoded(vec![
                KeyValue::enabled("name", "Pakpos"),
                KeyValue::enabled("tag", "one two"),
                KeyValue {
                    enabled: false,
                    name: "ignored".to_owned(),
                    value: "value".to_owned(),
                },
            ])
        );
        assert_eq!(
            imported.requests[1].request.body,
            RequestBody::Text("42".to_owned())
        );
        assert_eq!(
            imported.requests[2].request.body,
            RequestBody::Xml("<message>hello</message>".to_owned())
        );

        let exported = export_collection(
            &imported.summary,
            &imported.folders,
            &imported.requests,
            &imported.variables,
            true,
            Path::new("/tmp"),
        )
        .unwrap();
        let round_trip = import_collection(&exported.json, Path::new("/tmp")).unwrap();
        assert_eq!(round_trip.requests[0].request, imported.requests[0].request);
        assert_eq!(round_trip.requests[1].request, imported.requests[1].request);
        assert_eq!(round_trip.requests[2].request, imported.requests[2].request);
    }

    #[test]
    fn exports_requests_at_the_collection_root_and_round_trips_supported_values() {
        let collection = CollectionSummary::new("API");
        let requests = vec![CollectionRequest::new(
            collection.id,
            "Upload",
            0,
            Arc::new(Request {
                method: Method::POST,
                url: "https://example.com/upload".to_owned(),
                params: vec![
                    KeyValue::enabled("tag", "one"),
                    KeyValue::enabled("tag", "two words"),
                    KeyValue {
                        enabled: false,
                        name: "hidden".to_owned(),
                        value: "skip".to_owned(),
                    },
                ],
                headers: vec![KeyValue {
                    enabled: false,
                    name: "X-Test".to_owned(),
                    value: "value".to_owned(),
                }],
                body: RequestBody::Multipart(vec![MultipartField::file(
                    "asset",
                    "/exports/files/avatar.png",
                )]),
            }),
        )];

        let exported = export_collection(
            &collection,
            &[],
            &requests,
            &[],
            false,
            Path::new("/exports"),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&exported.json).unwrap();
        assert!(value["item"][0].get("item").is_none());
        assert_eq!(
            value["item"][0]["request"]["url"]["raw"],
            "https://example.com/upload?tag=one&tag=two+words"
        );
        assert_eq!(
            value["item"][0]["request"]["url"]["query"][2]["disabled"],
            Value::Bool(true)
        );
        assert_eq!(
            value["item"][0]["request"]["body"]["formdata"][0]["src"],
            "files/avatar.png"
        );

        let imported = import_collection(&exported.json, Path::new("/exports")).unwrap();
        assert_eq!(imported.requests[0].request, requests[0].request);
    }

    #[test]
    fn imports_string_url_query_params_into_params_and_strips_url() {
        let source = format!(
            r#"{{
                "info": {{"name": "String URL", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "item": [
                    {{"name": "Search", "request": {{
                        "method": "GET",
                        "url": "https://example.com/search?q=hello%20world&tag=rust#results"
                    }}}}
                ]
            }}"#
        );

        let imported = import_collection(&source, Path::new("/tmp")).unwrap();
        let request = &imported.requests[0].request;
        assert_eq!(request.url, "https://example.com/search#results");
        assert_eq!(
            request.params,
            vec![
                KeyValue::enabled("q", "hello world"),
                KeyValue::enabled("tag", "rust"),
            ]
        );
    }

    #[test]
    fn rejects_non_v21_collections_without_partial_results() {
        let source = r#"{
            "info": {"name": "Old", "schema": "https://example.com/v2.0.0.json"},
            "item": []
        }"#;

        assert_eq!(
            import_collection(source, Path::new("/tmp"))
                .unwrap_err()
                .to_string(),
            "Only Postman Collection v2.1 files can be imported."
        );
    }
}
