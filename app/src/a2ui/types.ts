export const PROTOCOL_VERSION = '1.0' as const;

export const BASIC_CATALOG_ID =
  'https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json';

export const EXTENDED_CATALOG_ID =
  'https://nano-harness.dev/a2ui/catalogs/extended/v1';

export const BASIC_COMPONENTS = [
  'Row',
  'Column',
  'List',
  'Card',
  'Tabs',
  'Modal',
  'Divider',
  'Text',
  'Image',
  'Icon',
  'Video',
  'AudioPlayer',
  'Button',
  'TextField',
  'CheckBox',
  'ChoicePicker',
  'Slider',
  'DateTimeInput',
] as const;

export const EXTENDED_COMPONENTS = [...BASIC_COMPONENTS, 'Diff'] as const;

export type AllowedComponentType = (typeof EXTENDED_COMPONENTS)[number];

export interface DataBinding {
  '@path': string;
}

export interface ActionEventSpec {
  name: string;
  userMessage?: string;
  context?: Record<string, unknown>;
}

export interface ComponentAction {
  event: ActionEventSpec;
}

export interface ChoiceOption {
  label: string | DataBinding;
  value: string;
}

export type DiffLineKind = 'unchanged' | 'added' | 'removed' | 'from_ctx';

export interface DiffLine {
  text: string;
  kind: DiffLineKind;
}

export interface A2uiComponent {
  id: string;
  component: AllowedComponentType;
  [key: string]: unknown;
}

export interface CreateSurfacePayload {
  surfaceId: string;
  catalogId?: string;
  sendDataModel?: boolean;
  components: A2uiComponent[];
  dataModel?: Record<string, unknown>;
  metadata?: Record<string, unknown>;
}

export interface UpdateComponentsPayload {
  surfaceId: string;
  components: A2uiComponent[];
}

export interface UpdateDataModelPayload {
  surfaceId: string;
  path?: string;
  value: unknown;
}

export interface DeleteSurfacePayload {
  surfaceId: string;
}

export type AgentMessage =
  | { version: typeof PROTOCOL_VERSION; createSurface: CreateSurfacePayload }
  | { version: typeof PROTOCOL_VERSION; updateComponents: UpdateComponentsPayload }
  | { version: typeof PROTOCOL_VERSION; updateDataModel: UpdateDataModelPayload }
  | { version: typeof PROTOCOL_VERSION; deleteSurface: DeleteSurfacePayload };

export interface Action {
  name: string;
  surfaceId: string;
  sourceComponentId: string;
  catalogId?: string;
  timestamp: string;
  context: Record<string, unknown>;
  userMessage?: string;
  metadata?: Record<string, unknown>;
}

export interface ActionMetadata {
  name: string;
  surfaceId: string;
  sourceComponentId: string;
  catalogId?: string;
  timestamp: string;
  userMessage?: string;
  metadata?: Record<string, unknown>;
}

export interface ActionResume {
  context: Record<string, unknown>;
  action: ActionMetadata;
}

export interface ExpectedAction {
  name: string;
  sourceComponentId: string;
}

export interface JsonSchema {
  type?: string | string[];
  const?: unknown;
  enum?: unknown[];
  required?: string[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  minItems?: number;
  maxItems?: number;
  minLength?: number;
  maxLength?: number;
  format?: 'date' | 'time' | 'date-time' | string;
  pattern?: string;
  oneOf?: JsonSchema[];
  anyOf?: JsonSchema[];
  allOf?: JsonSchema[];
}

export interface InterruptPayload {
  id: string;
  value: {
    surfaceId: string;
    kind: 'missing_info' | 'rewrite_confirm' | 'human_handoff';
    expectedActions: ExpectedAction[];
    prompt?: string;
  };
  response_schema?: JsonSchema;
}

export function isDataBinding(value: unknown): value is DataBinding {
  return (
    typeof value === 'object' &&
    value !== null &&
    '@path' in value &&
    typeof (value as Record<string, unknown>)['@path'] === 'string' &&
    Object.keys(value).length === 1
  );
}

export function dataPath(path: string): DataBinding {
  return { '@path': path };
}

export function getByPointer(model: Record<string, unknown>, pointer: string): unknown {
  if (!pointer || pointer === '/') return model;
  const tokens = pointer
    .replace(/^\//, '')
    .split('/')
    .map((t) => t.replace(/~1/g, '/').replace(/~0/g, '~'));
  let current: unknown = model;
  for (const token of tokens) {
    if (typeof current !== 'object' || current === null) return undefined;
    current = (current as Record<string, unknown>)[token];
  }
  return current;
}

export function setByPointer(
  model: Record<string, unknown>,
  pointer: string,
  value: unknown,
): Record<string, unknown> {
  const tokens = pointer
    .replace(/^\//, '')
    .split('/')
    .map((t) => t.replace(/~1/g, '/').replace(/~0/g, '~'));
  const clone: Record<string, unknown> = structuredClone(model);
  let cursor: Record<string, unknown> = clone;
  for (let i = 0; i < tokens.length - 1; i += 1) {
    const token = tokens[i];
    const next = cursor[token];
    if (typeof next !== 'object' || next === null || Array.isArray(next)) {
      cursor[token] = {};
    }
    cursor = cursor[token] as Record<string, unknown>;
  }
  const leaf = tokens[tokens.length - 1];
  if (leaf !== undefined) {
    cursor[leaf] = value;
  }
  return clone;
}

export function resolveValue(value: unknown, dataModel: Record<string, unknown>): unknown {
  if (isDataBinding(value)) {
    return getByPointer(dataModel, value['@path']);
  }
  if (Array.isArray(value)) {
    return value.map((item) => resolveValue(item, dataModel));
  }
  if (typeof value === 'object' && value !== null) {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value)) {
      out[k] = resolveValue(v, dataModel);
    }
    return out;
  }
  return value;
}

export function isValidDate(text: string): boolean {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  if (month < 1 || month > 12) return false;
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return day >= 1 && day <= days;
}

export function isValidTime(
  text: string,
  requireOffset = false,
  requireSeconds = false,
): boolean {
  const match =
    /^(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(?:([Zz])|([+-])(\d{2}):(\d{2}))?$/.exec(text);
  if (!match) return false;
  const hour = Number(match[1]);
  const minute = Number(match[2]);
  const second = match[3] !== undefined ? Number(match[3]) : undefined;
  const hasOffset = match[5] !== undefined || match[6] !== undefined;
  if (hour > 23 || minute > 59) return false;
  if (requireSeconds && second === undefined) return false;
  if (second !== undefined && second > 59) return false;
  if (requireOffset && !hasOffset) return false;
  if (match[6] !== undefined) {
    const oh = Number(match[7]);
    const om = Number(match[8]);
    if (oh > 23 || om > 59) return false;
  }
  return true;
}

export function isValidDateTime(text: string): boolean {
  const idx = text.search(/[Tt]/);
  if (idx < 0) return false;
  return isValidDate(text.slice(0, idx)) && isValidTime(text.slice(idx + 1), true, true);
}

function matchesKind(value: unknown, kind: string): boolean {
  switch (kind) {
    case 'null':
      return value === null;
    case 'boolean':
      return typeof value === 'boolean';
    case 'string':
      return typeof value === 'string';
    case 'number':
      return typeof value === 'number' && Number.isFinite(value);
    case 'integer':
      return typeof value === 'number' && Number.isInteger(value);
    case 'array':
      return Array.isArray(value);
    case 'object':
      return typeof value === 'object' && value !== null && !Array.isArray(value);
    default:
      return true;
  }
}

export function validateAgainstSchema(
  value: unknown,
  schema: JsonSchema,
  location = '$',
): string | null {
  if (schema.const !== undefined && JSON.stringify(value) !== JSON.stringify(schema.const)) {
    return `${location}: 必须等于 ${JSON.stringify(schema.const)}`;
  }
  if (
    schema.enum &&
    !schema.enum.some((item) => JSON.stringify(item) === JSON.stringify(value))
  ) {
    return `${location}: 必须是允许值之一 (${schema.enum.map(String).join(', ')})`;
  }
  if (schema.type !== undefined) {
    const types = Array.isArray(schema.type) ? schema.type : [schema.type];
    if (!types.some((t) => matchesKind(value, t))) {
      return `${location}: 类型应为 ${types.join(' | ')}`;
    }
  }
  if (schema.allOf) {
    for (const sub of schema.allOf) {
      const err = validateAgainstSchema(value, sub, location);
      if (err) return err;
    }
  }
  if (schema.anyOf) {
    const errors = schema.anyOf.map((sub) => validateAgainstSchema(value, sub, location));
    if (errors.every((e) => e !== null)) {
      return errors[0] ?? `${location}: 不满足任一 anyOf 分支`;
    }
  }
  if (schema.oneOf) {
    const matches = schema.oneOf.filter((sub) => validateAgainstSchema(value, sub, location) === null);
    if (matches.length !== 1) {
      return `${location}: 必须且只能匹配一个 oneOf 分支`;
    }
  }
  if (typeof value === 'string') {
    if (schema.minLength !== undefined && [...value].length < schema.minLength) {
      return `${location}: 长度不能少于 ${schema.minLength} 个字符`;
    }
    if (schema.maxLength !== undefined && [...value].length > schema.maxLength) {
      return `${location}: 长度不能超过 ${schema.maxLength} 个字符`;
    }
    if (schema.format === 'date' && !isValidDate(value)) {
      return `${location}: 必须为合法日期 YYYY-MM-DD`;
    }
    if (schema.format === 'time' && !isValidTime(value, false, false)) {
      return `${location}: 必须为合法时间 HH:MM(:SS)`;
    }
    if (schema.format === 'date-time' && !isValidDateTime(value)) {
      return `${location}: 必须为合法 ISO 8601 时间戳`;
    }
    if (schema.pattern) {
      const regex = new RegExp(schema.pattern);
      if (!regex.test(value)) {
        return `${location}: 不符合正则约束 ${schema.pattern}`;
      }
    }
  }
  if (Array.isArray(value)) {
    if (schema.minItems !== undefined && value.length < schema.minItems) {
      return `${location}: 至少需要选择 ${schema.minItems} 项`;
    }
    if (schema.maxItems !== undefined && value.length > schema.maxItems) {
      return `${location}: 最多只能选择 ${schema.maxItems} 项`;
    }
    if (schema.items) {
      for (let i = 0; i < value.length; i += 1) {
        const err = validateAgainstSchema(value[i], schema.items, `${location}[${i}]`);
        if (err) return err;
      }
    }
  }
  if (typeof value === 'object' && value !== null && !Array.isArray(value)) {
    const record = value as Record<string, unknown>;
    if (schema.required) {
      for (const req of schema.required) {
        if (!(req in record) || record[req] === undefined || record[req] === '') {
          return `${location}.${req}: 必填字段缺失`;
        }
      }
    }
    if (schema.properties) {
      for (const [k, sub] of Object.entries(schema.properties)) {
        if (k in record) {
          const err = validateAgainstSchema(record[k], sub, `${location}.${k}`);
          if (err) return err;
        }
      }
    }
    if (schema.additionalProperties === false && schema.properties) {
      for (const k of Object.keys(record)) {
        if (!(k in schema.properties)) {
          return `${location}.${k}: 不允许的未声明字段`;
        }
      }
    }
  }
  return null;
}

export function validateActionForInterrupt(
  action: Action,
  interrupt: InterruptPayload,
): { ok: true; resume: ActionResume } | { ok: false; error: string } {
  if (!action.name.trim()) return { ok: false, error: 'action.name 不能为空' };
  if (!action.surfaceId.trim()) return { ok: false, error: 'action.surfaceId 不能为空' };
  if (!action.sourceComponentId.trim()) {
    return { ok: false, error: 'action.sourceComponentId 不能为空' };
  }
  if (!isValidDateTime(action.timestamp)) {
    return { ok: false, error: 'action.timestamp 必须是合法 ISO 8601 时间戳' };
  }
  if (interrupt.value.surfaceId !== action.surfaceId) {
    return {
      ok: false,
      error: `surfaceId 不匹配: 期望 ${interrupt.value.surfaceId}，收到 ${action.surfaceId}`,
    };
  }
  const declared = interrupt.value.expectedActions;
  if (
    declared.length > 0 &&
    !declared.some(
      (item) =>
        item.name === action.name && item.sourceComponentId === action.sourceComponentId,
    )
  ) {
    return {
      ok: false,
      error: `未声明的动作 ${action.name} (来源组件 ${action.sourceComponentId})`,
    };
  }
  if (interrupt.response_schema) {
    const err = validateAgainstSchema(action.context, interrupt.response_schema);
    if (err) return { ok: false, error: `Schema 校验失败: ${err}` };
  }
  return {
    ok: true,
    resume: {
      context: action.context,
      action: {
        name: action.name,
        surfaceId: action.surfaceId,
        sourceComponentId: action.sourceComponentId,
        catalogId: action.catalogId,
        timestamp: action.timestamp,
        userMessage: action.userMessage,
        metadata: action.metadata,
      },
    },
  };
}

export function validateComponentsWhitelist(components: A2uiComponent[]): string | null {
  const allowed = new Set<string>(EXTENDED_COMPONENTS);
  for (const comp of components) {
    if (!allowed.has(comp.component)) {
      return `组件 ${comp.id} 使用了白名单之外的类型: ${comp.component}`;
    }
  }
  return null;
}
