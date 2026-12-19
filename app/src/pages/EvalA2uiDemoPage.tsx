import { Card } from '@heroui/react';

interface EvalA2uiDemoPageProps {
  principal: string;
}

export function EvalA2uiDemoPage({ principal }: EvalA2uiDemoPageProps) {
  return (
    <main className="mx-auto max-w-[1200px] px-6 pt-12">
      <section className="space-y-4 pb-12">
        <span className="inline-flex rounded-full bg-[#cc785c] px-3 py-1 caption-uppercase text-white">
          Issue #34 · Eval + A2UI
        </span>
        <h1 className="display-xl max-w-3xl">
          在任务进入执行图前，先完成输入完整性门禁与 A2UI 人机协同。
        </h1>
        <p className="max-w-2xl text-[16px] text-[#3d3d3a]">
          当前操作主体：<span className="font-mono-code text-[#141413]">{principal}</span>
        </p>
      </section>

      <Card className="rounded-xl border border-[#e6dfd8] bg-[#efe9de] p-8 shadow-none">
        <Card.Title className="text-[18px] font-medium text-[#141413]">
          eval-a2ui-demo 工作台脚手架就绪
        </Card.Title>
        <Card.Description className="mt-2 text-[14px] text-[#6c6a64]">
          后续模块将依次接入 A2UI v1.0 协议引擎、20 题基准评测集、声明式组件渲染器与暗色协议透视面板。
        </Card.Description>
      </Card>
    </main>
  );
}
