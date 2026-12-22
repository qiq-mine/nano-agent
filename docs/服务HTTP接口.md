# Service HTTP/SSE 接口（0.2.0）

`nano-service::http` 提供稳定 HTTP/1.1 JSON/SSE API，门面路径为
`nano_agent::service::{HttpApi, HttpServer}`。它覆盖 session 生命周期、消息与
SSE 流、审批/question、audit/trace/eval 证据链、unknown outcome reconcile，以及
RuntimeProfile/Environment 管理。

服务本身**不做终端用户认证**。应用在进入本层前完成认证，并把已验证的
`Principal` 传给服务；所有 session/environment 操作都会在服务层再次校验
ownership，未声明 owner、错误 owner 或主体不匹配均 fail-closed。

## 启动

```rust
use std::sync::Arc;

use nano_agent::runtime::{Clock, SessionManager, SystemClock};
use nano_agent::service::{EnvironmentManager, HttpApi, MemoryServiceStore, ServiceApi};

async fn start(agent: nano_agent::runtime::DeepAgent) -> Result<(), Box<dyn std::error::Error>> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let store: Arc<dyn nano_agent::service::ServiceStore> =
        Arc::new(MemoryServiceStore::new());
    let sessions = SessionManager::new(agent, None);
    let environments =
        Arc::new(EnvironmentManager::new(Arc::clone(&store), Arc::clone(&clock)));
    let api = ServiceApi::new(store, clock);
    let http = HttpApi::new(api, sessions).with_environments(environments);
    let server = http.bind("127.0.0.1:8787").await?;
    println!("{}", server.base_url());
    // server.stop();
    Ok(())
}
```

`ServiceApi` 仍可用于异步 job 队列（见 #78 / `crates/nano-service/tests/service.rs`）。
本 HTTP API 直接在已校验 ownership 的 `Session` 上执行同步读写（与队列入口统一属于 R08）；
SSE 使用 `Session::stream_with_identity`；每个 `StreamEnvelope` 在 yield 前由 S01 持久化到 execution store 事件表（`run_id`/`submission_id`/seq），同时更新 binding `last_stream_seq` 游标以延续序列。
R04 起客户端断开 SSE 或在 messages 响应前断开连接会取消对应后台 run（`NODE_CANCELLED`）；主动取消见 `POST /sessions/:id/cancel`。
messages/stream 支持 R01 幂等键与稳定 `run_id`，见下文"幂等与 run identity"。

## 主体与 ownership

除 `GET /health` 外，每个请求都必须带：

| Header | 必填 | 说明 |
| --- | --- | --- |
| `x-nano-principal-id` | 是（`POST /sessions` 也允许由 body `principal` 提供） | 应用已验证的主体 id |
| `x-nano-principal-kind` | 否 | `user` / `application` / `system`，默认 `user` |
| `x-nano-principal-display-name` | 否 | 展示名 |

`POST /sessions` 的 body 可携带 `principal` 和 `owner`；两者都是同一形态的
Principal。`owner` 省略时默认等于 `principal`；若两者 id 不同，服务返回
`403 POLICY_DENIED`。同一 session 不能被重新声明为其他 owner。

```json
{
  "id": "alice",
  "kind": "user",
  "display_name": "Alice"
}
```

服务只校验应用声明的 ownership，不做 token 解析或用户登录。`Authorization`、
Cookie、API key 等请求头不会被写入响应或错误消息；环境 profile 的 `secrets`
只保存 `name` 与 `source` 引用，不保存 secret 值。

## 幂等与 run identity

`POST /sessions/:id/messages` 与 `POST /sessions/:id/stream` 支持可选的调用方幂等键和稳定 `run_id`：

- 请求头 `Idempotency-Key`，或 body 字段 `idempotency_key`（别名 `idempotencyKey`）。
  header 与 body 同时提供时必须一致，否则返回 `400 INVALID_GRAPH`；空字符串或全空白返回 `400`。
- body 字段 `run_id`（别名 `runId`）；提供时同时作为该 turn 的 `submission_id`（0.2.x 1:1）。
- 仅提供幂等键时，服务按 `(入口 scope, owner, session_id, key)` 派生稳定 `run-<32 hex>`；
  `scope` 为 `http:messages` 或 `http:stream`。不同 key 永不合并，不同入口不共享派生值。
- 同一 key + 相同请求指纹重试：messages 返回原响应与原 `run_id`，不再次执行模型/工具；
  stream 首轮已运行后再次请求返回 `409 IDEMPOTENCY_REPLAY_UNAVAILABLE`（事件已由 S01 持久化，但 HTTP SSE `Last-Event-ID` 重放协议属于 S03，当前不伪造重放）。
- 同一 key + 不同请求内容返回 `409 IDEMPOTENCY_CONFLICT`；显式 `run_id` 被不同请求/入口复用返回 `409 RUN_CONFLICT`；
  同一请求仍在执行返回 `409 IDEMPOTENCY_IN_PROGRESS`。
- 幂等记录持久化在 `ServiceStore`（Memory 或 Postgres `nano_agent_idempotency`），服务重启后仍成立；
  执行失败会释放未完成的 claim，允许用同一 key 重试。幂等记录当前不自动清理/过期。
- 响应 JSON 带 `run_id`，并带 `x-nano-run-id` 响应头；messages 成功响应包含 `state.run_id`；
  stream 的每个 `StreamEnvelope` 带 `run_id`。
- 旧请求不带幂等键/`run_id` 时保持兼容：每次请求仍生成新的 turn，默认 `run_id = submission_id`，
  messages 仍 inline 返回，stream 仍以 `last_stream_seq` 延续；CORS `Access-Control-Allow-Headers`
  已包含 `idempotency-key` 与 `x-nano-run-id`。

## 错误格式

所有非 2xx 响应（包括 SSE 建立前失败）都是统一 JSON：

```json
{ "code": "POLICY_DENIED", "message": "ownership denied: ..." }
```

`code` 使用 `ErrorCode::as_str()` 的大写稳定字符串，例如
`POLICY_DENIED`、`HARD_FLOOR_DENIED`、`APPROVAL_REQUIRED`、`UNKNOWN_OUTCOME`、
`SESSION_EXECUTION_MISMATCH`、`RECONCILE_REJECTED`、`AUDIT_WRITE_FAILED`、
`TASK_NOT_FOUND`、`SERIALIZATION`、`INVALID_GRAPH`、`INTERNAL`，以及 R01 新增的
`IDEMPOTENCY_CONFLICT`、`RUN_CONFLICT`、`IDEMPOTENCY_IN_PROGRESS`、`IDEMPOTENCY_REPLAY_UNAVAILABLE`。

| 场景 | HTTP status | `code` |
| --- | --- | --- |
| 缺少/无效主体 | 401 | `POLICY_DENIED` |
| ownership 不匹配、policy/hard-floor 拒绝 | 403 | `POLICY_DENIED` / `HARD_FLOOR_DENIED` |
| session/environment/job 不存在 | 404 | `TASK_NOT_FOUND` |
| 审批/question 错误、definition 冲突、reconcile/unknown 冲突、幂等/run 冲突、重复 stream、活动 run 被取消 | 409 | 对应 `ErrorCode`（含 `IDEMPOTENCY_CONFLICT` / `RUN_CONFLICT` / `IDEMPOTENCY_IN_PROGRESS` / `IDEMPOTENCY_REPLAY_UNAVAILABLE` / `NODE_CANCELLED`） |
| JSON/参数/protocol 错误 | 400 | `SERIALIZATION` / `INVALID_GRAPH` 等 |
| 内部/audit 写入失败 | 500 | `INTERNAL` / `AUDIT_WRITE_FAILED` |

## 端点

### `GET /health`

无需主体。返回 `200 { "status": "ok" }`。

### `POST /sessions`

创建或打开 session，并声明 owner。重复打开同一 owner 的 session 幂等；声明
其他 owner 返回 `403 POLICY_DENIED`。

请求：

```json
{
  "session_id": "s1",
  "principal": { "id": "alice", "kind": "user", "display_name": "Alice" },
  "owner": { "id": "alice", "kind": "user", "display_name": "Alice" }
}
```

响应 `SessionSummary`：

```json
{
  "session_id": "s1",
  "owner": { "id": "alice", "kind": "user", "display_name": "Alice" },
  "state": {
    "messages": [],
    "todos": [],
    "files": {},
    "usage": {
      "prompt_tokens": 0,
      "completion_tokens": 0,
      "total_tokens": 0,
      "model_calls": 0,
      "tool_calls": 0,
      "usage_reported": false
    },
    "compactions": [],
    "extra": {},
    "submission_id": "",
    "run_id": "",
    "attempt_id": "",
    "definition_hash": ""
  },
  "usage": { "...": "同 state.usage" },
  "binding": null
}
```

`binding` 在首轮开始后为 `{ session_id, definition_id, definition_hash, submission_id?, run_id?, idempotency_key?, request_hash?, completed_turns?, last_stream_seq }`
（未设置的 optional 字段省略；旧 binding 缺 `run_id` 时按 `run_id = submission_id` 解释，不回填）。

### `GET /sessions/:id`

返回当前 session 的 `SessionSummary`（`state` / `usage` / `binding` 摘要）。
恢复前会执行 definition 兼容性检查，不兼容返回 `409 SESSION_EXECUTION_MISMATCH`。

### `POST /sessions/:id/messages`

非流式发送一条用户消息。请求 `{ "text": "hello" }`（`message` 为
`text` 的兼容别名）；可选 `idempotency_key` / `run_id`（也可用 `Idempotency-Key` 头，
见"幂等与 run identity"）。响应带 `run_id` 与 `x-nano-run-id` 头，成功重试重放同一响应：

```json
{
  "session_id": "s1",
  "run_id": "run-...",
  "state": { "messages": [/* ... */], "usage": { /* ... */ }, "run_id": "run-...", "submission_id": "run-..." },
  "usage": { /* ... */ }
}
```

若本轮被 policy 的 `ask` 暂停，pending approval 持久化，随后通过
`GET /pending` 查询、`POST /respond` 响应或 `POST /cancel` 取消。

### `POST /sessions/:id/stream`

SSE 流式执行一轮。请求（可选 `idempotency_key` / `run_id`，也可用 `Idempotency-Key` 头）：

```json
{ "text": "stream me", "modes": ["messages", "values"] }
```

`modes` 省略时使用全部流模式；可选值为 `values` / `updates` / `checkpoints` /
`tasks` / `debug` / `messages` / `custom` / `tools` / `a2ui`。响应头
`Content-Type: text/event-stream; charset=utf-8`、`Cache-Control: no-cache`，
以及 `x-nano-run-id`。相同幂等键的重复 stream 请求返回普通 JSON `409 IDEMPOTENCY_REPLAY_UNAVAILABLE`，不重复执行。

每个事件为一个 `StreamEnvelope` JSON：

```text
event: StreamEnvelope
id: <event_id>
data: {"event_id":"<event_id>","seq":1,"session_id":"s1","submission_id":"sub-...","run_id":"sub-...","attempt_id":"att-...","provisional":true,"committed":false,"ts_ms":1760000000000,"part":{"type":"messages","data":[...]}}

```

`seq` 在 session 内单调递增；`event_id` 可用于去重；`provisional` 与
`committed` 互斥；`run_id` 为本轮稳定 run id（旧记录/旧客户端缺失时按
`run_id = submission_id` 解释）。每条事件发送前由 S01 持久化到 execution store（事件表 + 连续 watermark），并持久化 `last_stream_seq`，新流从下一
`seq` 继续；HTTP SSE 按 `Last-Event-ID`/seq 重放与去重仍待 S03。`part` 沿用 `nano_types::StreamPart` 的 tagged JSON 结构。

R04 起客户端断开连接（关闭 SSE 连接）会取消后台 graph/model 工作并恢复未完成的 session binding；成功完成才写入 completed turn。统一 succeeded/failed/cancelled/unknown SSE 终止帧由 S02 实现，因此当前连接取消/失败时仍可能以 EOF 结束，客户端不能把 EOF 当作成功；可通过 `GET /sessions/:id` 或后续 S02 终止帧确认终态。

### 审批与 question

#### `GET /sessions/:id/pending`

返回 `PendingInteraction[]`。每项带 `kind` 判别字段：

- `tool_approval`：`interaction_id`、`session_id`、`execution_id`、`status`、
  `payload`（含 `tool_name`、精确参数预览、effects、reason、risk、grant scope offer 等）、
  `expires_at_ms`、`nonce`、`args_hash`、`edit_rounds`、`consumed_response?`。
- `question`：`interaction_id`、`question`、`options`、`allow_free_text`、
  `context?`、`created_at_ms`、`expires_at_ms`、`status`、`answer?`、
  `answered_by?`、`answered_at_ms?`。

此外，每个 pending 记录附带由 runtime `nano-a2ui` 生成的展示字段（0.2.0 兼容扩展）：

- `a2ui`：A2UI v1.0 `AgentMessage[]`（`createSurface` 等）。approval 卡片由
  `ToolApprovalDisplay` 生成，包含 `Text` / `Diff` / `TextField` / `Button`
  （`approve` / `reject` / `allow_session` / `edit`）与 `arguments`、`risk`、
  `grant_scope`、绑定 `approval_id`/`nonce`/`args_hash`；question 卡片由
  `QuestionDisplay` 生成，包含 `answer_question` 动作与绑定 `question_id`。
- `display`：runtime 展示快照，含 `surface_id`、`kind`、`tool_name?`、
  `arguments?`、`diff[]`、`risk?`、`reason?`、`grant_scope?`、`question?`、
  `options?`、`allow_free_text?`、`expected_actions[]` 与 `source`（session /
  submission / execution / interaction / approval / call / tool / args_hash /
  nonce / effects / expires_at_ms / status / edit_rounds 等来源标识）。

前端消费方按本节 API 直接渲染 `a2ui` surface，并将 renderer action 映射为
`POST /respond` 的扁平请求；diff、风险、参数、grant range 与来源标识均来自 runtime
下发的 pending 数据，不在客户端伪造。取消 pending 使用 `POST /cancel`。

#### `POST /sessions/:id/respond`

审批响应（扁平字段，`interaction_id` 可换成 `approval_id`）：

```json
{
  "interaction_id": "approval-...",
  "nonce": "...",
  "args_hash": "...",
  "action": "approve",
  "arguments": null,
  "grant_scope": null,
  "grant_ttl_ms": null,
  "reason": null
}
```

`action` 为 `approve` / `reject` / `edit` / `allow_session`。`edit` 会重新执行
policy 与 guardrails。响应 `kind: "tool_approval"`，含 `state` 与 `usage`。

question 响应：

```json
{ "interaction_id": "q-...", "answer": "prod" }
```

（`interaction_id` 可换成 `question_id`）。响应 `kind: "question"`，含更新后的
`question`；`answered_by` 记录应用传入的已验证 principal，并写入 audit。

#### `POST /sessions/:id/cancel`

请求字段均可选：`{ "interaction_id": "..." }` 取消 pending approval 或 question
（`approval_id` / `question_id` 兼容别名）；`{ "run_id": "..." }` 取消该 session 的活动
run；`{}` 或只给 `run_id` 时取消匹配的活动 run（`run_id` 省略则取消该 session 全部活动 run）。
两者同时提供时依次取消 interaction 与匹配 run。

响应示例：

```json
{
  "session_id": "s1",
  "interaction_id": "interaction-...",
  "run_id": "run-...",
  "cancelled": true,
  "active_runs_cancelled": 1
}
```

`interaction_id` / `run_id` 仅在请求提供时出现；`cancelled` 表示至少取消了一个 interaction
或活动 run，`active_runs_cancelled` 为本次新取消的活动 run 数。被取消的 messages 请求返回
`409 NODE_CANCELLED`；旧请求只带 `interaction_id` 保持兼容行为。普通 tool/HostExec 取消与
started 工具 commit guard 已在 R05a 实现（取消时已 started 工具进入 `unknown`，不自动重放）；
MCP、sandbox 与子 Agent 的内部取消边界已由 R05b/R05c/R05d 实现（子 Agent 取消传播到 child graph/model/tool，已取消 child 拒绝新 turn）。

### 证据链

- `GET /sessions/:id/audit` → `AuditEvent[]`（append-only ledger，含 actor、
  session/turn/tool、policy 版本、decision、args_hash/脱敏摘要、结果、耗时、错误码）。
- `GET /sessions/:id/trace` → `{ "session_id": "...", "events": TraceEvent[], "tree": TraceTreeNode[] }`。
- `GET /sessions/:id/eval` → `EvalRunResult[]`；支持 `?run_id=...` 或 `?turn_id=...`
  过滤（同时提供时 `run_id` 优先）。
- `POST /sessions/:id/eval`：请求 `{ "run_id": "run-1", "enable_rewrite": true }`，
  在真实 session 上运行 20 题 intake eval，返回 `EvalRunResult`，每行绑定
  `session_id`、真实 `turn_id`、`run_id` 与 `runtime_event_ids`。重复 `run_id`
  返回 `INTERNAL` 错误。

### `POST /sessions/:id/reconcile`

解决 unknown outcome。请求：

```json
{
  "execution_id": "exec-...",
  "outcome": "committed",
  "result_summary": { "content": "done" },
  "reason": "manual verification"
}
```

`outcome` 为 `committed` / `failed`。请求中的 `actor` 即使存在也会被绑定为当前
已验证 principal；`actor.id = "model"` 会被拒绝（`409 RECONCILE_REJECTED`）。响应
为更新后的 `ToolExecution`（`state: "reconciled"`、`decision_origin` 为调用者 id）。
非 unknown/started 的 execution 再次 reconcile 同样返回 `409 RECONCILE_REJECTED`。

### 环境管理

- `GET /environments` → 当前 principal 拥有的 `ManagedEnvironment[]`。
- `POST /environments`：请求 `{ "profile": RuntimeProfile }`，创建归属当前
  principal 的 unprovisioned environment；返回 `ManagedEnvironment`。
- `GET /environments/:id` → 当前 principal 拥有的 environment（不存在 `404`，
  非 owner `403`）。
- `POST /environments/:id/provision` → 以服务层 lease 执行 provision；返回更新后的
  environment（sandbox provisioner 成功时 `state: "ready"`、`isolation: "sandbox"`）。
- `POST /environments/:id/stop` → 释放资源；返回 `state: "stopped"`。

`ManagedEnvironment` 结构：

```json
{
  "environment": {
    "environment_id": "env-...",
    "profile": { "image": "alpine:3.20", "network": "deny", "secrets": [] },
    "profile_hash": "<sha256>",
    "state": "unprovisioned|provisioning|ready|stopping|stopped|failed",
    "isolation": "none|sandbox",
    "provisioner": null,
    "provisioned_at_ms": null,
    "failure": null
  },
  "owner": { "id": "alice", "kind": "user" },
  "lease_owner": "http-api",
  "lease_expires_at_ms": 1760000030000,
  "updated_at_ms": 1760000000000
}
```

只有 `ready` 且 `isolation: "sandbox"` 的环境可作为 sandbox 使用；未 provision、
已停止或 memory provisioner（`isolation: "none"`）不能冒充 sandbox。worker 的
environment provision/stop job 与 HTTP 路由共享同一 `EnvironmentManager` 语义。

## TypeScript SDK

`sdk/typescript/` 提供零运行时依赖客户端（仅 devDependency `typescript`）：

```ts
import { NanoAgentClient } from "@nano-agent/sdk";

const client = new NanoAgentClient({
  baseUrl: "http://127.0.0.1:8787",
  principal: { id: "alice", kind: "user", display_name: "Alice" },
});
await client.createSession("s1");
const reply = await client.sendMessage("s1", "hello");
for await (const envelope of client.streamMessage("s1", "stream me")) {
  console.log(envelope.seq, envelope.part.type);
}
```

客户端覆盖全部上述端点：`health`、`createSession`、`getSession`、
`sendMessage`、`streamMessage`、`pending`、`respond`、`cancel`、`audit`、`trace`、
`eval`、`runEval`、`reconcile`、`listEnvironments`、`createEnvironment`、
`getEnvironment`、`provisionEnvironment`、`stopEnvironment`。非 2xx 抛出
`NanoAgentApiError`（含 `status`、`code`、`message`）；`SseParser` 与
`parseSseResponse` 处理任意分块、CRLF/LF、多行 `data:`、注释与 EOF flush。

```bash
cd sdk/typescript
npm install
npm run typecheck
npm test
```

Rust HTTP 集成测试：`crates/nano-service/tests/http.rs`。TS 类型检查与解析测试：
`sdk/typescript/test/client.test.mjs`。
