import { describe, expect, it } from 'vitest';
import {
  pendingA2uiMessage,
  pendingActionToRequest,
  pendingSourceInfo,
} from './pending';
import type { Action } from './types';
import type {
  RuntimePendingApproval,
  RuntimePendingQuestion,
} from '../intake/evidence';

const approval: RuntimePendingApproval = {
  kind: 'tool_approval',
  interaction_id: 'approval-1',
  session_id: 's-1',
  execution_id: 'exec-1',
  status: 'pending',
  nonce: 'nonce-1',
  args_hash: 'args-hash',
  expires_at_ms: 2_000_000,
  payload: {
    kind: 'tool_approval',
    approval_id: 'approval-1',
    execution_id: 'exec-1',
    session_id: 's-1',
    submission_id: 'sub-1',
    attempt_id: 'att-1',
    call_id: 'call-1',
    tool_call_index: 0,
    tool_name: 'write_file',
    args_hash: 'args-hash',
    arguments_preview: { path: '/workspace/a.txt', content: 'hello' },
    effects: ['write_local'],
    reason: 'confirm write',
    risk: 'write_local',
    expires_at_ms: 2_000_000,
    nonce: 'nonce-1',
  },
  a2ui: [
    {
      version: '1.0',
      createSurface: {
        surfaceId: 'approval:approval-1',
        components: [],
      },
    },
    {
      version: '1.0',
      updateDataModel: { surfaceId: 'approval:approval-1', value: {} },
    },
  ],
  display: {
    surface_id: 'approval:approval-1',
    kind: 'tool_approval',
    tool_name: 'write_file',
    risk: 'write_local',
    grant_scope: { paths: ['/workspace'] },
    source: {
      session_id: 's-1',
      execution_id: 'exec-1',
      submission_id: 'sub-1',
      tool_name: 'write_file',
    },
  },
};

const question: RuntimePendingQuestion = {
  kind: 'question',
  interaction_id: 'q-1',
  session_id: 's-1',
  submission_id: 'sub-1',
  question: 'Which environment?',
  options: ['dev', 'prod'],
  allow_free_text: false,
  created_at_ms: 1_000,
  expires_at_ms: 2_000_000,
  status: 'pending',
  a2ui: [
    {
      version: '1.0',
      createSurface: {
        surfaceId: 'question:q-1',
        components: [],
      },
    },
  ],
  display: {
    surface_id: 'question:q-1',
    kind: 'question',
  },
};

function action(name: string, context: Record<string, unknown> = {}): Action {
  return {
    name,
    surfaceId: 'approval:approval-1',
    sourceComponentId: `${name}_btn`,
    timestamp: new Date().toISOString(),
    context,
  };
}

describe('runtime pending A2UI adapters', () => {
  it('selects the runtime createSurface message and exposes source metadata', () => {
    const message = pendingA2uiMessage(approval);
    expect(message).not.toBeNull();
    expect(message && 'createSurface' in message).toBe(true);
    if (message && 'createSurface' in message) {
      expect(message.createSurface.surfaceId).toBe('approval:approval-1');
    }
    expect(pendingA2uiMessage(question)).not.toBeNull();

    const source = Object.fromEntries(pendingSourceInfo(approval));
    expect(source.source).toBe('runtime pending API');
    expect(source.session).toBe('s-1');
    expect(source.interaction).toBe('approval-1');
    expect(source.tool).toBe('write_file');
    expect(source.execution).toBe('exec-1');
    expect(source.turn).toBe('sub-1');
  });

  it('maps approval actions to runtime-bound respond requests', () => {
    expect(
      pendingActionToRequest(
        approval,
        action('approve', { approval_id: 'spoofed', nonce: 'spoof', args_hash: 'spoof' }),
      ),
    ).toEqual({
      kind: 'tool_approval',
      interaction_id: 'approval-1',
      nonce: 'nonce-1',
      args_hash: 'args-hash',
      action: 'approve',
    });

    expect(pendingActionToRequest(approval, action('allow_session'))).toEqual({
      kind: 'tool_approval',
      interaction_id: 'approval-1',
      nonce: 'nonce-1',
      args_hash: 'args-hash',
      action: 'allow_session',
      grant_scope: { paths: ['/workspace'] },
    });

    expect(
      pendingActionToRequest(
        approval,
        action('edit', { arguments: '{"path":"/workspace/b.txt","content":"new"}' }),
      ),
    ).toEqual({
      kind: 'tool_approval',
      interaction_id: 'approval-1',
      nonce: 'nonce-1',
      args_hash: 'args-hash',
      action: 'edit',
      arguments: { path: '/workspace/b.txt', content: 'new' },
    });

    expect(() =>
      pendingActionToRequest(approval, action('edit', { arguments: '{bad json' })),
    ).toThrow(/JSON/);
    expect(() =>
      pendingActionToRequest(approval, action('edit', { arguments: [] })),
    ).toThrow(/JSON 对象/);
    expect(() => pendingActionToRequest(approval, action('unknown'))).toThrow(/未知/);
  });

  it('maps question answers and rejects empty or unknown actions', () => {
    expect(
      pendingActionToRequest(question, action('answer_question', { answer: ' prod ' })),
    ).toEqual({
      kind: 'question',
      interaction_id: 'q-1',
      answer: 'prod',
    });
    expect(() =>
      pendingActionToRequest(question, action('answer_question', { answer: '  ' })),
    ).toThrow(/不能为空/);
    expect(() =>
      pendingActionToRequest(question, action('answer_question', { answer: 'staging' })),
    ).toThrow(/允许选项/);
    expect(() => pendingActionToRequest(question, action('approve'))).toThrow(/未知/);
  });
});
