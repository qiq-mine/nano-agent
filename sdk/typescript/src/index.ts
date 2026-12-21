/**
 * Zero-runtime-dependency TypeScript client for the nano-agent HTTP/SSE API.
 *
 * The application authenticates callers and supplies the verified Principal to
 * the client. The client sends it in `x-nano-principal-id` (plus optional kind
 * and display name) headers; it never performs authentication itself and never
 * reflects credentials from responses.
 */

export type PrincipalKind = "user" | "application" | "system";

export interface Principal {
  id: string;
  kind: PrincipalKind;
  display_name?: string | null;
}

export interface PrincipalInput {
  id: string;
  kind?: PrincipalKind;
  display_name?: string | null;
}

function normalizePrincipal(principal: PrincipalInput): Principal {
  return {
    id: principal.id,
    kind: principal.kind ?? "user",
    ...(principal.display_name !== undefined
      ? { display_name: principal.display_name }
      : {}),
  };
}

export type ErrorCode =
  | "POLICY_DENIED"
  | "HARD_FLOOR_DENIED"
  | "INVALID_GRAPH"
  | "INVALID_UPDATE"
  | "INVALID_POLICY"
  | "SERIALIZATION"
  | "APPROVAL_REQUIRED"
  | "APPROVAL_EXPIRED"
  | "APPROVAL_MISMATCH"
  | "APPROVAL_ALREADY_CONSUMED"
  | "QUESTION_INVALID"
  | "GRANT_INVALID"
  | "UNKNOWN_OUTCOME"
  | "RECONCILE_REJECTED"
  | "AUDIT_WRITE_FAILED"
  | "SESSION_EXECUTION_MISMATCH"
  | "TASK_NOT_FOUND"
  | "INTERNAL"
  | (string & {});

/** Error thrown for non-2xx JSON responses from the nano-agent HTTP API. */
export class NanoAgentApiError extends Error {
  readonly status: number;
  readonly code: ErrorCode;

  constructor(status: number, code: ErrorCode, message: string) {
    super(message);
    this.name = "NanoAgentApiError";
    this.status = status;
    this.code = code;
  }
}

export interface HealthResponse {
  status: string;
}

export interface UsageTotals {
  prompt_tokens?: number;
  completion_tokens?: number;
  total_tokens?: number;
  model_calls?: number;
  tool_calls?: number;
  usage_reported?: boolean;
}

export interface MessageRecord {
  id: string;
  message: unknown;
  token_estimate?: number | null;
  source?: string | null;
  [key: string]: unknown;
}

export interface HarnessState {
  messages: MessageRecord[];
  todos?: unknown[];
  files?: Record<string, unknown>;
  usage?: UsageTotals;
  compactions?: unknown[];
  extra?: Record<string, unknown>;
  submission_id?: string;
  attempt_id?: string;
  definition_hash?: string;
  [key: string]: unknown;
}

export interface SessionBinding {
  session_id: string;
  definition_id: string;
  definition_hash: string;
  submission_id?: string | null;
  last_stream_seq: number;
}

export interface SessionSummary {
  session_id: string;
  owner: Principal | null;
  state: HarnessState;
  usage: UsageTotals;
  binding: SessionBinding | null;
}

export interface CreateSessionRequest {
  session_id: string;
  principal?: PrincipalInput;
  owner?: PrincipalInput;
}

export interface MessageRequest {
  text: string;
}

export interface MessageResponse {
  session_id: string;
  state: HarnessState;
  usage: UsageTotals;
}

export interface StreamMessageRequest {
  text: string;
  modes?: string[];
}

export type StreamMode =
  | "values"
  | "updates"
  | "checkpoints"
  | "tasks"
  | "debug"
  | "messages"
  | "custom"
  | "tools"
  | "a2ui"
  | string;

export interface StreamPart {
  type: StreamMode;
  ns?: string[];
  data?: unknown;
  interrupts?: unknown[];
  [key: string]: unknown;
}

/** A single session stream event returned by SSE. */
export interface StreamEnvelope {
  event_id: string;
  seq: number;
  session_id: string;
  submission_id?: string | null;
  attempt_id?: string | null;
  execution_id?: string | null;
  provisional: boolean;
  committed: boolean;
  ts_ms: number;
  part: StreamPart;
}

export type ApprovalAction = "approve" | "reject" | "edit" | "allow_session";
export type PendingStatus = "pending" | "consumed" | "expired" | "cancelled";
export type QuestionStatus =
  | "pending"
  | "answered"
  | "expired"
  | "cancelled";

export interface GrantScope {
  paths?: string[];
  hosts?: string[];
  commands?: unknown[];
}

export interface ApprovalResponse {
  approval_id: string;
  nonce: string;
  args_hash: string;
  action: ApprovalAction;
  arguments?: unknown;
  grant_scope?: GrantScope;
  grant_ttl_ms?: number;
  reason?: string;
}

export interface PendingApproval {
  kind: "tool_approval";
  interaction_id: string;
  session_id: string;
  execution_id: string;
  status: PendingStatus;
  payload: Record<string, unknown>;
  expires_at_ms: number;
  nonce: string;
  args_hash: string;
  edit_rounds?: number;
  consumed_response?: ApprovalResponse | null;
}

export interface PendingQuestion {
  kind: "question";
  interaction_id: string;
  session_id: string;
  submission_id: string;
  question: string;
  options: string[];
  allow_free_text: boolean;
  context?: unknown;
  created_at_ms: number;
  expires_at_ms: number;
  status: QuestionStatus;
  answer?: string | null;
  answered_by?: Principal | null;
  answered_at_ms?: number | null;
}

export type PendingInteraction = PendingApproval | PendingQuestion;

export interface RespondApprovalRequest {
  interaction_id?: string;
  approval_id?: string;
  nonce: string;
  args_hash: string;
  action: ApprovalAction;
  arguments?: unknown;
  grant_scope?: GrantScope;
  grant_ttl_ms?: number;
  reason?: string;
}

export interface RespondQuestionRequest {
  interaction_id?: string;
  question_id?: string;
  answer: string;
}

export type RespondRequest = RespondApprovalRequest | RespondQuestionRequest;

export interface RespondApprovalResponse {
  session_id: string;
  interaction_id: string;
  kind: "tool_approval";
  state: HarnessState;
  usage: UsageTotals;
}

export interface RespondQuestionResponse {
  session_id: string;
  interaction_id: string;
  kind: "question";
  question: PendingQuestion;
}

export type RespondResponse =
  | RespondApprovalResponse
  | RespondQuestionResponse;

export interface CancelRequest {
  interaction_id: string;
}

export interface CancelResponse {
  session_id: string;
  interaction_id: string;
  cancelled: boolean;
}

export interface AuditEvent {
  event_id: string;
  kind: string;
  seq?: number;
  ts_ms: number;
  actor?: Principal;
  definition_id?: string;
  definition_hash?: string;
  session_id: string;
  submission_id?: string;
  attempt_id?: string;
  execution_id?: string;
  call_id?: string;
  tool_name?: string;
  policy_version?: string;
  decision?: string;
  decision_origin?: string;
  args_hash?: string;
  args_summary?: unknown;
  execution_state?: string;
  result_summary?: unknown;
  duration_ms?: number;
  error_code?: string;
  [key: string]: unknown;
}

export interface TraceUsage {
  state: "unknown" | "known";
  prompt_tokens?: number;
  completion_tokens?: number;
  total_tokens?: number;
}

export interface TraceEvent {
  event_id: string;
  session_id: string;
  submission_id?: string;
  attempt_id?: string;
  execution_id?: string;
  parent_event_id?: string;
  kind: "model" | "tool" | "subagent" | "eval" | string;
  name: string;
  status: string;
  ts_ms: number;
  duration_ms?: number;
  retry_count?: number;
  usage?: TraceUsage;
  diagnostics?: Record<string, unknown>;
  attributes?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface TraceTreeNode {
  event: TraceEvent;
  children: TraceTreeNode[];
}

export interface TraceResponse {
  session_id: string;
  events: TraceEvent[];
  tree: TraceTreeNode[];
}

export interface EvalRow {
  case_id: string;
  session_id: string;
  turn_id: string;
  run_id: string;
  expected: string;
  actual: string;
  passed: boolean;
  assessment: Record<string, unknown>;
  runtime_event_ids: string[];
  [key: string]: unknown;
}

export interface EvalRunResult {
  session_id: string;
  run_id: string;
  rows: EvalRow[];
  passed: number;
}

export interface EvalQuery {
  run_id?: string;
  turn_id?: string;
}

export interface EvalTriggerRequest {
  run_id: string;
  enable_rewrite?: boolean;
}

export type ReconcileOutcome = "committed" | "failed";

export interface ReconcileRequest {
  execution_id: string;
  outcome: ReconcileOutcome;
  result_summary?: unknown;
  reason: string;
  actor?: PrincipalInput;
}

export interface ToolExecution {
  execution_id: string;
  session_id: string;
  submission_id: string;
  attempt_id: string;
  call_id: string;
  tool_call_index: number;
  tool_name: string;
  args_hash: string;
  idempotency_key: string;
  state: string;
  decision_origin?: string | null;
  result_summary?: unknown;
  error_code?: string | null;
  created_at_ms: number;
  updated_at_ms: number;
  started_at_ms?: number | null;
  finished_at_ms?: number | null;
}

export type PathAccess = "read_write" | "read_only";
export type NetworkPolicy = "deny" | { allowlist: { hosts: string[] } };

export interface ResourceLimits {
  cpu_millis?: number | null;
  memory_bytes?: number | null;
  timeout_ms?: number | null;
  max_processes?: number | null;
}

export interface RuntimeProfile {
  image?: string;
  mounts?: Array<{
    source: string;
    target: string;
    access?: PathAccess;
  }>;
  writable_paths?: string[];
  readonly_paths?: string[];
  network?: NetworkPolicy;
  env?: Record<string, string>;
  secrets?: Array<{ name: string; source: string }>;
  resources?: ResourceLimits;
}

export type EnvironmentState =
  | "unprovisioned"
  | "provisioning"
  | "ready"
  | "stopping"
  | "stopped"
  | "failed";

export type IsolationBoundary = "none" | "sandbox";

export interface Environment {
  environment_id: string;
  profile: RuntimeProfile;
  profile_hash: string;
  state: EnvironmentState;
  isolation: IsolationBoundary;
  provisioner?: string | null;
  provisioned_at_ms?: number | null;
  failure?: string | null;
}

export interface ManagedEnvironment {
  environment: Environment;
  owner?: Principal | null;
  lease_owner?: string | null;
  lease_expires_at_ms?: number | null;
  updated_at_ms: number;
}

export interface CreateEnvironmentRequest {
  profile: RuntimeProfile;
}

export interface SseEvent {
  event?: string;
  id?: string;
  data: string;
  retry?: number;
}

/**
 * Incremental Server-Sent Events parser.
 *
 * It handles arbitrary chunk boundaries, CRLF/LF/CR line endings, comments,
 * multi-line `data:` fields, `event:`, `id:` and `retry:` fields. Feed chunks
 * from `TextDecoder` streams via `push`, then call `finish` at EOF.
 */
export class SseParser {
  private readonly decoder = new TextDecoder();
  private line = "";
  private skipLf = false;
  private dataLines: string[] = [];
  private event: string | undefined;
  private id: string | undefined;
  private retry: number | undefined;

  push(chunk: string | Uint8Array): SseEvent[] {
    const text =
      typeof chunk === "string"
        ? chunk
        : this.decoder.decode(chunk, { stream: true });
    return this.consume(text);
  }

  finish(): SseEvent[] {
    const events: SseEvent[] = [];
    const tail = this.decoder.decode();
    if (tail) {
      events.push(...this.consume(tail));
    }
    if (this.line.length > 0) {
      this.endLine(events);
      this.line = "";
    }
    this.dispatch(events);
    this.skipLf = false;
    return events;
  }

  private consume(text: string): SseEvent[] {
    const events: SseEvent[] = [];
    for (const char of text) {
      if (this.skipLf) {
        this.skipLf = false;
        if (char === "\n") {
          continue;
        }
      }
      if (char === "\r") {
        this.endLine(events);
        this.skipLf = true;
      } else if (char === "\n") {
        this.endLine(events);
      } else {
        this.line += char;
      }
    }
    return events;
  }

  private endLine(events: SseEvent[]): void {
    const line = this.line;
    this.line = "";
    if (line === "") {
      this.dispatch(events);
      return;
    }
    if (line.startsWith(":")) {
      return;
    }
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) {
      value = value.slice(1);
    }
    switch (field) {
      case "data":
        this.dataLines.push(value);
        break;
      case "event":
        this.event = value;
        break;
      case "id":
        this.id = value;
        break;
      case "retry": {
        const parsed = Number.parseInt(value, 10);
        if (Number.isFinite(parsed) && parsed >= 0) {
          this.retry = parsed;
        }
        break;
      }
      default:
        break;
    }
  }

  private dispatch(events: SseEvent[]): void {
    if (this.dataLines.length === 0) {
      this.event = undefined;
      this.id = undefined;
      this.retry = undefined;
      return;
    }
    const event: SseEvent = { data: this.dataLines.join("\n") };
    if (this.event !== undefined) {
      event.event = this.event;
    }
    if (this.id !== undefined) {
      event.id = this.id;
    }
    if (this.retry !== undefined) {
      event.retry = this.retry;
    }
    events.push(event);
    this.dataLines = [];
    this.event = undefined;
    this.id = undefined;
    this.retry = undefined;
  }
}

/** Parses a complete SSE text payload. */
export function parseSseText(text: string): SseEvent[] {
  const parser = new SseParser();
  return [...parser.push(text), ...parser.finish()];
}

/** Parses one SSE data payload as a StreamEnvelope, validating required ids. */
export function parseStreamEnvelope(data: string): StreamEnvelope {
  const value = JSON.parse(data) as Partial<StreamEnvelope>;
  if (
    typeof value !== "object" ||
    value === null ||
    typeof value.event_id !== "string" ||
    typeof value.seq !== "number" ||
    typeof value.session_id !== "string" ||
    typeof value.part !== "object" ||
    value.part === null
  ) {
    throw new Error("SSE data is not a StreamEnvelope");
  }
  return value as StreamEnvelope;
}

/** Parses an SSE HTTP response body into StreamEnvelope events. */
export async function* parseSseResponse(
  response: Response,
): AsyncGenerator<StreamEnvelope, void, void> {
  if (!response.ok) {
    throw await apiErrorFromResponse(response);
  }
  if (!response.body) {
    throw new Error("stream response has no body");
  }
  const reader = response.body.getReader();
  const parser = new SseParser();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      if (!value) {
        continue;
      }
      for (const event of parser.push(value)) {
        if (event.data.trim().length > 0) {
          yield parseStreamEnvelope(event.data);
        }
      }
    }
    for (const event of parser.finish()) {
      if (event.data.trim().length > 0) {
        yield parseStreamEnvelope(event.data);
      }
    }
  } finally {
    reader.releaseLock();
  }
}

async function apiErrorFromResponse(
  response: Response,
): Promise<NanoAgentApiError> {
  let code: ErrorCode = "INTERNAL";
  let message = response.statusText || `HTTP ${response.status}`;
  try {
    const body = (await response.json()) as {
      code?: unknown;
      message?: unknown;
    };
    if (typeof body.code === "string" && body.code.length > 0) {
      code = body.code;
    }
    if (typeof body.message === "string" && body.message.length > 0) {
      message = body.message;
    }
  } catch {
    // Keep the HTTP status as the diagnostic when the error body is not JSON.
  }
  return new NanoAgentApiError(response.status, code, message);
}

export interface NanoAgentClientOptions {
  baseUrl: string;
  principal?: PrincipalInput;
  fetch?: typeof fetch;
  headers?: Record<string, string>;
}

export interface StreamMessageOptions {
  signal?: AbortSignal;
  principal?: PrincipalInput;
  modes?: StreamMode[];
}

interface RequestOptions {
  signal?: AbortSignal;
  principal?: PrincipalInput;
}

/**
 * Client for the stable nano-agent HTTP/SSE API.
 *
 * Every authenticated request uses the configured verified principal. Create
 * one client per authenticated principal, or call `withPrincipal` to derive a
 * client for another verified principal supplied by your application.
 */
export class NanoAgentClient {
  private readonly baseUrl: string;
  private readonly principalInput?: PrincipalInput;
  private readonly fetcher: typeof fetch;
  private readonly extraHeaders: Record<string, string>;

  constructor(options: NanoAgentClientOptions) {
    const fetcher = options.fetch ?? globalThis.fetch;
    if (typeof fetcher !== "function") {
      throw new Error("fetch is not available; pass options.fetch");
    }
    this.baseUrl = options.baseUrl.trim().replace(/\/+$/, "");
    this.principalInput = options.principal;
    this.fetcher = fetcher.bind(globalThis);
    this.extraHeaders = { ...(options.headers ?? {}) };
  }

  /** Returns a client using the same base URL/fetch but another principal. */
  withPrincipal(principal: PrincipalInput | undefined): NanoAgentClient {
    return new NanoAgentClient({
      baseUrl: this.baseUrl,
      ...(principal ? { principal } : {}),
      fetch: this.fetcher,
      headers: this.extraHeaders,
    });
  }

  private url(path: string): string {
    return `${this.baseUrl}${path}`;
  }

  private headersFor(
    principal: PrincipalInput,
    extra: Record<string, string> = {},
  ): Record<string, string> {
    const normalized = normalizePrincipal(principal);
    const headers: Record<string, string> = {
      ...this.extraHeaders,
      ...extra,
      "x-nano-principal-id": normalized.id,
      "x-nano-principal-kind": normalized.kind,
    };
    if (normalized.display_name) {
      headers["x-nano-principal-display-name"] = normalized.display_name;
    }
    return headers;
  }

  private principalFor(override?: PrincipalInput): PrincipalInput {
    const principal = override ?? this.principalInput;
    if (!principal) {
      throw new NanoAgentApiError(
        0,
        "POLICY_DENIED",
        "a verified principal is required to call this endpoint",
      );
    }
    return principal;
  }

  private async request<T>(
    method: string,
    path: string,
    body?: unknown,
    options: RequestOptions = {},
  ): Promise<T> {
    const headers: Record<string, string> = {
      accept: "application/json",
      ...this.extraHeaders,
    };
    if (path !== "/health") {
      const principal = this.principalFor(options.principal);
      Object.assign(headers, this.headersFor(principal));
    }
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await this.fetcher(this.url(path), {
      method,
      headers,
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
      ...(options.signal ? { signal: options.signal } : {}),
    });
    if (!response.ok) {
      throw await apiErrorFromResponse(response);
    }
    if (response.status === 204) {
      return undefined as T;
    }
    return (await response.json()) as T;
  }

  /** GET /health */
  health(signal?: AbortSignal): Promise<HealthResponse> {
    return this.request<HealthResponse>("GET", "/health", undefined, { signal });
  }

  /**
   * POST /sessions — creates or opens a session and declares its owner.
   * A string argument uses the configured principal as owner.
   */
  createSession(
    request: CreateSessionRequest | string,
    signal?: AbortSignal,
  ): Promise<SessionSummary> {
    const normalized =
      typeof request === "string" ? { session_id: request } : request;
    const principal = normalizePrincipal(
      this.principalFor(normalized.principal),
    );
    const owner = normalizePrincipal(normalized.owner ?? principal);
    return this.request<SessionSummary>(
      "POST",
      "/sessions",
      { session_id: normalized.session_id, principal, owner },
      { signal, principal },
    );
  }

  /** GET /sessions/:id */
  getSession(sessionId: string, signal?: AbortSignal): Promise<SessionSummary> {
    return this.request<SessionSummary>(
      "GET",
      `/sessions/${encodeURIComponent(sessionId)}`,
      undefined,
      { signal },
    );
  }

  /** POST /sessions/:id/messages — non-streaming turn. */
  sendMessage(
    sessionId: string,
    input: string | MessageRequest,
    signal?: AbortSignal,
  ): Promise<MessageResponse> {
    const text = typeof input === "string" ? input : input.text;
    return this.request<MessageResponse>(
      "POST",
      `/sessions/${encodeURIComponent(sessionId)}/messages`,
      { text },
      { signal },
    );
  }

  /**
   * POST /sessions/:id/stream — parses `text/event-stream` into
   * StreamEnvelope values.
   */
  async *streamMessage(
    sessionId: string,
    input: string | StreamMessageRequest,
    options: StreamMessageOptions = {},
  ): AsyncGenerator<StreamEnvelope, void, void> {
    const principal = this.principalFor(options.principal);
    const request =
      typeof input === "string" ? { text: input } : input;
    const modes = options.modes ?? request.modes;
    const response = await this.fetcher(
      this.url(`/sessions/${encodeURIComponent(sessionId)}/stream`),
      {
        method: "POST",
        headers: this.headersFor(principal, {
          accept: "text/event-stream",
          "content-type": "application/json",
        }),
        body: JSON.stringify({
          text: request.text,
          ...(modes ? { modes } : {}),
        }),
        ...(options.signal ? { signal: options.signal } : {}),
      },
    );
    yield* parseSseResponse(response);
  }

  /** GET /sessions/:id/pending */
  pending(
    sessionId: string,
    signal?: AbortSignal,
  ): Promise<PendingInteraction[]> {
    return this.request<PendingInteraction[]>(
      "GET",
      `/sessions/${encodeURIComponent(sessionId)}/pending`,
      undefined,
      { signal },
    );
  }

  /** POST /sessions/:id/respond — approves/rejects an approval or answers a question. */
  respond(
    sessionId: string,
    request: RespondRequest,
    signal?: AbortSignal,
  ): Promise<RespondResponse> {
    return this.request<RespondResponse>(
      "POST",
      `/sessions/${encodeURIComponent(sessionId)}/respond`,
      request,
      { signal },
    );
  }

  /** POST /sessions/:id/cancel */
  cancel(
    sessionId: string,
    interactionId: string,
    signal?: AbortSignal,
  ): Promise<CancelResponse> {
    return this.request<CancelResponse>(
      "POST",
      `/sessions/${encodeURIComponent(sessionId)}/cancel`,
      { interaction_id: interactionId },
      { signal },
    );
  }

  /** GET /sessions/:id/audit */
  audit(sessionId: string, signal?: AbortSignal): Promise<AuditEvent[]> {
    return this.request<AuditEvent[]>(
      "GET",
      `/sessions/${encodeURIComponent(sessionId)}/audit`,
      undefined,
      { signal },
    );
  }

  /** GET /sessions/:id/trace */
  trace(sessionId: string, signal?: AbortSignal): Promise<TraceResponse> {
    return this.request<TraceResponse>(
      "GET",
      `/sessions/${encodeURIComponent(sessionId)}/trace`,
      undefined,
      { signal },
    );
  }

  /** GET /sessions/:id/eval with optional run_id or turn_id filter. */
  eval(
    sessionId: string,
    query?: EvalQuery,
    signal?: AbortSignal,
  ): Promise<EvalRunResult[]> {
    const params = new URLSearchParams();
    if (query?.run_id) {
      params.set("run_id", query.run_id);
    }
    if (query?.turn_id) {
      params.set("turn_id", query.turn_id);
    }
    const queryString = params.toString();
    const suffix = queryString.length > 0 ? `?${queryString}` : "";
    return this.request<EvalRunResult[]>(
      "GET",
      `/sessions/${encodeURIComponent(sessionId)}/eval${suffix}`,
      undefined,
      { signal },
    );
  }

  /** POST /sessions/:id/eval */
  runEval(
    sessionId: string,
    runId: string,
    enableRewrite = false,
    signal?: AbortSignal,
  ): Promise<EvalRunResult> {
    const body: EvalTriggerRequest = {
      run_id: runId,
      enable_rewrite: enableRewrite,
    };
    return this.request<EvalRunResult>(
      "POST",
      `/sessions/${encodeURIComponent(sessionId)}/eval`,
      body,
      { signal },
    );
  }

  /** POST /sessions/:id/reconcile — binds actor to the configured principal. */
  reconcile(
    sessionId: string,
    request: ReconcileRequest,
    signal?: AbortSignal,
  ): Promise<ToolExecution> {
    const body: Record<string, unknown> = {
      execution_id: request.execution_id,
      outcome: request.outcome,
      reason: request.reason,
    };
    if (request.result_summary !== undefined) {
      body.result_summary = request.result_summary;
    }
    if (request.actor !== undefined) {
      body.actor = normalizePrincipal(request.actor);
    }
    return this.request<ToolExecution>(
      "POST",
      `/sessions/${encodeURIComponent(sessionId)}/reconcile`,
      body,
      { signal },
    );
  }

  /** GET /environments — only environments owned by the configured principal. */
  listEnvironments(signal?: AbortSignal): Promise<ManagedEnvironment[]> {
    return this.request<ManagedEnvironment[]>(
      "GET",
      "/environments",
      undefined,
      { signal },
    );
  }

  /** POST /environments */
  createEnvironment(
    request: CreateEnvironmentRequest | RuntimeProfile,
    signal?: AbortSignal,
  ): Promise<ManagedEnvironment> {
    const profile =
      "profile" in request ? request.profile : (request as RuntimeProfile);
    return this.request<ManagedEnvironment>(
      "POST",
      "/environments",
      { profile },
      { signal },
    );
  }

  /** GET /environments/:id */
  getEnvironment(
    environmentId: string,
    signal?: AbortSignal,
  ): Promise<ManagedEnvironment> {
    return this.request<ManagedEnvironment>(
      "GET",
      `/environments/${encodeURIComponent(environmentId)}`,
      undefined,
      { signal },
    );
  }

  /** POST /environments/:id/provision */
  provisionEnvironment(
    environmentId: string,
    signal?: AbortSignal,
  ): Promise<ManagedEnvironment> {
    return this.request<ManagedEnvironment>(
      "POST",
      `/environments/${encodeURIComponent(environmentId)}/provision`,
      undefined,
      { signal },
    );
  }

  /** POST /environments/:id/stop */
  stopEnvironment(
    environmentId: string,
    signal?: AbortSignal,
  ): Promise<ManagedEnvironment> {
    return this.request<ManagedEnvironment>(
      "POST",
      `/environments/${encodeURIComponent(environmentId)}/stop`,
      undefined,
      { signal },
    );
  }
}
