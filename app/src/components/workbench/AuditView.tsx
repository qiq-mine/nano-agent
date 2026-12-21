import { useMemo, useState } from 'react';
import { CheckCircle2, Search, XCircle } from 'lucide-react';
import type { AuditEntry, Decision, EvalRow, TraceSpan } from '../../workbench/types';
import { DECISION_META, STAGE_META, formatDuration, formatClock } from '../../workbench/meta';

type AuditTab = 'ledger' | 'trace' | 'eval';

const TABS: Array<{ id: AuditTab; label: string }> = [
  { id: 'ledger', label: '审计账本' },
  { id: 'trace', label: 'Trace' },
  { id: 'eval', label: 'Eval' },
];

const DECISION_FILTERS: Array<{ value: Decision | 'all'; label: string }> = [
  { value: 'all', label: '全部' },
  { value: 'allow', label: '允许' },
  { value: 'ask', label: '等待批准' },
  { value: 'deny', label: '拒绝' },
];

function Th({ children }: { children: React.ReactNode }) {
  return (
    <th className="whitespace-nowrap border-b border-[var(--color-hairline)] px-3 py-2 text-left text-[11px] font-semibold uppercase tracking-[0.08em] text-[var(--color-muted)]">
      {children}
    </th>
  );
}

/** 审计视图：账本 / Trace / Eval 三个 tab 分离，不合并成单一 logs 表。 */
export function AuditView({
  audit,
  trace,
  evalRows,
}: {
  audit: AuditEntry[];
  trace: TraceSpan[];
  evalRows: EvalRow[];
}) {
  const [tab, setTab] = useState<AuditTab>('ledger');
  const [decisionFilter, setDecisionFilter] = useState<Decision | 'all'>('all');
  const [query, setQuery] = useState('');

  const filteredLedger = useMemo(() => {
    const q = query.trim().toLowerCase();
    return audit
      .filter((entry) => decisionFilter === 'all' || entry.decision === decisionFilter)
      .filter(
        (entry) =>
          !q ||
          entry.tool.toLowerCase().includes(q) ||
          entry.execution_id.toLowerCase().includes(q) ||
          entry.actor.toLowerCase().includes(q),
      )
      .slice()
      .reverse();
  }, [audit, decisionFilter, query]);

  const filteredTrace = useMemo(() => {
    const q = query.trim().toLowerCase();
    return trace.filter(
      (span) =>
        !q ||
        span.tool.toLowerCase().includes(q) ||
        span.execution_id.toLowerCase().includes(q),
    );
  }, [trace, query]);

  const filteredEval = useMemo(() => {
    const q = query.trim().toLowerCase();
    return evalRows.filter((row) => !q || row.case_id.toLowerCase().includes(q));
  }, [evalRows, query]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <header className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-[var(--color-hairline)] px-5 py-3">
        <h1 className="text-[15px] font-semibold text-[var(--color-ink)]">审计</h1>
        <span className="rounded-full border border-[var(--color-hairline)] px-2 py-0.5 text-[11px] text-[var(--color-muted)]">
          示例数据
        </span>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          <div className="inline-flex items-center gap-0.5 rounded-lg bg-[var(--color-surface-soft)] p-0.5">
            {TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                onClick={() => setTab(t.id)}
                className={`cursor-pointer rounded-md border px-3 py-1 text-[12px] font-medium ${
                  tab === t.id
                    ? 'border-[var(--color-hairline)] bg-[var(--color-surface-card)] text-[var(--color-ink)]'
                    : 'border-transparent text-[var(--color-muted)] hover:text-[var(--color-ink)]'
                }`}
              >
                {t.label}
              </button>
            ))}
          </div>
          {tab === 'ledger' ? (
            <div
              role="radiogroup"
              aria-label="decision 筛选"
              className="inline-flex items-center gap-0.5 rounded-lg bg-[var(--color-surface-soft)] p-0.5"
            >
              {DECISION_FILTERS.map((f) => (
                <button
                  key={f.value}
                  type="button"
                  onClick={() => setDecisionFilter(f.value)}
                  className={`cursor-pointer rounded-md border px-2.5 py-1 text-[11.5px] ${
                    decisionFilter === f.value
                      ? 'border-[var(--color-hairline)] bg-[var(--color-surface-card)] text-[var(--color-ink)]'
                      : 'border-transparent text-[var(--color-muted)] hover:text-[var(--color-ink)]'
                  }`}
                >
                  {f.label}
                </button>
              ))}
            </div>
          ) : null}
          <div className="flex items-center gap-2 rounded-lg border border-[var(--color-hairline)] bg-[var(--color-surface-card)] px-2.5">
            <Search size={13} className="shrink-0 text-[var(--color-muted)]" />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={tab === 'eval' ? '按 case_id 筛选…' : '按工具名 / execution_id 筛选…'}
              className="wb-row w-44 bg-transparent text-[12.5px] text-[var(--color-ink)] outline-none placeholder:text-[var(--color-muted-soft)]"
            />
          </div>
        </div>
      </header>

      <div className="wb-scroll min-h-0 flex-1 overflow-auto px-5 py-4">
        <div className="wb-card overflow-x-auto">
          {tab === 'ledger' ? (
            <table className="w-full min-w-[640px] border-collapse text-left text-[12.5px]">
              <thead>
                <tr>
                  <Th>时间</Th>
                  <Th>Actor</Th>
                  <Th>Tool</Th>
                  <Th>Decision</Th>
                  <Th>Execution ID</Th>
                  <Th>备注</Th>
                </tr>
              </thead>
              <tbody>
                {filteredLedger.map((entry) => {
                  const meta = DECISION_META[entry.decision];
                  return (
                    <tr
                      key={entry.event_id}
                      className="wb-row border-b border-[var(--color-hairline-soft)] text-[var(--color-body)] last:border-b-0 hover:bg-[var(--color-surface-soft)]"
                    >
                      <td className="wb-mono whitespace-nowrap px-3 py-1.5 text-[11.5px] text-[var(--color-muted)]">
                        {formatClock(entry.ts)}
                      </td>
                      <td className="wb-mono whitespace-nowrap px-3 py-1.5 text-[11.5px]">
                        {entry.actor}
                      </td>
                      <td className="wb-mono px-3 py-1.5 text-[var(--color-ink)]">{entry.tool}</td>
                      <td className="px-3 py-1.5">
                        <span className={`inline-flex items-center gap-1.5 font-medium ${meta.textClass}`}>
                          <span className={`h-1.5 w-1.5 rounded-full ${meta.dotClass}`} aria-hidden="true" />
                          {meta.label}
                        </span>
                      </td>
                      <td className="wb-mono whitespace-nowrap px-3 py-1.5 text-[11.5px] text-[var(--color-ink)]">
                        {entry.execution_id}
                      </td>
                      <td className="max-w-[220px] truncate px-3 py-1.5 text-[11.5px] text-[var(--color-muted)]">
                        {entry.note ?? '—'}
                      </td>
                    </tr>
                  );
                })}
                {filteredLedger.length === 0 ? (
                  <tr>
                    <td colSpan={6} className="px-3 py-6 text-center text-[12.5px] text-[var(--color-muted)]">
                      没有匹配的账本条目
                    </td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          ) : null}

          {tab === 'trace' ? (
            <table className="w-full min-w-[560px] border-collapse text-left text-[12.5px]">
              <thead>
                <tr>
                  <Th>时间</Th>
                  <Th>阶段</Th>
                  <Th>Tool</Th>
                  <Th>Execution ID</Th>
                  <Th>时长</Th>
                  <Th>状态</Th>
                </tr>
              </thead>
              <tbody>
                {filteredTrace.map((span) => {
                  const stageMeta = STAGE_META[span.stage];
                  return (
                    <tr
                      key={span.span_id}
                      className="wb-row border-b border-[var(--color-hairline-soft)] text-[var(--color-body)] last:border-b-0 hover:bg-[var(--color-surface-soft)]"
                    >
                      <td className="wb-mono whitespace-nowrap px-3 py-1.5 text-[11.5px] text-[var(--color-muted)]">
                        {formatClock(span.ts)}
                      </td>
                      <td className="px-3 py-1.5">
                        <span className={`wb-stage-pill ${stageMeta.pillClass}`}>{stageMeta.label}</span>
                      </td>
                      <td className="wb-mono px-3 py-1.5 text-[var(--color-ink)]">{span.tool}</td>
                      <td className="wb-mono whitespace-nowrap px-3 py-1.5 text-[11.5px] text-[var(--color-ink)]">
                        {span.execution_id}
                      </td>
                      <td className="wb-mono px-3 py-1.5 text-[11.5px]">{formatDuration(span.duration_ms)}</td>
                      <td className="px-3 py-1.5 text-[11.5px] font-medium">
                        {span.status === 'ok' ? (
                          <span className="text-[var(--color-success)]">正常</span>
                        ) : span.status === 'blocked' ? (
                          <span className="text-[var(--color-warning)]">等待批准</span>
                        ) : (
                          <span className="text-[var(--color-warning)]">已暂停</span>
                        )}
                      </td>
                    </tr>
                  );
                })}
                {filteredTrace.length === 0 ? (
                  <tr>
                    <td colSpan={6} className="px-3 py-6 text-center text-[12.5px] text-[var(--color-muted)]">
                      没有匹配的 trace 事件
                    </td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          ) : null}

          {tab === 'eval' ? (
            <table className="w-full min-w-[480px] border-collapse text-left text-[12.5px]">
              <thead>
                <tr>
                  <Th>用例 ID</Th>
                  <Th>期望</Th>
                  <Th>实际</Th>
                  <Th>结果</Th>
                </tr>
              </thead>
              <tbody>
                {filteredEval.map((row) => (
                  <tr
                    key={row.row_id}
                    className="wb-row border-b border-[var(--color-hairline-soft)] text-[var(--color-body)] last:border-b-0 hover:bg-[var(--color-surface-soft)]"
                  >
                    <td className="wb-mono px-3 py-1.5 text-[var(--color-ink)]">{row.case_id}</td>
                    <td className="wb-mono px-3 py-1.5">{row.expected}</td>
                    <td className="wb-mono px-3 py-1.5">{row.actual}</td>
                    <td className="px-3 py-1.5">
                      {row.passed ? (
                        <span className="inline-flex items-center gap-1.5 font-medium text-[var(--color-success)]">
                          <CheckCircle2 size={12} /> PASS
                        </span>
                      ) : (
                        <span className="inline-flex items-center gap-1.5 font-medium text-[var(--color-error)]">
                          <XCircle size={12} /> FAIL
                        </span>
                      )}
                    </td>
                  </tr>
                ))}
                {filteredEval.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="px-3 py-6 text-center text-[12.5px] text-[var(--color-muted)]">
                      没有匹配的 eval 行
                    </td>
                  </tr>
                ) : null}
              </tbody>
            </table>
          ) : null}
        </div>
      </div>
    </div>
  );
}
