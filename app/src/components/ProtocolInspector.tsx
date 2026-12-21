import { useMemo, useState } from 'react';
import { Button } from '@heroui/react';
import {
  Activity,
  Check,
  CheckCircle2,
  ClipboardCopy,
  FileJson2,
  History,
  ListChecks,
  Play,
  PlusCircle,
  RefreshCw,
  ShieldCheck,
  Terminal,
  WifiOff,
  XCircle,
} from 'lucide-react';
import type { Action } from '../a2ui/types';
import { pendingActionToRequest } from '../a2ui/pending';
import { RuntimePendingCards } from './RuntimePendingCards';
import { EVAL_CASES, type EvalCase, type Verdict } from '../intake/cases';
import {
  formatElements4,
  runBenchmarkSuite,
  type BenchmarkSummary,
  type IntakeSession,
} from '../intake/engine';
import {
  cancelRuntimeInteraction,
  correlateTraceStep,
  defaultRuntimePrincipalId,
  defaultRuntimeSessionId,
  defaultServiceBaseUrl,
  evidenceModeLabel,
  findTraceEventForAuditEvent,
  flattenTraceTree,
  loadRuntimeEvidence,
  respondRuntimeInteraction,
  triggerRuntimeEval,
  type EvidenceLoadResult,
  type RuntimePendingInteraction,
  type RuntimePrincipal,
  type RuntimeTraceEvent,
} from '../intake/evidence';

interface ProtocolInspectorProps {
  session: IntakeSession | null;
  ctx: string[];
  input: string;
  onJumpToCase: (evalCase: EvalCase) => void;
}

type InspectorTab =
  | 'wire'
  | 'audit'
  | 'trace'
  | 'eval'
  | 'pending'
  | 'benchmark'
  | 'export';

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
  const [serviceUrl, setServiceUrl] = useState<string>(
    () => defaultServiceBaseUrl() || 'http://127.0.0.1:8787',
  );
  const [runtimeSessionId, setRuntimeSessionId] = useState<string>(() =>
    defaultRuntimeSessionId(),
  );
  const [runtimePrincipalId, setRuntimePrincipalId] = useState<string>(() =>
    defaultRuntimePrincipalId(),
  );
  const [evidenceState, setEvidenceState] = useState<EvidenceLoadResult>(() => ({
    mode: 'demo',
    baseUrl: defaultServiceBaseUrl() || 'http://127.0.0.1:8787',
    sessionId: defaultRuntimeSessionId(),
    reason: '初始为 DEMO 浏览器本地模拟；连接真实 service API 后切换为 runtime 数据',
  }));
  const [loadingEvidence, setLoadingEvidence] = useState<boolean>(false);
  const [selectedTraceEventId, setSelectedTraceEventId] = useState<string | null>(null);
  const [evalRunId, setEvalRunId] = useState<string>(() => `eval-${Date.now()}`);
  const [runtimeEvalRewrite, setRuntimeEvalRewrite] = useState<boolean>(true);
  const [runtimeEvalBusy, setRuntimeEvalBusy] = useState<boolean>(false);
  const [runtimeEvalError, setRuntimeEvalError] = useState<string | null>(null);
  const [pendingBusy, setPendingBusy] = useState<boolean>(false);
  const [pendingError, setPendingError] = useState<string | null>(null);
  const [pendingFeedback, setPendingFeedback] = useState<string | null>(null);

  const runtimePrincipal = useMemo<RuntimePrincipal>(
    () => ({ id: runtimePrincipalId.trim(), kind: 'user' }),
    [runtimePrincipalId],
  );
  const liveState = evidenceState.mode === 'live' ? evidenceState : null;
  const evidence = liveState?.evidence ?? null;
  const flatTrace = useMemo(
    () => (evidence ? flattenTraceTree(evidence.trace.tree) : []),
    [evidence],
  );
  const selectedTraceEvent = useMemo(
    () =>
      evidence?.trace.events.find(
        (event) => event.event_id === selectedTraceEventId,
      ) ?? null,
    [evidence, selectedTraceEventId],
  );
  const selectedCorrelation = useMemo(
    () =>
      selectedTraceEvent && evidence
        ? correlateTraceStep(selectedTraceEvent, evidence)
        : null,
    [selectedTraceEvent, evidence],
  );
  const runtimeEvalRows = evidence
    ? evidence.evalRuns.reduce((total, run) => total + run.rows.length, 0)
    : 0;

  const handleLoadEvidence = async () => {
    setLoadingEvidence(true);
    setRuntimeEvalError(null);
    setPendingError(null);
    setPendingFeedback(null);
    const result = await loadRuntimeEvidence(
      serviceUrl,
      runtimeSessionId,
      fetch,
      runtimePrincipal,
    );
    setEvidenceState(result);
    setSelectedTraceEventId(null);
    setLoadingEvidence(false);
  };

  const refreshEvidence = async (message: string) => {
    const result = await loadRuntimeEvidence(
      serviceUrl,
      runtimeSessionId,
      fetch,
      runtimePrincipal,
    );
    if (result.mode === 'live') {
      setEvidenceState(result);
      setPendingFeedback(message);
    } else {
      setPendingError(result.reason);
    }
  };

  const handlePendingAction = async (
    pending: RuntimePendingInteraction,
    action: Action,
  ) => {
    setPendingBusy(true);
    setPendingError(null);
    setPendingFeedback(null);
    try {
      const request = pendingActionToRequest(pending, action);
      await respondRuntimeInteraction(
        serviceUrl,
        runtimeSessionId,
        request,
        fetch,
        runtimePrincipal,
      );
      await refreshEvidence(
        `已提交 ${pending.kind} 动作 ${action.name}，runtime pending 已刷新。`,
      );
    } catch (error) {
      setPendingError(error instanceof Error ? error.message : String(error));
    } finally {
      setPendingBusy(false);
    }
  };

  const handlePendingCancel = async (pending: RuntimePendingInteraction) => {
    setPendingBusy(true);
    setPendingError(null);
    setPendingFeedback(null);
    try {
      await cancelRuntimeInteraction(
        serviceUrl,
        runtimeSessionId,
        pending.interaction_id,
        fetch,
        runtimePrincipal,
      );
      await refreshEvidence(`已取消 pending ${pending.interaction_id}，runtime 证据已刷新。`);
    } catch (error) {
      setPendingError(error instanceof Error ? error.message : String(error));
    } finally {
      setPendingBusy(false);
    }
  };

  const handleTriggerRuntimeEval = async () => {
    if (evidenceState.mode !== 'live') {
      setRuntimeEvalError('请先读取真实 runtime session 数据，再触发 runtime eval');
      return;
    }
    setRuntimeEvalBusy(true);
    setRuntimeEvalError(null);
    try {
      await triggerRuntimeEval(
        serviceUrl,
        runtimeSessionId,
        evalRunId,
        runtimeEvalRewrite,
        fetch,
        runtimePrincipal,
      );
      const result = await loadRuntimeEvidence(
        serviceUrl,
        runtimeSessionId,
        fetch,
        runtimePrincipal,
      );
      if (result.mode === 'live') {
        setEvidenceState(result);
        setEvalRunId(`eval-${Date.now()}`);
      } else {
        setRuntimeEvalError(result.reason);
      }
    } catch (error) {
      setRuntimeEvalError(error instanceof Error ? error.message : String(error));
    } finally {
      setRuntimeEvalBusy(false);
    }
  };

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
      count: liveState ? evidence?.audit.length ?? 0 : session?.audit.length ?? 0,
    },
    {
      id: 'trace',
      label: 'Trace',
      icon: Activity,
      count: liveState ? evidence?.trace.events.length ?? 0 : undefined,
    },
    {
      id: 'eval',
      label: 'Runtime Eval',
      icon: Play,
      count: liveState ? runtimeEvalRows : undefined,
    },
    {
      id: 'pending',
      label: 'Pending / A2UI',
      icon: ShieldCheck,
      count: liveState ? evidence?.pending.length ?? 0 : undefined,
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
          连接真实 runtime service API 逐步读取 session 的 audit / trace / eval / pending，并用
          runtime 下发的 A2UI 渲染审批与 question 卡片；未连接时保留本地 demo 并明确标注 DEMO，
          不伪装成真实 runtime 数据。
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
            <span
              className={`h-2 w-2 rounded-full ${
                liveState ? 'bg-[#5db872]' : 'bg-[#cc785c]'
              }`}
            />
            <span>
              {liveState
                ? evidenceModeLabel(evidenceState)
                : session
                  ? `DEMO · thread=${session.threadId}（本地模拟）`
                  : evidenceModeLabel(evidenceState)}
            </span>
          </div>
        </div>

        {/* Runtime evidence connection bar */}
        <div className="space-y-3 border-b border-white/10 bg-[#1f1e1b]/70 px-6 py-4">
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex min-w-[220px] flex-1 flex-col gap-1">
              <span className="font-mono-code text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                Service API base URL
              </span>
              <input
                value={serviceUrl}
                onChange={(event) => setServiceUrl(event.target.value)}
                placeholder="http://127.0.0.1:8787"
                className="h-9 w-full rounded-lg border border-white/15 bg-[#1f1e1b] px-3 font-mono-code text-[12px] text-[#faf9f5] placeholder:text-[#6c6a64] focus:border-[#cc785c] focus:outline-none"
              />
            </label>
            <label className="flex min-w-[200px] flex-1 flex-col gap-1">
              <span className="font-mono-code text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                Runtime session ID
              </span>
              <input
                value={runtimeSessionId}
                onChange={(event) => setRuntimeSessionId(event.target.value)}
                placeholder="real-runtime-session-id"
                className="h-9 w-full rounded-lg border border-white/15 bg-[#1f1e1b] px-3 font-mono-code text-[12px] text-[#faf9f5] placeholder:text-[#6c6a64] focus:border-[#cc785c] focus:outline-none"
              />
            </label>
            <label className="flex min-w-[160px] flex-1 flex-col gap-1">
              <span className="font-mono-code text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                Runtime principal（应用已验证）
              </span>
              <input
                value={runtimePrincipalId}
                onChange={(event) => setRuntimePrincipalId(event.target.value)}
                placeholder="alice"
                className="h-9 w-full rounded-lg border border-white/15 bg-[#1f1e1b] px-3 font-mono-code text-[12px] text-[#faf9f5] placeholder:text-[#6c6a64] focus:border-[#cc785c] focus:outline-none"
              />
            </label>
            <button
              type="button"
              onClick={handleLoadEvidence}
              disabled={loadingEvidence}
              className="inline-flex h-9 cursor-pointer items-center gap-2 rounded-lg bg-[#cc785c] px-4 text-[13px] font-medium text-white disabled:cursor-not-allowed disabled:opacity-60"
            >
              {liveState ? <RefreshCw size={14} /> : <Terminal size={14} />}
              {loadingEvidence ? '读取中…' : '读取真实 Audit / Trace / Eval / Pending'}
            </button>
          </div>
          {liveState ? (
            <p className="font-mono-code text-[12px] text-[#5db8a6]">
              LIVE · 已从 {liveState.baseUrl} 读取 session={liveState.sessionId} 的真实 runtime 数据
              （audit {evidence?.audit.length ?? 0} 条 · trace {evidence?.trace.events.length ?? 0} 条 ·
              eval {runtimeEvalRows} 行 · pending {evidence?.pending.length ?? 0} 条）。
            </p>
          ) : (
            <p className="flex items-start gap-2 font-mono-code text-[12px] text-[#f6bfa9]">
              <WifiOff size={14} className="mt-0.5 shrink-0" />
              <span>
                DEMO 模式：当前显示浏览器本地模拟数据，不是真实 runtime 数据。
                {evidenceState.mode === 'demo' && evidenceState.reason
                  ? ` ${evidenceState.reason}`
                  : ''}
              </span>
            </p>
          )}
        </div>

        {/* Panel body */}
        <div className="p-6">
          {tab === 'wire' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  DEMO 本地模拟 · StreamMode::A2ui 信封与当前挂起的 Interrupt / response_schema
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
                  {liveState
                    ? `LIVE runtime audit · session=${liveState.sessionId}`
                    : 'DEMO 本地模拟审计（非真实 runtime 数据）· principal + ISO 8601 UTC 时间戳'}
                </span>
                {liveState && evidence && evidence.audit.length > 0 ? (
                  <Button
                    size="sm"
                    onPress={() => copyText('audit', JSON.stringify(evidence.audit, null, 2))}
                    className="h-8 rounded-lg bg-[#252320] px-3 text-[12px] font-medium text-[#faf9f5]"
                  >
                    {copiedKey === 'audit' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'audit' ? '已复制' : '导出真实审计 JSON'}
                  </Button>
                ) : !liveState && session && session.audit.length > 0 ? (
                  <Button
                    size="sm"
                    onPress={() => copyText('audit', JSON.stringify(session.audit, null, 2))}
                    className="h-8 rounded-lg bg-[#252320] px-3 text-[12px] font-medium text-[#faf9f5]"
                  >
                    {copiedKey === 'audit' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'audit' ? '已复制' : '导出 demo 审计 JSON'}
                  </Button>
                ) : null}
              </div>

              {liveState ? (
                evidence && evidence.audit.length > 0 ? (
                  <div className="space-y-3">
                    {evidence.audit.map((event) => (
                      <div key={event.event_id} className="dark-chrome-code flex flex-col gap-2 p-4">
                        <div className="flex flex-wrap items-center justify-between gap-2 font-mono-code text-[12px]">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="rounded bg-[#252320] px-2 py-0.5 text-[#5db8a6]">
                              {event.kind}
                            </span>
                            <span className="rounded bg-[#cc785c]/20 px-2 py-0.5 text-[#f6bfa9]">
                              {event.decision ?? event.decision_origin ?? 'event'}
                            </span>
                            <span className="text-[#faf9f5]">
                              actor={event.actor?.id ?? 'unknown'}
                            </span>
                            <span className="text-[#8e8b82]">session={event.session_id}</span>
                            {event.submission_id ? (
                              <span className="text-[#8e8b82]">turn={event.submission_id}</span>
                            ) : null}
                            {event.tool_name ? (
                              <span className="text-[#8e8b82]">tool={event.tool_name}</span>
                            ) : null}
                          </div>
                          <div className="flex items-center gap-2">
                            <span className="text-[#8e8b82]">
                              {formatTimestamp(event.ts_ms)}
                            </span>
                            {evidence
                              ? (() => {
                                  const linkedTrace = findTraceEventForAuditEvent(
                                    event,
                                    evidence.trace,
                                  );
                                  return linkedTrace ? (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        setSelectedTraceEventId(linkedTrace.event_id);
                                        setTab('trace');
                                      }}
                                      className="cursor-pointer rounded bg-[#252320] px-2 py-0.5 text-[11px] text-[#f6bfa9] hover:text-white"
                                    >
                                      关联 trace
                                    </button>
                                  ) : null;
                                })()
                              : null}
                          </div>
                        </div>
                        <p className="text-[14px] text-[#faf9f5]">
                          {event.decision_origin ?? 'runtime'}
                          {event.error_code ? ` · error=${event.error_code}` : ''}
                          {event.execution_state ? ` · state=${event.execution_state}` : ''}
                        </p>
                        <pre className="overflow-x-auto rounded bg-[#181715] px-3 py-2 font-mono-code text-[12px] text-[#a09d96]">
                          {JSON.stringify(event, null, 2)}
                        </pre>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="dark-chrome-code p-5 font-mono-code text-[13px] text-[#a09d96]">
                    // 已连接真实 runtime，但当前 session 暂无 audit 事件。
                  </div>
                )
              ) : session && session.audit.length > 0 ? (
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
                            DEMO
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
                  // DEMO 模式暂无审计记录；连接真实 service API 后可读取 runtime audit ledger。
                </div>
              )}
            </div>
          ) : null}

          {tab === 'trace' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  {liveState
                    ? `LIVE runtime trace tree · submission / eval 逐步关联 · session=${liveState.sessionId}`
                    : 'DEMO 模式：不展示伪造的 runtime trace'}
                </span>
                {liveState && evidence && evidence.trace.events.length > 0 ? (
                  <Button
                    size="sm"
                    onPress={() => copyText('trace', JSON.stringify(evidence.trace, null, 2))}
                    className="h-8 rounded-lg bg-[#252320] px-3 text-[12px] font-medium text-[#faf9f5]"
                  >
                    {copiedKey === 'trace' ? <Check size={13} /> : <ClipboardCopy size={13} />}
                    {copiedKey === 'trace' ? '已复制' : '导出 trace JSON'}
                  </Button>
                ) : null}
              </div>
              {liveState ? (
                flatTrace.length > 0 ? (
                  <div className="space-y-3">
                    {selectedCorrelation ? (
                      <div className="rounded-xl border border-[#cc785c]/40 bg-[#252320]/60 p-4">
                        <div className="flex flex-wrap items-center justify-between gap-2 font-mono-code text-[12px]">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="rounded bg-[#cc785c] px-2 py-0.5 text-white">
                              逐步关联
                            </span>
                            <span className="text-[#faf9f5]">
                              {selectedCorrelation.event.kind} · {selectedCorrelation.event.name}
                            </span>
                            <span className="text-[#8e8b82]">
                              event={selectedCorrelation.event.event_id}
                            </span>
                          </div>
                          <button
                            type="button"
                            onClick={() => setSelectedTraceEventId(null)}
                            className="cursor-pointer rounded bg-white/10 px-2 py-0.5 text-[11px] text-[#a09d96]"
                          >
                            清除选择
                          </button>
                        </div>
                        <div className="mt-3 grid grid-cols-1 gap-3 md:grid-cols-2">
                          <div className="rounded-lg bg-[#181715] p-3">
                            <p className="font-mono-code text-[11px] text-[#a09d96]">
                              Journal / Audit（{selectedCorrelation.auditEvents.length} 条） · execution=
                              {selectedCorrelation.journal.executionId ?? '—'} · turn=
                              {selectedCorrelation.journal.submissionId ?? '—'}
                            </p>
                            {selectedCorrelation.journal.states.length > 0 ? (
                              <p className="mt-1 font-mono-code text-[11px] text-[#5db8a6]">
                                states={selectedCorrelation.journal.states.join(' → ')}
                                {selectedCorrelation.journal.errorCodes.length > 0
                                  ? ` · errors=${selectedCorrelation.journal.errorCodes.join(',')}`
                                  : ''}
                              </p>
                            ) : null}
                            <div className="mt-2 space-y-1.5 font-mono-code text-[11px] text-[#a09d96]">
                              {selectedCorrelation.auditEvents.length > 0 ? (
                                selectedCorrelation.auditEvents.map((audit) => (
                                  <div key={audit.event_id} className="text-[#faf9f5]">
                                    {audit.kind} · {audit.decision ?? audit.decision_origin ?? 'event'}
                                    {audit.tool_name ? ` · tool=${audit.tool_name}` : ''}
                                    {audit.execution_state ? ` · state=${audit.execution_state}` : ''}
                                    {audit.error_code ? ` · error=${audit.error_code}` : ''}
                                  </div>
                                ))
                              ) : (
                                <div>当前步骤没有匹配的 audit 事件。</div>
                              )}
                            </div>
                          </div>
                          <div className="rounded-lg bg-[#181715] p-3">
                            <p className="font-mono-code text-[11px] text-[#a09d96]">
                              Eval 行（{selectedCorrelation.evalRows.length} 条）
                            </p>
                            <div className="mt-2 space-y-1.5 font-mono-code text-[11px] text-[#a09d96]">
                              {selectedCorrelation.evalRows.length > 0 ? (
                                selectedCorrelation.evalRows.map((row) => (
                                  <div key={`${row.run_id}:${row.case_id}`} className="text-[#faf9f5]">
                                    {row.case_id} · run={row.run_id} · turn={row.turn_id} ·{' '}
                                    {row.passed ? 'PASS' : 'FAIL'} · events=
                                    {row.runtime_event_ids.join(',')}
                                  </div>
                                ))
                              ) : (
                                <div>当前步骤没有匹配的 eval 行。</div>
                              )}
                            </div>
                          </div>
                        </div>
                      </div>
                    ) : (
                      <p className="font-mono-code text-[12px] text-[#8e8b82]">
                        点击下方任一 trace 事件的“关联分析”，查看该执行步骤对应的 journal/audit 与 eval 行。
                      </p>
                    )}
                    {flatTrace.map((node) => {
                      const event = node.event;
                      const selected = selectedTraceEventId === event.event_id;
                      return (
                        <div
                          key={event.event_id}
                          style={{ marginLeft: `${Math.min(node.depth, 6) * 20}px` }}
                          className={`dark-chrome-code flex flex-col gap-2 p-4 ${
                            selected ? 'ring-1 ring-[#cc785c]' : ''
                          }`}
                        >
                          <div className="flex flex-wrap items-center justify-between gap-2 font-mono-code text-[12px]">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="rounded bg-[#252320] px-2 py-0.5 text-[#5db8a6]">
                                {event.kind}
                              </span>
                              <span className="rounded bg-[#cc785c]/20 px-2 py-0.5 text-[#f6bfa9]">
                                {event.status}
                              </span>
                              <span className="text-[#faf9f5]">{event.name}</span>
                              <span className="text-[#8e8b82]">{event.event_id}</span>
                            </div>
                            <div className="flex items-center gap-2">
                              <span className="text-[#8e8b82]">
                                {formatTimestamp(event.ts_ms)}
                              </span>
                              <button
                                type="button"
                                onClick={() => setSelectedTraceEventId(event.event_id)}
                                className="cursor-pointer rounded bg-[#252320] px-2 py-0.5 text-[11px] text-[#f6bfa9] hover:text-white"
                              >
                                {selected ? '已关联' : '关联分析'}
                              </button>
                            </div>
                          </div>
                          <div className="flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-[11px] text-[#a09d96]">
                            {event.submission_id ? (
                              <span>turn={event.submission_id}</span>
                            ) : null}
                            {event.parent_event_id ? (
                              <span>parent={event.parent_event_id}</span>
                            ) : null}
                            <span>{formatTraceUsage(event)}</span>
                            {event.duration_ms !== undefined ? (
                              <span>duration_ms={event.duration_ms}</span>
                            ) : null}
                            {event.retry_count ? (
                              <span>retries={event.retry_count}</span>
                            ) : null}
                          </div>
                          <pre className="max-h-[220px] overflow-auto rounded bg-[#181715] px-3 py-2 font-mono-code text-[12px] text-[#a09d96]">
                            {JSON.stringify(event, null, 2)}
                          </pre>
                        </div>
                      );
                    })}
                  </div>
                ) : (
                  <div className="dark-chrome-code p-5 font-mono-code text-[13px] text-[#a09d96]">
                    // 已连接真实 runtime，但当前 session 暂无 trace 事件。
                  </div>
                )
              ) : (
                <div className="dark-chrome-code p-5 font-mono-code text-[13px] leading-relaxed text-[#a09d96]">
                  // DEMO 回退：未连接真实 service API，因此这里不生成也不展示伪造的 trace。
                  <br />
                  // 输入 service URL 与真实 session ID 后点击“读取真实 Audit / Trace / Eval”，
                  // 将从 GET /sessions/:id/trace 读取 runtime trace tree 并与 eval 行关联。
                </div>
              )}
            </div>
          ) : null}

          {tab === 'eval' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  {liveState
                    ? `LIVE runtime eval · session=${liveState.sessionId} · 每行关联 turn_id / runtime_event_ids`
                    : 'DEMO 模式：未读取真实 runtime eval 结果'}
                </span>
              </div>

              <div className="flex flex-wrap items-end gap-3 rounded-lg bg-[#252320]/60 p-4">
                <label className="flex min-w-[180px] flex-1 flex-col gap-1">
                  <span className="font-mono-code text-[11px] uppercase tracking-[1.2px] text-[#a09d96]">
                    Eval run ID
                  </span>
                  <input
                    value={evalRunId}
                    onChange={(event) => setEvalRunId(event.target.value)}
                    className="h-9 w-full rounded-lg border border-white/15 bg-[#1f1e1b] px-3 font-mono-code text-[12px] text-[#faf9f5] focus:border-[#cc785c] focus:outline-none"
                  />
                </label>
                <label className="flex items-center gap-2 pb-2 font-mono-code text-[12px] text-[#a09d96]">
                  <input
                    type="checkbox"
                    checked={runtimeEvalRewrite}
                    onChange={(event) => setRuntimeEvalRewrite(event.target.checked)}
                  />
                  enable_rewrite
                </label>
                <button
                  type="button"
                  onClick={handleTriggerRuntimeEval}
                  disabled={!liveState || runtimeEvalBusy}
                  className="inline-flex h-9 cursor-pointer items-center gap-2 rounded-lg bg-[#cc785c] px-4 text-[13px] font-medium text-white disabled:cursor-not-allowed disabled:opacity-50"
                >
                  <Play size={14} />
                  {runtimeEvalBusy ? '运行中…' : '运行 20 题真实 Eval'}
                </button>
              </div>
              {runtimeEvalError ? (
                <p className="font-mono-code text-[12px] text-[#f6bfa9]">
                  Runtime eval error: {runtimeEvalError}
                </p>
              ) : null}

              {liveState ? (
                evidence && evidence.evalRuns.length > 0 ? (
                  <div className="space-y-4">
                    {evidence.evalRuns.map((run) => (
                      <div key={run.run_id} className="dark-chrome-code p-4">
                        <div className="mb-3 flex flex-wrap items-center justify-between gap-2 font-mono-code text-[12px]">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="rounded bg-[#252320] px-2 py-0.5 text-[#5db8a6]">
                              run={run.run_id}
                            </span>
                            <span className="text-[#8e8b82]">session={run.session_id}</span>
                            <span className="text-[#faf9f5]">
                              passed {run.passed} / {run.rows.length}
                            </span>
                          </div>
                          <span className="text-[#8e8b82]">
                            turn={run.rows[0]?.turn_id ?? '—'}
                          </span>
                        </div>
                        <div className="overflow-x-auto">
                          <table className="w-full border-collapse text-left font-mono-code text-[12px]">
                            <thead>
                              <tr className="border-b border-white/10 text-[#a09d96]">
                                <th className="px-3 py-2 font-medium">用例 ID</th>
                                <th className="px-3 py-2 font-medium">期望</th>
                                <th className="px-3 py-2 font-medium">实际</th>
                                <th className="px-3 py-2 font-medium">结果</th>
                                <th className="px-3 py-2 font-medium">turn_id</th>
                                <th className="px-3 py-2 font-medium">runtime_event_ids</th>
                              </tr>
                            </thead>
                            <tbody>
                              {run.rows.map((row) => (
                                <tr
                                  key={row.case_id}
                                  className="border-b border-white/5 text-[#faf9f5] last:border-b-0"
                                >
                                  <td className="px-3 py-2">{row.case_id}</td>
                                  <td className="px-3 py-2 text-[#a09d96]">{row.expected}</td>
                                  <td className="px-3 py-2 text-[#5db8a6]">{row.actual}</td>
                                  <td className="px-3 py-2">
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
                                  <td className="px-3 py-2 text-[#8e8b82]">{row.turn_id}</td>
                                  <td className="px-3 py-2">
                                    <div className="flex flex-wrap gap-1">
                                      {row.runtime_event_ids.map((eventId) => (
                                        <button
                                          key={eventId}
                                          type="button"
                                          onClick={() => {
                                            setSelectedTraceEventId(eventId);
                                            setTab('trace');
                                          }}
                                          className="cursor-pointer rounded bg-[#252320] px-2 py-0.5 text-[11px] text-[#f6bfa9] hover:text-white"
                                        >
                                          {eventId}
                                        </button>
                                      ))}
                                    </div>
                                  </td>
                                </tr>
                              ))}
                            </tbody>
                          </table>
                        </div>
                      </div>
                    ))}
                  </div>
                ) : (
                  <div className="dark-chrome-code p-5 font-mono-code text-[13px] text-[#a09d96]">
                    // 已连接真实 runtime，但该 session 尚无 eval run；可点击上方按钮运行 20 题 eval。
                  </div>
                )
              ) : (
                <div className="dark-chrome-code p-5 font-mono-code text-[13px] leading-relaxed text-[#a09d96]">
                  // DEMO 回退：这里不展示伪造的 runtime eval；本地 20 题规则回归见“20 题回归”标签，
                  // 该结果明确标注为 DEMO，不代表真实 runtime eval 事件。
                  <br />
                  // 连接真实 service API 后，GET /sessions/:id/eval 会返回关联 turn_id 与
                  // runtime_event_ids 的 20 题结果。
                </div>
              )}
            </div>
          ) : null}

          {tab === 'pending' ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono-code text-[13px] text-[#a09d96]">
                  {liveState
                    ? `LIVE runtime pending interactions · session=${liveState.sessionId} · GET /pending + 动作提交 /respond /cancel`
                    : 'DEMO 模式：不生成也不展示伪造的 runtime pending 数据'}
                </span>
                {liveState && evidence ? (
                  <span className="font-mono-code text-[12px] text-[#8b8b82]">
                    pending={evidence.pending.length} · 来源 GET /sessions/:id/pending
                  </span>
                ) : null}
              </div>
              {liveState && evidence ? (
                <RuntimePendingCards
                  pending={evidence.pending}
                  busy={pendingBusy}
                  error={pendingError}
                  feedback={pendingFeedback}
                  onAction={handlePendingAction}
                  onCancel={handlePendingCancel}
                />
              ) : (
                <div className="dark-chrome-code p-5 font-mono-code text-[13px] leading-relaxed text-[#a09d96]">
                  // DEMO 回退：当前显示本地 intake 模拟流程，左侧 A2UI 卡片来自浏览器 demo engine；
                  // 这里不伪造 service API pending。
                  <br />
                  // 输入 service URL、真实 session ID 与已验证 principal 后点击读取，
                  // 将从 GET /sessions/:id/pending 读取 runtime approval/question 并用 runtime 下发的
                  // A2UI surface 渲染卡片；风险、参数、diff、grant scope 与来源标识均来自 runtime。
                </div>
              )}
            </div>
          ) : null}

          {tab === 'benchmark' ? (
            <div className="space-y-5">
              <p className="font-mono-code text-[12px] text-[#f6bfa9]">
                DEMO · 本地规则 / 基准桩回归（非真实 runtime eval 事件）
              </p>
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

function formatTimestamp(tsMs: number): string {
  if (!Number.isFinite(tsMs)) return String(tsMs);
  return new Date(tsMs).toISOString();
}

function formatTraceUsage(event: RuntimeTraceEvent): string {
  const usage = event.usage;
  if (!usage || usage.state === 'unknown') return 'usage=unknown';
  return `usage=${usage.prompt_tokens ?? 0}/${usage.completion_tokens ?? 0}/${usage.total_tokens ?? 0}`;
}
