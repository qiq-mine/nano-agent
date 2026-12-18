//! Catalog contract: component/function names, prompt instructions,
//! renderer-capability negotiation, and structural validation.
//!
//! A catalog is the shared contract between agent and renderer. This module
//! implements the checks that do not need a JSON Schema engine: known
//! component types, flat-list integrity (unique ids, a `root`, resolvable
//! child references) and `@path` binding syntax. Deep per-component schema
//! validation remains the renderer's job and the LLM prompt's job.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::messages::{AgentMessage, Component, PROTOCOL_VERSION, RendererCapabilities};

/// Catalog id of the official A2UI v1.0 basic catalog.
pub const BASIC_CATALOG_ID: &str =
    "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

/// Component type names in the basic catalog.
pub const BASIC_COMPONENTS: &[&str] = &[
    "Row",
    "Column",
    "List",
    "Card",
    "Tabs",
    "Modal",
    "Divider",
    "Text",
    "Image",
    "Icon",
    "Video",
    "AudioPlayer",
    "Button",
    "TextField",
    "CheckBox",
    "ChoicePicker",
    "Slider",
    "DateTimeInput",
];

/// Function names in the basic catalog.
pub const BASIC_FUNCTIONS: &[&str] = &[
    "formatString",
    "formatNumber",
    "formatCurrency",
    "formatDate",
    "pluralize",
    "required",
    "regex",
    "length",
    "numeric",
    "email",
    "openUrl",
    "and",
    "or",
    "not",
];

/// Error returned when a message violates a catalog or surface structure.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ValidationError {
    /// A component list was empty where at least one was required.
    #[error("surface {surface_id}: component list is empty")]
    EmptyComponents {
        /// Surface whose component list was empty.
        surface_id: String,
    },
    /// A component had no string `id`.
    #[error("surface {surface_id}: component #{index} has no string id")]
    MissingComponentId {
        /// Surface being validated.
        surface_id: String,
        /// Position in the flat list.
        index: usize,
    },
    /// A component had no string `component` type.
    #[error("surface {surface_id}: component {component_id} has no string component type")]
    MissingComponentType {
        /// Surface being validated.
        surface_id: String,
        /// Id of the offending component.
        component_id: String,
    },
    /// Two components shared one id.
    #[error("surface {surface_id}: duplicate component id {component_id}")]
    DuplicateComponentId {
        /// Surface being validated.
        surface_id: String,
        /// Duplicated id.
        component_id: String,
    },
    /// A component type is not declared by the catalog (and carries no
    /// foreign `@catalogId`).
    #[error(
        "surface {surface_id}: component {component_id} uses unknown type {component_type} for catalog {catalog_id}"
    )]
    UnknownComponent {
        /// Surface being validated.
        surface_id: String,
        /// Id of the offending component.
        component_id: String,
        /// Undeclared type name.
        component_type: String,
        /// Catalog that does not declare the type.
        catalog_id: String,
    },
    /// A `createSurface` payload had no `root` component.
    #[error("surface {surface_id}: no component with id \"root\"")]
    MissingRoot {
        /// Surface being validated.
        surface_id: String,
    },
    /// A child reference pointed at a missing component.
    #[error("surface {surface_id}: component {component_id} references missing child {child_id}")]
    DanglingReference {
        /// Surface being validated.
        surface_id: String,
        /// Component holding the reference.
        component_id: String,
        /// Missing child id.
        child_id: String,
    },
    /// An `@path` binding was not a JSON Pointer.
    #[error("surface {surface_id}: component {component_id} has invalid data path {path}")]
    InvalidPath {
        /// Surface being validated.
        surface_id: String,
        /// Component holding the binding.
        component_id: String,
        /// Offending path string.
        path: String,
    },
    /// Data-model update without a value (v1.0 requires one; use `null`).
    #[error("surface {surface_id}: updateDataModel requires a value")]
    MissingValue {
        /// Surface being validated.
        surface_id: String,
    },
    /// A value violated a (minimal) JSON Schema used for resume payloads.
    #[error("schema violation at {location}: {detail}")]
    SchemaViolation {
        /// JSON Pointer-ish location inside the value.
        location: String,
        /// What was expected.
        detail: String,
    },
}

/// An A2UI catalog document.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    /// Catalog identifier (URI).
    #[serde(rename = "catalogId", default)]
    pub id: String,
    /// Markdown instructions injected into the model system prompt.
    #[serde(default)]
    pub instructions: String,
    /// Component type name to its JSON Schema.
    #[serde(default)]
    pub components: BTreeMap<String, Value>,
    /// Function name to its JSON Schema.
    #[serde(default)]
    pub functions: BTreeMap<String, Value>,
}

impl Catalog {
    /// Parses a catalog document from JSON text.
    pub fn from_json(text: &str) -> Result<Self, ValidationError> {
        let value: Value = serde_json::from_str(text)
            .map_err(|error| schema_error("$", format!("invalid catalog JSON: {error}")))?;
        Self::from_value(&value)
    }

    /// Parses a catalog document from a JSON value.
    pub fn from_value(value: &Value) -> Result<Self, ValidationError> {
        serde_json::from_value(value.clone())
            .map_err(|error| schema_error("$", format!("invalid catalog document: {error}")))
    }

    /// The official basic catalog (names only; schemas are permissive).
    pub fn basic() -> Self {
        let schema = || json!({ "type": "object" });
        Self {
            id: BASIC_CATALOG_ID.to_owned(),
            instructions: "You render rich UI by emitting A2UI v1.0 messages \
                (one JSON object per message: {\"version\":\"1.0\",\"createSurface\":{...}} \
                or updateComponents/updateDataModel/deleteSurface). Components are a flat \
                list; one component must have id \"root\"; parents reference children by \
                id via child/children. Bind dynamic values with {\"@path\":\"/pointer\"} \
                instead of embedding data in components. Use only component and function \
                names from this catalog; never emit HTML or script."
                .to_owned(),
            components: BASIC_COMPONENTS
                .iter()
                .map(|name| ((*name).to_owned(), schema()))
                .collect(),
            functions: BASIC_FUNCTIONS
                .iter()
                .map(|name| ((*name).to_owned(), schema()))
                .collect(),
        }
    }

    /// Returns whether the catalog declares `name` as a component.
    pub fn has_component(&self, name: &str) -> bool {
        self.components.contains_key(name)
    }

    /// Returns whether the catalog declares `name` as a function.
    pub fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    /// Declared component type names.
    pub fn component_names(&self) -> Vec<&str> {
        self.components.keys().map(String::as_str).collect()
    }

    /// Declared function names.
    pub fn function_names(&self) -> Vec<&str> {
        self.functions.keys().map(String::as_str).collect()
    }

    /// Builds the system prompt teaching a model this catalog's contract.
    pub fn system_prompt(&self) -> String {
        format!(
            "A2UI catalog {}\nComponents: {}\nFunctions: {}\n{}",
            self.id,
            self.component_names().join(", "),
            self.function_names().join(", "),
            self.instructions
        )
    }

    /// Validates one agent-to-renderer message against this catalog.
    ///
    /// `createSurface` with inline components must declare a `root`;
    /// `updateComponents` may legitimately omit it when a previous message
    /// on the same surface created it, so only referential integrity and
    /// component types are enforced there.
    pub fn validate_message(&self, message: &AgentMessage) -> Result<(), ValidationError> {
        match message {
            AgentMessage::CreateSurface(payload) => {
                if !payload.components.is_empty() {
                    // Give the surface a catalog context even when the
                    // create message itself does not pin one.
                    let scoped = if payload.catalog_id.is_none() {
                        let mut payload = payload.clone();
                        payload.catalog_id = Some(self.id.clone());
                        AgentMessage::CreateSurface(payload)
                    } else {
                        message.clone()
                    };
                    if let AgentMessage::CreateSurface(payload) = &scoped {
                        self.validate_components(&payload.surface_id, &payload.components, true)?;
                    }
                }
                Ok(())
            }
            AgentMessage::UpdateComponents(payload) => {
                self.validate_components(&payload.surface_id, &payload.components, false)
            }
            AgentMessage::UpdateDataModel(payload) => {
                if let Some(path) = &payload.path
                    && !path.is_empty()
                    && !path.starts_with('/')
                {
                    return Err(ValidationError::InvalidPath {
                        surface_id: payload.surface_id.clone(),
                        component_id: "<dataModel>".to_owned(),
                        path: path.clone(),
                    });
                }
                Ok(())
            }
            AgentMessage::DeleteSurface(_)
            | AgentMessage::CallRendererFunction(_)
            | AgentMessage::AgentFunctionResponse(_) => Ok(()),
        }
    }

    /// Validates a flat component list, optionally requiring a `root`.
    pub fn validate_components(
        &self,
        surface_id: &str,
        components: &[Component],
        require_root: bool,
    ) -> Result<(), ValidationError> {
        if components.is_empty() {
            return Err(ValidationError::EmptyComponents {
                surface_id: surface_id.to_owned(),
            });
        }
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        for (index, component) in components.iter().enumerate() {
            let Some(id) = component.id() else {
                return Err(ValidationError::MissingComponentId {
                    surface_id: surface_id.to_owned(),
                    index,
                });
            };
            if !ids.insert(id) {
                return Err(ValidationError::DuplicateComponentId {
                    surface_id: surface_id.to_owned(),
                    component_id: id.to_owned(),
                });
            }
            let Some(kind) = component.component_type() else {
                return Err(ValidationError::MissingComponentType {
                    surface_id: surface_id.to_owned(),
                    component_id: id.to_owned(),
                });
            };
            // Foreign-catalog components are the renderer's contract.
            let foreign = component
                .get("@catalogId")
                .and_then(Value::as_str)
                .is_some_and(|catalog| catalog != self.id);
            if !foreign && !self.has_component(kind) {
                return Err(ValidationError::UnknownComponent {
                    surface_id: surface_id.to_owned(),
                    component_id: id.to_owned(),
                    component_type: kind.to_owned(),
                    catalog_id: self.id.clone(),
                });
            }
            validate_bindings(surface_id, id, &Value::Object(component.0.clone()))?;
        }
        if require_root && !ids.contains("root") {
            return Err(ValidationError::MissingRoot {
                surface_id: surface_id.to_owned(),
            });
        }
        for component in components {
            for child in child_references(component) {
                if !ids.contains(child.as_str()) {
                    return Err(ValidationError::DanglingReference {
                        surface_id: surface_id.to_owned(),
                        component_id: component.id().unwrap_or_default().to_owned(),
                        child_id: child,
                    });
                }
            }
        }
        Ok(())
    }
}

fn schema_error(location: &str, detail: String) -> ValidationError {
    ValidationError::SchemaViolation {
        location: location.to_owned(),
        detail,
    }
}

fn child_references(component: &Component) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(child) = component.get("child").and_then(Value::as_str) {
        out.push(child.to_owned());
    }
    if let Some(children) = component.get("children").and_then(Value::as_array) {
        out.extend(
            children
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned),
        );
    }
    out
}

fn validate_bindings(
    surface_id: &str,
    component_id: &str,
    value: &Value,
) -> Result<(), ValidationError> {
    match value {
        Value::Object(map) => {
            for (key, nested) in map {
                if key == "@path" {
                    let path = nested.as_str().unwrap_or_default();
                    if !path.is_empty() && !path.starts_with('/') {
                        return Err(ValidationError::InvalidPath {
                            surface_id: surface_id.to_owned(),
                            component_id: component_id.to_owned(),
                            path: path.to_owned(),
                        });
                    }
                } else {
                    validate_bindings(surface_id, component_id, nested)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                validate_bindings(surface_id, component_id, item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validates `value` against the subset of JSON Schema used for resume
/// payloads: `type`, `enum`, `required`, `properties`, `items`.
pub fn validate_against_schema(value: &Value, schema: &Value) -> Result<(), ValidationError> {
    validate_at(value, schema, "$")
}

fn validate_at(value: &Value, schema: &Value, location: &str) -> Result<(), ValidationError> {
    let Some(schema) = schema.as_object() else {
        return Ok(());
    };
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.iter().any(|candidate| candidate == value)
    {
        return Err(schema_error(
            location,
            format!("value is not one of {allowed:?}"),
        ));
    }
    let Some(kind) = schema.get("type").and_then(Value::as_str) else {
        return Ok(());
    };
    let type_ok = match kind {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    };
    if !type_ok {
        return Err(schema_error(
            location,
            format!("expected {kind}, found {}", json_kind(value)),
        ));
    }
    if kind == "object" {
        let Some(object) = value.as_object() else {
            return Ok(());
        };
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(key) {
                    return Err(schema_error(
                        location,
                        format!("missing required property {key}"),
                    ));
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (key, subschema) in properties {
                if let Some(inner) = object.get(key) {
                    validate_at(inner, subschema, &format!("{location}.{key}"))?;
                }
            }
        }
    }
    if kind == "array"
        && let (Some(items), Some(array)) = (schema.get("items"), value.as_array())
    {
        for (index, item) in array.iter().enumerate() {
            validate_at(item, items, &format!("{location}[{index}]"))?;
        }
    }
    Ok(())
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Picks the first catalog the renderer supports under protocol v1.0.
///
/// Returns `None` when no renderer-supported catalog is available; callers
/// should degrade to plain text messages rather than emit UI the renderer
/// cannot build.
pub fn select_catalog<'a>(
    catalogs: &[&'a Catalog],
    capabilities: &RendererCapabilities,
) -> Option<&'a Catalog> {
    catalogs
        .iter()
        .copied()
        .find(|catalog| capabilities.supports(PROTOCOL_VERSION, &catalog.id))
}

/// Returns whether every catalog id on a `createSurface` is renderer-known.
/// A missing catalog id is acceptable in v1.0 (per-component `@catalogId`).
pub fn surface_catalog_supported(
    capabilities: &RendererCapabilities,
    catalog_id: Option<&str>,
) -> bool {
    catalog_id.is_none_or(|id| capabilities.supports(PROTOCOL_VERSION, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{Component, CreateSurface};

    fn flight_components() -> Vec<Component> {
        vec![
            Component::new("root", "Column").with("children", json!(["title", "card"])),
            Component::new("title", "Text").with("text", "Available Flights"),
            Component::new("card", "Card").with("child", "info"),
            Component::new("info", "Text").with("text", json!({ "@path": "/flights/0/summary" })),
        ]
    }

    #[test]
    fn basic_catalog_declares_expected_names() {
        let catalog = Catalog::basic();
        assert_eq!(catalog.id, BASIC_CATALOG_ID);
        assert!(catalog.has_component("Column"));
        assert!(catalog.has_component("DateTimeInput"));
        assert!(catalog.has_function("formatCurrency"));
        assert!(!catalog.has_component("BarChart"));
        let prompt = catalog.system_prompt();
        assert!(prompt.contains(BASIC_CATALOG_ID));
        assert!(prompt.contains("Column"));
    }

    #[test]
    fn catalog_parse_from_document() {
        let catalog = Catalog::from_json(
            r#"{"catalogId":"travel:flights","instructions":"use cards","components":{"FlightCard":{}},"functions":{}}"#,
        )
        .expect("parse");
        assert_eq!(catalog.id, "travel:flights");
        assert!(catalog.has_component("FlightCard"));
    }

    #[test]
    fn validates_flight_surface_and_rejects_defects() {
        let catalog = Catalog::basic();
        let message = AgentMessage::CreateSurface(CreateSurface {
            surface_id: "flight_search".into(),
            catalog_id: Some(catalog.id.clone()),
            components: flight_components(),
            ..CreateSurface::default()
        });
        catalog.validate_message(&message).expect("valid");

        let mut no_root = flight_components();
        no_root[0] = Component::new("top", "Column").with("children", json!(["title", "card"]));
        let error = catalog
            .validate_components("flight_search", &no_root, true)
            .expect_err("root required");
        assert!(
            matches!(error, ValidationError::MissingRoot { .. }),
            "{error}"
        );

        let mut unknown = flight_components();
        unknown[1] = Component::new("title", "BarChart");
        let error = catalog
            .validate_components("flight_search", &unknown, true)
            .expect_err("unknown type");
        assert!(
            matches!(error, ValidationError::UnknownComponent { .. }),
            "{error}"
        );

        let mut dangling = flight_components();
        dangling[0] = Component::new("root", "Column").with("children", json!(["title", "ghost"]));
        let error = catalog
            .validate_components("flight_search", &dangling, true)
            .expect_err("dangling child");
        assert!(
            matches!(error, ValidationError::DanglingReference { .. }),
            "{error}"
        );

        let mut duplicate = flight_components();
        duplicate.push(Component::new("title", "Text"));
        let error = catalog
            .validate_components("flight_search", &duplicate, true)
            .expect_err("duplicate id");
        assert!(
            matches!(error, ValidationError::DuplicateComponentId { .. }),
            "{error}"
        );
    }

    #[test]
    fn foreign_catalog_components_skip_type_check() {
        let catalog = Catalog::basic();
        let components = vec![
            Component::new("root", "Column").with("children", json!(["chart"])),
            Component::new("chart", "BarChart").with("@catalogId", "charts:v1"),
        ];
        catalog
            .validate_components("dash", &components, true)
            .expect("foreign component allowed");
    }

    #[test]
    fn invalid_data_path_is_rejected() {
        let catalog = Catalog::basic();
        let components =
            vec![Component::new("root", "Text").with("text", json!({ "@path": "flights/0" }))];
        let error = catalog
            .validate_components("s", &components, true)
            .expect_err("path must start with /");
        assert!(
            matches!(error, ValidationError::InvalidPath { .. }),
            "{error}"
        );
    }

    #[test]
    fn schema_validation_covers_resume_payloads() {
        let schema = json!({
            "type": "object",
            "required": ["approved"],
            "properties": { "approved": { "type": "boolean" } }
        });
        validate_against_schema(&json!({ "approved": true }), &schema).expect("valid");
        let error =
            validate_against_schema(&json!({ "approved": "yes" }), &schema).expect_err("type");
        assert!(matches!(error, ValidationError::SchemaViolation { .. }));
        let error = validate_against_schema(&json!({}), &schema).expect_err("required");
        assert!(
            error
                .to_string()
                .contains("missing required property approved")
        );
        validate_against_schema(&json!("anything"), &json!({})).expect("empty schema passes");
    }

    #[test]
    fn capability_negotiation_selects_renderer_catalog() {
        let basic = Catalog::basic();
        let travel = Catalog {
            id: "travel:flights".into(),
            ..Catalog::basic()
        };
        let caps: RendererCapabilities = serde_json::from_value(json!({
            "1.0": { "supportedCatalogIds": ["travel:flights"] }
        }))
        .expect("caps");
        let picked = select_catalog(&[&basic, &travel], &caps).expect("picked");
        assert_eq!(picked.id, "travel:flights");

        let empty = RendererCapabilities::default();
        assert!(select_catalog(&[&basic], &empty).is_none());
        assert!(surface_catalog_supported(&empty, None));
        assert!(!surface_catalog_supported(&empty, Some("travel:flights")));
    }
}
