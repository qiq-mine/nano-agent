//! Wire types for the A2UI v1.0 protocol.
//!
//! Agent-to-renderer messages ([`AgentMessage`]) and renderer-to-agent
//! messages ([`RendererMessage`]) serialize as a JSON object with a
//! `"version": "1.0"` field plus exactly one message key, for example
//! `{"version":"1.0","createSurface":{...}}`.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use thiserror::Error;

/// Protocol version emitted and accepted by this crate.
pub const PROTOCOL_VERSION: &str = "1.0";

/// Error returned when an A2UI envelope cannot be encoded or decoded.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum MessageError {
    /// The envelope carried a different protocol version.
    #[error("unsupported A2UI version: {0}")]
    UnsupportedVersion(String),
    /// The envelope had no message key besides `version`.
    #[error("A2UI envelope has no message key")]
    MissingKey,
    /// More than one key was present besides `version`.
    #[error("A2UI envelope has multiple message keys: {0}")]
    MultipleKeys(String),
    /// A message key this crate does not know.
    #[error("unknown A2UI message key: {0}")]
    UnknownKey(String),
    /// Payload deserialization failed.
    #[error("malformed A2UI message: {0}")]
    Malformed(String),
}

/// A single flat component definition on a surface.
///
/// Components form an adjacency list: parents reference children by `id`
/// through properties such as `child` and `children`, and chair-level
/// properties (`component` type, bindings like `{"@path": "/x"}`) sit next
/// to `id` in the same object.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Component(pub Map<String, Value>);

impl Component {
    /// Creates an empty component with `id` and `component` set.
    pub fn new(id: impl Into<String>, component: impl Into<String>) -> Self {
        let mut map = Map::new();
        map.insert("id".to_owned(), Value::String(id.into()));
        map.insert("component".to_owned(), Value::String(component.into()));
        Self(map)
    }

    /// Sets or replaces one property, returning `self`.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }

    /// Returns the component instance id, when present and a string.
    pub fn id(&self) -> Option<&str> {
        self.0.get("id").and_then(Value::as_str)
    }

    /// Returns the component type name, when present and a string.
    pub fn component_type(&self) -> Option<&str> {
        self.0.get("component").and_then(Value::as_str)
    }

    /// Returns one property value.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }
}

/// A catalog function call: `{"@call": name, "catalogId": ..., "args": {...}}`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FunctionCall {
    /// Function name declared by the catalog.
    #[serde(rename = "@call")]
    pub name: String,
    /// Catalog that declares the function, when not the surface default.
    #[serde(rename = "catalogId", default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    /// Arguments object; binds may use `{"@path": ...}` values.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub args: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FunctionCallWire {
    #[serde(rename = "@call")]
    name: String,
    #[serde(rename = "catalogId", default)]
    catalog_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_args")]
    args: Value,
}

fn deserialize_args<'de, D>(deserializer: D) -> Result<Value, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(
            "function `args` must be a JSON object",
        ))
    }
}

impl<'de> Deserialize<'de> for FunctionCall {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = FunctionCallWire::deserialize(deserializer)?;
        validate_function_call_parts(&wire.name, wire.catalog_id.as_deref())
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            name: wire.name,
            catalog_id: wire.catalog_id,
            args: wire.args,
        })
    }
}

fn validate_function_call_parts(name: &str, catalog_id: Option<&str>) -> Result<(), String> {
    if name.is_empty() {
        return Err("function call `@call` must not be empty".to_owned());
    }
    if name.starts_with('@') && name != "@index" {
        return Err(format!(
            "reserved function call `{name}` is not supported; only `@index` may start with `@`"
        ));
    }
    if name == "@index" && catalog_id.is_some() {
        return Err("system function `@index` must not declare `catalogId`".to_owned());
    }
    if let Some(catalog_id) = catalog_id
        && catalog_id.is_empty()
    {
        return Err("function call `catalogId` must not be empty".to_owned());
    }
    Ok(())
}

impl FunctionCall {
    /// Creates a call to `name` with no arguments.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            catalog_id: None,
            args: Value::Null,
        }
    }

    /// Sets the owning catalog id.
    pub fn with_catalog(mut self, catalog_id: impl Into<String>) -> Self {
        self.catalog_id = Some(catalog_id.into());
        self
    }

    /// Sets one argument.
    pub fn with_arg(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        let args = match &mut self.args {
            Value::Object(map) => map,
            other => {
                *other = Value::Object(Map::new());
                match &mut self.args {
                    Value::Object(map) => map,
                    _ => unreachable!(),
                }
            }
        };
        args.insert(key.into(), value.into());
        self
    }

    /// Sets the whole arguments value.
    pub fn with_args(mut self, args: impl Into<Value>) -> Self {
        self.args = args.into();
        self
    }
}

/// Structured error returned for a function call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionError {
    /// Machine-readable error code.
    pub code: String,
    /// Human-readable error message.
    pub message: String,
}

impl std::fmt::Display for FunctionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl FunctionError {
    /// Creates an error with the given code and message.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Payload of a `createSurface` message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSurface {
    /// Unique surface identifier within the renderer conversation.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// Default catalog for components without their own `@catalogId`.
    #[serde(rename = "catalogId", default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    /// When true the renderer attaches the full data model to later messages.
    #[serde(rename = "sendDataModel", default, skip_serializing_if = "is_false")]
    pub send_data_model: bool,
    /// Initial flat component list; one entry must have id `root`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<Component>,
    /// Initial root data model object.
    #[serde(rename = "dataModel", default, skip_serializing_if = "Option::is_none")]
    pub data_model: Option<Value>,
    /// Optional surface-level extension metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

const fn is_false(value: &bool) -> bool {
    !*value
}

/// Payload of an `updateComponents` message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateComponents {
    /// Target surface.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// Flat component list; entries replace same-id definitions.
    pub components: Vec<Component>,
}

/// Payload of an `updateDataModel` message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateDataModel {
    /// Target surface.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// RFC 6901 JSON Pointer; missing or `"/"` replaces the whole model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Value stored at `path`; `null` deletes the key in v1.0.
    pub value: Value,
}

/// Payload of a `deleteSurface` message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteSurface {
    /// Surface to unmount.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
}

/// Payload of a `callRendererFunction` message (v1.0).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CallRendererFunction {
    /// Surface whose data model is the evaluation context, when scoped.
    #[serde(rename = "surfaceId", default, skip_serializing_if = "Option::is_none")]
    pub surface_id: Option<String>,
    /// Correlation id copied into the renderer's response.
    #[serde(rename = "functionCallId")]
    pub function_call_id: String,
    /// Function to execute on the renderer.
    #[serde(rename = "callFunction")]
    pub call_function: FunctionCall,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallRendererFunctionWire {
    #[serde(rename = "surfaceId", default)]
    surface_id: Option<String>,
    #[serde(rename = "functionCallId")]
    function_call_id: String,
    #[serde(rename = "callFunction")]
    call_function: FunctionCall,
}

impl<'de> Deserialize<'de> for CallRendererFunction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = CallRendererFunctionWire::deserialize(deserializer)?;
        if wire
            .call_function
            .catalog_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(serde::de::Error::custom(
                "callRendererFunction.callFunction.catalogId is required in A2UI v1.0",
            ));
        }
        Ok(Self {
            surface_id: wire.surface_id,
            function_call_id: wire.function_call_id,
            call_function: wire.call_function,
        })
    }
}

/// Payload of an `agentFunctionResponse` message (v1.0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentFunctionResponse {
    /// Correlation id of the renderer's `callAgentFunction`.
    pub function_call_id: String,
    /// Return value on success; mutually exclusive with `error`.
    pub value: Option<Value>,
    /// Structured error on failure; mutually exclusive with `value`.
    pub error: Option<FunctionError>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FunctionResponseWire {
    #[serde(rename = "functionCallId")]
    function_call_id: String,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    value: Option<Option<Value>>,
    #[serde(default, deserialize_with = "deserialize_present_error")]
    error: Option<Option<FunctionError>>,
}

fn deserialize_present_value<'de, D>(deserializer: D) -> Result<Option<Option<Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<Value>::deserialize(deserializer).map(Some)
}

fn deserialize_present_error<'de, D>(
    deserializer: D,
) -> Result<Option<Option<FunctionError>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<FunctionError>::deserialize(deserializer).map(Some)
}

impl FunctionResponseWire {
    fn into_parts(self) -> Result<(String, Option<Value>, Option<FunctionError>), String> {
        if matches!(self.error, Some(None)) {
            return Err("function response `error` must be an object".to_owned());
        }
        let has_value = self.value.is_some();
        let has_error = self.error.is_some();
        if has_value == has_error {
            return Err(
                "function response must contain exactly one of `value` or `error`".to_owned(),
            );
        }
        let value = match self.value {
            Some(Some(value)) => Some(value),
            Some(None) => Some(Value::Null),
            None => None,
        };
        let error = self.error.flatten();
        Ok((self.function_call_id, value, error))
    }
}

fn deserialize_function_response<'de, D>(
    deserializer: D,
) -> Result<(String, Option<Value>, Option<FunctionError>), D::Error>
where
    D: Deserializer<'de>,
{
    FunctionResponseWire::deserialize(deserializer)?
        .into_parts()
        .map_err(serde::de::Error::custom)
}

fn serialize_function_response<S>(
    function_call_id: &str,
    value: Option<&Value>,
    error: Option<&FunctionError>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    if value.is_some() == error.is_some() {
        return Err(serde::ser::Error::custom(
            "function response must contain exactly one of `value` or `error`",
        ));
    }
    #[derive(Serialize)]
    #[serde(deny_unknown_fields)]
    struct Wire<'a> {
        #[serde(rename = "functionCallId")]
        function_call_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<&'a Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a FunctionError>,
    }
    Wire {
        function_call_id,
        value,
        error,
    }
    .serialize(serializer)
}

impl Serialize for AgentFunctionResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serialize_function_response(
            &self.function_call_id,
            self.value.as_ref(),
            self.error.as_ref(),
            serializer,
        )
    }
}

impl<'de> Deserialize<'de> for AgentFunctionResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let (function_call_id, value, error) = deserialize_function_response(deserializer)?;
        Ok(Self {
            function_call_id,
            value,
            error,
        })
    }
}

impl AgentFunctionResponse {
    /// Builds a successful response carrying `value`.
    pub fn success(function_call_id: impl Into<String>, value: impl Into<Value>) -> Self {
        Self {
            function_call_id: function_call_id.into(),
            value: Some(value.into()),
            error: None,
        }
    }

    /// Builds a failed response carrying `error`.
    pub fn failure(function_call_id: impl Into<String>, error: FunctionError) -> Self {
        Self {
            function_call_id: function_call_id.into(),
            value: None,
            error: Some(error),
        }
    }
}

/// Agent-to-renderer message kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentMessage {
    /// Create a new surface.
    CreateSurface(CreateSurface),
    /// Add or replace component definitions on a surface.
    UpdateComponents(UpdateComponents),
    /// Update data-model values on a surface.
    UpdateDataModel(UpdateDataModel),
    /// Remove a surface.
    DeleteSurface(DeleteSurface),
    /// Invoke a renderer-side catalog function (v1.0).
    CallRendererFunction(CallRendererFunction),
    /// Answer a renderer-initiated agent function call (v1.0).
    AgentFunctionResponse(AgentFunctionResponse),
}

impl AgentMessage {
    /// Returns the wire key of this message, e.g. `createSurface`.
    pub const fn key(&self) -> &'static str {
        match self {
            Self::CreateSurface(_) => "createSurface",
            Self::UpdateComponents(_) => "updateComponents",
            Self::UpdateDataModel(_) => "updateDataModel",
            Self::DeleteSurface(_) => "deleteSurface",
            Self::CallRendererFunction(_) => "callRendererFunction",
            Self::AgentFunctionResponse(_) => "agentFunctionResponse",
        }
    }

    /// Returns the target surface id, when the message is surface-scoped.
    pub fn surface_id(&self) -> Option<&str> {
        match self {
            Self::CreateSurface(payload) => Some(&payload.surface_id),
            Self::UpdateComponents(payload) => Some(&payload.surface_id),
            Self::UpdateDataModel(payload) => Some(&payload.surface_id),
            Self::DeleteSurface(payload) => Some(&payload.surface_id),
            Self::CallRendererFunction(payload) => payload.surface_id.as_deref(),
            Self::AgentFunctionResponse(_) => None,
        }
    }

    /// Builds a bare `createSurface` message.
    pub fn create_surface(surface_id: impl Into<String>) -> Self {
        Self::CreateSurface(CreateSurface {
            surface_id: surface_id.into(),
            ..CreateSurface::default()
        })
    }

    /// Builds an `updateComponents` message.
    pub fn update_components(surface_id: impl Into<String>, components: Vec<Component>) -> Self {
        Self::UpdateComponents(UpdateComponents {
            surface_id: surface_id.into(),
            components,
        })
    }

    /// Builds a whole-model `updateDataModel` message.
    pub fn update_data_model(surface_id: impl Into<String>, value: impl Into<Value>) -> Self {
        Self::UpdateDataModel(UpdateDataModel {
            surface_id: surface_id.into(),
            path: None,
            value: value.into(),
        })
    }

    /// Builds a path-targeted `updateDataModel` message.
    pub fn update_data_model_at(
        surface_id: impl Into<String>,
        path: impl Into<String>,
        value: impl Into<Value>,
    ) -> Self {
        Self::UpdateDataModel(UpdateDataModel {
            surface_id: surface_id.into(),
            path: Some(path.into()),
            value: value.into(),
        })
    }

    /// Builds a `deleteSurface` message.
    pub fn delete_surface(surface_id: impl Into<String>) -> Self {
        Self::DeleteSurface(DeleteSurface {
            surface_id: surface_id.into(),
        })
    }
}

fn message_parts(value: &Value) -> Result<(&str, &Value), MessageError> {
    let object = value
        .as_object()
        .ok_or_else(|| MessageError::Malformed("envelope is not an object".to_owned()))?;
    let version = object
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| MessageError::Malformed("envelope has no string version".to_owned()))?;
    if version != PROTOCOL_VERSION {
        return Err(MessageError::UnsupportedVersion(version.to_owned()));
    }
    let mut keys = object.keys().filter(|key| key.as_str() != "version");
    let Some(key) = keys.next() else {
        return Err(MessageError::MissingKey);
    };
    if let Some(extra) = keys.next() {
        return Err(MessageError::MultipleKeys(format!("{key}, {extra}")));
    }
    Ok((key, &object[key]))
}

fn decode<T: serde::de::DeserializeOwned>(payload: &Value) -> Result<T, MessageError> {
    serde_json::from_value(payload.clone())
        .map_err(|error| MessageError::Malformed(error.to_string()))
}

impl Serialize for AgentMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("version", PROTOCOL_VERSION)?;
        match self {
            Self::CreateSurface(payload) => map.serialize_entry("createSurface", payload)?,
            Self::UpdateComponents(payload) => map.serialize_entry("updateComponents", payload)?,
            Self::UpdateDataModel(payload) => map.serialize_entry("updateDataModel", payload)?,
            Self::DeleteSurface(payload) => map.serialize_entry("deleteSurface", payload)?,
            Self::CallRendererFunction(payload) => {
                map.serialize_entry("callRendererFunction", payload)?
            }
            Self::AgentFunctionResponse(payload) => {
                map.serialize_entry("agentFunctionResponse", payload)?
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for AgentMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer).map_err(serde::de::Error::custom)?;
        let (key, payload) = message_parts(&value).map_err(serde::de::Error::custom)?;
        let parsed: Result<Self, MessageError> = match key {
            "createSurface" => decode(payload).map(Self::CreateSurface),
            "updateComponents" => decode(payload).map(Self::UpdateComponents),
            "updateDataModel" => decode(payload).map(Self::UpdateDataModel),
            "deleteSurface" => decode(payload).map(Self::DeleteSurface),
            "callRendererFunction" => decode(payload).map(Self::CallRendererFunction),
            "agentFunctionResponse" => decode(payload).map(Self::AgentFunctionResponse),
            other => Err(MessageError::UnknownKey(other.to_owned())),
        };
        parsed.map_err(serde::de::Error::custom)
    }
}

/// Payload of a renderer `action` message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// Event name declared on the originating component.
    pub name: String,
    /// Surface where the interaction originated.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// Component that triggered the action.
    #[serde(rename = "sourceComponentId")]
    pub source_component_id: String,
    /// Catalog of the originating component, when it differs from the surface default.
    #[serde(rename = "catalogId", default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    /// ISO 8601 timestamp of the interaction.
    pub timestamp: String,
    /// Resolved `action.event.context` values.
    pub context: Map<String, Value>,
    /// Resolved human-readable message for the conversation, when present.
    #[serde(
        rename = "userMessage",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub user_message: Option<String>,
    /// Optional action-level extension metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl Action {
    /// The resolved context as a JSON value; this is the resume payload.
    pub fn context_value(&self) -> Value {
        Value::Object(self.context.clone())
    }
}

/// Payload of a renderer `callAgentFunction` message (v1.0).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallAgentFunction {
    /// Surface where the call originated.
    #[serde(rename = "surfaceId")]
    pub surface_id: String,
    /// Correlation id copied into the agent's response.
    #[serde(rename = "functionCallId")]
    pub function_call_id: String,
    /// Function to execute on the agent.
    #[serde(rename = "callFunction")]
    pub call_function: FunctionCall,
}

/// Payload of a renderer `rendererFunctionResponse` message (v1.0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RendererFunctionResponse {
    /// Correlation id of the agent's `callRendererFunction`.
    pub function_call_id: String,
    /// Return value on success; mutually exclusive with `error`.
    pub value: Option<Value>,
    /// Structured error on failure; mutually exclusive with `value`.
    pub error: Option<FunctionError>,
}

impl Serialize for RendererFunctionResponse {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serialize_function_response(
            &self.function_call_id,
            self.value.as_ref(),
            self.error.as_ref(),
            serializer,
        )
    }
}

impl<'de> Deserialize<'de> for RendererFunctionResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let (function_call_id, value, error) = deserialize_function_response(deserializer)?;
        Ok(Self {
            function_call_id,
            value,
            error,
        })
    }
}

impl RendererFunctionResponse {
    /// Builds a successful response carrying `value`.
    pub fn success(function_call_id: impl Into<String>, value: impl Into<Value>) -> Self {
        Self {
            function_call_id: function_call_id.into(),
            value: Some(value.into()),
            error: None,
        }
    }

    /// Builds a failed response carrying `error`.
    pub fn failure(function_call_id: impl Into<String>, error: FunctionError) -> Self {
        Self {
            function_call_id: function_call_id.into(),
            value: None,
            error: Some(error),
        }
    }
}

/// Renderer-to-agent message kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum RendererMessage {
    /// A user interaction on a component.
    Action(Action),
    /// A renderer-initiated agent function call (v1.0).
    CallAgentFunction(CallAgentFunction),
    /// Result of an agent-initiated renderer function call (v1.0).
    RendererFunctionResponse(RendererFunctionResponse),
}

impl RendererMessage {
    /// Returns the wire key of this message.
    pub const fn key(&self) -> &'static str {
        match self {
            Self::Action(_) => "action",
            Self::CallAgentFunction(_) => "callAgentFunction",
            Self::RendererFunctionResponse(_) => "rendererFunctionResponse",
        }
    }
}

impl Serialize for RendererMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("version", PROTOCOL_VERSION)?;
        match self {
            Self::Action(payload) => map.serialize_entry("action", payload)?,
            Self::CallAgentFunction(payload) => {
                map.serialize_entry("callAgentFunction", payload)?
            }
            Self::RendererFunctionResponse(payload) => {
                map.serialize_entry("rendererFunctionResponse", payload)?
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for RendererMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer).map_err(serde::de::Error::custom)?;
        let (key, payload) = message_parts(&value).map_err(serde::de::Error::custom)?;
        let parsed: Result<Self, MessageError> = match key {
            "action" => decode(payload).map(Self::Action),
            "callAgentFunction" => decode(payload).map(Self::CallAgentFunction),
            "rendererFunctionResponse" => decode(payload).map(Self::RendererFunctionResponse),
            other => Err(MessageError::UnknownKey(other.to_owned())),
        };
        parsed.map_err(serde::de::Error::custom)
    }
}

/// Capabilities for one protocol version in `a2uiRendererCapabilities`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionCapabilities {
    /// Catalog ids the renderer can render.
    #[serde(rename = "supportedCatalogIds", default)]
    pub supported_catalog_ids: Vec<String>,
    /// Inline catalog documents, when the renderer sends them.
    #[serde(
        rename = "inlineCatalogs",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub inline_catalogs: Vec<Value>,
}

/// Parsed `a2uiRendererCapabilities` transport metadata, keyed by version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RendererCapabilities(pub BTreeMap<String, VersionCapabilities>);

impl RendererCapabilities {
    /// Returns the capabilities advertised for `version`, if any.
    pub fn for_version(&self, version: &str) -> Option<&VersionCapabilities> {
        self.0.get(version)
    }

    /// Returns whether the renderer supports `catalog_id` under `version`.
    pub fn supports(&self, version: &str, catalog_id: &str) -> bool {
        self.for_version(version)
            .is_some_and(|caps| caps.supported_catalog_ids.iter().any(|id| id == catalog_id))
    }

    /// Returns the supported catalog ids for `version` (empty when absent).
    pub fn catalog_ids(&self, version: &str) -> &[String] {
        self.for_version(version)
            .map_or(&[], |caps| &caps.supported_catalog_ids)
    }
}

/// Parsed `a2uiRendererDataModel` transport metadata (sendDataModel sync).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RendererDataModel {
    /// Protocol version of the synced snapshot.
    #[serde(default = "default_version")]
    pub version: String,
    /// Surface id to its full local data model.
    #[serde(default)]
    pub surfaces: BTreeMap<String, Value>,
}

fn default_version() -> String {
    PROTOCOL_VERSION.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roundtrip<T>(value: &T, expected_key: &str)
    where
        T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let encoded = serde_json::to_value(value).expect("serialize");
        assert_eq!(encoded["version"], json!(PROTOCOL_VERSION));
        assert!(
            encoded.get(expected_key).is_some(),
            "missing {expected_key}"
        );
        assert_eq!(encoded.as_object().expect("object").len(), 2);
        let decoded: T = serde_json::from_value(encoded).expect("deserialize");
        assert_eq!(&decoded, value);
    }

    #[test]
    fn create_surface_with_inline_components_roundtrips() {
        let message = AgentMessage::CreateSurface(CreateSurface {
            surface_id: "flight_search".into(),
            catalog_id: Some(
                "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json".into(),
            ),
            send_data_model: false,
            components: vec![
                Component::new("root", "Column").with("children", json!(["title", "card"])),
                Component::new("title", "Text").with("text", "Available Flights"),
                Component::new("card", "Card").with("child", "info"),
                Component::new("info", "Text")
                    .with("text", json!({ "@path": "/flights/0/summary" })),
            ],
            data_model: Some(json!({ "flights": [{ "summary": "LH458", "price": 680 }] })),
            metadata: None,
        });
        roundtrip(&message, "createSurface");
        let encoded = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            encoded["createSurface"]["components"][3]["text"],
            json!({ "@path": "/flights/0/summary" })
        );
        assert_eq!(message.surface_id(), Some("flight_search"));
        assert_eq!(message.key(), "createSurface");
    }

    #[test]
    fn update_and_delete_messages_roundtrip() {
        roundtrip(
            &AgentMessage::update_components(
                "s1",
                vec![Component::new("root", "Text").with("text", "hi")],
            ),
            "updateComponents",
        );
        roundtrip(
            &AgentMessage::update_data_model_at("s1", "/selectedFlight", json!(null)),
            "updateDataModel",
        );
        roundtrip(
            &AgentMessage::update_data_model("s1", json!({ "a": 1 })),
            "updateDataModel",
        );
        roundtrip(&AgentMessage::delete_surface("s1"), "deleteSurface");
    }

    #[test]
    fn function_messages_roundtrip() {
        let call = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id: Some("s1".into()),
            function_call_id: "call_tz_101".into(),
            call_function: FunctionCall::new("getDeviceTimezone").with_catalog("device:sensors"),
        });
        roundtrip(&call, "callRendererFunction");

        let response = AgentMessage::AgentFunctionResponse(AgentFunctionResponse::success(
            "call_baggage_202",
            json!({ "allowedBags": 2 }),
        ));
        roundtrip(&response, "agentFunctionResponse");

        let failure = AgentMessage::AgentFunctionResponse(AgentFunctionResponse::failure(
            "c2",
            FunctionError::new("UNKNOWN_FUNCTION", "not registered"),
        ));
        let encoded = serde_json::to_value(&failure).expect("serialize");
        assert!(encoded["agentFunctionResponse"].get("value").is_none());
        roundtrip(&failure, "agentFunctionResponse");
    }

    #[test]
    fn renderer_messages_roundtrip() {
        let action = RendererMessage::Action(Action {
            name: "select_flight".into(),
            surface_id: "flight_search".into(),
            source_component_id: "btn_select_lh458".into(),
            catalog_id: None,
            timestamp: "2026-11-02T10:15:30.000Z".into(),
            context: serde_json::from_value(json!({ "flightId": "LH458", "price": 680 }))
                .expect("context map"),
            user_message: Some("Selected flight LH458".into()),
            metadata: None,
        });
        roundtrip(&action, "action");
        if let RendererMessage::Action(payload) = &action {
            assert_eq!(
                payload.context_value(),
                json!({ "flightId": "LH458", "price": 680 })
            );
        }

        roundtrip(
            &RendererMessage::CallAgentFunction(CallAgentFunction {
                surface_id: "flight_search".into(),
                function_call_id: "call_baggage_202".into(),
                call_function: FunctionCall::new("getBaggageAllowance")
                    .with_catalog("travel:flights")
                    .with_arg("flightId", "LH458"),
            }),
            "callAgentFunction",
        );
        roundtrip(
            &RendererMessage::RendererFunctionResponse(RendererFunctionResponse::success(
                "call_tz_101",
                json!({ "timeZone": "Europe/Berlin" }),
            )),
            "rendererFunctionResponse",
        );
    }

    #[test]
    fn envelope_rejects_wrong_version_and_multiple_keys() {
        let wrong_version = json!({
            "version": "v0.9",
            "createSurface": { "surfaceId": "s" }
        });
        let error = serde_json::from_value::<AgentMessage>(wrong_version)
            .expect_err("v0.9 must be rejected")
            .to_string();
        assert!(error.contains("unsupported A2UI version"), "{error}");

        let multi = json!({
            "version": "1.0",
            "deleteSurface": { "surfaceId": "s" },
            "updateDataModel": { "surfaceId": "s", "value": null }
        });
        let error = serde_json::from_value::<AgentMessage>(multi)
            .expect_err("two message keys must be rejected")
            .to_string();
        assert!(error.contains("multiple message keys"), "{error}");

        let unknown = json!({ "version": "1.0", "beginRendering": {} });
        let error = serde_json::from_value::<AgentMessage>(unknown)
            .expect_err("unknown key must be rejected")
            .to_string();
        assert!(error.contains("unknown A2UI message key"), "{error}");
    }

    #[test]
    fn renderer_capabilities_parse_and_match() {
        let caps: RendererCapabilities = serde_json::from_value(json!({
            "1.0": {
                "supportedCatalogIds": [
                    "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
                    "travel:flights"
                ]
            }
        }))
        .expect("parse capabilities");
        assert!(caps.supports(
            "1.0",
            "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"
        ));
        assert!(!caps.supports("v0.9", "travel:flights"));
        assert_eq!(caps.catalog_ids("1.0").len(), 2);
        assert!(caps.catalog_ids("9.9").is_empty());
    }

    #[test]
    fn component_accessors() {
        let component = Component::new("btn", "Button").with("@catalogId", "travel:flights");
        assert_eq!(component.id(), Some("btn"));
        assert_eq!(component.component_type(), Some("Button"));
        assert_eq!(component.get("missing"), None);
    }

    #[test]
    fn function_responses_require_exactly_one_of_value_or_error() {
        let null_value: AgentMessage = serde_json::from_value(json!({
            "version": "1.0",
            "agentFunctionResponse": {
                "functionCallId": "c1",
                "value": null
            }
        }))
        .expect("explicit null value is valid");
        let AgentMessage::AgentFunctionResponse(response) = &null_value else {
            panic!("expected response");
        };
        assert_eq!(response.value, Some(Value::Null));
        assert!(response.error.is_none());
        let encoded = serde_json::to_value(&null_value).expect("serialize");
        assert!(encoded["agentFunctionResponse"].get("value").is_some());
        assert!(encoded["agentFunctionResponse"].get("error").is_none());

        for (name, payload) in [
            ("neither", json!({ "functionCallId": "c1" })),
            (
                "both",
                json!({
                    "functionCallId": "c1",
                    "value": 1,
                    "error": { "code": "E", "message": "m" }
                }),
            ),
            (
                "null error",
                json!({ "functionCallId": "c1", "error": null }),
            ),
            (
                "unknown field",
                json!({ "functionCallId": "c1", "value": 1, "extra": true }),
            ),
        ] {
            assert!(
                serde_json::from_value::<AgentMessage>(json!({
                    "version": "1.0",
                    "agentFunctionResponse": payload
                }))
                .is_err(),
                "{name} should be rejected"
            );
        }

        let invalid = AgentFunctionResponse::default();
        assert!(serde_json::to_value(AgentMessage::AgentFunctionResponse(invalid)).is_err());

        assert!(
            serde_json::from_value::<RendererMessage>(json!({
                "version": "1.0",
                "rendererFunctionResponse": {
                    "functionCallId": "c1",
                    "value": 1,
                    "error": { "code": "E", "message": "m" }
                }
            }))
            .is_err()
        );
    }

    #[test]
    fn function_calls_validate_catalog_id_and_unknown_fields() {
        let missing_catalog = serde_json::from_value::<AgentMessage>(json!({
            "version": "1.0",
            "callRendererFunction": {
                "functionCallId": "c1",
                "callFunction": { "@call": "openUrl" }
            }
        }));
        assert!(missing_catalog.is_err());

        let empty_catalog = serde_json::from_value::<AgentMessage>(json!({
            "version": "1.0",
            "callRendererFunction": {
                "functionCallId": "c1",
                "callFunction": { "@call": "openUrl", "catalogId": "" }
            }
        }));
        assert!(empty_catalog.is_err());

        assert!(
            serde_json::from_value::<RendererMessage>(json!({
                "version": "1.0",
                "callAgentFunction": {
                    "surfaceId": "s1",
                    "functionCallId": "c1",
                    "callFunction": { "@call": "lookup", "args": [] }
                }
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<RendererMessage>(json!({
                "version": "1.0",
                "callAgentFunction": {
                    "surfaceId": "s1",
                    "functionCallId": "c1",
                    "callFunction": { "@call": "lookup", "extra": 1 }
                }
            }))
            .is_err()
        );

        assert!(
            serde_json::from_value::<RendererMessage>(json!({
                "version": "1.0",
                "action": {
                    "name": "approve",
                    "surfaceId": "s1",
                    "sourceComponentId": "btn",
                    "timestamp": "2026-12-18T00:00:00Z",
                    "context": {}
                }
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<RendererMessage>(json!({
                "version": "1.0",
                "action": {
                    "name": "approve",
                    "surfaceId": "s1",
                    "sourceComponentId": "btn",
                    "timestamp": "2026-12-18T00:00:00Z",
                    "context": {},
                    "extra": true
                }
            }))
            .is_err()
        );
    }
}
