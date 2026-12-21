import { describe, expect, it, vi } from 'vitest';
import {
  cancelRuntimeInteraction,
  correlateTraceStep,
  evidenceModeLabel,
  fetchRuntimeEvidence,
  findLinkedTraceEvents,
  findTraceEventForAuditEvent,
  flattenTraceTree,
  loadRuntimeEvidence,
  parsePendingInteractions,
  respondRuntimeInteraction,
  triggerRuntimeEval,
  type RuntimeAuditEvent,
  type RuntimeEvalRun,
  type RuntimePrincipal,
  type RuntimeTraceEvent,
  type RuntimeTraceResponse,
} from './evidence';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const principal: RuntimePrincipal = {
  id: 'alice',
  kind: 'user',
  display_name: 'Alice',
};

const trace: RuntimeTraceResponse = {
  session_id: 'real-session',
  events: [
    {
      event_id: 'trace-model-1',
      session_id: 'real-session',
      submission_id: 'sub-1',
      kind: 'model',
      name: 'test-model',
      status: 'succeeded',
      ts_ms: 1_000,
      usage: { state: 'known', prompt_tokens: 3, completion_tokens: 4, total_tokens: 7 },
    },
    {
      event_id: 'trace-eval-1',
      session_id: 'real-session',
      submission_id: 'sub-1',
      parent_event_id: 'trace-model-1',
      kind: 'eval',
      name: 'pass-01',
      status: 'succeeded',
      ts_ms: 1_001,
      usage: { state: 'unknown' },
      attributes: { run_id: 'run-1', case_id: 'pass-01' },
    },
  ],
  tree: [
    {
      event: {
        event_id: 'trace-model-1',
        session_id: 'real-session',
        submission_id: 'sub-1',
        kind: 'model',
        name: 'test-model',
        status: 'succeeded',
        ts_ms: 1_000,
      },
      children: [
        {
          event: {
            event_id: 'trace-eval-1',
            session_id: 'real-session',
            submission_id: 'sub-1',
            parent_event_id: 'trace-model-1',
            kind: 'eval',
            name: 'pass-01',
            status: 'succeeded',
            ts_ms: 1_001,
          },
          children: [],
        },
      ],
    },
  ],
};

const evalRun: RuntimeEvalRun = {
  session_id: 'real-session',
  run_id: 'run-1',
  passed: 1,
  rows: [
    {
      case_id: 'pass-01',
      session_id: 'real-session',
      turn_id: 'sub-1',
      run_id: 'run-1',
      expected: 'pass',
      actual: 'pass',
      passed: true,
      assessment: { reason: 'ok' },
      runtime_event_ids: ['trace-eval-1'],
    },
  ],
};

const audit: RuntimeAuditEvent[] = [
  {
    event_id: 'audit-1',
    kind: 'policy_decision',
    seq: 1,
    ts_ms: 1_000,
    actor: { id: 'reviewer@nano-agent', kind: 'user' },
    session_id: 'real-session',
    submission_id: 'sub-1',
    decision: 'allow',
    decision_origin: 'policy',
  },
  {
    event_id: 'audit-tool-1',
    kind: 'execution_finished',
    seq: 2,
    ts_ms: 1_002,
    actor: { id: 'alice', kind: 'user' },
    session_id: 'real-session',
    submission_id: 'sub-1',
    execution_id: 'exec-1',
    tool_name: 'write_file',
    args_hash: 'args-hash',
    execution_state: 'committed',
    decision: 'committed',
    decision_origin: 'policy',
  },
];

const pendingApproval = {
  kind: 'tool_approval',
  interaction_id: 'approval-1',
  session_id: 'real-session',
  execution_id: 'exec-1',
  status: 'pending',
  nonce: 'nonce-1',
  args_hash: 'args-hash',
  expires_at_ms: 2_000_000,
  edit_rounds: 0,
  payload: {
    kind: 'tool_approval',
    approval_id: 'approval-1',
    execution_id: 'exec-1',
    session_id: 'real-session',
    submission_id: 'sub-1',
    attempt_id: 'att-1',
    call_id: 'call-1',
    tool_call_index: 0,
    tool_name: 'write_file',
    args_hash: 'args-hash',
    arguments_preview: { path: '/workspace/a.txt', content: 'hello' },
    effects: ['write_local'],
    reason: 'confirm write',
    risk: 'write_local',
    grant_scope_offer: { paths: ['/workspace'] },
    expires_at_ms: 2_000_000,
    nonce: 'nonce-1',
  },
  a2ui: [
    {
      version: '1.0',
      createSurface: {
        surfaceId: 'approval:approval-1',
        catalogId: 'https://nano-agent.dev/a2ui/catalogs/extended/v1',
        components: [],
        dataModel: {},
      },
    },
  ],
  display: {
    surface_id: 'approval:approval-1',
    kind: 'tool_approval',
    tool_name: 'write_file',
    arguments: { path: '/workspace/a.txt', content: 'hello' },
    diff: [
      { text: 'path: /workspace/a.txt', kind: 'unchanged' },
      { text: 'content: "hello"', kind: 'added' },
    ],
    risk: 'write_local',
    reason: 'confirm write',
    grant_scope: { paths: ['/workspace'] },
    source: {
      session_id: 'real-session',
      execution_id: 'exec-1',
      submission_id: 'sub-1',
      interaction_id: 'approval-1',
      approval_id: 'approval-1',
      tool_name: 'write_file',
      nonce: 'nonce-1',
      args_hash: 'args-hash',
    },
  },
};

const pendingQuestion = {
  kind: 'question',
  interaction_id: 'q-1',
  session_id: 'real-session',
  submission_id: 'sub-1',
  question: 'Which environment?',
  options: ['dev', 'prod'],
  allow_free_text: false,
  context: { source: 'runtime' },
  created_at_ms: 1_000,
  expires_at_ms: 2_000_000,
  status: 'pending',
  a2ui: [
    {
      version: '1.0',
      createSurface: {
        surfaceId: 'question:q-1',
        catalogId: 'https://nano-agent.dev/a2ui/catalogs/extended/v1',
        components: [],
        dataModel: {},
      },
    },
  ],
  display: {
    surface_id: 'question:q-1',
    kind: 'question',
    question: 'Which environment?',
    options: ['dev', 'prod'],
    allow_free_text: false,
    source: {
      session_id: 'real-session',
      submission_id: 'sub-1',
      question_id: 'q-1',
    },
  },
};

describe('Protocol Inspector real runtime evidence adapter', () => {
  it('loads audit/trace/eval/pending from service API, sends principal headers, and preserves linkage ids', async () => {
    const calls: Array<{ url: string; headers: Headers }> = [];
    const fetcher = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, headers: new Headers(init?.headers) });
      if (url.endsWith('/audit')) return jsonResponse(audit);
      if (url.endsWith('/trace')) return jsonResponse(trace);
      if (url.endsWith('/eval')) return jsonResponse([evalRun]);
      if (url.endsWith('/pending')) return jsonResponse([pendingApproval, pendingQuestion]);
      return jsonResponse({ code: 'TASK_NOT_FOUND', message: 'unknown' }, 404);
    }) as unknown as typeof fetch;

    const result = await loadRuntimeEvidence(
      'http://127.0.0.1:8787/',
      'real-session',
      fetcher,
      principal,
    );
    expect(result.mode).toBe('live');
    if (result.mode !== 'live') return;
    expect(result.evidence.audit).toHaveLength(2);
    expect(result.evidence.audit[0].event_id).toBe('audit-1');
    expect(result.evidence.evalRuns[0].rows[0].turn_id).toBe('sub-1');
    expect(result.evidence.evalRuns[0].rows[0].runtime_event_ids).toEqual([
      'trace-eval-1',
    ]);
    expect(result.evidence.pending).toHaveLength(2);
    expect(result.evidence.pending[0].kind).toBe('tool_approval');
    expect(result.evidence.pending[0].display?.diff).toEqual([
      { text: 'path: /workspace/a.txt', kind: 'unchanged' },
      { text: 'content: "hello"', kind: 'added' },
    ]);
    expect(result.evidence.pending[0].display?.grant_scope).toEqual({
      paths: ['/workspace'],
    });
    expect(result.evidence.pending[0].a2ui?.[0].version).toBe('1.0');
    expect(result.evidence.pending[1].kind).toBe('question');
    expect(result.evidence.pending[1].options).toEqual(['dev', 'prod']);

    const flat = flattenTraceTree(result.evidence.trace.tree);
    expect(flat.map((node) => [node.event.event_id, node.depth])).toEqual([
      ['trace-model-1', 0],
      ['trace-eval-1', 1],
    ]);
    const linked = findLinkedTraceEvents(
      result.evidence.evalRuns[0].rows[0],
      result.evidence.trace,
    );
    expect(linked).toHaveLength(1);
    expect(linked[0].event_id).toBe('trace-eval-1');
    expect(linked[0].attributes?.run_id).toBe('run-1');
    expect(fetcher).toHaveBeenCalledTimes(4);
    expect(calls).toHaveLength(4);
    expect(calls.every((call) => call.headers.get('x-nano-principal-id') === 'alice')).toBe(true);
    expect(calls.every((call) => call.headers.get('x-nano-principal-kind') === 'user')).toBe(true);
    expect(
      calls.every((call) => call.headers.get('x-nano-principal-display-name') === 'Alice'),
    ).toBe(true);
    expect(evidenceModeLabel(result)).toBe('LIVE runtime · session=real-session');
  });

  it('falls back to clearly-labelled demo mode when service API fails', async () => {
    const fetcher = vi.fn(async () =>
      jsonResponse({ code: 'INTERNAL', message: 'service down' }, 500),
    ) as unknown as typeof fetch;

    const result = await loadRuntimeEvidence(
      'http://127.0.0.1:8787',
      'real-session',
      fetcher,
    );
    expect(result.mode).toBe('demo');
    if (result.mode !== 'demo') return;
    expect(result.reason).toContain('读取真实 service API 失败');
    expect(result.reason).toContain('service down');
    expect('evidence' in result).toBe(false);
    expect(evidenceModeLabel(result)).toContain('DEMO');
    expect(evidenceModeLabel(result)).toContain('非真实 runtime');
  });

  it('does not call the network without base URL or session id', async () => {
    const fetcher = vi.fn() as unknown as typeof fetch;
    const noBase = await loadRuntimeEvidence('', 'real-session', fetcher);
    expect(noBase.mode).toBe('demo');
    if (noBase.mode === 'demo') {
      expect(noBase.reason).toContain('未配置 service API 地址');
    }
    const noSession = await loadRuntimeEvidence(
      'http://127.0.0.1:8787',
      '  ',
      fetcher,
    );
    expect(noSession.mode).toBe('demo');
    if (noSession.mode === 'demo') {
      expect(noSession.reason).toContain('未提供真实 runtime session ID');
    }
    expect(fetcher).not.toHaveBeenCalled();
  });

  it('rejects malformed trace/eval/pending payloads so callers fall back to demo', async () => {
    const fetcher = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/audit')) return jsonResponse([]);
      if (url.endsWith('/trace')) return jsonResponse({ session_id: 'x' });
      if (url.endsWith('/pending')) return jsonResponse([]);
      return jsonResponse({ not: 'an array' });
    }) as unknown as typeof fetch;

    await expect(
      fetchRuntimeEvidence('http://127.0.0.1:8787', 'real-session', fetcher),
    ).rejects.toThrow();

    const malformedPending = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/audit')) return jsonResponse([]);
      if (url.endsWith('/trace')) return jsonResponse(trace);
      if (url.endsWith('/eval')) return jsonResponse([]);
      return jsonResponse([{ kind: 'question', interaction_id: 'q1', session_id: 's1' }]);
    }) as unknown as typeof fetch;
    const fallback = await loadRuntimeEvidence(
      'http://127.0.0.1:8787',
      'real-session',
      malformedPending,
    );
    expect(fallback.mode).toBe('demo');
    if (fallback.mode === 'demo') {
      expect(fallback.reason).toContain('question');
    }
  });

  it('parses pending interactions strictly', () => {
    const parsed = parsePendingInteractions([pendingApproval, pendingQuestion]);
    expect(parsed[0].kind).toBe('tool_approval');
    expect(parsed[1].kind).toBe('question');
    expect(() =>
      parsePendingInteractions([{ ...pendingApproval, display: { surface_id: '' } }]),
    ).toThrow();
    expect(() =>
      parsePendingInteractions([{ kind: 'unknown', interaction_id: 'x', session_id: 's' }]),
    ).toThrow();
  });

  it('triggers runtime eval through POST with principal headers and returns the linked run', async () => {
    let captured: { method?: string; body?: unknown; headers?: Headers } = {};
    const fetcher = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      captured = {
        method: init?.method,
        body: JSON.parse(String(init?.body)),
        headers: new Headers(init?.headers),
      };
      return jsonResponse({ ...evalRun, run_id: 'run-2' });
    }) as unknown as typeof fetch;

    const run = await triggerRuntimeEval(
      'http://127.0.0.1:8787/',
      'real-session',
      'run-2',
      true,
      fetcher,
      principal,
    );
    expect(run.run_id).toBe('run-2');
    expect(run.rows[0].runtime_event_ids).toEqual(['trace-eval-1']);
    expect(captured.method).toBe('POST');
    expect(captured.body).toEqual({
      run_id: 'run-2',
      enable_rewrite: true,
    });
    expect(captured.headers?.get('x-nano-principal-id')).toBe('alice');
  });

  it('submits approval/question responses and cancels pending interactions', async () => {
    const requests: Array<{ url: string; method?: string; body?: unknown; headers: Headers }> = [];
    const fetcher = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      requests.push({
        url,
        method: init?.method,
        body: JSON.parse(String(init?.body)),
        headers: new Headers(init?.headers),
      });
      if (url.endsWith('/respond')) {
        if ((JSON.parse(String(init?.body)) as { answer?: string }).answer !== undefined) {
          return jsonResponse({
            session_id: 'real-session',
            interaction_id: 'q-1',
            kind: 'question',
            question: { status: 'answered', answer: 'prod' },
          });
        }
        return jsonResponse({
          session_id: 'real-session',
          interaction_id: 'approval-1',
          kind: 'tool_approval',
          state: {},
          usage: {},
        });
      }
      if (url.endsWith('/cancel')) {
        return jsonResponse({
          session_id: 'real-session',
          interaction_id: 'q-1',
          cancelled: true,
        });
      }
      return jsonResponse({ code: 'TASK_NOT_FOUND', message: 'unknown' }, 404);
    }) as unknown as typeof fetch;

    const approval = await respondRuntimeInteraction(
      'http://127.0.0.1:8787',
      'real-session',
      {
        kind: 'tool_approval',
        interaction_id: 'approval-1',
        nonce: 'nonce-1',
        args_hash: 'args-hash',
        action: 'approve',
        grant_scope: { paths: ['/workspace'] },
      },
      fetcher,
      principal,
    );
    expect(approval.kind).toBe('tool_approval');

    const question = await respondRuntimeInteraction(
      'http://127.0.0.1:8787',
      'real-session',
      { kind: 'question', interaction_id: 'q-1', answer: 'prod' },
      fetcher,
      principal,
    );
    expect(question.kind).toBe('question');

    const cancelled = await cancelRuntimeInteraction(
      'http://127.0.0.1:8787',
      'real-session',
      'q-1',
      fetcher,
      principal,
    );
    expect(cancelled.cancelled).toBe(true);

    expect(requests.map((request) => [request.method, new URL(request.url).pathname])).toEqual([
      ['POST', '/sessions/real-session/respond'],
      ['POST', '/sessions/real-session/respond'],
      ['POST', '/sessions/real-session/cancel'],
    ]);
    expect(requests[0].body).toEqual({
      interaction_id: 'approval-1',
      nonce: 'nonce-1',
      args_hash: 'args-hash',
      action: 'approve',
      grant_scope: { paths: ['/workspace'] },
    });
    expect(requests[1].body).toEqual({ interaction_id: 'q-1', answer: 'prod' });
    expect(requests[2].body).toEqual({ interaction_id: 'q-1' });
    expect(requests.every((request) => request.headers.get('x-nano-principal-id') === 'alice')).toBe(
      true,
    );
  });

  it('correlates a trace step with journal/audit and eval rows', () => {
    const toolEvent: RuntimeTraceEvent = {
      event_id: 'trace-tool-1',
      session_id: 'real-session',
      submission_id: 'sub-1',
      execution_id: 'exec-1',
      kind: 'tool',
      name: 'write_file',
      status: 'succeeded',
      ts_ms: 1_002,
      attributes: { args_hash: 'args-hash' },
    };
    const traceWithTool: RuntimeTraceResponse = {
      ...trace,
      events: [...trace.events, toolEvent],
    };
    const evidence = {
      audit,
      trace: traceWithTool,
      evalRuns: [evalRun],
      pending: [],
    };
    const toolCorrelation = correlateTraceStep(toolEvent, evidence);
    expect(toolCorrelation.auditEvents.map((event) => event.event_id)).toEqual([
      'audit-tool-1',
    ]);
    expect(toolCorrelation.evalRows).toHaveLength(0);
    expect(toolCorrelation.journal.executionId).toBe('exec-1');
    expect(toolCorrelation.journal.submissionId).toBe('sub-1');
    expect(toolCorrelation.journal.states).toEqual(['committed']);
    expect(toolCorrelation.journal.errorCodes).toEqual([]);

    const modelCorrelation = correlateTraceStep(trace.events[0], evidence);
    expect(modelCorrelation.auditEvents.map((event) => event.event_id)).toContain('audit-1');

    const evalCorrelation = correlateTraceStep(trace.events[1], evidence);
    expect(evalCorrelation.evalRows.map((row) => row.case_id)).toEqual(['pass-01']);
    expect(evalCorrelation.traceEvents.map((event) => event.event_id)).toContain(
      'trace-model-1',
    );

    expect(findTraceEventForAuditEvent(audit[1], traceWithTool)?.event_id).toBe(
      'trace-tool-1',
    );
    expect(findTraceEventForAuditEvent(audit[0], traceWithTool)?.event_id).toBe(
      'trace-model-1',
    );
  });
});
