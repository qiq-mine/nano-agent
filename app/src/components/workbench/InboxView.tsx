import { useState } from 'react';
import { Inbox } from 'lucide-react';
import type { Approval, WorkbenchActions } from '../../workbench/types';
import { ApprovalCard } from './ApprovalCard';

interface InboxViewProps {
  approvals: Approval[];
  actions: WorkbenchActions;
  principal: string;
  busy: boolean;
  highlightedApprovalId: string | null;
}

/** 收件箱：等待批准列表（完整审批卡）+ 已处理回执。 */
export function InboxView({
  approvals,
  actions,
  principal,
  busy,
  highlightedApprovalId,
}: InboxViewProps) {
  const [showResolved, setShowResolved] = useState(true);
  const pending = approvals.filter((a) => a.status === 'pending');
  const resolved = approvals.filter((a) => a.status !== 'pending');

  return (
    <div className="wb-scroll h-full min-h-0 overflow-y-auto px-5 py-4">
      <div className="mx-auto flex max-w-[780px] flex-col gap-3">
        <header className="wb-row flex items-center gap-2">
          <Inbox size={16} className="text-[var(--color-muted)]" />
          <h1 className="text-[15px] font-semibold text-[var(--color-ink)]">收件箱</h1>
          {pending.length > 0 ? (
            <span className="wb-waiting-badge px-2 py-0.5 text-[11.5px] font-semibold tabular-nums">
              {pending.length} 等待批准
            </span>
          ) : null}
          <span className="rounded-full border border-[var(--color-hairline)] px-2 py-0.5 text-[11px] text-[var(--color-muted)]">
            示例数据
          </span>
          {resolved.length > 0 ? (
            <button
              type="button"
              onClick={() => setShowResolved((v) => !v)}
              className="ml-auto cursor-pointer text-[12px] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
            >
              {showResolved ? '隐藏已处理' : `显示已处理（${resolved.length}）`}
            </button>
          ) : null}
        </header>

        {pending.length === 0 ? (
          <div className="wb-card px-4 py-8 text-center text-[13px] text-[var(--color-muted)]">
            收件箱清空：没有等待批准的执行请求。
          </div>
        ) : null}

        {pending.map((approval) => (
          <ApprovalCard
            key={approval.approval_id}
            approval={approval}
            principal={principal}
            onDecide={(input) => {
              void actions.decide(input);
            }}
            busy={busy}
            highlighted={highlightedApprovalId === approval.approval_id}
          />
        ))}

        {showResolved
          ? resolved.map((approval) => (
              <ApprovalCard
                key={approval.approval_id}
                approval={approval}
                principal={principal}
                onDecide={() => {}}
              />
            ))
          : null}
      </div>
    </div>
  );
}
