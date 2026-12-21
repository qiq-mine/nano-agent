import {
  AUDIT_LEDGER,
  APPROVALS,
  DEMO_PRINCIPAL,
  EVAL_ROWS,
  TRACE_SPANS,
  TRANSCRIPTS,
  USAGE,
} from './mockData';
import type {
  Approval,
  DecideInput,
  SendMessageInput,
  Session,
  SessionStatus,
  StepStatus,
  WorkbenchAdapter,
  WorkbenchSnapshot,
} from './types';

/**
 * Mock adapter：实现全部界面与交互所需的数据访问，行为对齐
 * WorkbenchAdapter 接口，后续可无缝替换为 nano-runtime 的 HTTP/SSE 实现。
 * 所有数据为示例数据（UI 标注「示例数据」）。
 */

const SESSIONS: Session[] = [
  {
    session_id: 'sess-01',
    title: '把 governed runtime 的审批策略落地到 nano-runtime',
    status: 'waiting_approval',
    updated_at: '2026-12-21T10:03:12Z',
    model: 'auto',
  },
  {
    session_id: 'sess-02',
    title: '同步审计账本导出到对象存储',
    status: 'waiting_approval',
    updated_at: '2026-12-21T09:47:55Z',
    model: 'auto',
  },
  {
    session_id: 'sess-03',
    title: '整理 A2UI 扩展目录回归样例',
    status: 'completed',
    updated_at: '2026-12-20T18:20:00Z',
    model: 'auto',
  },
  {
    session_id: 'sess-04',
    title: '修复 intake 规则引擎的时区解析崩溃',
    status: 'failed',
    updated_at: '2026-12-20T16:05:00Z',
    model: 'auto',
  },
];

function cloneSnapshot(): WorkbenchSnapshot {
  return {
    sessions: SESSIONS.map((s) => ({ ...s })),
    selected_session_id: 'sess-01',
    transcripts: structuredClone(TRANSCRIPTS),
    approvals: APPROVALS.map((a) => ({ ...a, effects: { ...a.effects }, diff: [...a.diff] })),
    audit: AUDIT_LEDGER.map((e) => ({ ...e })),
    trace: TRACE_SPANS.map((t) => ({ ...t })),
    evalRows: EVAL_ROWS.map((r) => ({ ...r })),
    usage: structuredClone(USAGE),
  };
}

function recomputeSessionStatus(snapshot: WorkbenchSnapshot, sessionId: string): SessionStatus {
  const transcript = snapshot.transcripts[sessionId];
  if (!transcript) return 'completed';
  const pending = snapshot.approvals.filter(
    (a) => a.session_id === sessionId && a.status === 'pending',
  );
  if (pending.length > 0) return 'waiting_approval';
  if (transcript.steps.some((s) => s.status === 'paused')) return 'paused';
  if (transcript.steps.length > 0 && transcript.steps.every((s) => s.status === 'completed')) {
    return 'completed';
  }
  return 'running';
}

export class MockWorkbenchAdapter implements WorkbenchAdapter {
  private state: WorkbenchSnapshot = cloneSnapshot();
  private listeners = new Set<() => void>();

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  getSnapshot(): WorkbenchSnapshot {
    return this.state;
  }

  private commit(): void {
    for (const listener of this.listeners) listener();
  }

  private update(mutate: (draft: WorkbenchSnapshot) => void): void {
    const draft = structuredClone(this.state);
    mutate(draft);
    this.state = draft;
    this.commit();
  }

  selectSession(sessionId: string): void {
    if (this.state.selected_session_id === sessionId) return;
    this.update((draft) => {
      draft.selected_session_id = sessionId;
    });
  }

  async sendMessage(input: SendMessageInput): Promise<void> {
    await delay(90);
    const text = input.text.trim();
    if (!text) return;
    this.update((draft) => {
      const transcript = draft.transcripts[input.session_id];
      if (!transcript) return;
      transcript.messages.push({
        message_id: `msg-${Math.random().toString(36).slice(2, 8)}`,
        role: 'user',
        text,
        created_at: new Date().toISOString(),
        mode: input.mode,
        attachments: input.attachments.length > 0 ? [...input.attachments] : undefined,
      });
      draft.sessions = draft.sessions.map((s) =>
        s.session_id === input.session_id
          ? { ...s, updated_at: new Date().toISOString() }
          : s,
      );
    });
  }

  async decide(input: DecideInput): Promise<void> {
    await delay(140);
    this.update((draft) => {
      const approval = draft.approvals.find((a) => a.approval_id === input.approval_id);
      if (!approval || approval.status !== 'pending') return;

      const command = input.edited_command?.trim() || approval.command;
      approval.status = input.decision === 'allow' ? 'approved' : 'rejected';
      approval.decided_at = new Date().toISOString();
      approval.decided_by = input.principal;
      approval.decided_scope = input.decision === 'allow' ? input.scope : null;
      approval.decided_decision = input.decision;
      approval.decided_note =
        input.edited_command && input.edited_command.trim() !== approval.command
          ? '已按编辑后命令重新评估策略'
          : null;

      draft.audit.push({
        event_id: `evt-${String(draft.audit.length + 1).padStart(4, '0')}-${Date.now().toString(36)}`,
        ts: new Date().toISOString(),
        actor: input.principal,
        tool: approval.tool,
        decision: input.decision,
        execution_id: approval.execution_id,
        note:
          input.decision === 'allow'
            ? `grant_scope=${input.scope}${approval.decided_note ? ' · ' + approval.decided_note : ''}`
            : 'deny → 步骤已暂停',
      });

      const transcript = draft.transcripts[approval.session_id];
      if (transcript) {
        const nextStepStatus: StepStatus = input.decision === 'allow' ? 'running' : 'paused';
        for (const step of transcript.steps) {
          if (step.blocked_by_approval === approval.approval_id) {
            step.status = nextStepStatus;
            step.blocked_by_approval = null;
          }
        }
      }

      const session = draft.sessions.find((s) => s.session_id === approval.session_id);
      if (session) {
        session.status = recomputeSessionStatus(draft, approval.session_id);
        session.updated_at = new Date().toISOString();
      }
    });
  }

  async submitA2ui(input: { session_id: string; submitted_by: string }): Promise<void> {
    await delay(100);
    this.update((draft) => {
      const transcript = draft.transcripts[input.session_id];
      if (!transcript?.a2ui || transcript.a2ui.submitted) return;
      transcript.a2ui.submitted = true;
      transcript.a2ui.submitted_at = new Date().toISOString();
      transcript.a2ui.submitted_by = input.submitted_by;
      draft.audit.push({
        event_id: `evt-${String(draft.audit.length + 1).padStart(4, '0')}-${Date.now().toString(36)}`,
        ts: new Date().toISOString(),
        actor: input.submitted_by,
        tool: 'a2ui.surface',
        decision: 'allow',
        execution_id: transcript.a2ui.surface_id,
        note: 'A2UI grant 策略表单提交，surface 转为只读已提交态',
      });
    });
  }
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export const DEMO_DEFAULT_PRINCIPAL = DEMO_PRINCIPAL;

export function createWorkbenchAdapter(kind: 'mock' = 'mock'): WorkbenchAdapter {
  switch (kind) {
    case 'mock':
    default:
      return new MockWorkbenchAdapter();
  }
}
