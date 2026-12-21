import { useEffect, useMemo, useState, type ReactNode } from 'react';
import {
  Button,
  Checkbox,
  CheckboxGroup,
  Chip,
  Input,
  Label,
  Radio,
  RadioGroup,
  Separator,
  TextArea,
  TextField,
} from '@heroui/react';
import { AlertCircle, Calendar, Check, ShieldCheck } from 'lucide-react';
import {
  BASIC_CATALOG_ID,
  EXTENDED_CATALOG_ID,
  getByPointer,
  isDataBinding,
  resolveValue,
  setByPointer,
  validateComponentsWhitelist,
  type A2uiComponent,
  type Action,
  type AgentMessage,
  type ChoiceOption,
  type ComponentAction,
  type DiffLine,
  type InterruptPayload,
} from './types';

interface SurfaceRendererProps {
  message: AgentMessage;
  interrupt: InterruptPayload | null;
  error: string | null;
  onAction: (action: Action) => void;
}

function readStringValue(value: unknown, dataModel: Record<string, unknown>): string {
  const resolved = resolveValue(value, dataModel);
  if (typeof resolved === 'string') return resolved;
  if (resolved === null || resolved === undefined) return '';
  if (typeof resolved === 'object') return JSON.stringify(resolved);
  return String(resolved);
}

function readStringArrayValue(value: unknown, dataModel: Record<string, unknown>): string[] {
  const resolved = resolveValue(value, dataModel);
  if (Array.isArray(resolved)) {
    return resolved.map((item) => String(item));
  }
  if (typeof resolved === 'string' && resolved.length > 0) {
    return [resolved];
  }
  return [];
}

function DiffBlock({ title, lines }: { title?: string; lines: DiffLine[] }) {
  return (
    <div className="dark-chrome-surface overflow-hidden border border-white/10">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-white/10 px-5 py-3.5">
        <div className="flex items-center gap-2.5">
          <span className="h-2.5 w-2.5 rounded-full bg-[#6e6c64]" />
          <span className="font-mono-code text-[13px] font-medium text-[#f2f0ea]">
            {title ?? 'Diff'}
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-3 text-[11px] font-mono-code text-[#a09d96]">
          <span className="inline-flex items-center gap-1.5">
            <span className="h-2 w-2 rounded-full bg-[#5b8dd6]" />
            from_ctx 上下文展开
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="h-2 w-2 rounded-full bg-[#1f8a65]" />
            added 待确认补充
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="h-2 w-2 rounded-full bg-[#cf2d56]" />
            removed 原文/卡点
          </span>
        </div>
      </div>

      <div className="dark-chrome-code m-4 overflow-x-auto py-2 font-mono-code text-[13px] leading-[1.65]">
        {lines.map((line, index) => {
          const styleByKind: Record<
            DiffLine['kind'],
            { row: string; gutter: string; badge?: { label: string; cls: string } }
          > = {
            unchanged: {
              row: 'text-[#f2f0ea]',
              gutter: ' ',
            },
            removed: {
              row: 'bg-[#cf2d56]/20 text-[#f4a9bc]',
              gutter: '-',
            },
            added: {
              row: 'bg-[#1f8a65]/25 text-[#8fd8b8]',
              gutter: '+',
              badge: {
                label: 'ADDED',
                cls: 'bg-[#1f8a65] text-white',
              },
            },
            from_ctx: {
              row: 'bg-[#5b8dd6]/18 text-[#a9c3ef]',
              gutter: '↳',
              badge: {
                label: 'FROM_CTX',
                cls: 'bg-[#5b8dd6]/25 text-[#a9c3ef] border border-[#5b8dd6]/40',
              },
            },
          };
          const cfg = styleByKind[line.kind] ?? styleByKind.unchanged;
          return (
            <div
              key={`${index}-${line.kind}`}
              className={`flex items-start gap-3 px-4 py-1.5 ${cfg.row}`}
            >
              <span className="w-5 shrink-0 select-none text-right text-[#6e6c64]">
                {index + 1}
              </span>
              <span className="w-3 shrink-0 select-none font-semibold">{cfg.gutter}</span>
              <span className="min-w-0 flex-1 whitespace-pre-wrap break-words">{line.text}</span>
              {cfg.badge ? (
                <span
                  className={`shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium tracking-[0.08em] ${cfg.badge.cls}`}
                >
                  {cfg.badge.label}
                </span>
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function SurfaceRenderer({
  message,
  interrupt,
  error,
  onAction,
}: SurfaceRendererProps) {
  const createPayload = 'createSurface' in message ? message.createSurface : null;
  const surfaceId = createPayload?.surfaceId ?? '';
  const catalogId = createPayload?.catalogId ?? BASIC_CATALOG_ID;
  const components = createPayload?.components ?? [];

  const [dataModel, setDataModel] = useState<Record<string, unknown>>(
    () => structuredClone(createPayload?.dataModel ?? {}),
  );

  useEffect(() => {
    setDataModel(structuredClone(createPayload?.dataModel ?? {}));
  }, [surfaceId, createPayload]);

  const whitelistError = useMemo(() => validateComponentsWhitelist(components), [components]);

  const componentMap = useMemo(() => {
    const map = new Map<string, A2uiComponent>();
    for (const comp of components) {
      map.set(comp.id, comp);
    }
    return map;
  }, [components]);

  if (!createPayload) {
    return null;
  }

  if (whitelistError) {
    return (
      <div className="rounded-xl border border-[var(--color-error)]/40 bg-[var(--color-error)]/10 p-6 text-[var(--color-error)]">
        <div className="flex items-center gap-2 font-medium">
          <AlertCircle size={18} />
          <span>A2UI 组件白名单校验失败</span>
        </div>
        <p className="mt-2 text-[14px]">{whitelistError}</p>
      </div>
    );
  }

  const updatePath = (pointer: string, nextVal: unknown) => {
    setDataModel((prev) => setByPointer(prev, pointer, nextVal));
  };

  const triggerComponentAction = (comp: A2uiComponent) => {
    const actionProp = comp.action as ComponentAction | undefined;
    if (!actionProp?.event?.name) return;
    const rawContext = actionProp.event.context ?? {};
    const resolvedContext = resolveValue(rawContext, dataModel) as Record<string, unknown>;
    const action: Action = {
      name: actionProp.event.name,
      surfaceId,
      sourceComponentId: comp.id,
      catalogId,
      timestamp: new Date().toISOString(),
      context: resolvedContext,
      userMessage: actionProp.event.userMessage,
    };
    onAction(action);
  };

  const renderNode = (id: string): ReactNode => {
    const comp = componentMap.get(id);
    if (!comp) return null;

    switch (comp.component) {
      case 'Column': {
        const children = Array.isArray(comp.children) ? (comp.children as string[]) : [];
        return (
          <div key={comp.id} className="flex flex-col gap-5">
            {children.map((childId) => renderNode(childId))}
          </div>
        );
      }

      case 'Row': {
        const children = Array.isArray(comp.children) ? (comp.children as string[]) : [];
        const hasInputs = children.some((childId) => {
          const kind = componentMap.get(childId)?.component;
          return kind === 'DateTimeInput' || kind === 'TextField';
        });
        if (hasInputs) {
          return (
            <div key={comp.id} className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              {children.map((childId) => renderNode(childId))}
            </div>
          );
        }
        return (
          <div key={comp.id} className="flex flex-wrap items-center gap-3 pt-1">
            {children.map((childId) => renderNode(childId))}
          </div>
        );
      }

      case 'Card': {
        const childId = typeof comp.child === 'string' ? comp.child : '';
        return (
          <div
            key={comp.id}
            className="rounded-xl border border-[var(--color-hairline)] bg-[var(--color-surface-card)] p-6"
          >
            {renderNode(childId)}
          </div>
        );
      }

      case 'Divider':
        return <Separator key={comp.id} className="my-1 bg-[var(--color-hairline)]" />;

      case 'Text': {
        const text = readStringValue(comp.text, dataModel);
        const variant = typeof comp.variant === 'string' ? comp.variant : 'body';
        if (variant === 'h1' || variant === 'h2' || variant === 'h3') {
          return (
            <h3
              key={comp.id}
              className="text-[26px] font-semibold leading-[1.2] tracking-[-0.015em] text-[var(--color-ink)]"
            >
              {text}
            </h3>
          );
        }
        if (variant === 'caption') {
          return (
            <p key={comp.id} className="text-[13px] font-medium text-[var(--color-muted)]">
              {text}
            </p>
          );
        }
        return (
          <p key={comp.id} className="text-[15px] leading-relaxed text-[var(--color-body)]">
            {text}
          </p>
        );
      }

      case 'TextField': {
        const label = readStringValue(comp.label, dataModel);
        const placeholder = readStringValue(comp.placeholder, dataModel);
        const variant = typeof comp.variant === 'string' ? comp.variant : 'shortText';
        const binding = isDataBinding(comp.value) ? comp.value['@path'] : null;
        const currentValue = binding
          ? String(getByPointer(dataModel, binding) ?? '')
          : readStringValue(comp.value, dataModel);

        return (
          <TextField
            key={comp.id}
            value={currentValue}
            onChange={(val) => {
              if (binding) updatePath(binding, val);
            }}
            className="flex flex-col gap-2"
          >
            {label ? (
              <Label className="text-[14px] font-medium text-[var(--color-ink)]">{label}</Label>
            ) : null}
            {variant === 'longText' ? (
              <TextArea
                rows={3}
                placeholder={placeholder}
                className="editorial-input w-full resize-y px-3.5 py-2.5 text-[15px] text-[var(--color-ink)] placeholder:text-[var(--color-muted-soft)]"
              />
            ) : (
              <Input
                placeholder={placeholder}
                className="editorial-input h-10 w-full px-3.5 text-[15px] text-[var(--color-ink)] placeholder:text-[var(--color-muted-soft)]"
              />
            )}
          </TextField>
        );
      }

      case 'DateTimeInput': {
        const label = readStringValue(comp.label, dataModel);
        const binding = isDataBinding(comp.value) ? comp.value['@path'] : null;
        const currentValue = binding
          ? String(getByPointer(dataModel, binding) ?? '')
          : readStringValue(comp.value, dataModel);
        const enableDate = comp.enableDate !== false;
        const enableTime = comp.enableTime === true;
        const inputType =
          enableDate && enableTime ? 'datetime-local' : enableTime ? 'time' : 'date';

        return (
          <div key={comp.id} className="flex flex-col gap-2">
            {label ? (
              <label
                htmlFor={comp.id}
                className="flex items-center gap-1.5 text-[14px] font-medium text-[var(--color-ink)]"
              >
                <Calendar size={14} className="text-[var(--color-muted)]" />
                <span>{label}</span>
              </label>
            ) : null}
            <input
              id={comp.id}
              type={inputType}
              value={currentValue}
              onChange={(e) => {
                if (binding) updatePath(binding, e.target.value);
              }}
              className="editorial-input h-10 w-full px-3.5 font-mono-code text-[14px] text-[var(--color-ink)]"
            />
          </div>
        );
      }

      case 'ChoicePicker': {
        const label = readStringValue(comp.label, dataModel);
        const variant =
          typeof comp.variant === 'string' ? comp.variant : 'mutuallyExclusive';
        const options = Array.isArray(comp.options) ? (comp.options as ChoiceOption[]) : [];
        const binding = isDataBinding(comp.value) ? comp.value['@path'] : null;
        const selected = readStringArrayValue(comp.value, dataModel);

        if (variant === 'multipleSelection') {
          return (
            <div key={comp.id} className="flex flex-col gap-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[14px] font-medium text-[var(--color-ink)]">{label}</span>
                <span className="font-mono-code text-[12px] text-[var(--color-muted)]">
                  已选 {selected.length} / {options.length}
                </span>
              </div>
              <CheckboxGroup
                value={selected}
                onChange={(vals) => {
                  if (binding) updatePath(binding, vals);
                }}
                aria-label={label}
                className="grid grid-cols-1 gap-2 sm:grid-cols-2"
              >
                {options.map((opt) => {
                  const optLabel = readStringValue(opt.label, dataModel);
                  const isChecked = selected.includes(opt.value);
                  return (
                    <Checkbox
                      key={opt.value}
                      value={opt.value}
                      className={`flex cursor-pointer items-center gap-3 rounded-lg border px-3.5 py-2.5 transition-colors ${
                        isChecked
                          ? 'border-[var(--color-ink)] bg-[var(--color-surface-strong)] text-[var(--color-ink)]'
                          : 'border-[var(--color-hairline)] bg-[var(--color-surface-card)] text-[var(--color-body)]'
                      }`}
                    >
                      <Checkbox.Control className="flex h-4 w-4 shrink-0 items-center justify-center rounded border border-[var(--color-hairline-strong)] bg-[var(--color-surface-card)] data-[selected=true]:border-[var(--color-ink)] data-[selected=true]:bg-[var(--color-ink)] data-[selected=true]:text-white">
                        <Checkbox.Indicator>
                          {({ isSelected }) => (isSelected ? <Check size={12} /> : null)}
                        </Checkbox.Indicator>
                      </Checkbox.Control>
                      <Checkbox.Content className="font-mono-code text-[13px]">
                        {optLabel}
                      </Checkbox.Content>
                    </Checkbox>
                  );
                })}
              </CheckboxGroup>
            </div>
          );
        }

        const currentSingle = selected[0] ?? '';
        return (
          <div key={comp.id} className="flex flex-col gap-2.5">
            <span className="text-[14px] font-medium text-[var(--color-ink)]">{label}</span>
            <RadioGroup
              value={currentSingle}
              onChange={(val) => {
                if (binding) updatePath(binding, val ? [val] : []);
              }}
              aria-label={label}
              className="flex flex-col gap-2"
            >
              {options.map((opt) => {
                const optLabel = readStringValue(opt.label, dataModel);
                const isSelected = currentSingle === opt.value;
                return (
                  <Radio
                    key={opt.value}
                    value={opt.value}
                    className={`flex cursor-pointer items-center gap-3 rounded-lg border px-4 py-3 transition-colors ${
                      isSelected
                        ? 'border-[var(--color-ink)] bg-[var(--color-surface-strong)] text-[var(--color-ink)]'
                        : 'border-[var(--color-hairline)] bg-[var(--color-surface-card)] text-[var(--color-body)]'
                    }`}
                  >
                    <Radio.Control className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full border border-[var(--color-hairline-strong)] bg-[var(--color-surface-card)] data-[selected=true]:border-[var(--color-ink)]">
                      <Radio.Indicator className="h-2 w-2 rounded-full bg-[var(--color-ink)]" />
                    </Radio.Control>
                    <Radio.Content className="font-mono-code text-[14px]">
                      {optLabel}
                    </Radio.Content>
                  </Radio>
                );
              })}
            </RadioGroup>
          </div>
        );
      }

      case 'CheckBox': {
        const label = readStringValue(comp.label, dataModel);
        const binding = isDataBinding(comp.value) ? comp.value['@path'] : null;
        const checked = Boolean(resolveValue(comp.value, dataModel));
        return (
          <Checkbox
            key={comp.id}
            isSelected={checked}
            onChange={(val) => {
              if (binding) updatePath(binding, val);
            }}
            className="flex items-center gap-2.5"
          >
            <Checkbox.Control className="flex h-4 w-4 items-center justify-center rounded border border-[var(--color-hairline-strong)] bg-[var(--color-surface-card)] data-[selected=true]:border-[var(--color-ink)] data-[selected=true]:bg-[var(--color-ink)] data-[selected=true]:text-white">
              <Checkbox.Indicator>
                {({ isSelected }) => (isSelected ? <Check size={12} /> : null)}
              </Checkbox.Indicator>
            </Checkbox.Control>
            <Checkbox.Content className="text-[14px] text-[var(--color-ink)]">{label}</Checkbox.Content>
          </Checkbox>
        );
      }

      case 'Diff': {
        const title = comp.title ? readStringValue(comp.title, dataModel) : undefined;
        const lines = Array.isArray(comp.lines) ? (comp.lines as DiffLine[]) : [];
        return <DiffBlock key={comp.id} title={title} lines={lines} />;
      }

      case 'Button': {
        const childId = typeof comp.child === 'string' ? comp.child : '';
        const childComp = componentMap.get(childId);
        const btnText = childComp
          ? readStringValue(childComp.text, dataModel)
          : comp.id;
        const variant = typeof comp.variant === 'string' ? comp.variant : 'default';

        const buttonClasses =
          variant === 'primary'
            ? 'wb-btn-approve h-10 cursor-pointer px-5 text-[14px] font-medium'
            : variant === 'borderless'
              ? 'h-10 rounded-lg bg-transparent px-4 text-[14px] font-medium text-[var(--color-muted)] active:text-[var(--color-ink)]'
              : 'h-10 rounded-lg border border-[var(--color-hairline)] bg-[var(--color-surface-card)] px-5 text-[14px] font-medium text-[var(--color-ink)] active:bg-[var(--color-surface-strong)]';

        return (
          <Button
            key={comp.id}
            variant={variant === 'primary' ? 'primary' : variant === 'borderless' ? 'ghost' : 'secondary'}
            onPress={() => triggerComponentAction(comp)}
            className={buttonClasses}
          >
            {btnText}
          </Button>
        );
      }

      default:
        return null;
    }
  };

  return (
    <div className="rounded-xl border border-[var(--color-hairline-strong)] bg-[var(--color-surface-card)] p-6 sm:p-8">
      <div className="mb-5 flex flex-wrap items-center justify-between gap-2 border-b border-[var(--color-hairline)] pb-4">
        <div className="flex items-center gap-2">
          <ShieldCheck size={16} className="text-[var(--color-muted)]" />
          <span className="font-mono-code text-[12px] font-medium text-[var(--color-muted)]">
            surfaceId: <strong className="text-[var(--color-ink)]">{surfaceId}</strong>
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Chip
            size="sm"
            variant="soft"
            className="rounded-full bg-[var(--color-surface-card)] px-2.5 font-mono-code text-[11px] text-[var(--color-body)]"
          >
            {catalogId === EXTENDED_CATALOG_ID ? 'extended/v1 (Diff)' : 'basic/v1.0'}
          </Chip>
          {interrupt ? (
            <Chip
              size="sm"
              variant="soft"
              className="rounded-full bg-[var(--color-warning)]/12 px-2.5 font-mono-code text-[11px] text-[var(--color-warning)]"
            >
              interrupt: {interrupt.value.kind}
            </Chip>
          ) : null}
        </div>
      </div>

      {renderNode('root')}

      {error ? (
        <div
          role="alert"
          className="mt-5 flex items-start gap-2.5 rounded-lg border border-[var(--color-error)]/40 bg-[var(--color-error)]/10 px-4 py-3 text-[14px] text-[#a22f2f]"
        >
          <AlertCircle size={17} className="mt-0.5 shrink-0" />
          <span>{error}</span>
        </div>
      ) : null}
    </div>
  );
}
