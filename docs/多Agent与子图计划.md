# 多 Agent 与子图方案

> 状态：P1–P6 已落地。  
> ChatModel 已在 `nano-agent-openai` 落地，本文不改它的实现。  
> 写法约定：只按功能模块描述。

## 1. 要解决什么

当前库能跑单张状态图、对话循环、工具节点和中断恢复。缺两块会挡住多 Agent 用法：

1. **子图节点还没落地**（issue #29）。`StateGraph` 只能注册节点函数，不能把一张已编译图嵌进父图。检查点层已经按 `thread_id + checkpoint_ns` 分区，类型里也预留了 `NS_SEP`、`NS_END`、`TaskSnapshot.path`、`GraphTarget::Parent`，但引擎执行路径还没用上。
2. **多 Agent 没有推荐接法。** Planner → Worker → Reviewer 目前只能画在同一张图的不同节点里，或在异步节点内手动 `invoke` 另一张 `CompiledGraph`。这两种都能跑，但子循环内部的暂停、恢复、检查点命名空间不会自动接到父图。

另外两条已知差异不阻塞多 Agent 起步，排在子图节点（P2）之后：先做 #30，再做 #31。

- issue #30：`Command { resume, goto }` 的 goto 目标落在下一超步。
- issue #31：`interrupt_before` 会返回合成中断载荷。

生态侧：MCP 客户端、RAG 检索器仍缺。模型接入已由 `nano-agent-openai` 的 `OpenAiChatModel` 提供。MCP / RAG 另开计划。核心引擎继续不绑具体厂商 SDK。

## 2. 概念边界

| 名称 | 是什么 | 不是什么 |
| --- | --- | --- |
| SubGraph | 引擎能力：把一张 `CompiledGraph` 注册成父图节点，并接管命名空间、中断上浮、流命名空间 | Agent 抽象 |
| SubAgent | 用法：一个执行者把任务交给另一个执行者 | 必须用子图才能实现 |
| `ChatLoop` | 现成的单 Agent 模板：`ChatModel` + `ToolRegistry`，model → tools → model | 多 Agent 调度器 |
| `ChatModel` | 模型接口，产出下一条助手消息 | 子图或子 Agent |

对照用例里的子图只是把计数加一，没有模型。多 Agent 常常用子图承载子 `ChatLoop`，但子图本身不依赖模型。

## 3. 目标与非目标

### 目标

- 文档写清：今天就能用的多 Agent 接法，以及各自的检查点 / 中断边界。
- 预置一层薄辅助：把子 `ChatLoop` 做成 `Tool`，以及在节点里调用子图并处理「一次跑完」。
- 落地同 schema 子图节点，使父图能嵌套子图，子图 interrupt 可从父图恢复。
- 用子图承载 Worker `ChatLoop`，跑通 Planner → Worker → Reviewer 示例。
- conformance 的 `subgraph` 用例从已知差异改为对拍。
- P2 之后对齐 #30，再对齐 #31。

### 非目标

- 不改已经落地的 `ChatModel` / `nano-agent-openai` 实现。
- 第一期不做父/子状态字段不同的自动映射；需要时再加显式 mapper。
- 不把 MCP、向量库、某一家模型 SDK 加进 engine / graph / prebuilt 的默认依赖。
- MCP / RAG 不在本计划实施，另开计划。
- 不做分布式多机调度。
- 不 `cargo publish`。

## 4. 今天就能用的 SubAgent 接法

这些不依赖 #29。方案第一期先把它们写成文档和示例，避免多 Agent 被堵在子图上。

| 接法 | 做法 | 适用 | 边界 |
| --- | --- | --- | --- |
| 同图多节点 | Planner / Worker / Reviewer 注册进同一张 `StateGraph` | 共享状态、流程固定、要统一暂停恢复 | 角色之间没有独立检查点命名空间 |
| Agent 作为 Tool | 子 `ChatLoop` 外包成 `Tool`，父模型点名调用 | supervisor，由模型决定叫谁 | 当前 `Tool::call` 只有 JSON 参数，拿不到 `NodeContext`；子图 interrupt 不会自动变成父图 interrupt |
| 节点内 `invoke` | 异步节点里调用另一张 `CompiledGraph` | 流水线固定，但每个角色保留独立循环 | 父检查点只看到该节点最终写出；子图要可恢复须自备 checkpointer 和 `thread_id` / `checkpoint_ns` 约定 |
| `Send` 扇出 | Planner 一次派出多份任务给同一个 worker 节点 | 一个规划、多个并行执行 | Worker 是同图节点，不是独立子图 |
| handoff | 条件边或 `Command::goto` 把控制权交给另一个角色节点 | 对话权在角色间传递 | 状态仍是同一张图 |
| `Entrypoint` | 按 `task` 顺序调用各 Agent | 线性流水线、按 task 落盘 | 分支、并行、图级 interrupt 不如状态图直接 |
| 图外调度 | 应用代码依次 `invoke` 多张图 | 进程 / 服务隔离 | 暂停、流、审批由应用层自己串 |
| Store 黑板 | 各 Agent 读写 `Store`，不直接调用 | 跨会话松耦合 | 没有同步调用栈 |

选择规则：

- 要统一暂停恢复、共享一份状态：同图多节点。
- 父模型自己决定叫谁：Agent 作为 Tool。
- 子 Agent 要嵌在父图节点里，并且从子循环内部断点恢复：等子图节点落地。

## 5. 子图节点设计（#29）

### 5.1 第一期语义

与现有对照用例对齐：父图与子图使用同一套状态字段。父图把子图输出按同名通道写回。

```rust
parent.add_subgraph("child", child_compiled)
```

`add_node` 继续只接受节点函数，避免和现有重载搅在一起。

### 5.2 运行时约定

1. **编译**：`add_subgraph` 把子图包成父图上的一个 `NodeSpec`。子图内部节点名不提升到父图。
2. **检查点**：子图复用**父图本次运行**的 `CheckpointSaver`。子图编译时自带的 saver 在嵌套执行时不使用。`checkpoint_ns` 为：

   ```text
   {父ns}|{子图节点名}:{task_id}
   ```

   分隔符用已有的 `NS_SEP`（`|`）和 `NS_END`（`:`）。根图 `checkpoint_ns` 为空时，子图 ns 形如 `child:0:child:0` 这类由节点名和 task id 拼出的值；具体 task id 格式与现有 `{step}:{node}:{index}` 保持一致。
3. **无 checkpointer**：父图未挂 saver 时，子图同样不落盘；子图内 `interrupt` 按现有规则失败（可恢复中断需要 checkpointer）。
4. **输入输出**：进入子图时，把父图当前可读状态里与子图 schema 同名的通道作为子图输入。子图正常结束后，把子图输出里的用户通道写回父图同名通道。子图不得写父图内部通道。
5. **中断上浮**：子图 `invoke` 结果若含 `__interrupt__`，父节点把这些 interrupt 作为本任务的中断返回。父图按现有任务级恢复保存 pending task。恢复时父节点重入，子图用同一 `checkpoint_ns` 从自己的检查点继续。
6. **流**：子图使用 `StreamWriter::with_namespace(子图节点名)`。
7. **父图命令**：第一期不把子图里的 `Command { graph: Parent, ... }` 交给父图执行。子图 `invoke` 若返回 `ParentCommand`，当前会压成普通 `NodeError::failed` 字符串。根图继续对 `GraphTarget::Parent` 返回 `ParentCommand`。父图命令透传放到第二期。
8. **并行**：同一子图节点被多个 `Send` 触发时，每个 task 使用不同 `task_id`，因此 `checkpoint_ns` 不碰撞。第一期允许并行子图任务。`GraphError::MultipleSubgraphs` 暂不在这条路径上使用；若后续发现必须限制，再单独立项。
9. **快照**：`TaskSnapshot.path` 填子图节点路径。`get_state` 第一期至少能看到父图 pending 的子图任务；`subgraphs=true` 展开子图内部快照放到第二期。

### 5.3 引擎改动点

- 子图运行时通过 `NodeContext::checkpointer`、`NodeContext::store_shared`、`NodeContext::cache` 读取当前父图 run 的 saver / store / cache，再 `Engine::with_runtime` 重绑子引擎。这样三层嵌套也能用到最外层 runtime。
- 存储层（内存 / SQLite / Postgres）已按 `checkpoint_ns` 分区，第一期不改表结构。
- 进入子图时改写 `checkpoint_ns`，并清掉父图的 `checkpoint_id`。

### 5.4 第二期（本计划只立项，不在子图第一期做）

- 父/子 schema 不同时的显式 mapper。
- `get_state(..., subgraphs=true)` 展开子图内部状态。
- 子图 `interrupt_before` / `interrupt_after` 与父图边界中断的交互细则。
- 子图 `Command { graph: Parent }` 交给父图执行，而不是把 `ParentCommand` 压成节点失败字符串。

## 6. 预置辅助

放在 `nano-agent-prebuilt`，不进 engine。

### 6.1 `AgentTool`

把已编译的 `CompiledGraph<ChatState>` 包成 `Tool`：

- `call(arguments)` 把参数收成子图输入（至少支持 `messages` 或一条 user 文本）。
- 子图跑完后，把最后一条助手文本或完整状态作为 tool 结果返回。
- 若子图返回 `__interrupt__`：第一期让 `call` 失败并带上明确错误，文档写明「Tool 路径不承接子图 interrupt；要上浮请用子图节点」。
- 不在第一期给 `Tool` trait 增加 `NodeContext` 参数，避免无故改公共 API。

### 6.2 节点内调用辅助（可选）

一个小函数：在异步节点里 `invoke` 子图，子图若带 `__interrupt__` 则转成 `NodeError` 失败，并提示改用 `add_subgraph`。避免调用方把 interrupt JSON 误当成成功状态写回父图。

## 7. 示例

新增 `crates/nano-agent/examples/multi_agent/`，模型一律用 `FnModel` 假实现，不读真实密钥。

1. `same_graph`：Planner / Worker / Reviewer 三个节点，同一张图。
2. `agent_as_tool`：父 `ChatLoop` 通过 `AgentTool` 调用 Worker。
3. `nested_invoke`：Worker 节点内 `invoke` 子 `ChatLoop`，一次跑完。
4. `subgraph_worker`：#29 落地后，Worker `ChatLoop` 作为子图节点；含一次子图内 interrupt，从父图 `thread_id` 恢复。

示例 README 写明每种接法的检查点边界。密钥、内网地址、内部项目名不出现。

## 8. 阶段与验收

按「一个 issue 一条分支一个 PR」。每个 PR 贴 fmt、clippy `-D warnings`、全量测试输出。CI 保持绿。不新增依赖，除非该 PR 说明理由。

| 阶段 | 内容 | 改引擎 / 公共 API | 验收 |
| --- | --- | --- | --- |
| P0 | 本文确认；为 P1–P6 开 issue | 否 | 五项决策已写入本文 |
| P1 | 多 Agent 接法文档 + `same_graph` / `agent_as_tool` / `nested_invoke` 示例；`AgentTool` | 仅 prebuilt 公共 API | `cargo test --workspace --locked`；示例能用假模型跑通 |
| P2 | `StateGraph::add_subgraph`，同 schema，检查点 ns，中断上浮，流命名空间，父图命令 | 是 | 单元 / 图级测试：嵌套执行、interrupt 恢复、kill 语义与现有 crash 测试同级的「已完成超步不重跑」；conformance `subgraph` 对拍，去掉该用例的 `known_difference` |
| P3 | `subgraph_worker` 示例：Worker 为子图，子图内 interrupt 从父图恢复 | 否（用 P2 API） | 示例 README 步骤可复现；恢复后最终状态与一次跑完一致 |
| P4 | 文档更新 README / CHANGELOG；#29 关闭 | 否 | 门面 rustdoc 含 `add_subgraph` |
| P5 | #30：`Command { resume, goto }` 的 goto 目标与恢复任务同一超步 | 是 | conformance `command_goto` 的节点序列对拍，去掉该用例对 `steps` 的忽略 |
| P6 | #31：`interrupt_before` 暂停时只填 `next`，不返回合成中断载荷 | 是 | 现有依赖合成载荷的测试一并改掉；conformance `checkpoint_history` 的 interrupt 载荷对拍 |
| 以后 | mapper、`get_state` 展开子图；ChatModel 合并后的 MCP / RAG 计划 | 另立项 | 各 issue 自带验收 |

P1 不依赖 P2。P2 是引擎改动，单独评审。P3 依赖 P2。P5、P6 排在 P2 之后，各开各的 PR。

## 9. 测试要点（P2）

- 同 schema 子图：父图 `n=1`，子图 `bump` 后父图看到 `n=2`。
- 子图 interrupt → 父图输出含该 interrupt → `Command::resume` 后子图继续，已完成的子图节点不重跑。
- 父图与子图检查点：同一 `thread_id`，根 ns 与子 ns 互不覆盖。
- 两个 `Send` 打到同一子图节点：两份 ns 不同，结果都能汇合。
- 根图 `Command { graph: Parent }` 仍报 `ParentCommand`。
- 子图节点返回的用户通道能写回父图；写未知通道失败。
- 流模式打开时，子图事件带命名空间。
- 现有 conformance 已对齐用例保持对齐。P2 期间 `command_goto`、`checkpoint_history` 的已知差异保持原样，分别在 P5、P6 收口。

## 10. 风险

| 风险 | 对策 |
| --- | --- |
| 子图编译时自带 saver，与父图 saver 不一致 | 嵌套执行强制用父图本次运行的 saver，文档写明 |
| 节点内手动 `invoke` 把 `__interrupt__` 当成功状态 | P1 辅助函数检测该键并失败；正式上浮走 `add_subgraph` |
| `Tool::call` 无法上浮 interrupt | 第一期明确失败；要上浮用子图节点 |
| 并行子图写同一父通道 | 沿用现有通道合并规则；`LastValue` 并发写仍然报错 |
| 范围膨胀到 MCP / RAG / mapper | 按阶段表停；新缺口开 issue |
| 与已落地的 ChatModel 抢 `prebuilt` | P1 只加 `AgentTool` 与示例，不改 `ChatModel` trait |

## 11. 已确认

1. 公共 API 新增 `add_subgraph(name, compiled)`，`add_node` 继续只接受节点函数。
2. 嵌套执行一律使用父图本次运行的 checkpointer，覆盖子图自己编译时挂上的 saver。
3. P1 包含 `AgentTool`，以及文档和 `same_graph` / `agent_as_tool` / `nested_invoke` 三个示例。
4. P2 子图落地后接着做 #30，再做 #31。
5. MCP / RAG 另开计划；ChatModel 已落地，不阻塞本计划。

从 P1 开工。P2 按第 5 节的 `add_subgraph` 与 `checkpoint_ns` 约定改引擎。
