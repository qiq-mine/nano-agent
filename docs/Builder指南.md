# Builder 指南（0.2.0）

本指南从 0 开始构建一个可运行的 `nano-agent` 应用，并依次接入治理配置、provider/credential、MCP、子 Agent、Skills 与 Service HTTP/SSE。契约与字段以 [治理运行时设计.md](治理运行时设计.md)、[治理扩展设计.md](治理扩展设计.md) 与 [服务HTTP接口.md](服务HTTP接口.md) 为准；版本边界见 [兼容性矩阵.md](兼容性矩阵.md)，排错见 [故障排查.md](故障排查.md)。

## 1. 前置条件

| 项 | 要求 |
| --- | --- |
| Rust | MSRV **1.88**（`rust-toolchain.toml` 跟踪 stable）；edition 2024 |
| 可选 Node | Node 22+，用于 `sdk/typescript` 的类型检查与测试 |
| 可选存储 | Postgres 16 或 SQLite；只做本地演示可用内存实现 |
| 可选隔离 | Docker / Podman 与独立 crate `nano-sandbox-docker`；未 provision 的 profile 不是沙箱 |

仓库自带一个无外部依赖的完整示例：`crates/nano-agent/examples/full_app`（说明见 §9）。运行：

```bash
cargo run -p nano-agent --example full_app --locked
```

## 2. 从 0 到可运行 Agent

### 2.1 添加依赖

```toml
[dependencies]
nano-agent = "0.2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

### 2.2 选择模型（provider）

生产环境通过 `nano_agent::provider` 构造模型，配置只保存 `CredentialRef`，明文凭据由 resolver 在执行前解析。下面的 OpenAI-compatible 配置从环境变量 `OPENAI_API_KEY` 读取密钥：

```rust
use std::sync::Arc;

use nano_agent::prebuilt::{ChatModel, Message};
use nano_agent::provider::{
    CredentialRef, OpenAiCompatible, ProviderConfig, ProviderKind, RetryPolicy,
};

let config = ProviderConfig::new(ProviderKind::OpenAiCompatible, "gpt-4o-mini")
    .with_pin("2026-01")
    .with_credential(CredentialRef::env("OPENAI_API_KEY"))
    .with_retry(RetryPolicy::new().with_max_attempts(3));
let model: Arc<dyn ChatModel> = Arc::new(
    OpenAiCompatible::with_env_credentials(config)?,
);
```

本地/测试用 `LocalChatModel` 不访问网络、不需要凭据：

```rust
use nano_agent::provider::LocalChatModel;

let model: Arc<dyn ChatModel> = Arc::new(
    LocalChatModel::from_fn(|messages: &[Message]| {
        Ok(Message::assistant("offline reply"))
    })
    .with_pin("my-local-model-v1"),
);
```

Provider 的 provider/model/pin 会进入 `AgentDefinition` 与定义哈希。Anthropic、Gemini 与本地 OpenAI-compatible endpoint 分别使用 `AnthropicChatModel`、`GeminiChatModel`、`LocalChatModel::http`；密钥引用支持 memory/env/keychain/secret-manager/file resolver。`RetryPolicy` 只重试 429、5xx 与连接/超时失败，4xx 不重试；`ProviderDiagnostics` 已脱敏并进入 trace。

### 2.3 编译与运行 Session

```rust
use std::sync::Arc;

use nano_agent::runtime::{
    ExecutionStore, MemoryExecutionStore, PolicyEngine, Principal, PrincipalKind,
    SessionManager, create_deep_agent,
};

let principal = Principal {
    id: "alice".into(),
    kind: PrincipalKind::User,
    display_name: Some("Alice".into()),
};
let store_impl = Arc::new(MemoryExecutionStore::new());
let store: Arc<dyn ExecutionStore> = Arc::clone(&store_impl) as Arc<dyn ExecutionStore>;
let agent = create_deep_agent(model)
    .principal(principal)
    .workspace_roots(vec!["/workspace".into()])
    .policy(PolicyEngine::new())
    .atomic_backend(Arc::clone(&store), store_impl.checkpoint_reader())
    .with_defaults()
    .compile()?;

let sessions = SessionManager::new(agent, None);
let session = sessions.open("session-1");
let state = session.send("hello").await?;
println!("{:?}", state.messages.last());
```

生产环境将 `MemoryExecutionStore` 换成 `SqliteExecutionStore` 或 `PostgresExecutionStore`，并用 `.atomic_backend(store, reader)` 传入指向同一物理数据库的 checkpoint reader（SQLite 用同一路径的 `SqliteSaver`，Postgres 用同一数据库/schema 的 `PostgresSaver`；见 [兼容性矩阵.md](兼容性矩阵.md) 的存储表）。`.atomic_backend` 会构造 `ExecutionCheckpointSaver`，让 graph checkpoint 与 journal/pending/audit 走同一个 `commit_batch`。单独 `.checkpointer(Arc::new(MemorySaver::new()))` 或 reader 指向不同 SQLite 文件/Postgres schema 的配置会在 `compile()` 前失败，返回以 `ATOMIC_BACKEND_PAIRING` 开头的 `GraphError::InvalidGraph`；仅使用 `.execution_store(...)` 而不挂 checkpointer 的 journal-only 配置仍受支持。自定义 committer 故障测试可显式构造 `ExecutionCheckpointSaver::with_committer(...)`，但 reader/store 身份仍必须匹配。session 首次开始后记录 `definition_id` + `definition_hash`；修改 instructions、model、tools、policy、middleware、runtime profile 或 specialist manifest 都会改变 hash，旧 session 会返回 `SESSION_EXECUTION_MISMATCH`，必须先调用 `Session::migrate`（见 [故障排查.md](故障排查.md)）。

## 3. 治理配置：Policy、审批与审计

### 3.1 Policy v2

未显式配置 policy 时按工具 descriptor 的 effects 得到 allow/ask/deny；未声明 effects 的工具默认 `ask`，`unattended` 下 `ask` 降为 `deny`。hard floor（`.env`、密钥文件、`.git/hooks`、CI workflow、skills 目录、checkpoint/audit 存储等）不能被 grant、allowlist、reviewer 或 bypass 绕过。

```rust
use nano_agent::prebuilt::Effect;
use nano_agent::runtime::{PolicyEngine, PolicyRule, PolicyRuleDecision};

let policy = PolicyEngine::new()
    .with_rule(PolicyRule {
        tool: "mcp__docs__search".into(),
        effect: Some(Effect::Egress),
        path_prefix: None,
        host: Some("docs.example.com".into()),
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Ask {
            reason: "confirm outbound MCP egress".into(),
        },
    })
    .with_rule(PolicyRule {
        tool: "task".into(),
        effect: Some(Effect::External),
        path_prefix: None,
        host: None,
        argv_prefix: None,
        command_prefix: None,
        decision: PolicyRuleDecision::Allow,
    });
```

`reviewer` 默认关闭，只处理原本为 ask 的动作；超时/坏输出/unsure 转人工，不能越过 hard floor。

### 3.2 审批与 question

模型调用 `ask` 工具时，session 持久化 pending interaction 并暂停：

```rust
let state = session.send("please query docs").await?;
let pending = session.pending_interactions().await?;
for interaction in pending {
    println!("{} {:?}", interaction.id(), interaction);
}

// 审批响应必须绑定 pending 的 approval_id / nonce / args_hash 与 action。
let pending_approvals = session.pending().await?;
if let Some(approval) = pending_approvals.first() {
    let response = nano_agent::runtime::ApprovalResponse {
        approval_id: approval.interaction_id.clone(),
        nonce: approval.nonce.clone(),
        args_hash: approval.args_hash.clone(),
        action: nano_agent::runtime::ApprovalAction::Approve,
        arguments: None,
        grant_scope: None,
        grant_ttl_ms: None,
        reason: None,
    };
    let resumed = session.respond(&approval.interaction_id, response).await?;
}
```

`ApprovalAction::Edit` 会重新规范化参数并再次运行 policy/guardrails；`AllowSession` 持久化带 session、工具、`args_hash` 与范围/过期时间的 grant。approval 与 question 都是一次性 CAS 消费。application 可以用 `Session::ask_question` 提问；service 层收到响应时可通过 `Session::respond_question_as` 记录真实已验证 principal。

### 3.3 Journal、audit 与 trace

每次工具调用在 journal 中经历 `proposed` / `approved` / `started` / `committed` / `failed` / `unknown` / `denied` / `cancelled` / `expired` / `reconciled`。`committed` 从 journal 回读，不重放工具；`started` / `unknown` 不自动重放。查询与恢复：

```rust
let unknown = session.unknown_executions().await?;
let trace = session.trace().await?;
let tree = session.trace_tree().await?;
let audit = session.audit().await?;
```

对 unknown outcome，必须由非 `model` 的 actor 显式 reconcile：

```rust
use nano_agent::runtime::{ReconcileOutcome, ReconcileRequest};

if let Some(record) = unknown.first() {
    let reconciled = session.reconcile(ReconcileRequest {
        execution_id: record.execution_id.clone(),
        outcome: ReconcileOutcome::Committed,
        result_summary: Some(serde_json::json!({ "content": "verified by operator" })),
        reason: "manual verification".into(),
        actor: principal,
    }).await?;
}
```

Audit 是 append-only ledger；执行前 audit/intent 写入失败会返回 `AUDIT_WRITE_FAILED` 并阻断副作用。`Session::run_intake_eval` 在真实 session 上运行 20 题并绑定真实 turn/trace 事件；`Session::eval_runs` / `eval_run` 读取结果。

### 3.4 取消与 RunHandle（R04）

- 图/引擎层使用 `nano_stream::CancellationToken`：`Engine::invoke_with_cancel(input, config, &token)` / `Engine::stream_with_cancel(..., &token)`（`CompiledGraph` 有同名转发），或通过 `StreamWriter::with_cancel_token` 传入。`NodeContext::cancel_token()`/`is_cancelled()` 与 `ModelContext::cancel_token()` 暴露同一 token；`StreamWriter` 默认新建未取消 token，旧 API 签名保持兼容。
- 取消会中止同 super-step 的可取消任务、丢弃在途节点/模型 HTTP future、跳过后续 node，并返回 `GraphError::NodeCancelled { node }`（`NODE_CANCELLED`）；不会写入半成品 super-step，之前已提交的 checkpoint 保留。`StreamHandle::cancel()`/`EnvelopeStream::cancel()` 可主动取消；未等待完成的 stream handle 被 drop 也会取消。消费流后请用 `collect()`/`finish()`（或 `next()` 到 EOF 后 `finish()`）观察 done/cancelled/failed，成功流才会记录 completed turn。
- 会话层提供可取消句柄：

```rust
use nano_agent::runtime::{RunOutcome, TurnIdentity};

let handle = session
    .start_send_with_identity("hello", TurnIdentity::new().with_run_id("run-1"))
    .await?;
// 另一个任务/请求可调用 session.cancel_run("run-1") 或 session.cancel_active_runs(None)
let outcome = handle.wait().await;
match outcome {
    RunOutcome::Done(state) => { /* 已提交状态 */ }
    RunOutcome::Cancelled(error) => { /* error_code() == NODE_CANCELLED */ }
    RunOutcome::Failed(error) => { /* 非取消错误 */ }
}
```

- 旧 `Session::send*`/`stream*` 签名不变；`start_send*` 返回 `RunHandle`，其 drop 会取消未完成 run。活动 run registry 挂在共享 `DeepAgent` 上，`Session::active_run_ids()` / `cancel_run()` / `cancel_active_runs()` 与 HTTP/worker 的 `CancelRun` 取消同一批 run。
- 持久化事件（S01）：`Session::stream*` 返回的 `EnvelopeStream` 已挂接 execution store，`next()` 在 yield 前把 `StreamEnvelope` 写入 `nano_agent_stream_events`（memory/SQLite/Postgres），按 `(session_id, seq)` 与 `event_id` 唯一；直接调用 `Session::stream_events_after(after_seq)` 可按 seq 查询历史，`Session::stream_watermark()` 返回连续水位（乱序缺口不会前进）。新流从 `max(binding.last_stream_seq, watermark)` 后继续发号；持久化失败会取消 graph 并让 `finish()`/`collect()` 返回错误。自定义 `ExecutionStore` 未实现新方法时默认 no-op/空结果保持兼容，但不会持久化事件；SSE `Last-Event-ID` 重放协议与 TS 分块解析仍待 S03。
- 模型侧：OpenAI-compatible 与 provider HTTP 适配器在连接、body/SSE 读取、重试等待中响应 token（`OpenAiError::Cancelled`/`ProviderError::Cancelled`，不可重试），转换到图错误时保留节点名；`AgentRuntime::call_model` 对取消记录 `TraceStatus::Cancelled`。自定义 `ChatModel` 应检查 `ctx.cancel_token()` 以释放自有资源；graph 边界仍会 drop 不合作的 future。
- 当前边界：普通 tool/HostExec 取消与 stale 传播见 §3.5（R05a），MCP 取消见 §5（R05b），sandbox 取消见 §5（R05c），子 Agent 取消见 §6（R05d）；S01 已实现持久化 stream event/watermark 与按 seq 查询，统一 SSE 终止帧由 S02 实现，SSE 重连/重放与 SDK 由 S03 实现；R04/R05a 只保证 done/cancelled/failed 不被混淆（`RunOutcome`/`EnvelopeStream::finish`/错误码），不伪造 SSE 成功终止帧。

### 3.5 普通 tool 与 HostExec 取消（R05a）

- `ToolContext` 提供 `cancel_token()` / `is_cancelled()` / `ensure_active()`，与 graph/worker 共享同一 `CancellationToken`。有副作用的自定义工具在副作用前调用 `ctx.ensure_active()`（或直接检查 token），长时间操作使用 `ctx.cancel_token().cancelled().await`；`Tool::call_node` 默认会把 `GraphError::NodeCancelled` 映射为 `NodeError::Cancelled`。
- runtime `call_tools` 与 `ToolNode` 都有 commit guard：未 `started` 前取消把 journal 记为 `cancelled` 且不运行工具；已 `started` 后取消/lease 丢失把 journal 记为 `unknown`，不把结果写入 state/checkpoint，后续不会自动重放 `unknown`。已提交的 journal 结果不回滚。`ToolJournal::mark_cancelled` 是带默认 no-op 的兼容新增方法，`StoreToolJournal` 已实现。
- `HostExecBackend::execute_with_cancel(req, &token)` 是取消感知入口；`LocalFsBackend` 已实现：取消前不 spawn，运行中取消或调用方 future 被 drop 会 kill 并 `wait` 回收子进程、清理 pipe，避免 zombie。`FilesystemMiddleware` 的 `execute`/文件写工具会把取消传到 boundary；自定义 HostExec backend 若自行 spawn 进程应覆盖 `execute_with_cancel` 做同样的 kill/reap。
- 服务 worker 的 job token 与心跳共享：续租发现 stale lease 时先取消 token 再广播 `LeaseLost`，正在执行的 model/tool/HostExec 被取消并停止新的副作用；可用 `Session::start_send_with_identity_from_with_cancel`、`resume_with_cancel`、`respond_with_cancel` 传入自己的 token（已取消时不会启动工作）。旧 `send*`/`resume`/`respond` 签名保持。
- 边界：MCP 取消与资源回收见 §5（R05b），sandbox 取消/超时清理与环境级销毁见 §5（R05c），子 Agent 取消与父子状态见 §6（R05d）；`ToolRegistry::invoke` 直接调用 `Tool::call` 没有 run context，不能取消；自定义模型/工具应主动观察 token，graph 边界仍会 drop 不合作的 future。

## 4. Provider 与凭据

- 配置只保存 `ProviderConfig` 与 `CredentialRef`；`SecretValue` 的 `Debug`/`Display`/序列化输出固定为 `***`。
- `EnvCredentialResolver` 从环境变量解析 `CredentialRef::env(...)`；`MemoryCredentialResolver` 用于测试/嵌入；`FileCredentialResolver`、keychain command/secret-manager adapter 用于部署。
- 缺失、空值、不支持来源、文件不可读或命令失败都 fail-closed，不会用空凭据调用 provider/MCP。
- provider 错误包括 `invalid_config`、`missing_credential`、`http_429`/`http_5xx`、`transport`、`decode`、`empty_response`；重试耗尽时 `ProviderError::RetriesExhausted` 携带每次 attempt 的诊断。不要把 provider 错误原文中的可能敏感内容直接写入日志；先经现有脱敏路径。
- 本地 provider 不需要凭据，仍应设置 model/pin 以便定义哈希可复现。

## 5. MCP 接入

```rust
use std::sync::Arc;

use nano_agent::mcp::{
    EnvCredentialResolver, McpClient, McpCredentialRef, McpHttpConfig, McpServerConfig,
    McpTransport,
};
use nano_agent::runtime::McpMiddleware;

let config = McpServerConfig::new(
    "docs",
    McpTransport::McpHttp(
        McpHttpConfig::new("https://mcp.example.com/mcp")
            .with_network_allowlist("mcp.example.com")
            .with_header("authorization", "Bearer ${MCP_DOCS_TOKEN}")
            .with_credential(McpCredentialRef::new("MCP_DOCS_TOKEN")),
    ),
)
.with_allowlist(Some(vec!["search".into()]));
let toolset = McpClient::new(config, Arc::new(EnvCredentialResolver))
    .expect("valid mcp config")
    .discover()
    .await?;
let agent = create_deep_agent(model)
    .middleware(McpMiddleware::new(toolset.tools()))
    .with_defaults()
    .compile()?;
```

- 发现工具以 `mcp__{server}__{tool}` 命名；`allowlist` 为 `None` 暴露全部，`[]` 暴露零个。`tool_overrides` 不能把 stdio 的 `exec` 或 HTTP 的 `egress` 改成只读。
- stdio 在宿主机启动子进程（`ExecutionLocation::McpStdio` + `[Exec]`）；HTTP 受 `network_allowlist` 约束（`ExecutionLocation::McpHttp` + `[Egress]`）。二者默认效果都是 ask，unattended 下 deny。
- 凭据必须在启动进程或发起网络请求前解析；缺失即失败，且不启动 stdio server。工具结果、错误、trace、audit 中的凭据会被脱敏。
- 本地调试可使用 mock stdio/HTTP server（`crates/nano-mcp/src/bin/nano-mcp-mock-server.rs`）；`full_app` 内置一个最小本地 HTTP mock，不依赖外部网络。
- 取消（R05b）：通过 `McpMiddleware`/runtime 执行 MCP 工具时，`ToolContext` 的取消 token 会传到 JSON-RPC 请求；取消或 `timeout_ms` 超时会从 pending 表移除请求并发送 `notifications/cancelled`（`cancelled`/`timeout`），迟到响应按 id 丢弃；直接 `Tool::call` 无 run context，不会取消。已 `started` 的 MCP 工具取消按 R05a 记为 journal `unknown`，不自动重放。`McpToolset::close()` 会中止在途请求：stdio 中止 reader 并 kill+wait 回收子进程，HTTP 触发 closed token 中止 socket 并让后续请求 fail-closed；drop transport 也会 kill 并异步 wait 回收 stdio 子进程。
- 取消（R05c）：`SandboxBackend::execute_with_cancel` 接收 runtime 的取消 token，`FilesystemMiddleware` 的 `execute` 会自动传递；Docker/Podman backend 在已取消时不启动 `docker exec`，取消/调用方 drop 时 supervisor kill+wait host CLI，并用容器内 pid 文件/进程组+内部 marker 清理进程树，`timeout_ms` 超时返回已知 `timed_out` 结果后同样清理。清理只作用于本任务容器，environment stop 只删除自己的容器/网络。runner 断连或无法判定退出状态时返回 `GraphError::UnknownOutcome`，runtime/ToolNode 把 journal 记为 `unknown` 并返回 `UNKNOWN_OUTCOME`，不会伪造 `failed`/`committed` 或自动重放；需要确定结果时使用 reconcile。

## 6. 子 Agent

```rust
use nano_agent::prebuilt::{ChatModel, Message, ToolRegistry};
use nano_agent::provider::LocalChatModel;
use nano_agent::runtime::{
    SubAgentBudgets, SubAgentCreationGrant, SubAgentSpec,
};

let researcher_model: Arc<dyn ChatModel> = Arc::new(
    LocalChatModel::from_fn(|_messages: &[Message]| {
        Ok(Message::assistant("researcher: done"))
    })
    .with_pin("researcher-v1"),
);
let spec = SubAgentSpec {
    name: "researcher".into(),
    description: "Summarize workspace evidence.".into(),
    system_prompt: "Work read-only.".into(),
    tools: ToolRegistry::new(), // 仅暴露允许的工具子集
    model: Some(researcher_model),
    max_steps: Some(4),
    budgets: SubAgentBudgets {
        max_concurrent: 1,
        max_total: 2,
        max_depth: 2,
        max_model_calls: 4,
        max_tool_calls: 4,
        max_tokens: None,
        max_time_ms: Some(60_000),
    },
};
let agent = create_deep_agent(parent_model)
    .subagent(spec)
    .with_defaults()
    .compile()?;
let session = SessionManager::new(agent, None).open("parent");
session.grant_subagent_creation(SubAgentCreationGrant::new(
    "parent",
    vec!["researcher".into()],
    2,
    2,
    SubAgentBudgets::default(),
    principal.clone(),
    u64::MAX,
)).await?;
```

父模型通过 `task` 工具委派（参数 `subagent_type`/`prompt`）。只有 active creation grant 允许的类型才能创建；普通 grant 不继承，子会话工具目录受限。预算包含并发、总数、深度、模型调用、工具调用、可选 token 与墙钟；设置了 `max_tokens` 而 provider 未报告 usage 时 fail-closed 标记 `usage_unknown`。子会话与 inbox/grants 在 memory/SQLite/Postgres execution store 中持久化，`Session::subagent_inbox`、`list_subagents`、`subagent_trace` 可查询；`trace_tree()` 把子事件挂在父 `task` 下。子会话中 `started`/`unknown` 工具不自动重放，恢复走 reconcile。默认 `general-purpose` spec 在父会话无 grant 时自动签发受限 grant。
- 取消（R05d）：通过 runtime 执行 `task` 时，父 run 的取消 token 经 `TaskTool::call_with_context` 传到 child graph/model/tool 与嵌套子 Agent；`Session::cancel_subagent`/`SubAgentManager::cancel`、父 run 取消或父 `task` future 被 drop 都会取消正在 await 的 child future，完成清理后才释放 active run/trace parent 调用链。已取消 child 状态保持 `cancelled`，拒绝 `follow_up_subagent` 和新的 `run_subagent*`；运行中取消不把 inbox 消息标为 `consumed`，也不追加 assistant 完成消息；已消耗 budget 不回滚。可直接调用 `Session::run_subagent_with_cancel`/`SubAgentManager::run_subagent_with_cancel` 传入调用方 token；预取消不会启动模型/工具，也不会把消息标为 `delivered`。父 `task` 与 child 已 started 工具按 R05a 记 journal `unknown`，父 turn 不写 `completed_turns`。旧 `run_subagent` 与无 context `TaskTool::call` 保持兼容。

## 7. Skills 治理

`SKILL.md` frontmatter 必须声明 `name` / `version` / `source` / `content_hash` / `permissions`。`content_hash` 是 frontmatter 之后 body 去首尾空白后的 SHA-256：

```md
---
name: my-skill
description: Example governed skill.
version: 1.0.0
source: repo:skills/my-skill
content_hash: <64 位 SHA-256>
permissions:
  tools: [read_file]
  paths: ["docs/"]
  network_hosts: []
---
# My Skill
...
```

```rust
use nano_agent::runtime::{
    SkillEvaluator, SkillInstaller, SkillRegistry, SkillsMiddleware,
};

let content = std::fs::read_to_string("skills/my-skill/SKILL.md")?;
let report = SkillEvaluator::new().evaluate(&content);
assert!(report.passed, "{:?}", report.issues);

let installer = SkillInstaller::new(store.clone(), clock.clone(), "skills")
    .with_evaluator(SkillEvaluator::new());
let request = installer.request_install("install-session", &content).await?;
// 先展示 request.manifest.permissions 与审批信息；显式批准后才落盘：
let record = installer.approve_request(&request).await?;
let registry = SkillRegistry::new(store.clone());
let middleware = SkillsMiddleware::governed(backend, vec!["skills".into()], registry);
```

- `SkillEvaluator` 结构化报告包含 manifest/hash/content/permissions/hard-floor/path scope/network scope/tool scope/eval 检查；默认允许非 hard-floor 路径、无网络，工具不限制但可用 `with_allowed_tools` 收紧。
- 权限中的 `paths` 不能命中 hard-floor（如 `.env`、`.git/hooks`、`.github/workflows`、`skills/`、`.nano-agent/` 等）；installer 在 request 与 approve 时都会重新校验，篡改或过期/重复消费审批均拒绝并写 audit。
- `SkillsMiddleware` 只注入通过验证且文件内容重新校验通过的 skill 元数据（name/description/path），不注入完整 body；registry 记录被篡改时不注入。
- 仓库自带的示例见 [`skills/nano-agent-builder/SKILL.md`](../skills/nano-agent-builder/SKILL.md)：它只声明 `read_file` 与 `docs/`、`examples/`、`sdk/` 路径，不含 hard-floor 写入或执行权限。

## 8. Service 与 HTTP/SSE 部署

### 8.1 嵌入或 API/worker 分离

- 单进程嵌入：`SessionManager::new(agent, None)` + `Session::{send, stream, send_with_identity, stream_with_identity, start_send_with_identity, cancel_run, pending_interactions, respond, ...}`。调用方需要幂等重试或稳定 run 名称时使用 `TurnIdentity::new().with_idempotency_key("key")`（或 `.with_run_id("run-...")`）；同 key 同输入重试返回已提交状态，不重跑模型/工具。需要主动取消或区分终态时使用 `start_send*` + `RunHandle`（见 §3.4）。
- API/worker 分离：`nano_agent::service::{ServiceApi, ServiceWorker, ServiceStore}`。`ServiceApi` 校验应用传入的已验证 `Principal` 与 session/environment ownership 后写入 durable job；`ServiceWorker` 通过 lease + fencing token claim job（memory 或 Postgres `nano_agent_jobs`），旧 worker 的 complete/fail/renew 被 `StaleLease` 拒绝。执行期间 worker 后台心跳自动续租（默认间隔 `lease_ms/3`，可用 `with_lease_ms`/`with_heartbeat_interval_ms` 调整，TTL 使用注入的 `Clock`），完成/失败前停止心跳；lease 被其他 worker 抢占后旧 worker 会收到 `subscribe_lease_lost()` 广播的 `LeaseLost`，同时取消正在执行的 graph/tool token（停止后续副作用），且不能提交结果。同一 session 的写 turn（`Turn`/`ApprovalResponse`）按持久化入队顺序单飞，同一 session 的后续 turn 保持 queued 直到前一个完成/失败释放或过期重领；不同 session 可由多个 worker 并发执行，`Cancel`/`CancelRun`/`Reconcile` 不被活动写 turn 阻塞；`ServiceApi::submit_cancel_run` 入队的 `CancelRun` job 可取消指定 `run_id` 或该 session 全部活动 run。`EnvironmentManager` 管理 `RuntimeProfile -> Environment` 生命周期、profile hash、owner/lease 与 sandbox readiness。
- 本仓库不负责终端用户认证与 ownership 分配；应用必须在调用 service 前完成认证并传入 verified `Principal`。

### 8.2 HTTP/SSE

```rust
use std::sync::Arc;
use nano_agent::runtime::{Clock, SessionManager, SystemClock};
use nano_agent::service::{EnvironmentManager, HttpApi, MemoryServiceStore, ServiceApi};

let clock: Arc<dyn Clock> = Arc::new(SystemClock);
let store: Arc<dyn nano_agent::service::ServiceStore> = Arc::new(MemoryServiceStore::new());
let sessions = SessionManager::new(agent, None);
let environments = Arc::new(EnvironmentManager::new(Arc::clone(&store), Arc::clone(&clock)));
let api = ServiceApi::new(store, clock);
let http = HttpApi::new(api, sessions).with_environments(environments);
let server = http.bind("127.0.0.1:8787").await?;
println!("{}", server.base_url());
```

端点包括 `GET /health`、`POST/GET /sessions`、`POST /sessions/:id/messages`、`POST /sessions/:id/stream`（SSE `StreamEnvelope`）、`GET pending` / `POST respond` / `POST cancel`（可取消 pending interaction 或指定/全部活动 run）、`GET audit/trace/eval`、`POST eval`、`POST reconcile`、`GET/POST /environments`（含 provision/stop）。客户端断开 SSE 或 messages 连接会取消对应后台 run。错误统一 `{ code, message }` 并映射既有 `ErrorCode`；应用在 `x-nano-principal-id`（及可选 kind/display-name）头或 `POST /sessions` body 中提供 verified principal。完整 schema、状态码表格与 SSE 帧格式见 [服务HTTP接口.md](服务HTTP接口.md)。

TypeScript 客户端零运行时依赖：

```ts
import { NanoAgentClient } from "@nano-agent/sdk";

const client = new NanoAgentClient({
  baseUrl: "http://127.0.0.1:8787",
  principal: { id: "alice", kind: "user", display_name: "Alice" },
});
await client.createSession("session-1");
const reply = await client.sendMessage("session-1", "hello");
for await (const envelope of client.streamMessage("session-1", "stream me")) {
  console.log(envelope.seq, envelope.part.type);
}
```

### 8.3 存储与隔离边界

- `RuntimeProfile` 只是声明，不是执行环境；只有 `EnvironmentManager` provision 成功且 `isolation: "sandbox"` 的环境才能作为 sandbox。memory provisioner 即使 ready 也标记 `isolation: "none"`，不能冒充隔离。
- Postgres execution store 与 checkpoint 可在同库，service 表为 `nano_agent_jobs` / `nano_agent_session_owners` / `nano_agent_environments` / `nano_agent_idempotency`；R02 会在连接时自动为旧 `nano_agent_jobs` 补齐内部 `enqueue_seq` 顺序列。`NANO_AGENT_TEST_POSTGRES_URL` 设置时 CI 会运行 Postgres 用例。
- Postgres execution store 连接时会事务化运行 schema migration（`nano_agent_execution_migrations` + advisory lock）；旧的无版本 `nano_agent_*` 库会补齐缺失表并保留数据，0.1.x `nano_harness_*` 表在无同名新表时自动重命名升级。与 execution store 配对的 `PostgresSaver` 必须连接同一数据库/schema；升级 0.1.x 旧库时先连接 `PostgresExecutionStore` 再连接 `PostgresSaver`，发现新旧表并存会 fail-closed 并要求人工处理。
- `compile()` 会校验 atomic backend 配对：execution store 与 checkpoint reader 必须报告相同身份（内存 store 共享同一实例；SQLite 为规范化文件路径；Postgres 为 user/host/port/dbname/options，包含 schema `search_path`），且 checkpointer 必须通过该 execution store 提交。身份未知、plain saver 或身份不一致都返回稳定的 `ATOMIC_BACKEND_PAIRING` 错误，且不会执行模型或工具。
- Docker/Podman 隔离在独立 crate `nano-sandbox-docker`，默认无 secret、网络 none/allowlist；不要把它和 HostExec 混写。取消/超时清理需要容器内 `/bin/sh`、`/proc` 与基础工具；清理失败或 daemon 失联时结果保持 `unknown`，不要自动重放。`DockerSandboxBackend::container_name()` 可查看本任务环境容器名。

## 9. 完整示例：`full_app`

文件：

- `crates/nano-agent/examples/full_app/main.rs`：可运行入口。
- `crates/nano-agent/examples/full_app/scenario.rs`：完整流程，示例与测试共用。
- `crates/nano-agent/tests/full_app.rs`：示例路径集成测试与 builder skill 验收测试。

运行与验证：

```bash
cargo run -p nano-agent --example full_app --locked
cargo test -p nano-agent --test full_app --locked
```

`scenario::run()` 使用确定性本地 provider 与内存存储，不访问外部网络：

1. `SkillEvaluator` 校验 `skills/nano-agent-builder/SKILL.md`；`SkillInstaller` 请求安装并批准后写入临时 workspace，登记 `SkillRegistry` 并检查 `SkillInstalled` audit。
2. 启动本地 mock MCP HTTP server；`McpClient` + `MapCredentialResolver` 凭据引用完成 discovery 和 allowlist 过滤，`McpMiddleware` 挂入 agent。
3. `PolicyEngine` 让 `mcp__local_srv__echo` 的 egress 动作走 `Ask`，显式允许 `task`；编译带 `researcher` 子 Agent 的 agent，并签发 creation grant。
4. 通过 `HttpApi` 创建 session、处理 environment 生命周期；第一条消息触发 MCP 审批，通过 HTTP `/pending` 与 `/respond` 批准后完成；第二条消息通过 `task` 委派给子 Agent。
5. 通过 HTTP 查询 trace/audit/eval，检查 MCP/task/subagent 事件、20 题 eval 关联与凭据不泄漏。

示例编译与测试在本地门禁/CI 中执行（`cargo build --workspace --examples`、`cargo test --workspace`）。Builder skill 由 `SkillEvaluator` 验证（见 `tests/full_app.rs`），不依赖外部服务。

## 10. 验证清单与相关文档

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=8
cargo build --workspace --examples --locked
cargo doc --workspace --locked --no-deps
cargo +1.88.0 check --workspace --locked
cd sdk/typescript && npm ci && npm run typecheck && npm test
```

- 契约：[治理运行时设计.md](治理运行时设计.md)、[治理扩展设计.md](治理扩展设计.md)
- 架构：[治理运行时架构.md](治理运行时架构.md)
- HTTP/SSE 与 SDK：[服务HTTP接口.md](服务HTTP接口.md)
- 版本/存储/协议兼容：[兼容性矩阵.md](兼容性矩阵.md)
- 错误码与恢复：[故障排查.md](故障排查.md)
- 发布顺序：[release-checklist.md](release-checklist.md)
- Builder skill：[`skills/nano-agent-builder/SKILL.md`](../skills/nano-agent-builder/SKILL.md)
- 示例：`crates/nano-agent/examples/full_app/main.rs`、`crates/nano-agent/tests/full_app.rs`
- README：[`../README.md`](../README.md)
