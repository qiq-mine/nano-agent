# nano-agent

nano-agent 是可嵌入的 governed runtime，底层是有状态、可暂停、可恢复的图编排引擎，按超步执行。通过门面 crate `nano-agent` 使用。治理契约见 [docs/治理运行时设计.md](docs/治理运行时设计.md)，落地叙述见 [docs/治理运行时架构.md](docs/治理运行时架构.md)，稳定 HTTP/SSE 接口见 [docs/服务HTTP接口.md](docs/服务HTTP接口.md)。

从 0 构建应用见 [docs/Builder指南.md](docs/Builder指南.md)，版本/存储/协议兼容见 [docs/兼容性矩阵.md](docs/兼容性矩阵.md)，错误码与恢复路径见 [docs/故障排查.md](docs/故障排查.md)。Builder skill 见 [`skills/nano-agent-builder/SKILL.md`](skills/nano-agent-builder/SKILL.md)，完整可运行示例见 `crates/nano-agent/examples/full_app`（测试 `crates/nano-agent/tests/full_app.rs`）。

行为和 langgraph 1.3.4 对过一批图（见 [tests/conformance](tests/conformance/README.md)）。这不是那套库的官方移植，检查点也不能互换读取。

S0–S10 已经落地：通道、检查点（内存 / SQLite / Postgres）、超步引擎、状态图 DSL、流式输出、中断与恢复、跨会话存储、节点缓存、函数式入口，以及预置对话组件。异步节点用 `StateGraph::add_async_node` 注册，和同步闭包并存。已编译图用 `StateGraph::add_subgraph` 嵌进父图。恢复按任务（节点名 + task id + send 参数）重建，不按节点名折叠。多 Agent 接法见 [docs/多Agent接法.md](docs/多Agent接法.md)。

实现记录见 [docs/rust-图编排重构计划.md](docs/rust-图编排重构计划.md)。

最低支持的 Rust 版本（MSRV）是 **1.88**。代码使用了 1.88 才稳定的 let-chain（`if let ... &&`）。`rust-toolchain.toml` 跟踪 stable。

## 治理运行时

0.2.0 把图引擎推进为 governed runtime：

- **Policy v2**：未配置 policy 时按工具 effect 做 allow / ask / deny。未声明 effects 默认 `ask`；`unattended` 下 `ask` 变为 `deny`。Hard floor 不能被 grant、allowlist、reviewer 或 bypass 绕过。
- **Grant 与审批**：grant 跨重启存活，绑定 session、工具、规范化 `args_hash` 与范围。审批一次性消费；resume 必须带回 `approval_id`、`nonce`、`args_hash`。`edit` 后重跑 policy 与 guardrails。
- **Journal 与 audit**：工具调用写入与 checkpoint 同库的 journal。`committed` 回读结果；`started` / `unknown` 不自动重放，可查询并 reconcile。Audit 是 append-only ledger，执行前写失败阻断副作用。
- **HostExec 与 Sandbox**：`HostExecBackend` 在宿主机执行，`execution_location` 为 `host_exec`。`SandboxBackend` 只表示真正隔离执行，`execution_location` 为 `sandbox`。`LocalFsBackend` 不再实现 sandbox。路径 confinement 继续叫 confinement。
- **RuntimeProfile 与 Environment**：profile 声明镜像、挂载、网络、secret 与资源限制，本身不是执行环境。Environment 是按 profile provision 出来的实例。未 provision 或未隔离的环境不能当作 sandbox。
- **Guardrails 与来源**：内容来源收束为闭集。来自 tool / memory / subagent 的不可信内容不能驱动非只读工具免审执行。会话流使用 `StreamEnvelope`，区分 provisional 与 committed。
- **定义兼容**：session 恢复校验 `definition_hash`。不兼容时返回 `SESSION_EXECUTION_MISMATCH`，除非调用方走 `Session::migrate`。
- **A2UI 与 eval**：A2UI 展示审批参数、diff、风险与 grant 范围，授权仍由 runtime 执行。Intake 20 题与规则在 [`fixtures/intake/`](fixtures/intake/)，由 Rust runtime 重跑。前端形态由使用方按 service HTTP/SSE 自建（仓库内 `app/` 只保留最小骨架，见 [docs/服务HTTP接口.md](docs/服务HTTP接口.md) 与 [`sdk/typescript`](sdk/typescript/)）。

Docker / Podman 隔离执行在独立 crate `nano-sandbox-docker`。默认不注入 secret，网络拒绝或 allowlist。`nano-engine` 与 `nano-graph` 不依赖该 crate。门面 `nano-agent` 也不默认拉入 adapter；需要隔离执行时单独依赖 `nano-sandbox-docker`。

宿主机执行走 `DeepAgentBuilder::host_exec`。隔离执行走 `runtime_profile` + 已 provision 的 `environment` + `sandbox`。二者不能同时挂到同一次 `execute`。

## 快速开始

在自己的包里依赖门面 crate（开发期用 path，发布后用 crates.io 版本）：

```toml
[dependencies]
nano-agent = "0.2"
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

当前版本 **0.2.0**。0.x 阶段，破坏性变更升次版本号（0.1.0 → 0.2.0），兼容改动升修订号。变更记在 [CHANGELOG.md](CHANGELOG.md)。

0.2.0 破坏面摘要（完整清单见设计文档 §17）：

| 项 | 0.1.x | 0.2.0 |
| --- | --- | --- |
| 未配置 policy | 工具全部执行 | effect 默认；未声明 effects 为 ask / unattended deny |
| grant | 进程内工具名集合 | 持久化；绑定 session、工具、`args_hash` 与范围 |
| 审批 resume | 可不带 call 绑定 | 必须带 `approval_id`、`nonce`、`args_hash` |
| 工具 interrupt 后恢复 | 可能重跑已完成的写操作 | journal 短路；`committed` 回读；`started` / `unknown` 不重放 |
| `SandboxBackend` | `LocalFsBackend` 实现该 trait | 仅真正隔离执行；宿主机执行改名为 `HostExecBackend` |
| session 恢复 | 不校验 definition | hash 不兼容则 `SESSION_EXECUTION_MISMATCH` |
| 门面 crate | `nano-harness` | `nano-agent` |

GitHub 仓库名保持 `qiq-mine/nano-agent`。

## 许可证

[Apache-2.0](LICENSE)。

常用入口：

- `nano_agent::graph`：`StateGraph`、`CompileOptions`、`add_subgraph`
- `nano_agent::checkpoint::MemorySaver`：进程内检查点
- `nano_agent::checkpoint_sqlite::SqliteSaver`、`nano_agent::checkpoint_postgres::PostgresSaver`：持久化检查点
- `nano_agent::prebuilt`：消息、工具节点、模型循环、`AgentTool`
- `nano_agent::runtime`：Policy v2、Session、HostExec、RuntimeProfile、journal、audit、intake eval、持久化子 Agent session 与 creation grant、不可变 Specialist manifest 与 eval 报告、Skills manifest/registry/installer 治理
- `nano_agent::service`：API/worker 分离、ownership 校验、带 lease/fencing 的持久化 job 队列、EnvironmentManager 生命周期；`nano_agent::service::http` 提供稳定 HTTP/1.1 JSON/SSE API（session/messages/stream/pending/respond/cancel/audit/trace/eval/reconcile/environments），配套零运行时依赖 TypeScript SDK（[`sdk/typescript`](sdk/typescript/)）
- `nano_agent::mcp`：MCP stdio/HTTP 客户端与 `McpToolset`；经 `nano_agent::runtime::McpMiddleware` 受管接入（见 [docs/治理扩展设计.md](docs/治理扩展设计.md) §3.1）
- `nano_agent::openai`：OpenAI 兼容 HTTP/SSE 客户端
- `nano_agent::provider`：Provider 与凭据抽象、Anthropic/Gemini/local/OpenAI-compatible 适配、重试与脱敏诊断（见 [docs/治理扩展设计.md](docs/治理扩展设计.md) §3.2）
- `nano_agent::a2ui`：A2UI v1.0 线协议、catalog 与图桥接（见 [docs/A2UI协议集成.md](docs/A2UI协议集成.md)）
- `nano_agent::engine`：直接搭引擎，不经过 DSL
- `nano-sandbox-docker`：Docker / Podman 隔离执行 adapter（不经门面默认重导出）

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
  cargo test -p nano-checkpoint-postgres --locked
```

TypeScript SDK 零运行时依赖，只使用标准 `fetch` / `ReadableStream` / `TextDecoder`：

```bash
cd sdk/typescript
npm install
npm run typecheck
npm test
```

仓库内 `app/` 只是前端最小骨架（React + Vite 构建入口，无业务实现与风格设计）：

```bash
cd app
npm ci
npm run typecheck
npm run build
```

HTTP/SSE 集成测试在 `crates/nano-service/tests/http.rs`；TS 客户端类型与 SSE parser 测试在 `sdk/typescript/test/client.test.mjs`。

完整示例（local provider + policy/approval + MCP + subagent + skill + service HTTP）不依赖外部网络：

```bash
cargo run -p nano-agent --example full_app --locked
cargo test -p nano-agent --test full_app --locked
```

文档索引：

- [Builder 指南](docs/Builder指南.md) · [兼容性矩阵](docs/兼容性矩阵.md) · [故障排查](docs/故障排查.md)
- [服务 HTTP/SSE 接口](docs/服务HTTP接口.md) · [Builder skill](skills/nano-agent-builder/SKILL.md)

## Workspace 布局

| crate | 职责 |
| --- | --- |
| `nano-agent` | 对外门面，重导出下面的 crate（不含 sandbox adapter） |
| `nano-types` | 错误、命令、中断、配置等公共类型 |
| `nano-channels` | 通道 trait 与内置合并单元 |
| `nano-checkpoint` | 检查点 trait、内存实现、序列化约定 |
| `nano-checkpoint-sqlite` | SQLite 检查点 |
| `nano-checkpoint-postgres` | Postgres 检查点 |
| `nano-engine` | 超步执行引擎 |
| `nano-graph` | 状态图 DSL 与编译 |
| `nano-stream` | 流式输出模式与片段 |
| `nano-store` | 跨会话存储 |
| `nano-store-sqlite` | SQLite 跨会话存储 |
| `nano-cache` | 节点结果缓存 |
| `nano-prebuilt` | 预置对话组件（工具、模型循环、审批中断、AgentTool） |
| `nano-runtime` | 治理运行时：middleware、Policy v2、HostExec、journal、audit、Session、持久化子 Agent session、Specialist manifest、Skills 治理 |
| `nano-service` | API/worker 分离：ownership 校验、lease + fencing job 队列（memory / Postgres）、managed environment 生命周期、HTTP/SSE API |
| `nano-mcp` | MCP stdio/HTTP JSON-RPC 客户端、tool allowlist/overrides、凭据解析；由 runtime 的 `McpMiddleware` 受管接入 |
| `nano-sandbox-docker` | Docker / Podman 隔离执行 adapter |
| `nano-openai` | OpenAI 兼容 HTTP/SSE 客户端（chat、embeddings、models） |
| `nano-provider` | Provider/credential 抽象：memory/env/keychain/secret-manager/file resolver、Anthropic/Gemini/local/OpenAI-compatible 适配与重试诊断 |
| `nano-a2ui` | A2UI v1.0 协议类型、catalog、构建器、注册表与流/中断桥接 |
| `app/` | 前端最小骨架（React + Vite 构建入口；前端形态由使用方按 service HTTP/SSE 自建，不在 Cargo workspace 内） |
| `sdk/typescript` | 零运行时依赖 TypeScript 客户端与 SSE 解析器（不在 Cargo workspace 内） |
