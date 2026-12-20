# 多 Agent 接法

> 多 Agent 接法说明。子图节点用 `StateGraph::add_subgraph`。  
> 模型实现走 `ChatModel`；示例用 `FnModel`，不读真实密钥。

SubAgent 指一个执行者把任务交给另一个执行者。SubGraph 指把一张已编译图嵌进父图。二者不是同一层：多 Agent 可以不用子图；子图也可以嵌一张没有模型的流程。

## 选择

| 需求 | 接法 |
| --- | --- |
| 角色固定、共享状态、要统一暂停恢复 | 同一张图上的多个节点 |
| 父模型自己决定叫谁 | 把子 `ChatLoop` 做成 `Tool`（`AgentTool`） |
| 流水线固定，每个角色保留独立循环 | 异步节点里 `invoke` 子图，并用 `invoke_once` 拒绝把 `__interrupt__` 当成功结果 |
| 一个规划、多个并行执行 | `Send` 扇出到同一个 worker 节点 |
| 对话权在角色间传递 | 条件边或 `Command::goto` |
| 线性步骤、按 task 落盘 | `Entrypoint` |
| 进程 / 服务隔离 | 应用代码依次 `invoke` 多张图 |
| 跨会话松耦合 | 各 Agent 读写 `Store` |

子 Agent 要嵌在父图节点里，并且从子循环内部断点恢复时，使用 `add_subgraph`。

## 同一张图

Planner、Worker、Reviewer 都是普通节点，共享一份状态和一条检查点链。适合流程固定的多角色编排。示例：`cargo run -p nano-harness --example multi_agent_same_graph`。

## Agent 作为 Tool

`AgentTool` 把已编译的 `CompiledGraph<ChatState>` 包成 `Tool`。父 `ChatLoop` 的模型通过 tool call 调用它。

- 参数支持 `task` / `input` / `query` 字符串，或完整的 `messages` 数组。
- 子图跑完后，返回最后一条助手文本；没有助手文本时返回子图状态。
- 子图若返回 `__interrupt__`，`call` 失败。Tool 路径不承接子图 interrupt；要上浮请用子图节点。

示例：`cargo run -p nano-harness --example multi_agent_as_tool`。

## 节点内 invoke

异步节点里调用另一张 `CompiledGraph`。调用时机由父图的边决定。`invoke_once` 在子图暂停时返回节点错误，避免把 interrupt JSON 写回父状态。

父检查点只保存该节点的最终写出。子图内部超步默认不进入父图命名空间。示例：`cargo run -p nano-harness --example multi_agent_nested_invoke`。

## 子图节点

`parent.add_subgraph("worker", worker_compiled)` 把已编译图注册成父图节点。嵌套执行使用父图的 checkpointer，子图 interrupt 出现在父图输出里，用同一 `thread_id` 恢复。示例：`cargo run -p nano-harness --example multi_agent_subgraph_worker`。

## 检查点边界

| 接法 | 父图 checkpoint | 子循环 interrupt |
| --- | --- | --- |
| 同一张图 | 统一 | 父图直接暂停 / 恢复 |
| `AgentTool` | 只看到 tool 结果消息 | `call` 失败 |
| 节点内 `invoke_once` | 只看到该节点写出 | 节点失败 |
| `add_subgraph` | 子图使用父图 saver，命名空间为 `{父ns}\|{节点}:{task_id}` | 上浮到父图，恢复时重入子图 |
