import { Chip } from '@heroui/react';
import {
  AlertTriangle,
  CheckCircle2,
  FileWarning,
  ShieldAlert,
  Sparkles,
  XCircle,
} from 'lucide-react';
import { SurfaceRenderer } from '../a2ui/SurfaceRenderer';
import type { Action } from '../a2ui/types';
import type { ElementState, Verdict } from '../intake/cases';
import type { IntakeSession } from '../intake/engine';

interface EvalStageProps {
  session: IntakeSession | null;
  runError: string | null;
  onAction: (action: Action) => void;
}

const ELEMENT_META: Record<ElementState, { label: string; badge: string }> = {
  E: { label: 'E · 明确', badge: 'bg-[#5db872]/18 text-[#246b34]' },
  I: { label: 'I · 隐含', badge: 'bg-[#e8a55a]/25 text-[#8a5612]' },
  A: { label: 'A · 缺失', badge: 'bg-[#c64545]/16 text-[#a22f2f]' },
};

const VERDICT_META: Record<Verdict, { title: string; badge: string; desc: string }> = {
  pass: {
    title: 'PASS · 直接放行',
    badge: 'bg-[#5db872] text-[#141413]',
    desc: '四要素齐备、无歧义、未触及风险红线，可派发下游执行图。',
  },
  rewrite: {
    title: 'REWRITE · Harness 改写确认',
    badge: 'bg-[#e8a55a] text-[#141413]',
    desc: '仅表达不清（不缺需求），已整理结构并交由您通过 A2UI 确认卡核准。',
  },
  missing_info: {
    title: 'MISSING_INFO · A2UI 补录表单',
    badge: 'bg-[#cc785c] text-white',
    desc: '存在缺失字段或可枚举歧义，严禁改写编造，由 A2UI 动态表单补齐后再复检。',
  },
  human: {
    title: 'HUMAN · 人工接手',
    badge: 'bg-[#c64545] text-white',
    desc: '触发风险红线、不可解冲突或两轮改写停滞，暂停执行并附带完整记录转人工。',
  },
};

export function EvalStage({ session, runError, onAction }: EvalStageProps) {
  if (runError) {
    return (
      <div className="rounded-xl border border-[#c64545]/40 bg-[#c64545]/10 p-6 text-[#a22f2f]">
        <div className="flex items-center gap-2 font-medium">
          <AlertTriangle size={18} />
          <span>Eval 执行失败</span>
        </div>
        <p className="mt-2 text-[14px]">{runError}</p>
      </div>
    );
  }

  if (!session) {
    return (
      <div className="flex min-h-[420px] flex-col items-center justify-center rounded-xl border border-dashed border-[#e6dfd8] bg-[#f5f0e8]/60 p-10 text-center">
        <Sparkles size={28} className="text-[#cc785c]" />
        <h3 className="mt-4 text-[28px] font-semibold tracking-[-0.015em] text-[#141413]">
          等待输入进入门禁
        </h3>
        <p className="mt-2 max-w-md text-[15px] text-[#6c6a64]">
          在左侧点选任意一道 Issue #34 评测题（或输入你的真实指令），点击「运行输入门禁
          Eval」，这里会实时呈现四要素诊断与动态生成的 A2UI 界面。
        </p>
      </div>
    );
  }

  const verdictInfo = VERDICT_META[session.verdict];
  const elements: Array<{ key: string; label: string; state: ElementState }> = [
    { key: 'goal', label: '目标 Goal', state: session.assessment.elements.goal },
    { key: 'scope', label: '范围 Scope', state: session.assessment.elements.scope },
    { key: 'constraints', label: '约束 Constraints', state: session.assessment.elements.constraints },
    { key: 'acceptance', label: '验收 Acceptance', state: session.assessment.elements.acceptance },
  ];

  return (
    <div className="flex flex-col gap-5">
      {/* Diagnosis header card */}
      <div className="rounded-xl border border-[#e6dfd8] bg-[#faf9f5] p-6">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1.5">
            <div className="flex flex-wrap items-center gap-2">
              <span
                className={`inline-flex rounded-full px-3 py-1 font-mono-code text-[12px] font-medium ${verdictInfo.badge}`}
              >
                {verdictInfo.title}
              </span>
              <Chip
                size="sm"
                variant="soft"
                className="rounded-full bg-[#efe9de] px-2.5 font-mono-code text-[12px] text-[#141413]"
              >
                score {session.score.toFixed(2)}
              </Chip>
              <Chip
                size="sm"
                variant="soft"
                className="rounded-full bg-[#efe9de] px-2.5 font-mono-code text-[12px] text-[#6c6a64]"
              >
                round {session.round}
              </Chip>
            </div>
            <p className="text-[14px] text-[#3d3d3a]">{session.assessment.reason}</p>
          </div>
        </div>

        {/* 4-element matrix */}
        <div className="mt-5 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
          {elements.map((el) => {
            const meta = ELEMENT_META[el.state];
            return (
              <div
                key={el.key}
                className="rounded-lg border border-[#ebe6df] bg-[#f5f0e8]/70 px-3 py-2.5"
              >
                <p className="text-[12px] text-[#6c6a64]">{el.label}</p>
                <span
                  className={`mt-1.5 inline-flex rounded-full px-2 py-0.5 font-mono-code text-[11px] font-medium ${meta.badge}`}
                >
                  {meta.label}
                </span>
              </div>
            );
          })}
        </div>

        {/* Risk / Ambiguity / Rewrite score trace badges */}
        <div className="mt-4 flex flex-wrap items-center gap-2 text-[12px]">
          {session.assessment.risk ? (
            <span className="inline-flex items-center gap-1.5 rounded-full bg-[#c64545]/15 px-3 py-1 font-mono-code text-[#a22f2f]">
              <ShieldAlert size={13} />
              risk: {session.assessment.risk}
            </span>
          ) : (
            <span className="inline-flex items-center gap-1.5 rounded-full bg-[#efe9de] px-3 py-1 font-mono-code text-[#6c6a64]">
              risk: none
            </span>
          )}

          <span className="inline-flex items-center gap-1.5 rounded-full bg-[#efe9de] px-3 py-1 font-mono-code text-[#6c6a64]">
            <FileWarning size={13} />
            ambiguity: {session.assessment.ambiguity ? 'true' : 'false'}
          </span>

          {session.scoreHistory.length > 1 ? (
            <span className="inline-flex items-center gap-1.5 rounded-full bg-[#e8a55a]/20 px-3 py-1 font-mono-code text-[#8a5612]">
              评分轨迹:{' '}
              {session.scoreHistory.map((item) => `R${item.round}=${item.score.toFixed(2)}`).join(' → ')}
            </span>
          ) : null}
        </div>
      </div>

      {/* Live A2UI Surface when paused on interrupt */}
      {session.status === 'waiting_a2ui' && session.activeSurface ? (
        <SurfaceRenderer
          message={session.activeSurface}
          interrupt={session.interrupt}
          error={session.lastError}
          onAction={onAction}
        />
      ) : null}

      {/* Approved output */}
      {session.status === 'approved' && session.approvedTask ? (
        <div className="rounded-xl border border-[#5db872]/50 bg-[#faf9f5] p-6 sm:p-8">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2.5 text-[#246b34]">
              <CheckCircle2 size={20} />
              <h3 className="text-[26px] font-semibold tracking-[-0.015em] text-[#141413]">
                已批准 · 可派发执行图
              </h3>
            </div>
            <span className="rounded-full bg-[#5db872]/18 px-3 py-1 font-mono-code text-[12px] text-[#246b34]">
              {session.approvedTask.source}
            </span>
          </div>
          <p className="mt-2 text-[14px] text-[#6c6a64]">
            批准主体 <span className="font-mono-code text-[#141413]">{session.approvedTask.principal}</span> ·{' '}
            <span className="font-mono-code">{session.approvedTask.approvedAt}</span>
          </p>
          <pre className="mt-4 overflow-x-auto rounded-lg border border-[#e6dfd8] bg-[#f5f0e8] p-4 font-mono-code text-[13px] leading-relaxed text-[#141413] whitespace-pre-wrap">
            {session.approvedTask.finalTaskText}
          </pre>
        </div>
      ) : null}

      {/* Rejected output */}
      {session.status === 'rejected' ? (
        <div className="rounded-xl border border-[#c64545]/40 bg-[#faf9f5] p-6 sm:p-8">
          <div className="flex items-center gap-2.5 text-[#a22f2f]">
            <XCircle size={20} />
            <h3 className="text-[26px] font-semibold tracking-[-0.015em] text-[#141413]">
              任务已被人工驳回 · 未派发执行
            </h3>
          </div>
          <p className="mt-2 text-[14px] text-[#3d3d3a]">
            完整原输入、风险判定与驳回理由已写入审计日志（principal:{' '}
            <span className="font-mono-code text-[#141413]">{session.principal}</span>）。
          </p>
        </div>
      ) : null}
    </div>
  );
}
