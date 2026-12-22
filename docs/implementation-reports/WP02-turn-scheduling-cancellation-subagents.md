# WP02 实施报告（Turn 调度、取消与子 Agent：R01—R05d）

> 日期：2026-12-22。分支 `main`。前置：WP01（执行提交一致性，报告见 [WP01-execution-commit-consistency.md](WP01-execution-commit-consistency.md)）。
> 本报告只记录实际执行过的检查与未运行项；Docker/Podman、Postgres、在线 provider 等环境限制单独标注，不以跳过用例冒充实测。

## 1. 交付提交

| ID | 提交 | 交付 |
| --- | --- | --- |
| R01 | `82e3100` | 持久化 turn identity 与提交幂等：Job/SessionBinding/HTTP 支持调用方 `run_id`/幂等键、稳定 `submission_id` 映射与冲突/重复错误；重启后不重复执行；旧请求兼容默认。 |
| R02 | `fd2473e` | 同 session 写 turn 单飞与有序调度：同一 `session_id` 锁域串行、跨 session 并发、Postgres 按 session advisory xact lock；取消/其他控制请求不被活动写 turn 阻塞。 |
| R03 | `e64af1f` | Lease 心跳与 stale-worker 失效：`ServiceWorker` 自动续租、后台任务生命周期、基于注入 `Clock` 的 TTL、fencing token 校验、`LeaseLost` 广播与旧 worker `StaleLease`。 |
| R04 | `ac172e6` | `nano-stream::CancellationToken`、`RunHandle`/`RunOutcome`；graph task/重试等待、OpenAI/provider HTTP/SSE、流 drop、主动取消与 HTTP 客户端断开取消；`Session::cancel_run`/`cancel_active_runs`、`POST /cancel`、`CancelRun`。 |
| R05a | `f641dba` | 普通 tool/HostExec 取消：`ToolContext` 取消 API、runtime/`ToolNode` commit guard、已 started 工具取消/丢失转 journal `unknown`、`LocalFsBackend` kill+wait 回收、worker stale lease 传播到 graph/tool token。 |
| R05b | `caa607c` | MCP 取消：stdio/HTTP 请求取消与 `notifications/cancelled`、超时/迟到响应按 id 丢弃、stdio close/drop kill+wait 回收、HTTP close 中止在途请求；`crates/nano-mcp/tests/cancellation.rs` 5 项通过。 |
| R05c | `e422fed` | Sandbox 取消：`SandboxBackend::execute_with_cancel`、`CommandRunner::run_with_cancel`、Docker/Podman supervisor 取消/drop/timeout kill+wait、容器内进程树清理、已知 `timed_out` 与 `UnknownOutcome`/journal `unknown` 分离；真实 Docker live 取消测试 4 项通过。 |
| R05d | `4209822` | 子 Agent 取消：`TaskTool` 将父 run token 传入 child graph/model/tool；active child run token 注册表与 RAII drop guard；`cancel_subagent`/`run_subagent_with_cancel` 取消 await 中的 child future；child 状态保持 `cancelled`、拒绝新 turn、inbox 不消费、不追加 assistant 完成消息；父 `task`/child 已 started 工具 journal `unknown`；消耗的 budget/usage 与 grant 配额不回滚；完成后才释放 active run/trace parent 调用链。 |

公开契约与最小用户文档同步落在 `docs/执行身份与兼容契约.md`、`docs/兼容性矩阵.md`、`docs/Builder指南.md`、`docs/故障排查.md`、`docs/服务HTTP接口.md`、`docs/治理运行时设计.md`。

## 2. 关键行为

- **幂等与调度（R01/R02）**：同 key 同请求返回同 run/job，不同 key 不合并，冲突返回结构化错误；同一 session 写 turn 单飞且按入队顺序执行，跨 session 保持并发；`Cancel`/`CancelRun`/`Reconcile` 不被活动写 turn 阻塞。
- **Lease（R03）**：执行期间按 `lease_ms/3` 自动续租，完成/失败提交前停止心跳；TTL 由注入 `Clock` 判定；过期后可重领，旧 fencing token 的 renew/complete/fail 返回 `StaleLease`，并通过 `LeaseLost` 通知运行中的 worker 取消 token。
- **取消链（R04—R05d）**：`CancellationToken` 从 graph/stream/HTTP 贯穿到模型、普通 tool、HostExec、MCP、sandbox 与子 Agent。取消不写入半成品 super-step，保留已提交 checkpoint，未完成 turn 不写 `completed_turns`；`RunOutcome` 区分 `Done`/`Cancelled`/`Failed`。
- **Unknown 语义（R05a—R05c）**：已 `started` 工具在取消、future drop 或 stale lease 后进入 journal `unknown` 并返回 `UNKNOWN_OUTCOME`，不伪造 `failed`/`committed`、不自动重放；sandbox 超时是已知 `timed_out` 并清理，runner 断连/无退出状态才是 `UnknownOutcome`。
- **子 Agent 取消（R05d）**：父 run 取消、`TaskTool` future drop、`Session::cancel_subagent` 或 `run_subagent_with_cancel` token 取消都会传播到 child graph/model/tool 与嵌套子孙；预取消不启动工作且不投递 inbox；运行中取消保持已派发消息 `delivered` 而非 `consumed`、不追加 assistant；child 状态保持 `cancelled`，拒绝 `follow_up_subagent` 与新 run；`SubAgentCancelled` 审计幂等；成功提交与取消串行，取消先到时不提交成功路径。
- **调用链释放（R05d）**：active run token 与 trace parent 映射由 guard 管理，正常完成/失败/取消清理完成后释放；future 被 drop 时 guard 取消 token 并在同一异步清理任务完成 `cancelled` 持久化后才移除映射，不提前释放 child 调用链。

## 3. 验证结果（实际运行）

环境：aarch64 Linux；本地 Postgres 16 容器 `127.0.0.1:54329`（通过 `NANO_AGENT_TEST_POSTGRES_URL` 注入）；本地 Docker Engine 29.9.1 + `alpine:3.20`（仅 R05c live 测试）。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（R05d 最终提交前；R01—R05c 各提交亦通过） |
| `git diff --check` | 通过 |
| `cargo clippy -p nano-runtime -p nano-prebuilt -p nano-service -p nano-agent --all-targets --locked -- -D warnings` | 通过（R05d 最终） |
| `cargo clippy -p nano-sandbox-docker -p nano-runtime -p nano-prebuilt -p nano-service -p nano-agent --all-targets --locked -- -D warnings` | 通过（R05c） |
| `cargo test -p nano-runtime --lib subagent --offline` | 通过（1 项：active/trace parent 注册表 release/drop 清理） |
| `cargo test -p nano-runtime --test subagent_cancellation --offline` | 通过（7 passed：父取消传播到 child tool、直接取消 await 中 child future、取消 await 中 child model、预取消不启动/不投递、消耗 budget/usage 与 grant 配额保留、drop future 清理与幂等取消、嵌套 child/grandchild 传播） |
| `cargo test -p nano-runtime --test subagent_sessions --offline` | 通过（10 passed；原 barrier 取消测试改为断言 prompt cancel，覆盖子 Agent 会话、预算、grant、trace 与 SQLite 重启） |
| `cargo test -p nano-runtime --test tool_cancellation --offline` | 通过（6 passed，R05a 目标测试） |
| `cargo test -p nano-mcp --test cancellation --offline` | 通过（5 passed，R05b 目标测试） |
| `cargo test -p nano-runtime --test host_sandbox_traces --offline` | 通过（3 passed，含 sandbox disconnect -> journal `unknown`/`UNKNOWN_OUTCOME`、trace `unknown`、无 committed/failed） |
| `cargo test -p nano-sandbox-docker --locked` | 通过（R05c：5 unit + 4 live cancellation + 4 defaults + 3 isolation + 1 existing live；live 测试在本地 Docker + `alpine:3.20` 实际运行，未跳过） |
| `NANO_AGENT_TEST_POSTGRES_URL=postgresql://postgres:postgres@127.0.0.1:54329/postgres cargo test --workspace --locked` | 通过（exit 0；包含 Postgres execution/service/checkpoint 与 R05d 集成测试，无失败用例） |
| `cargo test -p nano-agent --test full_app --locked` | 通过（3 passed） |
| `cargo tree -p nano-engine -p nano-graph -e normal --locked` | 均不包含 `nano-runtime`（反向依赖检查通过） |
| `unset NANO_AGENT_TEST_POSTGRES_URL` 时 Postgres 用例 | 按仓库约定跳过；本报告不将其计为实测 |

## 4. 限制与未运行项

- **环境限制**：Podman 未验证；在线模型 provider、TS SDK（`sdk/typescript`）、`app/` 门禁未运行；Postgres 仅验证本地 `127.0.0.1:54329` 容器，默认 5432/CI/远程 Postgres 未运行。
- **Sandbox（R05c）**：live 测试仅覆盖 Docker 29.9.1 + `alpine:3.20`；容器内清理依赖 `/bin/sh`、`/proc`、`awk`/`tr`/`grep`，极简镜像可能无法回收容器内进程；容器/daemon 执行中失联无法保证 kill 成功，但 journal 保持 `unknown` 不伪造结果。
- **子 Agent（R05d）**：drop guard 依赖 Tokio runtime 异步持久化 `cancelled`；无 runtime 的同步 drop 只能取消 token 并释放内存映射；自定义模型/工具不读取取消 token 时仍只能依赖 graph 边界 drop future；嵌套取消需要 child 委托路径显式传递 `ctx.cancel_token()`/`run_subagent_with_cancel`，默认 child spec 不自动暴露 `task` 工具。
- **后续模块**：取消后的 ServiceWorker job 结构化终态/重试分类属于 R06；child checkpoint/resume 与 child pending approval 属于 R07；HTTP messages/stream 与 `ServiceApi` 执行入口统一属于 R08；SSE 统一终止帧属于 S02；stream 事件持久化/重放属于 S01/S03。
- **范围外**：WP13 Live、WP14 InstructionOptimizer 未实施；工作区原有未提交 `README.md` 与三份未跟踪规划文档保持未触碰、未提交。
