import { useEffect, useMemo, useRef, useState } from 'react';
import { CornerDownLeft, Inbox, ListFilter, MessageSquare, Search } from 'lucide-react';
import type { Approval, Session } from '../../workbench/types';

export type WorkbenchView = 'sessions' | 'inbox' | 'automation' | 'audit' | 'settings';

interface PaletteApprovalItem {
  kind: 'approval';
  approval_id: string;
  tool: string;
  command: string;
  execution_id: string;
  risk: string;
  resolved: boolean;
}

interface PaletteSessionItem {
  kind: 'session';
  session_id: string;
  title: string;
}

interface PaletteViewItem {
  kind: 'view';
  view: WorkbenchView;
  label: string;
}

type PaletteItem = PaletteApprovalItem | PaletteSessionItem | PaletteViewItem;

interface CommandPaletteProps {
  open: boolean;
  approvals: Approval[];
  sessions: Session[];
  onClose: () => void;
  onOpenApproval: (approvalId: string) => void;
  onOpenSession: (sessionId: string) => void;
  onOpenView: (view: WorkbenchView) => void;
}

/**
 * ⌘K 命令面板：可按工具名 / execution_id 搜索审批；j/k 列表移动、↵ 打开。
 */
export function CommandPalette({
  open,
  approvals,
  sessions,
  onClose,
  onOpenApproval,
  onOpenSession,
  onOpenView,
}: CommandPaletteProps) {
  const [query, setQuery] = useState('');
  const [cursor, setCursor] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const items = useMemo<PaletteItem[]>(() => {
    const approvalItems: PaletteItem[] = approvals.map((a) => ({
      kind: 'approval' as const,
      approval_id: a.approval_id,
      tool: a.tool,
      command: a.command,
      execution_id: a.execution_id,
      risk: a.risk,
      resolved: a.status !== 'pending',
    }));
    const sessionItems: PaletteItem[] = sessions.map((s) => ({
      kind: 'session' as const,
      session_id: s.session_id,
      title: s.title,
    }));
    const viewItems: PaletteItem[] = (
      [
        ['inbox', '收件箱 · 等待批准'],
        ['audit', '审计 · 账本 / Trace / Eval'],
        ['automation', '自动化'],
        ['settings', '设置'],
        ['sessions', '会话'],
      ] as Array<[WorkbenchView, string]>
    ).map(([view, label]) => ({ kind: 'view' as const, view, label }));
    return [...approvalItems, ...sessionItems, ...viewItems];
  }, [approvals, sessions]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return items;
    return items.filter((item) => {
      if (item.kind === 'approval') {
        return (
          item.tool.toLowerCase().includes(q) ||
          item.command.toLowerCase().includes(q) ||
          item.execution_id.toLowerCase().includes(q)
        );
      }
      if (item.kind === 'session') return item.title.toLowerCase().includes(q);
      return item.label.toLowerCase().includes(q) || item.view.includes(q);
    });
  }, [items, query]);

  useEffect(() => {
    if (open) {
      setQuery('');
      setCursor(0);
      requestAnimationFrame(() => inputRef.current?.focus());
    }
  }, [open]);

  useEffect(() => {
    setCursor((c) => Math.min(c, Math.max(filtered.length - 1, 0)));
  }, [filtered.length]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key === 'j' || event.key === 'ArrowDown') {
        event.preventDefault();
        setCursor((c) => Math.min(c + 1, filtered.length - 1));
        return;
      }
      if (event.key === 'k' || event.key === 'ArrowUp') {
        event.preventDefault();
        setCursor((c) => Math.max(c - 1, 0));
        return;
      }
      if (event.key === 'Enter') {
        event.preventDefault();
        const item = filtered[cursor];
        if (!item) return;
        if (item.kind === 'approval') onOpenApproval(item.approval_id);
        else if (item.kind === 'session') onOpenSession(item.session_id);
        else onOpenView(item.view);
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, filtered, cursor, onClose, onOpenApproval, onOpenSession, onOpenView]);

  useEffect(() => {
    const el = listRef.current?.children[cursor] as HTMLElement | undefined;
    el?.scrollIntoView({ block: 'nearest' });
  }, [cursor]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/25 px-4 pt-[12vh]"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="命令面板"
        className="wb-card w-full max-w-[560px] overflow-hidden"
      >
        <div className="flex items-center gap-2.5 border-b border-[var(--color-hairline)] px-4">
          <Search size={15} className="shrink-0 text-[var(--color-muted)]" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜索审批（工具名 / execution_id）、会话或跳转…"
            className="wb-row w-full bg-transparent text-[13.5px] text-[var(--color-ink)] outline-none placeholder:text-[var(--color-muted-soft)]"
          />
        </div>

        <div ref={listRef} className="wb-scroll max-h-[46vh] overflow-y-auto p-1.5">
          {filtered.length === 0 ? (
            <div className="px-3 py-6 text-center text-[13px] text-[var(--color-muted)]">
              没有匹配结果
            </div>
          ) : (
            filtered.map((item, index) => {
              const active = index === cursor;
              const icon =
                item.kind === 'approval' ? (
                  <ListFilter size={14} className="text-[var(--color-warning)]" />
                ) : item.kind === 'session' ? (
                  <MessageSquare size={14} className="text-[var(--color-muted)]" />
                ) : (
                  <Inbox size={14} className="text-[var(--color-muted)]" />
                );
              return (
                <button
                  key={
                    item.kind === 'approval'
                      ? `pa-${item.approval_id}`
                      : item.kind === 'session'
                        ? `ps-${item.session_id}`
                        : `pv-${item.view}`
                  }
                  type="button"
                  onMouseEnter={() => setCursor(index)}
                  onClick={() => {
                    if (item.kind === 'approval') onOpenApproval(item.approval_id);
                    else if (item.kind === 'session') onOpenSession(item.session_id);
                    else onOpenView(item.view);
                    onClose();
                  }}
                  className={`wb-row flex w-full cursor-pointer items-center gap-2.5 rounded-lg px-3 text-left ${
                    active ? 'bg-[var(--color-surface-strong)] text-[var(--color-ink)]' : 'text-[var(--color-body)]'
                  }`}
                >
                  {icon}
                  {item.kind === 'approval' ? (
                    <span className="min-w-0 flex-1 truncate">
                      <span className="wb-mono text-[12.5px]">{item.command}</span>
                      <span className="ml-2 text-[11px] text-[var(--color-muted)]">
                        {item.tool} · {item.execution_id}
                        {item.resolved ? ' · 已处理' : ''}
                      </span>
                    </span>
                  ) : item.kind === 'session' ? (
                    <span className="min-w-0 flex-1 truncate text-[13px]">{item.title}</span>
                  ) : (
                    <span className="min-w-0 flex-1 truncate text-[13px]">{item.label}</span>
                  )}
                  {active ? (
                    <CornerDownLeft size={12} className="shrink-0 text-[var(--color-muted)]" />
                  ) : null}
                </button>
              );
            })
          )}
        </div>

        <div className="flex items-center gap-3 border-t border-[var(--color-hairline)] px-4 py-2 text-[11px] text-[var(--color-muted)]">
          <span>j / k 移动</span>
          <span>↵ 打开</span>
          <span>esc 关闭</span>
          <span className="ml-auto">示例数据</span>
        </div>
      </div>
    </div>
  );
}
