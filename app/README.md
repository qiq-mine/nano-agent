# nano-agent · Eval/A2UI 验证台

基于 **HeroUI v3 + React 19 + Tailwind CSS v4** 搭建。

> 原 Issue #95 governed agent 工作台（OpenWorker Desktop / Cursor 应用形态借鉴）已标记为**非需求**并退役，决策记录见 [docs/工作台非需求决策.md](../docs/工作台非需求决策.md)。真实数据访问口径为 service HTTP/SSE（[docs/服务HTTP接口.md](../docs/服务HTTP接口.md)），由使用方自建前端。

- **`#/eval-a2ui-demo` 验证台（Issue #34，应用内唯一视图）**：输入门禁交互验证台（暖奶油编辑风视觉体系），用于端到端体验与验证 Prompt Eval + 确定性改写 + A2UI v1.0 用户接入流程。20 题与规则来自仓库 [`fixtures/intake/`](../fixtures/intake/)，与 Rust runtime 的 `run_eval_suite` 共用同一套 JSON。`#/`、已退役的 `#/inbox`、`#/audit` 等遗留 hash 均自动重定向到验证台。

## 启动与验证

```bash
cd app
npm install
npm run dev      # 打开 http://localhost:5173/#/eval-a2ui-demo
npm test         # 运行路由归一化、A2UI 校验与 20 题零容忍红线（含 live LLM fail-closed）单元测试
npm run build    # 生产构建 + TypeScript 严格校验
```

## 已覆盖的验证能力

- **20 题起步评测集**：支持按 `pass(7) / rewrite(4) / missing_info(5) / human(4)` 筛选点选，保留 `pass-02 ↔ missing-05` 上下文对照组；
- **三种判定引擎切换**：本地确定性规则（零模型）、20 题基准桩、以及可选 OpenAI 兼容真模型接口（`no-tools` + 风险规则始终前置；非 JSON 输出、未知风险标记、非法四要素编码、垃圾 missing 条目全部 fail-closed 拒绝，绝不伪造 pass）；
- **A2UI v1.0 声明式渲染器**：组件白名单校验 + `@path` 数据绑定 + `response_schema` 与业务规则二次门禁，覆盖 `TextField`、`ChoicePicker`（单选/多选）、`DateTimeInput`（含 `start <= end` 日期范围校验）、`CheckBox`、`Button` 及扩展目录 `Diff`（`added` / `from_ctx` / `removed` 分色高亮）；
- **暗色协议透视面板**：实时查看 A2UI v1.0 出站信封、`principal + ISO 8601` 审计时间线、一键跑完 20 题回归并核对两条零容忍红线，以及把新样本导出为标准 `cases.jsonl`。
