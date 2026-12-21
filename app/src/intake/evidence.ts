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

export function defaultServiceBaseUrl(): string {
  const value = import.meta.env.VITE_NANO_SERVICE_URL;
  return typeof value === 'string' ? value.trim() : '';
}

export function defaultRuntimeSessionId(): string {
  const value = import.meta.env.VITE_NANO_SESSION_ID;
  return typeof value === 'string' ? value.trim() : '';
}

function normalizedBase(baseUrl: string): string {
  return baseUrl.trim().replace(/\/+$/, '');
}

async function fetchJson(url: string, init: RequestInit | undefined, fetcher: typeof fetch): Promise<unknown> {
  const response = await fetcher(url, init);
  if (!response.ok) {
    let message = `HTTP ${response.status}`;
    try {
      const body = (await response.json()) as { message?: unknown; code?: unknown };
      if (typeof body.message === 'string' && body.message.trim()) {
        message = `${message}: ${body.message}`;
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

export async function fetchRuntimeEvidence(
  baseUrl: string,
  sessionId: string,
  fetcher: typeof fetch = fetch,
): Promise<RuntimeEvidence> {
  const base = normalizedBase(baseUrl);
  if (!base) {
    throw new Error('未配置 service API 地址');
  }
  const encoded = encodeURIComponent(sessionId.trim());
  if (!encoded) {
    throw new Error('未提供 runtime session ID');
  }
  const [auditRaw, traceRaw, evalRaw] = await Promise.all([
    fetchJson(`${base}/sessions/${encoded}/audit`, undefined, fetcher),
    fetchJson(`${base}/sessions/${encoded}/trace`, undefined, fetcher),
    fetchJson(`${base}/sessions/${encoded}/eval`, undefined, fetcher),
  ]);
  const audit = asArray(auditRaw, 'audit') as RuntimeAuditEvent[];
  return {
    audit,
    trace: parseTraceResponse(traceRaw),
    evalRuns: parseEvalRuns(evalRaw),
  };
}

export async function loadRuntimeEvidence(
  baseUrl: string,
  sessionId: string,
  fetcher: typeof fetch = fetch,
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
    const evidence = await fetchRuntimeEvidence(base, trimmedSession, fetcher);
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
): Promise<RuntimeEvalRun> {
  const base = normalizedBase(baseUrl);
  if (!base) {
    throw new Error('未配置 service API 地址');
  }
  const encoded = encodeURIComponent(sessionId.trim());
  if (!encoded) {
    throw new Error('未提供 runtime session ID');
  }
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
  );
  const record = asRecord(raw, 'eval trigger');
  const parsed = parseEvalRuns([record]);
  return parsed[0];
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
