//! Safe conversion between Pakpos requests and a supported cURL command subset.
//!
//! Export emits shell-quoted text suitable for copying to a terminal. Import uses
//! `shell_words` only as a lexer: it never invokes a shell or executes pasted
//! input. Options are accepted only when their behavior maps faithfully to the
//! native [`Request`] model; unsafe or unrepresentable options produce an error,
//! while harmless presentation differences may produce warnings.
//!
//! Keep this module a pure converter. Clipboard access belongs to the UI, file
//! access belongs to request validation/runtime work, and HTTP behavior belongs
//! to the network adapter.

use std::borrow::{Borrow, Cow};

use thiserror::Error;

use crate::{
    models::{
        KeyValue, Method, MultipartField, MultipartFileCheck, MultipartValue, Request, RequestBody,
        ValidationError, parse_supported_method, split_url_and_query_params,
    },
    variables::{CollectionVariable, SecretResolutionMode, resolve_request_cloned},
};

/// Result of parsing a cURL command into a native [`Request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlImport {
    /// Parsed Pakpos request.
    pub request: Request,
    /// Non-fatal warnings describing harmless presentation differences or ignored flags.
    pub warnings: Vec<String>,
}

/// Errors produced when importing from or exporting to cURL syntax.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CurlError {
    /// The request failed Pakpos send-time or structural validation.
    #[error("{0}")]
    Validation(#[from] ValidationError),
    /// The cURL command could not be parsed or uses unsupported options.
    #[error("{0}")]
    InvalidCommand(String),
}

impl CurlError {
    fn new(message: impl Into<String>) -> Self {
        Self::InvalidCommand(message.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FormFieldMode {
    Parsed,
    Literal,
}

/// Resolves enabled collection variables (including secrets) across `request`
/// and converts the resulting request into a shell-quoted `curl` command string.
///
/// # Errors
///
/// Returns [`CurlError`] if the resolved request fails send-time validation or URL resolution.
pub fn to_command_with_variables(
    request: &Request,
    variables: &[CollectionVariable],
) -> Result<String, CurlError> {
    let resolved = resolve_request_cloned(request, variables, SecretResolutionMode::Expand);
    to_command(resolved.as_ref())
}

/// Converts a Pakpos [`Request`] into a shell-quoted `curl` command string.
///
/// # Errors
///
/// Returns [`CurlError`] if `request` fails send-time validation or URL resolution.
///
/// # Examples
///
/// ```
/// use pakpos::{curl::to_command, models::Request};
///
/// let request = Request {
///     url: "https://api.example.com/health".to_owned(),
///     ..Request::default()
/// };
/// let command = to_command(&request).unwrap();
/// assert!(command.contains("https://api.example.com/health"));
/// ```
pub fn to_command(request: impl Borrow<Request>) -> Result<String, CurlError> {
    let request = request.borrow();
    request.check(MultipartFileCheck::VerifyOnDisk)?;
    let resolved_url = request.resolved_url()?;
    let mut command = format!("curl --request {} --url ", request.method);
    shell_quote_into(&mut command, resolved_url.as_ref());

    for header in request
        .headers
        .iter()
        .filter(|header| header.enabled && !header.is_blank_header())
    {
        command.push_str(" --header ");
        let value = if header.value.is_empty() {
            format!("{};", header.name)
        } else {
            format!("{}: {}", header.name, header.value)
        };
        shell_quote_into(&mut command, &value);
    }

    let has_content_type = request.headers.iter().any(|header| {
        header.enabled
            && !header.is_blank_header()
            && header.name.eq_ignore_ascii_case("content-type")
    });
    if !has_content_type && let Some(content_type) = request.body.mode().default_content_type() {
        command.push_str(" --header ");
        shell_quote_into(&mut command, &format!("Content-Type: {content_type}"));
    }

    match &request.body {
        RequestBody::None => {}
        RequestBody::Json(body) | RequestBody::Xml(body) | RequestBody::Text(body) => {
            command.push_str(" --data-raw ");
            shell_quote_into(&mut command, body);
        }
        RequestBody::FormUrlEncoded(fields) => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for field in fields
                .iter()
                .filter(|field| field.enabled && !field.is_blank_field())
            {
                serializer.append_pair(&field.name, &field.value);
            }
            command.push_str(" --data-raw ");
            shell_quote_into(&mut command, &serializer.finish());
        }
        RequestBody::Multipart(fields) => {
            for field in fields
                .iter()
                .filter(|field| field.enabled && !field.name.trim().is_empty())
            {
                match &field.value {
                    MultipartValue::Text(value) => {
                        command.push_str(" --form-string ");
                        shell_quote_into(&mut command, &format!("{}={value}", field.name));
                    }
                    MultipartValue::File(path) => {
                        command.push_str(" --form ");
                        shell_quote_into(
                            &mut command,
                            &format!(
                                "{}=@{}",
                                field.name,
                                quote_form_file_path(&path.to_string_lossy())
                            ),
                        );
                    }
                }
            }
        }
    }
    Ok(command)
}

#[derive(Default)]
struct ParsedCurlArgs<'a> {
    method: Option<Method>,
    url: Option<String>,
    headers: Vec<KeyValue>,
    data_parts: Vec<&'a str>,
    multipart_fields: Vec<MultipartField>,
    json_option: bool,
    warnings: Vec<String>,
}

/// Parses a `curl` command string into a Pakpos [`Request`] without invoking a shell.
///
/// # Errors
///
/// Returns [`CurlError`] if shell quoting is invalid, the input does not start
/// with `curl`, an unsupported/unsafe flag (such as `--insecure`) is present,
/// data and multipart options are mixed, or the resulting request fails validation.
///
/// # Examples
///
/// ```
/// use pakpos::{curl::from_command, models::Method};
///
/// let imported = from_command("curl -X POST https://api.example.com/items -d '{\"ok\":true}'").unwrap();
/// assert_eq!(imported.request.method, Method::POST);
/// assert_eq!(imported.request.url, "https://api.example.com/items");
/// ```
pub fn from_command(command: &str) -> Result<CurlImport, CurlError> {
    let normalized = remove_line_continuations(command);
    // Tokenization reproduces shell quoting rules without giving pasted text an
    // opportunity to execute substitutions, redirects, or arbitrary programs.
    let mut arguments = shell_words::split(&normalized).map_err(|error| {
        CurlError::new(format!("The cURL command has invalid quoting: {error}."))
    })?;
    if arguments.first().is_some_and(|argument| argument == "$") {
        arguments.remove(0);
    }
    let Some(program) = arguments.first() else {
        return Err(CurlError::new("Paste a cURL command."));
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    if !matches!(program, "curl" | "curl.exe") {
        return Err(CurlError::new("The pasted text must start with curl."));
    }

    let mut parsed = parse_curl_arguments(&arguments[1..])?;
    let raw_url = parsed
        .url
        .ok_or_else(|| CurlError::new("The cURL command does not contain a URL."))?;
    let (url, params) = split_url_and_query_params(&raw_url);
    if !parsed.data_parts.is_empty() && !parsed.multipart_fields.is_empty() {
        return Err(CurlError::new(
            "Pakpos cannot import a cURL command that mixes data and multipart form options.",
        ));
    }
    if parsed.json_option {
        add_header_if_missing(&mut parsed.headers, "Content-Type", "application/json");
        add_header_if_missing(&mut parsed.headers, "Accept", "application/json");
    }

    let body = build_curl_body(
        &parsed.data_parts,
        parsed.multipart_fields,
        &parsed.headers,
        parsed.json_option,
    )?;
    let inferred_method = if matches!(body, RequestBody::None) {
        Method::GET
    } else {
        Method::POST
    };
    let request = Request {
        method: parsed.method.unwrap_or(inferred_method),
        url,
        params,
        headers: parsed.headers,
        body,
    };
    // Imported file references may no longer exist on this machine. Preserve
    // them for user reselection and defer filesystem validation until sending.
    request.check(MultipartFileCheck::SkipDiskCheck)?;

    Ok(CurlImport {
        request,
        warnings: parsed.warnings,
    })
}

fn parse_curl_arguments(arguments: &[String]) -> Result<ParsedCurlArgs<'_>, CurlError> {
    let mut parsed = ParsedCurlArgs::default();
    let mut index = 0;
    let mut options_ended = false;

    while index < arguments.len() {
        let argument = &arguments[index];
        if options_ended {
            set_url(&mut parsed.url, argument)?;
            index += 1;
            continue;
        }
        if argument == "--" {
            options_ended = true;
            index += 1;
            continue;
        }

        if argument.starts_with("--")
            && let Some((option, value)) = argument.split_once('=')
        {
            apply_long_option_value(option, value, &mut parsed)?;
            index += 1;
            continue;
        }

        apply_curl_argument(arguments, &mut index, &mut parsed)?;
        index += 1;
    }

    Ok(parsed)
}

fn apply_long_option_value<'a>(
    option: &str,
    value: &'a str,
    parsed: &mut ParsedCurlArgs<'a>,
) -> Result<(), CurlError> {
    match option {
        "--request" => parsed.method = Some(parse_method(value)?),
        "--url" => set_url(&mut parsed.url, value)?,
        "--header" => parsed.headers.push(parse_header(value)?),
        "--user-agent" => parsed.headers.push(KeyValue::enabled("User-Agent", value)),
        "--data" | "--data-ascii" | "--data-raw" | "--data-binary" => {
            parsed.data_parts.push(parse_inline_data(value, option)?);
        }
        "--form" => parsed
            .multipart_fields
            .push(parse_form(value, FormFieldMode::Parsed)?),
        "--form-string" => parsed
            .multipart_fields
            .push(parse_form(value, FormFieldMode::Literal)?),
        "--json" => {
            parsed.json_option = true;
            parsed.data_parts.push(parse_inline_data(value, option)?);
        }
        _ => handle_long_flag(option, &mut parsed.warnings)?,
    }
    Ok(())
}

fn apply_curl_argument<'a>(
    arguments: &'a [String],
    index: &mut usize,
    parsed: &mut ParsedCurlArgs<'a>,
) -> Result<(), CurlError> {
    let argument = &arguments[*index];
    match argument.as_str() {
        "-X" | "--request" => {
            let value = next_value(arguments, index, argument)?;
            parsed.method = Some(parse_method(value)?);
        }
        "--url" => {
            let value = next_value(arguments, index, argument)?;
            set_url(&mut parsed.url, value)?;
        }
        "-H" | "--header" => {
            let value = next_value(arguments, index, argument)?;
            parsed.headers.push(parse_header(value)?);
        }
        "-A" | "--user-agent" => {
            let value = next_value(arguments, index, argument)?;
            parsed.headers.push(KeyValue::enabled("User-Agent", value));
        }
        "-d" | "--data" | "--data-ascii" | "--data-raw" | "--data-binary" => {
            let value = next_value(arguments, index, argument)?;
            parsed.data_parts.push(parse_inline_data(value, argument)?);
        }
        "--json" => {
            let value = next_value(arguments, index, argument)?;
            parsed.json_option = true;
            parsed.data_parts.push(parse_inline_data(value, argument)?);
        }
        "-I" | "--head" => parsed.method = Some(Method::HEAD),
        "-L" | "--location" => parsed.warnings.push(
            "Ignored --location; Pakpos displays redirect responses without following them."
                .to_owned(),
        ),
        "-s" | "--silent" | "-S" | "--show-error" | "--compressed" | "--globoff" | "--include"
        | "--fail" | "--fail-with-body" | "-v" | "--verbose" => {}
        "-k" | "--insecure" => {
            return Err(CurlError::new(
                "Pakpos always verifies HTTPS certificates. Remove --insecure before pasting.",
            ));
        }
        "-F" | "--form" => {
            let value = next_value(arguments, index, argument)?;
            parsed
                .multipart_fields
                .push(parse_form(value, FormFieldMode::Parsed)?);
        }
        "--form-string" => {
            let value = next_value(arguments, index, argument)?;
            parsed
                .multipart_fields
                .push(parse_form(value, FormFieldMode::Literal)?);
        }
        "--data-urlencode" | "-G" | "--get" | "-u" | "--user" | "-b" | "--cookie" | "-e"
        | "--referer" | "-K" | "--config" | "--connect-timeout" | "-m" | "--max-time"
        | "--proxy" | "-x" | "--cert" | "--key" => {
            return Err(unsupported_option(argument));
        }
        value if value.starts_with("-X") && value.len() > 2 => {
            parsed.method = Some(parse_method(&value[2..])?);
        }
        value if value.starts_with("-H") && value.len() > 2 => {
            parsed.headers.push(parse_header(&value[2..])?);
        }
        value if value.starts_with("-A") && value.len() > 2 => {
            parsed
                .headers
                .push(KeyValue::enabled("User-Agent", &value[2..]));
        }
        value if value.starts_with("-d") && value.len() > 2 => {
            parsed
                .data_parts
                .push(parse_inline_data(&value[2..], "-d")?);
        }
        value if value.starts_with("-F") && value.len() > 2 => {
            parsed
                .multipart_fields
                .push(parse_form(&value[2..], FormFieldMode::Parsed)?);
        }
        value if value.starts_with('-') => return Err(unsupported_option(value)),
        value => set_url(&mut parsed.url, value)?,
    }
    Ok(())
}

fn build_curl_body(
    data_parts: &[&str],
    multipart_fields: Vec<MultipartField>,
    headers: &[KeyValue],
    json_option: bool,
) -> Result<RequestBody, CurlError> {
    if !multipart_fields.is_empty() {
        return Ok(RequestBody::Multipart(multipart_fields));
    }
    if data_parts.is_empty() {
        return Ok(RequestBody::None);
    }

    let text = data_parts.join("&");
    let content_type = headers
        .iter()
        .find(|header| header.enabled && header.name.eq_ignore_ascii_case("content-type"))
        .map(|header| header.value.split(';').next().unwrap_or_default().trim());
    let explicit_json = json_option || content_type.is_some_and(is_json_media_type);
    if explicit_json {
        crate::models::validate_json(&text).map_err(|error| {
            CurlError::new(format!(
                "The JSON body is invalid at line {}, column {}: {error}",
                error.line(),
                error.column()
            ))
        })?;
        Ok(RequestBody::Json(text))
    } else if content_type.is_none() && crate::models::validate_json(&text).is_ok() {
        Ok(RequestBody::Json(text))
    } else if content_type.is_some_and(is_xml_media_type) {
        Ok(RequestBody::Xml(text))
    } else if content_type.is_some_and(|value| value.eq_ignore_ascii_case("text/plain")) {
        Ok(RequestBody::Text(text))
    } else if content_type
        .is_none_or(|value| value.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
    {
        Ok(RequestBody::FormUrlEncoded(
            url::form_urlencoded::parse(text.as_bytes())
                .map(|(name, value)| KeyValue::enabled(name, value))
                .collect(),
        ))
    } else {
        Ok(RequestBody::Text(text))
    }
}

fn is_json_media_type(value: &str) -> bool {
    value.eq_ignore_ascii_case("application/json")
        || value
            .get(value.len().saturating_sub(5)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("+json"))
}

fn is_xml_media_type(value: &str) -> bool {
    value.eq_ignore_ascii_case("application/xml")
        || value.eq_ignore_ascii_case("text/xml")
        || value
            .get(value.len().saturating_sub(4)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("+xml"))
}

fn next_value<'a>(
    arguments: &'a [String],
    index: &mut usize,
    option: &str,
) -> Result<&'a str, CurlError> {
    *index += 1;
    arguments
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| CurlError::new(format!("The {option} option needs a value.")))
}

fn parse_method(value: &str) -> Result<Method, CurlError> {
    parse_supported_method(&value.to_ascii_uppercase())
        .map_err(|_| CurlError::new(format!("Pakpos does not support the {value} method.")))
}

fn parse_header(value: &str) -> Result<KeyValue, CurlError> {
    if value.starts_with('@') {
        return Err(CurlError::new(
            "Header files are not supported. Paste the header values directly.",
        ));
    }
    if let Some((name, header_value)) = value.split_once(':') {
        if header_value.is_empty() {
            return Err(CurlError::new(format!(
                "The cURL header ‘{name}:’ suppresses an automatic header, which Pakpos cannot import safely. Use ‘{name};’ to send an empty value."
            )));
        }
        return Ok(KeyValue::enabled(name.trim(), header_value.trim_start()));
    }
    if let Some(name) = value.strip_suffix(';') {
        return Ok(KeyValue::enabled(name.trim(), ""));
    }
    Err(CurlError::new(format!(
        "The cURL header ‘{value}’ must contain a colon."
    )))
}

fn parse_inline_data<'a>(value: &'a str, option: &str) -> Result<&'a str, CurlError> {
    if value.starts_with('@') {
        return Err(CurlError::new(format!(
            "File-backed data in {option} is not supported. Paste the request body directly."
        )));
    }
    Ok(value)
}

fn parse_form(value: &str, mode: FormFieldMode) -> Result<MultipartField, CurlError> {
    let (name, value) = value
        .split_once('=')
        .ok_or_else(|| CurlError::new("A multipart cURL field must use the form name=value."))?;
    if name.is_empty() {
        return Err(CurlError::new("A multipart cURL field needs a name."));
    }
    if mode == FormFieldMode::Literal {
        return Ok(MultipartField::text(name, value));
    }
    if value.starts_with('<') {
        return Err(CurlError::new(
            "Multipart fields that read file contents as text are not supported. Use a text value or @file upload.",
        ));
    }
    if let Some(path) = value.strip_prefix('@') {
        if path.is_empty() {
            return Err(CurlError::new("A multipart file field needs a path."));
        }
        return Ok(MultipartField::file(name, parse_form_file_path(path)?));
    }
    if value.contains(';') {
        return Err(CurlError::new(
            "Multipart form modifiers are not supported. Use --form-string for literal text.",
        ));
    }
    Ok(MultipartField::text(name, value))
}

fn quote_form_file_path(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for character in path.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

fn parse_form_file_path(value: &str) -> Result<String, CurlError> {
    if !value.starts_with('"') {
        if value.contains(';') {
            return Err(CurlError::new(
                "Multipart file modifiers are not supported. Select the file directly in Pakpos.",
            ));
        }
        return Ok(value.to_owned());
    }

    let mut path = String::new();
    let mut characters = value[1..].chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => {
                if characters.next().is_some() {
                    return Err(CurlError::new(
                        "Multipart file modifiers are not supported. Select the file directly in Pakpos.",
                    ));
                }
                if path.is_empty() {
                    return Err(CurlError::new("A multipart file field needs a path."));
                }
                return Ok(path);
            }
            '\\' => match characters.next() {
                Some(next @ ('"' | '\\')) => path.push(next),
                Some(next) => {
                    path.push('\\');
                    path.push(next);
                }
                None => {
                    return Err(CurlError::new(
                        "The quoted multipart file path ends with an incomplete escape.",
                    ));
                }
            },
            _ => path.push(character),
        }
    }

    Err(CurlError::new(
        "The multipart file path has an unclosed quote.",
    ))
}

fn set_url(url: &mut Option<String>, value: &str) -> Result<(), CurlError> {
    if url.is_some() {
        return Err(CurlError::new(
            "Pakpos can import one URL from a cURL command at a time.",
        ));
    }
    *url = Some(value.to_owned());
    Ok(())
}

fn add_header_if_missing(headers: &mut Vec<KeyValue>, name: &str, value: &str) {
    if !headers
        .iter()
        .any(|header| header.name.eq_ignore_ascii_case(name))
    {
        headers.push(KeyValue::enabled(name, value));
    }
}

fn handle_long_flag(option: &str, warnings: &mut Vec<String>) -> Result<(), CurlError> {
    match option {
        "--location" => {
            warnings.push(
                "Ignored --location; Pakpos displays redirect responses without following them."
                    .to_owned(),
            );
            Ok(())
        }
        "--silent" | "--show-error" | "--compressed" | "--globoff" | "--include" | "--fail"
        | "--fail-with-body" | "--verbose" => Ok(()),
        "--insecure" => Err(CurlError::new(
            "Pakpos always verifies HTTPS certificates. Remove --insecure before pasting.",
        )),
        other => Err(unsupported_option(other)),
    }
}

fn unsupported_option(option: &str) -> CurlError {
    CurlError::new(format!(
        "The cURL option ‘{option}’ is not supported for import. Remove it or enter its effect manually."
    ))
}

fn remove_line_continuations(command: &str) -> Cow<'_, str> {
    if !command.contains("\\\n") {
        return Cow::Borrowed(command);
    }
    let mut normalized = String::with_capacity(command.len());
    let mut characters = command.chars().peekable();
    let mut in_single_quotes = false;
    while let Some(character) = characters.next() {
        if character == '\'' {
            in_single_quotes = !in_single_quotes;
            normalized.push(character);
        } else if character == '\\'
            && !in_single_quotes
            && characters.peek().is_some_and(|next| *next == '\n')
        {
            characters.next();
        } else {
            normalized.push(character);
        }
    }
    Cow::Owned(normalized)
}

fn shell_quote_into(output: &mut String, value: &str) {
    output.reserve(value.len() + 2 + value.bytes().filter(|byte| *byte == b'\'').count() * 4);
    output.push('\'');
    let mut parts = value.split('\'');
    if let Some(first) = parts.next() {
        output.push_str(first);
    }
    for part in parts {
        output.push_str("'\"'\"'");
        output.push_str(part);
    }
    output.push('\'');
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn explicit_methods_keep_supported_values_and_case_normalization() {
        assert_eq!(parse_method("post").unwrap(), Method::POST);
        for value in ["OPTIONS", "CONNECT", "TRACE", "PROPFIND", "GET\n"] {
            assert!(parse_method(value).is_err());
        }
    }

    #[test]
    fn imports_postman_style_json_command() {
        let imported = from_command(
            r#"curl --location 'https://example.com/items?b=2&a=1' --header 'Authorization: Bearer secret' --header 'X-Tag: one' --header 'X-Tag: two' --data-raw '{"name":"Pakpos"}'"#,
        )
        .unwrap();

        assert_eq!(imported.request.method, Method::POST);
        assert_eq!(imported.request.url, "https://example.com/items");
        assert_eq!(
            imported.request.params,
            vec![KeyValue::enabled("b", "2"), KeyValue::enabled("a", "1")]
        );
        assert_eq!(imported.request.headers.len(), 3);
        assert_eq!(
            imported.request.body,
            RequestBody::Json(r#"{"name":"Pakpos"}"#.to_owned())
        );
        assert_eq!(imported.warnings.len(), 1);
    }

    #[test]
    fn supports_attached_short_options_and_prompt_prefix() {
        let imported = from_command(
            "$ curl -XPATCH -H'Content-Type: application/json' -d'42' https://example.com",
        )
        .unwrap();
        assert_eq!(imported.request.method, Method::PATCH);
        assert_eq!(imported.request.body, RequestBody::Json("42".to_owned()));
    }

    #[test]
    fn imports_multiline_command_and_inline_binary_json() {
        let imported = from_command(
            r#"curl --request POST \
             --url 'https://example.com/items' \
             --data-binary '{"ok":true}'"#,
        )
        .unwrap();
        assert_eq!(imported.request.method, Method::POST);
        assert_eq!(
            imported.request.body,
            RequestBody::Json("{\"ok\":true}".to_owned())
        );
    }

    #[test]
    fn round_trips_quotes_newlines_params_and_duplicate_headers() {
        let request = Request {
            method: Method::PUT,
            url: "https://example.com/people".to_owned(),
            params: vec![
                KeyValue::enabled("name", "O'Reilly"),
                KeyValue {
                    enabled: false,
                    name: "hidden".to_owned(),
                    value: "skip".to_owned(),
                },
                KeyValue::enabled("tag", "two words"),
            ],
            headers: vec![
                KeyValue::enabled("X-Tag", "one"),
                KeyValue::enabled("X-Tag", "two"),
                KeyValue {
                    enabled: false,
                    name: "X-Skip".to_owned(),
                    value: "hidden".to_owned(),
                },
            ],
            body: RequestBody::Json("{\n  \"name\": \"O'Reilly\"\n}".to_owned()),
        };
        let command = to_command(request.clone()).unwrap();
        assert!(command.contains("name=O%27Reilly&tag=two+words"));
        assert!(!command.contains("hidden=skip"));
        let imported = from_command(&command).unwrap();

        assert_eq!(imported.request.method, request.method);
        assert_eq!(imported.request.url, request.url);
        assert_eq!(
            imported.request.params,
            vec![
                KeyValue::enabled("name", "O'Reilly"),
                KeyValue::enabled("tag", "two words"),
            ]
        );
        assert_eq!(&imported.request.headers[..2], &request.headers[..2]);
        assert_eq!(
            imported.request.headers[2],
            KeyValue::enabled("Content-Type", "application/json")
        );
        assert_eq!(imported.request.body, request.body);
    }

    #[test]
    fn imports_curl_query_params_and_preserves_fragment_in_url() {
        let imported =
            from_command("curl 'https://example.com/docs?tag=one&tag=two%20words&flag=#intro'")
                .unwrap();
        assert_eq!(imported.request.url, "https://example.com/docs#intro");
        assert_eq!(
            imported.request.params,
            vec![
                KeyValue::enabled("tag", "one"),
                KeyValue::enabled("tag", "two words"),
                KeyValue::enabled("flag", ""),
            ]
        );
    }

    #[test]
    fn json_option_adds_curl_default_headers() {
        let imported = from_command("curl --json '{}' https://example.com").unwrap();
        assert_eq!(imported.request.method, Method::POST);
        assert_eq!(imported.request.headers.len(), 2);
        assert_eq!(imported.request.headers[0].name, "Content-Type");
        assert_eq!(imported.request.headers[1].name, "Accept");
    }

    #[test]
    fn rejects_insecure_and_file_backed_data() {
        assert!(from_command("curl -k https://example.com").is_err());
        assert!(from_command("curl -d @body.json https://example.com").is_err());
    }

    #[test]
    fn exports_curl_command_with_resolved_collection_variables() {
        let vars = vec![
            CollectionVariable::enabled("host", "api.example.test"),
            CollectionVariable::secret("token", "s3cr3t"),
            CollectionVariable::enabled("tag", "alpha"),
            CollectionVariable::enabled("count", "7"),
        ];
        let request = Request {
            method: Method::POST,
            url: "https://{{host}}/items".to_owned(),
            params: vec![KeyValue::enabled("tag", "{{tag}}")],
            headers: vec![KeyValue::enabled("Authorization", "Bearer {{token}}")],
            body: RequestBody::Json(r#"{"count":{{count}}}"#.to_owned()),
        };
        let command = to_command_with_variables(&request, &vars).unwrap();
        assert!(command.contains("https://api.example.test/items?tag=alpha"));
        assert!(command.contains("Authorization: Bearer s3cr3t"));
        assert!(command.contains(r#"{"count":7}"#));
    }

    #[test]
    fn imports_form_and_plain_text_bodies() {
        let form = from_command("curl -d 'name=Pakpos&tag=one+two' https://example.com").unwrap();
        assert_eq!(
            form.request.body,
            RequestBody::FormUrlEncoded(vec![
                KeyValue::enabled("name", "Pakpos"),
                KeyValue::enabled("tag", "one two"),
            ])
        );

        let text =
            from_command("curl -H 'Content-Type: text/plain' -d 'first line' https://example.com")
                .unwrap();
        assert_eq!(
            text.request.body,
            RequestBody::Text("first line".to_owned())
        );

        let xml = from_command(
            "curl -H 'Content-Type: application/soap+xml' -d '<message>hello</message>' https://example.com",
        )
        .unwrap();
        assert_eq!(
            xml.request.body,
            RequestBody::Xml("<message>hello</message>".to_owned())
        );
    }

    #[test]
    fn exports_default_content_types_for_textual_bodies() {
        for (body, expected_content_type) in [
            (
                RequestBody::FormUrlEncoded(vec![KeyValue::enabled("name", "Pakpos")]),
                "application/x-www-form-urlencoded",
            ),
            (RequestBody::Text("hello".to_owned()), "text/plain"),
            (
                RequestBody::Xml("<message>hello</message>".to_owned()),
                "application/xml",
            ),
        ] {
            let command = to_command(Request {
                method: Method::POST,
                url: "https://example.com".to_owned(),
                body,
                ..Request::default()
            })
            .unwrap();
            assert!(command.contains(&format!("Content-Type: {expected_content_type}")));
        }
    }

    #[test]
    fn exports_empty_header_with_curl_empty_value_syntax() {
        let request = Request {
            method: Method::GET,
            url: "https://example.com".to_owned(),
            params: Vec::new(),
            headers: vec![KeyValue::enabled("X-Empty", "")],
            body: RequestBody::None,
        };
        let command = to_command(request).unwrap();
        assert!(command.contains("--header 'X-Empty;'"));
        let imported = from_command(&command).unwrap();
        assert_eq!(imported.request.headers[0].value, "");
    }

    #[test]
    fn round_trips_multipart_text_and_file_fields() {
        let file_path = std::env::current_dir().unwrap().join("Cargo.toml");
        let request = Request {
            method: Method::PATCH,
            url: "https://example.com/upload".to_owned(),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::Multipart(vec![
                MultipartField::text("tag", "one"),
                MultipartField::text("tag", "@literal"),
                MultipartField::file("asset", &file_path),
            ]),
        };

        let command = to_command(request.clone()).unwrap();
        assert!(command.contains("--form-string 'tag=@literal'"));
        let imported = from_command(&command).unwrap();
        assert_eq!(imported.request, request);
    }

    #[test]
    fn imports_unavailable_multipart_file_for_reselection() {
        let unavailable = "/missing/pakpos-import-review-file.bin";
        let imported = from_command(&format!(
            "curl --form 'asset=@{unavailable}' https://example.com/upload"
        ))
        .unwrap();

        assert_eq!(
            imported.request.body,
            RequestBody::Multipart(vec![MultipartField::file("asset", unavailable)])
        );
        assert_matches!(
            imported.request.validated().unwrap_err(),
            crate::models::ValidationError::UnreadableMultipartFile { row: 1, .. }
        );
    }

    #[test]
    fn round_trips_semicolon_in_multipart_file_path() {
        let file_path =
            std::env::temp_dir().join(format!("pakpos-curl;review-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&file_path, b"review fixture").unwrap();
        let request = Request {
            method: Method::POST,
            url: "https://example.com/upload".to_owned(),
            params: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::Multipart(vec![MultipartField::file("asset", &file_path)]),
        };

        let command = to_command(request.clone()).unwrap();
        assert!(command.contains("=@\""));
        assert!(command.contains(';'));
        let imported = from_command(&command).unwrap();
        assert_eq!(imported.request, request);
        std::fs::remove_file(file_path).unwrap();
    }

    #[test]
    fn rejects_multipart_modifiers_and_mixed_body_modes() {
        assert!(
            from_command("curl -F 'asset=@Cargo.toml;type=text/plain' https://example.com")
                .is_err()
        );
        assert!(from_command("curl -d '{}' -F 'name=value' https://example.com").is_err());
    }

    #[test]
    fn imports_user_agent_flags_and_headers_into_request_headers() {
        for (command, expected_name) in [
            ("curl -A 'CustomBot' https://example.com", "User-Agent"),
            ("curl -ACustomBot https://example.com", "User-Agent"),
            (
                "curl --user-agent 'CustomBot' https://example.com",
                "User-Agent",
            ),
            (
                "curl --user-agent=CustomBot https://example.com",
                "User-Agent",
            ),
            (
                "curl -H 'User-Agent: CustomBot' https://example.com",
                "User-Agent",
            ),
            (
                "curl --header='user-agent: CustomBot' https://example.com",
                "user-agent",
            ),
            (
                "curl -H'User-Agent: CustomBot' https://example.com",
                "User-Agent",
            ),
        ] {
            let imported = from_command(command).unwrap();
            assert_eq!(
                imported.request.headers,
                vec![KeyValue::enabled(expected_name, "CustomBot")],
                "expected User-Agent header to be imported for `{command}`"
            );
            assert_eq!(
                imported.warnings,
                Vec::<String>::new(),
                "expected no warnings for `{command}`"
            );
        }

        let imported = from_command(
            "curl -H 'User-Agent: Mozilla/5.0' -H 'Accept: application/json' -H 'Accept-Encoding: gzip, deflate' https://example.com",
        )
        .unwrap();
        assert_eq!(
            imported.request.headers,
            vec![
                KeyValue::enabled("User-Agent", "Mozilla/5.0"),
                KeyValue::enabled("Accept", "application/json"),
                KeyValue::enabled("Accept-Encoding", "gzip, deflate"),
            ]
        );
        assert_eq!(imported.warnings, Vec::<String>::new());
    }

    #[test]
    fn imports_content_type_header_for_multipart_curl() {
        let imported = from_command(
            "curl -H 'Content-Type: multipart/form-data; boundary=---' -H 'Accept: application/json' -H 'User-Agent: CustomBot' -F 'name=Pakpos' https://example.com/upload",
        )
        .unwrap();

        assert_eq!(
            imported.request.headers,
            vec![
                KeyValue::enabled("Content-Type", "multipart/form-data; boundary=---"),
                KeyValue::enabled("Accept", "application/json"),
                KeyValue::enabled("User-Agent", "CustomBot"),
            ]
        );
        assert_eq!(
            imported.request.body,
            RequestBody::Multipart(vec![MultipartField::text("name", "Pakpos")])
        );
        assert_eq!(imported.warnings, Vec::<String>::new());
    }
}
