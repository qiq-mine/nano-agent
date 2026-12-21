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
本 HTTP API 直接在已校验 ownership 的 `Session` 上执行同步读写；SSE 使用
`Session::stream`，每条事件持久化 `last_stream_seq` 以支持重连序列延续。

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

## 错误格式

所有非 2xx 响应（包括 SSE 建立前失败）都是统一 JSON：

```json
{ "code": "POLICY_DENIED", "message": "ownership denied: ..." }
```

`code` 使用既有 `ErrorCode::as_str()` 的大写稳定字符串，例如
`POLICY_DENIED`、`HARD_FLOOR_DENIED`、`APPROVAL_REQUIRED`、`UNKNOWN_OUTCOME`、
`SESSION_EXECUTION_MISMATCH`、`RECONCILE_REJECTED`、`AUDIT_WRITE_FAILED`、
`TASK_NOT_FOUND`、`SERIALIZATION`、`INVALID_GRAPH`、`INTERNAL`。

| 场景 | HTTP status | `code` |
| --- | --- | --- |
| 缺少/无效主体 | 401 | `POLICY_DENIED` |
| ownership 不匹配、policy/hard-floor 拒绝 | 403 | `POLICY_DENIED` / `HARD_FLOOR_DENIED` |
| session/environment/job 不存在 | 404 | `TASK_NOT_FOUND` |
| 审批/question 错误、definition 冲突、reconcile/unknown 冲突 | 409 | 对应 `ErrorCode` |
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
    "attempt_id": "",
    "definition_hash": ""
  },
  "usage": { "...": "同 state.usage" },
  "binding": null
}
```

`binding` 在首轮开始后为 `{ session_id, definition_id, definition_hash, submission_id, last_stream_seq }`。

### `GET /sessions/:id`

返回当前 session 的 `SessionSummary`（`state` / `usage` / `binding` 摘要）。
恢复前会执行 definition 兼容性检查，不兼容返回 `409 SESSION_EXECUTION_MISMATCH`。

### `POST /sessions/:id/messages`

非流式发送一条用户消息。请求 `{ "text": "hello" }`（`message` 为
`text` 的兼容别名）。响应：

```json
{
  "session_id": "s1",
  "state": { "messages": [/* ... */], "usage": { /* ... */ } },
  "usage": { /* ... */ }
}
```

若本轮被 policy 的 `ask` 暂停，pending approval 持久化，随后通过
`GET /pending` 查询、`POST /respond` 响应或 `POST /cancel` 取消。

### `POST /sessions/:id/stream`

SSE 流式执行一轮。请求：

```json
{ "text": "stream me", "modes": ["messages", "values"] }
```

`modes` 省略时使用全部流模式；可选值为 `values` / `updates` / `checkpoints` /
`tasks` / `debug` / `messages` / `custom` / `tools` / `a2ui`。响应头
`Content-Type: text/event-stream; charset=utf-8`、`Cache-Control: no-cache`。

每个事件为一个 `StreamEnvelope` JSON：

```text
event: StreamEnvelope
id: <event_id>
data: {"event_id":"<event_id>","seq":1,"session_id":"s1","submission_id":"sub-...","attempt_id":"att-...","provisional":true,"committed":false,"ts_ms":1760000000000,"part":{"type":"messages","data":[...]}}

```

`seq` 在 session 内单调递增；`event_id` 可用于去重；`provisional` 与
`committed` 互斥。每条事件发送后会持久化 `last_stream_seq`，重连时新流从下一
`seq` 继续。`part` 沿用 `nano_types::StreamPart` 的 tagged JSON 结构。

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

前端 Protocol Inspector 直接渲染 `a2ui` surface，并将 renderer action 映射为
`POST /respond` 的扁平请求；diff、风险、参数、grant range 与来源标识均来自 runtime
下发的 pending 数据，不在浏览器端伪造。取消 pending 使用 `POST /cancel`。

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

请求 `{ "interaction_id": "..." }`（`approval_id` / `question_id` 兼容别名）。
取消 pending approval 或 question，响应 `{ "session_id": "...", "interaction_id": "...", "cancelled": true }`。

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
