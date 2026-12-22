# WP01 实施报告（执行提交一致性：E01—E04）

> 日期：2026-12-22。分支 `main`。前置契约提交：G01 `f6c1f7a`、G02 `c37ce85`。
> 本报告只记录实际执行过的检查和未执行项；模拟故障注入与真实进程 kill 分开标注，不以模拟测试冒充进程级验收。

## 1. 交付提交

| ID | 提交 | 交付 |
| --- | --- | --- |
| E01 | `9582ac3` | `ExecutionBatch` 协调协议与 `ExecutionCommitter`：`Committed`/`RolledBack`/`Unknown` 分类、`resolve_commit` 回读、`FaultInjectingCommitter` 故障模式、`StoreCommitter` blanket 实现；memory/SQLite `commit_batch` 与故障注入测试。 |
| E02 | `0d82d17` | 真实执行链接入：`ExecutionCheckpointSaver` 把 graph checkpoint 编码为 `CheckpointWrite`，经 `ExecutionStore::commit_batch` 提交，`Unknown` 时用 `resolve_commit` 回读；SQLite 提交路径集成测试与文档。 |
| E03 | `1f13f49` | Postgres 提交路径、`get_checkpoint` 回读与版本化 schema migration（`nano_agent_execution_migrations`、advisory lock、旧库幂等补齐、`nano_harness_*` 重命名与冲突 fail-closed）；SQLite/Postgres 共用 `tests/support` logical conformance。 |
| E04 | `f2154b9` | Builder 原子后端配对校验（`atomic_backend`、`ATOMIC_BACKEND_PAIRING`、稳定身份 API、内存 checkpoint reader）；全部 examples/tests 迁移；真实进程 `SIGKILL` 恢复验收；文档更新。 |

公开契约同步落在 `docs/执行身份与兼容契约.md`、`docs/兼容性矩阵.md`、`docs/治理运行时设计.md`、`docs/Builder指南.md`、`docs/故障排查.md`。

## 2. 关键行为

- **同库同事务**：checkpoint 写入通过 `ExecutionBatch.checkpoint` 进入 `commit_batch`，与 journal/pending/grant/audit 共用单事务；`ExecutionCheckpointSaver` 的 `get_tuple`/`list`/`put_writes` 委托同一物理后端的 reader。
- **unknown 不重放**：提交确认丢失时返回 `Unknown`，由 `resolve_commit` 回读得到 `Committed`/`RolledBack`/`Partial`；工具结果已 `committed` 但后续 checkpoint 失败时，恢复从 journal 回读结果，不重跑副作用。
- **配对校验**：`DeepAgentBuilder::compile` 校验 checkpointer 的 `atomic_store_identity`、`backend_identity` 与 `ExecutionStore::backend_identity`。plain saver、reader 指向不同 SQLite 文件/Postgres schema、store 与 reader 身份未知或不一致均在模型/工具执行前返回 `GraphError::InvalidGraph("ATOMIC_BACKEND_PAIRING: ...")`；仅 `.execution_store(...)` 不挂 checkpointer 保持兼容。
- **稳定身份**：内存为共享实例指针（`MemoryExecutionStore::checkpoint_reader()`）；SQLite 为规范化文件路径；Postgres 为 `postgres://user@host:port/dbname?options=...`（options 含 schema `search_path`），错误消息不包含密码。
- **真实 kill 验收**：`crates/nano-runtime/tests/p0a_crash_recovery.rs` 实测两项：
  1. `host_exec_crash_does_not_replay_write_and_unknown_can_reconcile`：HostExec 写副作用后对 `p0a_crash` 子进程执行 `SIGKILL`，重启后不重放写、`started`/`unknown` 可 reconcile。
  2. `killed_process_does_not_replay_committed_tool_result_after_missing_checkpoint`：工具结果已 `committed`、下一 graph checkpoint 尚未写入时对子进程执行 `SIGKILL`，重启从 journal 回读 `committed` 结果，副作用只发生一次，checkpoint 与 journal 一致。
  `p0a_crash` 示例已改为原子后端（`ExecutionCheckpointSaver` + 同库 `SqliteSaver` reader），并通过可选的提交后 checkpoint 前停机包装器构造真实窗口；不是返回模拟错误的替代实现。

## 3. 验证结果（实际运行）

环境：aarch64 Linux；本地 Postgres 16 容器 `127.0.0.1:54329`（连接串通过 `NANO_AGENT_TEST_POSTGRES_URL` 注入），每个 Postgres 用例使用临时 schema 并在结束时 `DROP SCHEMA ... CASCADE`。

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy -p nano-checkpoint -p nano-checkpoint-sqlite -p nano-checkpoint-postgres -p nano-runtime -p nano-service -p nano-mcp -p nano-provider -p nano-agent --all-targets --locked -- -D warnings` | 通过 |
| `NANO_AGENT_TEST_POSTGRES_URL=... cargo test -p nano-checkpoint -p nano-checkpoint-sqlite -p nano-checkpoint-postgres -p nano-runtime --locked` | 通过；checkpoint memory 11、sqlite 3、postgres 2；runtime 全部集成测试通过（含 `builder_pairing` 9、`sqlite_commit_path` 5、`postgres_commit_path` 10、`p0a_crash_recovery` 13） |
| `NANO_AGENT_TEST_POSTGRES_URL=... cargo test --workspace --locked` | 通过（exit 0，无失败用例） |
| `cargo test -p nano-agent --test full_app --locked` | 通过（3 passed） |
| `cargo tree -p nano-engine -e normal --locked` / `cargo tree -p nano-graph -e normal --locked` | 均不包含 `nano-runtime`（反向依赖检查通过） |
| `unset NANO_AGENT_TEST_POSTGRES_URL` 时 Postgres 用例 | 按仓库约定 early-return skip；**仅跳过，不计为实测** |

## 4. 限制与未运行项

- Postgres 验证基于本地 `127.0.0.1:54329` 容器；默认 `5432` URL、CI/远程 Postgres 未运行。
- Docker/Podman sandbox、在线模型 provider、TS SDK（`sdk/typescript`）、`app/` 门禁未运行。
- `p0a_crash` 的真实 kill 验收是 HostExec 本地子进程场景，不等同于容器内 sandbox 取消/回收；后者属于 WP02 R05c 等后续工作包。
- `put_writes` 仍按 E02 设计委托给同库 reader（SQLite/Postgres/Memory reader 直接写 pending writes），不在 `ExecutionBatch` 单事务内；原子事务范围是 checkpoint `put` 与 journal/pending/audit 等 batch 写入。
- 第三方自定义 `ExecutionStore`/`CheckpointSaver` 默认 `backend_identity` 返回 `None`，保持源码兼容但在启用 checkpointer 的 builder 中会被拒绝，需显式实现稳定身份并接入 `get_checkpoint`。
- E03 旧 0.1.x 库升级要求先连接 `PostgresExecutionStore` 再连接 `PostgresSaver`；若新旧表并存按 fail-closed 人工处理，不做自动合并。
- 工作区原有未提交 `README.md` 与三份未跟踪规划文档保持未触碰、未提交。
