import { useRef, useState, type KeyboardEvent } from 'react';
import {
  AlertTriangle,
  Check,
  Clock3,
  Pencil,
  ShieldAlert,
  X,
} from 'lucide-react';
import type { Approval, DecideInput, EffectSummary, GrantScope } from '../../workbench/types';
import { GRANT_SCOPE_LABEL, RISK_META, formatClock } from '../../workbench/meta';

interface ApprovalCardProps {
  approval: Approval;
  principal: string;
  onDecide: (input: DecideInput) => void;
  busy?: boolean;
  /** 面板跳转高亮（命令面板 ↵ 打开时） */
  highlighted?: boolean;
}

const GRANT_OPTIONS: GrantScope[] = ['this_turn', 'session', 'permanent'];

/** effects 清单：null 显式渲染为「无」 */
function EffectsList({ effects }: { effects: EffectSummary }) {
  const rows: Array<[string, string | null]> = [
    ['读', effects.read],
    ['写', effects.write],
    ['执行', effects.execute],
    ['网络', effects.network],
  ];
  return (
    <ul className="grid grid-cols-1 gap-x-6 gap-y-1.5 sm:grid-cols-2">
      {rows.map(([label, value]) => (
        <li key={label} className="flex items-baseline gap-1.5 text-[12.5px] leading-[1.5]">
          <span className="w-8 shrink-0 text-[var(--color-muted)]">{label}</span>
          <span className="min-w-0 flex-1 text-[var(--color-body)]">
            {value ?? <span className="text-[var(--color-muted)]">无</span>}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** 暗色 diff 预览：机器区在明暗主题下保持深色 */
function DiffPreview({ approval }: { approval: Approval }) {
  if (approval.diff.length === 0) {
    return (
      <div className="wb-machine px-4 py-3 text-[12px] text-[#a09d96]">
        无文件变更 · 该命令仅执行，不改写工作区文件
      </div>
    );
  }
  return (
    <div className="wb-machine overflow-x-auto py-2">
      <div className="wb-mono min-w-max text-[12px] leading-[1.6]">
        {approval.diff.map((line, index) => {
          const rowClass =
            line.kind === 'added'
              ? 'bg-[#1f8a65]/20 text-[#9ce5d6]'
              : line.kind === 'removed'
                ? 'bg-[#cf2d56]/20 text-[#f4b6b6]'
                : 'text-[#f2f0ea]';
          const gutter = line.kind === 'added' ? '+' : line.kind === 'removed' ? '-' : ' ';
          return (
            <div key={`${index}-${line.kind}`} className={`flex items-start gap-3 px-4 py-1 ${rowClass}`}>
              <span className="w-4 shrink-0 select-none text-[#6e6c64]">{gutter}</span>
              <span className="whitespace-pre-wrap break-words">{line.text}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** 审批卡固定顺序：风险徽标 → mono 精确命令 → effects → 暗色 diff → grant 范围 → 操作 */
export function ApprovalCard({
  approval,
  principal,
  onDecide,
  busy = false,
  highlighted = false,
}: ApprovalCardProps) {
  const [scope, setScope] = useState<GrantScope>('this_turn');
  const [confirmPermanent, setConfirmPermanent] = useState(false);
  const [editing, setEditing] = useState(false);
  const [editedCommand, setEditedCommand] = useState(approval.command);
  const [focused, setFocused] = useState(false);
  const editInputRef = useRef<HTMLTextAreaElement>(null);

  const decided = approval.status !== 'pending';
  const riskMeta = RISK_META[approval.risk];

  const approveWithScope = (target: GrantScope, command?: string) => {
    if (target === 'permanent' && !confirmPermanent) {
      setConfirmPermanent(true);
      return;
    }
    onDecide({
      approval_id: approval.approval_id,
      decision: 'allow',
      scope: target,
      edited_command: command,
      principal,
    });
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    // a / d 仅在审批卡聚焦且显示快捷键提示时生效，禁止全局触发
    if (!focused || decided || editing || busy) return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const target = event.target as HTMLElement;
    if (target !== event.currentTarget) return;
    if (event.key === 'a') {
      event.preventDefault();
      approveWithScope(scope);
    } else if (event.key === 'd') {
      event.preventDefault();
      onDecide({
        approval_id: approval.approval_id,
        decision: 'deny',
        scope,
        principal,
      });
    }
  };

  /* 决定后：折叠为一行回执（决定、范围、principal、时间） */
  if (decided) {
    const allowed = approval.status === 'approved';
    return (
      <div className="wb-card px-3.5 py-2.5" data-approval-receipt={approval.approval_id}>
        <div className="wb-row flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px]">
          <span
            className={`inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 font-medium ${
              allowed
                ? 'bg-[var(--color-success)]/12 text-[var(--color-success)]'
                : 'bg-[var(--color-error)]/12 text-[var(--color-error)]'
            }`}
          >
            {allowed ? <Check size={11} /> : <X size={11} />}
            {allowed ? '已批准' : '已拒绝'}
          </span>
          {allowed && approval.decided_scope ? (
            <span className="text-[var(--color-muted)]">
              范围 <span className="text-[var(--color-body)]">{GRANT_SCOPE_LABEL[approval.decided_scope]}</span>
            </span>
          ) : null}
          <span className="wb-mono text-[11.5px] text-[var(--color-muted)]">{approval.decided_by}</span>
          <span className="wb-mono ml-auto text-[11.5px] text-[var(--color-muted)]">
            {approval.decided_at ? `${formatClock(approval.decided_at)} UTC` : ''}
          </span>
        </div>
        {approval.decided_note ? (
          <p className="mt-1 text-[11.5px] text-[var(--color-warning)]">{approval.decided_note}</p>
        ) : null}
      </div>
    );
  }

  return (
    <div
      tabIndex={0}
      data-approval-id={approval.approval_id}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      onKeyDown={handleKeyDown}
      className={`wb-card-strong outline-none focus-visible:outline-2 focus-visible:outline-[var(--color-ink)] ${
        highlighted ? 'ring-2 ring-[var(--color-ink)]' : ''
      }`}
      aria-label={`审批 ${approval.command}`}
    >
      <div className="p-4">
        {/* 1. 风险徽标 */}
        <div className="flex items-center gap-2">
          <span
            className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[11.5px] font-semibold ${riskMeta.badgeClass}`}
          >
            <ShieldAlert size={12} />
            {riskMeta.label}
          </span>
          <span className="wb-mono text-[11px] text-[var(--color-muted)]">{approval.execution_id}</span>
          <span className="wb-mono ml-auto text-[11px] text-[var(--color-muted)]">
            {formatClock(approval.created_at)}
          </span>
        </div>

        {/* 2. mono 精确命令（不转述） */}
        <div className="wb-machine mt-3 flex items-start gap-2.5 px-3.5 py-2.5">
          <AlertTriangle size={14} className="mt-0.5 shrink-0 text-[#d19a3a]" />
          <code className="wb-mono min-w-0 flex-1 break-all text-[13px] leading-[1.6] text-[#f2f0ea]">
            {editing ? null : approval.command}
          </code>
        </div>

        {editing ? (
          <div className="mt-3 rounded-lg border border-[var(--color-hairline-strong)] bg-[var(--color-surface-soft)] p-3">
            <label className="block text-[12px] font-medium text-[var(--color-ink)]">
              编辑命令参数
            </label>
            <textarea
              ref={editInputRef}
              value={editedCommand}
              onChange={(e) => setEditedCommand(e.target.value)}
              rows={2}
              className="editorial-input wb-mono mt-2 w-full resize-y px-3 py-2 text-[12.5px]"
            />
            <p className="mt-2 text-[12px] leading-[1.5] text-[var(--color-warning)]">
              参数已修改：提交后将按新命令重新评估策略（重新进入审批门禁）。
            </p>
            <div className="mt-2.5 flex items-center gap-2">
              <button
                type="button"
                disabled={!editedCommand.trim() || busy}
                onClick={() => {
                  setEditing(false);
                  approveWithScope(scope, editedCommand.trim());
                }}
                className="wb-btn-approve wb-row cursor-pointer px-3.5 text-[12.5px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
              >
                提交重评估
              </button>
              <button
                type="button"
                onClick={() => {
                  setEditing(false);
                  setEditedCommand(approval.command);
                }}
                className="wb-row cursor-pointer rounded-lg px-2.5 text-[12.5px] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
              >
                取消
              </button>
            </div>
          </div>
        ) : null}

        {/* 3. effects 清单 */}
        <div className="mt-3">
          <p className="caption-uppercase text-[10px] text-[var(--color-muted)]">Effects</p>
          <div className="mt-1.5">
            <EffectsList effects={approval.effects} />
          </div>
        </div>

        {/* 4. 暗色 diff 预览 */}
        {approval.diff.length > 0 ? (
          <div className="mt-3">
            <p className="caption-uppercase text-[10px] text-[var(--color-muted)]">Diff 预览</p>
            <div className="mt-1.5">
              <DiffPreview approval={approval} />
            </div>
          </div>
        ) : null}

        {/* 5. grant 范围（默认本次；永久需二次确认） */}
        <fieldset className="mt-3">
          <legend className="caption-uppercase text-[10px] text-[var(--color-muted)]">
            Grant 范围
          </legend>
          <div className="mt-1.5 flex flex-col gap-1">
            {GRANT_OPTIONS.map((option) => (
              <label
                key={option}
                className={`wb-row flex cursor-pointer items-center gap-2.5 rounded-lg border px-3 ${
                  scope === option
                    ? 'border-[var(--color-ink)] bg-[var(--color-surface-soft)] text-[var(--color-ink)]'
                    : 'border-[var(--color-hairline)] text-[var(--color-body)]'
                }`}
              >
                <input
                  type="radio"
                  name={`grant-scope-${approval.approval_id}`}
                  checked={scope === option}
                  onChange={() => {
                    setScope(option);
                    if (option !== 'permanent') setConfirmPermanent(false);
                  }}
                  className="h-3.5 w-3.5 accent-[var(--color-ink)]"
                />
                <span className="text-[12.5px]">{GRANT_SCOPE_LABEL[option]}</span>
                {option === 'permanent' ? (
                  <span className="text-[11px] text-[var(--color-warning)]">需二次确认</span>
                ) : null}
              </label>
            ))}
          </div>
        </fieldset>

        {confirmPermanent && scope === 'permanent' ? (
          <div className="mt-2.5 flex flex-wrap items-center gap-2 rounded-lg border border-[var(--color-warning)]/50 bg-[var(--color-warning)]/8 px-3 py-2.5">
            <Clock3 size={14} className="shrink-0 text-[var(--color-warning)]" />
            <p className="min-w-0 flex-1 text-[12px] leading-[1.5] text-[var(--color-ink)]">
              永久授权将写入项目策略文件，对所有会话生效。确认永久授权？
            </p>
            <button
              type="button"
              onClick={() => {
                setConfirmPermanent(false);
                approveWithScope('permanent');
              }}
              disabled={busy}
              className="wb-btn-approve wb-row cursor-pointer px-3 text-[12px] font-medium disabled:opacity-50"
            >
              确认永久
            </button>
            <button
              type="button"
              onClick={() => setConfirmPermanent(false)}
              className="wb-row cursor-pointer rounded-lg px-2 text-[12px] text-[var(--color-muted)] hover:text-[var(--color-ink)]"
            >
              取消
            </button>
          </div>
        ) : null}

        {/* 6. 批准（墨色实心）/ 拒绝（红描边）/ 编辑后批准 */}
        <div className="mt-3.5 flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={busy || editing}
            onClick={() => approveWithScope(scope)}
            className="wb-btn-approve wb-row flex cursor-pointer items-center gap-1.5 px-4 text-[12.5px] font-semibold disabled:cursor-not-allowed disabled:opacity-50"
          >
            <Check size={13} />
            批准
          </button>
          <button
            type="button"
            disabled={busy || editing}
            onClick={() =>
              onDecide({ approval_id: approval.approval_id, decision: 'deny', scope, principal })
            }
            className="wb-btn-deny wb-row cursor-pointer px-4 text-[12.5px] font-semibold disabled:cursor-not-allowed disabled:opacity-50"
          >
            拒绝
          </button>
          <button
            type="button"
            disabled={busy || editing}
            onClick={() => {
              setEditing(true);
              requestAnimationFrame(() => editInputRef.current?.focus());
            }}
            className="wb-row flex cursor-pointer items-center gap-1.5 rounded-lg border border-[var(--color-hairline-strong)] px-3 text-[12.5px] text-[var(--color-ink)] hover:bg-[var(--color-surface-soft)] disabled:opacity-50"
          >
            <Pencil size={12} />
            编辑后批准
          </button>

          {focused ? (
            <span className="wb-mono ml-auto text-[11px] text-[var(--color-muted)]">
              a 批准 · d 拒绝
            </span>
          ) : null}
        </div>
      </div>
    </div>
  );
}

