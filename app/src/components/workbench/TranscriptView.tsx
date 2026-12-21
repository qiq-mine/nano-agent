import { useState } from 'react';
import { CheckCircle2, LayoutPanelLeft, ListTodo } from 'lucide-react';
import { SurfaceRenderer } from '../../a2ui/SurfaceRenderer';
import type {
  ComposerMode,
  Session,
  Transcript,
  WorkbenchActions,
} from '../../workbench/types';
import {
  COMPOSER_MODE_META,
  SESSION_STATUS_META,
  formatClock,
} from '../../workbench/meta';
import { StepTimeline } from './StepTimeline';
import { Composer } from './Composer';

interface TranscriptViewProps {
  session: Session;
  transcript: Transcript;
  actions: WorkbenchActions;
  principal: string;
  busy: boolean;
}

function UserMessage({
  text,
  createdAt,
  mode,
  attachments,
}: {
  text: string;
  createdAt: string;
  mode?: string;
  attachments?: string[];
}) {
  return (
    <div className="wb-card max-w-[780px] px-4 py-3">
      <p className="wb-reading whitespace-pre-wrap break-words text-[var(--color-ink)]">{text}</p>
      {/* 已发送消息的 meta 行：所选模式 + 时间 + 附件 */}
      <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-[var(--color-muted)]">
        {mode ? (
          <span>
            模式：<span className="text-[var(--color-body)]">{COMPOSER_MODE_META[mode as keyof typeof COMPOSER_MODE_META]?.label ?? mode}</span>
          </span>
        ) : null}
        {attachments?.map((name) => (
          <span key={name} className="wb-mono">
            附件 {name}
          </span>
        ))}
        <span className="wb-mono ml-auto">{formatClock(createdAt)} UTC</span>
      </div>
    </div>
  );
}

function PlanCard({ todos }: { todos: Transcript['plan'] }) {
  if (todos.length === 0) return null;
  const doneCount = todos.filter((t) => t.done).length;
  return (
    <div className="wb-card px-4 py-3.5">
      <div className="wb-row flex items-center gap-2">
        <ListTodo size={15} className="text-[var(--color-muted)]" />
        <span className="text-[13px] font-semibold text-[var(--color-ink)]">计划</span>
        <span className="wb-mono ml-auto text-[11.5px] text-[var(--color-muted)]">
          {doneCount}/{todos.length}
        </span>
      </div>
      <ul className="mt-2.5 flex flex-col gap-1.5">
        {todos.map((todo) => (
          <li key={todo.todo_id} className="flex items-start gap-2.5">
            <span
              className={`mt-[3px] flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
                todo.done
                  ? 'border-[var(--color-success)] bg-[var(--color-success)]/15 text-[var(--color-success)]'
                  : 'border-[var(--color-hairline-strong)]'
              }`}
              aria-hidden="true"
            >
              {todo.done ? <CheckCircle2 size={11} /> : null}
            </span>
            <span
              className={`min-w-0 flex-1 text-[13.5px] leading-[1.55] ${
                todo.done
                  ? 'text-[var(--color-muted)] line-through decoration-[var(--color-hairline-strong)]'
                  : 'text-[var(--color-body)]'
              }`}
            >
              {todo.text}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** A2UI 卡：强边框 + 「交互界面」眉标，与聊天气泡区分；提交后转只读已提交态。 */
function A2uiCard({
  transcript,
  onSubmit,
  busy,
}: {
  transcript: Transcript;
  onSubmit: () => void;
  busy: boolean;
}) {
  const a2ui = transcript.a2ui;
  const [submitted, setSubmitted] = useState(false);
  if (!a2ui) return null;
  const readOnly = submitted || a2ui.submitted;

  const handleSubmit = () => {
    setSubmitted(true);
    onSubmit();
  };

  return (
    <div className="wb-card-strong overflow-hidden">
      <div className="wb-row flex items-center gap-2 border-b border-[var(--color-hairline-strong)] bg-[var(--color-surface-soft)] px-4">
        <LayoutPanelLeft size={14} className="text-[var(--color-muted)]" />
        <span className="caption-uppercase text-[10px] text-[var(--color-ink)]">交互界面</span>
        <span className="wb-mono text-[11px] text-[var(--color-muted)]">{a2ui.surface_id}</span>
        {readOnly ? (
          <span className="ml-auto inline-flex items-center gap-1.5 rounded-full bg-[var(--color-success)]/12 px-2 py-0.5 text-[11px] font-medium text-[var(--color-success)]">
            <CheckCircle2 size={11} />
            已提交 · 只读
          </span>
        ) : null}
      </div>
      <div className="relative p-4">
        <div
          aria-disabled={readOnly}
          className={readOnly ? 'pointer-events-none select-none opacity-60' : ''}
        >
          <SurfaceRenderer
            message={a2ui.message}
            interrupt={null}
            error={null}
            onAction={() => handleSubmit()}
          />
        </div>
        {readOnly ? (
          <p className="mt-3 text-[11.5px] text-[var(--color-muted)]">
            提交已写入审计账本（principal + ISO 8601），界面转为只读已提交态。示例数据。
          </p>
        ) : null}
      </div>
    </div>
  );
}

export function TranscriptView({
  session,
  transcript,
  actions,
  principal,
  busy,
}: TranscriptViewProps) {
  const statusMeta = SESSION_STATUS_META[session.status];
  const [composerMode, setComposerMode] = useState<ComposerMode>('execute');
  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* 会话头 */}
      <header className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-[var(--color-hairline)] px-5 py-3">
        <h1 className="min-w-0 flex-1 truncate text-[15px] font-semibold text-[var(--color-ink)]">
          {session.title}
        </h1>
        <span className={`inline-flex items-center gap-1.5 text-[12px] font-medium ${statusMeta.textClass}`}>
          <span className={`h-2 w-2 rounded-full ${statusMeta.dotClass}`} aria-hidden="true" />
          {statusMeta.label}
        </span>
        <span className="rounded-full border border-[var(--color-hairline)] px-2 py-0.5 text-[11px] text-[var(--color-muted)]">
          示例数据
        </span>
      </header>

      {/* 阅读区 */}
      <div className="wb-scroll min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <div className="mx-auto flex max-w-[780px] flex-col gap-4">
          {transcript.messages
            .filter((m) => m.role === 'user')
            .map((message) => (
              <UserMessage
                key={message.message_id}
                text={message.text}
                createdAt={message.created_at}
                mode={message.mode}
                attachments={message.attachments}
              />
            ))}

          <PlanCard todos={transcript.plan} />

          <div className="wb-card px-4 py-4">
            <div className="wb-row mb-3 flex items-center gap-2">
              <span className="caption-uppercase text-[10px] text-[var(--color-muted)]">
                步骤时间线
              </span>
              <span className="wb-mono text-[11px] text-[var(--color-muted)]">
                {transcript.steps.length} steps
              </span>
            </div>
            <StepTimeline steps={transcript.steps} />
          </div>

          <A2uiCard
            transcript={transcript}
            busy={busy}
            onSubmit={() => {
              void actions.submitA2ui({ session_id: session.session_id, submitted_by: principal });
            }}
          />
        </div>
      </div>

      {/* Composer */}
      <div className="border-t border-[var(--color-hairline)] bg-[var(--color-canvas-soft)] px-5 py-3">
        <div className="mx-auto max-w-[780px]">
          <Composer
            mode={composerMode}
            onModeChange={setComposerMode}
            onSend={(text, mode, attachments) => {
              void actions.sendMessage({
                session_id: session.session_id,
                text,
                mode,
                attachments,
              });
            }}
            disabled={busy}
          />
          <p className="mt-1.5 text-[11px] text-[var(--color-muted)]">
            示例数据 · 发送仅追加会话消息，不触发真实运行
          </p>
        </div>
      </div>
    </div>
  );
}
