//! Postman Collection v2.1 interoperability.
//!
//! The importer reads `serde_json::Value` because Pakpos intentionally supports
//! only a narrow subset of Postman's much larger schema. Folders are flattened,
//! unsupported methods are skipped, unsupported body modes become empty bodies,
//! and Postman-only scripts, variables, authentication, and saved responses are
//! discarded. The result is always the native flat collection model.
//!
//! Export performs the inverse supported mapping and rebases multipart file
//! paths relative to the destination when possible. Structural checks here keep
//! production lightweight; the integration suite validates exports against the
//! vendored official schema.

use std::path::Path;

use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;

use crate::{
    collections::{CollectionRequest, CollectionSummary},
    config::POSTMAN_COLLECTION_SCHEMA,
    models::{
        KeyValue, MultipartField, MultipartValue, Request, RequestBody, parse_supported_method,
        split_url_and_query_params, validate_json,
    },
};

/// A Pakpos collection and its ordered requests produced by an importer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCollection {
    /// Collection metadata.
    pub summary: CollectionSummary,
    /// Flattened, ordered requests belonging to the collection.
    pub requests: Vec<CollectionRequest>,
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
    pub request_count: usize,
    pub skipped_method_count: usize,
}

/// Converts a Postman v2.1 collection into Pakpos's flat collection model.
///
/// Folder nodes are traversed only to find request leaves. Unsupported methods
/// are skipped, while unsupported body modes are imported as an empty body.
/// Postman-only behavior and unknown fields are intentionally discarded.
///
/// # Errors
///
/// Returns [`PostmanError`] if `source` is invalid JSON, does not match the
/// Postman Collection v2.1 structure, or exceeds request count limits.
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
    let mut request_count = 0usize;
    let mut skipped_method_count = 0usize;
    count_items(items, &mut request_count, &mut skipped_method_count);
    Ok(PostmanInspection {
        name: name.to_owned(),
        request_count,
        skipped_method_count,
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
        requests: Vec::new(),
    };
    flatten_items(items, source_directory, &mut imported)?;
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

fn count_items(items: &[Value], request_count: &mut usize, skipped_method_count: &mut usize) {
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        if let Some(request) = item.get("request") {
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
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            count_items(children, request_count, skipped_method_count);
        }
    }
}

/// Serializes a Pakpos collection and its requests as Postman Collection v2.1 JSON.
///
/// Multipart file paths are rebased relative to `destination_directory` when
/// possible so exported files remain portable across machines.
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
/// let json = export_collection(&summary, &[], Path::new(".")).unwrap();
/// assert!(json.contains("\"name\": \"Demo\""));
/// ```
pub fn export_collection(
    collection: &CollectionSummary,
    requests: &[CollectionRequest],
    destination_directory: &Path,
) -> Result<String, PostmanError> {
    let items = requests
        .iter()
        .map(|request| export_request(request, destination_directory))
        .collect::<Vec<_>>();
    serde_json::to_string_pretty(&json!({
        "info": {
            "name": collection.name,
            "schema": POSTMAN_COLLECTION_SCHEMA,
        },
        "item": items,
    }))
    .map_err(|error| PostmanError::new(format!("Could not create Postman JSON: {error}")))
}

fn is_v21_schema(schema: &str) -> bool {
    schema == POSTMAN_COLLECTION_SCHEMA
        || schema
            .trim_end_matches('/')
            .ends_with("/collection/v2.1.0/collection.json")
}

fn flatten_items(
    items: &[Value],
    source_directory: &Path,
    imported: &mut ImportedCollection,
) -> Result<(), PostmanError> {
    // Folder identity has no native representation. Depth-first traversal keeps
    // Postman's visible request order while producing one flat request list.
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        if let Some(request) = item.get("request") {
            if let Some(request) = import_request(item, request, source_directory, imported)? {
                imported.requests.push(request);
            }
        } else if let Some(children) = item.get("item").and_then(Value::as_array) {
            flatten_items(children, source_directory, imported)?;
        }
    }
    Ok(())
}

fn import_request(
    item: &Map<String, Value>,
    value: &Value,
    source_directory: &Path,
    imported: &ImportedCollection,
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
    let position = u32::try_from(imported.requests.len())
        .map_err(|_| PostmanError::new("The Postman collection contains too many requests."))?;

    Ok(Some(CollectionRequest::new(
        imported.summary.id,
        name,
        position,
        Request {
            method,
            url,
            params,
            headers,
            body,
        },
    )))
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
    fn imports_nested_folders_as_one_flat_request_list() {
        let source = format!(
            r#"{{
                "info": {{"name": "Example", "schema": "{POSTMAN_COLLECTION_SCHEMA}"}},
                "item": [
                    {{"name": "First folder", "item": [
                        {{"name": "First", "request": {{"method": "GET", "url": "https://example.com/first"}}}},
                        {{"name": "Nested", "item": [
                            {{"name": "Second", "request": {{"method": "POST", "url": "https://example.com/second"}}}}
                        ]}}
                    ]}},
                    {{"name": "Third", "request": {{"method": "DELETE", "url": "https://example.com/third"}}}}
                ]
            }}"#
        );

        let imported = import_collection(&source, Path::new("/tmp/source")).unwrap();

        assert_eq!(imported.summary.name, "Example");
        assert_eq!(
            imported
                .requests
                .iter()
                .map(|request| request.summary.name.as_str())
                .collect::<Vec<_>>(),
            ["First", "Second", "Third"]
        );
        assert_eq!(
            imported
                .requests
                .iter()
                .map(|request| request.summary.position)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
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

        let exported =
            export_collection(&imported.summary, &imported.requests, Path::new("/tmp")).unwrap();
        let round_trip = import_collection(&exported, Path::new("/tmp")).unwrap();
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

        let exported = export_collection(&collection, &requests, Path::new("/exports")).unwrap();
        let value: Value = serde_json::from_str(&exported).unwrap();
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

        let imported = import_collection(&exported, Path::new("/exports")).unwrap();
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
