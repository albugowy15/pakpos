//! Unified collection and API specification interchange facade.
//!
//! Coordinates format auto-detection, safe JSON/YAML parsing, preview
//! inspection, and import/export conversion across Postman Collection v2.1,
//! Swagger 2.0, OpenAPI 3.0, and OpenAPI 3.1 while remaining completely
//! independent of GPUI.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Number, Value};
use url::Url;

use crate::{
    collections::{CollectionRequest, CollectionSummary},
    config::SPEC_IMPORT_MAX_BYTES,
    openapi::{self, OpenApiExportVersion, OpenApiImportOptions, OpenApiVersion, ServerChoice},
    postman::{self, ImportedCollection},
};

/// Detected specification format of an imported collection or API spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecFormat {
    PostmanV21,
    Swagger20,
    OpenApi30,
    OpenApi31,
}

impl SpecFormat {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PostmanV21 => "Postman Collection v2.1",
            Self::Swagger20 => "Swagger 2.0",
            Self::OpenApi30 => "OpenAPI 3.0",
            Self::OpenApi31 => "OpenAPI 3.1",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::PostmanV21 => "Postman v2.1",
            Self::Swagger20 => "Swagger 2.0",
            Self::OpenApi30 => "OpenAPI 3.0",
            Self::OpenApi31 => "OpenAPI 3.1",
        }
    }

    pub const fn is_openapi_family(self) -> bool {
        matches!(self, Self::Swagger20 | Self::OpenApi30 | Self::OpenApi31)
    }
}

/// Wire text encoding used for importing or exporting a specification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextEncoding {
    #[default]
    Json,
    Yaml,
}

impl TextEncoding {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Yaml => "YAML",
        }
    }
}

/// Supported collection export formats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportFormat {
    #[default]
    PostmanV21,
    OpenApi31,
    OpenApi30,
}

impl ExportFormat {
    pub const ALL: [Self; 3] = [Self::PostmanV21, Self::OpenApi31, Self::OpenApi30];

    pub const fn label(self) -> &'static str {
        match self {
            Self::PostmanV21 => "Postman Collection v2.1",
            Self::OpenApi31 => "OpenAPI 3.1",
            Self::OpenApi30 => "OpenAPI 3.0",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::PostmanV21 => {
                "Full round-trip compatibility with Postman and Pakpos collections (JSON)."
            }
            Self::OpenApi31 => "Latest OpenAPI 3.1.0 specification (JSON Schema 2020-12).",
            Self::OpenApi30 => "Widely compatible OpenAPI 3.0.3 specification.",
        }
    }

    pub const fn supports_yaml(self) -> bool {
        matches!(self, Self::OpenApi31 | Self::OpenApi30)
    }

    pub const fn effective_encoding(self, requested: TextEncoding) -> TextEncoding {
        if self.supports_yaml() {
            requested
        } else {
            TextEncoding::Json
        }
    }

    pub const fn default_extension(self, encoding: TextEncoding) -> &'static str {
        match (self, self.effective_encoding(encoding)) {
            (Self::PostmanV21, _) => "postman_collection.json",
            (Self::OpenApi31 | Self::OpenApi30, TextEncoding::Json) => "openapi.json",
            (Self::OpenApi31 | Self::OpenApi30, TextEncoding::Yaml) => "openapi.yaml",
        }
    }
}

/// Provenance of an imported document used for relative path or server URL resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSourceContext {
    File { directory: PathBuf },
    Url(Url),
    Pasted,
}

impl ImportSourceContext {
    fn source_directory(&self) -> &Path {
        match self {
            Self::File { directory } => directory.as_path(),
            Self::Url(_) | Self::Pasted => Path::new("."),
        }
    }

    fn origin_url(&self) -> Option<&Url> {
        match self {
            Self::Url(url) => Some(url),
            Self::File { .. } | Self::Pasted => None,
        }
    }
}

/// Preview metadata shown in the Import Collection dialog before committing to SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPreview {
    pub format: SpecFormat,
    pub encoding: TextEncoding,
    pub spec_version: Option<String>,
    pub default_collection_name: String,
    pub request_count: usize,
    pub skipped_method_count: usize,
    pub servers: Vec<ServerChoice>,
    pub default_base_url: String,
    pub warnings: Vec<String>,
}

/// User-editable overrides chosen in the Import Collection dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportOptions {
    pub collection_name: Option<String>,
    pub base_url: Option<String>,
}

/// A parsed and validated specification ready for preview and conversion.
#[derive(Debug, Clone)]
pub struct ParsedSpec {
    root: Value,
    context: ImportSourceContext,
    preview: ImportPreview,
}

impl ParsedSpec {
    pub fn preview(&self) -> &ImportPreview {
        &self.preview
    }
}

/// Result of converting a specification into a Pakpos collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub collection: ImportedCollection,
    pub format: SpecFormat,
    pub warnings: Vec<String>,
}

/// Result of serializing a Pakpos collection to an interchange format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    pub content: String,
    pub format: ExportFormat,
    pub encoding: TextEncoding,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterchangeError(String);

impl InterchangeError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for InterchangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for InterchangeError {}

/// Sanitizes a collection name into a safe suggested export filename for the
/// chosen format and encoding.
pub fn suggested_export_filename(
    collection_name: &str,
    format: ExportFormat,
    encoding: TextEncoding,
) -> String {
    let trimmed = collection_name.trim();
    let base = if trimmed.is_empty() {
        "collection".to_owned()
    } else {
        trimmed.replace(['/', '\\'], "-")
    };
    let extension = format.default_extension(encoding);
    format!("{base}.{extension}")
}

/// Parses and inspects a raw JSON or YAML specification string, automatically
/// detecting Postman v2.1, Swagger 2.0, OpenAPI 3.0, or OpenAPI 3.1.
pub fn inspect_spec(
    source: &str,
    context: ImportSourceContext,
) -> Result<ParsedSpec, InterchangeError> {
    let (root, encoding) = parse_document(source)?;
    let Some(object) = root.as_object() else {
        return Err(InterchangeError::new(
            "The specification must be a JSON or YAML object at the top level.",
        ));
    };

    // 1. OpenAPI 3.0 / 3.1 or Swagger 2.0.
    if let Some((version, raw_version)) =
        openapi::detect_version(&root).map_err(|error| InterchangeError::new(error.to_string()))?
    {
        let inspection = openapi::inspect_document(&root, context.origin_url())
            .map_err(|error| InterchangeError::new(error.to_string()))?;
        let format = match version {
            OpenApiVersion::Swagger20 => SpecFormat::Swagger20,
            OpenApiVersion::V30 => SpecFormat::OpenApi30,
            OpenApiVersion::V31 => SpecFormat::OpenApi31,
        };
        let preview = ImportPreview {
            format,
            encoding,
            spec_version: Some(raw_version),
            default_collection_name: inspection.title,
            request_count: inspection.request_count,
            skipped_method_count: inspection.skipped_method_count,
            servers: inspection.servers,
            default_base_url: inspection.default_base_url,
            warnings: inspection.warnings,
        };
        return Ok(ParsedSpec {
            root,
            context,
            preview,
        });
    }

    // 2. Postman Collection v2.1.
    if looks_like_postman(object) {
        let inspection = postman::inspect_value(&root)
            .map_err(|error| InterchangeError::new(error.to_string()))?;
        let mut warnings = Vec::new();
        if inspection.skipped_method_count > 0 {
            let noun = if inspection.skipped_method_count == 1 {
                "request"
            } else {
                "requests"
            };
            warnings.push(format!(
                "Skipped {} {noun} with unsupported HTTP methods.",
                inspection.skipped_method_count
            ));
        }
        let preview = ImportPreview {
            format: SpecFormat::PostmanV21,
            encoding,
            spec_version: Some("v2.1".to_owned()),
            default_collection_name: inspection.name,
            request_count: inspection.request_count,
            skipped_method_count: inspection.skipped_method_count,
            servers: Vec::new(),
            default_base_url: String::new(),
            warnings,
        };
        return Ok(ParsedSpec {
            root,
            context,
            preview,
        });
    }

    Err(InterchangeError::new(
        "Unrecognized specification format. Supported formats: Postman Collection v2.1, OpenAPI 3.0, OpenAPI 3.1, and Swagger 2.0.",
    ))
}

/// Converts a previously inspected [`ParsedSpec`] into a Pakpos collection
/// using the user's overrides.
pub fn convert_parsed_spec(
    parsed: &ParsedSpec,
    options: &ImportOptions,
) -> Result<ImportOutcome, InterchangeError> {
    match parsed.preview.format {
        SpecFormat::PostmanV21 => {
            let collection = postman::import_value(
                &parsed.root,
                parsed.context.source_directory(),
                options.collection_name.as_deref(),
            )
            .map_err(|error| InterchangeError::new(error.to_string()))?;
            Ok(ImportOutcome {
                collection,
                format: SpecFormat::PostmanV21,
                warnings: parsed.preview.warnings.clone(),
            })
        }
        SpecFormat::Swagger20 | SpecFormat::OpenApi30 | SpecFormat::OpenApi31 => {
            let openapi_options = OpenApiImportOptions {
                collection_name: options.collection_name.clone(),
                base_url: options.base_url.clone(),
            };
            let result = openapi::import_document(
                &parsed.root,
                parsed.context.origin_url(),
                &openapi_options,
            )
            .map_err(|error| InterchangeError::new(error.to_string()))?;
            Ok(ImportOutcome {
                collection: result.collection,
                format: parsed.preview.format,
                warnings: result.warnings,
            })
        }
    }
}

/// Convenience helper that parses, auto-detects, and converts a specification
/// in one step.
pub fn import_spec(
    source: &str,
    context: ImportSourceContext,
    options: &ImportOptions,
) -> Result<ImportOutcome, InterchangeError> {
    let parsed = inspect_spec(source, context)?;
    convert_parsed_spec(&parsed, options)
}

/// Exports a Pakpos collection in the selected format and encoding.
pub fn export_collection(
    collection: &CollectionSummary,
    requests: &[CollectionRequest],
    format: ExportFormat,
    encoding: TextEncoding,
    destination_directory: &Path,
) -> Result<ExportOutcome, InterchangeError> {
    let effective_encoding = format.effective_encoding(encoding);
    match format {
        ExportFormat::PostmanV21 => {
            let content = postman::export_collection(collection, requests, destination_directory)
                .map_err(|error| InterchangeError::new(error.to_string()))?;
            Ok(ExportOutcome {
                content,
                format,
                encoding: TextEncoding::Json,
                warnings: Vec::new(),
            })
        }
        ExportFormat::OpenApi30 | ExportFormat::OpenApi31 => {
            let target = match format {
                ExportFormat::OpenApi30 => OpenApiExportVersion::V30,
                ExportFormat::OpenApi31 => OpenApiExportVersion::V31,
                ExportFormat::PostmanV21 => unreachable!(),
            };
            let exported = openapi::export_document(collection, requests, target);
            let content = match effective_encoding {
                TextEncoding::Json => {
                    serde_json::to_string_pretty(&exported.value).map_err(|error| {
                        InterchangeError::new(format!("Could not create JSON: {error}"))
                    })?
                }
                TextEncoding::Yaml => {
                    serde_saphyr::to_string(&exported.value).map_err(|error| {
                        InterchangeError::new(format!("Could not create YAML: {error}"))
                    })?
                }
            };
            Ok(ExportOutcome {
                content,
                format,
                encoding: effective_encoding,
                warnings: exported.warnings,
            })
        }
    }
}

fn looks_like_postman(root: &Map<String, Value>) -> bool {
    let has_item = root.contains_key("item");
    let has_postman_info = root
        .get("info")
        .and_then(Value::as_object)
        .is_some_and(|info| info.contains_key("schema") || info.contains_key("_postman_id"));
    has_item || has_postman_info
}

// ---------------------------------------------------------------------------
// Safe JSON / YAML document parser with scalar mapping-key coercion
// ---------------------------------------------------------------------------

/// Parses a JSON or YAML document string into an order-preserving
/// `serde_json::Value` while enforcing [`SPEC_IMPORT_MAX_BYTES`] and YAML
/// resource budgets.
pub fn parse_document(source: &str) -> Result<(Value, TextEncoding), InterchangeError> {
    if source.len() > SPEC_IMPORT_MAX_BYTES {
        return Err(InterchangeError::new(format!(
            "The specification exceeds the {} MiB import limit.",
            SPEC_IMPORT_MAX_BYTES / (1024 * 1024)
        )));
    }
    let trimmed = source.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(InterchangeError::new("The specification is empty."));
    }

    if trimmed.starts_with('{') {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => return Ok((value, TextEncoding::Json)),
            Err(json_error) => {
                // Fall back to YAML in case the user pasted YAML flow-mapping syntax
                // (e.g. unquoted keys or trailing commas); if YAML also fails, surface
                // the original JSON error which has exact line/column context.
                if let Ok(value) = parse_yaml_document(trimmed) {
                    return Ok((value, TextEncoding::Yaml));
                }
                return Err(InterchangeError::new(format!("Invalid JSON: {json_error}")));
            }
        }
    }

    let value = parse_yaml_document(trimmed)?;
    Ok((value, TextEncoding::Yaml))
}

fn parse_yaml_document(source: &str) -> Result<Value, InterchangeError> {
    let options = serde_saphyr::options! {
        emit_comments: false,
        strict_booleans: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
        budget: serde_saphyr::budget! {
            max_documents: 1,
            max_depth: 128,
            max_aliases: 1024,
            max_anchors: 1024,
            max_nodes: 250_000,
            max_total_scalar_bytes: SPEC_IMPORT_MAX_BYTES.saturating_mul(2),
            max_inclusion_depth: 0,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 100_000,
            max_replay_stack_depth: 16,
            max_alias_expansions_per_anchor: 256,
        },
    };
    serde_saphyr::from_str_with_options::<YamlJsonValue>(source, options)
        .map(|wrapped| wrapped.0)
        .map_err(|error| InterchangeError::new(format!("Invalid YAML: {error}")))
}

/// Serde wrapper that deserializes arbitrary YAML into `serde_json::Value`
/// while safely coercing scalar YAML mapping keys (such as numeric HTTP status
/// codes like `200:` or `404:` in OpenAPI specs) to JSON object string keys.
struct YamlJsonValue(Value);

impl<'de> Deserialize<'de> for YamlJsonValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(YamlJsonVisitor).map(Self)
    }
}

struct YamlJsonVisitor;

impl<'de> Visitor<'de> for YamlJsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a YAML value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_i128<E>(self, v: i128) -> Result<Self::Value, E> {
        if let Ok(narrow) = i64::try_from(v) {
            Ok(Value::Number(Number::from(narrow)))
        } else {
            Ok(Value::String(v.to_string()))
        }
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u128<E>(self, v: u128) -> Result<Self::Value, E> {
        if let Ok(narrow) = u64::try_from(v) {
            Ok(Value::Number(Number::from(narrow)))
        } else {
            Ok(Value::String(v.to_string()))
        }
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(v.to_string())))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        YamlJsonValue::deserialize(deserializer).map(|wrapped| wrapped.0)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(element) = seq.next_element::<YamlJsonValue>()? {
            items.push(element.0);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut object = Map::new();
        while let Some((key, value)) = map.next_entry::<YamlScalarKey, YamlJsonValue>()? {
            object.insert(key.0, value.0);
        }
        Ok(Value::Object(object))
    }
}

struct YamlScalarKey(String);

impl<'de> Deserialize<'de> for YamlScalarKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(YamlScalarKeyVisitor).map(Self)
    }
}

struct YamlScalarKeyVisitor;

impl<'de> Visitor<'de> for YamlScalarKeyVisitor {
    type Value = String;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a scalar YAML mapping key")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(v.to_owned())
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(v)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_i128<E>(self, v: i128) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_u128<E>(self, v: u128) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(v.to_string())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok("null".to_owned())
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok("null".to_owned())
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        YamlScalarKey::deserialize(deserializer).map(|wrapped| wrapped.0)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        Err(de::Error::custom(
            "complex sequence keys are not supported in API specifications",
        ))
    }

    fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        Err(de::Error::custom(
            "complex mapping keys are not supported in API specifications",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{
        config::POSTMAN_COLLECTION_SCHEMA,
        models::{Method, Request, RequestBody},
    };

    use super::*;

    #[test]
    fn parses_openapi_yaml_with_unquoted_integer_response_status_keys() {
        let yaml = r#"
openapi: 3.0.3
info:
  title: Status Keys API
  version: 1.0.0
servers:
  - url: https://api.example.test
paths:
  /health:
    get:
      summary: Health check
      responses:
        200:
          description: OK
        404:
          description: Not Found
"#;
        let parsed = inspect_spec(yaml, ImportSourceContext::Pasted).unwrap();
        assert_eq!(parsed.preview().format, SpecFormat::OpenApi30);
        assert_eq!(parsed.preview().encoding, TextEncoding::Yaml);
        assert_eq!(parsed.preview().default_collection_name, "Status Keys API");
        assert_eq!(parsed.preview().request_count, 1);

        let outcome = convert_parsed_spec(&parsed, &ImportOptions::default()).unwrap();
        assert_eq!(outcome.collection.requests[0].summary.name, "Health check");
        assert_eq!(
            outcome.collection.requests[0].request.url,
            "https://api.example.test/health"
        );
    }

    #[test]
    fn preserves_yaml_12_strict_booleans_like_no_and_on() {
        let yaml = r#"
openapi: 3.1.0
info:
  title: Country API
  version: 1.0.0
servers:
  - url: https://api.example.test
paths:
  /countries:
    post:
      summary: Add country
      requestBody:
        content:
          application/json:
            example:
              code: NO
              state: on
              active: true
"#;
        let outcome =
            import_spec(yaml, ImportSourceContext::Pasted, &ImportOptions::default()).unwrap();
        let RequestBody::Json(body) = &outcome.collection.requests[0].request.body else {
            panic!("expected JSON body");
        };
        let value: Value = serde_json::from_str(body).unwrap();
        assert_eq!(value["code"], Value::String("NO".to_owned()));
        assert_eq!(value["state"], Value::String("on".to_owned()));
        assert_eq!(value["active"], Value::Bool(true));
    }

    #[test]
    fn auto_detects_postman_and_supports_name_override() {
        let source = format!(
            r#"{{
                "info": {{ "name": "Original", "schema": "{POSTMAN_COLLECTION_SCHEMA}" }},
                "item": [
                    {{ "name": "Ping", "request": {{ "method": "GET", "url": "https://example.com/ping" }} }}
                ]
            }}"#
        );
        let parsed = inspect_spec(&source, ImportSourceContext::Pasted).unwrap();
        assert_eq!(parsed.preview().format, SpecFormat::PostmanV21);
        assert_eq!(parsed.preview().encoding, TextEncoding::Json);
        assert_eq!(parsed.preview().request_count, 1);

        let outcome = convert_parsed_spec(
            &parsed,
            &ImportOptions {
                collection_name: Some("Renamed Collection".to_owned()),
                base_url: None,
            },
        )
        .unwrap();
        assert_eq!(outcome.collection.summary.name, "Renamed Collection");
    }

    #[test]
    fn exports_openapi_yaml_and_round_trips_back_cleanly() {
        let collection = CollectionSummary::new("YAML Export API");
        let requests = vec![CollectionRequest::new(
            collection.id,
            "Create Item",
            0,
            Arc::new(Request {
                method: Method::POST,
                url: "https://items.example.test/v1/items".to_owned(),
                params: Vec::new(),
                headers: Vec::new(),
                body: RequestBody::Json(r#"{"title":"Book","count":3}"#.to_owned()),
            }),
        )];

        let exported = export_collection(
            &collection,
            &requests,
            ExportFormat::OpenApi31,
            TextEncoding::Yaml,
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(exported.encoding, TextEncoding::Yaml);
        assert!(
            exported.content.contains("openapi: 3.1.0")
                || exported.content.contains("openapi: \"3.1.0\"")
                || exported.content.contains("openapi: '3.1.0'")
        );

        let reimported = import_spec(
            &exported.content,
            ImportSourceContext::Pasted,
            &ImportOptions::default(),
        )
        .unwrap();
        assert_eq!(reimported.format, SpecFormat::OpenApi31);
        assert_eq!(reimported.collection.summary.name, "YAML Export API");
        assert_eq!(reimported.collection.requests.len(), 1);
        assert_eq!(
            reimported.collection.requests[0].request.url,
            "https://items.example.test/v1/items"
        );
    }

    #[test]
    fn suggested_export_filenames_handle_all_formats_and_separators() {
        assert_eq!(
            suggested_export_filename("Team/API\\v2", ExportFormat::PostmanV21, TextEncoding::Yaml),
            "Team-API-v2.postman_collection.json"
        );
        assert_eq!(
            suggested_export_filename("Team/API", ExportFormat::OpenApi31, TextEncoding::Json),
            "Team-API.openapi.json"
        );
        assert_eq!(
            suggested_export_filename("Team/API", ExportFormat::OpenApi30, TextEncoding::Yaml),
            "Team-API.openapi.yaml"
        );
    }

    #[test]
    fn rejects_oversized_and_unrecognized_documents() {
        let oversized = "a".repeat(SPEC_IMPORT_MAX_BYTES + 1);
        assert!(inspect_spec(&oversized, ImportSourceContext::Pasted).is_err());

        let unknown = r#"{"hello": "world"}"#;
        let err = inspect_spec(unknown, ImportSourceContext::Pasted)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Unrecognized specification format"));
    }
}
