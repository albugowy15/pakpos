//! Headless collection-scoped variable model, template scanner, resolver, and editor helpers.
//!
//! Variables use `{{name}}` syntax with case-sensitive trimmed names, Postman-style
//! lenient fallback (unresolved, disabled, cyclic, or depth-exceeded placeholders
//! remain literal), and zero-allocation fast paths when inputs contain no `{{`
//! tokens. This module has no dependency on GPUI, `lsp-types`, SQLite, or HTTP.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
};

use crate::{
    config::{SECRET_VALUE_MASK, VARIABLE_MAX_EXPANSION_DEPTH},
    models::{KeyValue, MultipartField, MultipartValue, Request, RequestBody},
};

/// A collection-scoped variable referenced via `{{name}}` syntax across requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionVariable {
    /// Whether this variable participates in template substitution.
    pub enabled: bool,
    /// Case-sensitive variable name (referenced as `{{name}}`).
    pub name: String,
    /// Substitution value (may reference other collection variables).
    pub value: String,
    /// Whether the value should be masked in UI inputs/previews and redacted by default on export.
    pub secret: bool,
}

impl CollectionVariable {
    /// Creates an enabled non-secret collection variable.
    #[must_use]
    pub fn enabled(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            enabled: true,
            name: name.into(),
            value: value.into(),
            secret: false,
        }
    }

    /// Creates an enabled secret collection variable.
    #[must_use]
    pub fn secret(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            enabled: true,
            name: name.into(),
            value: value.into(),
            secret: true,
        }
    }

    /// Returns `true` when the row has a blank trimmed name and empty value.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty() && self.value.is_empty()
    }
}

/// A UTF-8 byte range containing a single `{{name}}` placeholder reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderSpan {
    /// UTF-8 byte range of the full `{{...}}` token (including braces).
    pub range: Range<usize>,
    /// Trimmed variable name inside the braces.
    pub name: String,
}

/// Lookup status of a referenced variable within the active collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableStatus {
    /// Defined and enabled in the active collection.
    Resolved,
    /// Defined in the active collection, but currently disabled.
    Disabled,
    /// Not defined in the active collection.
    Undefined,
}

/// Inspection summary for one distinct `{{name}}` placeholder referenced by a request or UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencedVariable {
    /// Trimmed variable name.
    pub name: String,
    /// Resolution status within the active collection.
    pub status: VariableStatus,
    /// Resolved display value (masked with [`SECRET_VALUE_MASK`] when secret), or `None` if unavailable.
    pub display_value: Option<String>,
    /// Whether the matched variable is marked secret.
    pub secret: bool,
}

/// Controls how secret collection variables are handled during template expansion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecretResolutionMode {
    /// Substitute secret variable values verbatim (HTTP send, cURL export, opt-in spec export).
    #[default]
    Expand,
    /// Replace secret variable references (including transitive ones) with [`SECRET_VALUE_MASK`].
    Mask,
    /// Leave secret variable references unexpanded as raw `{{name}}` (default OpenAPI export).
    PreservePlaceholder,
}

/// Active completion query extracted immediately before the caret inside an unclosed `{{`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionQuery {
    /// UTF-8 byte range to replace (covers `{{prefix`, and trailing `}}` when `has_closing`).
    pub replace: Range<usize>,
    /// Trimmed partial variable name typed after `{{`.
    pub prefix: String,
    /// Whether a closing `}}` already immediately follows the cursor on the same line.
    pub has_closing: bool,
}

/// Edit payload applied from an interactive hover card or inline editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableEdit {
    /// Trimmed variable name to update or create.
    pub name: String,
    /// Replacement value.
    pub value: String,
    /// Target enabled state (ignored when creating an undefined variable, which is enabled).
    pub enabled: bool,
}

/// Pre-indexed case-sensitive view over a slice of collection variables.
struct VariableLookup<'a> {
    enabled: HashMap<&'a str, &'a CollectionVariable>,
    disabled: HashMap<&'a str, &'a CollectionVariable>,
}

impl<'a> VariableLookup<'a> {
    fn new(variables: &'a [CollectionVariable]) -> Self {
        let mut enabled = HashMap::new();
        let mut disabled = HashMap::new();
        for variable in variables {
            let name = variable.name.trim();
            if name.is_empty() {
                continue;
            }
            if variable.enabled {
                enabled.insert(name, variable);
            } else {
                disabled.insert(name, variable);
            }
        }
        Self { enabled, disabled }
    }

    fn is_empty(&self) -> bool {
        self.enabled.is_empty()
    }

    fn resolve_value(
        &self,
        name: &str,
        secrets: SecretResolutionMode,
        depth: usize,
        stack: &mut Vec<&'a str>,
    ) -> Option<Cow<'a, str>> {
        if depth >= VARIABLE_MAX_EXPANSION_DEPTH {
            return None;
        }
        let variable = self.enabled.get(name).copied()?;
        let canonical_name = variable.name.trim();
        if stack.contains(&canonical_name) {
            return None;
        }
        if variable.secret {
            return match secrets {
                SecretResolutionMode::Expand => {
                    stack.push(canonical_name);
                    let resolved = self.expand_str(&variable.value, secrets, depth + 1, stack);
                    stack.pop();
                    Some(resolved)
                }
                SecretResolutionMode::Mask => Some(Cow::Borrowed(SECRET_VALUE_MASK)),
                SecretResolutionMode::PreservePlaceholder => None,
            };
        }
        stack.push(canonical_name);
        let resolved = self.expand_str(&variable.value, secrets, depth + 1, stack);
        stack.pop();
        Some(resolved)
    }

    fn expand_str(
        &self,
        input: &'a str,
        secrets: SecretResolutionMode,
        depth: usize,
        stack: &mut Vec<&'a str>,
    ) -> Cow<'a, str> {
        if !input.contains("{{") || self.is_empty() {
            return Cow::Borrowed(input);
        }
        let spans = find_placeholders(input);
        if spans.is_empty() {
            return Cow::Borrowed(input);
        }
        let mut out: Option<String> = None;
        let mut cursor = 0usize;
        for span in spans {
            let Some(replacement) = self.resolve_value(&span.name, secrets, depth, stack) else {
                continue;
            };
            let buffer = out.get_or_insert_with(|| String::with_capacity(input.len()));
            buffer.push_str(&input[cursor..span.range.start]);
            buffer.push_str(&replacement);
            cursor = span.range.end;
        }
        match out {
            Some(mut buffer) => {
                buffer.push_str(&input[cursor..]);
                Cow::Owned(buffer)
            }
            None => Cow::Borrowed(input),
        }
    }

    fn lookup_display(&self, name: &str) -> ReferencedVariable {
        let trimmed = name.trim();
        if let Some(variable) = self.enabled.get(trimmed).copied() {
            let mut stack = Vec::new();
            let display_value = self
                .resolve_value(trimmed, SecretResolutionMode::Mask, 0, &mut stack)
                .map_or_else(
                    || {
                        if variable.secret {
                            SECRET_VALUE_MASK.to_owned()
                        } else {
                            variable.value.clone()
                        }
                    },
                    Cow::into_owned,
                );
            let is_secret = variable.secret || self.contains_transitive_secret(trimmed);
            return ReferencedVariable {
                name: trimmed.to_owned(),
                status: VariableStatus::Resolved,
                display_value: Some(if is_secret {
                    SECRET_VALUE_MASK.to_owned()
                } else {
                    display_value
                }),
                secret: variable.secret,
            };
        }
        if let Some(variable) = self.disabled.get(trimmed).copied() {
            return ReferencedVariable {
                name: trimmed.to_owned(),
                status: VariableStatus::Disabled,
                display_value: Some(if variable.secret {
                    SECRET_VALUE_MASK.to_owned()
                } else {
                    variable.value.clone()
                }),
                secret: variable.secret,
            };
        }
        ReferencedVariable {
            name: trimmed.to_owned(),
            status: VariableStatus::Undefined,
            display_value: None,
            secret: false,
        }
    }

    fn contains_transitive_secret(&self, name: &str) -> bool {
        let mut visited = HashSet::new();
        self.contains_transitive_secret_inner(name, 0, &mut visited)
    }

    fn contains_transitive_secret_inner(
        &self,
        name: &str,
        depth: usize,
        visited: &mut HashSet<&'a str>,
    ) -> bool {
        if depth >= VARIABLE_MAX_EXPANSION_DEPTH {
            return false;
        }
        let Some(variable) = self.enabled.get(name).copied() else {
            return false;
        };
        if variable.secret {
            return true;
        }
        let canonical = variable.name.trim();
        if !visited.insert(canonical) {
            return false;
        }
        for span in find_placeholders(&variable.value) {
            if self.contains_transitive_secret_inner(&span.name, depth + 1, visited) {
                return true;
            }
        }
        false
    }
}

/// Scans `input` linearly for valid `{{name}}` placeholders.
///
/// Spans containing `{`, `}`, `\r`, or `\n` are rejected; if `{` appears before
/// `}}`, scanning restarts at that `{` so JSON like `{"id":{{user_id}}}` and
/// `{{{var}}}` still match the inner placeholder cleanly. Empty-after-trim
/// placeholders (`{{}}`, `{{   }}`) are skipped.
#[must_use]
pub fn find_placeholders(input: &str) -> Vec<PlaceholderSpan> {
    let bytes = input.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let start = i;
            let mut j = i + 2;
            let mut found_end = None;
            let mut restart = None;
            while j < bytes.len() {
                match bytes[j] {
                    b'{' => {
                        restart = Some(if j == start + 2 { start + 1 } else { j });
                        break;
                    }
                    b'\r' | b'\n' => {
                        restart = Some(j + 1);
                        break;
                    }
                    b'}' => {
                        if j + 1 < bytes.len() && bytes[j + 1] == b'}' {
                            found_end = Some(j + 2);
                        } else {
                            restart = Some(j + 1);
                        }
                        break;
                    }
                    _ => j += 1,
                }
            }
            if let Some(end) = found_end {
                let inner = &input[start + 2..end - 2];
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    spans.push(PlaceholderSpan {
                        range: start..end,
                        name: trimmed.to_owned(),
                    });
                }
                i = end;
                continue;
            }
            if let Some(next) = restart {
                i = next;
                continue;
            }
            break;
        }
        i += 1;
    }
    spans
}

/// Returns the placeholder whose UTF-8 byte range contains `offset`.
#[must_use]
pub fn placeholder_at(input: &str, offset: usize) -> Option<PlaceholderSpan> {
    find_placeholders(input)
        .into_iter()
        .find(|span| span.range.start <= offset && offset < span.range.end)
}

/// Resolves `{{name}}` placeholders in `input` using `variables`.
///
/// Returns `Cow::Borrowed(input)` without allocating when `input` contains no
/// `{{` tokens or when no enabled variable produces a substitution.
#[must_use]
pub fn resolve_template<'a>(
    input: &'a str,
    variables: &[CollectionVariable],
    secrets: SecretResolutionMode,
) -> Cow<'a, str> {
    if !input.contains("{{") || variables.is_empty() {
        return Cow::Borrowed(input);
    }
    let lookup = VariableLookup::new(variables);
    if lookup.is_empty() {
        return Cow::Borrowed(input);
    }
    let mut stack = Vec::new();
    match lookup.expand_str(input, secrets, 0, &mut stack) {
        Cow::Borrowed(_) => Cow::Borrowed(input),
        Cow::Owned(expanded) => Cow::Owned(expanded),
    }
}

/// Resolves `{{name}}` placeholders across `request` in place, returning `true`
/// if at least one field was modified.
///
/// Untouched fields (including large bodies without placeholders) are never cloned.
pub fn resolve_request_in_place(
    request: &mut Request,
    variables: &[CollectionVariable],
    secrets: SecretResolutionMode,
) -> bool {
    let lookup = VariableLookup::new(variables);
    if lookup.is_empty() {
        return false;
    }
    let mut changed = resolve_string_in_place(&mut request.url, &lookup, secrets);
    changed |= resolve_key_values_in_place(&mut request.params, &lookup, secrets);
    changed |= resolve_key_values_in_place(&mut request.headers, &lookup, secrets);
    match &mut request.body {
        RequestBody::None => {}
        RequestBody::Json(text) | RequestBody::Xml(text) | RequestBody::Text(text) => {
            changed |= resolve_string_in_place(text, &lookup, secrets);
        }
        RequestBody::FormUrlEncoded(fields) => {
            changed |= resolve_key_values_in_place(fields, &lookup, secrets);
        }
        RequestBody::Multipart(fields) => {
            changed |= resolve_multipart_in_place(fields, &lookup, secrets);
        }
    }
    changed
}

/// Returns a borrowed reference to `request` if no enabled variable expands any
/// field, or an owned resolved copy otherwise.
#[must_use]
pub fn resolve_request_cloned<'a>(
    request: &'a Request,
    variables: &[CollectionVariable],
    secrets: SecretResolutionMode,
) -> Cow<'a, Request> {
    if !request_has_placeholders(request) || variables.iter().all(|v| !v.enabled) {
        return Cow::Borrowed(request);
    }
    let lookup = VariableLookup::new(variables);
    if lookup.is_empty() {
        return Cow::Borrowed(request);
    }
    let mut cloned = request.clone();
    if resolve_request_in_place(&mut cloned, variables, secrets) {
        Cow::Owned(cloned)
    } else {
        Cow::Borrowed(request)
    }
}

/// Lists all distinct `{{name}}` variables referenced by `request` in stable
/// first-appearance order, masking secret values for safe UI display.
#[must_use]
pub fn inspect_request_variables(
    request: &Request,
    variables: &[CollectionVariable],
) -> Vec<ReferencedVariable> {
    let lookup = VariableLookup::new(variables);
    let mut seen = HashSet::new();
    let mut referenced = Vec::new();
    let mut visit = |text: &str| {
        if !text.contains("{{") {
            return;
        }
        for span in find_placeholders(text) {
            if seen.insert(span.name.clone()) {
                referenced.push(lookup.lookup_display(&span.name));
            }
        }
    };

    visit(&request.url);
    for param in request.params.iter().filter(|row| row.enabled) {
        visit(&param.name);
        visit(&param.value);
    }
    for header in request.headers.iter().filter(|row| row.enabled) {
        visit(&header.name);
        visit(&header.value);
    }
    match &request.body {
        RequestBody::None => {}
        RequestBody::Json(text) | RequestBody::Xml(text) | RequestBody::Text(text) => visit(text),
        RequestBody::FormUrlEncoded(fields) => {
            for field in fields.iter().filter(|row| row.enabled) {
                visit(&field.name);
                visit(&field.value);
            }
        }
        RequestBody::Multipart(fields) => {
            for field in fields.iter().filter(|row| row.enabled) {
                visit(&field.name);
                match &field.value {
                    MultipartValue::Text(text) => visit(text),
                    MultipartValue::File(path) => {
                        if let Some(text) = path.to_str() {
                            visit(text);
                        }
                    }
                }
            }
        }
    }
    referenced
}

/// Returns a masked resolved-URL preview when `request.url` contains at least
/// one valid `{{name}}` placeholder (including enabled query params if any).
#[must_use]
pub fn preview_resolved_url(request: &Request, variables: &[CollectionVariable]) -> Option<String> {
    if !request.url.contains("{{") || find_placeholders(&request.url).is_empty() {
        return None;
    }
    let lookup = VariableLookup::new(variables);
    let mut stack = Vec::new();
    let mut preview = lookup
        .expand_str(&request.url, SecretResolutionMode::Mask, 0, &mut stack)
        .into_owned();

    let enabled_params: Vec<_> = request
        .params
        .iter()
        .filter(|param| param.enabled && !param.is_blank_param())
        .collect();
    if !enabled_params.is_empty() {
        let (without_fragment, fragment) = preview
            .split_once('#')
            .map_or((preview.as_str(), None), |(base, frag)| (base, Some(frag)));
        let base_len = without_fragment.len();
        let mut rebuilt = String::with_capacity(preview.len() + enabled_params.len() * 12);
        rebuilt.push_str(without_fragment);
        let separator = if without_fragment.contains('?') {
            if without_fragment.ends_with('?') || without_fragment.ends_with('&') {
                ""
            } else {
                "&"
            }
        } else {
            "?"
        };
        rebuilt.push_str(separator);
        for (index, param) in enabled_params.iter().enumerate() {
            if index > 0 {
                rebuilt.push('&');
            }
            let name = lookup.expand_str(&param.name, SecretResolutionMode::Mask, 0, &mut stack);
            let value = lookup.expand_str(&param.value, SecretResolutionMode::Mask, 0, &mut stack);
            rebuilt.push_str(&name);
            rebuilt.push('=');
            rebuilt.push_str(&value);
        }
        if let Some(frag) = fragment {
            rebuilt.push('#');
            rebuilt.push_str(frag);
        }
        if rebuilt.len() != base_len {
            preview = rebuilt;
        }
    }
    Some(preview)
}

/// Looks up one variable name for status coloring, masked preview, and hover cards.
#[must_use]
pub fn lookup_variable_display(name: &str, variables: &[CollectionVariable]) -> ReferencedVariable {
    VariableLookup::new(variables).lookup_display(name)
}

/// Extracts an active `{{prefix` completion query immediately before `cursor` on
/// the current line.
///
/// Scans backward from `cursor` for an unclosed `{{` with no `{`, `}`, `\r`, or
/// `\n` in between. If a closing `}}` already immediately follows `cursor` on
/// the same line, `replace` covers it and `has_closing` is `true`.
#[must_use]
pub fn completion_query(input: &str, cursor: usize) -> Option<CompletionQuery> {
    if cursor > input.len() || !input.is_char_boundary(cursor) {
        return None;
    }
    let before = &input[..cursor];
    let bytes = before.as_bytes();
    let mut i = bytes.len();
    let mut open_start = None;
    while i >= 1 {
        let byte = bytes[i - 1];
        match byte {
            b'}' | b'\r' | b'\n' => return None,
            b'{' => {
                if i >= 2 && bytes[i - 2] == b'{' {
                    open_start = Some(i - 2);
                    break;
                }
                return None;
            }
            _ => i -= 1,
        }
    }
    let start = open_start?;
    let prefix = input[start + 2..cursor].trim().to_owned();
    let after = &input[cursor..];
    let (end, has_closing) = if after.starts_with("}}") {
        (cursor + 2, true)
    } else {
        (cursor, false)
    };
    Some(CompletionQuery {
        replace: start..end,
        prefix,
        has_closing,
    })
}

/// Returns enabled non-blank variables matching `prefix` (deduplicated with last
/// enabled row winning), ranking prefix matches ahead of substring matches and
/// sorting alphabetically within each rank.
#[must_use]
pub fn filter_completions<'a>(
    prefix: &str,
    variables: &'a [CollectionVariable],
) -> Vec<&'a CollectionVariable> {
    let mut by_name: HashMap<&'a str, &'a CollectionVariable> = HashMap::new();
    for variable in variables {
        if !variable.enabled {
            continue;
        }
        let name = variable.name.trim();
        if name.is_empty() {
            continue;
        }
        by_name.insert(name, variable);
    }

    let query = prefix.trim().to_ascii_lowercase();
    let mut matches: Vec<(u8, &'a str, &'a CollectionVariable)> = by_name
        .into_iter()
        .filter_map(|(name, variable)| {
            if query.is_empty() {
                return Some((0, name, variable));
            }
            let lower = name.to_ascii_lowercase();
            if lower.starts_with(&query) {
                Some((0, name, variable))
            } else if lower.contains(&query) {
                Some((1, name, variable))
            } else {
                None
            }
        })
        .collect();
    matches.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
            .then_with(|| a.1.cmp(b.1))
    });
    matches.into_iter().map(|(_, _, var)| var).collect()
}

/// Applies an inline variable edit to `variables`, returning `true` when modified.
///
/// Updates the row that currently wins lookup (last enabled row with the trimmed
/// name, else last disabled row), preserving its `secret` flag. If no row with
/// that name exists, appends a new enabled non-secret row.
pub fn apply_variable_edit(variables: &mut Vec<CollectionVariable>, edit: VariableEdit) -> bool {
    let name = edit.name.trim();
    if name.is_empty() {
        return false;
    }
    let last_enabled = variables
        .iter()
        .rposition(|var| var.enabled && var.name.trim() == name);
    let target_index = last_enabled.or_else(|| {
        variables
            .iter()
            .rposition(|var| !var.enabled && var.name.trim() == name)
    });
    if let Some(index) = target_index {
        let row = &mut variables[index];
        if row.value == edit.value && row.enabled == edit.enabled {
            return false;
        }
        row.value = edit.value;
        row.enabled = edit.enabled;
        true
    } else {
        variables.push(CollectionVariable {
            enabled: true,
            name: name.to_owned(),
            value: edit.value,
            secret: false,
        });
        true
    }
}

/// Returns the set of duplicate trimmed enabled variable names present in `variables`.
#[must_use]
pub fn duplicate_enabled_names(variables: &[CollectionVariable]) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for variable in variables {
        if !variable.enabled {
            continue;
        }
        let name = variable.name.trim();
        if name.is_empty() {
            continue;
        }
        if !seen.insert(name) {
            duplicates.insert(name.to_owned());
        }
    }
    duplicates
}

/// Returns whether a string contains at least one valid `{{name}}` placeholder.
#[must_use]
pub fn contains_placeholder(input: &str) -> bool {
    input.contains("{{") && !find_placeholders(input).is_empty()
}

/// Returns `true` if `request` references any `{{name}}` placeholder in an active field.
#[must_use]
pub fn request_has_placeholders(request: &Request) -> bool {
    if request.url.contains("{{") {
        return true;
    }
    if request
        .params
        .iter()
        .any(|row| row.enabled && (row.name.contains("{{") || row.value.contains("{{")))
    {
        return true;
    }
    if request
        .headers
        .iter()
        .any(|row| row.enabled && (row.name.contains("{{") || row.value.contains("{{")))
    {
        return true;
    }
    match &request.body {
        RequestBody::None => false,
        RequestBody::Json(text) | RequestBody::Xml(text) | RequestBody::Text(text) => {
            text.contains("{{")
        }
        RequestBody::FormUrlEncoded(fields) => fields
            .iter()
            .any(|row| row.enabled && (row.name.contains("{{") || row.value.contains("{{"))),
        RequestBody::Multipart(fields) => fields.iter().any(|row| {
            row.enabled
                && (row.name.contains("{{")
                    || match &row.value {
                        MultipartValue::Text(text) => text.contains("{{"),
                        MultipartValue::File(path) => {
                            path.to_str().is_some_and(|s| s.contains("{{"))
                        }
                    })
        }),
    }
}

fn resolve_string_in_place(
    target: &mut String,
    lookup: &VariableLookup<'_>,
    secrets: SecretResolutionMode,
) -> bool {
    if !target.contains("{{") {
        return false;
    }
    let mut stack = Vec::new();
    let expanded = match lookup.expand_str(target.as_str(), secrets, 0, &mut stack) {
        Cow::Borrowed(_) => return false,
        Cow::Owned(expanded) => expanded,
    };
    *target = expanded;
    true
}

fn resolve_key_values_in_place(
    rows: &mut [KeyValue],
    lookup: &VariableLookup<'_>,
    secrets: SecretResolutionMode,
) -> bool {
    let mut changed = false;
    for row in rows.iter_mut().filter(|row| row.enabled) {
        changed |= resolve_string_in_place(&mut row.name, lookup, secrets);
        changed |= resolve_string_in_place(&mut row.value, lookup, secrets);
    }
    changed
}

fn resolve_multipart_in_place(
    fields: &mut [MultipartField],
    lookup: &VariableLookup<'_>,
    secrets: SecretResolutionMode,
) -> bool {
    let mut changed = false;
    for field in fields.iter_mut().filter(|field| field.enabled) {
        changed |= resolve_string_in_place(&mut field.name, lookup, secrets);
        match &mut field.value {
            MultipartValue::Text(text) => {
                changed |= resolve_string_in_place(text, lookup, secrets);
            }
            MultipartValue::File(path) => {
                if let Some(text) = path.to_str()
                    && text.contains("{{")
                {
                    let mut stack = Vec::new();
                    if let Cow::Owned(expanded) = lookup.expand_str(text, secrets, 0, &mut stack) {
                        *path = PathBuf::from(expanded);
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Method;

    #[test]
    fn scans_placeholders_and_handles_nested_or_malformed_braces() {
        let spans =
            find_placeholders("{\"id\":{{ user_id }}, \"nested\":{{{x}}}, \"bad\":{{a\nb}}}");
        let names: Vec<_> = spans.iter().map(|span| span.name.as_str()).collect();
        assert_eq!(names, vec!["user_id", "x"]);
        assert_eq!(
            find_placeholders("{{}} {{   }} {single} {{unclosed"),
            [] as [PlaceholderSpan; 0]
        );
        assert_eq!(
            find_placeholders("{{line1\nline2}}"),
            [] as [PlaceholderSpan; 0]
        );
        assert_eq!(find_placeholders("{{a\rb}}"), [] as [PlaceholderSpan; 0]);
    }

    #[test]
    fn resolves_leniently_with_last_enabled_wins_recursion_and_cycles() {
        let vars = vec![
            CollectionVariable::enabled("host", "first.example"),
            CollectionVariable::enabled("host", "api.example"),
            CollectionVariable::enabled("base", "https://{{host}}/v1"),
            CollectionVariable {
                enabled: false,
                name: "off".to_owned(),
                value: "ignored".to_owned(),
                secret: false,
            },
            CollectionVariable::enabled("a", "{{b}}"),
            CollectionVariable::enabled("b", "{{a}}"),
        ];
        assert_eq!(
            resolve_template(
                "{{base}}/{{off}}/{{missing}}/{{a}}",
                &vars,
                SecretResolutionMode::Expand
            ),
            "https://api.example/v1/{{off}}/{{missing}}/{{a}}"
        );
    }

    #[test]
    fn enforces_max_expansion_depth() {
        let mut vars = Vec::new();
        for i in 0..=VARIABLE_MAX_EXPANSION_DEPTH {
            vars.push(CollectionVariable::enabled(
                format!("v{i}"),
                format!("{{{{v{}}}}}", i + 1),
            ));
        }
        vars.push(CollectionVariable::enabled(
            format!("v{}", VARIABLE_MAX_EXPANSION_DEPTH + 1),
            "leaf",
        ));
        let resolved = resolve_template("{{v0}}", &vars, SecretResolutionMode::Expand);
        assert!(resolved.starts_with("{{v"));
        assert!(resolved.ends_with("}}"));
    }

    #[test]
    fn secret_modes_expand_mask_and_preserve_transitively() {
        let vars = vec![
            CollectionVariable::secret("token", "s3cr3t"),
            CollectionVariable::enabled("auth", "Bearer {{token}}"),
        ];
        assert_eq!(
            resolve_template("{{auth}}", &vars, SecretResolutionMode::Expand),
            "Bearer s3cr3t"
        );
        assert_eq!(
            resolve_template("{{auth}}", &vars, SecretResolutionMode::Mask),
            format!("Bearer {SECRET_VALUE_MASK}")
        );
        assert_eq!(
            resolve_template("{{auth}}", &vars, SecretResolutionMode::PreservePlaceholder),
            "Bearer {{token}}"
        );
        assert_eq!(
            lookup_variable_display("auth", &vars)
                .display_value
                .as_deref(),
            Some(SECRET_VALUE_MASK)
        );
    }

    #[test]
    fn borrows_without_allocation_when_no_placeholders_exist() {
        let vars = vec![CollectionVariable::enabled("host", "api.example")];
        let input = "https://plain.example.com/items";
        let resolved = resolve_template(input, &vars, SecretResolutionMode::Expand);
        assert!(matches!(resolved, Cow::Borrowed(_)));
    }

    #[test]
    fn resolves_request_in_place_across_all_active_fields() {
        let vars = vec![
            CollectionVariable::enabled("host", "api.example"),
            CollectionVariable::enabled("param_key", "tag"),
            CollectionVariable::enabled("param_val", "alpha"),
            CollectionVariable::enabled("hdr_key", "X-Env"),
            CollectionVariable::enabled("hdr_val", "dev"),
            CollectionVariable::enabled("dir", "/tmp"),
        ];
        let mut req = Request {
            method: Method::POST,
            url: "https://{{host}}/upload".to_owned(),
            params: vec![
                KeyValue::enabled("{{param_key}}", "{{param_val}}"),
                KeyValue {
                    enabled: false,
                    name: "{{param_key}}".to_owned(),
                    value: "skip".to_owned(),
                },
            ],
            headers: vec![KeyValue::enabled("{{hdr_key}}", "{{hdr_val}}")],
            body: RequestBody::Multipart(vec![
                MultipartField::text("note", "{{hdr_val}}"),
                MultipartField::file("file", "{{dir}}/data.bin"),
            ]),
        };
        assert!(resolve_request_in_place(
            &mut req,
            &vars,
            SecretResolutionMode::Expand
        ));
        assert_eq!(req.url, "https://api.example/upload");
        assert_eq!(req.params[0].name, "tag");
        assert_eq!(req.params[0].value, "alpha");
        assert_eq!(req.params[1].name, "{{param_key}}");
        assert_eq!(req.headers[0].name, "X-Env");
        assert_eq!(req.headers[0].value, "dev");
        assert_eq!(
            req.body,
            RequestBody::Multipart(vec![
                MultipartField::text("note", "dev"),
                MultipartField::file("file", "/tmp/data.bin"),
            ])
        );
    }

    #[test]
    fn inspects_variables_in_order_and_previews_resolved_url() {
        let vars = vec![
            CollectionVariable::enabled("host", "api.example"),
            CollectionVariable::secret("token", "secret"),
            CollectionVariable {
                enabled: false,
                name: "off".to_owned(),
                value: "v".to_owned(),
                secret: false,
            },
        ];
        let req = Request {
            method: Method::GET,
            url: "https://{{host}}/items".to_owned(),
            params: vec![KeyValue::enabled("env", "{{missing}}")],
            headers: vec![KeyValue::enabled("Authorization", "Bearer {{token}}")],
            body: RequestBody::Json(r#"{"x":"{{off}}","y":"{{host}}"}"#.to_owned()),
        };
        let inspected = inspect_request_variables(&req, &vars);
        let statuses: Vec<_> = inspected
            .iter()
            .map(|r| (r.name.as_str(), r.status))
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("host", VariableStatus::Resolved),
                ("missing", VariableStatus::Undefined),
                ("token", VariableStatus::Resolved),
                ("off", VariableStatus::Disabled),
            ]
        );
        assert_eq!(
            inspected[2].display_value.as_deref(),
            Some(SECRET_VALUE_MASK)
        );
        assert_eq!(
            preview_resolved_url(&req, &vars).as_deref(),
            Some("https://api.example/items?env={{missing}}")
        );
    }

    #[test]
    fn completion_query_handles_open_partial_and_closing_braces() {
        assert_eq!(
            completion_query("{{", 2),
            Some(CompletionQuery {
                replace: 0..2,
                prefix: String::new(),
                has_closing: false,
            })
        );
        assert_eq!(
            completion_query("https://{{ba}}/v1", 12),
            Some(CompletionQuery {
                replace: 8..14,
                prefix: "ba".to_owned(),
                has_closing: true,
            })
        );
        assert_eq!(completion_query("{{a}} {{b", 9).unwrap().prefix, "b");
        assert_eq!(completion_query("{{a}}\nnext", 10), None);
        assert_eq!(completion_query("{a", 2), None);
    }

    #[test]
    fn filter_completions_ranks_prefix_before_substring_and_deduplicates() {
        let vars = vec![
            CollectionVariable::enabled("api_base", "old"),
            CollectionVariable::enabled("api_base", "new"),
            CollectionVariable::enabled("base_url", "https://example"),
            CollectionVariable::enabled("my_base", "sub"),
            CollectionVariable {
                enabled: false,
                name: "base_off".to_owned(),
                value: "off".to_owned(),
                secret: false,
            },
        ];
        let matched = filter_completions("base", &vars);
        let pairs: Vec<_> = matched
            .iter()
            .map(|v| (v.name.as_str(), v.value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("base_url", "https://example"),
                ("api_base", "new"),
                ("my_base", "sub"),
            ]
        );
    }

    #[test]
    fn apply_variable_edit_updates_winner_preserves_secret_and_appends_undefined() {
        let mut vars = vec![
            CollectionVariable::secret("token", "old"),
            CollectionVariable {
                enabled: false,
                name: "off".to_owned(),
                value: "v1".to_owned(),
                secret: false,
            },
        ];
        assert!(!apply_variable_edit(
            &mut vars,
            VariableEdit {
                name: "token".to_owned(),
                value: "old".to_owned(),
                enabled: true,
            }
        ));
        assert!(apply_variable_edit(
            &mut vars,
            VariableEdit {
                name: "token".to_owned(),
                value: "new".to_owned(),
                enabled: true,
            }
        ));
        assert!(vars[0].secret);
        assert_eq!(vars[0].value, "new");

        assert!(apply_variable_edit(
            &mut vars,
            VariableEdit {
                name: "off".to_owned(),
                value: "v2".to_owned(),
                enabled: true,
            }
        ));
        assert!(vars[1].enabled);
        assert_eq!(vars[1].value, "v2");

        assert!(apply_variable_edit(
            &mut vars,
            VariableEdit {
                name: "fresh".to_owned(),
                value: "created".to_owned(),
                enabled: true,
            }
        ));
        assert_eq!(vars.len(), 3);
        assert_eq!(vars[2], CollectionVariable::enabled("fresh", "created"));
    }

    #[test]
    fn placeholder_at_matches_containing_span() {
        let input = "https://{{host}}/{{path}}";
        assert_eq!(placeholder_at(input, 8).unwrap().name, "host");
        assert_eq!(placeholder_at(input, 15).unwrap().name, "host");
        assert!(placeholder_at(input, 16).is_none());
        assert_eq!(placeholder_at(input, 17).unwrap().name, "path");
    }
}
