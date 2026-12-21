import { useCallback, useEffect, useMemo, useState } from 'react';
import { Inbox, Menu, PanelRightOpen, X } from 'lucide-react';
import { createWorkbenchAdapter } from '../workbench/mockAdapter';
import type { WorkbenchActions } from '../workbench/types';
import { useWorkbenchSnapshot } from '../workbench/useWorkbench';
import type { SandboxBoundary } from '../workbench/types';
import { CommandPalette, type WorkbenchView } from '../components/workbench/CommandPalette';
import { LeftRail } from '../components/workbench/LeftRail';
import { TranscriptView } from '../components/workbench/TranscriptView';
import { RightPanel } from '../components/workbench/RightPanel';
import { AuditView } from '../components/workbench/AuditView';
import { InboxView } from '../components/workbench/InboxView';
import { AutomationView } from '../components/workbench/AutomationView';
import { SettingsView } from '../components/workbench/SettingsView';
import { SESSION_STATUS_META } from '../workbench/meta';
import { SpikeMark } from '../components/SpikeMark';

/** 路由约定：#/ → 会话；#/inbox /#/automation /#/audit /#/settings；#/eval-a2ui-demo → 验证台 */
export function routeToView(route: string): WorkbenchView {
  switch (route) {
    case '/inbox':
      return 'inbox';
    case '/automation':
      return 'automation';
    case '/audit':
      return 'audit';
    case '/settings':
      return 'settings';
    default:
      return 'sessions';
  }
}

export function viewToRoute(view: WorkbenchView): string {
  return view === 'sessions' ? '/' : `/${view}`;
}

const SANDBOX: SandboxBoundary = {
  runtime: 'Docker',
  rootFs: '只读根目录',
  network: false,
};

interface WorkbenchPageProps {
  route: string;
  principal: string;
  onPrincipalChange: (value: string) => void;
}

export function WorkbenchPage({ route, principal, onPrincipalChange }: WorkbenchPageProps) {
  const adapter = useMemo(() => createWorkbenchAdapter('mock'), []);
  const state = useWorkbenchSnapshot(adapter);
  const view = routeToView(route);

  const [busy, setBusy] = useState(false);
  const [model, setModel] = useState('auto');
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [leftDrawer, setLeftDrawer] = useState(false);
  const [rightDrawer, setRightDrawer] = useState(false);
  const [highlightedApprovalId, setHighlightedApprovalId] = useState<string | null>(null);

  /* 带 busy 状态的 actions 代理：界面层统一从这里调 adapter */
  const actions = useMemo<WorkbenchActions>(
    () => ({
      selectSession: (id) => adapter.selectSession(id),
      sendMessage: async (input) => {
        setBusy(true);
        try {
          await adapter.sendMessage(input);
        } finally {
          setBusy(false);
        }
      },
      decide: async (input) => {
        setBusy(true);
        try {
          await adapter.decide(input);
        } finally {
          setBusy(false);
        }
      },
      submitA2ui: async (input) => {
        setBusy(true);
        try {
          await adapter.submitA2ui(input);
        } finally {
          setBusy(false);
        }
      },
    }),
    [adapter],
  );

  const selectedSession = useMemo(
    () =>
      state.sessions.find((s) => s.session_id === state.selected_session_id) ??
      state.sessions[0],
    [state.sessions, state.selected_session_id],
  );
  const transcript = state.transcripts[selectedSession.session_id] ?? null;
  const inboxCount = state.approvals.filter((a) => a.status === 'pending').length;

  const navigate = useCallback((next: WorkbenchView) => {
    window.location.hash = `#${viewToRoute(next)}`;
    setLeftDrawer(false);
  }, []);

  /* ⌘K / Ctrl+K 打开命令面板 */
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setPaletteOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  /* 审批决定后清除高亮 */
  useEffect(() => {
    if (!highlightedApprovalId) return;
    const target = state.approvals.find((a) => a.approval_id === highlightedApprovalId);
    if (target && target.status !== 'pending') setHighlightedApprovalId(null);
  }, [state.approvals, highlightedApprovalId]);

  const openApprovalFromPalette = useCallback(
    (approvalId: string) => {
      const approval = state.approvals.find((a) => a.approval_id === approvalId);
      if (!approval) return;
      if (approval.session_id !== state.selected_session_id) {
        adapter.selectSession(approval.session_id);
      }
      navigate('inbox');
      setHighlightedApprovalId(approvalId);
    },
    [adapter, navigate, state.approvals, state.selected_session_id],
  );

  const rightPanel = (
    <RightPanel
      approvals={state.approvals.filter((a) => a.session_id === selectedSession.session_id)}
      audit={state.audit}
      usage={state.usage[selectedSession.session_id]}
      principal={principal}
      busy={busy}
      actions={actions}
      highlightedApprovalId={highlightedApprovalId}
    />
  );

  const mainContent = (() => {
    switch (view) {
      case 'inbox':
        return (
          <InboxView
            approvals={state.approvals}
            actions={actions}
            principal={principal}
            busy={busy}
            highlightedApprovalId={highlightedApprovalId}
          />
        );
      case 'automation':
        return <AutomationView />;
      case 'audit':
        return <AuditView audit={state.audit} trace={state.trace} evalRows={state.evalRows} />;
      case 'settings':
        return (
          <SettingsView
            principal={principal}
            onPrincipalChange={onPrincipalChange}
            sandbox={SANDBOX}
          />
        );
      case 'sessions':
      default:
        return transcript ? (
          <TranscriptView
            session={selectedSession}
            transcript={transcript}
            actions={actions}
            principal={principal}
            busy={busy}
          />
        ) : null;
    }
  })();

  return (
    <div className="wb-app flex h-screen w-full overflow-hidden">
      {/* 桌面左栏 */}
      <div className="hidden lg:flex">
        <LeftRail
          sessions={state.sessions}
          selectedSessionId={selectedSession.session_id}
          onSelectSession={(id) => {
            adapter.selectSession(id);
            navigate('sessions');
          }}
          view={view}
          onNavigate={navigate}
          inboxCount={inboxCount}
          model={model}
          sandbox={SANDBOX}
          onModelChange={setModel}
        />
      </div>

      {/* <720px：左栏抽屉 */}
      {leftDrawer ? (
        <div className="fixed inset-0 z-40 lg:hidden">
          <div
            className="absolute inset-0 bg-black/30"
            onClick={() => setLeftDrawer(false)}
            aria-hidden="true"
          />
          <div className="absolute left-0 top-0 bottom-0 w-64">
            <LeftRail
              sessions={state.sessions}
              selectedSessionId={selectedSession.session_id}
              onSelectSession={(id) => {
                adapter.selectSession(id);
                setLeftDrawer(false);
                navigate('sessions');
              }}
              view={view}
              onNavigate={navigate}
              inboxCount={inboxCount}
              model={model}
              sandbox={SANDBOX}
              onModelChange={setModel}
            />
          </div>
        </div>
      ) : null}

      {/* 中栏 */}
      <div className="flex min-w-0 flex-1 flex-col">
        {/* 移动端顶栏（<720px 显示，含菜单按钮） */}
        <div className="flex items-center gap-2 border-b border-[var(--color-hairline)] bg-[var(--color-canvas-soft)] px-3 py-2 lg:hidden">
          <button
            type="button"
            aria-label="打开导航"
            onClick={() => setLeftDrawer(true)}
            className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-lg text-[var(--color-ink)] hover:bg-[var(--color-surface-strong)]"
          >
            <Menu size={17} />
          </button>
          <SpikeMark size={16} className="text-[var(--color-ink)]" />
          <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-[var(--color-ink)]">
            {view === 'sessions' ? selectedSession.title : 'nano-agent 工作台'}
          </span>
          {inboxCount > 0 ? (
            <span className="wb-waiting-badge px-1.5 py-0.5 text-[11px] font-semibold tabular-nums">
              {inboxCount}
            </span>
          ) : null}
          {view === 'sessions' ? (
            <button
              type="button"
              onClick={() => setRightDrawer(true)}
              aria-label={`打开审批与详情（${inboxCount} 等待批准）`}
              className="wb-btn-approve flex h-8 items-center gap-1.5 px-2.5 text-[12px] font-semibold"
            >
              <PanelRightOpen size={14} />
              审批
              {inboxCount > 0 ? (
                <span className="rounded-full bg-[var(--color-warning)] px-1.5 py-0.5 text-[10.5px] font-bold text-[var(--color-canvas)]">
                  {inboxCount}
                </span>
              ) : null}
            </button>
          ) : null}
        </div>

        <main className="min-h-0 flex-1">{mainContent}</main>
      </div>

      {/* 桌面右栏（≥1024px，会话/收件箱视图显示） */}
      {view === 'sessions' || view === 'inbox' ? (
        <div className="hidden lg:flex">
          <div className="w-[348px]">{rightPanel}</div>
        </div>
      ) : null}

      {/* <1024px：右栏变底部抽屉，入口在移动端顶栏 */}
      {view === 'sessions' && transcript ? (
        <div className="lg:hidden">
          {rightDrawer ? (
            <div className="fixed inset-0 z-40 lg:hidden">
              <div
                className="absolute inset-0 bg-black/30"
                onClick={() => setRightDrawer(false)}
                aria-hidden="true"
              />
              <div
                role="dialog"
                aria-label="审批与详情"
                className="absolute bottom-0 left-0 right-0 flex max-h-[76vh] flex-col rounded-t-xl border border-[var(--color-hairline)] bg-[var(--color-canvas-soft)]"
              >
                <div className="flex items-center gap-2 border-b border-[var(--color-hairline)] px-4 py-2.5">
                  <span className="text-[13px] font-semibold text-[var(--color-ink)]">
                    审批与详情
                  </span>
                  <span
                    className={`inline-flex items-center gap-1.5 text-[11.5px] ${SESSION_STATUS_META[selectedSession.status].textClass}`}
                  >
                    <span
                      className={`h-1.5 w-1.5 rounded-full ${SESSION_STATUS_META[selectedSession.status].dotClass}`}
                    />
                    {SESSION_STATUS_META[selectedSession.status].label}
                  </span>
                  <button
                    type="button"
                    aria-label="关闭"
                    onClick={() => setRightDrawer(false)}
                    className="ml-auto flex h-8 w-8 cursor-pointer items-center justify-center rounded-lg text-[var(--color-muted)] hover:bg-[var(--color-surface-strong)] hover:text-[var(--color-ink)]"
                  >
                    <X size={16} />
                  </button>
                </div>
                <div className="min-h-0 flex-1 overflow-y-auto">{rightPanel}</div>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {/* 窄屏（<1024px）非会话视图的收件箱快捷入口 */}
      {view !== 'sessions' && view !== 'inbox' && inboxCount > 0 ? (
        <button
          type="button"
          onClick={() => navigate('inbox')}
          aria-label="前往收件箱处理等待批准"
          className="wb-btn-approve fixed bottom-6 right-4 z-30 flex h-11 items-center gap-2 px-4 text-[13px] font-semibold lg:hidden"
        >
          <Inbox size={15} />
          收件箱
          <span className="rounded-full bg-[var(--color-warning)] px-1.5 py-0.5 text-[11px] font-bold text-[var(--color-canvas)]">
            {inboxCount}
          </span>
        </button>
      ) : null}

      <CommandPalette
        open={paletteOpen}
        approvals={state.approvals}
        sessions={state.sessions}
        onClose={() => setPaletteOpen(false)}
        onOpenApproval={openApprovalFromPalette}
        onOpenSession={(id) => {
          adapter.selectSession(id);
          navigate('sessions');
        }}
        onOpenView={navigate}
      />
    </div>
  );
}
