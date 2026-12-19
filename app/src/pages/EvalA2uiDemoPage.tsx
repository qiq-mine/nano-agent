import { useState } from 'react';
import { EvalStage } from '../components/EvalStage';
import { IntakeComposer } from '../components/IntakeComposer';
import { ProtocolInspector } from '../components/ProtocolInspector';
import type { Action } from '../a2ui/types';
import { EVAL_CASES, type EvalCase } from '../intake/cases';
import {
  analyzeWithLiveLlm,
  analyzeWithRules,
  analyzeWithStub,
  applyA2uiAction,
  startIntakeSession,
  type IntakeMode,
  type IntakeSession,
  type LiveLlmConfig,
} from '../intake/engine';

interface EvalA2uiDemoPageProps {
  principal: string;
}

const DEFAULT_CASE = EVAL_CASES.find((c) => c.id === 'missing-01') ?? EVAL_CASES[0];

export function EvalA2uiDemoPage({ principal }: EvalA2uiDemoPageProps) {
  const [selectedCaseId, setSelectedCaseId] = useState<string | null>(DEFAULT_CASE.id);
  const [ctx, setCtx] = useState<string[]>([...DEFAULT_CASE.ctx]);
  const [input, setInput] = useState<string>(DEFAULT_CASE.input);
  const [mode, setMode] = useState<IntakeMode>('rule');
  const [enableRewrite, setEnableRewrite] = useState<boolean>(false);
  const [llmConfig, setLlmConfig] = useState<LiveLlmConfig>({
    baseUrl: 'https://api.openai.com/v1',
    apiKey: '',
    model: 'gpt-4o-mini',
  });
  const [isRunning, setIsRunning] = useState<boolean>(false);
  const [runError, setRunError] = useState<string | null>(null);
  const [session, setSession] = useState<IntakeSession | null>(null);
  const [threadSeq, setThreadSeq] = useState<number>(1);

  const handleSelectCase = (evalCase: EvalCase) => {
    setSelectedCaseId(evalCase.id);
    setCtx([...evalCase.ctx]);
    setInput(evalCase.input);
    if (evalCase.expect === 'rewrite') {
      setEnableRewrite(true);
    }
    setRunError(null);
    setSession(null);
  };

  const handleRun = async () => {
    setIsRunning(true);
    setRunError(null);
    const threadId = `intake-${String(threadSeq).padStart(3, '0')}`;
    setThreadSeq((n) => n + 1);
    try {
      const assessment =
        mode === 'live_llm'
          ? await analyzeWithLiveLlm(ctx, input, llmConfig)
          : mode === 'stub'
            ? analyzeWithStub(ctx, input)
            : analyzeWithRules(ctx, input);

      const nextSession = startIntakeSession({
        threadId,
        principal: principal.trim() || 'anonymous',
        mode,
        enableRewrite,
        ctx,
        input,
        assessment,
      });
      setSession(nextSession);
    } catch (err) {
      setRunError(err instanceof Error ? err.message : String(err));
      setSession(null);
    } finally {
      setIsRunning(false);
    }
  };

  const handleAction = (action: Action) => {
    setSession((prev) => (prev ? applyA2uiAction(prev, action) : prev));
  };

  const handleReset = () => {
    setSession(null);
    setRunError(null);
  };

  return (
    <main className="mx-auto max-w-[1200px] px-6 pt-12">
      {/* Band 1: Cream canvas editorial hero */}
      <section className="grid grid-cols-1 gap-10 pb-14 lg:grid-cols-12 lg:items-end">
        <div className="space-y-5 lg:col-span-7">
          <span className="inline-flex rounded-full bg-[#cc785c] px-3 py-1 caption-uppercase text-white">
            Issue #34 · Eval + A2UI Input Gate
          </span>
          <h1 className="display-xl">
            在执行图启动之前，把缺失、歧义与风险挡在门外。
          </h1>
          <p className="max-w-xl text-[16px] leading-[1.6] text-[#3d3d3a]">
            先做上下文 + 本轮输入的确定性四要素检查，再按缺什么动态生成 A2UI v1.0
            界面。所有表单回填与改写 Diff 均重新过门禁并记录{' '}
            <span className="font-mono-code text-[14px] text-[#141413]">principal + ts</span>{' '}
            审计。
          </p>
        </div>

        <div className="rounded-xl border border-[#e6dfd8] bg-[#f5f0e8] p-6 lg:col-span-5">
          <p className="caption-uppercase text-[#6c6a64]">两个零容忍红线</p>
          <ul className="mt-3.5 space-y-2.5 text-[14px] text-[#252523]">
            <li className="flex items-start gap-2.5">
              <span className="mt-1.5 h-2 w-2 shrink-0 rounded-full bg-[#cc785c]" />
              <span>
                <strong className="font-medium">missing_info 绝不误判为 rewrite</strong>
                ：缺信息必须弹 A2UI 补录表单，禁止替用户编造需求。
              </span>
            </li>
            <li className="flex items-start gap-2.5">
              <span className="mt-1.5 h-2 w-2 shrink-0 rounded-full bg-[#c64545]" />
              <span>
                <strong className="font-medium">human 绝不漏放为 pass</strong>
                ：删库、提权、无上限花费与两轮改写停滞强制转人工接手。
              </span>
            </li>
          </ul>
        </div>
      </section>

      {/* Band 2: Interactive intake workbench */}
      <section className="grid grid-cols-1 gap-8 lg:grid-cols-12 lg:items-start">
        <div className="lg:col-span-5">
          <IntakeComposer
            selectedCaseId={selectedCaseId}
            ctx={ctx}
            input={input}
            mode={mode}
            enableRewrite={enableRewrite}
            llmConfig={llmConfig}
            isRunning={isRunning}
            onSelectCase={handleSelectCase}
            onCtxChange={setCtx}
            onInputChange={(val) => {
              setSelectedCaseId(null);
              setInput(val);
            }}
            onModeChange={setMode}
            onEnableRewriteChange={setEnableRewrite}
            onLlmConfigChange={setLlmConfig}
            onRun={handleRun}
            onReset={handleReset}
          />
        </div>
        <div className="lg:col-span-7">
          <EvalStage session={session} runError={runError} onAction={handleAction} />
        </div>
      </section>

      {/* Band 3: Dark product chrome inspector, audit timeline & 20-case benchmark */}
      <ProtocolInspector
        session={session}
        ctx={ctx}
        input={input}
        onJumpToCase={(evalCase) => {
          handleSelectCase(evalCase);
          window.scrollTo({ top: 0, behavior: 'smooth' });
        }}
      />
    </main>
  );
}
