import { Workflow } from 'lucide-react';

const AUTOMATIONS = [
  {
    id: 'auto-01',
    name: '每夜审计账本快照',
    schedule: 'cron 0 2 * * *',
    sandbox: 'Docker · 只读根目录 · 无网络',
    status: '启用',
    last_run: '2026-12-21 02:00 · 成功',
  },
  {
    id: 'auto-02',
    name: 'A2UI 目录回归（20 题）',
    schedule: 'cron 0 */6 * * *',
    sandbox: 'Docker · 只读根目录 · 无网络',
    status: '启用',
    last_run: '2026-12-21 18:00 · 成功',
  },
  {
    id: 'auto-03',
    name: '依赖漂移巡检',
    schedule: 'cron 30 9 * * 1',
    sandbox: 'Docker · 只读根目录 · 无网络',
    status: '暂停',
    last_run: '2026-12-15 09:30 · 等待批准后暂停',
  },
];

/** 自动化视图（示例数据）。 */
export function AutomationView() {
  return (
    <div className="wb-scroll h-full min-h-0 overflow-y-auto px-5 py-4">
      <div className="mx-auto flex max-w-[780px] flex-col gap-3">
        <header className="wb-row flex items-center gap-2">
          <Workflow size={16} className="text-[var(--color-muted)]" />
          <h1 className="text-[15px] font-semibold text-[var(--color-ink)]">自动化</h1>
          <span className="rounded-full border border-[var(--color-hairline)] px-2 py-0.5 text-[11px] text-[var(--color-muted)]">
            示例数据
          </span>
        </header>

        <div className="wb-card overflow-x-auto">
          <table className="w-full min-w-[620px] border-collapse text-left text-[12.5px]">
            <thead>
              <tr className="border-b border-[var(--color-hairline)] text-[11px] uppercase tracking-[0.08em] text-[var(--color-muted)]">
                <th className="px-3 py-2 font-semibold">名称</th>
                <th className="px-3 py-2 font-semibold">计划</th>
                <th className="px-3 py-2 font-semibold">沙箱</th>
                <th className="px-3 py-2 font-semibold">状态</th>
                <th className="px-3 py-2 font-semibold">最近运行</th>
              </tr>
            </thead>
            <tbody>
              {AUTOMATIONS.map((a) => (
                <tr
                  key={a.id}
                  className="wb-row border-b border-[var(--color-hairline-soft)] text-[var(--color-body)] last:border-b-0 hover:bg-[var(--color-surface-soft)]"
                >
                  <td className="px-3 py-1.5 font-medium text-[var(--color-ink)]">{a.name}</td>
                  <td className="wb-mono px-3 py-1.5 text-[11.5px]">{a.schedule}</td>
                  <td className="px-3 py-1.5 text-[11.5px] text-[var(--color-muted)]">{a.sandbox}</td>
                  <td className="px-3 py-1.5">
                    <span
                      className={`text-[11.5px] font-medium ${
                        a.status === '启用'
                          ? 'text-[var(--color-success)]'
                          : 'text-[var(--color-warning)]'
                      }`}
                    >
                      {a.status}
                    </span>
                  </td>
                  <td className="wb-mono px-3 py-1.5 text-[11.5px] text-[var(--color-muted)]">
                    {a.last_run}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
