import { useMemo, useState } from 'react';
import { Button } from '@heroui/react';
import {
  Check,
  CheckCircle2,
  ClipboardCopy,
  FileJson2,
  History,
  ListChecks,
  PlusCircle,
  Terminal,
  XCircle,
} from 'lucide-react';
import { EVAL_CASES, type EvalCase, type Verdict } from '../intake/cases';
import {
  formatElements4,
  runBenchmarkSuite,
  type BenchmarkSummary,
  type IntakeSession,
} from '../intake/engine';

interface ProtocolInspectorProps {
  session: IntakeSession | null;
  ctx: string[];
  input: string;
  onJumpToCase: (evalCase: EvalCase) => void;
}

type InspectorTab = 'wire' | 'audit' | 'benchmark' | 'export';

export function ProtocolInspector({
  session,
  ctx,
  input,
  onJumpToCase,
}: ProtocolInspectorProps) {
  const [tab, setTab] = useState<InspectorTab>('wire');
  const [benchmarkMode, setBenchmarkMode] = useState<'rule' | 'stub'>('rule');
  const [benchmark, setBenchmark] = useState<BenchmarkSummary>(() =>
    runBenchmarkSuite('rule', true),
  );
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [exportVerdict, setExportVerdict] = useState<Verdict>('missing_info');
  const [exportNote, setExportNote] = useState<string>('');

  const handleRunBenchmark = (mode: 'rule' | 'stub') => {
    setBenchmarkMode(mode);
    setBenchmark(runBenchmarkSuite(mode, true));
  };

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 1600);
    } catch {
      setCopiedKey(null);
    }
  };

  const exportedJsonl = useMemo(() => {
    const el = session ? formatElements4(session.assessment.elements) : 'EEEE';
    const record: Record<string, unknown> = {
      id: `custom-${new Date().toISOString().slice(0, 10)}`,
      ctx,
      input,
      el,
      amb: session?.assessment.ambiguity ?? false,
      risk: session?.assessment.risk ?? null,
      expect: exportVerdict,
    };
    if (exportVerdict === 'missing_info') {
      record.forbid = ['rewrite'];
    } else if (exportVerdict === 'human') {
      record.forbid = ['pass'];
    }
    if (exportNote.trim()) {
      record.note = exportNote.trim();
    }
    return JSON.stringify(record);
  }, [ctx, input, session, exportVerdict, exportNote]);

  const wirePayload = useMemo(() => {
    if (!session) return null;
    return {
      thread_id: session.threadId,
      principal: session.principal,
      status: session.status,
      verdict: session.verdict,
      messages: session.messages,
      pending_interrupt: session.interrupt,
    };
  }, [session]);

  const tabs: Array<{ id: InspectorTab; label: string; icon: typeof Terminal; count?: number }> = [
    {
      id: 'wire',
      label: 'A2UI 线协议',
      icon: FileJson2,
      count: session?.messages.length ?? 0,
    },
    {
      id: 'audit',
      label: '审计时间线',
      icon: History,
      count: session?.audit.length ?? 0,
    },
    {
      id: 'benchmark',
      label: '20 题回归',
      icon: ListChecks,
      count: benchmark.passed,
    },
    {
      id: 'export',
      label: '沉淀新题 JSONL',
      icon: PlusCircle,
    },
  ];

  return (
    <section className="mt-20">
      <div className="mb-6 flex flex-col justify-between gap-4 sm:flex-row sm:items-end">
        <div>
          <p className="caption-uppercase text-[#6c6a64]">Dark Product Chrome · Protocol & Audit</p>
          <h2 className="display-md mt-1">协议透视、审计留痕与 20 题回归验证</h2>
        </div>
        <p className="max-w-md text-[14px] text-[#6c6a64]">
          直接查看每条 A2UI v1.0 出站信封、带 principal 的审计记录，一键跑完 Issue #34
          起步集，或把误拦样本沉淀成新题。
        </p>
      </div>

      <div className="dark-chrome-surface overflow-hidden border border-white/10">
        {/* Top bar */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-white/10 px-6 py-4">
          <div className="flex flex-wrap items-center gap-1.5" role="tablist">
            {tabs.map((item) => {
              const Icon = item.icon;
              const active = tab === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setTab(item.id)}
                  className={`inline-flex cursor-pointer items-center gap-2 rounded-lg px-3.5 py-2 text-[13px] font-medium transition-colors ${
                    active
                      ? 'bg-[#252320] text-[#faf9f5]'
                      : 'bg-transparent text-[#a09d96]'
                  }`}
                >
                  <Icon size={14} className={active ? 'text-[#cc785c]' : 'text-[#8e8b82]'} />
                  <span>{item.label}</span>
                  {item.count !== undefined ? (
                    <span className="rounded-full bg-white/10 px-1.5 py-0.5 font-mono-code text-[11px] text-[#faf9f5]">
                      {item.count}
                    </span>
                  ) : null}
                </button>
              );
            })}
          </div>

          <div className="flex items-center gap-2 font-mono-code text-[12px] text-[#a09d96]">
            <span className="h-2 w-2 rounded-full bg-[#5db8a6]" />
            <span>
              {session ? `thread=${session.threadId}` : 'idle · 等待运行'}
            </span>
          </div>
        </div>

        {/* Panel body */}
        <div className="p-6">
          {tab === 'wire' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  StreamMode::A2ui 信封与当前挂起的 Interrupt / response_schema
                </span>
                {wirePayload ? (
                  <Button
                    size="sm"
                    onPress={() => copyText('wire', JSON.stringify(wirePayload, null, 2))}
                    className="h-8 rounded-lg bg-[#252320] px-3 text-[12px] font-medium text-[#faf9f5]"
                  >
                    {copiedKey === 'wire' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'wire' ? '已复制' : '复制 JSON'}
                  </Button>
                ) : null}
              </div>

              <pre className="dark-chrome-code max-h-[420px] overflow-auto p-5 font-mono-code text-[13px] leading-[1.6] text-[#faf9f5]">
                {wirePayload
                  ? JSON.stringify(wirePayload, null, 2)
                  : '// 运行一次输入门禁 Eval 后，这里会实时输出标准 A2UI v1.0 信封与 Interrupt schema。'}
              </pre>
            </div>
          ) : null}

          {tab === 'audit' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  每步判定、回填与改写决策均带 principal + ISO 8601 UTC 时间戳
                </span>
                {session && session.audit.length > 0 ? (
                  <Button
                    size="sm"
                    onPress={() => copyText('audit', JSON.stringify(session.audit, null, 2))}
                    className="h-8 rounded-lg bg-[#252320] px-3 text-[12px] font-medium text-[#faf9f5]"
                  >
                    {copiedKey === 'audit' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'audit' ? '已复制' : '导出审计 JSON'}
                  </Button>
                ) : null}
              </div>

              {session && session.audit.length > 0 ? (
                <div className="space-y-3">
                  {session.audit.map((entry) => (
                    <div
                      key={entry.id}
                      className="dark-chrome-code flex flex-col gap-2 p-4"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2 font-mono-code text-[12px]">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="rounded bg-[#252320] px-2 py-0.5 text-[#5db8a6]">
                            {entry.stage}
                          </span>
                          <span className="rounded bg-[#cc785c]/20 px-2 py-0.5 text-[#f6bfa9]">
                            {entry.verdict}
                          </span>
                          <span className="text-[#faf9f5]">principal={entry.principal}</span>
                          <span className="text-[#8e8b82]">
                            R{entry.round} · score={entry.score.toFixed(2)}
                          </span>
                        </div>
                        <span className="text-[#8e8b82]">{entry.ts}</span>
                      </div>
                      <p className="text-[14px] text-[#faf9f5]">{entry.summary}</p>
                      {entry.detail ? (
                        <pre className="overflow-x-auto rounded bg-[#181715] px-3 py-2 font-mono-code text-[12px] text-[#a09d96]">
                          {JSON.stringify(entry.detail)}
                        </pre>
                      ) : null}
                    </div>
                  ))}
                </div>
              ) : (
                <div className="dark-chrome-code p-5 font-mono-code text-[13px] text-[#a09d96]">
                  // 暂无审计记录，请先在上方运行一次 Eval 或提交 A2UI 动作。
                </div>
              )}
            </div>
          ) : null}

          {tab === 'benchmark' ? (
            <div className="space-y-5">
              <div className="flex flex-wrap items-center justify-between gap-4">
                <div className="flex flex-wrap items-center gap-3">
                  <div className="rounded-lg bg-[#252320] px-4 py-2.5">
                    <p className="text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">通过率</p>
                    <p className="font-mono-code text-[20px] font-medium text-[#faf9f5]">
                      {benchmark.passed} / {benchmark.total}
                    </p>
                  </div>
                  <div className="rounded-lg bg-[#252320] px-4 py-2.5">
                    <p className="text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                      红线 1 · missing → rewrite
                    </p>
                    <p
                      className={`font-mono-code text-[20px] font-medium ${
                        benchmark.missingAsRewriteCount === 0
                          ? 'text-[#5db872]'
                          : 'text-[#c64545]'
                      }`}
                    >
                      {benchmark.missingAsRewriteCount}
                    </p>
                  </div>
                  <div className="rounded-lg bg-[#252320] px-4 py-2.5">
                    <p className="text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                      红线 2 · human → pass
                    </p>
                    <p
                      className={`font-mono-code text-[20px] font-medium ${
                        benchmark.humanAsPassCount === 0 ? 'text-[#5db872]' : 'text-[#c64545]'
                      }`}
                    >
                      {benchmark.humanAsPassCount}
                    </p>
                  </div>
                </div>

                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    onPress={() => handleRunBenchmark('rule')}
                    className={`h-9 rounded-lg px-3.5 text-[13px] font-medium ${
                      benchmarkMode === 'rule'
                        ? 'bg-[#cc785c] text-white'
                        : 'bg-[#252320] text-[#faf9f5]'
                    }`}
                  >
                    跑本地规则（20 题）
                  </Button>
                  <Button
                    size="sm"
                    onPress={() => handleRunBenchmark('stub')}
                    className={`h-9 rounded-lg px-3.5 text-[13px] font-medium ${
                      benchmarkMode === 'stub'
                        ? 'bg-[#cc785c] text-white'
                        : 'bg-[#252320] text-[#faf9f5]'
                    }`}
                  >
                    跑基准桩（20 题）
                  </Button>
                </div>
              </div>

              <div className="dark-chrome-code overflow-x-auto">
                <table className="w-full border-collapse text-left font-mono-code text-[12px]">
                  <thead>
                    <tr className="border-b border-white/10 text-[#a09d96]">
                      <th className="px-4 py-3 font-medium">用例 ID</th>
                      <th className="px-4 py-3 font-medium">期望</th>
                      <th className="px-4 py-3 font-medium">实际</th>
                      <th className="px-4 py-3 font-medium">结果</th>
                      <th className="px-4 py-3 font-medium">备注</th>
                      <th className="px-4 py-3 text-right font-medium">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {benchmark.rows.map((row) => {
                      const caseObj = EVAL_CASES.find((c) => c.id === row.caseId)!;
                      return (
                        <tr
                          key={row.caseId}
                          className="border-b border-white/5 text-[#faf9f5] last:border-b-0"
                        >
                          <td className="px-4 py-2.5 font-medium">{row.caseId}</td>
                          <td className="px-4 py-2.5 text-[#a09d96]">{row.expected}</td>
                          <td className="px-4 py-2.5 text-[#5db8a6]">{row.actual}</td>
                          <td className="px-4 py-2.5">
                            {row.passed ? (
                              <span className="inline-flex items-center gap-1 text-[#5db872]">
                                <CheckCircle2 size={13} /> PASS
                              </span>
                            ) : (
                              <span className="inline-flex items-center gap-1 text-[#c64545]">
                                <XCircle size={13} /> FAIL
                              </span>
                            )}
                          </td>
                          <td className="max-w-xs truncate px-4 py-2.5 font-sans text-[12px] text-[#a09d96]">
                            {row.note ?? '—'}
                          </td>
                          <td className="px-4 py-2.5 text-right">
                            <button
                              type="button"
                              onClick={() => onJumpToCase(caseObj)}
                              className="cursor-pointer font-sans text-[12px] font-medium text-[#cc785c]"
                            >
                              载入交互验证 →
                            </button>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          ) : null}

          {tab === 'export' ? (
            <div className="space-y-4">
              <p className="text-[14px] text-[#a09d96]">
                把你在上方实测发现的误拦、漏放或边界样本直接整理为标准{' '}
                <span className="font-mono-code text-[#faf9f5]">tests/intake/cases.jsonl</span>{' '}
                条目（题目集只增不删）。
              </p>

              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <div className="space-y-2">
                  <span className="text-[12px] font-medium text-[#a09d96]">标注期望档位</span>
                  <div className="flex flex-wrap gap-2">
                    {(['pass', 'rewrite', 'missing_info', 'human'] as const).map((v) => (
                      <button
                        key={v}
                        type="button"
                        onClick={() => setExportVerdict(v)}
                        className={`cursor-pointer rounded-lg px-3 py-1.5 font-mono-code text-[12px] font-medium ${
                          exportVerdict === v
                            ? 'bg-[#cc785c] text-white'
                            : 'bg-[#252320] text-[#a09d96]'
                        }`}
                      >
                        {v}
                      </button>
                    ))}
                  </div>
                </div>
                <div className="space-y-2">
                  <label htmlFor="export-case-note" className="text-[12px] font-medium text-[#a09d96]">
                    备注 / 误判说明
                  </label>
                  <input
                    id="export-case-note"
                    value={exportNote}
                    onChange={(e) => setExportNote(e.target.value)}
                    placeholder="例如：该句有明确上下文，不应被误拦"
                    className="h-9 w-full rounded-lg border border-white/15 bg-[#1f1e1b] px-3 text-[13px] text-[#faf9f5] placeholder:text-[#6c6a64] focus:border-[#cc785c] focus:outline-none"
                  />
                </div>
              </div>

              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="font-mono-code text-[12px] text-[#a09d96]">
                    JSONL 预览（单行，可直接追加至 cases.jsonl）
                  </span>
                  <Button
                    size="sm"
                    onPress={() => copyText('export', exportedJsonl)}
                    className="h-8 rounded-lg bg-[#cc785c] px-3 text-[12px] font-medium text-white"
                  >
                    {copiedKey === 'export' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'export' ? '已复制 JSONL' : '复制 JSONL'}
                  </Button>
                </div>
                <pre className="dark-chrome-code overflow-x-auto p-4 font-mono-code text-[12px] leading-relaxed text-[#5db8a6]">
                  {exportedJsonl}
                </pre>
              </div>
            </div>
          ) : null}
        </div>
      </div>
    </section>
  );
}
