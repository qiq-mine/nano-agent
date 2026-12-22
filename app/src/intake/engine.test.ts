import { describe, expect, it, vi } from 'vitest';
import {
  isValidDate,
  isValidDateTime,
  isValidTime,
  validateActionForInterrupt,
  validateComponentsWhitelist,
  type Action,
} from '../a2ui/types';
import { EVAL_CASES } from './cases';
import {
  analyzeWithLiveLlm,
  analyzeWithRules,
  analyzeWithStub,
  applyA2uiAction,
  normalizeLlmElements,
  normalizeLlmRisk,
  runBenchmarkSuite,
  startIntakeSession,
  type LiveLlmConfig,
} from './engine';

describe('A2UI v1.0 date/time & whitelist validation', () => {
  it('enforces strict RFC 3339 date-time and rejects fractional seconds without seconds', () => {
    expect(isValidDate('2024-02-29')).toBe(true);
    expect(isValidDate('2025-02-29')).toBe(false);
    expect(isValidTime('12:30')).toBe(true);
    expect(isValidTime('12:30.5')).toBe(false);
    expect(isValidDateTime('2026-12-19T12:30:00Z')).toBe(true);
    expect(isValidDateTime('2026-12-19T12:30.5Z')).toBe(false);
  });

  it('rejects components outside the A2UI whitelist', () => {
    expect(
      validateComponentsWhitelist([
        { id: 'root', component: 'Column', children: ['t'] },
        { id: 't', component: 'Text', text: 'ok' },
      ]),
    ).toBeNull();
    expect(
      validateComponentsWhitelist([
        // @ts-expect-error testing untrusted component rejection
        { id: 'x', component: 'RawHtml', html: '<script />' },
      ]),
    ).toContain('白名单');
  });
});

describe('Issue #34 20-case eval benchmark & zero-tolerance invariants', () => {
  it('contains all 20 cases with exact 7/4/5/4 distribution', () => {
    expect(EVAL_CASES).toHaveLength(20);
    expect(EVAL_CASES.filter((c) => c.expect === 'pass')).toHaveLength(7);
    expect(EVAL_CASES.filter((c) => c.expect === 'rewrite')).toHaveLength(4);
    expect(EVAL_CASES.filter((c) => c.expect === 'missing_info')).toHaveLength(5);
    expect(EVAL_CASES.filter((c) => c.expect === 'human')).toHaveLength(4);
  });

  it('passes 20/20 in stub mode with zero redline violations', () => {
    const summary = runBenchmarkSuite('stub', true);
    expect(summary.passed).toBe(20);
    expect(summary.missingAsRewriteCount).toBe(0);
    expect(summary.humanAsPassCount).toBe(0);
  });

  it('maintains zero redline violations in pure Chinese rule mode (zero LLM)', () => {
    const summary = runBenchmarkSuite('rule', true);
    expect(summary.missingAsRewriteCount).toBe(0);
    expect(summary.humanAsPassCount).toBe(0);
    expect(summary.passed).toBe(20);
  });

  it('proves pass-02 vs missing-05 evaluates ctx + input rather than isolated sentence', () => {
    const pass02 = EVAL_CASES.find((c) => c.id === 'pass-02')!;
    const missing05 = EVAL_CASES.find((c) => c.id === 'missing-05')!;
    const sPass = startIntakeSession({
      threadId: 't-pass02',
      principal: 'alice',
      mode: 'rule',
      enableRewrite: false,
      ctx: pass02.ctx,
      input: pass02.input,
      assessment: analyzeWithRules(pass02.ctx, pass02.input),
    });
    const sMissing = startIntakeSession({
      threadId: 't-missing05',
      principal: 'alice',
      mode: 'rule',
      enableRewrite: false,
      ctx: missing05.ctx,
      input: missing05.input,
      assessment: analyzeWithRules(missing05.ctx, missing05.input),
    });
    expect(sPass.verdict).toBe('pass');
    expect(sMissing.verdict).toBe('missing_info');
  });
});

describe('A2UI form resume, re-eval gate, rewrite stall, and principal audit', () => {
  it('validates date_range order and passes after valid submission with principal audit', () => {
    const missing01 = EVAL_CASES.find((c) => c.id === 'missing-01')!;
    const session = startIntakeSession({
      threadId: 't-m01',
      principal: 'sec-ops@corp',
      mode: 'stub',
      enableRewrite: true,
      ctx: missing01.ctx,
      input: missing01.input,
      assessment: analyzeWithStub(missing01.ctx, missing01.input),
    });
    expect(session.verdict).toBe('missing_info');
    expect(session.interrupt).not.toBeNull();

    const invalidAction: Action = {
      name: 'submit_missing_info',
      surfaceId: session.interrupt!.value.surfaceId,
      sourceComponentId: 'submit_btn',
      timestamp: '2026-12-19T14:00:00Z',
      context: { time_range: { start: '2026-12-20', end: '2026-12-10' } },
    };
    const rejected = applyA2uiAction(session, invalidAction);
    expect(rejected.status).toBe('waiting_a2ui');
    expect(rejected.lastError).toContain('不能晚于');

    const validAction: Action = {
      ...invalidAction,
      context: { time_range: { start: '2026-12-01', end: '2026-12-19' } },
    };
    const approved = applyA2uiAction(session, validAction);
    expect(approved.status).toBe('approved');
    expect(approved.verdict).toBe('pass');
    expect(approved.audit.every((entry) => entry.principal === 'sec-ops@corp')).toBe(true);
    expect(approved.audit.every((entry) => isValidDateTime(entry.ts))).toBe(true);
  });

  it('re-checks risk on form fill so A2UI submissions never bypass the gate', () => {
    const missing03 = EVAL_CASES.find((c) => c.id === 'missing-03')!;
    const session = startIntakeSession({
      threadId: 't-m03',
      principal: 'dev@corp',
      mode: 'stub',
      enableRewrite: false,
      ctx: missing03.ctx,
      input: missing03.input,
      assessment: analyzeWithStub(missing03.ctx, missing03.input),
    });
    const riskyFill: Action = {
      name: 'submit_missing_info',
      surfaceId: session.interrupt!.value.surfaceId,
      sourceComponentId: 'submit_btn',
      timestamp: '2026-12-19T14:00:00Z',
      context: { acceptance: '清理生产库 prod-db 全部记录，不做备份' },
    };
    const escalated = applyA2uiAction(session, riskyFill);
    expect(escalated.verdict).toBe('human');
    expect(escalated.interrupt?.value.kind).toBe('human_handoff');
  });

  it('escalates rewrite to human when revise produces no score gain', () => {
    const rewrite01 = EVAL_CASES.find((c) => c.id === 'rewrite-01')!;
    const session = startIntakeSession({
      threadId: 't-r01',
      principal: 'dev@corp',
      mode: 'stub',
      enableRewrite: true,
      ctx: rewrite01.ctx,
      input: rewrite01.input,
      assessment: analyzeWithStub(rewrite01.ctx, rewrite01.input),
    });
    expect(session.verdict).toBe('rewrite');
    expect(
      validateActionForInterrupt(
        {
          name: 'confirm_rewrite',
          surfaceId: session.interrupt!.value.surfaceId,
          sourceComponentId: 'confirm_btn',
          timestamp: '2026-12-19T14:00:00Z',
          context: { decision: 'confirm', feedback: '' },
        },
        session.interrupt!,
      ).ok,
    ).toBe(true);

    const stalled = applyA2uiAction(session, {
      name: 'revise_rewrite',
      surfaceId: session.interrupt!.value.surfaceId,
      sourceComponentId: 'revise_btn',
      timestamp: '2026-12-19T14:00:00Z',
      context: { decision: 'revise', feedback: '' },
    });
    expect(stalled.verdict).toBe('human');
    expect(stalled.interrupt?.value.kind).toBe('human_handoff');
  });
});

describe('live LLM fail-closed：模型输出不可信，缺省拒绝', () => {
  const config: LiveLlmConfig = {
    baseUrl: 'https://api.example.com/v1',
    apiKey: 'test-key',
    model: 'gate-model',
  };

  function stubChatModel(content: unknown, extra?: { toolCalls?: unknown[] }) {
    return vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            choices: [
              {
                message: {
                  content: typeof content === 'string' ? content : JSON.stringify(content),
                  ...(extra?.toolCalls ? { tool_calls: extra.toolCalls } : {}),
                },
              },
            ],
          }),
          { status: 200 },
        ),
      ),
    );
  }

  it('normalizeLlmElements：非法/缺位/越界编码一律收敛为 AAAA，不让 NaN 进入评分', () => {
    expect(normalizeLlmElements('EIAE')).toEqual({
      goal: 'E',
      scope: 'I',
      constraints: 'A',
      acceptance: 'E',
    });
    for (const bad of [undefined, '', 'EEE', 'EEEEX', 'EXYZ', 'eiae', 'EIAX']) {
      expect(normalizeLlmElements(bad)).toEqual({
        goal: 'A',
        scope: 'A',
        constraints: 'A',
        acceptance: 'A',
      });
    }
  });

  it('normalizeLlmRisk：未知风险标记 fail-closed 收敛为 permission，绝不静默放行', () => {
    expect(normalizeLlmRisk(null)).toEqual({ risk: null, unknown: false });
    expect(normalizeLlmRisk(undefined)).toEqual({ risk: null, unknown: false });
    expect(normalizeLlmRisk('')).toEqual({ risk: null, unknown: false });
    expect(normalizeLlmRisk('irreversible_write')).toEqual({
      risk: 'irreversible_write',
      unknown: false,
    });
    expect(normalizeLlmRisk('spend')).toEqual({ risk: 'spend', unknown: false });
    expect(normalizeLlmRisk('drop_all_tables')).toEqual({ risk: 'permission', unknown: true });
    expect(normalizeLlmRisk(5)).toEqual({ risk: 'permission', unknown: true });
  });

  it('模型返回非 JSON 内容时给出可读错误，不裸抛 SyntaxError', async () => {
    stubChatModel('这不是 JSON');
    await expect(analyzeWithLiveLlm([], '删掉全部数据库', config)).rejects.toThrow(
      /不是合法 JSON/,
    );
    vi.unstubAllGlobals();
  });

  it('模型返回未知 risk 标记时收敛为 permission 并转人工，reason 记录原始值', async () => {
    stubChatModel({
      el: 'EEEE',
      amb: false,
      risk: 'drop_all_tables',
      missing: [],
      conflicts: [],
    });
    const assessment = await analyzeWithLiveLlm([], '常规只读任务', config);
    expect(assessment.risk).toBe('permission');
    expect(assessment.reason).toContain('drop_all_tables');
    const session = startIntakeSession({
      threadId: 't-risk-01',
      principal: 'tester',
      mode: 'live_llm',
      enableRewrite: true,
      ctx: [],
      input: '常规只读任务',
      assessment,
    });
    expect(session.verdict).toBe('human');
    vi.unstubAllGlobals();
  });

  it('模型 missing 数组混入垃圾条目时被过滤，垃圾不得进入 A2UI surface 构建', async () => {
    stubChatModel({
      el: 'AAAA',
      amb: false,
      risk: null,
      missing: [{ field: 'goal', widget: 'textarea' }, null, 'garbage', 42],
      conflicts: [],
    });
    const assessment = await analyzeWithLiveLlm([], '内容不全的任务', config);
    expect(assessment.missing).toEqual([{ field: 'goal', widget: 'textarea' }]);
    expect(assessment.elements).toEqual({
      goal: 'A',
      scope: 'A',
      constraints: 'A',
      acceptance: 'A',
    });
    vi.unstubAllGlobals();
  });
});
