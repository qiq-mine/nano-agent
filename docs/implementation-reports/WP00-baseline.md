# WP00 基线报告（G01：基线与复现矩阵）

> 日期：2026-12-22。基线 commit：`bdd5461`（branch `main`）。
> 本报告只记录基线状态与证据等级。**"仅代码证据" 表示通过阅读代码得出、未在运行中复现的结论；"已复现" 表示在本环境实际运行复现；"不成立" 表示经核查该项怀疑与代码事实不符。** 本任务未做进程 kill 级故障注入，所有缺陷描述均不声称已复现。

## 1. 工作区归属

| 内容 | 归属 | 处理 |
| --- | --- | --- |
| `README.md` 未提交修改（文档索引新增一行，指向三份规划文档） | 规划方/用户 | 不触碰，不纳入本任务提交 |
| `docs/模块实施AgentPrompt.md`、`docs/模块实施计划.md`、`docs/模块能力演进方案.md`（未跟踪） | 规划方/用户 | 不触碰，不纳入本任务提交 |

本任务自有进度记录在 `target/module-implementation-progress.json`（target 不入库，不提交）。

## 2. 门禁基线（脱敏命令与结果）

在 `bdd5461` 上执行：

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（exit 0，无输出） |
| `cargo test --workspace --locked` | 通过（exit 0，无失败用例） |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过（exit 0） |

环境注意事项：

- 首次 `cargo test --workspace --locked` 在链接阶段失败：`/usr/bin/aarch64-linux-gnu-ld.bfd: final link failed: No space left on device`（磁盘 100%，影响 `crash_recovery` 示例构建，3 个测试报 `crash_resume failed to build`）。清理 `target/debug/incremental` 与 `target/debug/examples` 后重跑全绿。**该失败为构建环境磁盘耗尽，不是代码回归。**
- `NANO_AGENT_TEST_POSTGRES_URL` 未设置：Postgres checkpoint/execution/service 用例按仓库约定跳过，本报告不声称 Postgres 路径已实测。
- Docker/Podman 隔离执行、在线模型、TS SDK（`sdk/typescript`）与 `app/` 门禁在本基线**未运行**。

## 3. 复现矩阵（按静态审计主题逐项）

### 3.1 事务（执行提交一致性）

**等级：仅代码证据。**

- `ExecutionBatch` / `ExecutionStore::commit_batch` 存在（`crates/nano-runtime/src/execution_batch.rs`、`execution_store.rs:400`），memory/SQLite/Postgres 均实现了 `commit_batch`，Postgres 走单事务 `apply_pg_batch`。
- 但图 checkpointer 与 execution store 是两条独立写边界：生产执行路径把 checkpoint 写到 `Checkpointer`、把 journal/pending/audit 写到 `ExecutionStore`，二者不在同一事务内。`ExecutionBatch.checkpoint`（`CheckpointWrite`）在生产路径未被填充——`git grep` 显示只有测试（`audit_ledger.rs`、`p0a_crash_recovery.rs`）手工构造它。
- 计划指出的窗口（journal 已写/checkpoint 失败、checkpoint 已写/后续失败、审批 CAS 前后）**未做进程 kill 复现**；现有 `p0a_crash_recovery.rs` 仍以手工构造 `CheckpointWrite` 证明原子性，未覆盖真实执行路径。

### 3.2 Lease（worker 心跳与失效）

**等级：仅代码证据。**

- lease + fencing 语义存在：`claim_job` 递增 `fencing_token`、`verify_lease`、`renew_job_lease` API、`StaleLease` 错误（`crates/nano-service/src/job.rs`、`store.rs`、`error.rs`）。
- 但 `crates/nano-service/src/worker.rs` 的执行循环没有任何续租/心跳调用：`process_next_job` claim 一次后直接执行到 complete/fail。默认 lease 为 30s（`DEFAULT_WORKER_LEASE_MS`），长模型/工具调用超过 lease 后 job 可被第二个 worker 接管，而旧 worker 收不到取消信号、仍可能继续产生副作用。
- "慢任务跨 lease 无重复领取"未运行复现；"lease 丢失后旧 worker 新副作用被阻止"无代码路径支持。

### 3.3 重连（stream 重放）

**等级：仅代码证据。**

- 断线重连仅靠 `SessionBinding.last_stream_seq` 水位（`crates/nano-runtime/src/session.rs:238-287`、`journal.rs:249`）加 `(session_id, seq)` 去重（`EnvelopeStream`）。execution store 没有持久化 stream envelope / 可重建事件记录。
- 即：断线后客户端只能知道"我收到过哪些 seq"，服务端**无法回放**缺失事件；重连后只能继续新事件。这与计划 S01/S03 的"按 seq 重放"要求不符。
- 真实断线重放未运行复现；`crates/nano-service/tests/http.rs:382` 只断言水位更新。

### 3.4 网络（egress 边界）

**等级：仅代码证据（承诺与实现不符）。**

- `nano-sandbox-docker` 的 allowlist 用**专用 docker network（bridge）**实现（`crates/nano-sandbox-docker/src/spec.rs:317` 测试名 `allowlist_uses_dedicated_network_not_host`），代码中不存在任何 host/DNS/IP/重定向过滤（`git grep` 无 `IpAddr`/DNS 解析逻辑）。
- 因此 "专属 bridge = host allowlist" 的保证不成立：allowlisted 网络内的容器仍可访问任意可达地址。计划 S05 认定该保证为错误承诺，需 fail-closed 或改名并修文档。真实网络可达性测试**未运行**。

### 3.5 压缩（compaction 触发口径）

**等级：仅代码证据。**

- `crates/nano-runtime/src/builtin/summarization.rs:161-169`：`estimate_tokens` 优先返回 `ctx.state.usage.prompt_tokens`（跨轮累计的 prompt tokens），否则退化为字符数/4 估算。
- 累计 usage 只增不减，长会话会永久超过 `trigger_tokens`（默认 8000），每轮触发压缩，且压缩触发与**当前请求窗口**无关——与计划 S07"以当前请求上下文大小和模型窗口为依据"不符。
- summary 调用走独立 `ChatModel::invoke_response` + `StreamWriter::noop()`，其 token/延迟不进入 usage/trace/budget 统计。未运行复现。

### 3.6 子 Agent（child checkpoint 与 pending）

**等级：仅代码证据。**

- `crates/nano-runtime/src/subagent.rs:692-724`：child `graph().invoke` 成功返回后，`object.remove(INTERRUPT)` 删除 `__interrupt__`，随后按成功消费 inbox 并追加 assistant 消息——child 内 paused 的 approval/question 未上浮父级、也没有可恢复的 child checkpoint；与计划 R07"不得删除 `__interrupt__` 后当成功消费"不符。
- child 的 `run_id` 由 `session_id:last_seq` 的 SHA-256 派生（`subagent.rs:662-665`），非调用方幂等键，重复投递无结构化冲突语义。
- 子 Agent 中断重启后 resume 路径未运行复现。

## 4. WP00 报告：环境与范围

- **无法运行的环境**：Postgres（测试变量未设置，相关用例跳过）、Docker/Podman、在线模型 provider、TS SDK 与 `app/` 门禁。
- **首批实际启用的工作包**：WP00（本报告）、WP01（执行提交一致性 E01—E04）、WP02（R01—R08）为核心起点；WP03 SQLite 切片随后。
- **契约变更入口**：G02 将产出 `docs/执行身份与兼容契约.md`（run_id 与 submission_id 关系、主键命名空间、schema 版本策略、默认绑定与迁移要求）；代码层的契约变化必须先落入该文档再实施。

## 5. 剩余风险

1. 上述 6 项均为静态代码证据，未做进程级复现；WP01/WP02 实施时须先为对应项补复现测试（先红后绿）。
2. 磁盘空间紧张（清理后约 11G 可用）：后续构建若再触顶，需先清理 target 再判定失败归属。
3. Postgres 路径（E03）依赖 `NANO_AGENT_TEST_POSTGRES_URL` 环境，缺失时只能报告为未实测，不得声称通过。
