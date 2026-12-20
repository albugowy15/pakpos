//! Explicit formatting of textual request bodies, independent of GPUI.

use thiserror::Error;

use crate::{config::XML_FORMAT_MAX_DEPTH, models::format_json};

/// Target formatting mode for textual request bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFormat {
    /// Format as JSON without rewriting keys, numbers, or escapes.
    Json,
    /// Format as XML while preserving declarations, attributes, and mixed content.
    Xml,
    /// Detect XML (leading `<`) or JSON automatically for plain-text bodies.
    Auto,
}

/// Errors produced when formatting a textual request body.
#[derive(Debug, Error)]
pub enum FormatError {
    /// Input was not valid JSON.
    #[error("Invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Input was not valid XML.
    #[error("Invalid XML: {0}")]
    Xml(#[from] roxmltree::Error),
    /// Auto-detection could not parse the plain-text body as JSON or XML.
    #[error("Plain Text formatting supports JSON or XML. This body is neither.")]
    UnsupportedText,
    /// XML element depth exceeded [`XML_FORMAT_MAX_DEPTH`].
    #[error("XML is nested too deeply to format (maximum {XML_FORMAT_MAX_DEPTH} levels).")]
    XmlNestingLimit,
}

/// Formats `text` according to `format` using `indent_width` spaces per level.
///
/// # Errors
///
/// Returns [`FormatError::Json`] or [`FormatError::Xml`] when the input is
/// syntactically invalid for the requested format, [`FormatError::UnsupportedText`]
/// when [`BodyFormat::Auto`] detects neither JSON nor XML, or
/// [`FormatError::XmlNestingLimit`] when XML nesting exceeds [`XML_FORMAT_MAX_DEPTH`].
///
/// # Examples
///
/// ```
/// use pakpos::body_format::{BodyFormat, format_body};
///
/// let pretty = format_body(r#"{"a":1}"#, BodyFormat::Json, 2).unwrap();
/// assert_eq!(pretty, "{\n  \"a\": 1\n}");
/// ```
pub fn format_body(
    text: &str,
    format: BodyFormat,
    indent_width: usize,
) -> Result<String, FormatError> {
    match format {
        BodyFormat::Json => Ok(format_json(text, indent_width)?),
        BodyFormat::Xml => format_xml(text, indent_width),
        BodyFormat::Auto if text.trim_start().starts_with('<') => format_xml(text, indent_width),
        BodyFormat::Auto => {
            format_json(text, indent_width).map_err(|_| FormatError::UnsupportedText)
        }
    }
}

fn format_xml(text: &str, indent_width: usize) -> Result<String, FormatError> {
    let document = roxmltree::Document::parse(text)?;
    let root = document.root_element();
    let range = root.range();
    let mut output = String::with_capacity(text.len());
    let prefix = text[..range.start].trim();
    if !prefix.is_empty() {
        output.push_str(prefix);
        output.push('\n');
    }
    format_xml_node(root, text, indent_width, 0, &mut output)?;
    let suffix = text[range.end..].trim();
    if !suffix.is_empty() {
        output.push('\n');
        output.push_str(suffix);
    }
    Ok(output)
}

fn format_xml_node(
    node: roxmltree::Node<'_, '_>,
    text: &str,
    indent_width: usize,
    depth: usize,
    output: &mut String,
) -> Result<(), FormatError> {
    if depth >= XML_FORMAT_MAX_DEPTH {
        return Err(FormatError::XmlNestingLimit);
    }
    let range = node.range();
    let source = &text[range.clone()];
    let preserve_space = node
        .ancestors()
        .find_map(|ancestor| ancestor.attribute((roxmltree::NS_XML_URI, "space")))
        == Some("preserve");
    let children = node.children().filter(|child| !child.is_text());
    if preserve_space || children.clone().next().is_none() {
        output.push_str(source);
        return Ok(());
    }

    // Use raw source ranges rather than serializing a DOM. This keeps attribute
    // order, quotes, namespace prefixes, entities, CDATA, and comments intact.
    let mut quote = None;
    let Some(opening_offset) =
        source
            .char_indices()
            .find_map(|(index, character)| match (quote, character) {
                (Some(delimiter), character) if delimiter == character => {
                    quote = None;
                    None
                }
                (None, '\'' | '"') => {
                    quote = Some(character);
                    None
                }
                (None, '>') => Some(index + 1),
                _ => None,
            })
    else {
        output.push_str(source);
        return Ok(());
    };
    let Some(closing_offset) = source.rfind("</") else {
        output.push_str(source);
        return Ok(());
    };
    let opening_end = range.start + opening_offset;
    let closing_start = range.start + closing_offset;
    let mut cursor = opening_end;
    for child in children.clone() {
        // Significant text or CDATA makes this mixed content. Preserve the
        // whole subtree, including spaces around inline elements.
        if !text[cursor..child.range().start].chars().all(is_xml_space) {
            output.push_str(source);
            return Ok(());
        }
        cursor = child.range().end;
    }
    if !text[cursor..closing_start].chars().all(is_xml_space) {
        output.push_str(source);
        return Ok(());
    }

    output.push_str(&text[range.start..opening_end]);
    for child in children {
        append_indent(output, indent_width, depth + 1);
        if child.is_element() {
            format_xml_node(child, text, indent_width, depth + 1, output)?;
        } else {
            output.push_str(&text[child.range()]);
        }
    }
    append_indent(output, indent_width, depth);
    output.push_str(&text[closing_start..range.end]);
    Ok(())
}

const fn is_xml_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\r' | '\n')
}

fn append_indent(output: &mut String, indent_width: usize, depth: usize) {
    output.push('\n');
    output.extend(std::iter::repeat_n(' ', depth.saturating_mul(indent_width)));
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn formats_xml_preserving_declarations_attributes_and_markup() {
        let input = "<?xml version='1.0'?><root xmlns:n='urn:test' z='>' a=\"&amp;\"><!--keep--><?task go?><n:items><n:item/><n:item>value &amp; &#65;</n:item></n:items><data><![CDATA[<raw>]]></data></root><!--after-->";
        let expected = "<?xml version='1.0'?>\n<root xmlns:n='urn:test' z='>' a=\"&amp;\">\n  <!--keep-->\n  <?task go?>\n  <n:items>\n    <n:item/>\n    <n:item>value &amp; &#65;</n:item>\n  </n:items>\n  <data><![CDATA[<raw>]]></data>\n</root>\n<!--after-->";
        let output = format_body(input, BodyFormat::Xml, 2).unwrap();
        assert_eq!(output, expected);
        assert_eq!(format_body(&output, BodyFormat::Xml, 2).unwrap(), output);
    }

    #[test]
    fn preserves_mixed_content_cdata_and_explicit_whitespace() {
        for content in [
            "<p>Hello <b> world </b> !</p>",
            "<p><![CDATA[ ]]><b/> </p>",
            "<p> &amp; <b/> text</p>",
            "<p> &#32; <b/> </p>",
            "<p xml:space='preserve'>  <b><i/></b>\n</p>",
        ] {
            let input = format!("<root>{content}<other/></root>");
            assert_eq!(
                format_body(&input, BodyFormat::Xml, 2).unwrap(),
                format!("<root>\n  {content}\n  <other/>\n</root>")
            );
        }
    }

    #[test]
    fn detects_formats_for_plain_text_and_rejects_unrecognized_content() {
        assert_eq!(
            format_body("{\"a\":1}", BodyFormat::Auto, 2).unwrap(),
            "{\n  \"a\": 1\n}"
        );
        assert_eq!(
            format_body("<root><child/></root>", BodyFormat::Auto, 4).unwrap(),
            "<root>\n    <child/>\n</root>"
        );
        assert_matches!(
            format_body("arbitrary plain text", BodyFormat::Auto, 2),
            Err(FormatError::UnsupportedText)
        );
        assert_matches!(
            format_body("<root><broken></root>", BodyFormat::Auto, 2),
            Err(FormatError::Xml(_))
        );
    }

    #[test]
    fn rejects_malformed_xml_and_limits_nested_formatting() {
        for text in [
            "",
            "<root>",
            "<root><a></root>",
            "<a/><b/>",
            "<root a='1' a='2'/>",
            "<root>&unknown;</root>",
        ] {
            assert_matches!(
                format_body(text, BodyFormat::Xml, 2),
                Err(FormatError::Xml(_)),
                "accepted {text:?}"
            );
        }
        let input = format!(
            "{}<leaf/>{}",
            "<e>".repeat(XML_FORMAT_MAX_DEPTH),
            "</e>".repeat(XML_FORMAT_MAX_DEPTH)
        );
        assert_matches!(
            format_body(&input, BodyFormat::Xml, 2),
            Err(FormatError::XmlNestingLimit)
        );
    }
}
