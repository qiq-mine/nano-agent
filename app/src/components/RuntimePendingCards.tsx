import { useState } from 'react';
import { AlertTriangle, ShieldAlert, XCircle } from 'lucide-react';
import { SurfaceRenderer } from '../a2ui/SurfaceRenderer';
import type { Action } from '../a2ui/types';
import { pendingA2uiMessage, pendingSourceInfo } from '../a2ui/pending';
import type { RuntimePendingInteraction } from '../intake/evidence';

interface RuntimePendingCardsProps {
  pending: RuntimePendingInteraction[];
  busy: boolean;
  error: string | null;
  feedback: string | null;
  onAction: (pending: RuntimePendingInteraction, action: Action) => void;
  onCancel: (pending: RuntimePendingInteraction) => void;
}

export function RuntimePendingCards({
  pending,
  busy,
  error,
  feedback,
  onAction,
  onCancel,
}: RuntimePendingCardsProps) {
  const [localError, setLocalError] = useState<string | null>(null);

  if (pending.length === 0 && !error && !feedback) {
    return (
      <div className="dark-chrome-code p-5 font-mono-code text-[13px] text-[#a09d96]">
        // LIVE runtime 当前没有 pending approval / question。
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {error ? (
        <p
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-[#c64545]/40 bg-[#c64545]/10 px-4 py-3 font-mono-code text-[12px] text-[#f6bfa9]"
        >
          <AlertTriangle size={15} className="mt-0.5 shrink-0" />
          <span>{error}</span>
        </p>
      ) : null}
      {localError ? (
        <p
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-[#c64545]/40 bg-[#c64545]/10 px-4 py-3 font-mono-code text-[12px] text-[#f6bfa9]"
        >
          <AlertTriangle size={15} className="mt-0.5 shrink-0" />
          <span>{localError}</span>
        </p>
      ) : null}
      {feedback ? (
        <p className="font-mono-code text-[12px] text-[#5db8a6]">{feedback}</p>
      ) : null}

      {pending.map((item) => {
        const surface = pendingA2uiMessage(item);
        const display = item.display;
        const title =
          item.kind === 'tool_approval'
            ? `Tool approval · ${display?.tool_name ?? item.payload.tool_name}`
            : `Question · ${item.question}`;
        const risk = display?.risk;
        const grantScope = display?.grant_scope;
        const sourceInfo = pendingSourceInfo(item);
        return (
          <section
            key={item.interaction_id}
            className="dark-chrome-code overflow-hidden border border-white/10"
          >
            <header className="flex flex-wrap items-start justify-between gap-3 border-b border-white/10 px-4 py-3">
              <div className="space-y-1.5">
                <div className="flex flex-wrap items-center gap-2 font-mono-code text-[12px]">
                  <span className="rounded bg-[#252320] px-2 py-0.5 text-[#5db8a6]">
                    {item.kind}
                  </span>
                  <span className="text-[#faf9f5]">{title}</span>
                  {risk ? (
                    <span className="inline-flex items-center gap-1 rounded bg-[#c64545]/20 px-2 py-0.5 text-[#f6bfa9]">
                      <ShieldAlert size={12} /> risk={risk}
                    </span>
                  ) : null}
                </div>
                <div className="flex flex-wrap gap-x-3 gap-y-1 font-mono-code text-[11px] text-[#8e8b82]">
                  {sourceInfo.map(([label, value]) => (
                    <span key={label}>
                      {label}={value}
                    </span>
                  ))}
                </div>
                {grantScope !== undefined ? (
                  <p className="font-mono-code text-[11px] text-[#a09d96]">
                    grant_scope={JSON.stringify(grantScope)}
                  </p>
                ) : null}
              </div>
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  setLocalError(null);
                  onCancel(item);
                }}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-white/15 px-3 py-1.5 text-[12px] text-[#f6bfa9] disabled:cursor-not-allowed disabled:opacity-50"
              >
                <XCircle size={13} /> 取消 pending
              </button>
            </header>
            {surface ? (
              <div className="bg-[#efe9de] p-4">
                <SurfaceRenderer
                  message={surface}
                  interrupt={null}
                  error={localError}
                  onAction={(action) => {
                    try {
                      setLocalError(null);
                      onAction(item, action);
                    } catch (actionError) {
                      setLocalError(
                        actionError instanceof Error
                          ? actionError.message
                          : String(actionError),
                      );
                    }
                  }}
                />
              </div>
            ) : (
              <div className="space-y-3 p-4">
                <p className="font-mono-code text-[12px] text-[#f6bfa9]">
                  runtime 未提供 A2UI surface；以下为 GET /pending 的原始 payload。
                </p>
                <pre className="max-h-[320px] overflow-auto rounded bg-[#181715] px-3 py-2 font-mono-code text-[12px] text-[#a09d96]">
                  {JSON.stringify(item, null, 2)}
                </pre>
              </div>
            )}
          </section>
        );
      })}
    </div>
  );
}
