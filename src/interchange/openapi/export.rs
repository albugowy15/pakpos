//! OpenAPI 3.0 / 3.1 document export helpers.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use url::Url;

use crate::{
    collections::CollectionRequest,
    models::{
        KeyValue, MultipartField, MultipartValue, RequestBody, is_json_media_type,
        is_xml_media_type,
    },
    variables::{
        CollectionVariable, SecretResolutionMode, count_referenced_secrets,
        enabled_named_variables, resolve_request_cloned,
    },
};

use super::{OpenApiExportVersion, import::url_origin};

pub(super) fn build_export_operation(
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

pub(super) fn resolve_requests_for_export(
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
    let secret_var_names: HashSet<&str> = enabled_named_variables(variables)
        .filter(|(_, var)| var.secret)
        .map(|(name, _)| name)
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

pub(super) fn push_unique_variables(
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

pub(super) struct ParsedExportUrl {
    pub(super) origin: Option<String>,
    pub(super) path: String,
    pub(super) query_pairs: Vec<(String, String)>,
}

pub(super) fn parse_url_for_export(raw_url: &str) -> ParsedExportUrl {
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

#[derive(Default)]
struct ExportParamAccumulator {
    seen: HashMap<String, usize>,
    entries: Vec<(String, bool, Vec<String>)>,
}

impl ExportParamAccumulator {
    fn push(&mut self, key: String, display_name: &str, required: bool, value: &str) {
        if let Some(&idx) = self.seen.get(&key) {
            let entry = &mut self.entries[idx];
            entry.1 = entry.1 || required;
            entry.2.push(value.to_owned());
        } else {
            self.seen.insert(key, self.entries.len());
            self.entries
                .push((display_name.to_owned(), required, vec![value.to_owned()]));
        }
    }

    fn extend_into(self, location: &str, out: &mut Vec<Value>) {
        for (name, required, values) in self.entries {
            out.push(build_export_parameter(name, location, required, values));
        }
    }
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

    // 2. Query parameters (deduplicate by exact trimmed name; URL query pairs are required).
    let mut query_acc = ExportParamAccumulator::default();
    for (name, value) in query_pairs {
        let name = name.trim();
        if !name.is_empty() {
            query_acc.push(name.to_owned(), name, true, value);
        }
    }
    for param in params {
        let name = param.name.trim();
        if !name.is_empty() {
            query_acc.push(name.to_owned(), name, param.enabled, &param.value);
        }
    }
    query_acc.extend_into("query", &mut parameters);

    // 3. Header parameters (deduplicate case-insensitively; skip Content-Type when a body exists).
    let has_body = !matches!(body, RequestBody::None);
    let mut header_acc = ExportParamAccumulator::default();
    for header in headers {
        let name = header.name.trim();
        if name.is_empty() || (has_body && name.eq_ignore_ascii_case("content-type")) {
            continue;
        }
        header_acc.push(
            name.to_ascii_lowercase(),
            name,
            header.enabled,
            &header.value,
        );
    }
    header_acc.extend_into("header", &mut parameters);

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

trait ExportFormField {
    fn field_name(&self) -> &str;
    fn is_enabled(&self) -> bool;
}

impl ExportFormField for KeyValue {
    fn field_name(&self) -> &str {
        &self.name
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }
}

impl ExportFormField for MultipartField {
    fn field_name(&self) -> &str {
        &self.name
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }
}

fn string_field_schema(value: &str) -> Value {
    let mut map = Map::new();
    map.insert("type".to_owned(), Value::String("string".to_owned()));
    if !value.is_empty() {
        map.insert("example".to_owned(), Value::String(value.to_owned()));
    }
    Value::Object(map)
}

fn build_object_schema<T: ExportFormField>(
    fields: &[T],
    property_schema: impl Fn(&T) -> Value,
) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<Value> = Vec::new();
    for field in fields {
        let name = field.field_name();
        if name.is_empty() {
            continue;
        }
        if !properties.contains_key(name) {
            properties.insert(name.to_owned(), property_schema(field));
        }
        if field.is_enabled() && !required.iter().any(|r| r.as_str() == Some(name)) {
            required.push(Value::String(name.to_owned()));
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

fn build_export_form_schema(fields: &[KeyValue]) -> Value {
    build_object_schema(fields, |field| string_field_schema(&field.value))
}

fn build_export_multipart_schema(
    fields: &[MultipartField],
    version: OpenApiExportVersion,
) -> Value {
    build_object_schema(fields, |field| match &field.value {
        MultipartValue::Text(value) => string_field_schema(value),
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
    })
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
