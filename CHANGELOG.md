# Changelog

## 未发布

- 0.2.0：Skills 治理。`SKILL.md` frontmatter 必须声明 name / version / source / content_hash / permissions（tools、paths、network_hosts），解析时校验 body SHA-256 与权限结构，缺失、畸形、hash 不匹配、路径遍历、hard-floor 路径均拒绝。新增 `SkillEvaluator` 结构化报告（manifest / content_hash / permissions / hard_floor / path_scope / network_scope / tool_scope / eval checks）。`SkillInstaller` 安装/更新先生成持久化 pending approval（绑定 content_hash、nonce、过期时间与权限摘要），只有明确 `approve` 后才写入目标 skills 目录并登记 `SkillRegistry`，`reject`/过期/重复消费/未批准均不落盘；更新重新执行权限评估并写 audit（ApprovalRequested / ApprovalConsumed / SkillInstalled / SkillUpdated / SkillRejected，结果摘要含权限声明）。`SkillRegistry` 持久化验证通过的 skill 到 execution store（memory / SQLite / Postgres）；`SkillsMiddleware` 仅注入已登记且文件内容重新校验通过的 skill 元数据，hash 不匹配或权限解析失败不注入。
- 0.2.0：Specialist manifest。新增不可变 `SpecialistManifest`：字段私有，`SpecialistManifest::compile` 计算 canonical SHA-256，绑定 manifest_version / id / version / description / instructions / tools / model provider+name+pin / policy 规范化快照 / eval fixture 或内联 cases 及其 hash / middleware / runtime_profile_hash；`verify()` 与 JSON 反序列化校验 hash，篡改被拒。`Specialist::instantiate` 校验 manifest、工具为 builder 注册工具子集并限制编译目录只暴露 manifest tools、校验 model pin、policy 与 runtime profile 绑定，把 `definition_id` / `definition_version` / `manifest_hash` 写入 `AgentDefinition` 并纳入 definition hash；变更任一 manifest 字段产生新 hash，旧 session 恢复返回 `SESSION_EXECUTION_MISMATCH`，需显式 migrate。`Specialist::run_eval` 运行 fixture/内联 eval cases 并输出结构化报告；内置只读 `security_reviewer` 示例（fixture `fixtures/specialists/security_reviewer.json`）验证 public read allow、敏感读取 ask、write/execute deny。
- 0.2.0：持久化子 Agent session。`SubAgentMiddleware` 的 `task` 工具接入 `SubAgentManager`，子会话使用独立 `{parent}/subagents/{child_id}` 与会话级 Policy / journal / audit；`nano_agent_subagent_sessions`、`nano_agent_subagent_inbox` 与 creation grant 持久化到 execution store（memory / SQLite / Postgres），重启后可继续读取。创建子会话必须由父 session 的显式 creation grant 授权，普通 grant 不继承；支持允许类型、并发/总数/max_depth/模型调用/工具调用/token/墙钟预算（token 预算遇 usage 未知 fail-closed 标注 `usage_unknown`），预算拒绝写 audit/trace。提供 create / follow_up / run / cancel / close / status / inbox / trace / list API；cancel/close 后拒绝新消息与模型调用，子会话 journal 中已 started/unknown 的工具不自动重放。子模型/工具 trace 以 `parent_event_id` 挂在父 `subagent` 事件下，`Session::trace_tree()` 合并子会话事件。默认 `general-purpose` spec 自动签发受限 creation grant，保持默认 `task` 可用。
- 0.2.0：Provider / credential 抽象（`nano-provider` / 门面 `nano_agent::provider`）。新增 `CredentialRef` 与 memory/env/keychain/secret-manager/file resolver，`SecretValue` 的 Debug / Display / 序列化输出 `***` 且缺失凭据 fail-closed。提供 `AnthropicChatModel`（`POST /v1/messages`，text + tool_use/tool_result、usage）、`GeminiChatModel`（`POST /v1beta/models/{model}:generateContent`，functionCall/functionResponse、usage）、`LocalChatModel`（in-process / 本地 OpenAI-compatible）与 `OpenAiCompatible` 适配器；`nano-openai` 保留现有 `OpenAiChatModel`。`RetryPolicy` 只重试 429、5xx、超时/连接失败，4xx 不重试；每次 attempt 记录脱敏 `ProviderDiagnostics`，进入 `ModelOutput` 与 runtime trace，usage 未知与 `Known(0)` 严格区分；provider/model/pin 进入 `AgentDefinitionModel` 与定义哈希。
- 0.2.0：MCP client（`nano-mcp` / 门面 `nano_agent::mcp`）。独立 crate，不进入 `nano-engine` / `nano-graph` 依赖树。支持 JSON-RPC 2.0 stdio 与 HTTP 传输、`initialize` / `notifications/initialized` / `tools/list` / `tools/call`、递增请求 id、超时取消与可诊断协议/工具错误。工具以 `mcp__{server}__{tool}` 限定名注册，发现后按 allowlist 过滤并应用 `tool_overrides`；stdio 默认 `ExecutionLocation::McpStdio` + `[Exec]`，HTTP 默认 `ExecutionLocation::McpHttp` + `[Egress]`，override 不能把 `Exec`/`Egress` 改为只读。凭据通过 `CredentialResolver` 在连接/请求前解析，仅注入 transport，缺失即 fail-closed 且不启动 stdio server；descriptor、trace、audit、工具结果与错误均脱敏。`McpToolset` 可插入 `ToolRegistry`，`McpMiddleware` 把 MCP 工具接入既有 Policy v2、journal、audit 与 trace。
- 0.2.0：Eval 关联真实 runtime 事件。`Session::run_intake_eval` 把 20 题结果绑定真实 session / turn (`submission_id`) / run 与 `TraceEvent(kind = eval)` 事件 id，结果持久化到 execution store 并支持按 session / turn / run 查询；`nano-runtime::EvidenceApi` 提供 audit / trace / eval 查询与触发接口，Protocol Inspector 连接真实 service API 展示 trace/eval 关联，无 API 时明确标注 demo 回退。
- 0.2.0：产品命名对齐 nano-agent。门面 crate 由 `nano-harness` 改为 `nano-agent`；`Cargo.toml` 的 `repository` 改为 `https://github.com/qiq-mine/nano-agent`；checkpoint 与 execution store 表前缀由 `nano_harness_*` 改为 `nano_agent_*`；测试环境变量由 `NANO_HARNESS_*` 改为 `NANO_AGENT_*`。公开错误类型仍为 `GraphError` / `ErrorCode`，经门面 `nano_agent::types` 导出。GitHub 仓库名保持 `qiq-mine/nano-agent`。
- 0.2.0：Policy v2。未配置 policy 时按工具 effect 做 allow/ask/deny；未声明 effects 默认 ask，unattended 下 deny。Hard floor 不能被 allowlist 或 bypass 绕过。参数按 RFC 8785 规范化并计算 `args_hash`。
- 0.2.0：跨重启 Grant 与一次性审批。Grant 绑定 session、工具、`args_hash` 与/或范围，可撤销、会过期，不能只按工具名放行，也不能绕过 deny 或 hard floor。审批必须带回 `approval_id`、`nonce`、`args_hash`，并以 CAS 一次性消费；`edit` 后重跑 policy。
- 0.2.0：ToolExecution journal。内部 `execution_id` 绑定 session、submission、attempt、tool_call_index 与 call_id。`committed` 回读结果；`started` / `unknown` 禁止自动重放，可查询并 reconcile。journal 与 checkpoint 同库。
- 0.2.0：append-only audit ledger 与 pending 同库。执行前 audit / 意图写入失败阻断副作用（`AUDIT_WRITE_FAILED`）；执行后写入失败进入 `unknown` 并记录 `audit_degraded`。默认不保存敏感原文，低熵秘密用 store 级 keyed HMAC。废止 best-effort Store audit。
- 0.2.0：HostExec 命名分离。`LocalFsBackend` 的宿主机 `execute` 归到 `HostExecBackend`；`SandboxBackend` 只表示真正隔离执行，LocalFs 不再实现该 trait。路径 confinement 继续叫 confinement。`execute` 的 `execution_location` 与结果字段记录实际 backend 种类。P0a 执行面仍是 HostExec/LocalFs。
- 0.2.0：RuntimeProfile 与 Environment。`RuntimeProfile` 声明镜像、挂载、只读/可写范围、网络 allowlist、环境变量、secret 注入与 CPU/内存/时间/进程限制，本身不是执行环境。`Environment` 是按 profile provision 出来的实例，带 unprovisioned / provisioning / ready / stopping / stopped / failed 生命周期。未 provision 或未隔离的 profile / environment 不能当作 sandbox。`runtime_profile_hash` 纳入 definition hash。工具注册时可声明 `application_callback` / `host_exec` / `sandbox` / `mcp_stdio` / `mcp_http`。Docker/Podman adapter 不在本切片。
- 0.2.0：Guardrails 与内容来源。Middleware 增加 `before_input`、`before_output`、`on_event`。`MessageRecord.source` 收束为 `user` / `application` / `tool` / `memory` / `subagent` / `system`。来源为 tool / memory / subagent 的不可信内容不能驱动非只读工具免审执行；即使 grant 命中，参数明显来自不可信内容时默认升为 `ask`，unattended 则 `deny`。Policy v2 强制填充 `content_sources`。会话流事件带 `StreamEnvelope`（`event_id`、`seq`、`provisional` / `committed`），客户端可按 `(session_id, seq)` 或 `event_id` 去重。
- 0.2.0：AgentDefinition 兼容校验。`definition_hash` 对 instructions、model、tools、policy、middleware、runtime profile 的规范化 JSON 做 SHA-256。Session 创建时记下 `definition_id` + `definition_hash`。恢复时 hash 相同则继续；hash 不同但调用方显式迁移则重绑并写 audit；否则返回 `SESSION_EXECUTION_MISMATCH`，不继续跑工具。0.1.x session 没有 hash，打开时视为不兼容，除非走迁移。
- 0.2.0：独立 crate `nano-sandbox-docker` 提供 Docker/Podman 沙箱 adapter。`SandboxBackend` 只由真正隔离的 adapter 实现。默认不注入 secret，网络默认 `--network none`，allowlist 使用独立网络且禁止 host 网络。`execute` 的 `execution_location` 记为 `sandbox`，与 HostExec 的 `host_exec` 区分。`nano-engine` 与 `nano-graph` 不依赖该 crate。
- 0.2.0：A2UI 与 eval 接线。治理审批 interrupt 带精确参数、diff、风险、grant 范围、`approval_id`、`args_hash`、`nonce` 与过期时间。A2UI 展示并校验 surface / schema，授权仍由 runtime 一次性消费。Intake 规则与 20 题抽到 `fixtures/intake/`，由 Rust `run_eval_suite` 重跑。
- 0.2.0：LLM reviewer 接口与 fail-closed。默认关闭，关闭时不调用。只处理原本为 `ask` 的动作，不能把 hard floor 或显式 deny 改成 allow。超时、限流、坏输出或 `unsure` 时，attended 回人工 `ask`，unattended `deny`。同一 session 连续 3 次 reviewer `deny` 后熔断。P0 不提供完整 reviewer 产品路径。
- 0.2.0：README 与 [docs/治理运行时架构.md](docs/治理运行时架构.md) 同步 HostExec、Sandbox、RuntimeProfile、Environment、Policy v2、journal、audit、guardrails 与 A2UI/eval 下沉后的叙述。
- 冻结治理运行时设计，见 [docs/治理运行时设计.md](docs/治理运行时设计.md)。本文只定契约，不改 0.1.x 行为。
- `StateGraph::add_subgraph` 可以把已编译图嵌进父图。子图使用父图 checkpointer，命名空间为 `{parent_ns}|{node}:{task_id}`。子图 interrupt 上浮到父图，恢复时重入子图。
- `Command { resume, goto }` 的 goto 目标与被恢复节点在同一超步执行。
- `interrupt_before` 暂停时只把节点放在 `next`，不再返回合成 `__interrupt__` 载荷。继续执行用空输入 `invoke`。
- 预置 `AgentTool` 和 `invoke_once`：把子 `ChatLoop` 做成 Tool，或在节点里调用子图并在 interrupt 时失败。
- 新增多 Agent 示例：同图节点、Agent 作为 Tool、节点内 invoke、子图 Worker。
- 新增 `nano-openai` crate（门面 `nano_agent::openai`）：OpenAI 兼容 chat / embeddings / models 客户端。
- 新增 `nano-a2ui` crate（门面 `nano_agent::a2ui`）：A2UI v1.0 线协议类型、basic catalog 与能力协商、Surface 构建器、注册表（重放去重与中断配对）、流与 interrupt 桥接、模型目录提示注入与输出校验、v1.0 函数调用分发与待响应关联。
- 流模式新增 `StreamMode::A2ui` 与 `StreamPart::A2ui`；`StreamModes` 位图扩为 `u16`。

## 0.1.0 - 2026-12-18

第一个可发布版本。

- 超步执行、状态图 DSL、条件边、并行和 `Send`。
- 内存、SQLite、Postgres 检查点，以及跨线程 store 和节点缓存。
- 流式输出、节点内 `interrupt`、`Resume::Single` / `Resume::ById`、`interrupt_before` / `interrupt_after`。
- 恢复按任务保存：节点名、task id、`send_arg`。多个任务同时中断时，`Resume::Single` 报歧义。
- `StateGraph::add_async_node` 和 `NodeSpec::from_async_fn` 可以注册异步节点。同步 `add_node` 不变。
- 预置对话组件：消息、工具节点、模型循环、审批辅助函数。
