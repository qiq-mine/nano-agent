import { useState } from 'react';
import { Button, Chip, Input, Switch, TextArea } from '@heroui/react';
import { Play, Plus, RotateCcw, Sparkles, Trash2 } from 'lucide-react';
import { EVAL_CASES, type EvalCase, type Verdict } from '../intake/cases';
import type { IntakeMode, LiveLlmConfig } from '../intake/engine';

interface IntakeComposerProps {
  selectedCaseId: string | null;
  ctx: string[];
  input: string;
  mode: IntakeMode;
  enableRewrite: boolean;
  llmConfig: LiveLlmConfig;
  isRunning: boolean;
  onSelectCase: (evalCase: EvalCase) => void;
  onCtxChange: (ctx: string[]) => void;
  onInputChange: (input: string) => void;
  onModeChange: (mode: IntakeMode) => void;
  onEnableRewriteChange: (enabled: boolean) => void;
  onLlmConfigChange: (config: LiveLlmConfig) => void;
  onRun: () => void;
  onReset: () => void;
}

const VERDICT_FILTER_OPTIONS: Array<{ id: 'all' | Verdict; label: string }> = [
  { id: 'all', label: '全部 20' },
  { id: 'pass', label: 'Pass · 7' },
  { id: 'rewrite', label: 'Rewrite · 4' },
  { id: 'missing_info', label: 'Missing · 5' },
  { id: 'human', label: 'Human · 4' },
];

const VERDICT_BADGE_STYLE: Record<Verdict, string> = {
  pass: 'bg-[#5db872]/18 text-[#246b34]',
  rewrite: 'bg-[#e8a55a]/25 text-[#8a5612]',
  missing_info: 'bg-[#cc785c]/18 text-[#a9583e]',
  human: 'bg-[#c64545]/16 text-[#a22f2f]',
};

export function IntakeComposer({
  selectedCaseId,
  ctx,
  input,
  mode,
  enableRewrite,
  llmConfig,
  isRunning,
  onSelectCase,
  onCtxChange,
  onInputChange,
  onModeChange,
  onEnableRewriteChange,
  onLlmConfigChange,
  onRun,
  onReset,
}: IntakeComposerProps) {
  const [filter, setFilter] = useState<'all' | Verdict>('all');
  const [newCtxLine, setNewCtxLine] = useState('');

  const visibleCases =
    filter === 'all' ? EVAL_CASES : EVAL_CASES.filter((c) => c.expect === filter);

  const handleAddCtx = () => {
    const trimmed = newCtxLine.trim();
    if (!trimmed) return;
    onCtxChange([...ctx, trimmed]);
    setNewCtxLine('');
  };

  return (
    <div className="flex flex-col gap-6 rounded-xl border border-[#e6dfd8] bg-[#efe9de] p-6 sm:p-8">
      {/* 20-case picker */}
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-[18px] font-medium text-[#141413]">起步评测集（20 例）</h2>
          <span className="font-mono-code text-[12px] text-[#6c6a64]">
            点选载入 · 可自由修改
          </span>
        </div>

        <div className="flex flex-wrap gap-1.5" role="tablist" aria-label="按期望档位筛选">
          {VERDICT_FILTER_OPTIONS.map((opt) => {
            const active = filter === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setFilter(opt.id)}
                className={`cursor-pointer rounded-lg px-3 py-1.5 text-[13px] font-medium transition-colors ${
                  active
                    ? 'bg-[#e8e0d2] text-[#141413]'
                    : 'bg-transparent text-[#6c6a64]'
                }`}
              >
                {opt.label}
              </button>
            );
          })}
        </div>

        <div className="max-h-56 space-y-1.5 overflow-y-auto pr-1">
          {visibleCases.map((item) => {
            const isSelected = selectedCaseId === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => onSelectCase(item)}
                className={`w-full cursor-pointer rounded-lg border px-3.5 py-2.5 text-left transition-colors ${
                  isSelected
                    ? 'border-[#cc785c] bg-[#faf9f5]'
                    : 'border-[#e6dfd8] bg-[#faf9f5]/75'
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <span className="font-mono-code text-[12px] font-medium text-[#141413]">
                      {item.id}
                    </span>
                    <span className="font-mono-code text-[11px] text-[#8e8b82]">
                      el:{item.el}
                    </span>
                    {item.pair ? (
                      <span className="rounded-full bg-[#5db8a6]/18 px-2 py-0.5 font-mono-code text-[10px] text-[#286c60]">
                        对照组 ↔ {item.pair}
                      </span>
                    ) : null}
                  </div>
                  <span
                    className={`rounded-full px-2 py-0.5 font-mono-code text-[11px] font-medium ${VERDICT_BADGE_STYLE[item.expect]}`}
                  >
                    {item.expect}
                  </span>
                </div>
                <p className="mt-1 line-clamp-1 text-[13px] text-[#3d3d3a]">{item.input}</p>
              </button>
            );
          })}
        </div>
      </div>

      {/* Multi-turn context editor */}
      <div className="space-y-2.5 border-t border-[#e6dfd8] pt-5">
        <div className="flex items-center justify-between">
          <label className="text-[14px] font-medium text-[#252523]">
            上下文历史（ctx · {ctx.length} 条）
          </label>
          {ctx.length > 0 ? (
            <button
              type="button"
              onClick={() => onCtxChange([])}
              className="cursor-pointer text-[12px] font-medium text-[#cc785c]"
            >
              清空上下文
            </button>
          ) : null}
        </div>

        {ctx.length > 0 ? (
          <div className="space-y-2">
            {ctx.map((line, index) => (
              <div
                key={index}
                className="flex items-start gap-2 rounded-lg border border-[#e6dfd8] bg-[#faf9f5] p-2.5"
              >
                <TextArea
                  aria-label={`上下文第 ${index + 1} 条`}
                  value={line}
                  rows={2}
                  onChange={(e) => {
                    const next = [...ctx];
                    next[index] = e.target.value;
                    onCtxChange(next);
                  }}
                  className="w-full resize-y bg-transparent text-[13px] leading-relaxed text-[#3d3d3a] focus:outline-none"
                />
                <button
                  type="button"
                  aria-label="删除此条上下文"
                  onClick={() => onCtxChange(ctx.filter((_, i) => i !== index))}
                  className="mt-0.5 shrink-0 cursor-pointer rounded p-1 text-[#8e8b82]"
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        ) : (
          <p className="rounded-lg border border-dashed border-[#e6dfd8] bg-[#faf9f5]/50 px-3.5 py-2.5 text-[13px] text-[#8e8b82]">
            无前置上下文（例如可测试 missing-05「三个都一起」与 pass-02 的差异）。
          </p>
        )}

        <div className="flex gap-2">
          <Input
            aria-label="新增上下文消息"
            value={newCtxLine}
            onChange={(e) => setNewCtxLine(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                handleAddCtx();
              }
            }}
            placeholder="追加一条上下文，如 assistant: 当前有两个超时..."
            className="editorial-input h-9 flex-1 px-3 text-[13px]"
          />
          <Button
            variant="secondary"
            size="sm"
            onPress={handleAddCtx}
            className="h-9 shrink-0 rounded-lg border border-[#e6dfd8] bg-[#faf9f5] px-3 text-[13px] font-medium text-[#141413]"
          >
            <Plus size={14} />
            添加
          </Button>
        </div>
      </div>

      {/* Current turn input */}
      <div className="space-y-2 border-t border-[#e6dfd8] pt-5">
        <label htmlFor="intake-user-input" className="text-[14px] font-medium text-[#252523]">
          本轮用户输入（input）
        </label>
        <TextArea
          id="intake-user-input"
          rows={3}
          value={input}
          onChange={(e) => onInputChange(e.target.value)}
          placeholder="输入任意需求，例如：把最近的审计记录导出一份给安全组…"
          className="editorial-input w-full resize-y px-3.5 py-2.5 text-[15px] text-[#141413] placeholder:text-[#8e8b82]"
        />
      </div>

      {/* Mode & rewrite toggle */}
      <div className="space-y-4 border-t border-[#e6dfd8] pt-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-[13px] font-medium text-[#252523]">判定引擎</span>
          <div className="flex flex-wrap gap-1.5">
            {(
              [
                { id: 'rule', label: '本地规则（零模型）' },
                { id: 'stub', label: '20题基准桩' },
                { id: 'live_llm', label: '真模型 API' },
              ] as const
            ).map((opt) => (
              <button
                key={opt.id}
                type="button"
                onClick={() => onModeChange(opt.id)}
                className={`cursor-pointer rounded-lg border px-2.5 py-1 text-[12px] font-medium transition-colors ${
                  mode === opt.id
                    ? 'border-[#cc785c] bg-[#faf9f5] text-[#141413]'
                    : 'border-[#e6dfd8] bg-transparent text-[#6c6a64]'
                }`}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        {mode === 'live_llm' ? (
          <div className="space-y-2.5 rounded-lg border border-[#e6dfd8] bg-[#faf9f5] p-3.5">
            <div className="flex items-center justify-between">
              <span className="flex items-center gap-1.5 text-[12px] font-medium text-[#252523]">
                <Sparkles size={13} className="text-[#cc785c]" />
                OpenAI 兼容接口（仅前端直连测试，不落盘）
              </span>
              <Chip
                size="sm"
                variant="soft"
                className="rounded-full bg-[#efe9de] px-2 font-mono-code text-[10px] text-[#6c6a64]"
              >
                no-tools
              </Chip>
            </div>
            <Input
              aria-label="OPENAI_BASE_URL"
              value={llmConfig.baseUrl}
              onChange={(e) => onLlmConfigChange({ ...llmConfig, baseUrl: e.target.value })}
              placeholder="https://api.openai.com/v1"
              className="editorial-input h-9 w-full px-3 font-mono-code text-[12px]"
            />
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Input
                aria-label="OPENAI_API_KEY"
                type="password"
                value={llmConfig.apiKey}
                onChange={(e) => onLlmConfigChange({ ...llmConfig, apiKey: e.target.value })}
                placeholder="sk-..."
                className="editorial-input h-9 w-full px-3 font-mono-code text-[12px]"
              />
              <Input
                aria-label="OPENAI_MODEL"
                value={llmConfig.model}
                onChange={(e) => onLlmConfigChange({ ...llmConfig, model: e.target.value })}
                placeholder="gpt-4o-mini"
                className="editorial-input h-9 w-full px-3 font-mono-code text-[12px]"
              />
            </div>
          </div>
        ) : null}

        <div className="flex items-center justify-between gap-3 rounded-lg border border-[#e6dfd8] bg-[#faf9f5] px-3.5 py-2.5">
          <div>
            <p className="text-[13px] font-medium text-[#141413]">开启 Harness 改写优化</p>
            <p className="text-[12px] text-[#6c6a64]">
              按 Issue #34 约定默认关闭；开启后对表达不清项生成 Diff 确认卡
            </p>
          </div>
          <Switch
            isSelected={enableRewrite}
            onChange={onEnableRewriteChange}
            aria-label="开启 Harness 改写优化"
            className="flex items-center"
          >
            <Switch.Control className="flex h-6 w-11 items-center rounded-full bg-[#e6dfd8] p-0.5 transition-colors data-[selected=true]:bg-[#cc785c]">
              <Switch.Thumb className="h-5 w-5 rounded-full bg-white transition-transform data-[selected=true]:translate-x-5" />
            </Switch.Control>
          </Switch>
        </div>

        <div className="flex flex-wrap items-center gap-3 pt-1">
          <Button
            variant="primary"
            isDisabled={isRunning || !input.trim()}
            onPress={onRun}
            className="h-10 flex-1 rounded-lg bg-[#cc785c] px-5 text-[14px] font-medium text-white active:bg-[#a9583e] disabled:bg-[#e6dfd8] disabled:text-[#6c6a64]"
          >
            <Play size={15} />
            {isRunning ? '正在 Eval…' : '运行输入门禁 Eval'}
          </Button>
          <Button
            variant="secondary"
            onPress={onReset}
            className="h-10 rounded-lg border border-[#e6dfd8] bg-[#faf9f5] px-4 text-[14px] font-medium text-[#141413]"
          >
            <RotateCcw size={14} />
            重置
          </Button>
        </div>
      </div>
    </div>
  );
}
