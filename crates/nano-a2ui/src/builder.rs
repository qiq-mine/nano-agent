//! Fluent builder for A2UI surfaces.
//!
//! Deterministic code (nodes, tool handlers) should prefer building messages
//! with [`SurfaceBuilder`] over hand-writing JSON: it keeps the flat
//! component list consistent and generates the `{"@path": ...}` bindings
//! that connect components to the surface data model.

use serde_json::{Map, Value, json};

use crate::catalog::{BASIC_CATALOG_ID, EXTENDED_CATALOG_ID};
use crate::messages::{AgentMessage, Component, CreateSurface};

/// Builds a data binding `{"@path": path}`.
pub fn data_path(path: impl Into<String>) -> Value {
    json!({ "@path": path.into() })
}

/// Builds an `action.event` property value for an interactive component.
pub fn event_action(name: impl Into<String>, context: Map<String, Value>) -> Value {
    json!({
        "event": {
            "name": name.into(),
            "context": context,
        }
    })
}

/// Creates a component with the given id, type, and properties.
pub fn component(
    id: impl Into<String>,
    kind: impl Into<String>,
    props: &[(&str, Value)],
) -> Component {
    let mut component = Component::new(id, kind);
    for (key, value) in props {
        component = component.with(*key, value.clone());
    }
    component
}

/// One option in a [`SurfaceBuilder::choice_picker`] component.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceOption {
    /// Display label (literal or `{"@path": ...}` binding).
    pub label: Value,
    /// Stable value returned when this option is selected.
    pub value: String,
}

impl ChoiceOption {
    /// Creates an option from a literal/bound label and stable value.
    pub fn new(label: impl Into<Value>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// Highlight class for one [`DiffLine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    /// Unchanged context line.
    Unchanged,
    /// Content added by the rewrite.
    Added,
    /// Content removed by the rewrite.
    Removed,
    /// Content filled in from earlier conversation context (`from_ctx`).
    FromContext,
}

impl DiffKind {
    /// Wire value used by the extended catalog `Diff` component.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::FromContext => "from_ctx",
        }
    }
}

/// One line in a [`SurfaceBuilder::diff`] card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    /// Line text.
    pub text: String,
    /// Highlight class for this line.
    pub kind: DiffKind,
}

impl DiffLine {
    /// Creates a diff line.
    pub fn new(text: impl Into<String>, kind: DiffKind) -> Self {
        Self {
            text: text.into(),
            kind,
        }
    }
}

/// Accumulates components and a data model for one surface.
#[derive(Clone, Debug, Default)]
pub struct SurfaceBuilder {
    surface_id: String,
    catalog_id: Option<String>,
    send_data_model: bool,
    components: Vec<Component>,
    data_model: Map<String, Value>,
}

impl SurfaceBuilder {
    /// Starts a surface with the given id (unique per renderer conversation).
    pub fn new(surface_id: impl Into<String>) -> Self {
        Self {
            surface_id: surface_id.into(),
            ..Self::default()
        }
    }

    /// Sets the default catalog id; defaults to the basic catalog.
    pub fn catalog(mut self, catalog_id: impl Into<String>) -> Self {
        self.catalog_id = Some(catalog_id.into());
        self
    }

    /// Uses the official basic catalog id.
    pub fn basic_catalog(self) -> Self {
        self.catalog(BASIC_CATALOG_ID)
    }

    /// Uses nano-harness's extended catalog (basic plus `Diff`).
    pub fn extended_catalog(self) -> Self {
        self.catalog(EXTENDED_CATALOG_ID)
    }

    /// Requests full data-model sync back to the agent on later messages.
    pub fn send_data_model(mut self, send: bool) -> Self {
        self.send_data_model = send;
        self
    }

    /// Appends one flat component definition.
    pub fn component(mut self, component: Component) -> Self {
        self.components.push(component);
        self
    }

    /// Appends a `Column` containing `children` ids.
    pub fn column(self, id: impl Into<String>, children: Vec<String>) -> Self {
        self.component(component(
            id,
            "Column",
            &[(
                "children",
                Value::Array(children.into_iter().map(Value::String).collect()),
            )],
        ))
    }

    /// Appends a `Row` containing `children` ids.
    pub fn row(self, id: impl Into<String>, children: Vec<String>) -> Self {
        self.component(component(
            id,
            "Row",
            &[(
                "children",
                Value::Array(children.into_iter().map(Value::String).collect()),
            )],
        ))
    }

    /// Appends a `Card` wrapping one child id.
    pub fn card(self, id: impl Into<String>, child: impl Into<String>) -> Self {
        self.component(component(id, "Card", &[("child", json!(child.into()))]))
    }

    /// Appends a `Text` with a literal or `{"@path": ...}` value.
    pub fn text(self, id: impl Into<String>, text: impl Into<Value>) -> Self {
        self.component(component(id, "Text", &[("text", text.into())]))
    }

    /// Appends a `Button` whose child is a label component id; clicking it
    /// sends `action_name` with the resolved `context` back to the agent.
    pub fn button(
        self,
        id: impl Into<String>,
        child: impl Into<String>,
        action_name: impl Into<String>,
        context: Map<String, Value>,
    ) -> Self {
        self.component(
            Component::new(id, "Button")
                .with("child", child.into())
                .with("action", event_action(action_name, context)),
        )
    }

    /// Appends a `TextField` bound to a data-model path.
    pub fn text_field(self, id: impl Into<String>, label: impl Into<Value>, path: &str) -> Self {
        self.component(
            Component::new(id, "TextField")
                .with("label", label.into())
                .with("value", data_path(path.to_owned())),
        )
    }

    /// Appends a mutually-exclusive `ChoicePicker`.
    ///
    /// `value` is normally `data_path("/some/path")` (or a literal value);
    /// the selected stable option value is returned in the action/surface
    /// data model.
    pub fn choice_picker(
        self,
        id: impl Into<String>,
        label: impl Into<Value>,
        options: Vec<ChoiceOption>,
        value: impl Into<Value>,
    ) -> Self {
        self.choice_picker_with_variant(id, label, options, value, "mutuallyExclusive")
    }

    /// Appends a multi-select `ChoicePicker` (`variant: multipleSelection`).
    pub fn multiple_choice_picker(
        self,
        id: impl Into<String>,
        label: impl Into<Value>,
        options: Vec<ChoiceOption>,
        value: impl Into<Value>,
    ) -> Self {
        self.choice_picker_with_variant(id, label, options, value, "multipleSelection")
    }

    fn choice_picker_with_variant(
        self,
        id: impl Into<String>,
        label: impl Into<Value>,
        options: Vec<ChoiceOption>,
        value: impl Into<Value>,
        variant: &str,
    ) -> Self {
        let options: Vec<Value> = options
            .into_iter()
            .map(|option| json!({ "label": option.label, "value": option.value }))
            .collect();
        self.component(
            Component::new(id, "ChoicePicker")
                .with("label", label.into())
                .with("variant", variant)
                .with("options", Value::Array(options))
                .with("value", value.into()),
        )
    }

    /// Appends a `DateTimeInput` bound to a data-model path.
    pub fn date_time_input(
        self,
        id: impl Into<String>,
        label: impl Into<Value>,
        path: &str,
        enable_date: bool,
        enable_time: bool,
    ) -> Self {
        self.component(
            Component::new(id, "DateTimeInput")
                .with("label", label.into())
                .with("value", data_path(path.to_owned()))
                .with("enableDate", enable_date)
                .with("enableTime", enable_time),
        )
    }

    /// Appends a date-only `DateTimeInput` (`enableDate: true`).
    pub fn date_input(self, id: impl Into<String>, label: impl Into<Value>, path: &str) -> Self {
        self.date_time_input(id, label, path, true, false)
    }

    /// Appends a time-only `DateTimeInput` (`enableTime: true`).
    pub fn time_input(self, id: impl Into<String>, label: impl Into<Value>, path: &str) -> Self {
        self.date_time_input(id, label, path, false, true)
    }

    /// Appends a date range composed from a `Row` and two date-only
    /// `DateTimeInput` components (`start_label`/`end_label` are `Start`/`End`).
    ///
    /// The wrapper `Row` has id `id` and children `start_id` and `end_id`,
    /// so callers reference `id` from their parent layout. Use [`date_input`]
    /// directly when custom labels or layout are needed.
    ///
    /// [`date_input`]: SurfaceBuilder::date_input
    pub fn date_range(
        self,
        id: impl Into<String>,
        start_id: impl Into<String>,
        end_id: impl Into<String>,
        start_path: &str,
        end_path: &str,
    ) -> Self {
        let id = id.into();
        let start_id = start_id.into();
        let end_id = end_id.into();
        self.row(id, vec![start_id.clone(), end_id.clone()])
            .date_input(start_id, "Start", start_path)
            .date_input(end_id, "End", end_path)
    }

    /// Appends an extended-catalog `Diff` component carrying rewrite lines
    /// with `unchanged` / `added` / `removed` / `from_ctx` highlight kinds.
    ///
    /// Call [`extended_catalog`](Self::extended_catalog) on the builder so
    /// the surface declares [`EXTENDED_CATALOG_ID`].
    pub fn diff(self, id: impl Into<String>, lines: Vec<DiffLine>) -> Self {
        let lines: Vec<Value> = lines
            .into_iter()
            .map(|line| json!({ "text": line.text, "kind": line.kind.as_str() }))
            .collect();
        self.component(Component::new(id, "Diff").with("lines", Value::Array(lines)))
    }

    /// Sets one top-level data-model entry.
    pub fn data(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.data_model.insert(key.into(), value.into());
        self
    }

    /// Replaces the whole accumulated data model.
    pub fn data_model(mut self, value: impl Into<Value>) -> Self {
        if let Value::Object(map) = value.into() {
            self.data_model = map;
        }
        self
    }

    /// The flat component list accumulated so far.
    pub fn components(&self) -> &[Component] {
        &self.components
    }

    /// The surface id.
    pub fn surface_id(&self) -> &str {
        &self.surface_id
    }

    /// Builds a `createSurface` message carrying components and data inline
    /// (v1.0 single-message surface creation).
    pub fn create_surface(&self) -> AgentMessage {
        AgentMessage::CreateSurface(CreateSurface {
            surface_id: self.surface_id.clone(),
            catalog_id: self
                .catalog_id
                .clone()
                .or_else(|| (!self.components.is_empty()).then(|| BASIC_CATALOG_ID.to_owned())),
            send_data_model: self.send_data_model,
            components: self.components.clone(),
            data_model: (!self.data_model.is_empty())
                .then(|| Value::Object(self.data_model.clone())),
            metadata: None,
        })
    }

    /// Builds an `updateComponents` message with the accumulated components.
    pub fn update_components(&self) -> AgentMessage {
        AgentMessage::update_components(self.surface_id.clone(), self.components.clone())
    }

    /// Builds a whole-model `updateDataModel` message from accumulated data.
    pub fn update_data_model(&self) -> AgentMessage {
        AgentMessage::update_data_model(
            self.surface_id.clone(),
            Value::Object(self.data_model.clone()),
        )
    }

    /// Builds a `deleteSurface` message for this surface.
    pub fn delete_surface(&self) -> AgentMessage {
        AgentMessage::delete_surface(self.surface_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;

    fn approval_surface() -> SurfaceBuilder {
        SurfaceBuilder::new("approval:deploy")
            .basic_catalog()
            .send_data_model(true)
            .column("root", vec!["title".into(), "approve_btn".into()])
            .text("title", "Approve deployment?")
            .text("approve_btn_label", "Approve")
            .button(
                "approve_btn",
                "approve_btn_label",
                "approve",
                json!({ "approved": true })
                    .as_object()
                    .expect("object")
                    .clone(),
            )
            .data("prompt", "deploy main to production")
    }

    #[test]
    fn builds_flat_create_surface() {
        let surface = approval_surface();
        let message = surface.create_surface();
        let encoded = serde_json::to_value(&message).expect("serialize");
        let create = &encoded["createSurface"];
        assert_eq!(create["surfaceId"], json!("approval:deploy"));
        assert_eq!(create["sendDataModel"], json!(true));
        assert_eq!(
            create["dataModel"]["prompt"],
            json!("deploy main to production")
        );
        let components = create["components"].as_array().expect("components");
        // Flat adjacency list: every entry is a sibling object with id+component.
        assert_eq!(components.len(), 4);
        assert_eq!(components[0]["id"], json!("root"));
        assert_eq!(components[0]["component"], json!("Column"));
        assert_eq!(components[0]["children"], json!(["title", "approve_btn"]));
        assert_eq!(components[3]["action"]["event"]["name"], json!("approve"));
        assert_eq!(
            components[3]["action"]["event"]["context"]["approved"],
            json!(true)
        );
        // The builder output passes catalog validation.
        Catalog::basic()
            .validate_message(&message)
            .expect("basic catalog accepts builder output");
    }

    #[test]
    fn builds_form_date_range_and_diff_components() {
        let surface = SurfaceBuilder::new("intake:form")
            .extended_catalog()
            .column(
                "root",
                vec![
                    "range".into(),
                    "scope".into(),
                    "targets".into(),
                    "when".into(),
                    "diff".into(),
                ],
            )
            .date_range(
                "range",
                "range_start",
                "range_end",
                "/time/from",
                "/time/to",
            )
            .choice_picker(
                "scope",
                "Scope",
                vec![
                    ChoiceOption::new("Core", "core"),
                    ChoiceOption::new("CLI", "cli"),
                ],
                data_path("/scope"),
            )
            .multiple_choice_picker(
                "targets",
                "Targets",
                vec![ChoiceOption::new("A", "a")],
                data_path("/targets"),
            )
            .date_input("when", "When", "/when")
            .diff(
                "diff",
                vec![
                    DiffLine::new("same", DiffKind::Unchanged),
                    DiffLine::new("added", DiffKind::Added),
                    DiffLine::new("removed", DiffKind::Removed),
                    DiffLine::new("ctx", DiffKind::FromContext),
                ],
            )
            .data("time", json!({ "from": "", "to": "" }))
            .data("scope", json!(""))
            .data("targets", json!([]));
        let message = surface.create_surface();
        let encoded = serde_json::to_value(&message).expect("serialize");
        let create = &encoded["createSurface"];
        assert_eq!(
            create["catalogId"],
            json!(crate::catalog::EXTENDED_CATALOG_ID)
        );
        let components = create["components"].as_array().expect("components");
        let by_id = |id: &str| {
            components
                .iter()
                .find(|component| component["id"] == json!(id))
                .expect("component id")
        };

        let range = by_id("range");
        assert_eq!(range["component"], json!("Row"));
        assert_eq!(range["children"], json!(["range_start", "range_end"]));
        let start = by_id("range_start");
        assert_eq!(start["component"], json!("DateTimeInput"));
        assert_eq!(start["enableDate"], json!(true));
        assert_eq!(start["enableTime"], json!(false));
        assert_eq!(start["value"], json!({ "@path": "/time/from" }));
        let end = by_id("range_end");
        assert_eq!(end["value"], json!({ "@path": "/time/to" }));

        let picker = by_id("scope");
        assert_eq!(picker["component"], json!("ChoicePicker"));
        assert_eq!(picker["variant"], json!("mutuallyExclusive"));
        assert_eq!(
            picker["options"],
            json!([
                { "label": "Core", "value": "core" },
                { "label": "CLI", "value": "cli" }
            ])
        );
        assert_eq!(picker["value"], json!({ "@path": "/scope" }));
        assert_eq!(by_id("targets")["variant"], json!("multipleSelection"));
        assert_eq!(by_id("when")["enableDate"], json!(true));
        assert_eq!(by_id("when")["enableTime"], json!(false));

        let diff = by_id("diff");
        assert_eq!(diff["component"], json!("Diff"));
        assert_eq!(diff["lines"][1]["kind"], json!("added"));
        assert_eq!(diff["lines"][3]["kind"], json!("from_ctx"));

        crate::catalog::Catalog::extended()
            .validate_message(&message)
            .expect("extended catalog accepts builder output");
    }

    #[test]
    fn time_input_sets_time_flags() {
        let surface = SurfaceBuilder::new("s")
            .basic_catalog()
            .time_input("root", "Time", "/time");
        let message = surface.create_surface();
        let encoded = serde_json::to_value(&message).expect("serialize");
        let component = &encoded["createSurface"]["components"][0];
        assert_eq!(component["component"], json!("DateTimeInput"));
        assert_eq!(component["enableDate"], json!(false));
        assert_eq!(component["enableTime"], json!(true));
        Catalog::basic()
            .validate_message(&message)
            .expect("valid time input");
    }

    #[test]
    fn data_path_and_updates() {
        let surface = SurfaceBuilder::new("s")
            .text("root", data_path("/status"))
            .data("status", "running");
        let encoded = serde_json::to_value(surface.update_components()).expect("serialize");
        assert_eq!(
            encoded["updateComponents"]["components"][0]["text"],
            json!({ "@path": "/status" })
        );
        let encoded = serde_json::to_value(surface.update_data_model()).expect("serialize");
        assert_eq!(
            encoded["updateDataModel"]["value"],
            json!({ "status": "running" })
        );
        let encoded = serde_json::to_value(surface.delete_surface()).expect("serialize");
        assert_eq!(encoded["deleteSurface"]["surfaceId"], json!("s"));
    }
}
