# 多 Agent 示例

三个不依赖子图节点的接法。模型都是 `FnModel` 假实现，不读环境变量。

```bash
cargo run -p nano-agent --example multi_agent_same_graph
cargo run -p nano-agent --example multi_agent_as_tool
cargo run -p nano-agent --example multi_agent_nested_invoke
```

- `same_graph`：Planner / Worker / Reviewer 画在同一张图上，共享检查点。
- `agent_as_tool`：父 `ChatLoop` 通过 `AgentTool` 调用 Worker。子图若 interrupt，tool 调用失败。
- `nested_invoke`：Worker 节点用 `invoke_once` 跑子 `ChatLoop`。父检查点只保存该节点写出。

接法说明见 [docs/多Agent接法.md](../../../../docs/多Agent接法.md)。
