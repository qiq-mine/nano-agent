---
name: nano-agent-builder
description: Guided checklist for building governed nano-agent applications.
version: 1.0.0
source: repo:skills/nano-agent-builder
content_hash: aed3052fbd67bd43da8d987875fe16bfd3c12fb138af168d3c5bafb01b6fb9e8
permissions:
  tools: [read_file]
  paths: ["docs/", "examples/", "sdk/"]
  network_hosts: []
---
# nano-agent-builder

这份 skill 指导如何在现有 `nano-agent` 仓库之上构建一个可运行的受治理应用。
它只描述构建步骤与验证清单，不授予任何 hard-floor 写入、进程执行或网络权限。

## 适用场景

当用户要求新增或接入以下能力时使用：

- 从零创建或扩展一个 `nano-agent` 应用、示例或测试。
- 配置 `PolicyEngine`、人工审批、grant 与 hard floor。
- 接入 provider（Anthropic / Gemini / local / OpenAI-compatible）与凭据 resolver。
- 通过 `nano-mcp` 接入 stdio 或 HTTP MCP server。
- 配置持久化子 Agent、预算与 creation grant。
- 通过 `SkillEvaluator` / `SkillInstaller` / `SkillsMiddleware` 治理 skill。
- 暴露 `nano-service::http` HTTP/SSE API，或使用 `sdk/typescript` 客户端。

## 构建步骤

1. 阅读契约与现状
   - `docs/治理运行时设计.md`：P0 冻结契约与错误码。
   - `docs/治理扩展设计.md` §4：P2 的 Service、HTTP/SSE、Builder 与示例契约。
   - `docs/Builder指南.md`：从 0 到可运行应用的步骤。
   - `docs/兼容性矩阵.md`：MSRV、provider/MCP/沙箱/存储/SDK 版本边界。
   - `docs/故障排查.md`：错误码与恢复路径。

2. 选择模型与凭据
   - 应用只声明 provider、model、pin 与 `CredentialRef`，不把明文密钥写进配置。
   - 使用 `nano_agent::provider::LocalChatModel`（in-process 或本地 HTTP）做确定性示例和测试。
   - 使用 `CredentialResolver`（env / file / keychain / secret-manager / memory）在调用前解析凭据。
   - 任何日志、trace、audit、错误消息和 HTTP 响应都不得出现凭据原文。

3. 配置治理边界
   - 用 `PolicyEngine` 明确 allow / ask / deny；不要让未声明 effect 的工具默认执行。
   - 对需要人工确认的动作配置 `PolicyRuleDecision::Ask`，并通过 `Session::pending` / `respond` 或 HTTP `/pending` / `/respond` 处理。
   - 记住 hard floor 不可被 grant、allowlist、reviewer 或 bypass 绕过。
   - 设置 `Principal` 与 `workspace_roots`，并把执行环境（HostExec / Sandbox / Environment）如实区分。

4. 接入 MCP 与子 Agent
   - MCP：`McpServerConfig` + `McpClient::discover()`，按最小权限配置 `allowlist`、HTTP `network_allowlist` 与 descriptor override。
   - 用 `McpMiddleware` 把发现的工具接入统一 Policy v2、journal、audit 与 trace。
   - 子 Agent：`SubAgentSpec` 限制工具目录与预算，父 session 通过 `grant_subagent_creation` 签发 creation grant。
   - 已 started/unknown 的子 Agent 工具不得自动重放，必须走 reconcile 路径。

5. 治理 Skill
   - `SKILL.md` frontmatter 必须包含 name / version / source / content_hash / permissions。
   - `content_hash` 是 frontmatter 之后 body `.trim()` 的 SHA-256。
   - 用 `SkillEvaluator` 检查 manifest、hash、权限、hard-floor 与路径/网络/工具范围。
   - 通过 `SkillInstaller` 申请安装/更新，显式批准后才落盘并登记到 `SkillRegistry`。
   - 运行时用 `SkillsMiddleware::governed` 只注入已验证且未篡改的 skill 元数据。

6. 暴露 Service 或嵌入调用
   - 同步嵌入可直接使用 `SessionManager::new(agent, store)` 与 `Session`。
   - 需要 API/worker 时使用 `nano-service`：`ServiceApi`、`ServiceWorker`、`MemoryServiceStore` / `PostgresServiceStore` 与 `EnvironmentManager`。
   - 需要 HTTP/SSE 时使用 `HttpApi::new(api, sessions)`；应用传入已验证 `Principal`，服务校验 ownership。
   - TypeScript 客户端使用 `sdk/typescript` 的 `NanoAgentClient`，不要自行假设错误格式：统一为 `{ code, message }`。

7. 验证与收尾
   - 运行 `cargo fmt --all -- --check`。
   - 运行 `cargo clippy --workspace --all-targets --locked -- -D warnings`。
   - 运行 `cargo test --workspace --locked -- --test-threads=8`。
   - 运行 `cargo build --workspace --examples --locked`、`cargo doc --workspace --locked --no-deps` 与 `cargo +1.88.0 check --workspace --locked`。
   - TypeScript SDK 变更运行 `cd sdk/typescript && npm ci && npm run typecheck && npm test`。
   - 检查 README、CHANGELOG 与相关架构文档链接；确保测试覆盖本次新增行为。

## 最小完整路径

参考 `crates/nano-agent/examples/full_app/main.rs` 与
`crates/nano-agent/tests/full_app.rs`：local provider + Policy ask/allow +
MCP HTTP mock + `task` 子 Agent + 已批准安装的 builder skill + HTTP service
session/pending/respond/trace/audit/eval/environment，全程不依赖外部网络。

## 检查清单

- [ ] 未新增明文凭据或泄露请求头/密钥。
- [ ] 新工具声明了 effects 与执行位置，且经过 Policy v2。
- [ ] 需要审批的动作会暂停、持久化 pending，并在批准或拒绝后正确继续。
- [ ] 子 Agent 有显式 creation grant 与预算上限。
- [ ] Skill 通过 `SkillEvaluator`，安装需要审批，运行时不注入未验证内容。
- [ ] Service HTTP 错误使用既有 `ErrorCode`，ownership 失败关闭。
- [ ] 文档与测试已同步。
