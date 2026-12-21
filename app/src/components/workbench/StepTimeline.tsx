import { useState } from 'react';
import { ChevronDown } from 'lucide-react';
import type { RunStep } from '../../workbench/types';
import { STAGE_META, STEP_STATUS_META, formatDuration } from '../../workbench/meta';

interface StepTimelineProps {
  steps: RunStep[];
}

function StepItem({ step, isLast }: { step: RunStep; isLast: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const stageMeta = STAGE_META[step.stage];
  const statusMeta = STEP_STATUS_META[step.status];
  const canExpand = step.status === 'completed' && step.raw_output !== null;
  const blocked = step.status === 'waiting_approval';

  return (
    <li className="relative flex gap-3 pl-1">
      {/* 时间线 */}
      <div className="relative flex flex-col items-center">
        <span
          className={`mt-[9px] h-2 w-2 shrink-0 rounded-full ${statusMeta.dotClass}`}
          aria-hidden="true"
        />
        {isLast ? null : (
          <span
            className="mt-1 w-px flex-1 bg-[var(--color-hairline)]"
            aria-hidden="true"
          />
        )}
      </div>

      <div className={`min-w-0 flex-1 ${isLast ? '' : 'pb-3.5'}`}>
        <div
          className={`wb-row flex flex-wrap items-center gap-x-2.5 gap-y-1 ${canExpand ? 'cursor-pointer' : ''}`}
          onClick={canExpand ? () => setExpanded((v) => !v) : undefined}
          role={canExpand ? 'button' : undefined}
          aria-expanded={canExpand ? expanded : undefined}
        >
          <span className={`wb-stage-pill ${stageMeta.pillClass}`}>
            {stageMeta.label}
          </span>
          <code className="wb-mono text-[12.5px] text-[var(--color-ink)]">{step.tool}</code>
          <span className="min-w-0 flex-1 truncate text-[12.5px] text-[var(--color-body)]">
            {step.summary}
          </span>
          <span className="wb-mono text-[11px] text-[var(--color-muted)]">
            {formatDuration(step.duration_ms)}
          </span>
          <span
            className={`shrink-0 text-[11.5px] font-medium ${
              blocked ? 'wb-waiting-badge px-2 py-0.5' : statusMeta.textClass
            }`}
          >
            {statusMeta.label}
          </span>
          {canExpand ? (
            <ChevronDown
              size={13}
              className={`shrink-0 text-[var(--color-muted)] transition-transform ${
                expanded ? 'rotate-180' : ''
              }`}
            />
          ) : null}
        </div>

        {/* 展开显示暗色原始输出 */}
        {expanded && step.raw_output ? (
          <div className="wb-machine wb-mono mt-2 overflow-x-auto whitespace-pre-wrap break-words px-3.5 py-2.5 text-[12px] leading-[1.6]">
            {step.raw_output}
          </div>
        ) : null}
      </div>
    </li>
  );
}

/** 五阶段步骤时间线：阶段 pill + mono 工具名 + 摘要 + 时长；完成步骤可折叠。 */
export function StepTimeline({ steps }: StepTimelineProps) {
  if (steps.length === 0) return null;
  return (
    <ol className="flex flex-col">
      {steps.map((step, index) => (
        <StepItem key={step.run_id} step={step} isLast={index === steps.length - 1} />
      ))}
    </ol>
  );
}
