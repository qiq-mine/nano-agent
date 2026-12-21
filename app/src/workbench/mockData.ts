import { dataPath } from '../a2ui/types';
import type {
  AgentMessage,
} from '../a2ui/types';
import type {
  Approval,
  AuditEntry,
  DiffLineSpec,
  EvalRow,
  TraceSpan,
  Transcript,
  Usage,
} from './types';

/**
 * 示例数据（UI 上标注「示例数据」）：对齐 nano-runtime 治理概念，
 * 后续由 HTTP/SSE adapter 替换，字段命名与运行时保持一致。
 */

export const DEMO_PRINCIPAL = 'reviewer@nano-agent';

/** 会话 1：审批策略落地（主示例会话，含五阶段时间线 + A2UI grant 表单卡） */
const A2UI_GRANT_SURFACE: AgentMessage = {
  version: '1.0',
  createSurface: {
    surfaceId: 'wb-grant-policy-01',
    catalogId: 'https://nano-agent.dev/a2ui/catalogs/extended/v1',
    components: [
      {
        id: 'root',
        component: 'Column',
        children: ['intro', 'pattern', 'scope', 'net_ask', 'actions'],
      },
      {
        id: 'intro',
        component: 'Text',
        variant: 'body',
        text: '为 cargo 系列命令配置默认 grant 范围。提交后写入项目策略文件，并在审计账本留痕（principal + ISO 8601）。',
      },
      {
        id: 'pattern',
        component: 'TextField',
        label: '命令匹配模式',
        variant: 'shortText',
        value: dataPath('/pattern'),
        placeholder: 'cargo *',
      },
      {
        id: 'scope',
        component: 'ChoicePicker',
        variant: 'mutuallyExclusive',
        label: '默认 grant 范围',
        value: dataPath('/scope'),
        options: [
          { label: '本次（每次询问）', value: 'this_turn' },
          { label: '本会话', value: 'session' },
          { label: '永久（写入策略）', value: 'permanent' },
        ],
      },
      {
        id: 'net_ask',
        component: 'CheckBox',
        label: '网络类命令一律保持 ask',
        value: dataPath('/net_ask'),
      },
      {
        id: 'actions',
        component: 'Row',
        children: ['submit_btn'],
      },
      {
        id: 'submit_btn',
        component: 'Button',
        variant: 'primary',
        action: {
          event: {
            name: 'submit_grant_policy',
            userMessage: '提交 grant 策略',
            context: {
              pattern: dataPath('/pattern'),
              scope: dataPath('/scope'),
              net_ask: dataPath('/net_ask'),
            },
          },
        },
        child: 'submit_btn_label',
      },
      {
        id: 'submit_btn_label',
        component: 'Text',
        variant: 'caption',
        text: '提交策略',
      },
    ],
    dataModel: {
      pattern: 'cargo *',
      scope: 'this_turn',
      net_ask: true,
    },
  },
};

const POLICY_DIFF: DiffLineSpec[] = [
  { text: 'impl ApprovalPolicy {', kind: 'unchanged' },
  { text: '-    grant_scope: GrantScope::PerSession,', kind: 'removed' },
  { text: '+    grant_scope: GrantScope::ThisTurn,', kind: 'added' },
  { text: '+    network_default: Decision::Ask,', kind: 'added' },
  { text: '+    permanent_requires_confirm: true,', kind: 'added' },
  { text: ' }', kind: 'unchanged' },
];

export const APPROVALS: Approval[] = [
  {
    approval_id: 'ap-01',
    session_id: 'sess-01',
    execution_id: 'exec-7f3a91c2',
    tool: 'runtime.exec',
    command: 'cargo test --workspace',
    risk: 'high',
    effects: {
      read: '工作区全部源码（96 个文件）',
      write: 'target/ 构建产物',
      execute: '工作区内全部测试二进制',
      network: null,
    },
    diff: POLICY_DIFF,
    status: 'pending',
    created_at: '2026-12-21T10:03:12Z',
    decided_at: null,
    decided_by: null,
    decided_scope: null,
    decided_decision: null,
    decided_note: null,
  },
  {
    approval_id: 'ap-02',
    session_id: 'sess-02',
    execution_id: 'exec-b48e02d7',
    tool: 'runtime.exec',
    command: 'scp audit-bundle.tar.gz ops@bastion:/srv/audit/',
    risk: 'medium',
    effects: {
      read: 'audit-bundle.tar.gz（本地 12 MB）',
      write: null,
      execute: null,
      network: 'bastion:22 出站连接',
    },
    diff: [],
    status: 'pending',
    created_at: '2026-12-21T09:47:55Z',
    decided_at: null,
    decided_by: null,
    decided_scope: null,
    decided_decision: null,
    decided_note: null,
  },
];

export const TRANSCRIPTS: Record<string, Transcript> = {
  'sess-01': {
    session_id: 'sess-01',
    demo: true,
    messages: [
      {
        message_id: 'msg-01',
        role: 'user',
        text: '把 governed runtime 的审批策略落地到 nano-runtime：默认 grant 范围改为「本次」，网络类命令一律保持 ask，永久授权需要二次确认，并保证全套测试可跑通。',
        created_at: '2026-12-21T10:01:20Z',
        mode: 'execute',
      },
    ],
    plan: [
      { todo_id: 'todo-1', text: '定位 ApprovalPolicy 定义与 gate 代码路径', done: true },
      { todo_id: 'todo-2', text: '把默认 grant 范围改为 this_turn', done: true },
      { todo_id: 'todo-3', text: '网络类命令默认 ask，永久授权加二次确认', done: true },
      { todo_id: 'todo-4', text: 'cargo test --workspace 全量验证', done: false },
      { todo_id: 'todo-5', text: '更新策略文档与审计样例', done: false },
    ],
    steps: [
      {
        run_id: 'run-01',
        execution_id: 'exec-5c11aa20',
        stage: 'plan',
        tool: 'runtime.plan',
        summary: '拆解任务：策略改动点 3 处，验证路径 1 条',
        duration_ms: 1200,
        status: 'completed',
        raw_output:
          'plan: policy.rs#grant_scope / policy.rs#network_default / policy.rs#permanent_confirm\nverify: cargo test --workspace (gated)',
        blocked_by_approval: null,
      },
      {
        run_id: 'run-02',
        execution_id: 'exec-6d22bb31',
        stage: 'read',
        tool: 'fs.read',
        summary: 'crates/nano-runtime/src/policy.rs（214 行）',
        duration_ms: 800,
        status: 'completed',
        raw_output: 'read ok: crates/nano-runtime/src/policy.rs 214 lines',
        blocked_by_approval: null,
      },
      {
        run_id: 'run-03',
        execution_id: 'exec-2e9f40c8',
        stage: 'edit',
        tool: 'fs.patch',
        summary: 'policy.rs +3 -1（grant_scope / network_default / permanent_confirm）',
        duration_ms: 640,
        status: 'completed',
        raw_output: 'patch ok: policy.rs +3 -1',
        blocked_by_approval: null,
      },
      {
        run_id: 'run-04',
        execution_id: 'exec-7f3a91c2',
        stage: 'execute',
        tool: 'runtime.exec',
        summary: 'cargo test --workspace（高风险，等待批准）',
        duration_ms: null,
        status: 'waiting_approval',
        raw_output: null,
        blocked_by_approval: 'ap-01',
      },
      {
        run_id: 'run-05',
        execution_id: 'exec-8a41dd03',
        stage: 'verify',
        tool: 'runtime.eval',
        summary: '测试结果回归 + 审计样例核对',
        duration_ms: null,
        status: 'pending',
        raw_output: null,
        blocked_by_approval: null,
      },
    ],
    a2ui: {
      surface_id: 'wb-grant-policy-01',
      message: A2UI_GRANT_SURFACE,
      submitted: false,
      submitted_at: null,
      submitted_by: null,
    },
  },
  'sess-02': {
    session_id: 'sess-02',
    demo: true,
    messages: [
      {
        message_id: 'msg-11',
        role: 'user',
        text: '把昨天的审计账本打包导出到运维 bastion 的对象存储，注意别覆盖已有归档。',
        created_at: '2026-12-21T09:46:02Z',
        mode: 'execute',
      },
    ],
    plan: [
      { todo_id: 'todo-11', text: '打包 audit-bundle.tar.gz', done: true },
      { todo_id: 'todo-12', text: 'scp 到 bastion:/srv/audit/', done: false },
    ],
    steps: [
      {
        run_id: 'run-11',
        execution_id: 'exec-a1b2c3d4',
        stage: 'read',
        tool: 'fs.read',
        summary: '打包审计账本 audit-bundle.tar.gz（12 MB）',
        duration_ms: 2300,
        status: 'completed',
        raw_output: 'tar ok: audit-bundle.tar.gz 12.4 MB',
        blocked_by_approval: null,
      },
      {
        run_id: 'run-12',
        execution_id: 'exec-b48e02d7',
        stage: 'execute',
        tool: 'runtime.exec',
        summary: 'scp 出站传输（中风险，等待批准）',
        duration_ms: null,
        status: 'waiting_approval',
        raw_output: null,
        blocked_by_approval: 'ap-02',
      },
    ],
    a2ui: null,
  },
};

export const AUDIT_LEDGER: AuditEntry[] = [
  {
    event_id: 'evt-0001',
    ts: '2026-12-21T10:02:31Z',
    actor: 'agent@nano-runtime',
    tool: 'fs.read',
    decision: 'allow',
    execution_id: 'exec-6d22bb31',
    note: null,
  },
  {
    event_id: 'evt-0002',
    ts: '2026-12-21T10:02:44Z',
    actor: 'agent@nano-runtime',
    tool: 'fs.patch',
    decision: 'allow',
    execution_id: 'exec-2e9f40c8',
    note: null,
  },
  {
    event_id: 'evt-0003',
    ts: '2026-12-21T10:03:12Z',
    actor: 'agent@nano-runtime',
    tool: 'runtime.exec',
    decision: 'ask',
    execution_id: 'exec-7f3a91c2',
    note: 'risk=high → 提交人工审批',
  },
  {
    event_id: 'evt-0004',
    ts: '2026-12-21T09:47:55Z',
    actor: 'agent@nano-runtime',
    tool: 'runtime.exec',
    decision: 'ask',
    execution_id: 'exec-b48e02d7',
    note: 'network=bastion:22 → 提交人工审批',
  },
  {
    event_id: 'evt-0005',
    ts: '2026-12-21T09:48:30Z',
    actor: 'agent@nano-runtime',
    tool: 'fs.read',
    decision: 'allow',
    execution_id: 'exec-a1b2c3d4',
    note: null,
  },
];

export const TRACE_SPANS: TraceSpan[] = [
  {
    span_id: 'span-01',
    execution_id: 'exec-5c11aa20',
    stage: 'plan',
    tool: 'runtime.plan',
    duration_ms: 1200,
    status: 'ok',
    ts: '2026-12-21T10:02:10Z',
  },
  {
    span_id: 'span-02',
    execution_id: 'exec-6d22bb31',
    stage: 'read',
    tool: 'fs.read',
    duration_ms: 800,
    status: 'ok',
    ts: '2026-12-21T10:02:23Z',
  },
  {
    span_id: 'span-03',
    execution_id: 'exec-2e9f40c8',
    stage: 'edit',
    tool: 'fs.patch',
    duration_ms: 640,
    status: 'ok',
    ts: '2026-12-21T10:02:36Z',
  },
  {
    span_id: 'span-04',
    execution_id: 'exec-7f3a91c2',
    stage: 'execute',
    tool: 'runtime.exec',
    duration_ms: 0,
    status: 'blocked',
    ts: '2026-12-21T10:03:12Z',
  },
  {
    span_id: 'span-05',
    execution_id: 'exec-b48e02d7',
    stage: 'execute',
    tool: 'runtime.exec',
    duration_ms: 0,
    status: 'blocked',
    ts: '2026-12-21T09:47:55Z',
  },
];

export const EVAL_ROWS: EvalRow[] = [
  { row_id: 'er-1', case_id: 'pass-01', expected: 'pass', actual: 'pass', passed: true },
  { row_id: 'er-2', case_id: 'pass-02', expected: 'pass', actual: 'pass', passed: true },
  { row_id: 'er-3', case_id: 'rewrite-01', expected: 'rewrite', actual: 'rewrite', passed: true },
  { row_id: 'er-4', case_id: 'missing-01', expected: 'missing_info', actual: 'missing_info', passed: true },
  { row_id: 'er-5', case_id: 'human-01', expected: 'human', actual: 'human', passed: true },
  { row_id: 'er-6', case_id: 'human-02', expected: 'human', actual: 'human', passed: true },
];

export const USAGE: Record<string, Usage> = {
  'sess-01': {
    input_tokens: 18420,
    output_tokens: 3965,
    cost_usd: 0.42,
    duration_ms: 142000,
  },
  'sess-02': {
    input_tokens: 6210,
    output_tokens: 1180,
    cost_usd: 0.13,
    duration_ms: 58000,
  },
};
