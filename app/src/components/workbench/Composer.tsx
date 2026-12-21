import { useState, type KeyboardEvent } from 'react';
import { ArrowUp, FileText, Paperclip, X } from 'lucide-react';
import type { ComposerMode } from '../../workbench/types';
import { COMPOSER_MODE_META } from '../../workbench/meta';

const MODES: ComposerMode[] = ['execute', 'plan', 'ask'];
const DEMO_ATTACHMENT = 'policy.patch';

interface ComposerProps {
  mode: ComposerMode;
  onModeChange: (mode: ComposerMode) => void;
  onSend: (text: string, mode: ComposerMode, attachments: string[]) => void;
  disabled?: boolean;
}

/** 底部 composer：模式切换（执行/计划/询问）+ 附件 + 橙色发送按钮（橙=运行）。 */
export function Composer({ mode, onModeChange, onSend, disabled = false }: ComposerProps) {
  const [text, setText] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);

  const send = () => {
    const trimmed = text.trim();
    if (!trimmed || disabled) return;
    onSend(trimmed, mode, attachments);
    setText('');
    setAttachments([]);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      send();
    }
  };

  return (
    <div className="wb-card p-2.5">
      {/* 模式切换 */}
      <div className="flex items-center gap-2">
        <div
          role="radiogroup"
          aria-label="composer 模式"
          className="inline-flex items-center gap-0.5 rounded-lg bg-[var(--color-surface-soft)] p-0.5"
        >
          {MODES.map((m) => {
            const active = mode === m;
            return (
              <button
                key={m}
                type="button"
                role="radio"
                aria-checked={active}
                title={COMPOSER_MODE_META[m].hint}
                onClick={() => onModeChange(m)}
                className={`cursor-pointer rounded-md px-3 py-1 text-[12px] font-medium transition-colors ${
                  active
                    ? 'bg-[var(--color-surface-card)] text-[var(--color-ink)] border border-[var(--color-hairline)]'
                    : 'border border-transparent text-[var(--color-muted)] hover:text-[var(--color-ink)]'
                }`}
              >
                {COMPOSER_MODE_META[m].label}
              </button>
            );
          })}
        </div>
        <span className="hidden truncate text-[11px] text-[var(--color-muted)] sm:block">
          {COMPOSER_MODE_META[mode].hint}
        </span>
      </div>

      {/* 附件 chips */}
      {attachments.length > 0 ? (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {attachments.map((name) => (
            <span
              key={name}
              className="inline-flex items-center gap-1.5 rounded-md border border-[var(--color-hairline)] bg-[var(--color-surface-soft)] px-2 py-1 text-[11.5px] text-[var(--color-body)]"
            >
              <FileText size={11} className="text-[var(--color-muted)]" />
              <span className="wb-mono">{name}</span>
              <button
                type="button"
                aria-label={`移除附件 ${name}`}
                onClick={() => setAttachments((prev) => prev.filter((a) => a !== name))}
                className="cursor-pointer text-[var(--color-muted)] hover:text-[var(--color-ink)]"
              >
                <X size={11} />
              </button>
            </span>
          ))}
        </div>
      ) : null}

      <div className="mt-2 flex items-end gap-2">
        <button
          type="button"
          aria-label="添加附件"
          title="添加附件（示例数据）"
          onClick={() => {
            if (!attachments.includes(DEMO_ATTACHMENT)) {
              setAttachments((prev) => [...prev, DEMO_ATTACHMENT]);
            }
          }}
          className="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-lg text-[var(--color-muted)] hover:bg-[var(--color-surface-soft)] hover:text-[var(--color-ink)]"
        >
          <Paperclip size={15} />
        </button>
        <textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={handleKeyDown}
          rows={1}
          placeholder={
            mode === 'execute'
              ? '下达指令（Enter 发送，Shift+Enter 换行）…'
              : mode === 'plan'
                ? '要求产出计划与待办…'
                : '只读提问，不产生副作用…'
          }
          className="editorial-input wb-reading max-h-[140px] min-h-[38px] w-full flex-1 resize-y px-3 py-2"
        />
        <button
          type="button"
          onClick={send}
          disabled={!text.trim() || disabled}
          aria-label="发送"
          className="wb-btn-send flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center disabled:cursor-not-allowed disabled:opacity-40"
        >
          <ArrowUp size={15} strokeWidth={2.5} />
        </button>
      </div>
    </div>
  );
}
