//! Local `$ref` resolution, schema sample synthesis, and body extraction helpers.

use std::{collections::HashSet, fmt::Write as _, path::PathBuf};

use percent_encoding::percent_decode_str;
use serde_json::{Map, Number, Value};

use crate::{
    config::SPEC_SCHEMA_MAX_DEPTH,
    models::{KeyValue, MultipartField, MultipartValue},
};

use super::import::value_as_param_string;

pub(super) fn resolve_local_ref<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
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

pub(super) fn resolve_object_ref<'a>(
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

pub(super) fn first_examples_map_value<'a>(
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

pub(super) fn extract_media_type_value<'a>(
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

pub(super) fn extract_form_urlencoded_fields<'a>(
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

pub(super) fn extract_multipart_fields<'a>(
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

pub(super) fn extract_xml_body<'a>(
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

pub(super) fn synthesize_xml_from_schema<'a>(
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

pub(super) fn extract_text_body<'a>(
    root: &'a Value,
    media_obj: &'a Map<String, Value>,
    external_ref_count: &mut usize,
) -> String {
    extract_media_type_value(root, media_obj, external_ref_count)
        .and_then(|val| value_as_param_string(&val))
        .unwrap_or_default()
}

fn with_local_ref<'a, R>(
    root: &'a Value,
    obj: &'a Map<String, Value>,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
    recurse: impl FnOnce(&'a Value, &mut Vec<&'a str>, &mut usize) -> R,
) -> Option<R> {
    let ref_str = obj.get("$ref").and_then(Value::as_str)?;
    if !ref_str.starts_with('#') {
        *external_ref_count += 1;
        return None;
    }
    if visited.contains(&ref_str) {
        return None;
    }
    let target = resolve_local_ref(root, ref_str)?;
    visited.push(ref_str);
    let result = recurse(target, visited, external_ref_count);
    visited.pop();
    Some(result)
}

pub(super) fn extract_explicit_schema_example<'a>(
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
    with_local_ref(
        root,
        obj,
        visited,
        external_ref_count,
        |target, visited, external_ref_count| {
            extract_explicit_schema_example(root, target, depth + 1, visited, external_ref_count)
        },
    )
    .flatten()
}

pub(super) fn collect_object_schema_properties<'a>(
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

    let _ = with_local_ref(
        root,
        obj,
        visited,
        external_ref_count,
        |target, visited, external_ref_count| {
            collect_object_schema_properties_inner(
                root,
                target,
                depth + 1,
                visited,
                external_ref_count,
                properties,
                required,
            );
        },
    );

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

pub(super) fn synthesize_schema_value<'a>(
    root: &'a Value,
    schema: &'a Value,
    depth: usize,
    visited: &mut Vec<&'a str>,
    external_ref_count: &mut usize,
) -> Option<Value> {
    let obj = schema.as_object()?;
    synthesize_schema_object(root, obj, depth, visited, external_ref_count)
}

pub(super) fn synthesize_schema_object<'a>(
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

    if let Some(resolved) = with_local_ref(
        root,
        obj,
        visited,
        external_ref_count,
        |target, visited, external_ref_count| {
            synthesize_schema_value(root, target, depth + 1, visited, external_ref_count)
        },
    ) {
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
