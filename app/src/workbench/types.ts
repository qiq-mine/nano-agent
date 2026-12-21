import type { AgentMessage } from '../a2ui/types';

/**
 * 治理域类型 — 对齐 nano-runtime 运行时概念（session / run / approval-gate /
 * grant scope / execution_id / decision allow-ask-deny）。
 * 命名采用 snake_case，与 runtime HTTP/SSE 载荷保持一致，便于后续接真实 adapter。
 */

export type SessionStatus =
  | 'running'
  | 'waiting_approval'
  | 'paused'
  | 'completed'
  | 'failed';

export type Stage = 'plan' | 'read' | 'edit' | 'execute' | 'verify';

export type Decision = 'allow' | 'ask' | 'deny';

export type GrantScope = 'this_turn' | 'session' | 'permanent';

export type RiskLevel = 'low' | 'medium' | 'high';

export type ApprovalStatus = 'pending' | 'approved' | 'rejected';

export type ComposerMode = 'execute' | 'plan' | 'ask';

export type StepStatus =
  | 'completed'
  | 'running'
  | 'waiting_approval'
  | 'paused'
  | 'pending';

export interface SandboxBoundary {
  runtime: string;
  rootFs: string;
  network: boolean;
}

export interface Session {
  session_id: string;
  title: string;
  status: SessionStatus;
  updated_at: string;
  model: string;
}

export interface PlanTodo {
  todo_id: string;
  text: string;
  done: boolean;
}

/** effects 清单：null 必须显式渲染为「无」 */
export interface EffectSummary {
  read: string | null;
  write: string | null;
  execute: string | null;
  network: string | null;
}

export interface DiffLineSpec {
  text: string;
  kind: 'unchanged' | 'added' | 'removed';
}

export interface Approval {
  approval_id: string;
  session_id: string;
  execution_id: string;
  tool: string;
  /** mono 精确命令，审批卡不转述 */
  command: string;
  risk: RiskLevel;
  effects: EffectSummary;
  diff: DiffLineSpec[];
  status: ApprovalStatus;
  created_at: string;
  /** 回执字段：批准/拒绝后写入 */
  decided_at: string | null;
  decided_by: string | null;
  decided_scope: GrantScope | null;
  decided_decision: 'allow' | 'deny' | null;
  decided_note: string | null;
}

export interface RunStep {
  run_id: string;
  execution_id: string;
  stage: Stage;
  tool: string;
  summary: string;
  duration_ms: number | null;
  status: StepStatus;
  /** 展开显示的暗色原始输出（仅完成步骤） */
  raw_output: string | null;
  /** 该步骤被哪个审批阻塞 */
  blocked_by_approval: string | null;
}

export interface WorkbenchMessage {
  message_id: string;
  role: 'user' | 'assistant';
  text: string;
  created_at: string;
  /** composer 所选模式，显示在已发送消息的 meta 行 */
  mode?: ComposerMode;
  attachments?: string[];
}

export interface A2uiCardState {
  surface_id: string;
  message: AgentMessage;
  submitted: boolean;
  submitted_at: string | null;
  submitted_by: string | null;
}

export interface Transcript {
  session_id: string;
  demo: boolean;
  messages: WorkbenchMessage[];
  plan: PlanTodo[];
  steps: RunStep[];
  a2ui: A2uiCardState | null;
}

export interface AuditEntry {
  event_id: string;
  ts: string;
  actor: string;
  tool: string;
  decision: Decision;
  execution_id: string;
  note: string | null;
}

export interface TraceSpan {
  span_id: string;
  execution_id: string;
  stage: Stage;
  tool: string;
  duration_ms: number;
  status: 'ok' | 'blocked' | 'paused';
  ts: string;
}

export interface EvalRow {
  row_id: string;
  case_id: string;
  expected: string;
  actual: string;
  passed: boolean;
}

export interface Usage {
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  duration_ms: number;
}

export interface WorkbenchSnapshot {
  sessions: Session[];
  selected_session_id: string;
  transcripts: Record<string, Transcript>;
  approvals: Approval[];
  audit: AuditEntry[];
  trace: TraceSpan[];
  evalRows: EvalRow[];
  usage: Record<string, Usage>;
}

export interface SendMessageInput {
  session_id: string;
  text: string;
  mode: ComposerMode;
  attachments: string[];
}

export interface DecideInput {
  approval_id: string;
  decision: 'allow' | 'deny';
  scope: GrantScope;
  edited_command?: string;
  principal: string;
}

export interface WorkbenchActions {
  selectSession(sessionId: string): void;
  sendMessage(input: SendMessageInput): Promise<void>;
  decide(input: DecideInput): Promise<void>;
  submitA2ui(input: { session_id: string; submitted_by: string }): Promise<void>;
}

export interface WorkbenchAdapter extends WorkbenchActions {
  subscribe(listener: () => void): () => void;
  getSnapshot(): WorkbenchSnapshot;
}
