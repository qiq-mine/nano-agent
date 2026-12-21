import type { Action, AgentMessage } from './types';
import type {
  RuntimeApprovalResponseRequest,
  RuntimeInteractionRequest,
  RuntimePendingApproval,
  RuntimePendingInteraction,
  RuntimePendingQuestion,
  RuntimeQuestionResponseRequest,
} from '../intake/evidence';

const APPROVAL_ACTIONS = new Set([
  'approve',
  'reject',
  'allow_session',
  'edit',
]);

/** Returns the runtime-provided A2UI createSurface message for a pending interaction. */
export function pendingA2uiMessage(pending: RuntimePendingInteraction): AgentMessage | null {
  const messages = pending.a2ui ?? [];
  for (const message of messages) {
    if (
      typeof message === 'object' &&
      message !== null &&
      'createSurface' in message &&
      message.createSurface &&
      typeof message.createSurface === 'object'
    ) {
      return message;
    }
  }
  return null;
}

/** Converts an A2UI renderer action on a runtime pending card into the HTTP respond request. */
export function pendingActionToRequest(
  pending: RuntimePendingInteraction,
  action: Action,
): RuntimeInteractionRequest {
  if (pending.kind === 'tool_approval') {
    return approvalActionToRequest(pending, action);
  }
  return questionActionToRequest(pending, action);
}

function approvalActionToRequest(
  pending: RuntimePendingApproval,
  action: Action,
): RuntimeApprovalResponseRequest {
  if (!APPROVAL_ACTIONS.has(action.name)) {
    throw new Error(`未知 approval 动作: ${action.name}`);
  }
  const approvalAction = action.name as RuntimeApprovalResponseRequest['action'];
  const request: RuntimeApprovalResponseRequest = {
    kind: 'tool_approval',
    interaction_id: pending.interaction_id,
    nonce: pending.nonce,
    args_hash: pending.args_hash,
    action: approvalAction,
  };
  if (approvalAction === 'edit') {
    request.arguments = parseEditArguments(action.context.arguments);
  }
  if (approvalAction === 'allow_session' && pending.display?.grant_scope !== undefined) {
    request.grant_scope = pending.display.grant_scope;
  }
  const reason = action.context.reason;
  if (typeof reason === 'string' && reason.trim()) {
    request.reason = reason.trim();
  }
  return request;
}

function questionActionToRequest(
  pending: RuntimePendingQuestion,
  action: Action,
): RuntimeQuestionResponseRequest {
  if (action.name !== 'answer_question') {
    throw new Error(`未知 question 动作: ${action.name}`);
  }
  const answer = action.context.answer;
  if (typeof answer !== 'string' || !answer.trim()) {
    throw new Error('question answer 不能为空');
  }
  const trimmed = answer.trim();
  if (!pending.allow_free_text && pending.options.length > 0 && !pending.options.includes(trimmed)) {
    throw new Error(`question answer 必须是允许选项之一: ${pending.options.join(', ')}`);
  }
  return {
    kind: 'question',
    interaction_id: pending.interaction_id,
    answer: trimmed,
  };
}

function parseEditArguments(value: unknown): Record<string, unknown> {
  let parsed = value;
  if (typeof parsed === 'string') {
    try {
      parsed = JSON.parse(parsed);
    } catch {
      throw new Error('edit arguments 必须是合法 JSON');
    }
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new Error('edit arguments 必须是 JSON 对象');
  }
  return parsed as Record<string, unknown>;
}

/** Summarizes runtime source metadata shown on pending cards. */
export function pendingSourceInfo(pending: RuntimePendingInteraction): Array<[string, string]> {
  const info: Array<[string, string]> = [
    ['source', 'runtime pending API'],
    ['session', pending.session_id],
    ['interaction', pending.interaction_id],
    ['expires', new Date(pending.expires_at_ms).toISOString()],
  ];
  const source = pending.display?.source;
  if (source) {
    if (typeof source.execution_id === 'string' && source.execution_id) {
      info.push(['execution', source.execution_id]);
    }
    if (typeof source.submission_id === 'string' && source.submission_id) {
      info.push(['turn', source.submission_id]);
    }
    if (typeof source.tool_name === 'string' && source.tool_name) {
      info.push(['tool', source.tool_name]);
    }
  }
  return info;
}
