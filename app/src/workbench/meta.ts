import type { ComposerMode, Decision, RiskLevel, SessionStatus, Stage, StepStatus } from './types';

/** 阶段 pastel pill：必须带文字标签（Issue #95 规则） */
export const STAGE_META: Record<Stage, { label: string; pillClass: string }> = {
  plan: { label: '规划', pillClass: 'wb-stage-plan' },
  read: { label: '读取', pillClass: 'wb-stage-read' },
  edit: { label: '编辑', pillClass: 'wb-stage-edit' },
  execute: { label: '执行', pillClass: 'wb-stage-execute' },
  verify: { label: '验证', pillClass: 'wb-stage-verify' },
};

export const STEP_STATUS_META: Record<
  StepStatus,
  { label: string; dotClass: string; textClass: string }
> = {
  completed: {
    label: '已完成',
    dotClass: 'bg-[var(--color-success)]',
    textClass: 'text-[var(--color-success)]',
  },
  running: {
    label: '运行中',
    dotClass: 'wb-run-dot',
    textClass: 'text-[var(--color-primary)]',
  },
  waiting_approval: {
    label: '等待批准',
    dotClass: 'bg-[var(--color-warning)]',
    textClass: 'text-[var(--color-warning)]',
  },
  paused: {
    label: '已暂停',
    dotClass: 'bg-[var(--color-warning)]',
    textClass: 'text-[var(--color-warning)]',
  },
  pending: {
    label: '排队中',
    dotClass: 'bg-[var(--color-muted-soft)]',
    textClass: 'text-[var(--color-muted)]',
  },
};

export const SESSION_STATUS_META: Record<
  SessionStatus,
  { label: string; dotClass: string; textClass: string }
> = {
  running: {
    label: '运行中',
    dotClass: 'wb-run-dot',
    textClass: 'text-[var(--color-primary)]',
  },
  waiting_approval: {
    label: '等待批准',
    dotClass: 'bg-[var(--color-warning)]',
    textClass: 'text-[var(--color-warning)]',
  },
  paused: {
    label: '已暂停',
    dotClass: 'bg-[var(--color-warning)]',
    textClass: 'text-[var(--color-warning)]',
  },
  completed: {
    label: '已完成',
    dotClass: 'bg-[var(--color-success)]',
    textClass: 'text-[var(--color-success)]',
  },
  failed: {
    label: '失败',
    dotClass: 'bg-[var(--color-error)]',
    textClass: 'text-[var(--color-error)]',
  },
};

export const RISK_META: Record<RiskLevel, { label: string; badgeClass: string }> = {
  high: {
    label: '高风险',
    badgeClass: 'bg-[var(--color-error)]/12 text-[var(--color-error)] border-[var(--color-error)]/40',
  },
  medium: {
    label: '中风险',
    badgeClass:
      'bg-[var(--color-warning)]/12 text-[var(--color-warning)] border-[var(--color-warning)]/40',
  },
  low: {
    label: '低风险',
    badgeClass:
      'bg-[var(--color-success)]/12 text-[var(--color-success)] border-[var(--color-success)]/40',
  },
};

export const DECISION_META: Record<Decision, { label: string; dotClass: string; textClass: string }> = {
  allow: {
    label: '允许',
    dotClass: 'bg-[var(--color-success)]',
    textClass: 'text-[var(--color-success)]',
  },
  ask: {
    label: '等待批准',
    dotClass: 'bg-[var(--color-warning)]',
    textClass: 'text-[var(--color-warning)]',
  },
  deny: {
    label: '拒绝',
    dotClass: 'bg-[var(--color-error)]',
    textClass: 'text-[var(--color-error)]',
  },
};

export const COMPOSER_MODE_META: Record<ComposerMode, { label: string; hint: string }> = {
  execute: { label: '执行', hint: '允许 agent 执行工具调用（按审批门禁放行）' },
  plan: { label: '计划', hint: '只产出计划与待办，不执行工具' },
  ask: { label: '询问', hint: '只读问答，不产生副作用' },
};

export const GRANT_SCOPE_LABEL: Record<string, string> = {
  this_turn: '本次',
  session: '本会话',
  permanent: '永久',
};

export function formatDuration(ms: number | null): string {
  if (ms === null) return '—';
  if (ms < 1000) return `${ms}ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
  return `${Math.floor(ms / 60000)}m${Math.round((ms % 60000) / 1000)}s`;
}

export function formatClock(iso: string): string {
  const match = /T(\d{2}:\d{2})/.exec(iso);
  return match ? match[1] : iso;
}

export function formatTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}
