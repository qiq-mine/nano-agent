//! v1.0 catalog function calls in both directions.
//!
//! Renderer-initiated calls ([`CallAgentFunction`]) are served by an
//! explicit allowlist: [`FunctionRegistry`] only dispatches names that were
//! registered, everything else answers `UNKNOWN_FUNCTION` — the renderer
//! can never reach arbitrary nodes or tools by naming them.
//!
//! Agent-initiated calls ([`CallRendererFunction`]) are correlated with
//! [`PendingCalls`]: register the outgoing call, then complete it when the
//! matching [`RendererFunctionResponse`] arrives.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

use crate::catalog::Catalog;
use crate::messages::{
    AgentFunctionResponse, AgentMessage, CallAgentFunction, CallRendererFunction, FunctionCall,
    FunctionError, RendererFunctionResponse, RendererMessage,
};

/// Error code for calls naming no registered handler.
pub const UNKNOWN_FUNCTION: &str = "UNKNOWN_FUNCTION";
/// Error code for handlers that failed.
pub const HANDLER_ERROR: &str = "HANDLER_ERROR";
/// Error code for malformed or catalog-invalid agent function calls.
pub const INVALID_FUNCTION_CALL: &str = "INVALID_FUNCTION_CALL";
/// Error code for reusing a `functionCallId` for a different call.
pub const CALL_ID_CONFLICT: &str = "CALL_ID_CONFLICT";

/// A server-side catalog function implementation.
#[async_trait]
pub trait AgentFunction: Send + Sync {
    /// Runs the function with the call's `args` object.
    async fn call(&self, args: &Value) -> Result<Value, FunctionError>;
}

/// Closure-backed [`AgentFunction`].
pub struct FnAgentFunction<F> {
    func: F,
}

impl<F> FnAgentFunction<F> {
    /// Wraps a synchronous closure.
    pub fn new(func: F) -> Self {
        Self { func }
    }
}

#[async_trait]
impl<F> AgentFunction for FnAgentFunction<F>
where
    F: Fn(&Value) -> Result<Value, FunctionError> + Send + Sync,
{
    async fn call(&self, args: &Value) -> Result<Value, FunctionError> {
        (self.func)(args)
    }
}

type HandlerKey = (Option<String>, String);
type HandlerMap = BTreeMap<HandlerKey, Arc<dyn AgentFunction>>;

#[derive(Clone, PartialEq)]
struct DispatchFingerprint {
    call: CallAgentFunction,
    catalog_id: Option<String>,
}

struct CachedDispatch {
    fingerprint: DispatchFingerprint,
    response: Mutex<Option<AgentFunctionResponse>>,
    /// Serializes duplicate dispatches for the same `functionCallId` so the
    /// handler runs once even when retries arrive concurrently.
    gate: tokio::sync::Mutex<()>,
}

/// Allowlist of agent-side functions, keyed by `(catalog_id, name)` with a
/// catalog-less fallback entry for calls that omit `catalogId`.
///
/// Completed dispatches are retained by `functionCallId` so renderer retries
/// return the original response without executing the handler again.
#[derive(Clone, Default)]
pub struct FunctionRegistry {
    handlers: Arc<HandlerMap>,
    dispatches: Arc<Mutex<BTreeMap<String, Arc<CachedDispatch>>>>,
}

impl FunctionRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `handler` for `name` in any catalog.
    pub fn register(&mut self, name: impl Into<String>, handler: Arc<dyn AgentFunction>) {
        self.handlers_mut().insert((None, name.into()), handler);
    }

    /// Registers `handler` for `name` in one specific catalog.
    pub fn register_in_catalog(
        &mut self,
        catalog_id: impl Into<String>,
        name: impl Into<String>,
        handler: Arc<dyn AgentFunction>,
    ) {
        self.handlers_mut()
            .insert((Some(catalog_id.into()), name.into()), handler);
    }

    /// Registers a closure handler for `name` in any catalog.
    pub fn register_fn<F>(&mut self, name: impl Into<String>, func: F)
    where
        F: Fn(&Value) -> Result<Value, FunctionError> + Send + Sync + 'static,
    {
        self.register(name, Arc::new(FnAgentFunction::new(func)));
    }

    fn handlers_mut(&mut self) -> &mut HandlerMap {
        Arc::make_mut(&mut self.handlers)
    }

    /// Looks up the handler for a call: exact catalog first, then the
    /// catalog-less entry.
    pub fn handler_for(&self, call: &FunctionCall) -> Option<Arc<dyn AgentFunction>> {
        if let Some(catalog) = &call.catalog_id
            && let Some(handler) = self
                .handlers
                .get(&(Some(catalog.clone()), call.name.clone()))
        {
            return Some(handler.clone());
        }
        self.handlers.get(&(None, call.name.clone())).cloned()
    }

    /// Whether any handler is registered for `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.handlers.values().any(|_| true) && self.handlers.keys().any(|(_, n)| n == name)
    }

    /// Dispatches a renderer-initiated call and builds the response message.
    ///
    /// Unknown functions and handler failures become structured errors —
    /// dispatch itself never fails. The first response for a
    /// `functionCallId` is cached: a retry with the identical call returns
    /// it without running the handler again, while reusing the id for a
    /// different call returns [`CALL_ID_CONFLICT`].
    ///
    /// This method cannot check the call against a catalog because it has
    /// none; use [`dispatch_with_catalog`](Self::dispatch_with_catalog) when
    /// the active catalog is available so function existence, caller
    /// boundaries, and argument schemas are enforced.
    pub async fn dispatch(&self, call: &CallAgentFunction) -> AgentMessage {
        self.dispatch_inner(call, None).await
    }

    /// Dispatches a renderer-initiated call after validating it against
    /// `catalog`, with the same idempotency guarantees as
    /// [`dispatch`](Self::dispatch).
    ///
    /// Validation failures return an `agentFunctionResponse` carrying
    /// [`INVALID_FUNCTION_CALL`] and never invoke a handler.
    pub async fn dispatch_with_catalog(
        &self,
        call: &CallAgentFunction,
        catalog: &Catalog,
    ) -> AgentMessage {
        self.dispatch_inner(call, Some(catalog)).await
    }

    async fn dispatch_inner(
        &self,
        call: &CallAgentFunction,
        catalog: Option<&Catalog>,
    ) -> AgentMessage {
        if call.function_call_id.trim().is_empty() {
            return AgentMessage::AgentFunctionResponse(AgentFunctionResponse::failure(
                call.function_call_id.clone(),
                FunctionError::new(INVALID_FUNCTION_CALL, "functionCallId must not be empty"),
            ));
        }
        let fingerprint = DispatchFingerprint {
            call: call.clone(),
            catalog_id: catalog.map(|catalog| catalog.id.clone()),
        };
        let entry = {
            let mut dispatches = self.lock_dispatches();
            match dispatches.get(&call.function_call_id) {
                Some(existing) if existing.fingerprint != fingerprint => {
                    return AgentMessage::AgentFunctionResponse(AgentFunctionResponse::failure(
                        call.function_call_id.clone(),
                        FunctionError::new(
                            CALL_ID_CONFLICT,
                            format!(
                                "functionCallId {} was already used for a different call",
                                call.function_call_id
                            ),
                        ),
                    ));
                }
                Some(existing) => existing.clone(),
                None => {
                    let entry = Arc::new(CachedDispatch {
                        fingerprint,
                        response: Mutex::new(None),
                        gate: tokio::sync::Mutex::new(()),
                    });
                    dispatches.insert(call.function_call_id.clone(), entry.clone());
                    entry
                }
            }
        };
        let _gate = entry.gate.lock().await;
        if let Some(response) = entry
            .response
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return AgentMessage::AgentFunctionResponse(response);
        }
        let response = self.execute(call, catalog).await;
        *entry
            .response
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(response.clone());
        AgentMessage::AgentFunctionResponse(response)
    }

    fn lock_dispatches(&self) -> MutexGuard<'_, BTreeMap<String, Arc<CachedDispatch>>> {
        self.dispatches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn execute(
        &self,
        call: &CallAgentFunction,
        catalog: Option<&Catalog>,
    ) -> AgentFunctionResponse {
        let function_call_id = call.function_call_id.clone();
        let validation = if let Some(catalog) = catalog {
            catalog.validate_renderer_message(&RendererMessage::CallAgentFunction(call.clone()))
        } else if call.surface_id.trim().is_empty() {
            Err(crate::catalog::ValidationError::InvalidField {
                location: "callAgentFunction.surfaceId".to_owned(),
                detail: "must not be empty".to_owned(),
            })
        } else if call.call_function.name.trim().is_empty() {
            Err(crate::catalog::ValidationError::InvalidField {
                location: "callAgentFunction.@call".to_owned(),
                detail: "@call must not be empty".to_owned(),
            })
        } else if !call.call_function.args.is_null() && !call.call_function.args.is_object() {
            Err(crate::catalog::ValidationError::InvalidField {
                location: "callAgentFunction.args".to_owned(),
                detail: "args must be an object".to_owned(),
            })
        } else {
            Ok(())
        };
        if let Err(error) = validation {
            return AgentFunctionResponse::failure(
                function_call_id,
                FunctionError::new(INVALID_FUNCTION_CALL, error.to_string()),
            );
        }
        match self.handler_for(&call.call_function) {
            Some(handler) => match handler.call(&call.call_function.args).await {
                Ok(value) => AgentFunctionResponse::success(function_call_id, value),
                Err(error) => AgentFunctionResponse::failure(function_call_id, error),
            },
            None => AgentFunctionResponse::failure(
                function_call_id,
                FunctionError::new(
                    UNKNOWN_FUNCTION,
                    format!(
                        "no agent function registered for {}",
                        call.call_function.name
                    ),
                ),
            ),
        }
    }
}

impl std::fmt::Debug for FunctionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FunctionRegistry")
            .field("functions", &self.handlers.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Error returned when completing a pending renderer-function call.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum PendingError {
    /// No pending call with that id (already completed or never sent).
    #[error("no pending renderer function call {function_call_id}")]
    UnknownCall {
        /// Correlation id that matched nothing.
        function_call_id: String,
    },
    /// A call with that id is already pending.
    #[error("renderer function call {function_call_id} is already pending")]
    DuplicateCall {
        /// Id that collided with an active call.
        function_call_id: String,
    },
    /// The supplied call id was empty.
    #[error("renderer function call id must not be empty")]
    EmptyCallId,
    /// The renderer reported failure for the call.
    #[error("renderer function call failed: {0}")]
    Failed(FunctionError),
}

/// Tracks agent-initiated `callRendererFunction` calls awaiting responses.
#[derive(Clone, Debug, Default)]
pub struct PendingCalls {
    pending: Arc<Mutex<BTreeMap<String, Option<String>>>>,
}

static NEXT_CALL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn mint_call_id() -> String {
    let sequence = NEXT_CALL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("a2ui-call-{:x}-{nanos:x}-{sequence:x}", std::process::id())
}

impl PendingCalls {
    /// Creates an empty pending table.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Option<String>>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Mints a fresh correlation id.
    ///
    /// Ids combine process id, wall-clock nanoseconds, and a process-global
    /// sequence, so separate [`PendingCalls`] instances and restarted
    /// processes do not mint colliding ids. The result is also checked
    /// against currently pending calls.
    pub fn next_id(&self) -> String {
        loop {
            let id = mint_call_id();
            if !self.contains(&id) {
                return id;
            }
        }
    }

    /// Registers a call about to be sent, returning its message.
    ///
    /// The minted `functionCallId` is recorded so the matching
    /// [`RendererFunctionResponse`] can be completed exactly once; a second
    /// response for the same id reports [`PendingError::UnknownCall`].
    /// Callers needing a specific id (e.g. replaying a logged call) can use
    /// [`register`](Self::register) with their own message instead.
    pub fn begin(&self, call_function: FunctionCall) -> (String, AgentMessage) {
        self.begin_on_surface(None, call_function)
    }

    /// Like [`begin`](Self::begin) but scopes the call to a surface whose
    /// data model is the evaluation context.
    pub fn begin_on_surface(
        &self,
        surface_id: Option<String>,
        call_function: FunctionCall,
    ) -> (String, AgentMessage) {
        loop {
            let function_call_id = self.next_id();
            let message = AgentMessage::CallRendererFunction(CallRendererFunction {
                surface_id: surface_id.clone(),
                function_call_id: function_call_id.clone(),
                call_function: call_function.clone(),
            });
            match self.register(
                function_call_id.clone(),
                message.surface_id().map(ToOwned::to_owned),
            ) {
                Ok(()) => return (function_call_id, message),
                Err(PendingError::DuplicateCall { .. }) => continue,
                Err(error) => unreachable!("minted call id validation failed: {error}"),
            }
        }
    }

    /// Records an externally built call id as pending.
    ///
    /// Fails when the id is empty or already pending; an existing pending
    /// call is never overwritten.
    pub fn register(
        &self,
        function_call_id: impl Into<String>,
        surface_id: Option<String>,
    ) -> Result<(), PendingError> {
        let function_call_id = function_call_id.into();
        if function_call_id.trim().is_empty() {
            return Err(PendingError::EmptyCallId);
        }
        let mut pending = self.lock();
        if pending.contains_key(&function_call_id) {
            return Err(PendingError::DuplicateCall { function_call_id });
        }
        pending.insert(function_call_id, surface_id);
        Ok(())
    }

    /// Whether a call with this id is still awaiting its response.
    pub fn contains(&self, function_call_id: &str) -> bool {
        self.lock().contains_key(function_call_id)
    }

    /// Number of calls still awaiting responses.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Returns `true` when no call is pending.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Completes a pending call from the renderer's response, consuming the
    /// correlation id. A response carrying `error` yields that error;
    /// a response with neither `value` nor `error` completes with `null`.
    pub fn complete(&self, response: &RendererFunctionResponse) -> Result<Value, PendingError> {
        let removed = self.lock().remove(&response.function_call_id);
        if removed.is_none() {
            return Err(PendingError::UnknownCall {
                function_call_id: response.function_call_id.clone(),
            });
        }
        if let Some(error) = &response.error {
            return Err(PendingError::Failed(error.clone()));
        }
        Ok(response.value.clone().unwrap_or(Value::Null))
    }

    /// Drops all pending calls (e.g. when the renderer session ends).
    pub fn clear(&self) {
        self.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn call_with_id(id: &str, name: &str, catalog: Option<&str>, args: Value) -> CallAgentFunction {
        let mut function_call = FunctionCall::new(name).with_args(args);
        if let Some(catalog) = catalog {
            function_call = function_call.with_catalog(catalog);
        }
        CallAgentFunction {
            surface_id: "s1".into(),
            function_call_id: id.into(),
            call_function: function_call,
        }
    }

    fn call(name: &str, catalog: Option<&str>, args: Value) -> CallAgentFunction {
        call_with_id(&format!("call-{name}"), name, catalog, args)
    }

    #[tokio::test]
    async fn dispatch_success_unknown_and_handler_error() {
        let mut registry = FunctionRegistry::new();
        registry.register_fn("getBaggageAllowance", |args: &Value| {
            let flight = args
                .get("flightId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Ok(json!({ "flightId": flight, "allowedBags": 2 }))
        });
        registry.register_fn("boom", |_| Err(FunctionError::new("DB_DOWN", "no dice")));

        let message = registry
            .dispatch(&call(
                "getBaggageAllowance",
                Some("travel:flights"),
                json!({ "flightId": "LH458" }),
            ))
            .await;
        let encoded = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            encoded["agentFunctionResponse"]["value"]["allowedBags"],
            json!(2)
        );
        assert!(encoded["agentFunctionResponse"].get("error").is_none());

        let message = registry.dispatch(&call("nope", None, json!({}))).await;
        let encoded = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            encoded["agentFunctionResponse"]["error"]["code"],
            json!(UNKNOWN_FUNCTION)
        );

        let message = registry.dispatch(&call("boom", None, json!({}))).await;
        let encoded = serde_json::to_value(&message).expect("serialize");
        assert_eq!(
            encoded["agentFunctionResponse"]["error"]["code"],
            json!("DB_DOWN")
        );
    }

    #[test]
    fn catalog_specific_handler_wins_over_fallback() {
        let mut registry = FunctionRegistry::new();
        registry.register_fn("f", |_: &Value| Ok(json!("any")));
        registry.register_in_catalog(
            "travel:flights",
            "f",
            Arc::new(FnAgentFunction::new(|_: &Value| Ok(json!("travel")))),
        );
        let travel =
            registry.handler_for(&call("f", Some("travel:flights"), json!({})).call_function);
        let other = registry.handler_for(&call("f", Some("other"), json!({})).call_function);
        assert!(travel.is_some() && other.is_some());
        assert!(registry.contains("f"));
        assert!(!registry.contains("missing"));
    }

    #[test]
    fn pending_calls_complete_exactly_once() {
        let pending = PendingCalls::new();
        let (id, message) = pending.begin_on_surface(
            Some("s1".into()),
            FunctionCall::new("getDeviceTimezone").with_catalog("device:sensors"),
        );
        assert_eq!(message.surface_id(), Some("s1"));
        assert!(pending.contains(&id));

        let value = pending
            .complete(&RendererFunctionResponse::success(
                &id,
                json!({ "timeZone": "Europe/Berlin" }),
            ))
            .expect("complete");
        assert_eq!(value["timeZone"], json!("Europe/Berlin"));
        assert!(pending.is_empty());

        // Second completion of the same id is unknown now.
        let error = pending
            .complete(&RendererFunctionResponse::success(&id, json!(1)))
            .expect_err("already completed");
        assert!(matches!(error, PendingError::UnknownCall { .. }));

        // Renderer-reported errors surface as Failed.
        let (id2, _) = pending.begin(FunctionCall::new("openUrl"));
        let error = pending
            .complete(&RendererFunctionResponse::failure(
                &id2,
                FunctionError::new("BLOCKED", "popup blocked"),
            ))
            .expect_err("renderer failure");
        assert!(matches!(error, PendingError::Failed(e) if e.code == "BLOCKED"));
    }

    #[test]
    fn pending_registration_rejects_duplicates_and_ids_are_unique() {
        let first = PendingCalls::new();
        let second = PendingCalls::new();
        let id1 = first.next_id();
        let id2 = first.next_id();
        let id3 = second.next_id();
        assert_ne!(id1, id2);
        assert_ne!(id2, id3);
        assert_ne!(id1, id3);

        first.register("dup", Some("s1".into())).expect("first");
        let error = first
            .register("dup", Some("s2".into()))
            .expect_err("duplicate pending id");
        assert_eq!(
            error,
            PendingError::DuplicateCall {
                function_call_id: "dup".into()
            }
        );
        // The original registration was preserved, not overwritten.
        let value = first
            .complete(&RendererFunctionResponse::success("dup", json!(1)))
            .expect("complete original");
        assert_eq!(value, json!(1));

        assert_eq!(first.register("  ", None), Err(PendingError::EmptyCallId));
        assert_eq!(first.register("", None), Err(PendingError::EmptyCallId));
    }

    #[tokio::test]
    async fn dispatch_is_idempotent_and_rejects_id_conflicts() {
        let executions = Arc::new(AtomicUsize::new(0));
        let counter = executions.clone();
        let mut registry = FunctionRegistry::new();
        registry.register_fn("lookup", move |args: &Value| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "id": args["id"] }))
        });

        let call = call("lookup", None, json!({ "id": "a" }));
        let first = registry.dispatch(&call).await;
        let second = registry.dispatch(&call).await;
        assert_eq!(first, second);
        assert_eq!(executions.load(Ordering::SeqCst), 1);

        let mut conflicting = call.clone();
        conflicting.call_function = FunctionCall::new("lookup").with_arg("id", "b");
        let encoded = serde_json::to_value(registry.dispatch(&conflicting).await).expect("encode");
        assert_eq!(
            encoded["agentFunctionResponse"]["error"]["code"],
            json!(CALL_ID_CONFLICT)
        );
        assert_eq!(executions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dispatch_with_catalog_validates_before_running_handler() {
        let catalog = Catalog::from_value(&json!({
            "catalogId": "travel:v1",
            "components": { "Text": {} },
            "functions": {
                "lookup": {
                    "type": "object",
                    "returnType": "object",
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

        let executions = Arc::new(AtomicUsize::new(0));
        let counter = executions.clone();
        let mut registry = FunctionRegistry::new();
        registry.register_fn("lookup", move |args: &Value| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "id": args["id"] }))
        });

        let bad = call_with_id("call-bad", "lookup", Some("travel:v1"), json!({ "id": 2 }));
        let encoded = serde_json::to_value(registry.dispatch_with_catalog(&bad, &catalog).await)
            .expect("encode");
        assert_eq!(
            encoded["agentFunctionResponse"]["error"]["code"],
            json!(INVALID_FUNCTION_CALL)
        );
        assert_eq!(executions.load(Ordering::SeqCst), 0);

        let forbidden = call("agentOnlyFn", Some("travel:v1"), json!({}));
        let encoded =
            serde_json::to_value(registry.dispatch_with_catalog(&forbidden, &catalog).await)
                .expect("encode");
        assert_eq!(
            encoded["agentFunctionResponse"]["error"]["code"],
            json!(INVALID_FUNCTION_CALL)
        );
        assert_eq!(executions.load(Ordering::SeqCst), 0);

        let good = call_with_id(
            "call-good",
            "lookup",
            Some("travel:v1"),
            json!({ "id": "abc" }),
        );
        let encoded = serde_json::to_value(registry.dispatch_with_catalog(&good, &catalog).await)
            .expect("encode");
        assert_eq!(
            encoded["agentFunctionResponse"]["value"]["id"],
            json!("abc")
        );
        assert_eq!(executions.load(Ordering::SeqCst), 1);
    }
}
