# Changelog

## 0.1.0 - 2026-12-18

第一个可发布版本。

- 超步执行、状态图 DSL、条件边、并行和 `Send`。
- 内存、SQLite、Postgres 检查点，以及跨线程 store 和节点缓存。
- 流式输出、节点内 `interrupt`、`Resume::Single` / `Resume::ById`、`interrupt_before` / `interrupt_after`。
- 恢复按任务保存：节点名、task id、`send_arg`。多个任务同时中断时，`Resume::Single` 报歧义。
- `StateGraph::add_async_node` 和 `NodeSpec::from_async_fn` 可以注册异步节点。同步 `add_node` 不变。
- 预置对话组件：消息、工具节点、模型循环、审批辅助函数。
