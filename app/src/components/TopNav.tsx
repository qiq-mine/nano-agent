import { Chip } from '@heroui/react';
import { SpikeMark } from './SpikeMark';

interface TopNavProps {
  principal: string;
  onPrincipalChange: (value: string) => void;
  activePath: string;
}

export function TopNav({ principal, onPrincipalChange, activePath }: TopNavProps) {
  return (
    <header className="sticky top-0 z-30 h-16 border-b border-[#e6dfd8] bg-[#faf9f5]/95 backdrop-blur-sm">
      <div className="mx-auto flex h-full max-w-[1200px] items-center justify-between gap-4 px-6">
        <div className="flex items-center gap-6">
          <a href="#/eval-a2ui-demo" className="flex items-center gap-2.5 text-[#141413]">
            <SpikeMark size={20} className="text-[#141413]" />
            <span className="text-[22px] font-semibold tracking-[-0.02em] text-[#141413]">
              nano-agent
            </span>
          </a>

          <nav className="hidden items-center gap-1 md:flex" aria-label="主导航">
            <a
              href="#/"
              className={`rounded-lg px-3.5 py-2 text-[14px] font-medium ${
                activePath === '/' ? 'bg-[#efe9de] text-[#141413]' : 'text-[#6c6a64]'
              }`}
            >
              工作台
            </a>
            <a
              href="#/eval-a2ui-demo"
              className={`rounded-lg px-3.5 py-2 text-[14px] font-medium ${
                activePath === '/eval-a2ui-demo'
                  ? 'bg-[#efe9de] text-[#141413]'
                  : 'text-[#6c6a64]'
              }`}
            >
              eval-a2ui-demo
            </a>
            <a
              href="https://github.com/qiq-mine/nano-agent/issues/34"
              target="_blank"
              rel="noreferrer"
              className="rounded-lg px-3.5 py-2 text-[14px] font-medium text-[#6c6a64]"
            >
              Issue #34
            </a>
          </nav>
        </div>

        <div className="flex items-center gap-3">
          <div className="hidden items-center gap-2 sm:flex">
            <span className="text-[12px] font-medium uppercase tracking-[1.2px] text-[#6c6a64]">
              Principal
            </span>
            <input
              aria-label="当前操作主体 Principal"
              value={principal}
              onChange={(e) => onPrincipalChange(e.target.value)}
              placeholder="operator@local"
              className="editorial-input h-9 w-44 px-3 font-mono-code text-[13px]"
            />
          </div>
          <Chip
            size="sm"
            variant="soft"
            className="rounded-full bg-[#efe9de] px-3 text-[12px] font-medium text-[#141413]"
          >
            A2UI v1.0
          </Chip>
        </div>
      </div>
    </header>
  );
}
