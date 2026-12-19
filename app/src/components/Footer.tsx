import { SpikeMark } from './SpikeMark';

export function Footer() {
  return (
    <footer className="mt-24 bg-[#181715] py-16 text-[#a09d96]">
      <div className="mx-auto max-w-[1200px] px-6">
        <div className="flex flex-col justify-between gap-8 border-b border-white/10 pb-10 md:flex-row md:items-end">
          <div className="space-y-3">
            <div className="flex items-center gap-2.5 text-[#faf9f5]">
              <SpikeMark size={20} className="text-[#faf9f5]" />
              <span className="font-display text-[22px] tracking-[-0.02em]">nano-agent</span>
            </div>
            <p className="max-w-md text-[14px] leading-relaxed text-[#a09d96]">
              输入门禁交互验证台：Prompt Eval + Harness 改写 + A2UI v1.0 声明式用户接入。
              严格对齐 Issue #34 四档判定与两个零容忍红线。
            </p>
          </div>
          <div className="flex flex-wrap gap-6 text-[13px] font-mono-code text-[#a09d96]">
            <span>Protocol: A2UI v1.0</span>
            <span>Catalog: basic + extended/Diff</span>
            <span>UI: HeroUI v3 + React 19</span>
          </div>
        </div>
        <div className="mt-6 flex flex-wrap items-center justify-between gap-4 text-[13px] text-[#8e8b82]">
          <span>Warm-canvas editorial design system · docs/design.md</span>
          <span>MIT OR Apache-2.0</span>
        </div>
      </div>
    </footer>
  );
}
