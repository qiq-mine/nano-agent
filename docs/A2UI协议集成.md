# A2UI 协议集成

A2UI 是 Agent 与渲染器之间的声明式 UI 协议：Agent 发送扁平组件列表 +
数据模型 JSON，渲染器用原生组件渲染，用户交互以 `action` 事件回传，
无需下发 HTML/JS。本仓库实现 Agent 侧（Rust），渲染器在客户端
（如 `@a2ui/web_core` + basic catalog 的原生实现）。目标版本为官方
**v1.0**（`version:"1.0"`，`@path`/`@call`/`@catalogId`）。

## 模块（`nano-a2ui`，门面 `nano_agent::a2ui`）

| 模块 | 内容 |
| --- | --- |
| `messages` | v1.0 线协议：`AgentMessage`（createSurface/updateComponents/updateDataModel/deleteSurface/callRendererFunction/agentFunctionResponse）、`RendererMessage`（action/callAgentFunction/rendererFunctionResponse）、`Component`、`FunctionCall`、渲染器能力 `RendererCapabilities` |
| `catalog` | `Catalog` 契约、官方 basic catalog（18 组件/14 函数，组件 schema 带必填/枚举/动态绑定约束）、扩展 catalog `Catalog::extended()`（`EXTENDED_CATALOG_ID`，在 basic 上增加 `Diff` 组件用于 added/from_ctx 标色）、能力协商 `select_catalog`、结构校验（组件 id 模式/root/唯一 id/子引用/`ChildList` 对象/`@path` 与 JSON Pointer 转义/`@call`/action/函数存在性与 `allowedCallers`/`requiresUserActivation`）、双向消息校验 `validate_message`/`validate_renderer_message`、函数参数与 resume 载荷的 JSON Schema 校验（类型数组、`const`/`enum`、`properties`/`additionalProperties`、`items`、数值/长度/数量边界、`allOf`/`anyOf`/`oneOf`/`not`、`if`/`then`/`else`、`format` 日期/时间/日期时间、`pattern` 无依赖正则子集；未知 `format` 按注解忽略） |
| `builder` | `SurfaceBuilder` 确定性建面：扁平列表、`event_action`、数据模型累积、`ChoicePicker`（单选/多选）、`DateTimeInput`（date/time/datetime）、`date_range`（`Row` + 两个日期输入组合）、扩展 catalog 的 `Diff` 差异卡（`ChoiceOption`/`DiffLine`/`DiffKind`）；`extended_catalog()` 声明 `EXTENDED_CATALOG_ID` |
| `registry` | `SurfaceRegistry`：create 去重（重放幂等）、`(surface, thread, catalog)` 归属冲突、surface↔interrupt 配对；提前出现的 interrupt 先记为 pending，不伪造 surface 创建，待真正 `register_create` 时接管 |
| `bridge` | 出站 `send`/`try_send`/`try_send_all`/`render`/`ask_ui`/`ask_ui_with_schema`/`request_approval_ui`、`outbound_messages`/`translate`（含状态通道白名单投影）、入站 `action_to_command_for_interrupt`（校验 action 必填字段、surface、声明过的 action/来源组件与 `response_schema`）与 `action_to_command_for_interrupt_with_metadata`（resume 值带 `context` + `action` 元信息） |
| `generate` | `A2uiModel` 包装任意 `ChatModel` 注入 catalog 系统提示；`parse_agent_messages` 解析单对象/数组/JSONL 的模型输出并校验；`emit_parsed` 经校验后下发，任意消息投递失败即报错 |
| `functions` | v1.0 函数调用：`FunctionRegistry` 白名单分发 `callAgentFunction`（`dispatch_with_catalog` 校验函数/Schema；按 `functionCallId` 幂等缓存并拒绝同 id 冲突）；`PendingCalls` 关联 `callRendererFunction` 与回包（恰好一次，拒绝重复 pending 注册，跨实例/重启不重置 id） |

## 与引擎的对应

- 出站消息走流：运行启用 `StreamMode::A2ui` 时为原生模式，未启用时桥接
  回退到 `StreamMode::Custom`；关键路径使用可失败的 `try_send`/`try_send_all`
  （`StreamSendError` 区分模式未启用、缓冲区满、接收端断开），失败即中止。
- 暂停在 `NodeContext::interrupt_with_response_schema()`：`ask_ui`/`ask_ui_with_schema`
  先发消息再 raise 中断，负载含 `surfaceId` 与从消息推导的 `expectedActions`；
  后者可挂自定义 `response_schema` 做入站校验；
  重放时按当前中断调用序号对照 `resume_values` 判断该次调用是否已应答，
  只跳过已应答调用的重发（同一节点后续新的 `ask_ui` 仍会发送）。
  `request_approval_ui` 默认附带批准/拒绝的 `response_schema`。治理审批另走 `tool_approval_messages`：展示精确参数、diff、风险与 grant 范围，resume 必须带回 `approval_id`、`nonce`、`args_hash`。A2UI 校验 surface / schema，不负责授权。
- 恢复用 `Command::resume(Resume::ById)`：默认 resume 值是 `action` 的已解析
  `context`；需要动作名/来源组件/时间戳做路由或审计时改用
  `action_to_command_for_interrupt_with_metadata`，resume 值为
  `{"context": ..., "action": {"name", "surfaceId", "sourceComponentId",
  "timestamp", ...}}`，其中 `response_schema` 仍只校验 `context`。两条路径都先校验必填
  字段、surfaceId、声明过的 action 名称/来源组件（若中断带 `expectedActions`）与中断
  `response_schema`。
- 会话边界是 `RunnableConfig.thread_id` + checkpoint；A2UI 面板状态在
  渲染器侧，`sendDataModel:true` 时渲染器会把完整数据模型以
  `a2uiRendererDataModel` 元数据随后续消息带回。

## 渲染器对接（传输层在调用方）

本 crate 不提供 HTTP 服务。典型接法：

1. **启动 run**：`compiled.stream(input, &config, [StreamMode::A2ui, StreamMode::Values])`，
   逐个取流片段，以 `outbound_messages`/`translate` 得到信封，逐行
   以 SSE/WebSocket 发给渲染器。流缓冲有界；持续排空，否则关键 A2UI
   暂停路径会把投递失败上报为节点错误而不是静默丢失。
2. **收到 action**：从暂停状态取 `Interrupt`（id + payload），先协商
   渲染器能力（`a2uiRendererCapabilities` → `select_catalog`，不支持则
   降级纯文本），再由 `action_to_command_for_interrupt` 生成命令，
   以相同 `thread_id` 调 `compiled.stream(command, …)` 继续并继续推流。
3. **函数调用（v1.0）**：渲染器 `callAgentFunction` 交给
   `FunctionRegistry::dispatch_with_catalog`（校验函数存在性/调用方权限/
   参数 Schema；白名单外回 `UNKNOWN_FUNCTION`，非法调用回
   `INVALID_FUNCTION_CALL`，同 id 不同调用回 `CALL_ID_CONFLICT`，同 id
   重试返回首次结果不重复执行）；Agent 需要渲染器函数时用
   `PendingCalls::begin` 生成消息推流，收到 `rendererFunctionResponse` 后
   `complete` 取结果。

## 注意事项

- 图状态 ≠ Data Model：用 `DataModelProjection` 白名单通道投影，避免
  内部通道外泄。
- `surfaceId` 在一个渲染器会话内唯一且创建后 catalog 不可变；多图/子图
  共享渲染器时用 `scoped_surface_id(thread, name)` 加前缀。
- `action.context` 是不可信输入，务必走 schema 校验后再 resume；
  模型输出必须先经 `parse_agent_messages` 校验再下发。

示例：`cargo run -p nano-a2ui --example approval_card`。
