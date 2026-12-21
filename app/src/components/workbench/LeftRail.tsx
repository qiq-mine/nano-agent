import { useState } from 'react';
import {
  ChevronDown,
  Clock3,
  Cpu,
  Inbox,
  MessageSquare,
  ScrollText,
  Settings,
  ShieldCheck,
  Workflow,
} from 'lucide-react';
import type { Session } from '../../workbench/types';
import { SESSION_STATUS_META } from '../../workbench/meta';
import type { WorkbenchView } from './CommandPalette';
import { ThemeToggle } from './ThemeToggle';

export const VIEW_META: Array<{ view: WorkbenchView; label: string; icon: typeof Inbox }> = [
  { view: 'sessions', label: '会话', icon: MessageSquare },
  { view: 'inbox', label: '收件箱', icon: Inbox },
  { view: 'automation', label: '自动化', icon: Workflow },
  { view: 'audit', label: '审计', icon: ScrollText },
  { view: 'settings', label: '设置', icon: Settings },
];

const WORKSPACES = [
  { id: 'nano-agent', label: 'nano-agent 主工作区' },
  { id: 'personal', label: 'personal-sandbox' },
];

interface LeftRailProps {
  sessions: Session[];
  selectedSessionId: string;
  onSelectSession: (sessionId: string) => void;
  view: WorkbenchView;
  onNavigate: (view: WorkbenchView) => void;
  inboxCount: number;
  model: string;
  sandbox: { runtime: string; rootFs: string; network: boolean };
  onModelChange: (model: string) => void;
}

/** 左栏 256px：工作区切换 / 导航 / 会话列表 / 模型 + 沙箱 chip。 */
export function LeftRail({
  sessions,
  selectedSessionId,
  onSelectSession,
  view,
  onNavigate,
  inboxCount,
  model,
  sandbox,
  onModelChange,
}: LeftRailProps) {
  const [workspaceOpen, setWorkspaceOpen] = useState(false);
  const [workspaceId, setWorkspaceId] = useState(WORKSPACES[0].id);
  const workspace = WORKSPACES.find((w) => w.id === workspaceId) ?? WORKSPACES[0];

  return (
    <aside className="flex h-full w-64 shrink-0 flex-col border-r border-[var(--color-hairline)] bg-[var(--color-canvas-soft)]">
      {/* 工作区切换 */}
      <div className="relative border-b border-[var(--color-hairline)] p-3">
        <button
          type="button"
          onClick={() => setWorkspaceOpen((v) => !v)}
          className="wb-row flex w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left hover:bg-[var(--color-surface-strong)]"
          aria-expanded={workspaceOpen}
        >
          <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md bg-[var(--color-ink)] text-[11px] font-semibold text-[var(--color-canvas)]">
            NA
          </span>
          <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-[var(--color-ink)]">
            {workspace.label}
          </span>
          <ChevronDown size={14} className="shrink-0 text-[var(--color-muted)]" />
        </button>
        {workspaceOpen ? (
          <div className="absolute left-3 right-3 top-[52px] z-20 wb-card overflow-hidden py-1">
            {WORKSPACES.map((w) => (
              <button
                key={w.id}
                type="button"
                onClick={() => {
                  setWorkspaceId(w.id);
                  setWorkspaceOpen(false);
                }}
                className={`wb-row flex w-full cursor-pointer items-center justify-between px-3 text-left text-[13px] ${
                  w.id === workspaceId
                    ? 'bg-[var(--color-surface-strong)] text-[var(--color-ink)]'
                    : 'text-[var(--color-body)]'
                }`}
              >
                <span className="truncate">{w.label}</span>
                {w.id === workspaceId ? (
                  <Clock3 size={12} className="text-[var(--color-muted)]" />
                ) : null}
              </button>
            ))}
            <p className="px-3 pb-1.5 pt-1 text-[11px] text-[var(--color-muted)]">示例数据</p>
          </div>
        ) : null}
      </div>

      {/* 导航 */}
      <nav aria-label="工作台导航" className="px-2 py-2">
        {VIEW_META.map(({ view: v, label, icon: Icon }) => {
          const active = view === v;
          return (
            <button
              key={v}
              type="button"
              onClick={() => onNavigate(v)}
              aria-current={active ? 'page' : undefined}
              className={`wb-row mb-0.5 flex w-full cursor-pointer items-center gap-2.5 rounded-lg px-2.5 text-left text-[13px] font-medium ${
                active
                  ? 'bg-[var(--color-surface-strong)] text-[var(--color-ink)]'
                  : 'text-[var(--color-body)] hover:bg-[var(--color-surface-strong)]/60'
              }`}
            >
              <Icon size={15} className={active ? 'text-[var(--color-ink)]' : 'text-[var(--color-muted)]'} />
              <span className="flex-1">{label}</span>
              {v === 'inbox' && inboxCount > 0 ? (
                <span className="wb-waiting-badge px-1.5 py-0.5 text-[11px] font-semibold tabular-nums">
                  {inboxCount}
                </span>
              ) : null}
            </button>
          );
        })}
      </nav>

      {/* 会话列表 */}
      <div className="flex min-h-0 flex-1 flex-col border-t border-[var(--color-hairline)] pt-2">
        <p className="caption-uppercase px-3 pb-1 text-[10px] text-[var(--color-muted)]">会话</p>
        <div className="wb-scroll min-h-0 flex-1 overflow-y-auto px-2 pb-2">
          {sessions.map((session) => {
            const meta = SESSION_STATUS_META[session.status];
            const active = session.session_id === selectedSessionId;
            return (
              <button
                key={session.session_id}
                type="button"
                onClick={() => onSelectSession(session.session_id)}
                title={session.title}
                className={`mb-0.5 flex w-full cursor-pointer items-start gap-2.5 rounded-lg px-2.5 py-2 text-left ${
                  active
                    ? 'bg-[var(--color-surface-strong)]'
                    : 'hover:bg-[var(--color-surface-strong)]/60'
                }`}
              >
                <span
                  className={`mt-[5px] h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`}
                  aria-hidden="true"
                />
                <span className="min-w-0 flex-1">
                  <span
                    className={`block truncate text-[13px] leading-[1.4] ${
                      active ? 'font-medium text-[var(--color-ink)]' : 'text-[var(--color-body)]'
                    }`}
                  >
                    {session.title}
                  </span>
                  <span className={`mt-0.5 block text-[11px] ${meta.textClass}`}>{meta.label}</span>
                </span>
              </button>
            );
          })}
        </div>
      </div>

      {/* 底部：模型选择器 + 沙箱 chip */}
      <div className="space-y-2 border-t border-[var(--color-hairline)] p-3">
        <label className="flex items-center gap-2">
          <Cpu size={14} className="shrink-0 text-[var(--color-muted)]" />
          <select
            value={model}
            onChange={(e) => onModelChange(e.target.value)}
            aria-label="模型选择"
            className="wb-row w-full cursor-pointer rounded-lg border border-[var(--color-hairline)] bg-[var(--color-surface-card)] px-2 text-[12.5px] text-[var(--color-ink)] outline-none"
          >
            <option value="auto">Auto · 智能路由</option>
            <option value="nano-runner-large">nano-runner-large</option>
            <option value="nano-runner-fast">nano-runner-fast</option>
          </select>
        </label>
        <div className="flex items-start gap-2 rounded-lg bg-[var(--color-surface-strong)] px-2.5 py-2">
          <ShieldCheck size={14} className="mt-0.5 shrink-0 text-[var(--color-muted)]" />
          <p className="text-[11.5px] leading-[1.5] text-[var(--color-muted)]">
            沙箱：{sandbox.runtime} · {sandbox.rootFs}
            {sandbox.network ? ' · 允许网络' : ' · 无网络'}
          </p>
        </div>
        <ThemeToggle compact />
      </div>
    </aside>
  );
}
