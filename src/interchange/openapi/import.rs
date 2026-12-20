//! Swagger 2.0 and OpenAPI 3.0 / 3.1 document import helpers.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::PathBuf,
};

use percent_encoding::utf8_percent_encode;
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;

use crate::{
    collections::{CollectionRequest, FolderSummary},
    models::{
        KeyValue, Method, MultipartField, MultipartValue, Request, RequestBody, is_json_media_type,
        is_xml_media_type, push_header_if_absent, split_url_and_query_params,
        starts_with_ignore_ascii_case,
    },
    variables::{CollectionVariable, find_placeholders},
};

use super::{
    DEFAULT_FALLBACK_BASE_URL, OpenApiError, OpenApiVersion, PATH_SEGMENT_ENCODE_SET,
    PathMethodKind, ServerChoice, classify_path_method,
    export::push_unique_variables,
    schema::{
        extract_explicit_schema_example, extract_form_urlencoded_fields, extract_media_type_value,
        extract_multipart_fields, extract_text_body, extract_xml_body, first_examples_map_value,
        resolve_object_ref, synthesize_schema_object, synthesize_schema_value,
        synthesize_xml_from_schema,
    },
    string_array,
};

pub(super) fn assign_tag_folders<'a>(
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

pub(super) struct ImportContext<'a> {
    pub(super) root: &'a Value,
    pub(super) collection_id: Uuid,
    pub(super) version: OpenApiVersion,
    pub(super) origin_url: Option<&'a Url>,
    pub(super) user_base_url: Option<&'a str>,
    pub(super) default_base_url: &'a str,
    pub(super) root_consumes: &'a [String],
    pub(super) root_security: Option<&'a [Value]>,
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
pub(super) fn import_path_item<'a>(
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

pub(super) fn extract_primary_tag(operation: &Map<String, Value>) -> Option<&str> {
    operation
        .get("tags")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|tag| !tag.is_empty())
}

pub(super) fn extract_servers(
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

pub(super) fn extract_oas3_servers(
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

pub(super) fn collect_initial_server_variables(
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

pub(super) fn url_origin(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let mut origin = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        let _ = write!(origin, ":{port}");
    }
    Some(origin)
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

pub(super) fn value_as_param_string(value: &Value) -> Option<String> {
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
