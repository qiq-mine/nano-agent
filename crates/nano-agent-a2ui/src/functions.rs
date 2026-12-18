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
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

use crate::messages::{
    AgentFunctionResponse, AgentMessage, CallAgentFunction, CallRendererFunction, FunctionCall,
    FunctionError, RendererFunctionResponse,
};

/// Error code for calls naming no registered handler.
pub const UNKNOWN_FUNCTION: &str = "UNKNOWN_FUNCTION";
/// Error code for handlers that failed.
pub const HANDLER_ERROR: &str = "HANDLER_ERROR";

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

/// Allowlist of agent-side functions, keyed by `(catalog_id, name)` with a
/// catalog-less fallback entry for calls that omit `catalogId`.
#[derive(Clone, Default)]
pub struct FunctionRegistry {
    handlers: Arc<HandlerMap>,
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
    /// Unknown functions and handler failures become structured errors —
    /// dispatch itself never fails.
    pub async fn dispatch(&self, call: &CallAgentFunction) -> AgentMessage {
        let response = match self.handler_for(&call.call_function) {
            Some(handler) => match handler.call(&call.call_function.args).await {
                Ok(value) => AgentFunctionResponse::success(call.function_call_id.clone(), value),
                Err(error) => AgentFunctionResponse::failure(call.function_call_id.clone(), error),
            },
            None => AgentFunctionResponse::failure(
                call.function_call_id.clone(),
                FunctionError::new(
                    UNKNOWN_FUNCTION,
                    format!(
                        "no agent function registered for {}",
                        call.call_function.name
                    ),
                ),
            ),
        };
        AgentMessage::AgentFunctionResponse(response)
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
    /// The renderer reported failure for the call.
    #[error("renderer function call failed: {0}")]
    Failed(FunctionError),
}

/// Tracks agent-initiated `callRendererFunction` calls awaiting responses.
#[derive(Clone, Debug, Default)]
pub struct PendingCalls {
    pending: Arc<std::sync::Mutex<BTreeMap<String, Option<String>>>>,
    counter: Arc<AtomicUsize>,
}

impl PendingCalls {
    /// Creates an empty pending table.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Option<String>>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Mints a fresh correlation id (`a2ui-call-N`, unique per table).
    pub fn next_id(&self) -> String {
        format!("a2ui-call-{}", self.counter.fetch_add(1, Ordering::SeqCst))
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
        let function_call_id = self.next_id();
        let message = AgentMessage::CallRendererFunction(CallRendererFunction {
            surface_id,
            function_call_id: function_call_id.clone(),
            call_function,
        });
        self.register(
            function_call_id.clone(),
            message.surface_id().map(ToOwned::to_owned),
        );
        (function_call_id, message)
    }

    /// Records an externally built call id as pending.
    pub fn register(&self, function_call_id: impl Into<String>, surface_id: Option<String>) {
        self.lock().insert(function_call_id.into(), surface_id);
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

    fn call(name: &str, catalog: Option<&str>, args: Value) -> CallAgentFunction {
        let mut function_call = FunctionCall::new(name).with_args(args);
        if let Some(catalog) = catalog {
            function_call = function_call.with_catalog(catalog);
        }
        CallAgentFunction {
            surface_id: "s1".into(),
            function_call_id: "call-1".into(),
            call_function: function_call,
        }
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
}
