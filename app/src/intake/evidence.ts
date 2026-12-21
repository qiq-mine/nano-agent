import type { AgentMessage } from '../a2ui/types';

export interface RuntimePrincipal {
  id: string;
  kind?: string;
  display_name?: string | null;
}

export interface RuntimeApprovalRequest {
  kind: string;
  approval_id: string;
  execution_id: string;
  session_id: string;
  submission_id: string;
  attempt_id: string;
  call_id: string;
  tool_call_index: number;
  tool_name: string;
  args_hash: string;
  arguments_preview: unknown;
  effects: string[];
  reason: string;
  risk: string;
  grant_scope_offer?: unknown;
  expires_at_ms: number;
  nonce: string;
  [key: string]: unknown;
}

export interface RuntimePendingDisplay {
  surface_id: string;
  kind: 'tool_approval' | 'question';
  tool_name?: string;
  arguments?: unknown;
  diff?: Array<{ text: string; kind: string }>;
  risk?: string;
  reason?: string;
  grant_scope?: unknown;
  question?: string;
  options?: string[];
  allow_free_text?: boolean;
  expected_actions?: Array<{ name: string; sourceComponentId: string }>;
  source?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface RuntimePendingApproval {
  kind: 'tool_approval';
  interaction_id: string;
  session_id: string;
  execution_id: string;
  status: string;
  payload: RuntimeApprovalRequest;
  expires_at_ms: number;
  nonce: string;
  args_hash: string;
  edit_rounds?: number;
  consumed_response?: unknown;
  a2ui?: AgentMessage[];
  display?: RuntimePendingDisplay;
  [key: string]: unknown;
}

export interface RuntimePendingQuestion {
  kind: 'question';
  interaction_id: string;
  session_id: string;
  submission_id: string;
  question: string;
  options: string[];
  allow_free_text: boolean;
  context?: unknown;
  created_at_ms: number;
  expires_at_ms: number;
  status: string;
  answer?: string | null;
  answered_by?: RuntimePrincipal | null;
  answered_at_ms?: number | null;
  a2ui?: AgentMessage[];
  display?: RuntimePendingDisplay;
  [key: string]: unknown;
}

export type RuntimePendingInteraction =
  | RuntimePendingApproval
  | RuntimePendingQuestion;

export interface RuntimeApprovalResponseRequest {
  kind?: 'tool_approval';
  interaction_id: string;
  nonce: string;
  args_hash: string;
  action: 'approve' | 'reject' | 'edit' | 'allow_session';
  arguments?: unknown;
  grant_scope?: unknown;
  grant_ttl_ms?: number;
  reason?: string;
}

export interface RuntimeQuestionResponseRequest {
  kind?: 'question';
  interaction_id?: string;
  question_id?: string;
  answer: string;
}

export type RuntimeInteractionRequest =
  | RuntimeApprovalResponseRequest
  | RuntimeQuestionResponseRequest;

export interface RuntimeRespondApprovalResult {
  session_id: string;
  interaction_id: string;
  kind: 'tool_approval';
  state?: unknown;
  usage?: unknown;
}

export interface RuntimeRespondQuestionResult {
  session_id: string;
  interaction_id: string;
  kind: 'question';
  question?: RuntimePendingQuestion;
}

export type RuntimeRespondResult =
  | RuntimeRespondApprovalResult
  | RuntimeRespondQuestionResult;

export interface RuntimeCancelResponse {
  session_id: string;
  interaction_id: string;
  cancelled: boolean;
}

export interface RuntimeAuditEvent {
  event_id: string;
  kind: string;
  seq?: number;
  ts_ms: number;
  actor?: { id?: string; kind?: string; display_name?: string };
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

export interface RuntimeTraceUsage {
  state: 'unknown' | 'known';
  prompt_tokens?: number;
  completion_tokens?: number;
  total_tokens?: number;
}

export interface RuntimeTraceEvent {
  event_id: string;
  session_id: string;
  submission_id?: string;
  attempt_id?: string;
  execution_id?: string;
  parent_event_id?: string;
  kind: 'model' | 'tool' | 'subagent' | 'eval' | string;
  name: string;
  status: string;
  ts_ms: number;
  duration_ms?: number;
  retry_count?: number;
  usage?: RuntimeTraceUsage;
  diagnostics?: Record<string, unknown>;
  attributes?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface RuntimeTraceNode {
  event: RuntimeTraceEvent;
  children: RuntimeTraceNode[];
}

export interface RuntimeTraceResponse {
  session_id: string;
  events: RuntimeTraceEvent[];
  tree: RuntimeTraceNode[];
}

export interface RuntimeEvalRow {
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

export interface RuntimeEvalRun {
  session_id: string;
  run_id: string;
  rows: RuntimeEvalRow[];
  passed: number;
}

export interface RuntimeEvidence {
  audit: RuntimeAuditEvent[];
  trace: RuntimeTraceResponse;
  evalRuns: RuntimeEvalRun[];
  pending: RuntimePendingInteraction[];
}

export type EvidenceLoadResult =
  | {
      mode: 'live';
      baseUrl: string;
      sessionId: string;
      evidence: RuntimeEvidence;
    }
  | {
      mode: 'demo';
      baseUrl: string;
      sessionId: string;
      reason: string;
    };

export interface FlatTraceNode {
  event: RuntimeTraceEvent;
  depth: number;
}

export interface TraceStepCorrelation {
  event: RuntimeTraceEvent;
  auditEvents: RuntimeAuditEvent[];
  evalRows: RuntimeEvalRow[];
  traceEvents: RuntimeTraceEvent[];
  journal: {
    executionId?: string;
    submissionId?: string;
    argsHash?: string;
    states: string[];
    errorCodes: string[];
  };
}

export function defaultServiceBaseUrl(): string {
  const value = import.meta.env.VITE_NANO_SERVICE_URL;
  return typeof value === 'string' ? value.trim() : '';
}

export function defaultRuntimeSessionId(): string {
  const value = import.meta.env.VITE_NANO_SESSION_ID;
  return typeof value === 'string' ? value.trim() : '';
}

export function defaultRuntimePrincipalId(): string {
  const value = import.meta.env.VITE_NANO_PRINCIPAL_ID;
  return typeof value === 'string' && value.trim() ? value.trim() : 'alice';
}

export function evidenceModeLabel(result: EvidenceLoadResult): string {
  if (result.mode === 'live') {
    return `LIVE runtime · session=${result.sessionId}`;
  }
  const session = result.sessionId ? ` · session=${result.sessionId}` : '';
  return `DEMO 本地模拟（非真实 runtime 数据）${session}`;
}

export function principalHeaders(principal: RuntimePrincipal): Record<string, string> {
  const id = principal.id.trim();
  if (!id) {
    throw new Error('未提供 runtime principal id');
  }
  const headers: Record<string, string> = { 'x-nano-principal-id': id };
  const kind = principal.kind?.trim();
  if (kind) {
    headers['x-nano-principal-kind'] = kind;
  }
  const displayName = principal.display_name?.trim();
  if (displayName) {
    headers['x-nano-principal-display-name'] = displayName;
  }
  return headers;
}

function normalizedBase(baseUrl: string): string {
  return baseUrl.trim().replace(/\/+$/, '');
}

async function fetchJson(
  url: string,
  init: RequestInit | undefined,
  fetcher: typeof fetch,
  principal?: RuntimePrincipal,
): Promise<unknown> {
  const headers = new Headers(init?.headers);
  if (principal) {
    for (const [name, value] of Object.entries(principalHeaders(principal))) {
      headers.set(name, value);
    }
  }
  const response = await fetcher(url, { ...init, headers });
  if (!response.ok) {
    let code = '';
    let message = `HTTP ${response.status}`;
    try {
      const body = (await response.json()) as { message?: unknown; code?: unknown };
      if (typeof body.code === 'string' && body.code.trim()) {
        code = body.code.trim();
      }
      if (typeof body.message === 'string' && body.message.trim()) {
        message = `${message}${code ? ` ${code}` : ''}: ${body.message}`;
      } else if (code) {
        message = `${message} ${code}`;
      }
    } catch {
      // Keep the HTTP status as the diagnostic.
    }
    throw new Error(message);
  }
  return response.json();
}

function asArray(value: unknown, label: string): unknown[] {
  if (!Array.isArray(value)) {
    throw new Error(`${label} 响应不是数组`);
  }
  return value;
}

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${label} 响应不是对象`);
  }
  return value as Record<string, unknown>;
}

function parsePendingA2ui(value: unknown, label: string): AgentMessage[] | undefined {
  if (value === undefined) return undefined;
  const messages = asArray(value, label).map((item, index) => {
    const record = asRecord(item, `${label}[${index}]`);
    if (record.version !== '1.0') {
      throw new Error(`${label}[${index}].version 必须为 1.0`);
    }
    if (
      !('createSurface' in record) &&
      !('updateComponents' in record) &&
      !('updateDataModel' in record) &&
      !('deleteSurface' in record)
    ) {
      throw new Error(`${label}[${index}] 不是合法 A2UI 消息`);
    }
    return record as unknown as AgentMessage;
  });
  return messages;
}

function parsePendingDisplay(value: unknown, label: string): RuntimePendingDisplay | undefined {
  if (value === undefined) return undefined;
  const record = asRecord(value, label);
  if (typeof record.surface_id !== 'string' || record.surface_id.trim() === '') {
    throw new Error(`${label}.surface_id 缺失`);
  }
  if (record.kind !== 'tool_approval' && record.kind !== 'question') {
    throw new Error(`${label}.kind 不是 tool_approval/question`);
  }
  return record as unknown as RuntimePendingDisplay;
}

function parseApprovalRequest(value: unknown, label: string): RuntimeApprovalRequest {
  const payload = asRecord(value, label);
  if (
    typeof payload.tool_name !== 'string' ||
    typeof payload.reason !== 'string' ||
    typeof payload.risk !== 'string' ||
    !Array.isArray(payload.effects)
  ) {
    throw new Error(`${label} 缺少 tool_name/reason/risk/effects`);
  }
  return {
    ...payload,
    kind: typeof payload.kind === 'string' ? payload.kind : 'tool_approval',
    approval_id: String(payload.approval_id ?? ''),
    execution_id: String(payload.execution_id ?? ''),
    session_id: String(payload.session_id ?? ''),
    submission_id: String(payload.submission_id ?? ''),
    attempt_id: String(payload.attempt_id ?? ''),
    call_id: String(payload.call_id ?? ''),
    tool_call_index: Number(payload.tool_call_index ?? 0),
    tool_name: payload.tool_name,
    args_hash: String(payload.args_hash ?? ''),
    arguments_preview: payload.arguments_preview ?? {},
    effects: payload.effects.map(String),
    reason: payload.reason,
    risk: payload.risk,
    expires_at_ms: Number(payload.expires_at_ms ?? 0),
    nonce: String(payload.nonce ?? ''),
  } as RuntimeApprovalRequest;
}

export function parsePendingInteractions(value: unknown): RuntimePendingInteraction[] {
  return asArray(value, 'pending').map((item, index) => {
    const record = asRecord(item, `pending[${index}]`);
    const kind = record.kind;
    if (typeof record.interaction_id !== 'string' || typeof record.session_id !== 'string') {
      throw new Error(`pending[${index}] 缺少 interaction_id/session_id`);
    }
    const a2ui = parsePendingA2ui(record.a2ui, `pending[${index}].a2ui`);
    const display = parsePendingDisplay(record.display, `pending[${index}].display`);
    if (kind === 'tool_approval') {
      if (
        typeof record.nonce !== 'string' ||
        typeof record.args_hash !== 'string' ||
        typeof record.expires_at_ms !== 'number'
      ) {
        throw new Error(`pending[${index}] tool_approval 缺少 nonce/args_hash/expires_at_ms`);
      }
      return {
        ...record,
        kind,
        interaction_id: record.interaction_id,
        session_id: record.session_id,
        execution_id: String(record.execution_id ?? ''),
        status: String(record.status ?? 'pending'),
        payload: parseApprovalRequest(record.payload, `pending[${index}].payload`),
        expires_at_ms: record.expires_at_ms,
        nonce: record.nonce,
        args_hash: record.args_hash,
        ...(a2ui ? { a2ui } : {}),
        ...(display ? { display } : {}),
      } as RuntimePendingApproval;
    }
    if (kind === 'question') {
      if (typeof record.question !== 'string') {
        throw new Error(`pending[${index}] question 缺少 question`);
      }
      const options = Array.isArray(record.options) ? record.options.map(String) : [];
      return {
        ...record,
        kind,
        interaction_id: record.interaction_id,
        session_id: record.session_id,
        submission_id: String(record.submission_id ?? ''),
        question: record.question,
        options,
        allow_free_text: Boolean(record.allow_free_text ?? true),
        created_at_ms: Number(record.created_at_ms ?? 0),
        expires_at_ms: Number(record.expires_at_ms ?? 0),
        status: String(record.status ?? 'pending'),
        ...(a2ui ? { a2ui } : {}),
        ...(display ? { display } : {}),
      } as RuntimePendingQuestion;
    }
    throw new Error(`pending[${index}] 不支持的 interaction kind: ${String(kind)}`);
  });
}

export function parseTraceResponse(value: unknown): RuntimeTraceResponse {
  const record = asRecord(value, 'trace');
  const events = asArray(record.events, 'trace.events') as RuntimeTraceEvent[];
  const tree = asArray(record.tree, 'trace.tree') as RuntimeTraceNode[];
  if (typeof record.session_id !== 'string') {
    throw new Error('trace.session_id 缺失');
  }
  return { session_id: record.session_id, events, tree };
}

export function parseEvalRuns(value: unknown): RuntimeEvalRun[] {
  return asArray(value, 'eval').map((item, index) => {
    const run = asRecord(item, `eval[${index}]`);
    const rows = asArray(run.rows, `eval[${index}].rows`) as RuntimeEvalRow[];
    if (
      typeof run.session_id !== 'string' ||
      typeof run.run_id !== 'string' ||
      typeof run.passed !== 'number'
    ) {
      throw new Error(`eval[${index}] 缺少 session_id/run_id/passed`);
    }
    return {
      session_id: run.session_id,
      run_id: run.run_id,
      rows: rows.map((row, rowIndex) => {
        const entry = asRecord(row, `eval[${index}].rows[${rowIndex}]`);
        return {
          ...entry,
          case_id: String(entry.case_id ?? ''),
          session_id: String(entry.session_id ?? ''),
          turn_id: String(entry.turn_id ?? ''),
          run_id: String(entry.run_id ?? run.run_id),
          expected: String(entry.expected ?? ''),
          actual: String(entry.actual ?? ''),
          passed: Boolean(entry.passed),
          assessment:
            typeof entry.assessment === 'object' && entry.assessment !== null
              ? (entry.assessment as Record<string, unknown>)
              : {},
          runtime_event_ids: Array.isArray(entry.runtime_event_ids)
            ? entry.runtime_event_ids.map(String)
            : [],
        };
      }),
      passed: run.passed,
    };
  });
}

function sessionBase(baseUrl: string, sessionId: string): { base: string; encoded: string } {
  const base = normalizedBase(baseUrl);
  if (!base) {
    throw new Error('未配置 service API 地址');
  }
  const encoded = encodeURIComponent(sessionId.trim());
  if (!encoded) {
    throw new Error('未提供 runtime session ID');
  }
  return { base, encoded };
}

export async function fetchRuntimeEvidence(
  baseUrl: string,
  sessionId: string,
  fetcher: typeof fetch = fetch,
  principal: RuntimePrincipal = { id: defaultRuntimePrincipalId(), kind: 'user' },
): Promise<RuntimeEvidence> {
  const { base, encoded } = sessionBase(baseUrl, sessionId);
  const [auditRaw, traceRaw, evalRaw, pendingRaw] = await Promise.all([
    fetchJson(`${base}/sessions/${encoded}/audit`, undefined, fetcher, principal),
    fetchJson(`${base}/sessions/${encoded}/trace`, undefined, fetcher, principal),
    fetchJson(`${base}/sessions/${encoded}/eval`, undefined, fetcher, principal),
    fetchJson(`${base}/sessions/${encoded}/pending`, undefined, fetcher, principal),
  ]);
  const audit = asArray(auditRaw, 'audit') as RuntimeAuditEvent[];
  return {
    audit,
    trace: parseTraceResponse(traceRaw),
    evalRuns: parseEvalRuns(evalRaw),
    pending: parsePendingInteractions(pendingRaw),
  };
}

export async function loadRuntimeEvidence(
  baseUrl: string,
  sessionId: string,
  fetcher: typeof fetch = fetch,
  principal: RuntimePrincipal = { id: defaultRuntimePrincipalId(), kind: 'user' },
): Promise<EvidenceLoadResult> {
  const base = normalizedBase(baseUrl);
  const trimmedSession = sessionId.trim();
  if (!base) {
    return {
      mode: 'demo',
      baseUrl: base,
      sessionId: trimmedSession,
      reason: '未配置 service API 地址（VITE_NANO_SERVICE_URL 或手动输入）',
    };
  }
  if (!trimmedSession) {
    return {
      mode: 'demo',
      baseUrl: base,
      sessionId: '',
      reason: '未提供真实 runtime session ID',
    };
  }
  try {
    const evidence = await fetchRuntimeEvidence(base, trimmedSession, fetcher, principal);
    return { mode: 'live', baseUrl: base, sessionId: trimmedSession, evidence };
  } catch (error) {
    return {
      mode: 'demo',
      baseUrl: base,
      sessionId: trimmedSession,
      reason: `读取真实 service API 失败：${error instanceof Error ? error.message : String(error)}`,
    };
  }
}

export async function triggerRuntimeEval(
  baseUrl: string,
  sessionId: string,
  runId: string,
  enableRewrite: boolean,
  fetcher: typeof fetch = fetch,
  principal: RuntimePrincipal = { id: defaultRuntimePrincipalId(), kind: 'user' },
): Promise<RuntimeEvalRun> {
  const { base, encoded } = sessionBase(baseUrl, sessionId);
  if (!runId.trim()) {
    throw new Error('run_id 不能为空');
  }
  const raw = await fetchJson(
    `${base}/sessions/${encoded}/eval`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ run_id: runId.trim(), enable_rewrite: enableRewrite }),
    },
    fetcher,
    principal,
  );
  const record = asRecord(raw, 'eval trigger');
  const parsed = parseEvalRuns([record]);
  return parsed[0];
}

export async function respondRuntimeInteraction(
  baseUrl: string,
  sessionId: string,
  request: RuntimeInteractionRequest,
  fetcher: typeof fetch = fetch,
  principal: RuntimePrincipal = { id: defaultRuntimePrincipalId(), kind: 'user' },
): Promise<RuntimeRespondResult> {
  const { base, encoded } = sessionBase(baseUrl, sessionId);
  let body: Record<string, unknown>;
  if ('answer' in request) {
    const interactionId = request.interaction_id ?? request.question_id;
    if (!interactionId) {
      throw new Error('question 响应缺少 interaction_id');
    }
    body = { interaction_id: interactionId, answer: request.answer };
  } else {
    body = {
      interaction_id: request.interaction_id,
      nonce: request.nonce,
      args_hash: request.args_hash,
      action: request.action,
    };
    if (request.arguments !== undefined) body.arguments = request.arguments;
    if (request.grant_scope !== undefined) body.grant_scope = request.grant_scope;
    if (request.grant_ttl_ms !== undefined) body.grant_ttl_ms = request.grant_ttl_ms;
    if (request.reason !== undefined) body.reason = request.reason;
  }
  const raw = await fetchJson(
    `${base}/sessions/${encoded}/respond`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    },
    fetcher,
    principal,
  );
  const record = asRecord(raw, 'respond');
  if (
    typeof record.session_id !== 'string' ||
    typeof record.interaction_id !== 'string' ||
    typeof record.kind !== 'string'
  ) {
    throw new Error('respond 响应缺少 session_id/interaction_id/kind');
  }
  return record as unknown as RuntimeRespondResult;
}

export async function cancelRuntimeInteraction(
  baseUrl: string,
  sessionId: string,
  interactionId: string,
  fetcher: typeof fetch = fetch,
  principal: RuntimePrincipal = { id: defaultRuntimePrincipalId(), kind: 'user' },
): Promise<RuntimeCancelResponse> {
  const { base, encoded } = sessionBase(baseUrl, sessionId);
  if (!interactionId.trim()) {
    throw new Error('interaction_id 不能为空');
  }
  const raw = await fetchJson(
    `${base}/sessions/${encoded}/cancel`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ interaction_id: interactionId.trim() }),
    },
    fetcher,
    principal,
  );
  const record = asRecord(raw, 'cancel');
  if (typeof record.cancelled !== 'boolean') {
    throw new Error('cancel 响应缺少 cancelled');
  }
  return {
    session_id: String(record.session_id ?? sessionId),
    interaction_id: String(record.interaction_id ?? interactionId),
    cancelled: record.cancelled,
  };
}

export function flattenTraceTree(tree: RuntimeTraceNode[]): FlatTraceNode[] {
  const rows: FlatTraceNode[] = [];
  const walk = (nodes: RuntimeTraceNode[], depth: number) => {
    for (const node of nodes) {
      rows.push({ event: node.event, depth });
      walk(node.children ?? [], depth + 1);
    }
  };
  walk(tree, 0);
  return rows;
}

export function findLinkedTraceEvents(
  row: RuntimeEvalRow,
  trace: RuntimeTraceResponse,
): RuntimeTraceEvent[] {
  const ids = new Set(row.runtime_event_ids);
  return trace.events.filter((event) => ids.has(event.event_id));
}

export function findTraceEventForAuditEvent(
  audit: RuntimeAuditEvent,
  trace: RuntimeTraceResponse,
): RuntimeTraceEvent | null {
  if (audit.execution_id) {
    const byExecution = trace.events.find(
      (event) => event.execution_id === audit.execution_id,
    );
    if (byExecution) return byExecution;
  }
  if (audit.args_hash) {
    const byArgsHash = trace.events.find(
      (event) =>
        typeof event.attributes?.args_hash === 'string' &&
        event.attributes.args_hash === audit.args_hash,
    );
    if (byArgsHash) return byArgsHash;
  }
  if (audit.submission_id) {
    const bySubmission = trace.events.find(
      (event) => event.submission_id === audit.submission_id,
    );
    if (bySubmission) return bySubmission;
  }
  return null;
}

export function correlateTraceStep(
  event: RuntimeTraceEvent,
  evidence: RuntimeEvidence,
): TraceStepCorrelation {
  const argsHash =
    typeof event.attributes?.args_hash === 'string'
      ? event.attributes.args_hash
      : undefined;
  const auditEvents = evidence.audit.filter((audit) => {
    if (event.execution_id && audit.execution_id === event.execution_id) {
      return true;
    }
    if (argsHash && audit.args_hash === argsHash) {
      return true;
    }
    if (
      event.kind === 'model' &&
      event.submission_id &&
      audit.submission_id === event.submission_id &&
      !audit.execution_id
    ) {
      return true;
    }
    return false;
  });
  const runId =
    typeof event.attributes?.run_id === 'string'
      ? event.attributes.run_id
      : undefined;
  const evalRows = evidence.evalRuns
    .flatMap((run) => run.rows)
    .filter(
      (row) =>
        row.runtime_event_ids.includes(event.event_id) ||
        (event.kind === 'eval' &&
          row.case_id === event.name &&
          (!runId || row.run_id === runId)),
    );
  const traceEvents = evidence.trace.events.filter(
    (other) =>
      other.event_id === event.event_id ||
      (event.execution_id !== undefined && other.execution_id === event.execution_id) ||
      other.parent_event_id === event.event_id ||
      (event.parent_event_id !== undefined && other.event_id === event.parent_event_id),
  );
  const states = Array.from(
    new Set(
      auditEvents
        .map((audit) => audit.execution_state)
        .filter((state): state is string => typeof state === 'string' && state.length > 0),
    ),
  );
  const errorCodes = Array.from(
    new Set(
      auditEvents
        .map((audit) => audit.error_code)
        .filter((code): code is string => typeof code === 'string' && code.length > 0),
    ),
  );
  return {
    event,
    auditEvents,
    evalRows,
    traceEvents,
    journal: {
      ...(event.execution_id ? { executionId: event.execution_id } : {}),
      ...(event.submission_id ? { submissionId: event.submission_id } : {}),
      ...(argsHash ? { argsHash } : {}),
      states,
      errorCodes,
    },
  };
}
