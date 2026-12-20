//! Catalog contract: component/function names, prompt instructions,
//! renderer-capability negotiation, and structural validation.
//!
//! A catalog is the shared contract between agent and renderer. This module
//! implements the checks that do not need a full JSON Schema engine: known
//! component types, flat-list integrity (unique ids, a `root`, resolvable
//! child references), action/function-call envelopes, `@path` binding syntax,
//! catalog function existence and caller boundaries, plus a compact JSON
//! Schema validator used for function arguments and resume payloads. Deep
//! per-component rendering semantics remain the renderer's job.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::messages::{
    Action, AgentMessage, CallAgentFunction, CallRendererFunction, Component, FunctionCall,
    FunctionError, PROTOCOL_VERSION, RendererCapabilities, RendererFunctionResponse,
    RendererMessage,
};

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

/// Catalog id of nano-harness's extended A2UI catalog (basic plus `Diff`).
pub const EXTENDED_CATALOG_ID: &str = "https://nano-harness.dev/a2ui/catalogs/extended/v1";

/// Component names added by [`Catalog::extended`] beyond [`BASIC_COMPONENTS`].
pub const EXTENDED_COMPONENTS: &[&str] = &["Diff"];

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
    /// A child reference or child list had an invalid shape.
    #[error("surface {surface_id}: component {component_id} has invalid child list: {detail}")]
    InvalidChildList {
        /// Surface being validated.
        surface_id: String,
        /// Component holding the child list.
        component_id: String,
        /// What was wrong.
        detail: String,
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
    /// A generic envelope/action/component field was missing or malformed.
    #[error("{location}: {detail}")]
    InvalidField {
        /// Field or message location.
        location: String,
        /// What was wrong.
        detail: String,
    },
    /// A nested function call names a function the catalog does not declare.
    #[error(
        "surface {surface_id}: function {function_name} is not declared by catalog {catalog_id}"
    )]
    UnknownFunction {
        /// Surface being validated.
        surface_id: String,
        /// Missing function name.
        function_name: String,
        /// Catalog that does not declare the function.
        catalog_id: String,
    },
    /// A function call is not allowed for the caller or UI context using it.
    #[error("surface {surface_id}: function {function_name} is not allowed here: {detail}")]
    FunctionNotAllowed {
        /// Surface being validated.
        surface_id: String,
        /// Function name.
        function_name: String,
        /// Why the call is not allowed.
        detail: String,
    },
    /// A value violated a JSON Schema used for function args or resume payloads.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FunctionUse {
    /// A passive component property binding.
    Passive,
    /// A `CheckRule.condition` expression.
    Check,
    /// A renderer-side UI `action.functionCall` handler.
    Action,
    /// Agent-initiated `callRendererFunction`.
    AgentCall,
    /// Renderer-initiated `callAgentFunction` received by the agent.
    AgentReceive,
}

fn basic_component_schemas() -> BTreeMap<String, Value> {
    let dynamic_string = || json!({ "oneOf": [{ "type": "string" }, { "type": "object" }] });
    let dynamic_boolean = || json!({ "oneOf": [{ "type": "boolean" }, { "type": "object" }] });
    let dynamic_number = || json!({ "oneOf": [{ "type": "number" }, { "type": "object" }] });
    let dynamic_string_list = || json!({ "oneOf": [{ "type": "array" }, { "type": "object" }] });
    let weight = || json!({ "type": "number" });
    let date_time_bound = || {
        json!({
            "allOf": [
                dynamic_string(),
                {
                    "if": { "type": "string" },
                    "then": {
                        "oneOf": [
                            { "format": "date" },
                            { "format": "time" },
                            { "format": "date-time" }
                        ]
                    }
                }
            ]
        })
    };
    let icon_names = json!([
        "accountCircle",
        "add",
        "arrowBack",
        "arrowForward",
        "attachFile",
        "calendarToday",
        "call",
        "camera",
        "check",
        "close",
        "delete",
        "download",
        "edit",
        "event",
        "error",
        "fastForward",
        "favorite",
        "favoriteOff",
        "folder",
        "help",
        "home",
        "info",
        "locationOn",
        "lock",
        "lockOpen",
        "mail",
        "menu",
        "moreVert",
        "moreHoriz",
        "notificationsOff",
        "notifications",
        "pause",
        "payment",
        "person",
        "phone",
        "photo",
        "play",
        "print",
        "refresh",
        "rewind",
        "search",
        "send",
        "settings",
        "share",
        "shoppingCart",
        "skipNext",
        "skipPrevious",
        "star",
        "starHalf",
        "starOff",
        "stop",
        "upload",
        "visibility",
        "visibilityOff",
        "volumeDown",
        "volumeMute",
        "volumeOff",
        "volumeUp",
        "warning"
    ]);
    let mut schemas = BTreeMap::new();
    schemas.insert(
        "Text".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Text" },
                "text": dynamic_string(),
                "variant": { "type": "string", "enum": ["caption", "body"] },
                "weight": weight()
            },
            "required": ["component", "text"]
        }),
    );
    schemas.insert(
        "Image".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Image" },
                "url": dynamic_string(),
                "description": dynamic_string(),
                "fit": {
                    "type": "string",
                    "enum": ["contain", "cover", "fill", "none", "scaleDown"]
                },
                "variant": {
                    "type": "string",
                    "enum": ["icon", "avatar", "smallFeature", "mediumFeature", "largeFeature", "header"]
                },
                "weight": weight()
            },
            "required": ["component", "url"]
        }),
    );
    schemas.insert(
        "Icon".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Icon" },
                "name": {
                    "oneOf": [
                        { "type": "string", "enum": icon_names },
                        { "type": "object" }
                    ]
                },
                "weight": weight()
            },
            "required": ["component", "name"]
        }),
    );
    schemas.insert(
        "Video".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Video" },
                "url": dynamic_string(),
                "posterUrl": dynamic_string(),
                "weight": weight()
            },
            "required": ["component", "url"]
        }),
    );
    schemas.insert(
        "AudioPlayer".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "AudioPlayer" },
                "url": dynamic_string(),
                "description": dynamic_string(),
                "weight": weight()
            },
            "required": ["component", "url"]
        }),
    );
    for name in ["Row", "Column"] {
        schemas.insert(
            name.to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "component": { "const": name },
                    "children": dynamic_string_list(),
                    "justify": {
                        "type": "string",
                        "enum": ["center", "end", "spaceAround", "spaceBetween", "spaceEvenly", "start", "stretch"]
                    },
                    "align": { "type": "string", "enum": ["start", "center", "end", "stretch"] },
                    "weight": weight()
                },
                "required": ["component", "children"]
            }),
        );
    }
    schemas.insert(
        "List".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "List" },
                "children": dynamic_string_list(),
                "direction": { "type": "string", "enum": ["vertical", "horizontal"] },
                "align": { "type": "string", "enum": ["start", "center", "end", "stretch"] },
                "weight": weight()
            },
            "required": ["component", "children"]
        }),
    );
    schemas.insert(
        "Card".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Card" },
                "child": dynamic_string(),
                "weight": weight()
            },
            "required": ["component", "child"]
        }),
    );
    schemas.insert(
        "Tabs".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Tabs" },
                "tabs": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": dynamic_string(),
                            "child": dynamic_string()
                        },
                        "required": ["title", "child"],
                        "additionalProperties": false
                    }
                },
                "weight": weight()
            },
            "required": ["component", "tabs"]
        }),
    );
    schemas.insert(
        "Modal".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Modal" },
                "trigger": dynamic_string(),
                "content": dynamic_string(),
                "weight": weight()
            },
            "required": ["component", "trigger", "content"]
        }),
    );
    schemas.insert(
        "Divider".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Divider" },
                "axis": { "type": "string", "enum": ["horizontal", "vertical"] },
                "weight": weight()
            },
            "required": ["component"]
        }),
    );
    schemas.insert(
        "Button".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Button" },
                "child": dynamic_string(),
                "variant": { "type": "string", "enum": ["default", "primary", "borderless"] },
                "action": { "type": "object" },
                "weight": weight()
            },
            "required": ["component", "child", "action"]
        }),
    );
    schemas.insert(
        "TextField".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "TextField" },
                "label": dynamic_string(),
                "value": dynamic_string(),
                "placeholder": dynamic_string(),
                "variant": {
                    "type": "string",
                    "enum": ["longText", "number", "shortText", "obscured"]
                },
                "weight": weight()
            },
            "required": ["component", "label", "value"]
        }),
    );
    schemas.insert(
        "CheckBox".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "CheckBox" },
                "label": dynamic_string(),
                "value": dynamic_boolean(),
                "weight": weight()
            },
            "required": ["component", "label", "value"]
        }),
    );
    schemas.insert(
        "ChoicePicker".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "ChoicePicker" },
                "label": dynamic_string(),
                "variant": {
                    "type": "string",
                    "enum": ["multipleSelection", "mutuallyExclusive"]
                },
                "options": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": dynamic_string(),
                            "value": { "type": "string" }
                        },
                        "required": ["label", "value"],
                        "additionalProperties": false
                    }
                },
                "value": dynamic_string_list(),
                "displayStyle": { "type": "string", "enum": ["checkbox", "chips"] },
                "filterable": { "type": "boolean" },
                "weight": weight()
            },
            "required": ["component", "options", "value"]
        }),
    );
    schemas.insert(
        "Slider".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "Slider" },
                "label": dynamic_string(),
                "min": { "type": "number" },
                "max": { "type": "number" },
                "value": dynamic_number(),
                "steps": { "type": "integer", "minimum": 1 },
                "weight": weight()
            },
            "required": ["component", "value", "max"]
        }),
    );
    schemas.insert(
        "DateTimeInput".to_owned(),
        json!({
            "type": "object",
            "properties": {
                "component": { "const": "DateTimeInput" },
                "value": dynamic_string(),
                "enableDate": { "type": "boolean" },
                "enableTime": { "type": "boolean" },
                "min": date_time_bound(),
                "max": date_time_bound(),
                "label": dynamic_string(),
                "weight": weight()
            },
            "required": ["component", "value"]
        }),
    );
    schemas
}

fn diff_component_schema() -> Value {
    let dynamic_string = || json!({ "oneOf": [{ "type": "string" }, { "type": "object" }] });
    json!({
        "type": "object",
        "properties": {
            "component": { "const": "Diff" },
            "title": dynamic_string(),
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": dynamic_string(),
                        "kind": {
                            "type": "string",
                            "enum": ["unchanged", "added", "removed", "from_ctx"]
                        }
                    },
                    "required": ["text"],
                    "additionalProperties": false
                }
            },
            "weight": { "type": "number" }
        },
        "required": ["component", "lines"]
    })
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
        let catalog: Self = serde_json::from_value(value.clone())
            .map_err(|error| schema_error("$", format!("invalid catalog document: {error}")))?;
        catalog.validate_definition()?;
        Ok(catalog)
    }

    fn validate_definition(&self) -> Result<(), ValidationError> {
        if self.id.trim().is_empty() {
            return Err(invalid_field("$.catalogId", "catalogId must not be empty"));
        }
        for (name, schema) in &self.components {
            if name.is_empty() {
                return Err(invalid_field(
                    "$.components",
                    "component name must not be empty",
                ));
            }
            if name == "Surface" {
                return Err(invalid_field(
                    "$.components.Surface",
                    "Surface is a reserved canonical component",
                ));
            }
            if !schema.is_object() {
                return Err(invalid_field(
                    format!("$.components.{name}"),
                    "component definition must be an object",
                ));
            }
        }
        for (name, schema) in &self.functions {
            if name.is_empty() {
                return Err(invalid_field(
                    "$.functions",
                    "function name must not be empty",
                ));
            }
            if name.starts_with('@') {
                return Err(invalid_field(
                    format!("$.functions.{name}"),
                    "custom catalogs must not define @-prefixed functions",
                ));
            }
            let object = schema.as_object().ok_or_else(|| {
                invalid_field(
                    format!("$.functions.{name}"),
                    "function definition must be an object",
                )
            })?;
            match object.get("returnType") {
                Some(Value::String(value))
                    if matches!(
                        value.as_str(),
                        "string"
                            | "number"
                            | "boolean"
                            | "array"
                            | "object"
                            | "validationResult"
                            | "any"
                            | "void"
                    ) => {}
                Some(Value::String(value)) => {
                    return Err(invalid_field(
                        format!("$.functions.{name}.returnType"),
                        format!("unsupported returnType {value}"),
                    ));
                }
                Some(_) => {
                    return Err(invalid_field(
                        format!("$.functions.{name}.returnType"),
                        "returnType must be a string",
                    ));
                }
                None => {
                    return Err(invalid_field(
                        format!("$.functions.{name}.returnType"),
                        "returnType is required",
                    ));
                }
            }
            let callers = match object.get("allowedCallers") {
                Some(Value::String(value)) => value.as_str(),
                Some(_) => {
                    return Err(invalid_field(
                        format!("$.functions.{name}.allowedCallers"),
                        "allowedCallers must be a string",
                    ));
                }
                None => "rendererOnly",
            };
            if !matches!(callers, "rendererOnly" | "agentOnly" | "rendererOrAgent") {
                return Err(invalid_field(
                    format!("$.functions.{name}.allowedCallers"),
                    "allowedCallers must be rendererOnly, agentOnly, or rendererOrAgent",
                ));
            }
            let requires_activation = match object.get("requiresUserActivation") {
                Some(Value::Bool(value)) => *value,
                Some(_) => {
                    return Err(invalid_field(
                        format!("$.functions.{name}.requiresUserActivation"),
                        "requiresUserActivation must be a boolean",
                    ));
                }
                None => false,
            };
            if requires_activation && callers != "rendererOnly" {
                return Err(invalid_field(
                    format!("$.functions.{name}"),
                    "requiresUserActivation requires allowedCallers \"rendererOnly\"",
                ));
            }
        }
        Ok(())
    }

    /// The official basic catalog (component schemas plus function boundary metadata).
    pub fn basic() -> Self {
        let function_schema = |name: &str| {
            let return_type = match name {
                "formatString" | "formatNumber" | "formatCurrency" | "formatDate" | "pluralize" => {
                    "string"
                }
                "required" | "regex" | "length" | "numeric" | "email" => "validationResult",
                "openUrl" => "void",
                "and" | "or" | "not" => "boolean",
                _ => "any",
            };
            if name == "openUrl" {
                json!({
                    "type": "object",
                    "returnType": return_type,
                    "allowedCallers": "rendererOnly",
                    "requiresUserActivation": true
                })
            } else {
                json!({
                    "type": "object",
                    "returnType": return_type,
                    "allowedCallers": "rendererOnly"
                })
            }
        };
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
            components: basic_component_schemas(),
            functions: BASIC_FUNCTIONS
                .iter()
                .map(|name| ((*name).to_owned(), function_schema(name)))
                .collect(),
        }
    }

    /// The basic catalog plus the declarative `Diff` component.
    ///
    /// `Diff` is a nano-harness extension component for rewrite/added/from_ctx
    /// highlighting (`lines: [{ text, kind }]` with `kind` one of
    /// `unchanged`, `added`, `removed`, `from_ctx`). Renderers advertise
    /// support through [`RendererCapabilities`] using [`EXTENDED_CATALOG_ID`];
    /// callers that need stock-only UI can continue using [`Catalog::basic`].
    pub fn extended() -> Self {
        let mut catalog = Self::basic();
        catalog.id = EXTENDED_CATALOG_ID.to_owned();
        catalog.instructions.push_str(
            "\nThe extended catalog also declares Diff for change highlighting: \
             {\"component\":\"Diff\",\"lines\":[{\"text\":\"...\",\"kind\":\"added\"}]}; \
             kind is one of unchanged, added, removed, from_ctx.",
        );
        catalog
            .components
            .insert("Diff".to_owned(), diff_component_schema());
        catalog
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
    /// `createSurface` with inline components must declare a `root`; an
    /// incremental `updateComponents` may legitimately omit it and may
    /// reference components sent by earlier messages (renderers support
    /// progressive rendering), so cross-message dangling-reference checks
    /// are only applied to complete `createSurface` payloads.
    pub fn validate_message(&self, message: &AgentMessage) -> Result<(), ValidationError> {
        match message {
            AgentMessage::CreateSurface(payload) => {
                require_non_empty(&payload.surface_id, "createSurface.surfaceId")?;
                if let Some(catalog_id) = &payload.catalog_id {
                    require_non_empty(catalog_id, "createSurface.catalogId")?;
                }
                if let Some(data_model) = &payload.data_model
                    && !data_model.is_object()
                {
                    return Err(invalid_field(
                        "createSurface.dataModel",
                        "dataModel must be an object",
                    ));
                }
                if let Some(metadata) = &payload.metadata
                    && !metadata.is_object()
                {
                    return Err(invalid_field(
                        "createSurface.metadata",
                        "metadata must be an object",
                    ));
                }
                if !payload.components.is_empty() {
                    self.validate_components_inner(
                        &payload.surface_id,
                        &payload.components,
                        true,
                        payload.catalog_id.as_deref(),
                    )?;
                }
                Ok(())
            }
            AgentMessage::UpdateComponents(payload) => {
                require_non_empty(&payload.surface_id, "updateComponents.surfaceId")?;
                self.validate_components_inner(
                    &payload.surface_id,
                    &payload.components,
                    false,
                    None,
                )
            }
            AgentMessage::UpdateDataModel(payload) => {
                require_non_empty(&payload.surface_id, "updateDataModel.surfaceId")?;
                if let Some(path) = &payload.path
                    && !valid_json_pointer(path)
                {
                    return Err(ValidationError::InvalidPath {
                        surface_id: payload.surface_id.clone(),
                        component_id: "<dataModel>".to_owned(),
                        path: path.clone(),
                    });
                }
                Ok(())
            }
            AgentMessage::DeleteSurface(payload) => {
                require_non_empty(&payload.surface_id, "deleteSurface.surfaceId")
            }
            AgentMessage::CallRendererFunction(payload) => {
                self.validate_call_renderer_function(payload)
            }
            AgentMessage::AgentFunctionResponse(payload) => validate_function_response_parts(
                &payload.function_call_id,
                payload.value.as_ref(),
                payload.error.as_ref(),
                "agentFunctionResponse",
            ),
        }
    }

    fn validate_call_renderer_function(
        &self,
        payload: &CallRendererFunction,
    ) -> Result<(), ValidationError> {
        if let Some(surface_id) = &payload.surface_id {
            require_non_empty(surface_id, "callRendererFunction.surfaceId")?;
        }
        require_non_empty(
            &payload.function_call_id,
            "callRendererFunction.functionCallId",
        )?;
        let surface_id = payload.surface_id.as_deref().unwrap_or("<no-surface>");
        self.validate_agent_renderer_call(surface_id, &payload.call_function)?;
        if payload.call_function.catalog_id.as_deref() == Some(self.id.as_str()) {
            self.validate_nested_function_args(
                surface_id,
                &payload.call_function.args,
                &self.id,
                FunctionUse::AgentCall,
            )?;
        }
        Ok(())
    }

    /// Validates a renderer-to-agent message against this catalog.
    ///
    /// Checks required identifiers, the `action` envelope, function-call
    /// allowance and argument schemas, and response `value`/`error`
    /// exclusivity. Like [`validate_message`](Self::validate_message), this
    /// is structural: the renderer remains responsible for its own runtime
    /// checks (for example user-activation state).
    pub fn validate_renderer_message(
        &self,
        message: &RendererMessage,
    ) -> Result<(), ValidationError> {
        match message {
            RendererMessage::Action(action) => self.validate_action(action),
            RendererMessage::CallAgentFunction(call) => self.validate_call_agent_function(call),
            RendererMessage::RendererFunctionResponse(response) => {
                validate_function_response(response, "rendererFunctionResponse")
            }
        }
    }

    fn validate_action(&self, action: &Action) -> Result<(), ValidationError> {
        require_non_empty(&action.name, "action.name")?;
        require_non_empty(&action.surface_id, "action.surfaceId")?;
        require_non_empty(&action.source_component_id, "action.sourceComponentId")?;
        require_non_empty(&action.timestamp, "action.timestamp")?;
        if let Some(catalog_id) = &action.catalog_id {
            require_non_empty(catalog_id, "action.catalogId")?;
        }
        Ok(())
    }

    fn validate_call_agent_function(
        &self,
        payload: &CallAgentFunction,
    ) -> Result<(), ValidationError> {
        require_non_empty(&payload.surface_id, "callAgentFunction.surfaceId")?;
        require_non_empty(
            &payload.function_call_id,
            "callAgentFunction.functionCallId",
        )?;
        self.validate_agent_function_call(&payload.surface_id, &payload.call_function)
    }

    /// Validates a flat component list, optionally requiring a `root`.
    ///
    /// When `require_root` is `true` (a complete `createSurface` tree), every
    /// child reference must resolve inside the list. When `false` (an
    /// incremental `updateComponents`), references may target components sent
    /// earlier, so only their syntax is checked.
    pub fn validate_components(
        &self,
        surface_id: &str,
        components: &[Component],
        require_root: bool,
    ) -> Result<(), ValidationError> {
        self.validate_components_inner(surface_id, components, require_root, None)
    }

    fn validate_components_inner(
        &self,
        surface_id: &str,
        components: &[Component],
        require_root: bool,
        default_catalog: Option<&str>,
    ) -> Result<(), ValidationError> {
        require_non_empty(surface_id, "surfaceId")?;
        if components.is_empty() {
            return Err(ValidationError::EmptyComponents {
                surface_id: surface_id.to_owned(),
            });
        }
        let surface_catalog = default_catalog.unwrap_or(&self.id);
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        for (index, component) in components.iter().enumerate() {
            let Some(id) = component.id() else {
                return Err(ValidationError::MissingComponentId {
                    surface_id: surface_id.to_owned(),
                    index,
                });
            };
            if !valid_identifier(id) {
                return Err(invalid_field(
                    format!("surface {surface_id}: component {id}"),
                    "component id must match ^[\\p{XID_Start}_][\\p{XID_Continue}]*$",
                ));
            }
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
            if kind == "Surface" {
                return Err(invalid_field(
                    format!("surface {surface_id}: component {id}"),
                    "Surface is a reserved canonical component and cannot be defined directly",
                ));
            }
            let explicit_catalog = match component.get("@catalogId") {
                Some(Value::String(catalog)) => {
                    if catalog.is_empty() {
                        return Err(invalid_field(
                            format!("surface {surface_id}: component {id}.@catalogId"),
                            "@catalogId must not be empty",
                        ));
                    }
                    Some(catalog.as_str())
                }
                Some(_) => {
                    return Err(invalid_field(
                        format!("surface {surface_id}: component {id}.@catalogId"),
                        "@catalogId must be a string",
                    ));
                }
                None => None,
            };
            let component_catalog = explicit_catalog.unwrap_or(surface_catalog);
            if component_catalog == self.id && !self.has_component(kind) {
                return Err(ValidationError::UnknownComponent {
                    surface_id: surface_id.to_owned(),
                    component_id: id.to_owned(),
                    component_type: kind.to_owned(),
                    catalog_id: self.id.clone(),
                });
            }
            self.validate_component_content(surface_id, id, component, component_catalog)?;
        }
        if require_root && !ids.contains("root") {
            return Err(ValidationError::MissingRoot {
                surface_id: surface_id.to_owned(),
            });
        }
        for component in components {
            let component_id = component.id().unwrap_or_default();
            let references = child_references(surface_id, component_id, component)?;
            if require_root {
                for child in references {
                    if !ids.contains(child.as_str()) {
                        return Err(ValidationError::DanglingReference {
                            surface_id: surface_id.to_owned(),
                            component_id: component_id.to_owned(),
                            child_id: child,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_component_content(
        &self,
        surface_id: &str,
        component_id: &str,
        component: &Component,
        component_catalog: &str,
    ) -> Result<(), ValidationError> {
        for (key, value) in &component.0 {
            match key.as_str() {
                "id" | "component" | "@catalogId" => continue,
                "action" => {
                    self.validate_action_value(surface_id, component_id, value, component_catalog)?;
                }
                "@checks" => {
                    self.validate_checks_value(surface_id, component_id, value, component_catalog)?;
                }
                _ => {
                    self.validate_dynamic_value(
                        surface_id,
                        component_id,
                        value,
                        FunctionUse::Passive,
                        component_catalog,
                    )?;
                }
            }
        }
        if component_catalog == self.id
            && let Some(component_type) = component.component_type()
            && let Some(schema) = self.components.get(component_type)
        {
            validate_against_schema(&Value::Object(component.0.clone()), schema)?;
        }
        Ok(())
    }

    fn validate_checks_value(
        &self,
        surface_id: &str,
        component_id: &str,
        checks: &Value,
        component_catalog: &str,
    ) -> Result<(), ValidationError> {
        let location = format!("surface {surface_id}: component {component_id}.@checks");
        let items = checks
            .as_array()
            .ok_or_else(|| invalid_field(&location, "@checks must be an array"))?;
        for (index, item) in items.iter().enumerate() {
            let item_location = format!("{location}[{index}]");
            let object = item
                .as_object()
                .ok_or_else(|| invalid_field(&item_location, "check rule must be an object"))?;
            for key in object.keys() {
                if !matches!(key.as_str(), "condition" | "message") {
                    return Err(invalid_field(
                        format!("{item_location}.{key}"),
                        "unknown check rule property",
                    ));
                }
            }
            let condition = object
                .get("condition")
                .ok_or_else(|| invalid_field(&item_location, "check rule requires condition"))?;
            let condition_object = condition.as_object().ok_or_else(|| {
                invalid_field(
                    format!("{item_location}.condition"),
                    "condition must be a DataBinding or FunctionCall object",
                )
            })?;
            if !condition_object.contains_key("@path") && !condition_object.contains_key("@call") {
                return Err(invalid_field(
                    format!("{item_location}.condition"),
                    "condition must contain @path or @call",
                ));
            }
            self.validate_dynamic_value(
                surface_id,
                component_id,
                condition,
                FunctionUse::Check,
                component_catalog,
            )?;
            if let Some(message) = object.get("message")
                && !message.is_string()
            {
                return Err(invalid_field(
                    format!("{item_location}.message"),
                    "message must be a string",
                ));
            }
        }
        Ok(())
    }

    fn validate_action_value(
        &self,
        surface_id: &str,
        component_id: &str,
        action: &Value,
        component_catalog: &str,
    ) -> Result<(), ValidationError> {
        let location = format!("surface {surface_id}: component {component_id}.action");
        let object = action
            .as_object()
            .ok_or_else(|| invalid_field(&location, "action must be an object"))?;
        for key in object.keys() {
            if !matches!(key.as_str(), "event" | "functionCall") {
                return Err(invalid_field(
                    format!("{location}.{key}"),
                    "unknown action property",
                ));
            }
        }
        match (object.get("event"), object.get("functionCall")) {
            (Some(event), None) => {
                let event_location = format!("{location}.event");
                let event_object = event
                    .as_object()
                    .ok_or_else(|| invalid_field(&event_location, "event must be an object"))?;
                for key in event_object.keys() {
                    if !matches!(key.as_str(), "name" | "userMessage" | "context") {
                        return Err(invalid_field(
                            format!("{event_location}.{key}"),
                            "unknown action event property",
                        ));
                    }
                }
                let name = event_object
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        invalid_field(format!("{event_location}.name"), "name is required")
                    })?;
                if name.trim().is_empty() {
                    return Err(invalid_field(
                        format!("{event_location}.name"),
                        "name must not be empty",
                    ));
                }
                if let Some(user_message) = event_object.get("userMessage") {
                    match user_message {
                        Value::String(_) | Value::Object(_) => self.validate_dynamic_value(
                            surface_id,
                            component_id,
                            user_message,
                            FunctionUse::Action,
                            component_catalog,
                        )?,
                        _ => {
                            return Err(invalid_field(
                                format!("{event_location}.userMessage"),
                                "userMessage must be a string, DataBinding, or FunctionCall",
                            ));
                        }
                    }
                }
                if let Some(context) = event_object.get("context") {
                    let context_object = context.as_object().ok_or_else(|| {
                        invalid_field(
                            format!("{event_location}.context"),
                            "context must be an object",
                        )
                    })?;
                    for value in context_object.values() {
                        self.validate_dynamic_value(
                            surface_id,
                            component_id,
                            value,
                            FunctionUse::Action,
                            component_catalog,
                        )?;
                    }
                }
                Ok(())
            }
            (None, Some(function_call)) => {
                let call_object = function_call.as_object().ok_or_else(|| {
                    invalid_field(
                        format!("{location}.functionCall"),
                        "functionCall must be an object",
                    )
                })?;
                self.validate_function_call_object(
                    surface_id,
                    component_id,
                    &location,
                    call_object,
                    FunctionUse::Action,
                    component_catalog,
                )
            }
            _ => Err(invalid_field(
                location,
                "action must contain exactly one of event or functionCall",
            )),
        }
    }

    fn validate_dynamic_value(
        &self,
        surface_id: &str,
        component_id: &str,
        value: &Value,
        usage: FunctionUse,
        component_catalog: &str,
    ) -> Result<(), ValidationError> {
        match value {
            Value::Object(map) => {
                if map.contains_key("@call") {
                    let location = format!("surface {surface_id}: component {component_id}");
                    return self.validate_function_call_object(
                        surface_id,
                        component_id,
                        &location,
                        map,
                        usage,
                        component_catalog,
                    );
                }
                if map.contains_key("@path") {
                    let location = format!("surface {surface_id}: component {component_id}");
                    if map.len() != 1 {
                        return Err(invalid_field(
                            &location,
                            "DataBinding objects may only contain @path",
                        ));
                    }
                    let Some(path) = map.get("@path").and_then(Value::as_str) else {
                        return Err(invalid_field(
                            &location,
                            "DataBinding @path must be a string",
                        ));
                    };
                    if !valid_json_pointer(path) {
                        return Err(ValidationError::InvalidPath {
                            surface_id: surface_id.to_owned(),
                            component_id: component_id.to_owned(),
                            path: path.to_owned(),
                        });
                    }
                    return Ok(());
                }
                for nested in map.values() {
                    self.validate_dynamic_value(
                        surface_id,
                        component_id,
                        nested,
                        usage,
                        component_catalog,
                    )?;
                }
                Ok(())
            }
            Value::Array(items) => {
                for item in items {
                    self.validate_dynamic_value(
                        surface_id,
                        component_id,
                        item,
                        usage,
                        component_catalog,
                    )?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn validate_function_call_object(
        &self,
        surface_id: &str,
        component_id: &str,
        location: &str,
        object: &Map<String, Value>,
        usage: FunctionUse,
        component_catalog: &str,
    ) -> Result<(), ValidationError> {
        for key in object.keys() {
            if !matches!(key.as_str(), "@call" | "catalogId" | "args") {
                return Err(invalid_field(
                    format!("{location}.{key}"),
                    "unknown function call property",
                ));
            }
        }
        let name = object
            .get("@call")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_field(format!("{location}.@call"), "@call is required"))?;
        if name.is_empty() {
            return Err(invalid_field(
                format!("{location}.@call"),
                "@call must not be empty",
            ));
        }
        if name.starts_with('@') && name != "@index" {
            return Err(invalid_field(
                format!("{location}.@call"),
                "only the reserved @index system function may start with @",
            ));
        }
        let catalog_id = match object.get("catalogId") {
            Some(Value::String(value)) if !value.is_empty() => Some(value.as_str()),
            Some(Value::String(_)) => {
                return Err(invalid_field(
                    format!("{location}.catalogId"),
                    "catalogId must not be empty",
                ));
            }
            Some(_) => {
                return Err(invalid_field(
                    format!("{location}.catalogId"),
                    "catalogId must be a string",
                ));
            }
            None => None,
        };
        if name == "@index" && catalog_id.is_some() {
            return Err(invalid_field(
                format!("{location}.catalogId"),
                "system function @index must not declare catalogId",
            ));
        }
        let args = object.get("args").cloned().unwrap_or(Value::Null);
        if !args.is_null() && !args.is_object() {
            return Err(invalid_field(
                format!("{location}.args"),
                "args must be an object",
            ));
        }
        if let Some(args_object) = args.as_object() {
            for nested in args_object.values() {
                self.validate_dynamic_value(
                    surface_id,
                    component_id,
                    nested,
                    usage,
                    component_catalog,
                )?;
            }
        }
        if name == "@index" {
            return Ok(());
        }
        let target_catalog = catalog_id.unwrap_or(component_catalog);
        if target_catalog != self.id {
            return Ok(());
        }
        self.check_catalog_function(surface_id, name, &args, usage)
    }

    fn validate_nested_function_args(
        &self,
        surface_id: &str,
        args: &Value,
        catalog_id: &str,
        usage: FunctionUse,
    ) -> Result<(), ValidationError> {
        let Some(map) = args.as_object() else {
            return Ok(());
        };
        for nested in map.values() {
            self.validate_nested_function_value(surface_id, nested, catalog_id, usage)?;
        }
        Ok(())
    }

    fn validate_nested_function_value(
        &self,
        surface_id: &str,
        value: &Value,
        catalog_id: &str,
        usage: FunctionUse,
    ) -> Result<(), ValidationError> {
        match value {
            Value::Object(map) => {
                if map.contains_key("@call") {
                    let name = map.get("@call").and_then(Value::as_str).unwrap_or_default();
                    if name.is_empty() {
                        return Err(invalid_field(
                            format!("surface {surface_id}: nested function call"),
                            "@call must not be empty",
                        ));
                    }
                    if name.starts_with('@') {
                        if name != "@index" {
                            return Err(invalid_field(
                                format!("surface {surface_id}: nested function call"),
                                "only the reserved @index system function may start with @",
                            ));
                        }
                    } else {
                        let target = map
                            .get("catalogId")
                            .and_then(Value::as_str)
                            .unwrap_or(catalog_id);
                        if target == self.id {
                            let args = map.get("args").cloned().unwrap_or(Value::Null);
                            self.check_catalog_function(surface_id, name, &args, usage)?;
                        }
                    }
                }
                for nested in map.values() {
                    self.validate_nested_function_value(surface_id, nested, catalog_id, usage)?;
                }
                Ok(())
            }
            Value::Array(items) => {
                for item in items {
                    self.validate_nested_function_value(surface_id, item, catalog_id, usage)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check_catalog_function(
        &self,
        surface_id: &str,
        name: &str,
        args: &Value,
        usage: FunctionUse,
    ) -> Result<(), ValidationError> {
        let schema = self
            .functions
            .get(name)
            .ok_or_else(|| ValidationError::UnknownFunction {
                surface_id: surface_id.to_owned(),
                function_name: name.to_owned(),
                catalog_id: self.id.clone(),
            })?;
        let object = schema.as_object();
        let allowed_callers = object
            .and_then(|map| map.get("allowedCallers"))
            .and_then(Value::as_str)
            .unwrap_or("rendererOnly");
        let requires_activation = object
            .and_then(|map| map.get("requiresUserActivation"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match usage {
            FunctionUse::Passive | FunctionUse::Check => {
                if allowed_callers == "agentOnly" {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: "agentOnly functions cannot be bound to UI components or checks"
                            .into(),
                    });
                }
                if requires_activation {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: "requiresUserActivation functions may only run from an action"
                            .into(),
                    });
                }
            }
            FunctionUse::Action => {
                if allowed_callers == "agentOnly" {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: "agentOnly functions cannot be bound to renderer UI actions".into(),
                    });
                }
            }
            FunctionUse::AgentCall => {
                if !matches!(allowed_callers, "agentOnly" | "rendererOrAgent") {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: format!(
                            "allowedCallers is {allowed_callers}; agent invocation requires agentOnly or rendererOrAgent"
                        ),
                    });
                }
                if requires_activation {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: "requiresUserActivation functions cannot be invoked by the agent"
                            .into(),
                    });
                }
            }
            FunctionUse::AgentReceive => {
                if allowed_callers == "agentOnly" {
                    return Err(ValidationError::FunctionNotAllowed {
                        surface_id: surface_id.to_owned(),
                        function_name: name.to_owned(),
                        detail: "agentOnly functions must not be dispatched by renderer callAgentFunction".into(),
                    });
                }
            }
        }
        if let Some(map) = object {
            let requires_args = map
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|required| required.iter().any(|value| value == "args"));
            if requires_args && args.is_null() {
                return Err(invalid_field(
                    format!("surface {surface_id}: function {name}.args"),
                    "args is required",
                ));
            }
            if let Some(args_schema) = map
                .get("properties")
                .and_then(Value::as_object)
                .and_then(|properties| properties.get("args"))
            {
                let evaluated = if args.is_null() {
                    Value::Object(Map::new())
                } else {
                    args.clone()
                };
                if !evaluated.is_object() {
                    return Err(invalid_field(
                        format!("surface {surface_id}: function {name}.args"),
                        "args must be an object",
                    ));
                }
                validate_against_schema(&evaluated, args_schema)?;
            }
        }
        Ok(())
    }

    /// Validates an incoming renderer-initiated `callAgentFunction` against
    /// this catalog's declaration and argument schema (when the catalog
    /// declares the function).
    pub(crate) fn validate_agent_function_call(
        &self,
        surface_id: &str,
        call: &FunctionCall,
    ) -> Result<(), ValidationError> {
        if call.name.is_empty() {
            return Err(invalid_field(
                format!("surface {surface_id}: callAgentFunction.@call"),
                "@call must not be empty",
            ));
        }
        if call.name.starts_with('@') {
            return Err(invalid_field(
                format!("surface {surface_id}: callAgentFunction.@call"),
                "reserved system functions must not be routed to the agent",
            ));
        }
        if let Some(catalog_id) = &call.catalog_id
            && catalog_id.is_empty()
        {
            return Err(invalid_field(
                format!("surface {surface_id}: callAgentFunction.catalogId"),
                "catalogId must not be empty",
            ));
        }
        let target = call.catalog_id.as_deref().unwrap_or(&self.id);
        if target == self.id && self.has_function(&call.name) {
            self.check_catalog_function(
                surface_id,
                &call.name,
                &call.args,
                FunctionUse::AgentReceive,
            )
        } else if target == self.id {
            Err(ValidationError::UnknownFunction {
                surface_id: surface_id.to_owned(),
                function_name: call.name.clone(),
                catalog_id: self.id.clone(),
            })
        } else {
            Ok(())
        }
    }

    /// Shared function-call validation for agent-initiated renderer calls.
    pub(crate) fn validate_agent_renderer_call(
        &self,
        surface_id: &str,
        call: &FunctionCall,
    ) -> Result<(), ValidationError> {
        let catalog_id = call.catalog_id.as_deref().ok_or_else(|| {
            invalid_field(
                "callRendererFunction.callFunction.catalogId",
                "catalogId is required for callRendererFunction in A2UI v1.0",
            )
        })?;
        require_non_empty(catalog_id, "callRendererFunction.callFunction.catalogId")?;
        if call.name.is_empty() {
            return Err(invalid_field(
                "callRendererFunction.callFunction.@call",
                "@call must not be empty",
            ));
        }
        if call.name.starts_with('@') {
            return Err(invalid_field(
                "callRendererFunction.callFunction.@call",
                "reserved @-prefixed functions cannot be invoked with callRendererFunction",
            ));
        }
        if catalog_id == self.id {
            self.check_catalog_function(
                surface_id,
                &call.name,
                &call.args,
                FunctionUse::AgentCall,
            )?;
        }
        Ok(())
    }
}

fn invalid_field(location: impl Into<String>, detail: impl Into<String>) -> ValidationError {
    ValidationError::InvalidField {
        location: location.into(),
        detail: detail.into(),
    }
}

fn require_non_empty(value: &str, location: &str) -> Result<(), ValidationError> {
    if value.trim().is_empty() {
        return Err(invalid_field(location, "must not be empty"));
    }
    Ok(())
}

fn validate_function_response(
    response: &RendererFunctionResponse,
    location: &str,
) -> Result<(), ValidationError> {
    validate_function_response_parts(
        &response.function_call_id,
        response.value.as_ref(),
        response.error.as_ref(),
        location,
    )
}

fn validate_function_response_parts(
    function_call_id: &str,
    value: Option<&Value>,
    error: Option<&FunctionError>,
    location: &str,
) -> Result<(), ValidationError> {
    require_non_empty(function_call_id, &format!("{location}.functionCallId"))?;
    if value.is_some() == error.is_some() {
        return Err(invalid_field(
            location,
            "response must contain exactly one of value or error",
        ));
    }
    if let Some(error) = error {
        require_non_empty(&error.code, &format!("{location}.error.code"))?;
        require_non_empty(&error.message, &format!("{location}.error.message"))?;
    }
    Ok(())
}

fn schema_error(location: &str, detail: String) -> ValidationError {
    ValidationError::SchemaViolation {
        location: location.to_owned(),
        detail,
    }
}

fn valid_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || unicode_ident::is_xid_start(first))
        && chars.all(unicode_ident::is_xid_continue)
}

fn valid_json_pointer(path: &str) -> bool {
    if path.is_empty() {
        return true;
    }
    if !path.starts_with('/') {
        return false;
    }
    let mut chars = path.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' {
            match chars.next() {
                Some('0' | '1') => {}
                _ => return false,
            }
        }
    }
    true
}

fn child_references(
    surface_id: &str,
    component_id: &str,
    component: &Component,
) -> Result<Vec<String>, ValidationError> {
    let mut out = Vec::new();
    if let Some(child) = component.get("child") {
        let child = child.as_str().ok_or_else(|| {
            invalid_child_list(surface_id, component_id, "child must be a string id")
        })?;
        if !valid_identifier(child) {
            return Err(invalid_child_list(
                surface_id,
                component_id,
                format!("child id {child} is not a valid component identifier"),
            ));
        }
        out.push(child.to_owned());
    }
    if let Some(children) = component.get("children") {
        match children {
            Value::Array(items) => {
                for item in items {
                    let Some(child) = item.as_str() else {
                        return Err(invalid_child_list(
                            surface_id,
                            component_id,
                            "children array entries must be component id strings",
                        ));
                    };
                    if !valid_identifier(child) {
                        return Err(invalid_child_list(
                            surface_id,
                            component_id,
                            format!("child id {child} is not a valid component identifier"),
                        ));
                    }
                    out.push(child.to_owned());
                }
            }
            Value::Object(map) => {
                for key in map.keys() {
                    if !matches!(key.as_str(), "componentId" | "path") {
                        return Err(invalid_child_list(
                            surface_id,
                            component_id,
                            format!("unknown children template property {key}"),
                        ));
                    }
                }
                let component_ref =
                    map.get("componentId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            invalid_child_list(
                                surface_id,
                                component_id,
                                "children template requires string componentId",
                            )
                        })?;
                if !valid_identifier(component_ref) {
                    return Err(invalid_child_list(
                        surface_id,
                        component_id,
                        format!(
                            "children template componentId {component_ref} is not a valid component identifier"
                        ),
                    ));
                }
                let path = map.get("path").and_then(Value::as_str).ok_or_else(|| {
                    invalid_child_list(
                        surface_id,
                        component_id,
                        "children template requires string path",
                    )
                })?;
                if !valid_json_pointer(path) {
                    return Err(invalid_child_list(
                        surface_id,
                        component_id,
                        format!("children template path {path} is not a valid JSON Pointer"),
                    ));
                }
                out.push(component_ref.to_owned());
            }
            _ => {
                return Err(invalid_child_list(
                    surface_id,
                    component_id,
                    "children must be an array of ids or a template object",
                ));
            }
        }
    }
    Ok(out)
}

fn invalid_child_list(
    surface_id: &str,
    component_id: &str,
    detail: impl Into<String>,
) -> ValidationError {
    ValidationError::InvalidChildList {
        surface_id: surface_id.to_owned(),
        component_id: component_id.to_owned(),
        detail: detail.into(),
    }
}

/// Validates `value` against the JSON Schema subset used for function
/// arguments and resume payloads.
///
/// Supports `type` (string or array), `const`, `enum`, `required`,
/// `properties`, `additionalProperties`, `items`, `minItems`, `maxItems`,
/// `minProperties`, `maxProperties`, `minLength`, `maxLength`, numeric
/// bounds, `allOf`, `anyOf`, `oneOf`, `not`, `if`/`then`/`else`, string
/// `format` (`date`, `time`, `date-time`), and string `pattern` (the
/// dependency-free regular-expression subset documented in `pattern.rs`).
/// Unknown `format` names are ignored, per JSON Schema annotation semantics.
pub fn validate_against_schema(value: &Value, schema: &Value) -> Result<(), ValidationError> {
    validate_at(value, schema, schema, "$", 0)
}

const MAX_SCHEMA_DEPTH: usize = 128;

fn validate_at(
    value: &Value,
    schema: &Value,
    root: &Value,
    location: &str,
    depth: usize,
) -> Result<(), ValidationError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(schema_error(location, "schema nesting is too deep".into()));
    }
    match schema {
        Value::Bool(true) | Value::Null => return Ok(()),
        Value::Bool(false) => {
            return Err(schema_error(location, "schema rejects every value".into()));
        }
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str)
                && let Some(resolved) = resolve_local_ref(root, reference)
            {
                validate_at(value, resolved, root, location, depth + 1)?;
            }
            if let Some(allowed) = object.get("enum").and_then(Value::as_array)
                && !allowed.iter().any(|candidate| candidate == value)
            {
                return Err(schema_error(
                    location,
                    format!("value is not one of {allowed:?}"),
                ));
            }
            if let Some(expected) = object.get("const")
                && value != expected
            {
                return Err(schema_error(
                    location,
                    format!("value must equal {expected}"),
                ));
            }
            if let Some(types) = object.get("type")
                && !matches_type(value, types)
            {
                return Err(schema_error(
                    location,
                    format!(
                        "expected {}, found {}",
                        describe_types(types),
                        json_kind(value)
                    ),
                ));
            }
            if let Some(all_of) = object.get("allOf").and_then(Value::as_array) {
                for sub_schema in all_of {
                    validate_at(value, sub_schema, root, location, depth + 1)?;
                }
            }
            if let Some(any_of) = object.get("anyOf").and_then(Value::as_array) {
                let mut first_error = None;
                let mut matched = false;
                for sub_schema in any_of {
                    match validate_at(value, sub_schema, root, location, depth + 1) {
                        Ok(()) => {
                            matched = true;
                            break;
                        }
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if !matched {
                    let detail = first_error
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "no anyOf branch matched".to_owned());
                    return Err(schema_error(
                        location,
                        format!("value does not match anyOf ({detail})"),
                    ));
                }
            }
            if let Some(one_of) = object.get("oneOf").and_then(Value::as_array) {
                let mut matches = 0usize;
                let mut first_error = None;
                for sub_schema in one_of {
                    match validate_at(value, sub_schema, root, location, depth + 1) {
                        Ok(()) => matches += 1,
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if matches != 1 {
                    let detail = if matches == 0 {
                        first_error
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| "no oneOf branch matched".to_owned())
                    } else {
                        format!("{matches} oneOf branches matched")
                    };
                    return Err(schema_error(
                        location,
                        format!("value must match exactly one oneOf branch ({detail})"),
                    ));
                }
            }
            if let Some(not_schema) = object.get("not")
                && validate_at(value, not_schema, root, location, depth + 1).is_ok()
            {
                return Err(schema_error(
                    location,
                    "value must not match `not` schema".into(),
                ));
            }
            if let Some(if_schema) = object.get("if") {
                if validate_at(value, if_schema, root, location, depth + 1).is_ok() {
                    if let Some(then_schema) = object.get("then") {
                        validate_at(value, then_schema, root, location, depth + 1)?;
                    }
                } else if let Some(else_schema) = object.get("else") {
                    validate_at(value, else_schema, root, location, depth + 1)?;
                }
            }
            if let Value::Object(map) = value {
                validate_object(map, object, root, location, depth)?;
            }
            if let Value::Array(items) = value
                && let Some(items_schema) = object.get("items")
            {
                for (index, item) in items.iter().enumerate() {
                    let item_location = format!("{location}[{index}]");
                    match items_schema {
                        Value::Array(prefix) => {
                            if let Some(subschema) = prefix.get(index) {
                                validate_at(item, subschema, root, &item_location, depth + 1)?;
                            }
                        }
                        _ => {
                            validate_at(item, items_schema, root, &item_location, depth + 1)?;
                        }
                    }
                }
            }
            if let Value::Array(items) = value {
                if let Some(min_items) = object.get("minItems").and_then(Value::as_u64)
                    && (items.len() as u64) < min_items
                {
                    return Err(schema_error(
                        location,
                        format!("expected at least {min_items} items"),
                    ));
                }
                if let Some(max_items) = object.get("maxItems").and_then(Value::as_u64)
                    && (items.len() as u64) > max_items
                {
                    return Err(schema_error(
                        location,
                        format!("expected at most {max_items} items"),
                    ));
                }
                if object.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
                    for (index, item) in items.iter().enumerate() {
                        if items[..index].iter().any(|existing| existing == item) {
                            return Err(schema_error(
                                location,
                                format!("items must be unique (duplicate at index {index})"),
                            ));
                        }
                    }
                }
            }
            if let Value::String(text) = value {
                let length = text.chars().count() as u64;
                if let Some(min_length) = object.get("minLength").and_then(Value::as_u64)
                    && length < min_length
                {
                    return Err(schema_error(
                        location,
                        format!("string must have at least {min_length} characters"),
                    ));
                }
                if let Some(max_length) = object.get("maxLength").and_then(Value::as_u64)
                    && length > max_length
                {
                    return Err(schema_error(
                        location,
                        format!("string must have at most {max_length} characters"),
                    ));
                }
                if let Some(pattern) = object.get("pattern").and_then(Value::as_str) {
                    match crate::pattern::is_match(pattern, text) {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(schema_error(
                                location,
                                format!("string does not match pattern {pattern:?}"),
                            ));
                        }
                        Err(error) => {
                            return Err(schema_error(
                                location,
                                format!("invalid pattern {pattern:?}: {error}"),
                            ));
                        }
                    }
                }
                if let Some(format) = object.get("format").and_then(Value::as_str) {
                    validate_string_format(text, format, location)?;
                }
            }
            if let Some(number) = value.as_f64() {
                validate_number(number, object, location)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_object(
    value: &Map<String, Value>,
    schema: &Map<String, Value>,
    root: &Value,
    location: &str,
    depth: usize,
) -> Result<(), ValidationError> {
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !value.contains_key(key) {
                return Err(schema_error(
                    location,
                    format!("missing required property {key}"),
                ));
            }
        }
    }
    if let Some(min_properties) = schema.get("minProperties").and_then(Value::as_u64)
        && (value.len() as u64) < min_properties
    {
        return Err(schema_error(
            location,
            format!("expected at least {min_properties} properties"),
        ));
    }
    if let Some(max_properties) = schema.get("maxProperties").and_then(Value::as_u64)
        && (value.len() as u64) > max_properties
    {
        return Err(schema_error(
            location,
            format!("expected at most {max_properties} properties"),
        ));
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(properties) = properties {
        for (key, subschema) in properties {
            if let Some(inner) = value.get(key) {
                validate_at(
                    inner,
                    subschema,
                    root,
                    &format!("{location}.{key}"),
                    depth + 1,
                )?;
            }
        }
    }
    if let Some(additional) = schema.get("additionalProperties") {
        for (key, inner) in value {
            if properties.is_some_and(|properties| properties.contains_key(key)) {
                continue;
            }
            match additional {
                Value::Bool(false) => {
                    return Err(schema_error(
                        location,
                        format!("additional property {key} is not allowed"),
                    ));
                }
                Value::Bool(true) | Value::Null => {}
                subschema => {
                    validate_at(
                        inner,
                        subschema,
                        root,
                        &format!("{location}.{key}"),
                        depth + 1,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn validate_number(
    number: f64,
    schema: &Map<String, Value>,
    location: &str,
) -> Result<(), ValidationError> {
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
        && number < minimum
    {
        return Err(schema_error(
            location,
            format!("value must be >= {minimum}"),
        ));
    }
    if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
        && number > maximum
    {
        return Err(schema_error(
            location,
            format!("value must be <= {maximum}"),
        ));
    }
    if let Some(minimum) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
        && number <= minimum
    {
        return Err(schema_error(location, format!("value must be > {minimum}")));
    }
    if let Some(maximum) = schema.get("exclusiveMaximum").and_then(Value::as_f64)
        && number >= maximum
    {
        return Err(schema_error(location, format!("value must be < {maximum}")));
    }
    Ok(())
}

fn validate_string_format(text: &str, format: &str, location: &str) -> Result<(), ValidationError> {
    let valid = match format {
        "date" => is_valid_date(text),
        "time" => is_valid_time(text, false),
        "date-time" => is_valid_date_time(text),
        _ => return Ok(()),
    };
    if valid {
        Ok(())
    } else {
        Err(schema_error(
            location,
            format!("string does not match format `{format}`"),
        ))
    }
}

fn is_valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Some(year) = parse_ascii_digits(&bytes[0..4]) else {
        return false;
    };
    let Some(month) = parse_ascii_digits(&bytes[5..7]) else {
        return false;
    };
    let Some(day) = parse_ascii_digits(&bytes[8..10]) else {
        return false;
    };
    let Some(max_day) = days_in_month(year, month) else {
        return false;
    };
    day >= 1 && day <= max_day
}

fn is_valid_date_time(text: &str) -> bool {
    let Some((date, rest)) = text.split_once(['T', 't']) else {
        return false;
    };
    is_valid_date(date) && is_valid_time(rest, true)
}

fn is_valid_time(text: &str, require_offset: bool) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 5 || bytes[2] != b':' {
        return false;
    }
    let Some(hour) = parse_ascii_digits(&bytes[0..2]) else {
        return false;
    };
    let Some(minute) = parse_ascii_digits(&bytes[3..5]) else {
        return false;
    };
    if hour > 23 || minute > 59 {
        return false;
    }
    let mut index = 5;
    if bytes.get(index) == Some(&b':') {
        if bytes.len() < index + 3 {
            return false;
        }
        let Some(second) = parse_ascii_digits(&bytes[index + 1..index + 3]) else {
            return false;
        };
        if second > 59 {
            return false;
        }
        index += 3;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return false;
        }
    }
    if index == bytes.len() {
        return !require_offset;
    }
    match bytes[index] {
        b'Z' | b'z' => index += 1,
        b'+' | b'-' => {
            if bytes.len() != index + 6 || bytes[index + 3] != b':' {
                return false;
            }
            let Some(offset_hour) = parse_ascii_digits(&bytes[index + 1..index + 3]) else {
                return false;
            };
            let Some(offset_minute) = parse_ascii_digits(&bytes[index + 4..index + 6]) else {
                return false;
            };
            if offset_hour > 23 || offset_minute > 59 {
                return false;
            }
            index += 6;
        }
        _ => return false,
    }
    index == bytes.len()
}

fn parse_ascii_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0u32;
    for byte in bytes {
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn days_in_month(year: u32, month: u32) -> Option<u32> {
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => return None,
    };
    Some(days)
}

fn matches_type(value: &Value, types: &Value) -> bool {
    match types {
        Value::String(kind) => matches_kind(value, kind),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .any(|kind| matches_kind(value, kind)),
        _ => true,
    }
}

fn matches_kind(value: &Value, kind: &str) -> bool {
    match kind {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    }
}

fn describe_types(types: &Value) -> String {
    match types {
        Value::String(kind) => kind.clone(),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "value".to_owned(),
    }
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    if !pointer.starts_with('/') {
        return None;
    }
    let mut current = root;
    for token in pointer[1..].split('/') {
        let token = token.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&token)?,
            Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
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
    fn component_identifiers_use_xid_character_classes() {
        assert!(valid_identifier("root"));
        assert!(valid_identifier("_private"));
        assert!(valid_identifier("caf\u{e9}"));
        assert!(valid_identifier("e\u{301}"));
        assert!(!valid_identifier("with-dash"));
        assert!(!valid_identifier("1st"));
        assert!(!valid_identifier("\u{301}leading-combining"));
        assert!(!valid_identifier(""));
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

        let escaped =
            vec![Component::new("root", "Text").with("text", json!({ "@path": "/a~0b/c~1d" }))];
        catalog
            .validate_components("s", &escaped, true)
            .expect("valid JSON Pointer escapes");
        let bad_escape =
            vec![Component::new("root", "Text").with("text", json!({ "@path": "/a~2b" }))];
        assert!(catalog.validate_components("s", &bad_escape, true).is_err());
    }

    #[test]
    fn incremental_update_may_reference_existing_children() {
        let catalog = Catalog::basic();
        let update = AgentMessage::update_components(
            "s",
            vec![Component::new("summary", "Column").with("children", json!(["existing_child"]))],
        );
        catalog
            .validate_message(&update)
            .expect("fragment may reference previously sent child");

        let shape = AgentMessage::update_components(
            "s",
            vec![Component::new("summary", "Column").with("children", json!([1]))],
        );
        assert!(matches!(
            catalog.validate_message(&shape),
            Err(ValidationError::InvalidChildList { .. })
        ));
    }

    #[test]
    fn child_template_object_is_validated() {
        let catalog = Catalog::basic();
        let components = vec![
            Component::new("root", "List").with(
                "children",
                json!({ "componentId": "item", "path": "/items" }),
            ),
            Component::new("item", "Text").with("text", json!({ "@path": "title" })),
        ];
        let error = catalog
            .validate_components("s", &components, true)
            .expect_err("relative path is not a JSON Pointer");
        assert!(
            matches!(error, ValidationError::InvalidPath { .. }),
            "{error}"
        );

        let mut valid = components;
        valid[1] = Component::new("item", "Text").with("text", json!({ "@path": "/title" }));
        catalog
            .validate_components("s", &valid, true)
            .expect("valid template child list");

        let missing_path =
            vec![Component::new("root", "List").with("children", json!({ "componentId": "item" }))];
        assert!(matches!(
            catalog.validate_components("s", &missing_path, true),
            Err(ValidationError::InvalidChildList { .. })
        ));
        let extra = vec![Component::new("root", "List").with(
            "children",
            json!({ "componentId": "root", "path": "/items", "extra": 1 }),
        )];
        assert!(matches!(
            catalog.validate_components("s", &extra, true),
            Err(ValidationError::InvalidChildList { .. })
        ));
    }

    #[test]
    fn action_and_function_call_validation() {
        let catalog = Catalog::basic();
        let valid = vec![
            Component::new("root", "Column").with("children", json!(["btn"])),
            Component::new("btn", "Button").with("child", "label").with(
                "action",
                json!({ "event": { "name": "approve", "context": { "ok": true } } }),
            ),
            Component::new("label", "Text").with("text", "Approve"),
        ];
        catalog
            .validate_components("s", &valid, true)
            .expect("valid action");

        let mut empty_name = valid.clone();
        empty_name[1] = Component::new("btn", "Button")
            .with("child", "label")
            .with("action", json!({ "event": { "name": "  " } }));
        assert!(matches!(
            catalog.validate_components("s", &empty_name, true),
            Err(ValidationError::InvalidField { .. })
        ));

        let mut both = valid.clone();
        both[1] = Component::new("btn", "Button").with("child", "label").with(
            "action",
            json!({
                "event": { "name": "approve" },
                "functionCall": { "@call": "openUrl", "args": { "url": "https://example.com" } }
            }),
        );
        assert!(matches!(
            catalog.validate_components("s", &both, true),
            Err(ValidationError::InvalidField { .. })
        ));

        let mut missing_call = valid;
        missing_call[1] = Component::new("btn", "Button")
            .with("child", "label")
            .with("action", json!({ "functionCall": { "args": {} } }));
        assert!(matches!(
            catalog.validate_components("s", &missing_call, true),
            Err(ValidationError::InvalidField { .. })
        ));

        let unknown_binding = vec![
            Component::new("root", "Column").with("children", json!(["t"])),
            Component::new("t", "Text").with("text", json!({ "@call": "getWeather", "args": {} })),
        ];
        assert!(matches!(
            catalog.validate_components("s", &unknown_binding, true),
            Err(ValidationError::UnknownFunction { .. })
        ));

        let passive_open_url = vec![
            Component::new("root", "Column").with("children", json!(["btn"])),
            Component::new("btn", "Button").with("child", "label").with(
                "disabled",
                json!({ "@call": "openUrl", "args": { "url": "https://example.com" } }),
            ),
            Component::new("label", "Text").with("text", "Approve"),
        ];
        assert!(matches!(
            catalog.validate_components("s", &passive_open_url, true),
            Err(ValidationError::FunctionNotAllowed { .. })
        ));
    }

    #[test]
    fn catalog_call_renderer_and_agent_responses_validate() {
        let catalog = Catalog::from_value(&json!({
            "catalogId": "travel:v1",
            "components": { "Text": {} },
            "functions": {
                "lookup": {
                    "type": "object",
                    "returnType": "any",
                    "required": ["@call", "args"],
                    "allowedCallers": "rendererOrAgent",
                    "properties": {
                        "@call": { "const": "lookup" },
                        "args": {
                            "type": "object",
                            "required": ["id"],
                            "properties": { "id": { "type": "string" } },
                            "additionalProperties": false
                        }
                    }
                },
                "rendererOnlyFn": {
                    "type": "object",
                    "returnType": "any",
                    "allowedCallers": "rendererOnly",
                    "properties": { "@call": { "const": "rendererOnlyFn" } }
                },
                "agentOnlyFn": {
                    "type": "object",
                    "returnType": "any",
                    "allowedCallers": "agentOnly",
                    "properties": { "@call": { "const": "agentOnlyFn" } }
                }
            }
        }))
        .expect("catalog");

        let ok = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id: Some("s".into()),
            function_call_id: "c1".into(),
            call_function: FunctionCall::new("lookup")
                .with_catalog("travel:v1")
                .with_arg("id", "abc"),
        });
        catalog.validate_message(&ok).expect("agent call ok");

        let bad_args = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id: None,
            function_call_id: "c2".into(),
            call_function: FunctionCall::new("lookup")
                .with_catalog("travel:v1")
                .with_arg("id", 4),
        });
        assert!(matches!(
            catalog.validate_message(&bad_args),
            Err(ValidationError::SchemaViolation { .. })
        ));

        let not_allowed = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id: None,
            function_call_id: "c3".into(),
            call_function: FunctionCall::new("rendererOnlyFn").with_catalog("travel:v1"),
        });
        assert!(matches!(
            catalog.validate_message(&not_allowed),
            Err(ValidationError::FunctionNotAllowed { .. })
        ));

        let agent_only = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id: Some("s".into()),
            function_call_id: "c4".into(),
            call_function: FunctionCall::new("agentOnlyFn")
                .with_catalog("travel:v1")
                .with_arg("x", 1),
        });
        catalog
            .validate_message(&agent_only)
            .expect("agentOnly callable by agent");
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
    fn schema_validation_supports_combinators_and_bounds() {
        let approval = json!({
            "oneOf": [
                { "type": "boolean" },
                {
                    "type": "object",
                    "required": ["approved"],
                    "properties": { "approved": { "type": "boolean" } }
                }
            ]
        });
        validate_against_schema(&json!(true), &approval).expect("bool");
        validate_against_schema(&json!({ "approved": false }), &approval).expect("object");
        assert!(validate_against_schema(&json!({ "approved": "yes" }), &approval).is_err());
        assert!(validate_against_schema(&json!([1]), &approval).is_err());

        let complex = json!({
            "type": ["string", "null"],
            "const": "ok",
            "allOf": [{ "minLength": 2 }],
            "not": { "const": "bad" }
        });
        validate_against_schema(&json!("ok"), &complex).expect("const");
        assert!(validate_against_schema(&json!("no"), &complex).is_err());

        let object = json!({
            "type": "object",
            "properties": { "a": { "type": "integer", "minimum": 1, "maximum": 3 } },
            "additionalProperties": false
        });
        validate_against_schema(&json!({ "a": 2 }), &object).expect("bounds");
        assert!(validate_against_schema(&json!({ "a": 4 }), &object).is_err());
        assert!(validate_against_schema(&json!({ "b": 1 }), &object).is_err());

        let any = json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] });
        validate_against_schema(&json!(1), &any).expect("anyOf");
        assert!(validate_against_schema(&json!(true), &any).is_err());

        let arrays = json!({
            "type": "array",
            "items": { "type": "string" },
            "minItems": 1,
            "maxItems": 2
        });
        validate_against_schema(&json!(["a"]), &arrays).expect("array");
        assert!(validate_against_schema(&json!([]), &arrays).is_err());
        assert!(validate_against_schema(&json!(["a", "b", "c"]), &arrays).is_err());
    }

    #[test]
    fn catalog_function_definitions_require_return_type() {
        let error = Catalog::from_value(&json!({
            "catalogId": "travel:v1",
            "functions": { "lookup": { "type": "object" } }
        }))
        .expect_err("missing returnType");
        assert!(
            error.to_string().contains("returnType is required"),
            "{error}"
        );

        let error = Catalog::from_value(&json!({
            "catalogId": "travel:v1",
            "functions": { "lookup": { "type": "object", "returnType": "nope" } }
        }))
        .expect_err("bad returnType");
        assert!(
            error.to_string().contains("unsupported returnType"),
            "{error}"
        );
        assert_eq!(
            Catalog::basic().functions["openUrl"]["returnType"],
            json!("void")
        );
    }

    #[test]
    fn renderer_messages_validate_against_catalog() {
        let catalog = Catalog::from_value(&json!({
            "catalogId": "travel:v1",
            "components": { "Text": {} },
            "functions": {
                "lookup": {
                    "type": "object",
                    "returnType": "any",
                    "allowedCallers": "rendererOrAgent",
                    "properties": {
                        "@call": { "const": "lookup" },
                        "args": {
                            "type": "object",
                            "required": ["id"],
                            "properties": { "id": { "type": "string" } },
                            "additionalProperties": false
                        }
                    }
                },
                "agentOnlyFn": {
                    "type": "object",
                    "returnType": "any",
                    "allowedCallers": "agentOnly",
                    "properties": { "@call": { "const": "agentOnlyFn" } }
                }
            }
        }))
        .expect("catalog");

        let action = Action {
            name: "approve".into(),
            surface_id: "s1".into(),
            source_component_id: "btn".into(),
            catalog_id: None,
            timestamp: "2026-12-18T00:00:00Z".into(),
            context: Map::new(),
            user_message: None,
            metadata: None,
        };
        catalog
            .validate_renderer_message(&RendererMessage::Action(action.clone()))
            .expect("valid action");
        let mut empty = action;
        empty.source_component_id = " ".into();
        assert!(matches!(
            catalog.validate_renderer_message(&RendererMessage::Action(empty)),
            Err(ValidationError::InvalidField { .. })
        ));

        let valid_call = CallAgentFunction {
            surface_id: "s1".into(),
            function_call_id: "c1".into(),
            call_function: FunctionCall::new("lookup")
                .with_catalog("travel:v1")
                .with_arg("id", "x"),
        };
        catalog
            .validate_renderer_message(&RendererMessage::CallAgentFunction(valid_call.clone()))
            .expect("valid agent function call");

        let mut bad_args = valid_call.clone();
        bad_args.function_call_id = "c2".into();
        bad_args.call_function = FunctionCall::new("lookup")
            .with_catalog("travel:v1")
            .with_arg("id", 2);
        assert!(matches!(
            catalog.validate_renderer_message(&RendererMessage::CallAgentFunction(bad_args)),
            Err(ValidationError::SchemaViolation { .. })
        ));

        let mut forbidden = valid_call;
        forbidden.function_call_id = "c3".into();
        forbidden.call_function = FunctionCall::new("agentOnlyFn").with_catalog("travel:v1");
        assert!(matches!(
            catalog.validate_renderer_message(&RendererMessage::CallAgentFunction(forbidden)),
            Err(ValidationError::FunctionNotAllowed { .. })
        ));

        catalog
            .validate_renderer_message(&RendererMessage::RendererFunctionResponse(
                RendererFunctionResponse::success("c4", json!(null)),
            ))
            .expect("void response");
        let contradictory = RendererFunctionResponse {
            function_call_id: "c4".into(),
            value: Some(json!(1)),
            error: Some(FunctionError::new("E", "boom")),
        };
        assert!(matches!(
            catalog.validate_renderer_message(&RendererMessage::RendererFunctionResponse(
                contradictory
            )),
            Err(ValidationError::InvalidField { .. })
        ));
    }

    #[test]
    fn basic_component_schemas_validate_required_fields() {
        let catalog = Catalog::basic();
        for name in BASIC_COMPONENTS {
            let schema = catalog.components.get(*name).expect("schema declared");
            assert_ne!(schema, &json!({ "type": "object" }), "{name} schema");
        }
        let valid = vec![
            Component::new("root", "Column").with("children", json!(["picker", "when"])),
            Component::new("picker", "ChoicePicker")
                .with("label", "Pick")
                .with("options", json!([{ "label": "A", "value": "a" }]))
                .with("value", json!({ "@path": "/pick" })),
            Component::new("when", "DateTimeInput")
                .with("label", "When")
                .with("value", json!({ "@path": "/when" }))
                .with("enableDate", true)
                .with("min", "2026-01-01"),
        ];
        catalog
            .validate_components("s", &valid, true)
            .expect("valid form components");

        let mut missing_value = valid.clone();
        missing_value[1] = Component::new("picker", "ChoicePicker")
            .with("options", json!([{ "label": "A", "value": "a" }]));
        assert!(matches!(
            catalog.validate_components("s", &missing_value, true),
            Err(ValidationError::SchemaViolation { .. })
        ));

        let mut bad_option = valid.clone();
        bad_option[1] = Component::new("picker", "ChoicePicker")
            .with("options", json!([{ "label": "A", "value": 1 }]))
            .with("value", json!([]));
        assert!(matches!(
            catalog.validate_components("s", &bad_option, true),
            Err(ValidationError::SchemaViolation { .. })
        ));

        let mut bad_date = valid;
        bad_date[2] = Component::new("when", "DateTimeInput")
            .with("value", "")
            .with("min", "2026-02-30");
        assert!(matches!(
            catalog.validate_components("s", &bad_date, true),
            Err(ValidationError::SchemaViolation { .. })
        ));
    }

    #[test]
    fn extended_catalog_declares_diff_component() {
        let basic = Catalog::basic();
        assert!(!basic.has_component("Diff"));
        let extended = Catalog::extended();
        assert_eq!(extended.id, EXTENDED_CATALOG_ID);
        assert!(extended.has_component("Diff"));
        for name in EXTENDED_COMPONENTS {
            assert!(extended.has_component(name));
        }
        let components = vec![Component::new("root", "Diff").with(
            "lines",
            json!([
                { "text": "same", "kind": "unchanged" },
                { "text": "new", "kind": "added" },
                { "text": "ctx", "kind": "from_ctx" }
            ]),
        )];
        extended
            .validate_components("s", &components, true)
            .expect("diff surface");
        let bad = vec![
            Component::new("root", "Diff").with("lines", json!([{ "text": "x", "kind": "bogus" }])),
        ];
        assert!(matches!(
            extended.validate_components("s", &bad, true),
            Err(ValidationError::SchemaViolation { .. })
        ));
    }

    #[test]
    fn schema_validation_checks_date_time_formats() {
        let date = json!({ "type": "string", "format": "date" });
        validate_against_schema(&json!("2024-02-29"), &date).expect("leap day");
        validate_against_schema(&json!("2026-12-19"), &date).expect("date");
        assert!(validate_against_schema(&json!("2025-02-29"), &date).is_err());
        assert!(validate_against_schema(&json!("2026-13-01"), &date).is_err());
        assert!(validate_against_schema(&json!("2026-1-01"), &date).is_err());

        let time = json!({ "type": "string", "format": "time" });
        validate_against_schema(&json!("12:30"), &time).expect("short time");
        validate_against_schema(&json!("12:30:00.250Z"), &time).expect("offset time");
        assert!(validate_against_schema(&json!("24:00:00"), &time).is_err());
        assert!(validate_against_schema(&json!("12:60:00"), &time).is_err());

        let date_time = json!({ "type": "string", "format": "date-time" });
        validate_against_schema(&json!("2026-12-18T00:00:00Z"), &date_time).expect("utc");
        validate_against_schema(&json!("2026-12-18T08:00:00+08:00"), &date_time).expect("offset");
        assert!(validate_against_schema(&json!("2026-12-18 00:00:00"), &date_time).is_err());
        assert!(validate_against_schema(&json!("2026-02-30T00:00:00Z"), &date_time).is_err());

        validate_against_schema(
            &json!("anything"),
            &json!({ "type": "string", "format": "custom" }),
        )
        .expect("unknown format is an annotation");
    }

    #[test]
    fn schema_validation_checks_pattern_subset() {
        let identifier = json!({
            "type": "string",
            "pattern": "^[A-Za-z_][A-Za-z0-9_]*$"
        });
        validate_against_schema(&json!("valid_id"), &identifier).expect("identifier");
        assert!(validate_against_schema(&json!("1bad"), &identifier).is_err());
        assert!(validate_against_schema(&json!("has-dash"), &identifier).is_err());

        let search = json!({ "pattern": "\\d{4}-\\d{2}-\\d{2}" });
        validate_against_schema(&json!("date 2026-12-19 ok"), &search).expect("unanchored search");
        assert!(validate_against_schema(&json!("date 26-12-19"), &search).is_err());

        let alternation = json!({ "pattern": "^(cat|dog)s?$" });
        validate_against_schema(&json!("cats"), &alternation).expect("alternation");
        validate_against_schema(&json!("dog"), &alternation).expect("alternative");
        assert!(validate_against_schema(&json!("cow"), &alternation).is_err());

        let negated = json!({ "pattern": "^[^0-9]+$" });
        validate_against_schema(&json!("abc"), &negated).expect("negated class");
        assert!(validate_against_schema(&json!("ab1"), &negated).is_err());

        let unsupported = json!({ "pattern": "(?=x)" });
        let error =
            validate_against_schema(&json!("x"), &unsupported).expect_err("lookahead rejected");
        assert!(error.to_string().contains("unsupported group"));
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
