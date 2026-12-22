//! Stable HTTP/1.1 JSON and SSE API over service-owned sessions and environments.
//!
//! The application authenticates callers before reaching this layer. Each
//! request carries a verified `x-nano-principal-id` header (optionally
//! `x-nano-principal-kind` and `x-nano-principal-display-name`); `POST /sessions`
//! may also carry `principal` and `owner` in the JSON body. Every session and
//! environment operation re-checks ownership through [`ServiceApi`].
//!
//! Errors always use `{ "code": ErrorCode, "message": "..." }` with the stable
//! uppercase [`nano_types::ErrorCode`] strings. Request credentials and headers
//! are never echoed in responses.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    CACHE_CONTROL, CONTENT_TYPE, HeaderMap, HeaderValue,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use nano_a2ui::{
    QuestionDisplay, ToolApprovalDisplay, argument_diff, question_messages,
    tool_approval_interrupt_fields, tool_approval_messages,
};
use nano_runtime::{
    ApprovalResponse, EnvelopeStream, PendingInteraction, Principal, PrincipalKind,
    QuestionResponse, ReconcileOutcome, ReconcileRequest, RuntimeProfile, Session, SessionManager,
    TurnIdentity, build_trace_tree, derive_turn_run_id, fresh_submission_id,
};
use nano_stream::{StreamMode, StreamModes};
use nano_types::{ErrorCode, GraphError};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::api::ServiceApi;
use crate::environment::{EnvironmentManager, ManagedEnvironment};
use crate::error::{ServiceError, ServiceResult};
use crate::store::{IdempotencyClaim, IdempotencyRecord, ServiceStore};

const HTTP_MESSAGES_SCOPE: &str = "http:messages";
const HTTP_STREAM_SCOPE: &str = "http:stream";
const RUN_ID_HEADER: &str = "x-nano-run-id";

/// Maximum accepted JSON request body size.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Lease owner recorded when the HTTP layer provisions or stops an environment.
const HTTP_WORKER_ID: &str = "http-api";
/// Lease duration for HTTP-triggered environment lifecycle operations.
const HTTP_ENVIRONMENT_LEASE_MS: u64 = 30_000;
/// Maximum number of queued SSE frames before applying backpressure.
const SSE_BUFFER: usize = 32;

type HttpBody = UnsyncBoxBody<Bytes, Infallible>;

/// Running HTTP/1.1 server bound to an ephemeral or configured address.
pub struct HttpServer {
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl HttpServer {
    /// Returns the bound socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the base URL for local HTTP clients.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Stops the accept loop.
    pub fn stop(self) {
        self.handle.abort();
    }
}

/// JSON/SSE HTTP API backed by [`ServiceApi`], [`SessionManager`], and an
/// optional [`EnvironmentManager`].
#[derive(Clone)]
pub struct HttpApi {
    api: ServiceApi,
    sessions: SessionManager,
    environments: Option<Arc<EnvironmentManager>>,
}

impl HttpApi {
    /// Creates an HTTP API over `api` and `sessions`.
    ///
    /// If `api` already has an environment manager attached it is used for the
    /// `/environments` routes.
    pub fn new(api: ServiceApi, sessions: SessionManager) -> Self {
        let environments = api.environments().cloned();
        Self {
            api,
            sessions,
            environments,
        }
    }

    /// Attaches an environment manager for the `/environments` routes.
    pub fn with_environments(mut self, environments: Arc<EnvironmentManager>) -> Self {
        self.environments = Some(environments);
        self
    }

    /// Returns the backing service API.
    pub fn service_api(&self) -> &ServiceApi {
        &self.api
    }

    /// Returns the attached session manager.
    pub fn sessions(&self) -> &SessionManager {
        &self.sessions
    }

    /// Binds a TCP listener and serves HTTP/1.1 requests in the background.
    pub async fn bind(self, addr: impl AsRef<str>) -> ServiceResult<HttpServer> {
        let listener = TcpListener::bind(addr.as_ref())
            .await
            .map_err(|error| ServiceError::Storage(format!("http api bind failed: {error}")))?;
        let addr = listener
            .local_addr()
            .map_err(|error| ServiceError::Storage(format!("http api local_addr: {error}")))?;
        let handle = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _peer)) => {
                        let api = self.clone();
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let service = service_fn(move |request| {
                                let api = api.clone();
                                async move { Ok::<_, Infallible>(api.handle(request).await) }
                            });
                            let _ = http1::Builder::new().serve_connection(io, service).await;
                        });
                    }
                    Err(_) => tokio::task::yield_now().await,
                }
            }
        });
        Ok(HttpServer { addr, handle })
    }

    async fn handle(&self, request: Request<Incoming>) -> Response<HttpBody> {
        if request.method() == Method::OPTIONS {
            return empty_response(StatusCode::NO_CONTENT);
        }
        let (parts, body) = request.into_parts();
        let target = parts
            .uri
            .path_and_query()
            .map(|value| value.as_str())
            .unwrap_or("/");
        let (path, query_raw) = target.split_once('?').unwrap_or((target, ""));
        let query = parse_query(query_raw);
        let body = match read_body(body).await {
            Ok(body) => body,
            Err(failure) => return failure.into_response(),
        };
        match self
            .route(&parts.method, path, &query, &parts.headers, &body)
            .await
        {
            Ok(response) => response,
            Err(failure) => failure.into_response(),
        }
    }

    async fn route(
        &self,
        method: &Method,
        path: &str,
        query: &HashMap<String, String>,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Response<HttpBody>, HttpFailure> {
        if path == "/health" || path == "/health/" {
            if method != Method::GET {
                return Err(method_not_allowed());
            }
            return Ok(json_response(StatusCode::OK, json!({ "status": "ok" })));
        }
        let segments: Vec<String> = path
            .trim_matches('/')
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(percent_decode)
            .collect();
        let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
        match parts.as_slice() {
            ["sessions"] => {
                if method != Method::POST {
                    return Err(method_not_allowed());
                }
                let request: CreateSessionRequest = parse_json(body)?;
                let principal = resolve_principal(headers, request.principal.as_ref())?;
                let owner = request.owner.unwrap_or_else(|| principal.clone());
                validate_non_empty("session_id", &request.session_id)?;
                validate_non_empty("owner.id", &owner.id)?;
                if owner.id != principal.id {
                    return Err(HttpFailure::forbidden(format!(
                        "principal `{}` cannot declare `{}` as owner of session `{}`",
                        principal.id, owner.id, request.session_id
                    )));
                }
                self.api
                    .assign_session_owner(&request.session_id, owner.clone())
                    .await
                    .map_err(HttpFailure::from_service)?;
                let summary = self
                    .session_summary(&principal, &request.session_id)
                    .await?;
                Ok(json_response(StatusCode::OK, summary))
            }
            ["sessions", session_id] => {
                if method != Method::GET {
                    return Err(method_not_allowed());
                }
                let principal = require_principal(headers)?;
                let summary = self.session_summary(&principal, session_id).await?;
                Ok(json_response(StatusCode::OK, summary))
            }
            ["sessions", session_id, resource] => match *resource {
                "messages" => {
                    if method != Method::POST {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let request: MessageRequest = parse_json(body)?;
                    validate_non_empty("text", &request.text)?;
                    let request_hash = http_turn_request_hash(
                        HTTP_MESSAGES_SCOPE,
                        session_id,
                        &request.text,
                        None,
                    )?;
                    let action = self
                        .prepare_http_turn(
                            headers,
                            &principal,
                            session_id,
                            HTTP_MESSAGES_SCOPE,
                            &request_hash,
                            request.idempotency_key.as_deref(),
                            request.run_id.as_deref(),
                        )
                        .await?;
                    let turn = match action {
                        HttpTurnAction::Replay { run_id, response } => {
                            let response = json_response(StatusCode::OK, response);
                            return Ok(with_run_id_header(response, &run_id));
                        }
                        HttpTurnAction::Execute(turn) => turn,
                    };
                    let session = self.sessions.open(session_id.to_owned());
                    let identity = turn.identity();
                    let mut release_guard =
                        PendingHttpTurnRelease::new(&turn, self.api.store().clone());
                    let state = match session.send_with_identity(request.text, identity).await {
                        Ok(state) => state,
                        Err(error) => {
                            turn.release(self.api.store()).await;
                            release_guard.disarm();
                            return Err(HttpFailure::from_graph(error));
                        }
                    };
                    let usage = state.usage.clone();
                    let response_body = json!({
                        "session_id": session_id,
                        "run_id": turn.run_id,
                        "state": state,
                        "usage": usage,
                    });
                    turn.complete(self.api.store(), response_body.clone())
                        .await
                        .map_err(HttpFailure::from_service)?;
                    release_guard.disarm();
                    let response = json_response(StatusCode::OK, response_body);
                    Ok(with_run_id_header(response, &turn.run_id))
                }
                "stream" => {
                    if method != Method::POST {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let request: StreamRequest = parse_json(body)?;
                    validate_non_empty("text", &request.text)?;
                    let modes = parse_stream_modes(request.modes.as_deref())?;
                    let request_hash = http_turn_request_hash(
                        HTTP_STREAM_SCOPE,
                        session_id,
                        &request.text,
                        request.modes.as_deref(),
                    )?;
                    let action = self
                        .prepare_http_turn(
                            headers,
                            &principal,
                            session_id,
                            HTTP_STREAM_SCOPE,
                            &request_hash,
                            request.idempotency_key.as_deref(),
                            request.run_id.as_deref(),
                        )
                        .await?;
                    let turn = match action {
                        HttpTurnAction::Replay { run_id, .. } => {
                            return Err(HttpFailure::new(
                                StatusCode::CONFLICT,
                                ErrorCode::IdempotencyReplayUnavailable,
                                format!(
                                    "stream run `{run_id}` already ran; durable event replay is not available yet"
                                ),
                            ));
                        }
                        HttpTurnAction::Execute(turn) => turn,
                    };
                    let session = self.sessions.open(session_id.to_owned());
                    let identity = turn.identity();
                    let mut release_guard =
                        PendingHttpTurnRelease::new(&turn, self.api.store().clone());
                    let stream = match session
                        .stream_with_identity(request.text, modes, identity)
                        .await
                    {
                        Ok(stream) => stream,
                        Err(error) => {
                            turn.release(self.api.store()).await;
                            release_guard.disarm();
                            return Err(HttpFailure::from_graph(error));
                        }
                    };
                    turn.complete(
                        self.api.store(),
                        json!({ "run_id": turn.run_id, "kind": "stream" }),
                    )
                    .await
                    .map_err(HttpFailure::from_service)?;
                    release_guard.disarm();
                    Ok(sse_response(session, stream))
                }
                "pending" => {
                    if method != Method::GET {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let session = self.sessions.open(session_id.to_owned());
                    let pending = session
                        .pending_interactions()
                        .await
                        .map_err(HttpFailure::from_graph)?;
                    let views = pending
                        .iter()
                        .map(pending_interaction_view)
                        .collect::<ServiceResult<Vec<_>>>()
                        .map_err(HttpFailure::from_service)?;
                    Ok(json_response(StatusCode::OK, json!(views)))
                }
                "respond" => {
                    if method != Method::POST {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let request: RespondRequest = parse_json(body)?;
                    self.respond(&principal, session_id, request).await
                }
                "cancel" => {
                    if method != Method::POST {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let request: CancelRequest = parse_json(body)?;
                    let interaction_id = normalize_optional_identity(
                        "interaction_id",
                        request.interaction_id.as_deref(),
                    )?;
                    let run_id = normalize_optional_identity("run_id", request.run_id.as_deref())?;
                    let session = self.sessions.open(session_id.to_owned());
                    let cancelled_interaction = if let Some(interaction_id) = &interaction_id {
                        session
                            .cancel_interaction(interaction_id)
                            .await
                            .map_err(HttpFailure::from_graph)?;
                        true
                    } else {
                        false
                    };
                    let active_runs_cancelled = if run_id.is_some() || interaction_id.is_none() {
                        session.cancel_active_runs(run_id.as_deref())
                    } else {
                        0
                    };
                    let mut response = json!({
                        "session_id": session_id,
                        "cancelled": cancelled_interaction || active_runs_cancelled > 0,
                        "active_runs_cancelled": active_runs_cancelled,
                    });
                    if let Some(interaction_id) = interaction_id {
                        response["interaction_id"] = json!(interaction_id);
                    }
                    if let Some(run_id) = run_id {
                        response["run_id"] = json!(run_id);
                    }
                    Ok(json_response(StatusCode::OK, response))
                }
                "audit" => {
                    if method != Method::GET {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let session = self.sessions.open(session_id.to_owned());
                    let events = session.audit().await.map_err(HttpFailure::from_graph)?;
                    Ok(json_response(StatusCode::OK, json!(events)))
                }
                "trace" => {
                    if method != Method::GET {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let session = self.sessions.open(session_id.to_owned());
                    let events = session.trace().await.map_err(HttpFailure::from_graph)?;
                    let tree = build_trace_tree(events.clone());
                    Ok(json_response(
                        StatusCode::OK,
                        json!({
                            "session_id": session_id,
                            "events": events,
                            "tree": tree,
                        }),
                    ))
                }
                "eval" => {
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let session = self.sessions.open(session_id.to_owned());
                    if method == Method::GET {
                        let result = if let Some(run_id) = query.get("run_id") {
                            session
                                .eval_run(run_id)
                                .await
                                .map(|run| run.into_iter().collect::<Vec<_>>())
                        } else if let Some(turn_id) = query.get("turn_id") {
                            session.eval_runs_for_turn(turn_id).await
                        } else {
                            session.eval_runs().await
                        };
                        let runs = result.map_err(HttpFailure::from_graph)?;
                        Ok(json_response(StatusCode::OK, json!(runs)))
                    } else if method == Method::POST {
                        let request: EvalRequest = parse_json(body)?;
                        validate_non_empty("run_id", &request.run_id)?;
                        let run = session
                            .run_intake_eval(&request.run_id, request.enable_rewrite)
                            .await
                            .map_err(HttpFailure::from_graph)?;
                        Ok(json_response(StatusCode::OK, json!(run)))
                    } else {
                        Err(method_not_allowed())
                    }
                }
                "reconcile" => {
                    if method != Method::POST {
                        return Err(method_not_allowed());
                    }
                    let principal = require_principal(headers)?;
                    self.require_session_owner(&principal, session_id).await?;
                    let request: ReconcileBody = parse_json(body)?;
                    validate_non_empty("execution_id", &request.execution_id)?;
                    validate_non_empty("reason", &request.reason)?;
                    if request
                        .actor
                        .as_ref()
                        .is_some_and(|actor| actor.id == "model")
                    {
                        return Err(HttpFailure::new(
                            StatusCode::CONFLICT,
                            ErrorCode::ReconcileRejected,
                            "the model cannot reconcile unknown executions",
                        ));
                    }
                    let session = self.sessions.open(session_id.to_owned());
                    let record = session
                        .reconcile(ReconcileRequest {
                            execution_id: request.execution_id,
                            outcome: request.outcome,
                            result_summary: request.result_summary,
                            reason: request.reason,
                            actor: principal,
                        })
                        .await
                        .map_err(HttpFailure::from_graph)?;
                    Ok(json_response(StatusCode::OK, json!(record)))
                }
                _ => Err(not_found(path)),
            },
            ["environments"] => {
                let principal = require_principal(headers)?;
                match *method {
                    Method::GET => {
                        let environments = self.environments()?;
                        let listed = environments
                            .list_environments()
                            .await
                            .map_err(HttpFailure::from_service)?;
                        let owned: Vec<ManagedEnvironment> = listed
                            .into_iter()
                            .filter(|environment| {
                                environment
                                    .owner
                                    .as_ref()
                                    .is_some_and(|owner| owner.id == principal.id)
                            })
                            .collect();
                        Ok(json_response(StatusCode::OK, json!(owned)))
                    }
                    Method::POST => {
                        let request: CreateEnvironmentRequest = parse_json(body)?;
                        let environments = self.environments()?;
                        let managed = environments
                            .create_environment(request.profile, Some(principal))
                            .await
                            .map_err(HttpFailure::from_service)?;
                        Ok(json_response(StatusCode::OK, json!(managed)))
                    }
                    _ => Err(method_not_allowed()),
                }
            }
            ["environments", environment_id] => {
                if method != Method::GET {
                    return Err(method_not_allowed());
                }
                let principal = require_principal(headers)?;
                let environments = self.environments()?;
                let managed = environments
                    .require_owner(&principal, environment_id)
                    .await
                    .map_err(HttpFailure::from_service)?;
                Ok(json_response(StatusCode::OK, json!(managed)))
            }
            ["environments", environment_id, action] => {
                if method != Method::POST {
                    return Err(method_not_allowed());
                }
                let principal = require_principal(headers)?;
                let environments = self.environments()?;
                environments
                    .require_owner(&principal, environment_id)
                    .await
                    .map_err(HttpFailure::from_service)?;
                let managed = match *action {
                    "provision" => environments
                        .provision_environment(
                            environment_id,
                            HTTP_WORKER_ID,
                            HTTP_ENVIRONMENT_LEASE_MS,
                        )
                        .await
                        .map_err(HttpFailure::from_service)?,
                    "stop" => environments
                        .stop_environment(environment_id, HTTP_WORKER_ID, HTTP_ENVIRONMENT_LEASE_MS)
                        .await
                        .map_err(HttpFailure::from_service)?,
                    _ => return Err(not_found(path)),
                };
                Ok(json_response(StatusCode::OK, json!(managed)))
            }
            _ => Err(not_found(path)),
        }
    }

    async fn require_session_owner(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> Result<(), HttpFailure> {
        self.api
            .require_owner(principal, session_id)
            .await
            .map_err(HttpFailure::from_service)
    }

    async fn session_summary(
        &self,
        principal: &Principal,
        session_id: &str,
    ) -> Result<Value, HttpFailure> {
        self.require_session_owner(principal, session_id).await?;
        let owner = self
            .api
            .session_owner(session_id)
            .await
            .map_err(HttpFailure::from_service)?;
        let session = self.sessions.open(session_id.to_owned());
        session.restore().await.map_err(HttpFailure::from_graph)?;
        let state = session.state().await.map_err(HttpFailure::from_graph)?;
        let usage = state.usage.clone();
        let binding = session.binding().await.map_err(HttpFailure::from_graph)?;
        Ok(json!({
            "session_id": session_id,
            "owner": owner,
            "state": state,
            "usage": usage,
            "binding": binding,
        }))
    }

    async fn respond(
        &self,
        principal: &Principal,
        session_id: &str,
        request: RespondRequest,
    ) -> Result<Response<HttpBody>, HttpFailure> {
        let session = self.sessions.open(session_id.to_owned());
        let interaction_id = request
            .question_id
            .clone()
            .or_else(|| request.approval_id.clone())
            .or_else(|| request.interaction_id.clone())
            .ok_or_else(|| {
                HttpFailure::bad_request(
                    "respond requires interaction_id, approval_id, or question_id",
                )
            })?;
        validate_non_empty("interaction_id", &interaction_id)?;
        if let Some(answer) = request.answer {
            let answered = session
                .respond_question_as(
                    &interaction_id,
                    QuestionResponse {
                        question_id: interaction_id.clone(),
                        answer,
                    },
                    principal,
                )
                .await
                .map_err(HttpFailure::from_graph)?;
            return Ok(json_response(
                StatusCode::OK,
                json!({
                    "session_id": session_id,
                    "interaction_id": interaction_id,
                    "kind": "question",
                    "question": answered,
                }),
            ));
        }
        let mut payload = json!({ "approval_id": interaction_id });
        let object = payload.as_object_mut().expect("object");
        if let Some(nonce) = request.nonce {
            object.insert("nonce".into(), json!(nonce));
        }
        if let Some(args_hash) = request.args_hash {
            object.insert("args_hash".into(), json!(args_hash));
        }
        if let Some(action) = request.action {
            object.insert("action".into(), json!(action));
        }
        if let Some(arguments) = request.arguments {
            object.insert("arguments".into(), arguments);
        }
        if let Some(grant_scope) = request.grant_scope {
            object.insert("grant_scope".into(), json!(grant_scope));
        }
        if let Some(grant_ttl_ms) = request.grant_ttl_ms {
            object.insert("grant_ttl_ms".into(), json!(grant_ttl_ms));
        }
        if let Some(reason) = request.reason {
            object.insert("reason".into(), json!(reason));
        }
        let response = ApprovalResponse::parse(&payload).map_err(HttpFailure::from_graph)?;
        let state = session
            .respond(&interaction_id, response)
            .await
            .map_err(HttpFailure::from_graph)?;
        let usage = state.usage.clone();
        Ok(json_response(
            StatusCode::OK,
            json!({
                "session_id": session_id,
                "interaction_id": interaction_id,
                "kind": "tool_approval",
                "state": state,
                "usage": usage,
            }),
        ))
    }

    fn environments(&self) -> Result<&Arc<EnvironmentManager>, HttpFailure> {
        self.environments.as_ref().ok_or_else(|| {
            HttpFailure::bad_request("environment manager is not configured for this HTTP API")
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_http_turn(
        &self,
        headers: &HeaderMap,
        principal: &Principal,
        session_id: &str,
        scope: &'static str,
        request_hash: &str,
        body_key: Option<&str>,
        body_run_id: Option<&str>,
    ) -> Result<HttpTurnAction, HttpFailure> {
        let header_key = normalize_optional_identity(
            "Idempotency-Key",
            header_optional(headers, "idempotency-key")?.as_deref(),
        )?;
        let body_key = normalize_optional_identity("idempotency_key", body_key)?;
        let key = match (header_key, body_key) {
            (Some(header), Some(body)) if header != body => {
                return Err(HttpFailure::bad_request(
                    "idempotency_key body field and Idempotency-Key header differ",
                ));
            }
            (Some(header), _) => Some(header),
            (None, body) => body,
        };
        let explicit_run_id = normalize_optional_identity("run_id", body_run_id)?;
        let now_ms = system_now_ms();
        let run_id = match explicit_run_id.as_deref() {
            Some(run_id) => run_id.to_owned(),
            None => match key.as_deref() {
                Some(key) => derive_turn_run_id(scope, &principal.id, session_id, key),
                None => fresh_submission_id(session_id, now_ms),
            },
        };
        let turn = PendingHttpTurn {
            scope,
            owner_id: principal.id.clone(),
            session_id: session_id.to_owned(),
            key: key.clone(),
            run_id: run_id.clone(),
            tracked: key.is_some() || explicit_run_id.is_some(),
        };
        if !turn.tracked {
            return Ok(HttpTurnAction::Execute(turn));
        }
        let record = IdempotencyRecord {
            scope: scope.to_owned(),
            owner_id: principal.id.clone(),
            session_id: session_id.to_owned(),
            idempotency_key: key,
            request_hash: request_hash.to_owned(),
            run_id: run_id.clone(),
            job_id: None,
            response: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        match self
            .api
            .store()
            .claim_idempotency(record)
            .await
            .map_err(HttpFailure::from_service)?
        {
            IdempotencyClaim::Created(_) => Ok(HttpTurnAction::Execute(turn)),
            IdempotencyClaim::Existing(existing) => match existing.response {
                Some(response) => Ok(HttpTurnAction::Replay {
                    run_id: existing.run_id,
                    response,
                }),
                None => Err(HttpFailure::new(
                    StatusCode::CONFLICT,
                    ErrorCode::IdempotencyInProgress,
                    format!("request for run `{}` is still in progress", existing.run_id),
                )),
            },
        }
    }
}

enum HttpTurnAction {
    Execute(PendingHttpTurn),
    Replay { run_id: String, response: Value },
}

struct PendingHttpTurn {
    scope: &'static str,
    owner_id: String,
    session_id: String,
    key: Option<String>,
    run_id: String,
    tracked: bool,
}

impl PendingHttpTurn {
    fn identity(&self) -> TurnIdentity {
        let mut identity = TurnIdentity::new().with_run_id(self.run_id.clone());
        if let Some(key) = self.key.clone() {
            identity = identity.with_idempotency_key(key);
        }
        identity
    }

    async fn complete(&self, store: &Arc<dyn ServiceStore>, response: Value) -> ServiceResult<()> {
        if !self.tracked {
            return Ok(());
        }
        store
            .complete_idempotency(
                self.scope,
                &self.owner_id,
                &self.session_id,
                &self.run_id,
                response,
                system_now_ms(),
            )
            .await?;
        Ok(())
    }

    async fn release(&self, store: &Arc<dyn ServiceStore>) {
        if self.tracked {
            let _ = store
                .release_idempotency(self.scope, &self.owner_id, &self.session_id, &self.run_id)
                .await;
        }
    }
}

struct PendingHttpTurnRelease {
    store: Arc<dyn ServiceStore>,
    scope: &'static str,
    owner_id: String,
    session_id: String,
    run_id: String,
    active: bool,
}

impl PendingHttpTurnRelease {
    fn new(turn: &PendingHttpTurn, store: Arc<dyn ServiceStore>) -> Self {
        Self {
            store,
            scope: turn.scope,
            owner_id: turn.owner_id.clone(),
            session_id: turn.session_id.clone(),
            run_id: turn.run_id.clone(),
            active: turn.tracked,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PendingHttpTurnRelease {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let store = Arc::clone(&self.store);
        let scope = self.scope;
        let owner_id = std::mem::take(&mut self.owner_id);
        let session_id = std::mem::take(&mut self.session_id);
        let run_id = std::mem::take(&mut self.run_id);
        runtime.spawn(async move {
            let _ = store
                .release_idempotency(scope, &owner_id, &session_id, &run_id)
                .await;
        });
    }
}

fn normalize_optional_identity(
    field: &str,
    value: Option<&str>,
) -> Result<Option<String>, HttpFailure> {
    match value {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err(HttpFailure::bad_request(format!(
                    "`{field}` must not be empty when provided"
                )))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

fn http_turn_request_hash(
    scope: &str,
    session_id: &str,
    text: &str,
    modes: Option<&[String]>,
) -> Result<String, HttpFailure> {
    let modes = modes.map(|modes| {
        let mut sorted = modes.to_vec();
        sorted.sort();
        sorted
    });
    let payload = json!({
        "v": 1,
        "scope": scope,
        "session_id": session_id,
        "text": text,
        "modes": modes,
    });
    let bytes =
        nano_runtime::canonical::canonical_json_bytes(&payload).map_err(HttpFailure::from_graph)?;
    Ok(nano_runtime::canonical::sha256_hex(&bytes))
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
struct CreateSessionRequest {
    session_id: String,
    #[serde(default)]
    principal: Option<Principal>,
    #[serde(default)]
    owner: Option<Principal>,
}

#[derive(Debug, Deserialize)]
struct MessageRequest {
    #[serde(alias = "message")]
    text: String,
    #[serde(default, alias = "idempotencyKey")]
    idempotency_key: Option<String>,
    #[serde(default, alias = "runId")]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StreamRequest {
    #[serde(alias = "message")]
    text: String,
    #[serde(default)]
    modes: Option<Vec<String>>,
    #[serde(default, alias = "idempotencyKey")]
    idempotency_key: Option<String>,
    #[serde(default, alias = "runId")]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RespondRequest {
    #[serde(default)]
    interaction_id: Option<String>,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    question_id: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    args_hash: Option<String>,
    #[serde(default)]
    action: Option<nano_runtime::ApprovalAction>,
    #[serde(default)]
    arguments: Option<Value>,
    #[serde(default)]
    grant_scope: Option<nano_runtime::GrantScope>,
    #[serde(default)]
    grant_ttl_ms: Option<u64>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    answer: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CancelRequest {
    #[serde(default, alias = "approval_id", alias = "question_id")]
    interaction_id: Option<String>,
    #[serde(default, alias = "runId")]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EvalRequest {
    run_id: String,
    #[serde(default)]
    enable_rewrite: bool,
}

#[derive(Debug, Deserialize)]
struct ReconcileBody {
    execution_id: String,
    outcome: ReconcileOutcome,
    #[serde(default)]
    result_summary: Option<Value>,
    reason: String,
    #[serde(default)]
    actor: Option<Principal>,
}

#[derive(Debug, Deserialize)]
struct CreateEnvironmentRequest {
    profile: RuntimeProfile,
}

fn pending_interaction_view(interaction: &PendingInteraction) -> ServiceResult<Value> {
    let mut value = serde_json::to_value(interaction)?;
    match interaction {
        PendingInteraction::ToolApproval(approval) => {
            let payload = &approval.payload;
            let display = ToolApprovalDisplay {
                approval_id: approval.interaction_id.clone(),
                args_hash: approval.args_hash.clone(),
                nonce: approval.nonce.clone(),
                expires_at_ms: approval.expires_at_ms,
                tool_name: payload.tool_name.clone(),
                arguments: payload.arguments_preview.clone(),
                reason: payload.reason.clone(),
                risk: payload.risk.clone(),
                diff: argument_diff(&payload.tool_name, &payload.arguments_preview, None),
                grant_scope: payload
                    .grant_scope_offer
                    .clone()
                    .and_then(|scope| serde_json::to_value(scope).ok()),
            };
            let surface_id = display.surface_id();
            let messages = tool_approval_messages(&display);
            let fields = tool_approval_interrupt_fields(&display);
            let source = json!({
                "session_id": approval.session_id,
                "submission_id": payload.submission_id,
                "execution_id": approval.execution_id,
                "interaction_id": approval.interaction_id,
                "approval_id": payload.approval_id,
                "call_id": payload.call_id,
                "tool_name": payload.tool_name,
                "args_hash": approval.args_hash,
                "nonce": approval.nonce,
                "effects": payload.effects,
                "expires_at_ms": approval.expires_at_ms,
                "status": approval.status,
                "edit_rounds": approval.edit_rounds,
            });
            value["a2ui"] = json!(messages);
            value["display"] = json!({
                "surface_id": surface_id,
                "kind": "tool_approval",
                "tool_name": display.tool_name,
                "arguments": display.arguments,
                "diff": display.diff,
                "risk": display.risk,
                "reason": display.reason,
                "grant_scope": display.grant_scope,
                "expected_actions": fields.get("expectedActions").cloned().unwrap_or(Value::Null),
                "source": source,
            });
        }
        PendingInteraction::Question(question) => {
            let display = QuestionDisplay {
                question_id: question.interaction_id.clone(),
                question: question.question.clone(),
                options: question.options.clone(),
                allow_free_text: question.allow_free_text,
                expires_at_ms: question.expires_at_ms,
            };
            let surface_id = display.surface_id();
            let messages = question_messages(&display);
            let source = json!({
                "session_id": question.session_id,
                "submission_id": question.submission_id,
                "interaction_id": question.interaction_id,
                "question_id": question.interaction_id,
                "expires_at_ms": question.expires_at_ms,
                "status": question.status,
            });
            value["a2ui"] = json!(messages);
            value["display"] = json!({
                "surface_id": surface_id,
                "kind": "question",
                "question": display.question,
                "options": display.options,
                "allow_free_text": display.allow_free_text,
                "expected_actions": [{
                    "name": "answer_question",
                    "sourceComponentId": "answer_btn",
                }],
                "source": source,
            });
        }
    }
    Ok(value)
}

struct HttpFailure {
    status: StatusCode,
    code: ErrorCode,
    message: String,
}

impl HttpFailure {
    fn new(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, ErrorCode::InvalidGraph, message)
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, ErrorCode::PolicyDenied, message)
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, ErrorCode::PolicyDenied, message)
    }

    fn not_found(path: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            ErrorCode::TaskNotFound,
            format!("unknown path `{path}`"),
        )
    }

    fn from_graph(error: GraphError) -> Self {
        let code = error.error_code();
        let status = match code {
            ErrorCode::PolicyDenied
            | ErrorCode::HardFloorDenied
            | ErrorCode::UnattendedAskDenied => StatusCode::FORBIDDEN,
            ErrorCode::TaskNotFound => StatusCode::NOT_FOUND,
            ErrorCode::ApprovalRequired
            | ErrorCode::ApprovalExpired
            | ErrorCode::ApprovalMismatch
            | ErrorCode::ApprovalAlreadyConsumed
            | ErrorCode::QuestionInvalid
            | ErrorCode::GrantInvalid
            | ErrorCode::UnknownOutcome
            | ErrorCode::ReconcileRejected
            | ErrorCode::SessionExecutionMismatch
            | ErrorCode::IdempotencyConflict
            | ErrorCode::RunConflict
            | ErrorCode::IdempotencyInProgress
            | ErrorCode::IdempotencyReplayUnavailable
            | ErrorCode::NodeCancelled => StatusCode::CONFLICT,
            ErrorCode::NodeTimeout => StatusCode::GATEWAY_TIMEOUT,
            ErrorCode::Internal | ErrorCode::AuditWriteFailed => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        };
        Self::new(status, code, error.to_string())
    }

    fn from_service(error: ServiceError) -> Self {
        match error {
            ServiceError::OwnershipDenied(message) => Self::forbidden(message),
            ServiceError::JobNotFound(message) | ServiceError::EnvironmentNotFound(message) => {
                Self::new(StatusCode::NOT_FOUND, ErrorCode::TaskNotFound, message)
            }
            ServiceError::StaleLease { .. }
            | ServiceError::JobNotLeased(_)
            | ServiceError::EnvironmentLeaseConflict(_) => Self::new(
                StatusCode::CONFLICT,
                ErrorCode::InvalidUpdate,
                error.to_string(),
            ),
            ServiceError::EnvironmentNotReady(message) => {
                Self::new(StatusCode::CONFLICT, ErrorCode::InvalidGraph, message)
            }
            ServiceError::InvalidRequest(message) => Self::bad_request(message),
            ServiceError::IdempotencyConflict(message) => Self::new(
                StatusCode::CONFLICT,
                ErrorCode::IdempotencyConflict,
                message,
            ),
            ServiceError::RunConflict(message) => {
                Self::new(StatusCode::CONFLICT, ErrorCode::RunConflict, message)
            }
            ServiceError::IdempotencyInProgress(message) => Self::new(
                StatusCode::CONFLICT,
                ErrorCode::IdempotencyInProgress,
                message,
            ),
            ServiceError::IdempotencyReplayUnavailable(message) => Self::new(
                StatusCode::CONFLICT,
                ErrorCode::IdempotencyReplayUnavailable,
                message,
            ),
            ServiceError::Storage(message) | ServiceError::Environment(message) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                message,
            ),
            ServiceError::Runtime(message) => {
                if message.starts_with("policy denied:")
                    || message.starts_with("hard floor denied:")
                    || message.starts_with("unattended ask denied:")
                {
                    Self::forbidden(message)
                } else if message.starts_with("invalid graph:")
                    || message.starts_with("serialization error:")
                    || message.starts_with("invalid policy:")
                {
                    Self::bad_request(message)
                } else {
                    Self::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::Internal,
                        message,
                    )
                }
            }
        }
    }

    fn into_response(self) -> Response<HttpBody> {
        json_response(
            self.status,
            json!({
                "code": self.code.as_str(),
                "message": self.message,
            }),
        )
    }
}

fn method_not_allowed() -> HttpFailure {
    HttpFailure::new(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorCode::InvalidGraph,
        "method is not allowed for this path",
    )
}

fn not_found(path: &str) -> HttpFailure {
    HttpFailure::not_found(path)
}

fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, HttpFailure> {
    serde_json::from_slice(body).map_err(|error| {
        HttpFailure::new(
            StatusCode::BAD_REQUEST,
            ErrorCode::Serialization,
            format!("invalid JSON body: {error}"),
        )
    })
}

fn validate_non_empty(field: &str, value: &str) -> Result<(), HttpFailure> {
    if value.trim().is_empty() {
        Err(HttpFailure::bad_request(format!(
            "`{field}` must not be empty"
        )))
    } else {
        Ok(())
    }
}

fn parse_stream_modes(modes: Option<&[String]>) -> Result<StreamModes, HttpFailure> {
    let Some(modes) = modes else {
        return Ok(StreamModes::all());
    };
    if modes.is_empty() {
        return Err(HttpFailure::bad_request(
            "stream modes must not be empty when provided",
        ));
    }
    let mut parsed = StreamModes::none();
    for mode in modes {
        let value = mode
            .parse::<StreamMode>()
            .map_err(|error| HttpFailure::bad_request(error.to_string()))?;
        parsed.insert(value);
    }
    Ok(parsed)
}

fn header_optional(headers: &HeaderMap, name: &str) -> Result<Option<String>, HttpFailure> {
    match headers.get(name) {
        Some(value) => value
            .to_str()
            .map(|value| Some(value.to_owned()))
            .map_err(|_| HttpFailure::bad_request(format!("header `{name}` is not valid text"))),
        None => Ok(None),
    }
}

fn validate_principal(principal: Principal) -> Result<Principal, HttpFailure> {
    validate_non_empty("principal.id", &principal.id)?;
    Ok(principal)
}

fn require_principal(headers: &HeaderMap) -> Result<Principal, HttpFailure> {
    resolve_principal(headers, None)
}

fn resolve_principal(
    headers: &HeaderMap,
    body_principal: Option<&Principal>,
) -> Result<Principal, HttpFailure> {
    let header_id = header_optional(headers, "x-nano-principal-id")?;
    if let Some(id) = header_id {
        let id = id.trim().to_owned();
        if id.is_empty() {
            return Err(HttpFailure::unauthorized(
                "x-nano-principal-id must not be empty",
            ));
        }
        if let Some(body) = body_principal
            && body.id != id
        {
            return Err(HttpFailure::forbidden(format!(
                "principal header `{id}` does not match body principal `{}`",
                body.id
            )));
        }
        let kind = match header_optional(headers, "x-nano-principal-kind")? {
            None => PrincipalKind::User,
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "user" => PrincipalKind::User,
                "application" => PrincipalKind::Application,
                "system" => PrincipalKind::System,
                other => {
                    return Err(HttpFailure::bad_request(format!(
                        "unknown principal kind `{other}`"
                    )));
                }
            },
        };
        let display_name = header_optional(headers, "x-nano-principal-display-name")?;
        return Ok(Principal {
            id,
            kind,
            display_name,
        });
    }
    if let Some(principal) = body_principal {
        return validate_principal(principal.clone());
    }
    Err(HttpFailure::unauthorized(
        "missing verified principal header `x-nano-principal-id`",
    ))
}

async fn read_body(body: Incoming) -> Result<Bytes, HttpFailure> {
    let limited = Limited::new(body, MAX_BODY_BYTES);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(error) => Err(HttpFailure::bad_request(format!(
            "invalid request body: {error}"
        ))),
    }
}

fn empty_response(status: StatusCode) -> Response<HttpBody> {
    let mut response = Response::new(Empty::<Bytes>::new().boxed_unsync());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "content-type, idempotency-key, x-nano-principal-id, x-nano-principal-kind, x-nano-principal-display-name, x-nano-run-id, last-event-id",
        ),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}

fn json_response(status: StatusCode, value: Value) -> Response<HttpBody> {
    let bytes = serde_json::to_vec(&value).unwrap_or_else(|_| {
        b"{\"code\":\"INTERNAL\",\"message\":\"response serialization failed\"}".to_vec()
    });
    let mut response = Response::new(Full::new(Bytes::from(bytes)).boxed_unsync());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "content-type, idempotency-key, x-nano-principal-id, x-nano-principal-kind, x-nano-principal-display-name, x-nano-run-id, last-event-id",
        ),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}

fn with_run_id_header(mut response: Response<HttpBody>, run_id: &str) -> Response<HttpBody> {
    if let Ok(value) = HeaderValue::from_str(run_id) {
        response.headers_mut().insert(RUN_ID_HEADER, value);
    }
    response
}

fn sse_response(session: Session, mut stream: EnvelopeStream) -> Response<HttpBody> {
    let run_id = stream.run_id().map(ToOwned::to_owned);
    let (sender, receiver) = mpsc::channel::<Result<Frame<Bytes>, Infallible>>(SSE_BUFFER);
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                biased;
                _ = sender.closed() => {
                    stream.cancel();
                    break;
                }
                event = stream.next() => event,
            };
            let Some(event) = event else {
                break;
            };
            let payload = match serde_json::to_string(&event) {
                Ok(payload) => payload,
                Err(_) => {
                    stream.cancel();
                    break;
                }
            };
            let frame = format!(
                "event: StreamEnvelope\nid: {}\ndata: {payload}\n\n",
                event.event_id
            );
            if sender
                .send(Ok(Frame::data(Bytes::from(frame))))
                .await
                .is_err()
            {
                stream.cancel();
                break;
            }
            if session.record_stream_seq(event.seq).await.is_err() {
                stream.cancel();
                break;
            }
        }
        // Drain the terminal state so cancellation/failure restores the
        // session binding and successful runs record the completed turn.
        let _ = stream.finish().await;
    });
    let body_stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    });
    let mut response = Response::new(StreamBody::new(body_stream).boxed_unsync());
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "content-type, idempotency-key, x-nano-principal-id, x-nano-principal-kind, x-nano-principal-display-name, x-nano-run-id, last-event-id",
        ),
    );
    if let Some(run_id) = run_id
        && let Ok(value) = HeaderValue::from_str(&run_id)
    {
        headers.insert(RUN_ID_HEADER, value);
    }
    response
}

fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    output.push(value);
                    index += 3;
                    continue;
                }
                output.push(bytes[index]);
                index += 1;
            }
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}
