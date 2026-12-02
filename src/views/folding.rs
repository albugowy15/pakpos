//! Language-aware code folding for GPUI source editors.
//!
//! Supplies fold candidates for JSON (`{}` and `[]`), XML/HTML tags, CSS/JS
//! blocks, and plain-text indentation while preserving `gpui-kit`'s `syntect`
//! syntax highlighting. Also provides keyboard/context-menu fold commands and
//! a clickable inline fold placeholder (`⋯`).

use std::{cmp::Reverse, rc::Rc, time::Duration};

use gpui_kit::{
    App, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, Styled as _, Task, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        input::{Copy, Cut, EditorState, FoldRange, Paste, Position, Search, SelectAll},
        native_menu::NativeMenu,
    },
    div,
};
use pakpos::config::EDITOR_TAB_WIDTH;

use crate::views::{FoldAll, FoldSection, UnfoldAll, UnfoldSection};

/// Documents up to this byte size compute fold ranges synchronously; larger
/// documents compute on GPUI's background executor with a short debounce.
const SYNC_FOLD_MAX_BYTES: usize = 64 * 1024;
const ASYNC_FOLD_DEBOUNCE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, PartialEq, Eq)]
enum BracketDialect {
    Json,
    ScriptOrStyle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkupDialect {
    Xml,
    Html,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LargeDocTiming {
    Immediate,
    Debounced,
}

/// Feature flags selecting which groups appear in an editor context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EditorMenuOptions {
    pub(crate) editable: bool,
    pub(crate) searchable: bool,
    pub(crate) foldable: bool,
}

impl EditorMenuOptions {
    pub(crate) const REQUEST_BODY: Self = Self {
        editable: true,
        searchable: false,
        foldable: true,
    };

    pub(crate) const RESPONSE_BODY: Self = Self {
        editable: false,
        searchable: true,
        foldable: true,
    };
}

/// Computes normalized [`FoldRange`] candidates for `text` in `language`.
///
/// Every returned range satisfies `start_line + 2 <= end_line < line_count` so
/// folding hides `start_line + 1 ..= end_line - 1` (at least one line) while
/// keeping `start_line` and `end_line` visible and in-bounds for `EditorState`.
pub(crate) fn fold_ranges_for_text(text: &str, language: &str) -> Vec<FoldRange> {
    let line_count = text.bytes().filter(|&b| b == b'\n').count() + 1;
    if line_count < 3 {
        return Vec::new();
    }

    let mut raw = if language.eq_ignore_ascii_case("json") || language.eq_ignore_ascii_case("jsonc")
    {
        bracket_ranges(text, BracketDialect::Json)
    } else if language.eq_ignore_ascii_case("xml") {
        markup_tag_ranges(text, MarkupDialect::Xml)
    } else if language.eq_ignore_ascii_case("html") {
        markup_tag_ranges(text, MarkupDialect::Html)
    } else if language.eq_ignore_ascii_case("css")
        || language.eq_ignore_ascii_case("javascript")
        || language.eq_ignore_ascii_case("js")
    {
        bracket_ranges(text, BracketDialect::ScriptOrStyle)
    } else {
        indentation_ranges(text, line_count)
    };

    raw.retain(|range| range.end_line >= range.start_line + 2 && range.end_line < line_count);
    // A gutter row can represent only one fold range; keep the outermost range
    // when multiple regions open on the same line.
    raw.sort_unstable_by_key(|range| (range.start_line, Reverse(range.end_line)));
    raw.dedup_by_key(|range| range.start_line);
    raw
}

fn bracket_ranges(text: &str, dialect: BracketDialect) -> Vec<FoldRange> {
    let supports_comments_and_alt_quotes = dialect == BracketDialect::ScriptOrStyle;
    let mut ranges = Vec::new();
    let mut stack = Vec::new();
    let mut chars = text.chars().peekable();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut line = 0usize;

    while let Some(ch) = chars.next() {
        if ch == '\n' {
            line += 1;
            in_line_comment = false;
            continue;
        }
        if in_line_comment {
            continue;
        }
        if in_block_comment {
            if ch == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block_comment = false;
            }
            continue;
        }
        if let Some(open_quote) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open_quote {
                quote = None;
            }
            continue;
        }
        match ch {
            '/' if supports_comments_and_alt_quotes && chars.peek() == Some(&'/') => {
                chars.next();
                in_line_comment = true;
            }
            '/' if supports_comments_and_alt_quotes && chars.peek() == Some(&'*') => {
                chars.next();
                in_block_comment = true;
            }
            '"' => quote = Some('"'),
            '\'' | '`' if supports_comments_and_alt_quotes => quote = Some(ch),
            '{' | '[' => stack.push((ch, line)),
            '}' | ']' => {
                if let Some((open, start)) = stack.pop() {
                    if matches!((open, ch), ('{', '}') | ('[', ']')) {
                        if line >= start + 2 {
                            ranges.push(FoldRange::new(start, line));
                        }
                    } else {
                        stack.clear();
                    }
                }
            }
            _ => {}
        }
    }
    ranges
}

fn markup_tag_ranges(text: &str, dialect: MarkupDialect) -> Vec<FoldRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<(&str, usize)> = Vec::new();
    let mut rest = text;
    let mut line = 0usize;

    while let Some(offset) = rest.find('<') {
        line += count_newlines(&rest[..offset]);
        rest = &rest[offset..];

        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                break;
            };
            line += count_newlines(&rest[..end + 3]);
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let Some(end) = rest.find("]]>") else {
                break;
            };
            line += count_newlines(&rest[..end + 3]);
            rest = &rest[end + 3..];
            continue;
        }
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                break;
            };
            line += count_newlines(&rest[..end + 2]);
            rest = &rest[end + 2..];
            continue;
        }

        let Some(end) = find_tag_end(rest) else {
            break;
        };
        let tag = &rest[..=end];
        let start_line = line;
        line += count_newlines(tag);
        rest = &rest[end + 1..];

        if tag.starts_with("<!") {
            continue;
        }
        let closing = tag.starts_with("</");
        let name = tag[if closing { 2 } else { 1 }..]
            .split(|ch: char| ch.is_whitespace() || ch == '/' || ch == '>')
            .next()
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }

        if closing {
            let matched = stack.iter().rposition(|&(open_name, _)| match dialect {
                MarkupDialect::Html => open_name.eq_ignore_ascii_case(name),
                MarkupDialect::Xml => open_name == name,
            });
            if let Some(pos) = matched {
                let (_, open_line) = stack.remove(pos);
                stack.truncate(pos);
                if line >= open_line + 2 {
                    ranges.push(FoldRange::new(open_line, line));
                }
            }
        } else {
            let self_closing = tag.trim_end_matches('>').trim_end().ends_with('/');
            if !self_closing && (dialect == MarkupDialect::Xml || !is_html_void_tag(name)) {
                stack.push((name, start_line));
            }
        }
    }
    ranges
}

fn find_tag_end(tag_start: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (ix, byte) in tag_start.bytes().enumerate().skip(1) {
        match quote {
            Some(q) if byte == q => quote = None,
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(ix),
            Some(_) | None => {}
        }
    }
    None
}

fn is_html_void_tag(name: &str) -> bool {
    const VOID_TAGS: [&str; 14] = [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    VOID_TAGS
        .iter()
        .any(|void_tag| name.eq_ignore_ascii_case(void_tag))
}

fn indentation_ranges(text: &str, line_count: usize) -> Vec<FoldRange> {
    let mut ranges = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut previous: Option<(usize, usize)> = None;

    let push_section = |ranges: &mut Vec<FoldRange>, start: usize, last_child: usize| {
        // FoldMap keeps both `start_line` and `end_line` visible and hides
        // `start_line + 1 ..= end_line - 1`. Advancing `end_line` to the line
        // following `last_child` (when one exists) hides the entire indented
        // block while leaving the next sibling/blank line visible.
        let end_line = if last_child + 1 < line_count {
            last_child + 1
        } else {
            last_child
        };
        if end_line >= start + 2 && end_line < line_count {
            ranges.push(FoldRange::new(start, end_line));
        }
    };

    for (line, content) in text.lines().enumerate() {
        if content.trim().is_empty() {
            continue;
        }
        let indent: usize = content
            .chars()
            .take_while(|ch| ch.is_whitespace())
            .map(|ch| if ch == '\t' { EDITOR_TAB_WIDTH } else { 1 })
            .sum();

        if let Some((prev_line, prev_indent)) = previous {
            while let Some(&(header_indent, start)) = stack.last() {
                if indent > header_indent {
                    break;
                }
                stack.pop();
                push_section(&mut ranges, start, prev_line);
            }
            if indent > prev_indent {
                stack.push((prev_indent, prev_line));
            }
        }
        previous = Some((line, indent));
    }

    if let Some((last_non_empty, _)) = previous {
        for (_, start) in stack {
            push_section(&mut ranges, start, last_non_empty);
        }
    }

    ranges
}

fn count_newlines(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

/// Inline clickable fold placeholder (`⋯`) rendered using theme tokens.
#[derive(IntoElement)]
struct FoldPlaceholder;

impl RenderOnce for FoldPlaceholder {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .ml_1()
            .px_1()
            .rounded(theme.radius_tokens().sm)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child("⋯")
    }
}

/// Installs Pakpos's clickable inline fold placeholder (`⋯`) on an editor.
pub(crate) fn configure_foldable_editor(editor: &mut EditorState, cx: &mut Context<EditorState>) {
    editor.set_fold_placeholder_renderer(
        Some(Rc::new(|_line| FoldPlaceholder.into_any_element())),
        cx,
    );
}

/// Keeps custom language-aware fold candidates synchronized with an
/// [`EditorState`], including after initial render (`_pending_update`) and
/// after `syntect`'s asynchronous background highlight pass on large documents.
pub(crate) struct FoldSync {
    editor: Entity<EditorState>,
    desired: Vec<FoldRange>,
    needs_post_render_sync: bool,
    generation: u64,
    task: Option<Task<()>>,
}

impl FoldSync {
    pub(crate) const fn new(editor: Entity<EditorState>) -> Self {
        Self {
            editor,
            desired: Vec::new(),
            needs_post_render_sync: true,
            generation: 0,
            task: None,
        }
    }

    /// Recomputes and applies fold candidates immediately (or on a background
    /// task for large documents), and flags a post-render re-check so
    /// `EditorState`'s initial `_pending_update` pass cannot overwrite them.
    pub(crate) fn refresh_after_programmatic_update<V: 'static>(
        &mut self,
        get_sync: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        self.needs_post_render_sync = true;
        self.recompute(LargeDocTiming::Immediate, get_sync, cx);
    }

    /// Recomputes fold candidates after a user edit (`InputEvent::Change`).
    pub(crate) fn refresh_after_edit<V: 'static>(
        &mut self,
        get_sync: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        self.recompute(LargeDocTiming::Debounced, get_sync, cx);
    }

    /// Re-applies cached candidates if `EditorState`'s built-in highlighter
    /// overwrote them (for instance after a debounced large-file highlight pass).
    pub(crate) fn enforce_cached_candidates(&self, cx: &mut App) {
        if self.task.is_some() {
            return;
        }
        let matches = self.editor.read(cx).fold_candidates() == self.desired.as_slice();
        if !matches {
            let candidates = self.desired.clone();
            self.editor.update(cx, |editor, cx| {
                editor.apply_highlighter_fold_candidates(candidates, cx);
            });
        }
    }

    /// Schedules a single post-render check when a programmatic update ran
    /// `EditorState::reset_lsp_state` (`_pending_update = true`).
    pub(crate) fn schedule_post_render_if_needed<V: 'static>(
        &mut self,
        get_sync: fn(&mut V) -> &mut Self,
        window: &Window,
        cx: &mut Context<V>,
    ) {
        if !self.needs_post_render_sync {
            return;
        }
        self.needs_post_render_sync = false;
        let weak = cx.entity().downgrade();
        window.defer(cx, move |_, cx| {
            let _ = weak.update(cx, |view, cx| {
                get_sync(view).enforce_cached_candidates(cx);
            });
        });
    }

    fn recompute<V: 'static>(
        &mut self,
        large_doc_timing: LargeDocTiming,
        get_sync: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        let (text_len, language, value) = {
            let state = self.editor.read(cx);
            let len = state.text().len();
            let language = state.language_name();
            let value = state.value();
            (len, language, value)
        };

        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        if text_len <= SYNC_FOLD_MAX_BYTES {
            self.task = None;
            let desired = fold_ranges_for_text(&value, &language);
            self.desired = desired;
            self.enforce_cached_candidates(cx);
            return;
        }

        self.task = Some(cx.spawn(async move |view, cx| {
            if large_doc_timing == LargeDocTiming::Debounced {
                cx.background_executor().timer(ASYNC_FOLD_DEBOUNCE).await;
            }
            let computed = cx
                .background_executor()
                .spawn(async move { fold_ranges_for_text(&value, &language) })
                .await;
            let _ = view.update(cx, |view, cx| {
                let sync = get_sync(view);
                if sync.generation != generation {
                    return;
                }
                sync.task = None;
                sync.desired = computed;
                sync.enforce_cached_candidates(cx);
            });
        }));
    }
}

/// Collapses the innermost expanded fold range containing the cursor.
pub(crate) fn fold_section_at_cursor(
    editor: &mut EditorState,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> bool {
    let cursor_line = editor.cursor_position().line as usize;
    let target = editor
        .fold_candidates()
        .iter()
        .copied()
        .filter(|range| {
            range.start_line <= cursor_line
                && cursor_line <= range.end_line
                && !editor.display_map().is_folded_at(range.start_line)
        })
        .min_by_key(|range| (range.end_line - range.start_line, Reverse(range.start_line)));

    let Some(range) = target else {
        return false;
    };

    if cursor_line > range.start_line && cursor_line < range.end_line {
        let start_line = u32::try_from(range.start_line).unwrap_or(u32::MAX);
        editor.set_cursor_position(Position::new(start_line, 0), window, cx);
    }
    editor.set_folded(range.start_line, true, cx)
}

/// Expands the innermost collapsed fold range containing the cursor.
pub(crate) fn unfold_section_at_cursor(
    editor: &mut EditorState,
    cx: &mut Context<EditorState>,
) -> bool {
    let cursor_pos = editor.cursor_position();
    if editor.unfold_at(cursor_pos, cx) {
        return true;
    }

    let cursor_line = cursor_pos.line as usize;
    let target = editor
        .display_map()
        .folded_ranges()
        .iter()
        .copied()
        .filter(|range| range.start_line <= cursor_line && cursor_line <= range.end_line)
        .min_by_key(|range| (range.end_line - range.start_line, Reverse(range.start_line)));

    let Some(range) = target else {
        return false;
    };
    editor.set_folded(range.start_line, false, cx)
}

/// Collapses every fold candidate in `editor`, keeping the cursor on a visible line.
pub(crate) fn fold_all_sections(
    editor: &mut EditorState,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let cursor_line = editor.cursor_position().line as usize;
    let outermost_covering = editor
        .fold_candidates()
        .iter()
        .copied()
        .filter(|range| cursor_line > range.start_line && cursor_line < range.end_line)
        .min_by_key(|range| range.start_line);

    if let Some(range) = outermost_covering {
        let start_line = u32::try_from(range.start_line).unwrap_or(u32::MAX);
        editor.set_cursor_position(Position::new(start_line, 0), window, cx);
    }
    editor.fold_all(cx);
}

/// Expands every folded range in `editor`.
pub(crate) fn unfold_all_sections(editor: &mut EditorState, cx: &mut Context<EditorState>) {
    editor.unfold_all(cx);
}

/// Attaches Pakpos's fold/unfold GPUI action handlers to an editor container,
/// ignoring actions while a modal dialog is open.
pub(crate) fn attach_fold_actions(container: Div, editor: &Entity<EditorState>) -> Div {
    let fold_editor = editor.clone();
    let unfold_editor = editor.clone();
    let fold_all_editor = editor.clone();
    let unfold_all_editor = editor.clone();
    container
        .on_action(move |_: &FoldSection, window, cx| {
            if !window.has_active_dialog(cx) {
                fold_editor.update(cx, |state, cx| {
                    fold_section_at_cursor(state, window, cx);
                });
            }
        })
        .on_action(move |_: &UnfoldSection, window, cx| {
            if !window.has_active_dialog(cx) {
                unfold_editor.update(cx, |state, cx| {
                    unfold_section_at_cursor(state, cx);
                });
            }
        })
        .on_action(move |_: &FoldAll, window, cx| {
            if !window.has_active_dialog(cx) {
                fold_all_editor.update(cx, |state, cx| {
                    fold_all_sections(state, window, cx);
                });
            }
        })
        .on_action(move |_: &UnfoldAll, window, cx| {
            if !window.has_active_dialog(cx) {
                unfold_all_editor.update(cx, |state, cx| {
                    unfold_all_sections(state, cx);
                });
            }
        })
}

/// Builds Pakpos's editor context menu with clipboard, optional Find, and line
/// folding actions.
pub(crate) fn build_editor_context_menu(
    editor: &Entity<EditorState>,
    options: EditorMenuOptions,
    cx: &App,
) -> NativeMenu {
    let state = editor.read(cx);
    let has_selection = !state.selected_value().is_empty();
    let has_candidates = !state.fold_candidates().is_empty();
    let has_folded = !state.display_map().folded_ranges().is_empty();

    let mut menu = NativeMenu::new();
    if options.editable {
        menu = menu
            .menu_with_disabled("Cut", !has_selection, Box::new(Cut))
            .menu_with_disabled("Copy", !has_selection, Box::new(Copy))
            .menu("Paste", Box::new(Paste));
    } else {
        menu = menu.menu_with_disabled("Copy", !has_selection, Box::new(Copy));
    }

    menu = menu.separator().menu("Select all", Box::new(SelectAll));

    if options.searchable {
        menu = menu.separator().menu("Find…", Box::new(Search));
    }

    if options.foldable {
        menu = menu
            .separator()
            .menu_with_disabled("Collapse section", !has_candidates, Box::new(FoldSection))
            .menu_with_disabled("Expand section", !has_folded, Box::new(UnfoldSection))
            .menu_with_disabled("Collapse all", !has_candidates, Box::new(FoldAll))
            .menu_with_disabled("Expand all", !has_folded, Box::new(UnfoldAll));
    }

    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_folds_objects_and_arrays_and_ignores_brackets_in_strings() {
        let json = "\
{
  \"title\": \"{\\n  [ignored]\",
  \"items\": [
    {
      \"id\": 1
    },
    2
  ]
}";
        assert_eq!(
            fold_ranges_for_text(json, "json"),
            vec![
                FoldRange::new(0, 8),
                FoldRange::new(2, 7),
                FoldRange::new(3, 5),
            ]
        );
    }

    #[test]
    fn json_prefers_outermost_region_when_multiple_open_on_same_line() {
        let json = "[{\n  \"a\": 1\n}\n]";
        assert_eq!(
            fold_ranges_for_text(json, "json"),
            vec![FoldRange::new(0, 3)]
        );
    }

    #[test]
    fn xml_and_html_fold_matching_tags_and_skip_void_comments_and_cdata() {
        let xml = "\
<?xml version=\"1.0\"?>
<!--
  <ignored>
    text
  </ignored>
-->
<root attr=\"a > b\">
  <self-closing />
  <items>
    <![CDATA[
      <not-a-tag>
    ]]>
    <item>
      value
    </item>
  </items>
</root>";
        assert_eq!(
            fold_ranges_for_text(xml, "xml"),
            vec![
                FoldRange::new(6, 16),
                FoldRange::new(8, 15),
                FoldRange::new(12, 14),
            ]
        );

        let html = "\
<!DOCTYPE html>
<html>
  <head>
    <meta charset=\"utf-8\">
    <link rel=\"stylesheet\" href=\"a.css\">
  </head>
  <body>
    <DIV>
      hello<br>
      world
    </div>
  </body>
</html>";
        assert_eq!(
            fold_ranges_for_text(html, "html"),
            vec![
                FoldRange::new(1, 12),
                FoldRange::new(2, 5),
                FoldRange::new(6, 11),
                FoldRange::new(7, 10),
            ]
        );
    }

    #[test]
    fn css_and_javascript_ignore_braces_in_comments_and_strings() {
        let js = "\
function run() {
  // {
  /*
   * }
   */
  const list = [
    \"}\",
    1
  ];
}";
        assert_eq!(
            fold_ranges_for_text(js, "javascript"),
            vec![FoldRange::new(0, 9), FoldRange::new(5, 8)]
        );
    }

    #[test]
    fn plain_text_folds_indented_sections_in_bounds() {
        let text = "\
section A:
  first
  nested:
    deep 1
    deep 2
section B:
  only one
  two";
        assert_eq!(
            fold_ranges_for_text(text, "text"),
            vec![
                FoldRange::new(0, 5),
                FoldRange::new(2, 5),
                FoldRange::new(5, 7),
            ]
        );
    }

    #[test]
    fn two_line_blocks_are_not_emitted_as_fold_candidates() {
        assert_eq!(fold_ranges_for_text("{\n}", "json"), Vec::new());
        assert_eq!(fold_ranges_for_text("<a\n></a>", "xml"), Vec::new());
        assert_eq!(fold_ranges_for_text("a:\n  b", "text"), Vec::new());
    }
}
