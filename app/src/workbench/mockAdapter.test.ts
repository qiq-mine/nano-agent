import { describe, expect, it } from 'vitest';
import { createWorkbenchAdapter } from './mockAdapter';

function pendingCount(approvals: { status: string }[]): number {
  return approvals.filter((a) => a.status === 'pending').length;
}

describe('mock workbench adapter (governance interactions)', () => {
  it('allow 写审计条目、徽标减一、解锁步骤并把会话置为 running', async () => {
    const adapter = createWorkbenchAdapter();
    const before = adapter.getSnapshot();
    expect(pendingCount(before.approvals)).toBe(2);
    const auditBefore = before.audit.length;
    const sess01 = before.sessions.find((s) => s.session_id === 'sess-01')!;
    expect(sess01.status).toBe('waiting_approval');

    await adapter.decide({
      approval_id: 'ap-01',
      decision: 'allow',
      scope: 'this_turn',
      principal: 'reviewer@nano-agent',
    });

    const after = adapter.getSnapshot();
    expect(pendingCount(after.approvals)).toBe(1);
    expect(after.audit.length).toBe(auditBefore + 1);
    const entry = after.audit[after.audit.length - 1];
    expect(entry.decision).toBe('allow');
    expect(entry.actor).toBe('reviewer@nano-agent');
    expect(entry.execution_id).toBe('exec-7f3a91c2');

    const receipt = after.approvals.find((a) => a.approval_id === 'ap-01')!;
    expect(receipt.status).toBe('approved');
    expect(receipt.decided_scope).toBe('this_turn');
    expect(receipt.decided_by).toBe('reviewer@nano-agent');
    expect(receipt.decided_at).not.toBeNull();

    const step = after.transcripts['sess-01'].steps.find(
      (s) => s.run_id === 'run-04',
    )!;
    expect(step.status).toBe('running');
    expect(step.blocked_by_approval).toBeNull();

    const sess = after.sessions.find((s) => s.session_id === 'sess-01')!;
    expect(sess.status).toBe('running');
  });

  it('deny 把被阻塞步骤置为 paused，会话进入 paused，审计记录 deny', async () => {
    const adapter = createWorkbenchAdapter();
    await adapter.decide({
      approval_id: 'ap-01',
      decision: 'deny',
      scope: 'this_turn',
      principal: 'reviewer@nano-agent',
    });
    const after = adapter.getSnapshot();
    const step = after.transcripts['sess-01'].steps.find((s) => s.run_id === 'run-04')!;
    expect(step.status).toBe('paused');
    const entry = after.audit[after.audit.length - 1];
    expect(entry.decision).toBe('deny');
    const sess = after.sessions.find((s) => s.session_id === 'sess-01')!;
    expect(sess.status).toBe('paused');
  });

  it('批准另一个会话的审批会同步其会话状态（徽标跨会话计数）', async () => {
    const adapter = createWorkbenchAdapter();
    await adapter.decide({
      approval_id: 'ap-02',
      decision: 'allow',
      scope: 'session',
      principal: 'reviewer@nano-agent',
    });
    const after = adapter.getSnapshot();
    expect(pendingCount(after.approvals)).toBe(1);
    const sess = after.sessions.find((s) => s.session_id === 'sess-02')!;
    expect(sess.status).toBe('running');
  });

  it('编辑后批准写入重评估备注，命令保留原始精确值', async () => {
    const adapter = createWorkbenchAdapter();
    await adapter.decide({
      approval_id: 'ap-01',
      decision: 'allow',
      scope: 'this_turn',
      edited_command: 'cargo test -p nano-runtime',
      principal: 'reviewer@nano-agent',
    });
    const after = adapter.getSnapshot();
    const receipt = after.approvals.find((a) => a.approval_id === 'ap-01')!;
    expect(receipt.decided_note).toBe('已按编辑后命令重新评估策略');
    expect(receipt.command).toBe('cargo test --workspace');
    expect(after.audit[after.audit.length - 1].note).toContain('grant_scope=this_turn');
  });

  it('A2UI 提交写审计条目并转为只读已提交态，重复提交被忽略', async () => {
    const adapter = createWorkbenchAdapter();
    const auditBefore = adapter.getSnapshot().audit.length;
    await adapter.submitA2ui({ session_id: 'sess-01', submitted_by: 'reviewer@nano-agent' });
    const once = adapter.getSnapshot();
    expect(once.transcripts['sess-01'].a2ui?.submitted).toBe(true);
    expect(once.audit.length).toBe(auditBefore + 1);
    await adapter.submitA2ui({ session_id: 'sess-01', submitted_by: 'reviewer@nano-agent' });
    expect(adapter.getSnapshot().audit.length).toBe(auditBefore + 1);
  });

  it('sendMessage 追加用户消息并携带 composer 模式', async () => {
    const adapter = createWorkbenchAdapter();
    await adapter.sendMessage({
      session_id: 'sess-01',
      text: '追加：优先验证 gate 单测',
      mode: 'plan',
      attachments: ['policy.patch'],
    });
    const after = adapter.getSnapshot();
    const messages = after.transcripts['sess-01'].messages;
    const last = messages[messages.length - 1];
    expect(last.role).toBe('user');
    expect(last.text).toBe('追加：优先验证 gate 单测');
    expect(last.mode).toBe('plan');
    expect(last.attachments).toEqual(['policy.patch']);
  });

  it('selectSession 更新选中会话且通知订阅者', () => {
    const adapter = createWorkbenchAdapter();
    let notified = 0;
    const unsubscribe = adapter.subscribe(() => {
      notified += 1;
    });
    adapter.selectSession('sess-02');
    expect(adapter.getSnapshot().selected_session_id).toBe('sess-02');
    expect(notified).toBe(1);
    unsubscribe();
  });
});
