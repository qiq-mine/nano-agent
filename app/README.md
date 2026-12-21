# nano-agent · Governed Agent 工作台 + Eval/A2UI 验证台

基于 **HeroUI v3 + React 19 + Tailwind CSS v4** 搭建：

- **`#/` 工作台主界面（Issue #95）**：Cursor 暖奶油编辑风的 governed agent workbench——三栏布局（会话列表 / 会话 transcript / 审批面板）、五阶段步骤时间线、审批收件箱（grant 范围 / effects / diff / 快捷键）、A2UI 表面卡、审计账本（账本 / Trace / Eval 三表分离）、⌘K 命令面板、明暗主题。当前运行在 mock adapter 上（界面标注「示例数据」），数据访问已抽象为 `src/workbench/types.ts` 的 `WorkbenchAdapter` 接口，后续直接替换为 nano-runtime 的 HTTP/SSE 实现。
- **`#/eval-a2ui-demo` 验证台（Issue #34）**：输入门禁交互验证台（严格遵循 Issue #95 前的暖奶油编辑风视觉体系），用于端到端体验与验证 Prompt Eval + 确定性改写 + A2UI v1.0 用户接入流程。20 题与规则来自仓库 [`fixtures/intake/`](../fixtures/intake/)，与 Rust runtime 的 `run_eval_suite` 共用同一套 JSON。

## 启动与验证

```bash
cd app
npm install
npm run dev      # 打开 http://localhost:5173/#/（工作台）；#/eval-a2ui-demo（验证台）
npm test         # 运行 A2UI 校验、工作台 adapter 治理交互与 20 题零容忍红线单元测试
npm run build    # 生产构建 + TypeScript 严格校验
```

## 已覆盖的验证能力

- **20 题起步评测集**：支持按 `pass(7) / rewrite(4) / missing_info(5) / human(4)` 筛选点选，保留 `pass-02 ↔ missing-05` 上下文对照组；
- **三种判定引擎切换**：本地确定性规则（零模型）、20 题基准桩、以及可选 OpenAI 兼容真模型接口（`no-tools` + 风险规则始终前置）；
- **A2UI v1.0 声明式渲染器**：组件白名单校验 + `@path` 数据绑定 + `response_schema` 与业务规则二次门禁，覆盖 `TextField`、`ChoicePicker`（单选/多选）、`DateTimeInput`（含 `start <= end` 日期范围校验）、`CheckBox`、`Button` 及扩展目录 `Diff`（`added` / `from_ctx` / `removed` 分色高亮）；
- **暗色协议透视面板**：实时查看 A2UI v1.0 出站信封、`principal + ISO 8601` 审计时间线、一键跑完 20 题回归并核对两条零容忍红线，以及把新样本导出为标准 `cases.jsonl`。
