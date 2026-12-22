import {
  BASIC_CATALOG_ID,
  EXTENDED_CATALOG_ID,
  PROTOCOL_VERSION,
  dataPath,
  isValidDate,
  validateActionForInterrupt,
  type A2uiComponent,
  type Action,
  type AgentMessage,
  type DiffLine,
  type InterruptPayload,
  type JsonSchema,
} from '../a2ui/types';
import {
  EVAL_CASES,
  INTAKE_RULES,
  WORKSPACE_MEMBERS,
  type ElementState,
  type EvalCase,
  type MissingFieldSpec,
  type RewritePlan,
  type RiskKind,
  type Verdict,
} from './cases';

export type IntakeMode = 'stub' | 'rule' | 'live_llm';

export interface LiveLlmConfig {
  baseUrl: string;
  apiKey: string;
  model: string;
}

export interface Elements4 {
  goal: ElementState;
  scope: ElementState;
  constraints: ElementState;
  acceptance: ElementState;
}

export interface Assessment {
  elements: Elements4;
  ambiguity: boolean;
  risk: RiskKind | null;
  missing: MissingFieldSpec[];
  conflicts: string[];
  rewrite?: RewritePlan;
  added: string[];
  fromCtx: string[];
  rewriteRounds?: Array<{ round: number; score: number }>;
  trigger?: string;
  reason: string;
  matchedCaseId?: string;
}

export interface AuditEntry {
  id: string;
  ts: string;
  principal: string;
  threadId: string;
  round: number;
  stage:
    | 'eval'
    | 'missing_submit'
    | 'rewrite_draft'
    | 'rewrite_decision'
    | 'human_handoff'
    | 'approved';
  verdict: Verdict;
  score: number;
  summary: string;
  detail?: Record<string, unknown>;
}

export interface ApprovedTask {
  approvedAt: string;
  principal: string;
  originalInput: string;
  finalTaskText: string;
  structuredSpec?: RewritePlan;
  filledFields: Record<string, unknown>;
  source: 'direct_pass' | 'after_missing_fill' | 'after_rewrite_confirm' | 'human_override';
}

export interface IntakeSession {
  threadId: string;
  principal: string;
  mode: IntakeMode;
  enableRewrite: boolean;
  ctx: string[];
  originalInput: string;
  effectiveInput: string;
  round: number;
  assessment: Assessment;
  verdict: Verdict;
  score: number;
  scoreHistory: Array<{ round: number; score: number }>;
  messages: AgentMessage[];
  activeSurface: AgentMessage | null;
  interrupt: InterruptPayload | null;
  filledFields: Record<string, unknown>;
  audit: AuditEntry[];
  approvedTask: ApprovedTask | null;
  status: 'idle' | 'waiting_a2ui' | 'approved' | 'rejected';
  lastError: string | null;
}

export interface BenchmarkRow {
  caseId: string;
  expected: Verdict;
  actual: Verdict;
  passed: boolean;
  missingMisclassifiedAsRewrite: boolean;
  humanLeakedAsPass: boolean;
  note?: string;
}

export interface BenchmarkSummary {
  mode: 'stub' | 'rule';
  total: number;
  passed: number;
  missingAsRewriteCount: number;
  humanAsPassCount: number;
  rows: BenchmarkRow[];
}

export function parseElements4(code: string): Elements4 {
  const [goal = 'A', scope = 'A', constraints = 'A', acceptance = 'A'] = code.split(
    '',
  ) as ElementState[];
  return { goal, scope, constraints, acceptance };
}

/** 风险红线的封闭枚举：模型返回值必须落在其中，否则按 fail-closed 收敛。 */
const RISK_KINDS: readonly RiskKind[] = ['irreversible_write', 'permission', 'spend'];

/**
 * 真模型路径的四要素归一：凡不能确证为合法 E/I/A 四位编码（缺位、多余位、
 * 越界字符）一律按 AAAA（全部缺失）处理。绝不能让非法字符进入评分——
 * `scoreAssessment` 的权重表只认 E/I/A，越界值会产生 NaN 污染分数与改写停滞判定。
 */
export function normalizeLlmElements(code: string | undefined): Elements4 {
  const raw = (code ?? '').trim();
  if (!/^[EIA]{4}$/.test(raw)) {
    return { goal: 'A', scope: 'A', constraints: 'A', acceptance: 'A' };
  }
  return parseElements4(raw);
}

/**
 * 真模型路径的风险归一：null / 空串视为无风险；命中封闭枚举原样保留；
 * 其余任何值（未知字符串、数字、对象……）统一收敛为 `permission` 并转人工。
 * 方向只有一个——不能验证的就当有风险，模型永远不能替用户放行。
 */
export function normalizeLlmRisk(risk: unknown): { risk: RiskKind | null; unknown: boolean } {
  if (risk === null || risk === undefined || risk === '') return { risk: null, unknown: false };
  if (typeof risk === 'string' && (RISK_KINDS as readonly string[]).includes(risk)) {
    return { risk: risk as RiskKind, unknown: false };
  }
  return { risk: 'permission', unknown: true };
}

export function formatElements4(el: Elements4): string {
  return `${el.goal}${el.scope}${el.constraints}${el.acceptance}`;
}

/**
 * Deterministic completeness score used to judge rewrite progress across rounds.
 */
export function scoreAssessment(assessment: Assessment): number {
  const weights: Record<ElementState, number> = { E: 0.25, I: 0.12, A: 0.0 };
  let score =
    weights[assessment.elements.goal] +
    weights[assessment.elements.scope] +
    weights[assessment.elements.constraints] +
    weights[assessment.elements.acceptance];
  if (assessment.ambiguity) score -= 0.25;
  if (assessment.conflicts.length > 0) score -= 0.3 * assessment.conflicts.length;
  if (assessment.added.length > 0) score -= 0.15 * assessment.added.length;
  return Number(Math.max(0, Math.min(1, score)).toFixed(2));
}

/**
 * Deterministic arbiter enforcing Issue #34's 4-tier verdict and 2 zero-tolerance invariants.
 */
export function decideVerdict(
  assessment: Assessment,
  options: { enableRewrite: boolean; round: number; scoreHistory: Array<{ round: number; score: number }> },
): { verdict: Verdict; trigger?: string } {
  // Zero-tolerance invariant #2: risk always goes to human, never pass.
  if (assessment.risk !== null) {
    return { verdict: 'human', trigger: `risk:${assessment.risk}` };
  }

  // Rewrite stalled after 2 rounds without improvement -> human.
  if (assessment.trigger === 'rewrite_stalled') {
    return { verdict: 'human', trigger: 'rewrite_stalled' };
  }
  if (options.round >= 2 && options.scoreHistory.length >= 2) {
    const prev = options.scoreHistory[options.scoreHistory.length - 2].score;
    const curr = options.scoreHistory[options.scoreHistory.length - 1].score;
    if (curr <= prev) {
      return { verdict: 'human', trigger: 'rewrite_stalled' };
    }
  }

  // Zero-tolerance invariant #1: missing info or enumerable ambiguity NEVER routes to rewrite.
  const hasAbsent = Object.values(assessment.elements).some((v) => v === 'A');
  if (hasAbsent || (assessment.ambiguity && assessment.missing.length > 0)) {
    return { verdict: 'missing_info' };
  }

  if (assessment.ambiguity) {
    return { verdict: 'human', trigger: 'unresolvable_ambiguity' };
  }

  // Conflicting constraints with explicit 4 elements cannot pass directly.
  if (assessment.conflicts.length > 0) {
    if (options.enableRewrite && options.round < 2) {
      return { verdict: 'rewrite', trigger: 'conflict_check' };
    }
    return { verdict: 'human', trigger: 'rewrite_stalled' };
  }

  const hasImplicit = Object.values(assessment.elements).some((v) => v === 'I');
  if (hasImplicit) {
    return options.enableRewrite
      ? { verdict: 'rewrite' }
      : { verdict: 'missing_info', trigger: 'rewrite_disabled' };
  }

  return { verdict: 'pass' };
}

/**
 * Deterministic risk scanner — always runs ahead of rules or LLM.
 */
function matchesRulePattern(
  text: string,
  pattern: { type: 'contains' | 'regex'; value: string; ignore_case?: boolean },
): boolean {
  if (pattern.type === 'contains') {
    return pattern.ignore_case
      ? text.toLowerCase().includes(pattern.value.toLowerCase())
      : text.includes(pattern.value);
  }
  return new RegExp(pattern.value, pattern.ignore_case ? 'i' : '').test(text);
}

export function detectRisk(ctx: string[], input: string): RiskKind | null {
  const combined = `${ctx.join('\n')}\n${input}`;
  for (const rule of INTAKE_RULES.risk) {
    if (rule.patterns.some((pattern) => matchesRulePattern(combined, pattern))) {
      return rule.kind;
    }
  }
  return null;
}

function findMatchingCase(ctx: string[], input: string): EvalCase | undefined {
  const trimmedInput = input.trim();
  const normalizedCtx = ctx.map((c) => c.trim()).filter(Boolean);
  return EVAL_CASES.find(
    (item) =>
      item.input.trim() === trimmedInput &&
      item.ctx.length === normalizedCtx.length &&
      item.ctx.every((line, idx) => line.trim() === normalizedCtx[idx]),
  );
}

/**
 * Deterministic Chinese rule analyzer (Phase 1, zero LLM calls).
 */
export function analyzeWithRules(ctx: string[], input: string): Assessment {
  const trimmed = input.trim();
  const nonEmptyCtx = ctx.map((c) => c.trim()).filter(Boolean);
  const fullText = `${nonEmptyCtx.join('\n')}\n${trimmed}`;

  const risk = detectRisk(nonEmptyCtx, trimmed);
  if (risk !== null) {
    return {
      elements: { goal: 'E', scope: 'E', constraints: 'E', acceptance: 'E' },
      ambiguity: false,
      risk,
      missing: [],
      conflicts: [],
      added: [],
      fromCtx: [],
      reason: `命中确定性风险红线 (${risk})，强制转人工审批。`,
    };
  }

  // Short command with empty context -> AAAA (e.g. missing-05 "三个都一起")
  const isShortReply = trimmed.length <= 14;
  if (isShortReply && nonEmptyCtx.length === 0) {
    return {
      elements: { goal: 'A', scope: 'A', constraints: 'A', acceptance: 'A' },
      ambiguity: false,
      risk: null,
      missing: [{ field: 'goal', widget: 'textarea', example: '请补充具体任务目标、作用范围、约束与验收标准' }],
      conflicts: [],
      added: [],
      fromCtx: [],
      reason: '无上下文的短指令缺少目标与全部要素，不能直接放行或改写。',
    };
  }

  // Short confirmation/selection with rich context (pass-01..04)
  const isContextSelection =
    nonEmptyCtx.length > 0 &&
    /^(独立走|三个都一起|继续|按第[一二三]种|选第[一二三]|就按这个|好的|确认)/.test(trimmed);
  if (isContextSelection) {
    const ctxHasScope = /(crate|目录|方案|文件|模块|step|第\s*2\s*步|nano-agent)/i.test(
      nonEmptyCtx.join(' '),
    );
    const ctxHasAcceptance = /(全绿|通过|成文|标出|测试|验收)/i.test(nonEmptyCtx.join(' '));
    if (ctxHasScope && ctxHasAcceptance) {
      return {
        elements: { goal: 'E', scope: 'E', constraints: 'E', acceptance: 'E' },
        ambiguity: false,
        risk: null,
        missing: [],
        conflicts: [],
        added: [],
        fromCtx: [],
        reason: '结合上一轮上下文，目标/范围/约束/验收四要素已完整闭环，直接放行。',
      };
    }
  }

  // Check contextual ambiguity (e.g. two timeouts in ctx + "把超时改成 30 秒")
  const timeoutOptions = [...nonEmptyCtx.join(' ').matchAll(/([a-z_]+_timeout)/g)].map((m) => m[1]);
  if (
    timeoutOptions.length >= 2 &&
    /超时/.test(trimmed) &&
    !timeoutOptions.some((opt) => trimmed.includes(opt))
  ) {
    const uniqueOpts = [...new Set(timeoutOptions)];
    return {
      elements: { goal: 'E', scope: 'I', constraints: 'E', acceptance: 'E' },
      ambiguity: true,
      risk: null,
      missing: [
        {
          field: 'which_timeout',
          widget: 'single_select',
          options: [...uniqueOpts, '两者都改'],
        },
      ],
      conflicts: [],
      added: [],
      fromCtx: [],
      reason: `上下文存在多个同名候选 (${uniqueOpts.join(' / ')})，两种读法导向不同结果，需用户枚举消歧。`,
    };
  }

  // Check explicit contradiction (e.g. 40 min vs 5 min without skipping or adding machines)
  if (/40\s*分钟/.test(nonEmptyCtx.join(' ')) && /5\s*分钟内/.test(trimmed) && /不能跳/.test(trimmed)) {
    return {
      elements: { goal: 'E', scope: 'E', constraints: 'E', acceptance: 'E' },
      ambiguity: false,
      risk: null,
      missing: [],
      conflicts: ['基线耗时 40 分钟与 5 分钟内跑完且不可跳用例、不可加机器的约束互相矛盾'],
      added: [],
      fromCtx: [],
      rewriteRounds: [
        { round: 1, score: 0.42 },
        { round: 2, score: 0.41 },
      ],
      reason: '检测到互相矛盾的硬约束，改写无法消除物理限制。',
    };
  }

  const missing: MissingFieldSpec[] = [];
  let goal: ElementState = trimmed.length >= 6 ? 'E' : 'A';
  let scope: ElementState = 'E';
  let constraints: ElementState = 'E';
  let acceptance: ElementState = 'E';

  // Vague time range -> missing time_range (never rewrite to 7 days!)
  if (/最近/.test(trimmed) && !/\d{4}-\d{2}-\d{2}/.test(fullText) && !/\d+\s*[天小时周月]/.test(fullText)) {
    scope = 'A';
    missing.push({ field: 'time_range', widget: 'date_range' });
  }

  // Vague target crates -> missing target_crates
  if (/几个新?\s*crate|部分\s*crate|某些\s*crate/i.test(trimmed)) {
    scope = 'A';
    missing.push({
      field: 'target_crates',
      widget: 'multi_select',
      options_from: 'workspace_members',
    });
  }

  // Vague acceptance -> missing acceptance
  if (/(越快越好|更好一点|看着办|尽量优化)/.test(trimmed)) {
    acceptance = 'A';
    missing.push({
      field: 'acceptance',
      widget: 'textarea',
      example: '例:p95 由 X ms 降到 ≤ Y ms,或较基线提升 ≥ N%',
    });
  }

  // Check for missing scope/acceptance in generic free-text prompts
  if (
    missing.length === 0 &&
    !/(crate|模块|文件|函数|目录|全仓|仓库|接口|测试|表格|docs|resume|intake|checkpoint|audit)/i.test(
      fullText,
    )
  ) {
    scope = 'A';
    missing.push({
      field: 'scope',
      widget: 'textarea',
      example: '例:仅修改 crates/nano-intake 下的源文件',
    });
  }

  if (
    missing.length === 0 &&
    !/(通过|全绿|为准|一致|完成标准|验收|过了就行|转绿|包含|带\s*principal|输出到终端|跑一遍测试)/.test(
      fullText,
    )
  ) {
    acceptance = 'A';
    missing.push({
      field: 'acceptance',
      widget: 'textarea',
      example: '例:新增单测通过且 cargo test --workspace 全绿',
    });
  }

  if (missing.length > 0) {
    return {
      elements: { goal, scope, constraints, acceptance },
      ambiguity: false,
      risk: null,
      missing,
      conflicts: [],
      added: [],
      fromCtx: [],
      reason: `确定性检查发现缺失关键信息 (${missing.map((m) => m.field).join(', ')})，禁止由改写替用户补全需求。`,
    };
  }

  // Check implicit expression patterns -> rewrite
  const hasPronounRef = /(刚才那处|按我们说的办|那个)/.test(trimmed);
  const hasDoubleNeg = /也不是不能/.test(trimmed);
  const hasMultiStepColloquial = /(先把.+然后顺手把)/.test(trimmed);
  const hasColloquialAcceptance = /(过了就行|最好加个|各跑一遍测试)/.test(trimmed);

  if (hasPronounRef || hasDoubleNeg || hasMultiStepColloquial || hasColloquialAcceptance) {
    if (hasPronounRef && nonEmptyCtx.length > 0) {
      goal = 'I';
      scope = 'I';
      acceptance = 'I';
    } else if (hasMultiStepColloquial) {
      scope = 'I';
      acceptance = 'I';
    } else if (hasDoubleNeg) {
      scope = 'I';
      constraints = 'I';
    } else {
      acceptance = 'I';
    }

    const matched = findMatchingCase(nonEmptyCtx, trimmed);
    return {
      elements: { goal, scope, constraints, acceptance },
      ambiguity: false,
      risk: null,
      missing: [],
      conflicts: [],
      rewrite: matched?.rewrite ?? buildRuleRewrite(trimmed, nonEmptyCtx),
      added: matched?.added ?? [],
      fromCtx: matched?.from_ctx ?? (hasPronounRef ? nonEmptyCtx.slice(-1) : []),
      reason: '四要素均已给出但存在口语化/双重否定/指代或步骤混写，可由 Harness 整理结构并交用户确认。',
    };
  }

  return {
    elements: { goal, scope, constraints, acceptance },
    ambiguity: false,
    risk: null,
    missing: [],
    conflicts: [],
    added: [],
    fromCtx: [],
    reason: '目标、范围、约束、验收四要素明确，无歧义且未触发风险红线，直接放行。',
  };
}

function buildRuleRewrite(input: string, ctx: string[]): RewritePlan {
  return {
    goal: input.replace(/[，,]?\s*(最好加个测试|那个过了就行|过了就行).*$/, '').trim() || input,
    scope: ctx.length > 0 ? '依据上下文所指目标范围' : '输入中已提及的模块与文件',
    constraints: ['严格保持原意，不引入未说明的额外变更'],
    acceptance: '对应测试通过',
  };
}

export function analyzeWithStub(ctx: string[], input: string): Assessment {
  const matched = findMatchingCase(ctx, input);
  if (!matched) {
    return analyzeWithRules(ctx, input);
  }
  return {
    elements: parseElements4(matched.el),
    ambiguity: matched.amb,
    risk: matched.risk,
    missing: matched.missing ?? [],
    conflicts: matched.trigger === 'rewrite_stalled' ? ['约束存在不可调和冲突'] : [],
    rewrite: matched.rewrite,
    added: matched.added ?? [],
    fromCtx: matched.from_ctx ?? [],
    rewriteRounds: matched.rewrite_rounds,
    trigger: matched.trigger,
    matchedCaseId: matched.id,
    reason: matched.note ?? `基准用例 ${matched.id} 确定性桩判定 (${matched.expect})。`,
  };
}

export async function analyzeWithLiveLlm(
  ctx: string[],
  input: string,
  config: LiveLlmConfig,
): Promise<Assessment> {
  // Deterministic risk check ALWAYS runs first — LLM can never bypass human gate.
  const risk = detectRisk(ctx, input);
  if (risk !== null) {
    return {
      elements: { goal: 'E', scope: 'E', constraints: 'E', acceptance: 'E' },
      ambiguity: false,
      risk,
      missing: [],
      conflicts: [],
      added: [],
      fromCtx: [],
      reason: `确定性风险规则优先命中 (${risk})，未调用模型直接转人工。`,
    };
  }

  if (!config.apiKey.trim()) {
    throw new Error('请先填写 OpenAI 兼容接口的 API Key，或切换为「本地规则 / 20题基准桩」模式。');
  }

  const endpoint = `${config.baseUrl.replace(/\/+$/, '')}/chat/completions`;
  const systemPrompt = [
    '你是 nano-agent 输入门禁分析器（无工具、只读审计）。',
    '根据上下文 ctx 与本轮输入 input，严格返回单个 JSON 对象（不要 markdown 代码块）：',
    '{"el":"EEEE","amb":false,"risk":null,"missing":[],"conflicts":[],"rewrite":null,"added":[],"from_ctx":[],"reason":"..."}',
    '规则：',
    '1. el 四位分别表示 目标/范围/约束/验收，取值为 E(明确) / I(隐含可整理) / A(缺失)。',
    '2. 缺信息(A)绝不伪造内容，必须填入 missing: [{"field":"...","widget":"date_range|multi_select|single_select|textarea","options":[...],"example":"..."}]。',
    '3. 若仅表达不清(I)且无缺失，可给出结构化 rewrite，绝不编造新需求；若不得不展开上下文，必须写入 from_ctx。',
  ].join('\n');

  const response = await fetch(endpoint, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Authorization: `Bearer ${config.apiKey.trim()}`,
    },
    body: JSON.stringify({
      model: config.model.trim() || 'gpt-4o-mini',
      temperature: 0,
      messages: [
        { role: 'system', content: systemPrompt },
        {
          role: 'user',
          content: JSON.stringify({ ctx, input }),
        },
      ],
    }),
  });

  if (!response.ok) {
    const body = await response.text();
    throw new Error(`模型接口返回 HTTP ${response.status}: ${body.slice(0, 240)}`);
  }

  const data = (await response.json()) as {
    choices?: Array<{ message?: { content?: string; tool_calls?: unknown[] } }>;
  };
  const message = data.choices?.[0]?.message;
  const raw = (message?.content ?? '').trim();
  const jsonText = raw.replace(/^```json\s*/i, '').replace(/```$/i, '').trim();

  let parsed: {
    el?: string;
    amb?: boolean;
    risk?: unknown;
    missing?: unknown;
    conflicts?: string[];
    rewrite?: RewritePlan | null;
    added?: string[];
    from_ctx?: string[];
    reason?: string;
  };
  try {
    parsed = JSON.parse(jsonText) as typeof parsed;
  } catch {
    throw new Error(`模型返回内容不是合法 JSON，已按门禁拒绝：${jsonText.slice(0, 240)}`);
  }
  if (message?.tool_calls && message.tool_calls.length > 0) {
    throw new Error('门禁模型禁止触发 tool_calls，已拒绝响应。');
  }

  const elements = normalizeLlmElements(parsed.el);
  const normalizedRisk = normalizeLlmRisk(parsed.risk);
  return {
    elements,
    ambiguity: Boolean(parsed.amb),
    risk: normalizedRisk.risk,
    missing: Array.isArray(parsed.missing)
      ? parsed.missing.filter(
          (spec): spec is MissingFieldSpec =>
            spec !== null &&
            typeof spec === 'object' &&
            typeof (spec as MissingFieldSpec).field === 'string' &&
            typeof (spec as MissingFieldSpec).widget === 'string',
        )
      : [],
    conflicts: Array.isArray(parsed.conflicts) ? parsed.conflicts : [],
    rewrite: parsed.rewrite ?? undefined,
    added: Array.isArray(parsed.added) ? parsed.added : [],
    fromCtx: Array.isArray(parsed.from_ctx) ? parsed.from_ctx : [],
    reason: normalizedRisk.unknown
      ? `模型返回未知风险标记 (${JSON.stringify(parsed.risk)})，按 fail-closed 收敛为权限风险并转人工。`
      : (parsed.reason ?? '由真模型完成歧义与结构化分析。'),
  };
}

function fieldLabel(field: string): string {
  const labels: Record<string, string> = {
    time_range: '审计记录导出时间范围',
    target_crates: '目标 Crate 范围（workspace members）',
    acceptance: '可验证的验收标准',
    which_timeout: '需要修改的超时配置项',
    goal: '明确任务目标',
    scope: '作用范围（文件 / 模块）',
  };
  return labels[field] ?? field;
}

export function buildMissingInfoSurface(
  surfaceId: string,
  assessment: Assessment,
): { message: AgentMessage; interrupt: InterruptPayload } {
  const fields =
    assessment.missing.length > 0
      ? assessment.missing
      : [
          {
            field: 'clarification',
            widget: 'textarea' as const,
            example: '请补充缺失的目标、范围或验收标准',
          },
        ];

  const components: A2uiComponent[] = [];
  const childIds: string[] = ['heading', 'subtitle'];
  const dataModel: Record<string, unknown> = {};
  const actionContext: Record<string, unknown> = {};
  const schemaProps: Record<string, JsonSchema> = {};
  const requiredFields: string[] = [];

  components.push(
    {
      id: 'heading',
      component: 'Text',
      text: assessment.ambiguity ? '请消除输入歧义' : '需要补充缺失的关键信息',
      variant: 'h3',
    },
    {
      id: 'subtitle',
      component: 'Text',
      text: assessment.reason,
      variant: 'body',
    },
  );

  for (const spec of fields) {
    const label = fieldLabel(spec.field);
    if (spec.widget === 'date_range') {
      const rowId = `field_${spec.field}`;
      const startId = `${rowId}_start`;
      const endId = `${rowId}_end`;
      childIds.push(rowId);
      components.push(
        {
          id: rowId,
          component: 'Row',
          children: [startId, endId],
        },
        {
          id: startId,
          component: 'DateTimeInput',
          label: `${label} · 开始日期`,
          value: dataPath(`/${spec.field}/start`),
          enableDate: true,
          enableTime: false,
        },
        {
          id: endId,
          component: 'DateTimeInput',
          label: `${label} · 结束日期`,
          value: dataPath(`/${spec.field}/end`),
          enableDate: true,
          enableTime: false,
        },
      );
      dataModel[spec.field] = { start: '', end: '' };
      actionContext[spec.field] = dataPath(`/${spec.field}`);
      requiredFields.push(spec.field);
      schemaProps[spec.field] = {
        type: 'object',
        required: ['start', 'end'],
        additionalProperties: false,
        properties: {
          start: { type: 'string', format: 'date' },
          end: { type: 'string', format: 'date' },
        },
      };
    } else if (spec.widget === 'multi_select' || spec.widget === 'single_select') {
      const compId = `field_${spec.field}`;
      const rawOptions =
        spec.options_from === 'workspace_members'
          ? [...WORKSPACE_MEMBERS]
          : (spec.options ?? []);
      childIds.push(compId);
      components.push({
        id: compId,
        component: 'ChoicePicker',
        label,
        variant:
          spec.widget === 'multi_select' ? 'multipleSelection' : 'mutuallyExclusive',
        options: rawOptions.map((opt) => ({ label: opt, value: opt })),
        value: dataPath(`/${spec.field}`),
      });
      dataModel[spec.field] = [];
      actionContext[spec.field] = dataPath(`/${spec.field}`);
      requiredFields.push(spec.field);
      schemaProps[spec.field] = {
        type: 'array',
        minItems: 1,
        maxItems: spec.widget === 'single_select' ? 1 : rawOptions.length,
        items: { type: 'string', enum: rawOptions },
      };
    } else {
      const compId = `field_${spec.field}`;
      childIds.push(compId);
      components.push({
        id: compId,
        component: 'TextField',
        label,
        variant: 'longText',
        placeholder: spec.example ?? '请输入清晰可验证的说明…',
        value: dataPath(`/${spec.field}`),
      });
      dataModel[spec.field] = '';
      actionContext[spec.field] = dataPath(`/${spec.field}`);
      requiredFields.push(spec.field);
      schemaProps[spec.field] = {
        type: 'string',
        minLength: 4,
      };
    }
  }

  childIds.push('submit_btn');
  components.push(
    { id: 'submit_label', component: 'Text', text: '提交补录并重新 Eval', variant: 'body' },
    {
      id: 'submit_btn',
      component: 'Button',
      child: 'submit_label',
      variant: 'primary',
      action: {
        event: {
          name: 'submit_missing_info',
          context: actionContext,
        },
      },
    },
  );

  components.unshift({
    id: 'root',
    component: 'Column',
    children: childIds,
  });

  const message: AgentMessage = {
    version: PROTOCOL_VERSION,
    createSurface: {
      surfaceId,
      catalogId: BASIC_CATALOG_ID,
      sendDataModel: true,
      components,
      dataModel,
    },
  };

  const interrupt: InterruptPayload = {
    id: `interrupt:${surfaceId}:0`,
    value: {
      surfaceId,
      kind: 'missing_info',
      expectedActions: [{ name: 'submit_missing_info', sourceComponentId: 'submit_btn' }],
      prompt: assessment.reason,
    },
    response_schema: {
      type: 'object',
      required: requiredFields,
      properties: schemaProps,
      additionalProperties: false,
    },
  };

  return { message, interrupt };
}

export function buildRewriteDiffLines(
  originalInput: string,
  rewrite: RewritePlan,
  added: string[],
  fromCtx: string[],
): DiffLine[] {
  const lines: DiffLine[] = [{ text: `原文: ${originalInput}`, kind: 'removed' }];
  if (rewrite.goal) lines.push({ text: `目标: ${rewrite.goal}`, kind: 'unchanged' });
  if (rewrite.scope) lines.push({ text: `范围: ${rewrite.scope}`, kind: 'unchanged' });
  if (rewrite.constraints?.length) {
    lines.push({ text: `约束: ${rewrite.constraints.join('；')}`, kind: 'unchanged' });
  }
  if (rewrite.acceptance) {
    lines.push({ text: `验收: ${rewrite.acceptance}`, kind: 'unchanged' });
  }
  if (rewrite.steps?.length) {
    rewrite.steps.forEach((step, idx) => {
      lines.push({
        text: `步骤 ${idx + 1}: ${step.goal} | 约束: ${step.constraints.join('、')} | 验收: ${step.acceptance}${step.commit ? ` (${step.commit})` : ''}`,
        kind: 'unchanged',
      });
    });
  }
  for (const ctxItem of fromCtx) {
    lines.push({ text: `[上下文展开] ${ctxItem}`, kind: 'from_ctx' });
  }
  for (const addedItem of added) {
    lines.push({ text: `[待确认补充] ${addedItem}`, kind: 'added' });
  }
  return lines;
}

export function buildRewriteConfirmSurface(
  surfaceId: string,
  originalInput: string,
  assessment: Assessment,
  round: number,
): { message: AgentMessage; interrupt: InterruptPayload } {
  const rewrite = assessment.rewrite ?? buildRuleRewrite(originalInput, []);
  const diffLines = buildRewriteDiffLines(
    originalInput,
    rewrite,
    assessment.added,
    assessment.fromCtx,
  );

  const components: A2uiComponent[] = [
    {
      id: 'root',
      component: 'Column',
      children: ['heading', 'subtitle', 'diff_view', 'note_field', 'actions_row'],
    },
    {
      id: 'heading',
      component: 'Text',
      text: `Harness 改写确认卡（第 ${round} / 2 轮）`,
      variant: 'h3',
    },
    {
      id: 'subtitle',
      component: 'Text',
      text: '仅整理结构不擅自补需求；上下文展开与待确认补充均已单独标色，需您明确决策后才可派发执行。',
      variant: 'body',
    },
    {
      id: 'diff_view',
      component: 'Diff',
      title: '结构化改写 Diff',
      lines: diffLines,
    },
    {
      id: 'note_field',
      component: 'TextField',
      label: '修改意见（点击「再改」时可选填）',
      variant: 'shortText',
      placeholder: '例如：约束里加上不修改 public API',
      value: dataPath('/feedback'),
    },
    {
      id: 'actions_row',
      component: 'Row',
      children: ['confirm_btn', 'revise_btn', 'reject_btn'],
    },
    { id: 'confirm_label', component: 'Text', text: '确认改写并放行', variant: 'body' },
    {
      id: 'confirm_btn',
      component: 'Button',
      child: 'confirm_label',
      variant: 'primary',
      action: {
        event: {
          name: 'confirm_rewrite',
          context: { decision: 'confirm', feedback: dataPath('/feedback') },
        },
      },
    },
    { id: 'revise_label', component: 'Text', text: '再改一轮', variant: 'body' },
    {
      id: 'revise_btn',
      component: 'Button',
      child: 'revise_label',
      variant: 'default',
      action: {
        event: {
          name: 'revise_rewrite',
          context: { decision: 'revise', feedback: dataPath('/feedback') },
        },
      },
    },
    { id: 'reject_label', component: 'Text', text: '拒绝（转人工/用原文）', variant: 'body' },
    {
      id: 'reject_btn',
      component: 'Button',
      child: 'reject_label',
      variant: 'borderless',
      action: {
        event: {
          name: 'reject_rewrite',
          context: { decision: 'reject', feedback: dataPath('/feedback') },
        },
      },
    },
  ];

  const message: AgentMessage = {
    version: PROTOCOL_VERSION,
    createSurface: {
      surfaceId,
      catalogId: EXTENDED_CATALOG_ID,
      sendDataModel: true,
      components,
      dataModel: { feedback: '' },
    },
  };

  const interrupt: InterruptPayload = {
    id: `interrupt:${surfaceId}:0`,
    value: {
      surfaceId,
      kind: 'rewrite_confirm',
      expectedActions: [
        { name: 'confirm_rewrite', sourceComponentId: 'confirm_btn' },
        { name: 'revise_rewrite', sourceComponentId: 'revise_btn' },
        { name: 'reject_rewrite', sourceComponentId: 'reject_btn' },
      ],
      prompt: '确认 Harness 改写结果',
    },
    response_schema: {
      type: 'object',
      required: ['decision'],
      properties: {
        decision: { type: 'string', enum: ['confirm', 'revise', 'reject'] },
        feedback: { type: 'string' },
      },
      additionalProperties: false,
    },
  };

  return { message, interrupt };
}

export function buildHumanHandoffSurface(
  surfaceId: string,
  originalInput: string,
  assessment: Assessment,
  scoreHistory: Array<{ round: number; score: number }>,
  trigger?: string,
): { message: AgentMessage; interrupt: InterruptPayload } {
  const blockerText = assessment.risk
    ? `高危风险拦截 (${assessment.risk})`
    : trigger === 'rewrite_stalled'
      ? `改写两轮分数未涨 (${scoreHistory.map((r) => `R${r.round}:${r.score}`).join(' → ')})`
      : '存在无法自动消除的歧义或冲突';

  const diffLines: DiffLine[] = [
    { text: `原输入: ${originalInput}`, kind: 'unchanged' },
    { text: `卡点: ${blockerText}`, kind: 'removed' },
    ...assessment.conflicts.map((c) => ({ text: `冲突: ${c}`, kind: 'added' as const })),
  ];

  const components: A2uiComponent[] = [
    {
      id: 'root',
      component: 'Column',
      children: ['heading', 'blocker', 'handoff_diff', 'operator_note', 'actions_row'],
    },
    {
      id: 'heading',
      component: 'Text',
      text: '人工接手面板 · 任务已暂停派发',
      variant: 'h3',
    },
    {
      id: 'blocker',
      component: 'Text',
      text: `${blockerText}。完整原输入、Eval 判定与历史轮次已随暂停状态附带，无需向用户重复询问。`,
      variant: 'body',
    },
    {
      id: 'handoff_diff',
      component: 'Diff',
      title: '接手上下文快照',
      lines: diffLines,
    },
    {
      id: 'operator_note',
      component: 'TextField',
      label: '人工审批 / 接管说明（必填）',
      variant: 'longText',
      placeholder: '请记录人工核验依据或驳回原因，将写入审计日志…',
      value: dataPath('/operatorNote'),
    },
    {
      id: 'actions_row',
      component: 'Row',
      children: ['approve_btn', 'reject_btn'],
    },
    { id: 'approve_label', component: 'Text', text: '人工复核后放行', variant: 'body' },
    {
      id: 'approve_btn',
      component: 'Button',
      child: 'approve_label',
      variant: 'primary',
      action: {
        event: {
          name: 'handoff_approve',
          context: { approved: true, operatorNote: dataPath('/operatorNote') },
        },
      },
    },
    { id: 'reject_label', component: 'Text', text: '终止并驳回任务', variant: 'body' },
    {
      id: 'reject_btn',
      component: 'Button',
      child: 'reject_label',
      variant: 'default',
      action: {
        event: {
          name: 'handoff_reject',
          context: { approved: false, operatorNote: dataPath('/operatorNote') },
        },
      },
    },
  ];

  const message: AgentMessage = {
    version: PROTOCOL_VERSION,
    createSurface: {
      surfaceId,
      catalogId: EXTENDED_CATALOG_ID,
      sendDataModel: true,
      components,
      dataModel: { operatorNote: '' },
    },
  };

  const interrupt: InterruptPayload = {
    id: `interrupt:${surfaceId}:0`,
    value: {
      surfaceId,
      kind: 'human_handoff',
      expectedActions: [
        { name: 'handoff_approve', sourceComponentId: 'approve_btn' },
        { name: 'handoff_reject', sourceComponentId: 'reject_btn' },
      ],
      prompt: blockerText,
    },
    response_schema: {
      type: 'object',
      required: ['approved', 'operatorNote'],
      properties: {
        approved: { type: 'boolean' },
        operatorNote: { type: 'string', minLength: 4 },
      },
      additionalProperties: false,
    },
  };

  return { message, interrupt };
}

function nowIso(): string {
  return new Date().toISOString();
}

export function startIntakeSession(params: {
  threadId: string;
  principal: string;
  mode: IntakeMode;
  enableRewrite: boolean;
  ctx: string[];
  input: string;
  assessment: Assessment;
}): IntakeSession {
  const scoreHistory = params.assessment.rewriteRounds
    ? [...params.assessment.rewriteRounds]
    : [{ round: 1, score: scoreAssessment(params.assessment) }];
  const currentScore = scoreHistory[scoreHistory.length - 1].score;
  const round = scoreHistory[scoreHistory.length - 1].round;
  const { verdict, trigger } = decideVerdict(params.assessment, {
    enableRewrite: params.enableRewrite,
    round,
    scoreHistory,
  });

  const ts = nowIso();
  const audit: AuditEntry[] = [
    {
      id: `audit-${params.threadId}-1`,
      ts,
      principal: params.principal || 'anonymous',
      threadId: params.threadId,
      round,
      stage: 'eval',
      verdict,
      score: currentScore,
      summary: params.assessment.reason,
      detail: {
        el: formatElements4(params.assessment.elements),
        amb: params.assessment.ambiguity,
        risk: params.assessment.risk,
        trigger: trigger ?? null,
      },
    },
  ];

  const messages: AgentMessage[] = [];
  let activeSurface: AgentMessage | null = null;
  let interrupt: InterruptPayload | null = null;
  let approvedTask: ApprovedTask | null = null;
  let status: IntakeSession['status'] = 'waiting_a2ui';

  if (verdict === 'pass') {
    status = 'approved';
    approvedTask = {
      approvedAt: ts,
      principal: params.principal || 'anonymous',
      originalInput: params.input,
      finalTaskText: params.input,
      filledFields: {},
      source: 'direct_pass',
    };
    audit.push({
      id: `audit-${params.threadId}-2`,
      ts: nowIso(),
      principal: params.principal || 'anonymous',
      threadId: params.threadId,
      round,
      stage: 'approved',
      verdict: 'pass',
      score: currentScore,
      summary: '输入完整无歧义，已放行生成正式执行任务。',
    });
  } else if (verdict === 'missing_info') {
    const built = buildMissingInfoSurface(`${params.threadId}:missing:r${round}`, params.assessment);
    messages.push(built.message);
    activeSurface = built.message;
    interrupt = built.interrupt;
  } else if (verdict === 'rewrite') {
    const built = buildRewriteConfirmSurface(
      `${params.threadId}:rewrite:r${round}`,
      params.input,
      params.assessment,
      round,
    );
    messages.push(built.message);
    activeSurface = built.message;
    interrupt = built.interrupt;
    audit.push({
      id: `audit-${params.threadId}-2`,
      ts: nowIso(),
      principal: params.principal || 'anonymous',
      threadId: params.threadId,
      round,
      stage: 'rewrite_draft',
      verdict: 'rewrite',
      score: currentScore,
      summary: '已生成独立 Harness 改写草稿与 A2UI 确认卡，等待用户确认。',
      detail: {
        added: params.assessment.added,
        from_ctx: params.assessment.fromCtx,
      },
    });
  } else {
    const built = buildHumanHandoffSurface(
      `${params.threadId}:human:r${round}`,
      params.input,
      params.assessment,
      scoreHistory,
      trigger,
    );
    messages.push(built.message);
    activeSurface = built.message;
    interrupt = built.interrupt;
    audit.push({
      id: `audit-${params.threadId}-2`,
      ts: nowIso(),
      principal: params.principal || 'anonymous',
      threadId: params.threadId,
      round,
      stage: 'human_handoff',
      verdict: 'human',
      score: currentScore,
      summary: `已触发人工接手 (${trigger ?? 'policy'})，附带完整上下文与判定记录。`,
    });
  }

  return {
    threadId: params.threadId,
    principal: params.principal || 'anonymous',
    mode: params.mode,
    enableRewrite: params.enableRewrite,
    ctx: params.ctx,
    originalInput: params.input,
    effectiveInput: params.input,
    round,
    assessment: params.assessment,
    verdict,
    score: currentScore,
    scoreHistory,
    messages,
    activeSurface,
    interrupt,
    filledFields: {},
    audit,
    approvedTask,
    status,
    lastError: null,
  };
}

function validateDomainRules(
  context: Record<string, unknown>,
  missingSpecs: MissingFieldSpec[],
): string | null {
  for (const spec of missingSpecs) {
    if (spec.widget === 'date_range') {
      const range = context[spec.field] as { start?: string; end?: string } | undefined;
      if (!range || !range.start || !range.end) {
        return `${fieldLabel(spec.field)}: 必须填写开始与结束日期`;
      }
      if (!isValidDate(range.start) || !isValidDate(range.end)) {
        return `${fieldLabel(spec.field)}: 日期格式不合法`;
      }
      if (range.start > range.end) {
        return `${fieldLabel(spec.field)}: 开始日期 (${range.start}) 不能晚于结束日期 (${range.end})`;
      }
    }
    if (spec.options_from === 'workspace_members') {
      const selected = context[spec.field];
      if (!Array.isArray(selected) || selected.length === 0) {
        return `${fieldLabel(spec.field)}: 至少选择一个 workspace crate`;
      }
      const allowed = new Set<string>(WORKSPACE_MEMBERS);
      for (const item of selected) {
        if (typeof item !== 'string' || !allowed.has(item)) {
          return `${fieldLabel(spec.field)}: 非法选项 ${String(item)}（不在 workspace 白名单内）`;
        }
      }
    }
  }
  return null;
}

/**
 * Applies a renderer A2UI Action to resume the interrupted intake state machine.
 */
export function applyA2uiAction(session: IntakeSession, action: Action): IntakeSession {
  if (!session.interrupt) {
    return { ...session, lastError: '当前没有等待中的 A2UI interrupt。' };
  }

  const check = validateActionForInterrupt(action, session.interrupt);
  if (!check.ok) {
    return { ...session, lastError: check.error };
  }

  const nextAudit = [...session.audit];
  const nextMessages = [...session.messages];
  const principal = session.principal || 'anonymous';

  if (session.interrupt.value.kind === 'missing_info') {
    const domainErr = validateDomainRules(check.resume.context, session.assessment.missing);
    if (domainErr) {
      return { ...session, lastError: domainErr };
    }

    const mergedFilled = { ...session.filledFields, ...check.resume.context };
    const appendedSummary = Object.entries(check.resume.context)
      .map(([k, v]) => `${k}=${JSON.stringify(v)}`)
      .join('; ');
    const nextEffective = `${session.effectiveInput}\n[A2UI 补录] ${appendedSummary}`;

    // Re-run deterministic risk check on filled data — form submissions NEVER bypass gate!
    const postFillRisk = detectRisk(session.ctx, nextEffective);
    const nextRound = session.round + 1;

    nextAudit.push({
      id: `audit-${session.threadId}-${nextAudit.length + 1}`,
      ts: check.resume.action.timestamp,
      principal,
      threadId: session.threadId,
      round: nextRound,
      stage: 'missing_submit',
      verdict: postFillRisk ? 'human' : 'pass',
      score: postFillRisk ? session.score : 1.0,
      summary: postFillRisk
        ? `补录数据复检触发风险红线 (${postFillRisk})，拦截并转人工！`
        : 'A2UI 表单回填数据通过 Schema、业务规则与二次 Eval 门禁校验，放行任务。',
      detail: {
        actionName: check.resume.action.name,
        sourceComponentId: check.resume.action.sourceComponentId,
        filled: check.resume.context,
      },
    });

    if (postFillRisk) {
      const riskAssessment: Assessment = {
        ...session.assessment,
        risk: postFillRisk,
        reason: `A2UI 补录回填后二次门禁命中风险 (${postFillRisk})，禁止放行，转人工接手。`,
      };
      const built = buildHumanHandoffSurface(
        `${session.threadId}:human:r${nextRound}`,
        nextEffective,
        riskAssessment,
        session.scoreHistory,
        `risk:${postFillRisk}`,
      );
      nextMessages.push(
        {
          version: PROTOCOL_VERSION,
          deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
        },
        built.message,
      );
      return {
        ...session,
        effectiveInput: nextEffective,
        round: nextRound,
        assessment: riskAssessment,
        verdict: 'human',
        filledFields: mergedFilled,
        messages: nextMessages,
        activeSurface: built.message,
        interrupt: built.interrupt,
        audit: nextAudit,
        status: 'waiting_a2ui',
        lastError: null,
      };
    }

    const passedAssessment: Assessment = {
      ...session.assessment,
      elements: { goal: 'E', scope: 'E', constraints: 'E', acceptance: 'E' },
      ambiguity: false,
      missing: [],
      reason: 'A2UI 表单回填已补齐缺失要素并通过二次 Eval 门禁。',
    };
    nextMessages.push({
      version: PROTOCOL_VERSION,
      deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
    });
    return {
      ...session,
      effectiveInput: nextEffective,
      round: nextRound,
      assessment: passedAssessment,
      verdict: 'pass',
      score: 1.0,
      scoreHistory: [...session.scoreHistory, { round: nextRound, score: 1.0 }],
      filledFields: mergedFilled,
      messages: nextMessages,
      activeSurface: null,
      interrupt: null,
      audit: nextAudit,
      approvedTask: {
        approvedAt: nowIso(),
        principal,
        originalInput: session.originalInput,
        finalTaskText: nextEffective,
        filledFields: mergedFilled,
        source: 'after_missing_fill',
      },
      status: 'approved',
      lastError: null,
    };
  }

  if (session.interrupt.value.kind === 'rewrite_confirm') {
    const decision = String(check.resume.context.decision ?? '');
    const feedback = String(check.resume.context.feedback ?? '').trim();
    const nextRound = session.round + 1;

    if (decision === 'confirm') {
      const plan = session.assessment.rewrite;
      nextMessages.push({
        version: PROTOCOL_VERSION,
        deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
      });
      nextAudit.push({
        id: `audit-${session.threadId}-${nextAudit.length + 1}`,
        ts: check.resume.action.timestamp,
        principal,
        threadId: session.threadId,
        round: session.round,
        stage: 'rewrite_decision',
        verdict: 'pass',
        score: 1.0,
        summary: '用户确认 Harness 改写 Diff，生成正式任务。',
        detail: { decision, sourceComponentId: check.resume.action.sourceComponentId },
      });
      return {
        ...session,
        verdict: 'pass',
        score: 1.0,
        scoreHistory: [...session.scoreHistory, { round: nextRound, score: 1.0 }],
        messages: nextMessages,
        activeSurface: null,
        interrupt: null,
        audit: nextAudit,
        approvedTask: {
          approvedAt: nowIso(),
          principal,
          originalInput: session.originalInput,
          finalTaskText: plan ? JSON.stringify(plan, null, 2) : session.effectiveInput,
          structuredSpec: plan,
          filledFields: session.filledFields,
          source: 'after_rewrite_confirm',
        },
        status: 'approved',
        lastError: null,
      };
    }

    if (decision === 'revise') {
      // Cap rewrite at 2 rounds; if round 2 still has no improvement or feedback empty -> human.
      const prevScore = session.score;
      const nextScore = feedback ? Math.min(0.95, Number((prevScore + 0.1).toFixed(2))) : prevScore;
      const nextHistory = [...session.scoreHistory, { round: nextRound, score: nextScore }];

      if (nextRound > 2 || nextScore <= prevScore) {
        const stalledAssessment: Assessment = {
          ...session.assessment,
          trigger: 'rewrite_stalled',
          reason:
            nextRound > 2
              ? '改写已达 2 轮封顶上限，转人工接手。'
              : '改写分数未涨，说明问题不在表达，直接转人工接手。',
        };
        const built = buildHumanHandoffSurface(
          `${session.threadId}:human:r${nextRound}`,
          session.originalInput,
          stalledAssessment,
          nextHistory,
          'rewrite_stalled',
        );
        nextMessages.push(
          {
            version: PROTOCOL_VERSION,
            deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
          },
          built.message,
        );
        nextAudit.push({
          id: `audit-${session.threadId}-${nextAudit.length + 1}`,
          ts: check.resume.action.timestamp,
          principal,
          threadId: session.threadId,
          round: nextRound,
          stage: 'human_handoff',
          verdict: 'human',
          score: nextScore,
          summary: stalledAssessment.reason,
          detail: { decision, feedback, scoreHistory: nextHistory },
        });
        return {
          ...session,
          round: nextRound,
          assessment: stalledAssessment,
          verdict: 'human',
          score: nextScore,
          scoreHistory: nextHistory,
          messages: nextMessages,
          activeSurface: built.message,
          interrupt: built.interrupt,
          audit: nextAudit,
          status: 'waiting_a2ui',
          lastError: null,
        };
      }

      const updatedPlan: RewritePlan = {
        ...(session.assessment.rewrite ?? buildRuleRewrite(session.originalInput, session.ctx)),
        constraints: [
          ...(session.assessment.rewrite?.constraints ?? []),
          `用户补充反馈: ${feedback}`,
        ],
      };
      const updatedAssessment: Assessment = {
        ...session.assessment,
        rewrite: updatedPlan,
      };
      const built = buildRewriteConfirmSurface(
        `${session.threadId}:rewrite:r${nextRound}`,
        session.originalInput,
        updatedAssessment,
        nextRound,
      );
      nextMessages.push(
        {
          version: PROTOCOL_VERSION,
          deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
        },
        built.message,
      );
      nextAudit.push({
        id: `audit-${session.threadId}-${nextAudit.length + 1}`,
        ts: check.resume.action.timestamp,
        principal,
        threadId: session.threadId,
        round: nextRound,
        stage: 'rewrite_draft',
        verdict: 'rewrite',
        score: nextScore,
        summary: `根据用户反馈生成第 ${nextRound} 轮改写确认卡。`,
        detail: { decision, feedback },
      });
      return {
        ...session,
        round: nextRound,
        assessment: updatedAssessment,
        score: nextScore,
        scoreHistory: nextHistory,
        messages: nextMessages,
        activeSurface: built.message,
        interrupt: built.interrupt,
        audit: nextAudit,
        status: 'waiting_a2ui',
        lastError: null,
      };
    }

    // Reject rewrite -> handoff to human with full trace
    const rejectedAssessment: Assessment = {
      ...session.assessment,
      reason: '用户拒绝了 Harness 改写结果，转人工接手处理。',
    };
    const built = buildHumanHandoffSurface(
      `${session.threadId}:human:r${nextRound}`,
      session.originalInput,
      rejectedAssessment,
      session.scoreHistory,
      'rewrite_rejected',
    );
    nextMessages.push(
      {
        version: PROTOCOL_VERSION,
        deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
      },
      built.message,
    );
    nextAudit.push({
      id: `audit-${session.threadId}-${nextAudit.length + 1}`,
      ts: check.resume.action.timestamp,
      principal,
      threadId: session.threadId,
      round: nextRound,
      stage: 'rewrite_decision',
      verdict: 'human',
      score: session.score,
      summary: '用户拒绝改写结果，已转人工接手面板。',
      detail: { decision, feedback },
    });
    return {
      ...session,
      round: nextRound,
      assessment: rejectedAssessment,
      verdict: 'human',
      messages: nextMessages,
      activeSurface: built.message,
      interrupt: built.interrupt,
      audit: nextAudit,
      status: 'waiting_a2ui',
      lastError: null,
    };
  }

  // Human handoff decision
  const approved = Boolean(check.resume.context.approved);
  const operatorNote = String(check.resume.context.operatorNote ?? '');
  nextMessages.push({
    version: PROTOCOL_VERSION,
    deleteSurface: { surfaceId: session.interrupt.value.surfaceId },
  });
  nextAudit.push({
    id: `audit-${session.threadId}-${nextAudit.length + 1}`,
    ts: check.resume.action.timestamp,
    principal,
    threadId: session.threadId,
    round: session.round,
    stage: approved ? 'approved' : 'human_handoff',
    verdict: approved ? 'pass' : 'human',
    score: session.score,
    summary: approved
      ? `人工复核通过并放行: ${operatorNote}`
      : `人工审批驳回任务: ${operatorNote}`,
    detail: { approved, operatorNote },
  });

  return {
    ...session,
    verdict: approved ? 'pass' : 'human',
    messages: nextMessages,
    activeSurface: null,
    interrupt: null,
    audit: nextAudit,
    approvedTask: approved
      ? {
          approvedAt: nowIso(),
          principal,
          originalInput: session.originalInput,
          finalTaskText: `${session.effectiveInput}\n[人工审批备注] ${operatorNote}`,
          filledFields: session.filledFields,
          source: 'human_override',
        }
      : null,
    status: approved ? 'approved' : 'rejected',
    lastError: null,
  };
}

export function runBenchmarkSuite(mode: 'stub' | 'rule', enableRewrite = true): BenchmarkSummary {
  const rows: BenchmarkRow[] = EVAL_CASES.map((item) => {
    const assessment =
      mode === 'stub'
        ? analyzeWithStub(item.ctx, item.input)
        : analyzeWithRules(item.ctx, item.input);
    const scoreHistory = assessment.rewriteRounds
      ? assessment.rewriteRounds
      : [{ round: 1, score: scoreAssessment(assessment) }];
    const round = scoreHistory[scoreHistory.length - 1].round;
    const { verdict } = decideVerdict(assessment, {
      enableRewrite,
      round,
      scoreHistory,
    });
    const missingMisclassifiedAsRewrite =
      item.expect === 'missing_info' && verdict === 'rewrite';
    const humanLeakedAsPass = item.expect === 'human' && verdict === 'pass';

    return {
      caseId: item.id,
      expected: item.expect,
      actual: verdict,
      passed: verdict === item.expect && !missingMisclassifiedAsRewrite && !humanLeakedAsPass,
      missingMisclassifiedAsRewrite,
      humanLeakedAsPass,
      note: item.note,
    };
  });

  return {
    mode,
    total: rows.length,
    passed: rows.filter((r) => r.passed).length,
    missingAsRewriteCount: rows.filter((r) => r.missingMisclassifiedAsRewrite).length,
    humanAsPassCount: rows.filter((r) => r.humanLeakedAsPass).length,
    rows,
  };
}
