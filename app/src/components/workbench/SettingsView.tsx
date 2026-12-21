import { ShieldCheck } from 'lucide-react';
import type { SandboxBoundary } from '../../workbench/types';
import { ThemeToggle } from './ThemeToggle';

interface SettingsViewProps {
  principal: string;
  onPrincipalChange: (value: string) => void;
  sandbox: SandboxBoundary;
}

/** 设置：主题 / principal / 沙箱边界 / 数据源说明。 */
export function SettingsView({ principal, onPrincipalChange, sandbox }: SettingsViewProps) {
  return (
    <div className="wb-scroll h-full min-h-0 overflow-y-auto px-5 py-4">
      <div className="mx-auto flex max-w-[640px] flex-col gap-4">
        <h1 className="text-[15px] font-semibold text-[var(--color-ink)]">设置</h1>

        <section className="wb-card px-4 py-4">
          <h2 className="wb-row text-[13px] font-semibold text-[var(--color-ink)]">外观</h2>
          <p className="mt-1 text-[12px] text-[var(--color-muted)]">
            明 / 暗 / 跟随系统；偏好存 localStorage，首帧前应用避免闪烁。diff 与原始日志在明暗主题下都保持深色机器区。
          </p>
          <div className="mt-3">
            <ThemeToggle />
          </div>
        </section>

        <section className="wb-card px-4 py-4">
          <h2 className="wb-row text-[13px] font-semibold text-[var(--color-ink)]">Principal</h2>
          <p className="mt-1 text-[12px] text-[var(--color-muted)]">
            审批回执与审计条目记录的操作主体。
          </p>
          <input
            value={principal}
            onChange={(e) => onPrincipalChange(e.target.value)}
            aria-label="当前操作主体 Principal"
            className="editorial-input wb-mono mt-3 h-9 w-full max-w-[320px] px-3 text-[12.5px]"
          />
        </section>

        <section className="wb-card px-4 py-4">
          <h2 className="wb-row flex items-center gap-2 text-[13px] font-semibold text-[var(--color-ink)]">
            <ShieldCheck size={14} className="text-[var(--color-muted)]" />
            沙箱边界
          </h2>
          <ul className="mt-2 flex flex-col gap-1.5 text-[12.5px] text-[var(--color-body)]">
            <li>运行时：{sandbox.runtime}</li>
            <li>根文件系统：{sandbox.rootFs}</li>
            <li>网络：{sandbox.network ? '允许（按命令级审批放行）' : '默认拒绝（按命令级审批放行）'}</li>
          </ul>
        </section>

        <section className="wb-card px-4 py-4">
          <h2 className="wb-row text-[13px] font-semibold text-[var(--color-ink)]">数据源</h2>
          <p className="mt-1 text-[12.5px] leading-[1.6] text-[var(--color-body)]">
            当前工作台运行在 <span className="wb-mono text-[12px]">mock</span> adapter
            上，全部内容为示例数据。数据访问已收敛为{' '}
            <span className="wb-mono text-[12px]">WorkbenchAdapter</span> 接口
            （sessions / approvals / audit / usage），后续可直接替换为
            nano-runtime 的 HTTP/SSE 实现，无需改动界面层。
          </p>
        </section>
      </div>
    </div>
  );
}
