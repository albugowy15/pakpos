//! Editable key-value and multipart row models plus the shared scrollable
//! list container used by Params, Headers, Form URL Encoded, and Multipart tabs.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, Subscription, Window,
    component::{
        button::Button,
        input::InputState,
        list::ListState,
        scroll::{Scrollable, ScrollableElement as _, Scrollbar},
        select::{SearchableVec, SelectItem, SelectState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};
use pakpos::models::KeyValue;

use crate::app::{
    store::WorkspaceStore,
    views::editor::variables::{VariableCompletionDelegate, content_with_variable_tokens},
};

use super::RequestPaneView;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum MultipartKind {
    #[default]
    Text,
    File,
}

impl MultipartKind {
    pub(super) const fn value_placeholder(self) -> &'static str {
        match self {
            Self::Text => "Text value",
            Self::File => "File path",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MultipartKindChoice(pub(super) MultipartKind);

impl SelectItem for MultipartKindChoice {
    type Value = MultipartKind;

    fn title(&self) -> SharedString {
        match self.0 {
            MultipartKind::Text => "Text".into(),
            MultipartKind::File => "File".into(),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

pub(super) struct KeyValueRow {
    pub(super) id: usize,
    pub(super) enabled: bool,
    pub(super) name: Entity<InputState>,
    pub(super) name_completion: Entity<ListState<VariableCompletionDelegate>>,
    pub(super) value: Entity<InputState>,
    pub(super) value_completion: Entity<ListState<VariableCompletionDelegate>>,
    _subscriptions: [Subscription; 2],
}

impl KeyValueRow {
    pub(super) fn new(
        id: usize,
        enabled: bool,
        placeholders: (&'static str, &'static str),
        initial: (&str, &str),
        store: &Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<RequestPaneView>,
    ) -> Self {
        let (name_placeholder, value_placeholder) = placeholders;
        let (name_text, value_text) = initial;
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(name_placeholder);
            if !name_text.is_empty() {
                input.set_value(content_with_variable_tokens(name_text), window, cx);
            }
            input
        });
        let value = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(value_placeholder);
            if !value_text.is_empty() {
                input.set_value(content_with_variable_tokens(value_text), window, cx);
            }
            input
        });
        let weak_store = store.downgrade();
        let name_completion = cx.new(|cx| {
            ListState::new(
                VariableCompletionDelegate::new(name.downgrade(), weak_store.clone()),
                window,
                cx,
            )
        });
        let value_completion = cx.new(|cx| {
            ListState::new(
                VariableCompletionDelegate::new(value.downgrade(), weak_store),
                window,
                cx,
            )
        });
        let subscriptions = [
            RequestPaneView::subscribe_row_input(&name, window, cx),
            RequestPaneView::subscribe_row_input(&value, window, cx),
        ];
        Self {
            id,
            enabled,
            name,
            name_completion,
            value,
            value_completion,
            _subscriptions: subscriptions,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListTopPadding {
    Standard,
    Compact,
}

pub(super) struct KeyValueListSpec {
    pub(super) scroll_id: &'static str,
    pub(super) row_prefix: &'static str,
    pub(super) enabled_prefix: &'static str,
    pub(super) remove_prefix: &'static str,
    pub(super) add_button_id: &'static str,
    pub(super) add_label: &'static str,
    pub(super) name_placeholder: &'static str,
    pub(super) name_aria: &'static str,
    pub(super) value_aria: &'static str,
    pub(super) enabled_label: &'static str,
    pub(super) remove_label: &'static str,
    pub(super) top_padding: ListTopPadding,
}

pub(super) const PARAMS_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "params-rows-scroll",
    row_prefix: "param-row",
    enabled_prefix: "param-enabled",
    remove_prefix: "param-remove",
    add_button_id: "add-param",
    add_label: "Add param",
    name_placeholder: "Param name",
    name_aria: "Query parameter name",
    value_aria: "Query parameter value",
    enabled_label: "Send this query parameter",
    remove_label: "Remove query parameter",
    top_padding: ListTopPadding::Standard,
};

pub(super) const HEADERS_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "headers-rows-scroll",
    row_prefix: "header-row",
    enabled_prefix: "header-enabled",
    remove_prefix: "header-remove",
    add_button_id: "add-header",
    add_label: "Add header",
    name_placeholder: "Header name",
    name_aria: "Header name",
    value_aria: "Header value",
    enabled_label: "Send this header",
    remove_label: "Remove header",
    top_padding: ListTopPadding::Standard,
};

pub(super) const FORM_SPEC: KeyValueListSpec = KeyValueListSpec {
    scroll_id: "form-rows-scroll",
    row_prefix: "form-row",
    enabled_prefix: "form-enabled",
    remove_prefix: "form-remove",
    add_button_id: "add-form-field",
    add_label: "Add field",
    name_placeholder: "Key",
    name_aria: "Form field key",
    value_aria: "Form field value",
    enabled_label: "Send this form field",
    remove_label: "Remove form field",
    top_padding: ListTopPadding::Compact,
};

pub(super) struct KeyValueList {
    pub(super) spec: &'static KeyValueListSpec,
    pub(super) rows: Vec<KeyValueRow>,
}

impl KeyValueList {
    pub(super) const fn new(spec: &'static KeyValueListSpec) -> Self {
        Self {
            spec,
            rows: Vec::new(),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal row constructor threads UI metadata and owning store"
    )]
    pub(super) fn push_row(
        &mut self,
        id: usize,
        enabled: bool,
        name_text: &str,
        value_text: &str,
        store: &Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<RequestPaneView>,
    ) {
        self.rows.push(KeyValueRow::new(
            id,
            enabled,
            (self.spec.name_placeholder, "Value"),
            (name_text, value_text),
            store,
            window,
            cx,
        ));
    }

    pub(super) fn collect(&self, cx: &App) -> Vec<KeyValue> {
        self.rows
            .iter()
            .map(|row| KeyValue {
                enabled: row.enabled,
                name: row.name.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
            })
            .collect()
    }
}

pub(super) struct MultipartRow {
    pub(super) row: KeyValueRow,
    pub(super) kind_select: Entity<SelectState<SearchableVec<MultipartKindChoice>>>,
    pub(super) _kind_sub: Subscription,
}

impl MultipartRow {
    pub(super) fn kind(&self, cx: &App) -> MultipartKind {
        self.kind_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_default()
    }
}

pub(super) fn render_key_value_list<R>(
    scroll_id: &'static str,
    top_padding: ListTopPadding,
    header: Option<AnyElement>,
    rows: impl IntoIterator<Item = R>,
    add_button: Button,
) -> Scrollable<Div>
where
    R: IntoElement,
{
    let mut rows = rows.into_iter().peekable();
    let has_rows = rows.peek().is_some();
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .id(scroll_id)
        .child(
            div().w_full().pr(Scrollbar::width()).child(
                v_flex()
                    .w_full()
                    .px_3()
                    .pb_3()
                    .map(|el| match top_padding {
                        ListTopPadding::Standard => el.pt_3(),
                        ListTopPadding::Compact => el.pt_1(),
                    })
                    .gap_2()
                    .children(header)
                    .children(rows)
                    .child(
                        gpui_kit::component::h_flex()
                            .when(has_rows, gpui_kit::Styled::pt_1)
                            .child(add_button),
                    ),
            ),
        )
}
