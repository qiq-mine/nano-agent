import { History, Layers } from 'lucide-react';
import type { Approval, AuditEntry, Usage, WorkbenchActions } from '../../workbench/types';
import { DECISION_META, formatDuration, formatTokens, formatClock } from '../../workbench/meta';
import { ApprovalCard } from './ApprovalCard';

interface RightPanelProps {
  approvals: Approval[];
  audit: AuditEntry[];
  usage: Usage | undefined;
  principal: string;
  busy: boolean;
  actions: WorkbenchActions;
  highlightedApprovalId: string | null;
}

/** 右栏 348px：审批卡 + 审计时间线摘要 + 用量。 */
export function RightPanel({
  approvals,
  audit,
  usage,
  principal,
  busy,
  actions,
  highlightedApprovalId,
}: RightPanelProps) {
  const pending = approvals.filter((a) => a.status === 'pending');
  const decided = approvals.filter((a) => a.status !== 'pending');
  const current = pending[0] ?? null;

  return (
    <div className="wb-scroll flex h-full min-h-0 flex-col gap-4 overflow-y-auto border-l border-[var(--color-hairline)] bg-[var(--color-canvas-soft)] p-4">
      {/* 审批卡 */}
      <section aria-label="审批" className="flex flex-col gap-3">
        <div className="wb-row flex items-center gap-2">
          <Layers size={14} className="text-[var(--color-muted)]" />
          <h2 className="caption-uppercase text-[10px] text-[var(--color-muted)]">审批</h2>
          {pending.length > 1 ? (
            <span className="wb-waiting-badge px-1.5 py-0.5 text-[11px] font-semibold tabular-nums">
              {pending.length}
            </span>
          ) : null}
        </div>

        {current ? (
          <ApprovalCard
            approval={current}
            principal={principal}
            onDecide={(input) => {
              void actions.decide(input);
            }}
            busy={busy}
            highlighted={highlightedApprovalId === current.approval_id}
          />
        ) : (
          <p className="text-[12.5px] text-[var(--color-muted)]">当前会话没有待审批项。</p>
        )}

        {decided.length > 0 ? (
          <div className="flex flex-col gap-2">
            {decided.slice(-3).map((approval) => (
              <ApprovalCard
                key={approval.approval_id}
                approval={approval}
                principal={principal}
                onDecide={() => {}}
              />
            ))}
          </div>
        ) : null}
      </section>

      {/* 审计时间线摘要 */}
      <section aria-label="审计时间线摘要" className="wb-card px-3.5 py-3">
        <div className="wb-row flex items-center gap-2">
          <History size={14} className="text-[var(--color-muted)]" />
          <h2 className="caption-uppercase text-[10px] text-[var(--color-muted)]">审计时间线</h2>
        </div>
        <ul className="mt-2 flex flex-col">
          {audit.slice(-5).reverse().map((entry) => {
            const meta = DECISION_META[entry.decision];
            return (
              <li key={entry.event_id} className="wb-row flex items-center gap-2.5 text-[12px]">
                <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${meta.dotClass}`} aria-hidden="true" />
                <span className={`w-9 shrink-0 font-medium ${meta.textClass}`}>{meta.label}</span>
                <code className="wb-mono min-w-0 flex-1 truncate text-[11.5px] text-[var(--color-ink)]">
                  {entry.tool}
                </code>
                <span className="wb-mono shrink-0 text-[10.5px] text-[var(--color-muted)]">
                  {formatClock(entry.ts)}
                </span>
              </li>
            );
          })}
        </ul>
      </section>

      {/* 用量 */}
      <section aria-label="用量" className="wb-card px-3.5 py-3">
        <h2 className="caption-uppercase text-[10px] text-[var(--color-muted)]">用量</h2>
        {usage ? (
          <dl className="mt-2 grid grid-cols-2 gap-x-4 gap-y-2 text-[12px]">
            <div>
              <dt className="text-[var(--color-muted)]">Tokens 输入</dt>
              <dd className="wb-mono mt-0.5 text-[var(--color-ink)]">
                {formatTokens(usage.input_tokens)}
              </dd>
            </div>
            <div>
              <dt className="text-[var(--color-muted)]">Tokens 输出</dt>
              <dd className="wb-mono mt-0.5 text-[var(--color-ink)]">
                {formatTokens(usage.output_tokens)}
              </dd>
            </div>
            <div>
              <dt className="text-[var(--color-muted)]">费用</dt>
              <dd className="wb-mono mt-0.5 text-[var(--color-ink)]">${usage.cost_usd.toFixed(2)}</dd>
            </div>
            <div>
              <dt className="text-[var(--color-muted)]">时长</dt>
              <dd className="wb-mono mt-0.5 text-[var(--color-ink)]">
                {formatDuration(usage.duration_ms)}
              </dd>
            </div>
          </dl>
        ) : (
          <p className="mt-2 text-[12px] text-[var(--color-muted)]">暂无用量数据。</p>
        )}
        <p className="mt-2 text-[11px] text-[var(--color-muted)]">示例数据</p>
      </section>
    </div>
  );
}
