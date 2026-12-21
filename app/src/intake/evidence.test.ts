import { describe, expect, it, vi } from 'vitest';
import {
  fetchRuntimeEvidence,
  findLinkedTraceEvents,
  flattenTraceTree,
  loadRuntimeEvidence,
  triggerRuntimeEval,
  type RuntimeEvalRun,
  type RuntimeTraceResponse,
} from './evidence';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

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

const audit = [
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
];

describe('Protocol Inspector real runtime evidence adapter', () => {
  it('loads audit/trace/eval from service API and preserves linkage ids', async () => {
    const fetcher = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/audit')) return jsonResponse(audit);
      if (url.endsWith('/trace')) return jsonResponse(trace);
      if (url.endsWith('/eval')) return jsonResponse([evalRun]);
      return jsonResponse({ code: 'not_found', message: 'unknown' }, 404);
    }) as unknown as typeof fetch;

    const result = await loadRuntimeEvidence(
      'http://127.0.0.1:8787/',
      'real-session',
      fetcher,
    );
    expect(result.mode).toBe('live');
    if (result.mode !== 'live') return;
    expect(result.evidence.audit).toHaveLength(1);
    expect(result.evidence.audit[0].event_id).toBe('audit-1');
    expect(result.evidence.evalRuns[0].rows[0].turn_id).toBe('sub-1');
    expect(result.evidence.evalRuns[0].rows[0].runtime_event_ids).toEqual([
      'trace-eval-1',
    ]);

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
    expect(fetcher).toHaveBeenCalledTimes(3);
  });

  it('falls back to clearly-labelled demo mode when service API fails', async () => {
    const fetcher = vi.fn(async () =>
      jsonResponse({ code: 'internal_error', message: 'service down' }, 500),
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
  });

  it('does not call the network without base URL or session id', async () => {
    const fetcher = vi.fn() as unknown as typeof fetch;
    const noBase = await loadRuntimeEvidence('', 'real-session', fetcher);
    expect(noBase.mode).toBe('demo');
    const noSession = await loadRuntimeEvidence(
      'http://127.0.0.1:8787',
      '  ',
      fetcher,
    );
    expect(noSession.mode).toBe('demo');
    expect(fetcher).not.toHaveBeenCalled();
  });

  it('rejects malformed trace/eval payloads as errors so callers fall back to demo', async () => {
    const fetcher = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith('/audit')) return jsonResponse([]);
      if (url.endsWith('/trace')) return jsonResponse({ session_id: 'x' });
      return jsonResponse({ not: 'an array' });
    }) as unknown as typeof fetch;

    await expect(
      fetchRuntimeEvidence('http://127.0.0.1:8787', 'real-session', fetcher),
    ).rejects.toThrow();
  });

  it('triggers runtime eval through POST and returns the linked run', async () => {
    const fetcher = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      expect(init?.method).toBe('POST');
      expect(JSON.parse(String(init?.body))).toEqual({
        run_id: 'run-2',
        enable_rewrite: true,
      });
      return jsonResponse({ ...evalRun, run_id: 'run-2' });
    }) as unknown as typeof fetch;

    const run = await triggerRuntimeEval(
      'http://127.0.0.1:8787/',
      'real-session',
      'run-2',
      true,
      fetcher,
    );
    expect(run.run_id).toBe('run-2');
    expect(run.rows[0].runtime_event_ids).toEqual(['trace-eval-1']);
  });
});
