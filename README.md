# nano-agent

有状态、可暂停、可恢复的图编排引擎，按超步执行。通过门面 crate `nano-agent` 使用。

行为和 langgraph 1.3.4 对过一批图（见 [tests/conformance](tests/conformance/README.md)）。这不是那套库的官方移植，检查点也不能互换读取。

S0–S10 已经落地：通道、检查点（内存 / SQLite / Postgres）、超步引擎、状态图 DSL、流式输出、中断与恢复、跨会话存储、节点缓存、函数式入口，以及预置对话组件。异步节点用 `StateGraph::add_async_node` 注册，和同步闭包并存。已编译图用 `StateGraph::add_subgraph` 嵌进父图。恢复按任务（节点名 + task id + send 参数）重建，不按节点名折叠。多 Agent 接法见 [docs/多Agent接法.md](docs/多Agent接法.md)。

实现记录见 [docs/rust-图编排重构计划.md](docs/rust-图编排重构计划.md)。

最低支持的 Rust 版本（MSRV）是 **1.88**。代码使用了 1.88 才稳定的 let-chain（`if let ... &&`）。`rust-toolchain.toml` 跟踪 stable。

## 快速开始

在自己的包里依赖门面 crate（开发期用 path，发布后用 crates.io 版本）：

```toml
[dependencies]
nano-agent = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use nano_agent::engine::NodeOutput;
use nano_agent::graph::{GraphState, StateGraph, StateSchema};
use nano_agent::types::{RunnableConfig, END, START};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Counter {
    count: i64,
}

impl GraphState for Counter {
    fn schema() -> StateSchema {
        StateSchema::new().last_value::<i64>("count")
    }
}

let graph = StateGraph::<Counter>::new()
    .add_node("double", |_ctx, state| {
        Ok(NodeOutput::update("count", json!(state.count * 2)))
    })
    .add_edge(START, "double")
    .add_edge("double", END);
let compiled = graph.compile(Default::default())?;
let output = compiled
    .invoke(json!({ "count": 3 }), &RunnableConfig::new())
    .await?;
assert_eq!(output["count"], json!(6));
```

## 基准（2026-12-18）

同一张图在本仓库（release）和 langgraph 1.3.4 上各跑一遍。预热 20 次，再取 50 次的中位数。原始样本在 [benches/results/2026-12-18.json](benches/results/2026-12-18.json)。

机器：TaiShan-v110（virt-4.1 CPU @ 2.0GHz），8 核，62 GiB，aarch64，rustc 1.99.0，CPython 3.14.4。Postgres 是本机 `127.0.0.1:54329` 上的 Postgres 16。检查点写入只计 `put`，载荷是一个整数通道加 64 字节说明。超步吞吐是 32 个节点的链，递归上限 40。interrupt 往返使用内存检查点。

| 指标 | nano-agent 0.1.0 | langgraph 1.3.4 |
| --- | ---: | ---: |
| 32 节点链吞吐（节点/秒） | 15534 | 2286 |
| 单节点 invoke（微秒） | 46.5 | 1131 |
| checkpoint put，内存（微秒） | 2.56 | 25.1 |
| checkpoint put，SQLite（微秒） | 67.0 | 91.8 |
| checkpoint put，Postgres（微秒） | 2561 | 1249 |
| interrupt 暂停（微秒） | 66.4 | 2373 |
| interrupt 恢复（微秒） | 63.4 | 1925 |
| interrupt 往返（微秒） | 130 | 4330 |

Postgres 的 `put` 这一项 langgraph 1.3.4 的中位数更低。

## 版本

当前版本 **0.1.0**。0.x 阶段，破坏性变更升次版本号（0.1.0 → 0.2.0），兼容改动升修订号。变更记在 [CHANGELOG.md](CHANGELOG.md)。

## 许可证

[MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE)，由使用者选择。

常用入口：

- `nano_agent::graph`：`StateGraph`、`CompileOptions`、`add_subgraph`
- `nano_agent::checkpoint::MemorySaver`：进程内检查点
- `nano_agent::checkpoint_sqlite::SqliteSaver`、`nano_agent::checkpoint_postgres::PostgresSaver`：持久化检查点
- `nano_agent::prebuilt`：消息、工具节点、模型循环、`AgentTool`
- `nano_agent::openai`：OpenAI 兼容 HTTP/SSE 客户端
- `nano_agent::a2ui`：A2UI v1.0 线协议、catalog 与图桥接（见 [docs/A2UI协议集成.md](docs/A2UI协议集成.md)）
- `nano_agent::engine`：直接搭引擎，不经过 DSL

## 本地开发

```bash
cargo build --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo doc --workspace --no-deps
cargo run -p nano-agent --example skeleton
```

Postgres 检查点测试默认连接 `postgresql://postgres:postgres@127.0.0.1:5432/postgres`。连不上且没有设置 `NANO_AGENT_TEST_POSTGRES_URL` 时，这两个测试会跳过。设置了该变量却连不上，测试会失败，不会假装通过：

```bash
NANO_AGENT_TEST_POSTGRES_URL=postgresql://postgres:postgres@127.0.0.1:5432/postgres \
  cargo test -p nano-agent-checkpoint-postgres --locked
```

## Workspace 布局

| crate | 职责 |
| --- | --- |
| `nano-agent` | 对外门面，重导出下面的 crate |
| `nano-agent-types` | 错误、命令、中断、配置等公共类型 |
| `nano-agent-channels` | 通道 trait 与内置合并单元 |
| `nano-agent-checkpoint` | 检查点 trait、内存实现、序列化约定 |
| `nano-agent-checkpoint-sqlite` | SQLite 检查点 |
| `nano-agent-checkpoint-postgres` | Postgres 检查点 |
| `nano-agent-engine` | 超步执行引擎 |
| `nano-agent-graph` | 状态图 DSL 与编译 |
| `nano-agent-stream` | 流式输出模式与片段 |
| `nano-agent-store` | 跨会话存储 |
| `nano-agent-cache` | 节点结果缓存 |
| `nano-agent-prebuilt` | 预置对话组件（工具、模型循环、审批中断、AgentTool） |
| `nano-agent-openai` | OpenAI 兼容 HTTP/SSE 客户端（chat、embeddings、models） |
| `nano-agent-a2ui` | A2UI v1.0 协议类型、catalog、构建器、注册表与流/中断桥接 |
