# OpenAI 兼容 LLM 客户端设计文档（`nano-agent-openai`）

日期：2026-12-20  
状态：待审批  
目标仓库：`nano-agent`

---

## 1. 意图与背景

`nano-agent` 已经具备完整的图编排引擎、检查点、流式输出和预置对话循环（`ChatLoop`），但缺乏可直接接入真实 OpenAI 兼容模型的 Rust HTTP/SSE 客户端。开发者目前要像 [approval_agent/main.rs](../../../crates/nano-agent/examples/approval_agent/main.rs) 一样在业务代码里手写 `reqwest` 拼装，且无法在 `ChatLoop` 里开箱使用工具参数 schema 和逐 token 推流。

本设计在 `nano-agent` 中新增一个轻量的纯 OpenAI 兼容客户端 crate **`nano-agent-openai`**（通过门面 `nano_agent::openai` 重导出），覆盖 `/chat/completions`（非流式 + SSE 流式 + tool calling）、`/embeddings`（自动分批）与 `/models`（列表 + 连通性探测），并把 `nano-workos` / `nano-harness` 在真实第三方兼容网关上踩过的坑一次性内置为默认行为。

---

## 2. 目标、非目标与反目标

### 目标
1. **覆盖三个 OpenAI 兼容核心端点**：
   - `POST /chat/completions`：非流式与 SSE 逐 token 流式、tool calling 增量拼接、`reasoning_content` 往返透传、流式末包 `usage` 去重。
   - `POST /embeddings`：自动按 `batch_size` 分批请求、按 `index` 保序合并向量、汇总 `usage`。
   - `GET /models`：宽松解析多种兼容返回格式（OpenAI `data`、Gemini `models`、纯字符串数组）与连通性探测 `probe()`（返回耗时与脱敏错误）。
2. **与 `nano-agent-prebuilt` 无缝集成**：向后兼容地补齐 `Message::Assistant` 的 `reasoning_content`、`Tool::parameters()` JSON Schema 和 `ChatModel::invoke_with_context()`，使 `ChatLoop::new(OpenAiChatModel::new(...), tools)` 开箱支持工具参数传递与 `StreamMode::Messages` 推流。
3. **内置生产级 HTTP 防护**：参照 `nano-workos/server/internal/providers/httpguard.go` 和 `nano-harness/llm/http_timeout.py`，默认带 SSRF 防护、重定向限制、超时控制和响应体大小上限。
4. **零新增外部 crate**：复用 `Cargo.lock` 中已有的 `reqwest 0.12`（`json` + `rustls-tls`）与 `tokio`（仅在 `nano-agent-openai` 中启用 `tokio` 的 `net` 特性用于 `lookup_host` 及本地测试 `TcpListener`，其底层 `mio`/`socket2` 已在 `Cargo.lock` 内；新增 workspace 成员后需执行一次 `cargo generate-lockfile` / `cargo build` 更新 `Cargo.lock` 内的成员关系，之后 `--locked` 构建保持干净）。遵守 workspace `unsafe_code = "forbid"` 与 `warnings = "deny"`。

### 非目标
- 不支持 Anthropic 原生协议、Bedrock、OpenAI Responses API（`/responses`）或多厂商统一路由。
- 不内置客户端级重试循环（由上层图节点 `RetryPolicy` 或调用方控制；错误类型提供 `is_retryable()` 判定辅助）。
- 不负责数据库凭证加密存储、多租户 provider 管理或动态路由表。
- 不改动 `ToolNode` 的工具执行逻辑或事件流行为。

### 反目标（出现即视为失败）
- 破坏 `nano-agent-prebuilt` 现有公共 API、JSON 序列化兼容性，或把 `reqwest` 泄漏进 `nano-agent-prebuilt` 依赖树。
- 在 `Debug` 输出或错误日志中泄漏 `api_key`。
- 对第三方兼容网关的轻微非标字段（如缺失可选字段、`null`、扩展 `reasoning_content`、每包重复带累计 `usage`）反序列化崩溃或把 token 计数翻倍。
- 使用 `unsafe` 代码，或允许 SSRF 绕过（包括 DNS 重绑定或重定向到 `169.254.169.254`）。

---

## 3. 方案对比与选型

| 方案 | 说明 | 权衡 | 结论 |
| --- | --- | --- | --- |
| **方案 A（已选）** | 新建独立 crate `nano-agent-openai`（`reqwest` + 内置 SSE 解析）+ 向后兼容微调 `nano-agent-prebuilt` | 保持 `prebuilt` 零 HTTP 依赖；`ChatLoop` 开箱支持流式与工具 schema；宽松 JSON 解析兼容第三方网关；零新增外部 crate | **采纳** |
| **方案 B** | 只建 `nano-agent-openai`，不改 `nano-agent-prebuilt` | 改动面更小，但 `ChatLoop` 无法传工具参数 schema，也无法自动推流到 `StreamMode::Messages`，每次都要手写异步节点 | 放弃 |
| **方案 C** | 封装社区 `async-openai` crate | 省去请求结构体手写，但强类型 OpenAPI 反序列化在第三方兼容网关（缺字段、`null`、`reasoning_content`、重复 `usage`）上极易报错，且引入大量生成代码和依赖 | 放弃 |

---

## 4. 详细设计

### 4.1 Workspace 布局与依赖方向

遵循既有单向依赖规则（`docs/rust-图编排重构计划.md`）：

```text
nano-agent-types
  ← nano-agent-stream
  ← nano-agent-engine
  ← nano-agent-graph
  ← nano-agent-prebuilt          (零 HTTP 依赖)
  ← nano-agent-openai            (新增；依赖 prebuilt / stream / types / reqwest / tokio / serde / serde_json / thiserror / async-trait)
  ← nano-agent                   (门面重导出 pub use nano_agent_openai as openai)
```

- 将 `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }` 提升到根 `Cargo.toml` 的 `[workspace.dependencies]`，由 `nano-agent-openai` 依赖、`nano-agent` 的 dev-dependencies 复用。
- `nano-agent-prebuilt` 额外依赖 `nano-agent-stream`（`stream` 已处于 `engine` 下游，不引入循环依赖），用于 `ModelContext` 中的 `&StreamWriter`。

---

### 4.2 `nano-agent-prebuilt` 向后兼容扩展

1. **`Message::Assistant`（[message.rs](../../../crates/nano-agent-prebuilt/src/message.rs)）**
   - 增加可选字段：
     ```rust
     Assistant {
         content: String,
         #[serde(default, skip_serializing_if = "Vec::is_empty")]
         tool_calls: Vec<ToolCall>,
         #[serde(default, skip_serializing_if = "Option::is_none")]
         reasoning_content: Option<String>,
     }
     ```
   - 保留 `Message::assistant(...)` 与 `Message::assistant_with_tool_calls(...)` 签名不变（`reasoning_content: None`），新增：
     - `Message::with_reasoning_content(self, reasoning: impl Into<String>) -> Self`（对 `Assistant` 写入，其余变体原样返回）
     - `Message::reasoning_content(&self) -> Option<&str>`
   - JSON 兼容性：`reasoning_content` 为 `None` 时跳过序列化；反序列化旧快照时缺省为 `None`。
   - 同步更新仓库内唯一显式解构 `Message::Assistant` 的示例位置（[approval_agent/main.rs](../../../crates/nano-agent/examples/approval_agent/main.rs#L53)）。

2. **`Tool` 与 `ToolRegistry`（[tool.rs](../../../crates/nano-agent-prebuilt/src/tool.rs)）**
   - 在 `Tool` trait 上增加带默认实现的方法：
     ```rust
     fn parameters(&self) -> Value {
         json!({ "type": "object", "properties": {} })
     }
     ```
   - 为 `FnTool` 增加 `with_parameters(mut self, parameters: Value) -> Self`（默认返回空 object schema）。
   - 新增结构体 `ToolDefinition { pub name: String, pub description: String, pub parameters: Value }`（`Clone, Debug, PartialEq, Serialize, Deserialize`）。
   - `ToolRegistry` 保留 `definitions(&self) -> Vec<Value>`（在返回的 JSON 中补充 `"parameters": tool.parameters()`），并新增 `tool_definitions(&self) -> Vec<ToolDefinition>`。

3. **`ChatModel`、`ModelNode` 与 `ChatLoop`（[model.rs](../../../crates/nano-agent-prebuilt/src/model.rs), [chat.rs](../../../crates/nano-agent-prebuilt/src/chat.rs)）**
   - 新增 `ModelContext<'a>`：
     ```rust
     pub struct ModelContext<'a> {
         pub node: &'a NodeId,
         pub tools: &'a [ToolDefinition],
         pub writer: &'a StreamWriter,
     }
     ```
   - 在 `ChatModel` trait 上保留 `async fn invoke(&self, messages: &[Message]) -> Result<Message>;`，新增带默认回退的方法：
     ```rust
     async fn invoke_with_context(
         &self,
         messages: &[Message],
         ctx: &ModelContext<'_>,
     ) -> Result<Message> {
         let _ = ctx;
         self.invoke(messages).await
     }
     ```
   - `ModelNode` 新增可选工具表 `tools: Option<Arc<ToolRegistry>>` 及 `with_tools(mut self, registry: Arc<ToolRegistry>) -> Self`。执行 `NodeFn::call` 时构建 `ModelContext`（传入 `ctx.node()`、注册表导出的 `ToolDefinition` 切片、`ctx.writer()`）并调用 `invoke_with_context`。
   - `ChatLoop::compile` 将同一份 `Arc<ToolRegistry>` 同时注入 `ModelNode` 和 `ToolNode`，因此调用方只需 `ChatLoop::new(model, tools).compile(...)` 即可自动完成工具 schema 下发与流式转发。

4. **`nano-agent-a2ui::A2uiModel` 兼容适配（设计决策）**
   - `nano-agent-a2ui` 已依赖 `nano-agent-stream`，在 `A2uiModel<M>` 的 `ChatModel` 实现中重写 `invoke_with_context`：注入 catalog system prompt 后，将 `ctx.node` 与 `ctx.tools` 透传给 `self.inner.invoke_with_context`，但把 `writer` 替换为 `&StreamWriter::noop()`。
   - **理由**：既不丢失 `ChatLoop` 里的工具参数 schema，又严格遵守 `A2uiModel` 的契约（模型原始输出在 `parse_agent_messages` 校验前不可信，不应绕过校验直接推流到前端）。

---

### 4.3 `nano-agent-openai` 模块设计

Crate 目录：`crates/nano-agent-openai/`，对外模块：

#### 1. `error.rs` — 错误模型
`OpenAiError`（`thiserror::Error`）：
- `InvalidConfig(String)`：空 `base_url`、无效 URL、缺少 `model`、非法 header 等。
- `ForbiddenAddress(String)`：SSRF 或重定向策略拦截（含禁用 IP、协议降级、重定向超限）。
- `Http { status: u16, message: String, body: Option<Value> }`：上游返回非 2xx；提供 `is_auth_error()`（401/403）和 `is_retryable()`（408/409/429/5xx）。
- `Transport(String)`：连接/超时/TLS/读流错误。
- `Decode(String)`：JSON 或 SSE 解析失败。
- `EmptyResponse(String)`：返回体无有效 choice / embedding。

实现 `From<OpenAiError> for GraphError`（配置类映射到 `GraphError::InvalidPolicy`，解码映射到 `GraphError::Serialization`，其余映射到 `GraphError::Internal`），使 `ChatModel` 实现可直接 `?` 转换。

#### 2. `http.rs` — 防护型 HTTP 客户端
对标 `nano-workos/server/internal/providers/httpguard.go` 与 `nano-harness/llm/http_timeout.py`：
- **IP 校验规则 `validate_ip(ip: IpAddr)`**：
  - **允许**：公网 IP、loopback（`127.0.0.1`、`::1`）、私有内网（RFC1918 / `fc00::/7`），保证本地 Ollama / vLLM / 局域网网关可用。
  - **拒绝**：IPv4 link-local（`169.254.0.0/16`）、unspecified（`0.0.0.0`）、multicast（`224.0.0.0/4`）、broadcast（`255.255.255.255`）；IPv6 link-local（`fe80::/10`）、unspecified（`::`）、multicast（`ff00::/8`）；以及 IPv4-mapped IPv6（`::ffff:x.x.x.x`）按对应 IPv4 规则校验。
- **双层拦截**：
  1. 请求构造前的 `validate_url(&url)`：仅允许 `http` / `https`，若 host 为字面量 IP 立即调用 `validate_ip`（因为 `reqwest` 对字面量 IP 不会走 DNS resolver）。
  2. 自定义 `reqwest::dns::Resolve`（`GuardedResolver`）：内部调用 `tokio::net::lookup_host((name.as_str(), 0))`，对解析出的所有 `SocketAddr` 逐一执行 `validate_ip`，任意非法地址直接报错，防止 DNS Rebinding。
- **重定向策略**：`redirect::Policy::custom`——最多 3 跳、仅允许 `http`/`https`、禁止 `https -> http` 降级、对跳转目标的字面量 IP 同样执行 `validate_ip`（域名跳转时由 `GuardedResolver` 再次校验）。
- **代理与 SSRF 边界（设计决策）**：
  - 默认对 `reqwest::ClientBuilder` 调用 `.no_proxy()`，防止环境变量 `HTTP_PROXY`/`HTTPS_PROXY` 静默把 DNS 解析交给代理从而绕过 `GuardedResolver`（同时也避免本机测试因环境变量代理拦截 `127.0.0.1` 失败）。
  - 提供显式逃生口 `OpenAiConfig::with_proxy(url)`（及 `use_env_proxy(bool)`），在文档中明确说明启用代理后目标域名解析由代理端承担，满足企业内网必须经由代理出网的场景。
- **响应体上限读取**：`read_bounded_body(resp, max_bytes)` 按 `chunk()` 累加并在超过上限时中止（错误体 1 MiB、`/models` 与非流式 chat 4 MiB、`/embeddings` 32 MiB）。

#### 3. `config.rs` — `OpenAiConfig`
- 字段与默认值（超时语义已对齐 `nano-harness` / `nano-workos`，为设计决策）：
  - `base_url: String`（必填，去首尾空白与末尾 `/`）
  - `api_key: Option<String>`（可选，本地模型可为空；`Debug` 输出脱敏为 `"[REDACTED]"`）
  - `model: Option<String>`（`OpenAiChatModel` 必填；仅用 `OpenAiClient::list_models` / `probe` 时可留空）
  - `connect_timeout: Duration`（默认 `5s`）
  - `read_timeout: Duration`（默认 `600s`，映射到 `reqwest::ClientBuilder::read_timeout`——即单次读 chunk 的空闲超时，对齐 `httpx.Timeout(timeout=600, connect=5)`，避免长推理流式输出在中途被总墙钟截断，同时仍能中止挂死连接）
  - `probe_timeout: Duration`（默认 `15s`，对齐 `nano-workos/providers/service.go`，作为单次请求超时用于 `probe()` 与 `list_models()`，防止探测黑洞端点卡死 10 分钟）
  - `embeddings_timeout: Duration`（默认 `30s`，对齐 `nano-workos/knowledge/embedder.go`，作为单批请求超时用于 `embeddings()`）
  - `proxy: ProxyConfig`（默认 `ProxyConfig::None` 即 `.no_proxy()`；可选 `ProxyConfig::Env` 或 `ProxyConfig::Url(String)`）
  - `headers: BTreeMap<String, String>`（可选额外默认请求头）
  - `temperature: Option<f32>`
  - `max_tokens: Option<u32>`
  - `stream_usage: bool`（默认 `true`，流式请求附带 `stream_options: {"include_usage": true}`）
  - `extra_body: Option<serde_json::Map<String, Value>>`（透传厂商自定义顶层字段）
- URL 拼接辅助：
  - `chat_completions_url()`：若 `base_url` 已以 `/chat/completions` 结尾则原样使用，否则追加 `/chat/completions`。
  - `embeddings_url()`：已以 `/embeddings` 结尾则原样使用，否则追加 `/embeddings`。
  - `models_url()`：已以 `/models` 结尾则原样使用，否则追加 `/models`。

#### 4. `sse.rs` — 零依赖 SSE 解析器
- `SseParser` 内部维护 `Vec<u8>` 字节缓冲和当前事件的 `data_lines: Vec<String>`：
  - `push(&mut self, bytes: &[u8]) -> Vec<SseEvent>`：按 `\n` 切行（兼容 `\r\n`），在行边界才做 UTF-8 解码（`String::from_utf8_lossy`），避免多字节中文被 TCP 分包截断产生乱码。
  - 忽略以 `:` 开头的注释行和空事件；连续 `data:` 行（去掉紧跟冒号后的至多一个前导空格）用 `\n` 拼接；遇到空行派发事件。
  - `finish(&mut self) -> Vec<SseEvent>`：在流 EOF 时冲刷残留缓冲。
  - 将 `data == "[DONE]"` 显式识别为 `SseEvent::Done`，其余为 `SseEvent::Data(String)`。

#### 5. `chat.rs` — `/chat/completions` 与 `OpenAiChatModel`
- **客户端公开接口（设计决策：回调式流 + 显式 `ChatRequest`）**：
  - `ChatRequest`：与 `EmbeddingsRequest` 对称，包含 `model: String`、`messages: Vec<Message>` 及可选按请求覆盖项 `tools: Vec<ToolDefinition>`、`temperature: Option<f32>`、`max_tokens: Option<u32>`、`stream_usage: Option<bool>`、`extra_body: Option<serde_json::Map<String, Value>>`（未设置的可选项回退到 `OpenAiConfig` 默认值），提供便捷构造 `ChatRequest::new(model, messages)` 与链式 builder 方法。
  - `pub async fn chat_completion(&self, req: &ChatRequest) -> Result<ChatResponse, OpenAiError>`
  - `pub async fn chat_completion_stream<F>(&self, req: &ChatRequest, on_delta: F) -> Result<ChatResponse, OpenAiError> where F: FnMut(ChatDelta)`
  - **为什么选回调式而非额外 spawn 通道**：直接驱动 `Response::chunk().await`，零后台任务和多余 channel 分配，与 `StreamWriter::send_message` 同步非阻塞写入天然契合，且调用方可通过 `tokio::select!` 丢弃 future 随时取消流。
- **请求体映射**：
  - `Message::System / User` -> `{"role": "system"|"user", "content": ...}`
  - `Message::Assistant` -> `{"role": "assistant", "content": ...}`；若 `tool_calls` 非空则附带 OpenAI `tool_calls` 数组（`arguments` 序列化为 JSON 字符串）；若 `reasoning_content` 为 `Some(text)` 则附带 `"reasoning_content": text`（保障 DeepSeek/Qwen 思考模式多轮不报 400）。
  - `Message::Tool` -> `{"role": "tool", "tool_call_id": ..., "content": ...}`（若 `content` 是 `Value::String` 直接取原串，避免双重 JSON 引号包裹；其他 JSON 类型用 `to_string()`）。
  - `tools` 非空时序列化为 `[{"type": "function", "function": {"name", "description", "parameters"}}]`。
  - 合并 `extra_body`（先写入 `extra_body`，再写入核心字段 `model`/`messages`/`stream`，或仅在核心字段之外合并——设计为：**先写入基础字段，再合并 `extra_body`，但不允许 `extra_body` 覆盖 `messages` 和 `stream`**，避免破坏客户端内部状态机）。
- **响应与流式累加**：
  - `TokenUsage { prompt_tokens: u64, completion_tokens: u64, total_tokens: u64, raw: Option<Value> }`
  - `ChatResponse { message: Message, usage: Option<TokenUsage>, finish_reason: Option<String>, id: Option<String>, model: Option<String> }`
  - `ChatDelta` 枚举：`Text(String)`、`Reasoning(String)`、`ToolCall { index: usize, id: Option<String>, name: Option<String>, arguments_delta: Option<String> }`、`FinishReason(String)`。
  - **非流式解析**：宽松读取 `choices[0].message`，`content` 兼容 `null`/string；`reasoning_content` 优先读 `message["reasoning_content"]`，不存在时回退读 `message["reasoning"]`；`tool_calls[].function.arguments` 尝试 `serde_json::from_str`，非法 JSON 时保留为 `Value::String` 不崩溃。
  - **流式解析（`StreamAccumulator`）**：
    - 逐包累加 `content`、`reasoning_content`（同样支持 `reasoning` 回退）、按 `index`（`BTreeMap<usize, PartialToolCall>`）拼接 `id` / `name` / `arguments` 字符串碎片；流结束时按 `index` 顺序构造 `Vec<ToolCall>`。
    - **末包 `usage` 去重**：只要某 chunk 携带非空 `usage` 对象，就**覆盖** `last_usage`（绝不累加），避免兼容网关每包重复发累计 `usage` 造成 token 翻倍。
    - 流中途收到 `error` JSON 负载时返回 `OpenAiError::Http` / `Decode`；收到 `[DONE]` 或正常 EOF 后返回完整 `ChatResponse`。
- **`OpenAiChatModel`（实现 `nano_agent_prebuilt::ChatModel`）**：
  - 持有 `OpenAiClient`、模型名与可选每实例默认参数（`temperature`、`max_tokens`、`stream_usage`、`extra_body`、`force_stream: Option<bool>`）。
  - `invoke(&self, messages)`：走非流式 `chat_completion`。
  - `invoke_with_context(&self, messages, ctx)`：
    - 将 `ctx.tools` 自动转为请求 `tools`。
    - 当 `force_stream == Some(true)` 或（`force_stream.is_none()` 且 `ctx.writer.enabled(StreamMode::Messages)`）时，走流式 `chat_completion_stream`，每收到 delta 即通过 `ctx.writer.send_message(chunk, metadata)` 推送：
      - 文本 chunk：`{"role": "assistant", "delta": "..."}`
      - 思考 chunk：`{"role": "assistant", "reasoning_delta": "..."}`
      - 工具调用 chunk：`{"role": "assistant", "tool_call_delta": {"index", "id", "name", "arguments_delta"}}`
      - 流结束时若存在 `usage`，补发一条带 `usage` 的收尾消息事件：`{"role": "assistant", "finish_reason": ..., "usage": ...}`
      - `metadata` 统一携带 `{"node": ctx.node().as_str(), "model": model_name}`。
    - 否则走非流式 `chat_completion`，保持零 SSE 开销。

#### 6. `embeddings.rs` — `/embeddings`
- `EmbeddingsRequest { model: String, input: Vec<String>, dimensions: Option<u32>, encoding_format: Option<String>, batch_size: usize }`（默认 `batch_size = 32`，`batch_size == 0` 报 `InvalidConfig`）。
- `EmbeddingsResponse { embeddings: Vec<Vec<f32>>, usage: Option<TokenUsage>, model: Option<String> }`
- `OpenAiClient::embeddings(&self, req: &EmbeddingsRequest) -> Result<EmbeddingsResponse, OpenAiError>`：
  - 输入为空时直接返回空向量列表，不发 HTTP 请求。
  - 按 `batch_size` 切片循环请求 `POST {embeddings_url}`，按返回条目 `index` 放回对应槽位（校验 `index` 越界与缺失），并跨批累加 `usage`（每批独立请求，累加是正确的）。

#### 7. `models.rs` — `/models` 与连通性探测
- `ModelInfo { pub id: String, pub owned_by: Option<String>, pub created: Option<u64>, pub raw: Value }`
- `ProbeResult { pub ok: bool, pub latency_ms: u64, pub status: Option<u16>, pub error: Option<String> }`
- `OpenAiClient::list_models(&self) -> Result<Vec<ModelInfo>, OpenAiError>`：
  - `GET {models_url}`，4 MiB 响应体上限。
  - 宽松解析器按序识别：
    1. OpenAI 标准：`{"data": [{"id": "...", "owned_by": ..., "created": ...}]}`
    2. Gemini 风格：`{"models": [{"name": "models/..."}]}`（自动剥离 `models/` 前缀）
    3. 纯字符串数组：`["model-a", "model-b"]`
  - 去除空白并按出现顺序去重。
- `OpenAiClient::probe(&self) -> ProbeResult`：
  - 计时请求 `GET {models_url}`，返回 `ok` / `latency_ms` / `status` / 友好错误信息（401/403 明确提示鉴权失败，不泄漏完整密钥）。

---

## 5. 测试与验收策略

所有网络测试均使用本地 `tokio::net::TcpListener` 搭起的确定性 mock HTTP server（零外部依赖、可离线跑通）：

1. **单元测试**：
   - `sse.rs`：中文多字节跨 chunk 拆分、CRLF/LF 混用、注释行、多行 `data:`、`[DONE]`、无尾换行 EOF。
   - `http.rs`：`validate_ip` 覆盖 loopback（放行）、RFC1918（放行）、`169.254.169.254`（拦截）、`::ffff:169.254.169.254`（拦截）、`fe80::1`（拦截）、`0.0.0.0`（拦截）、多播（拦截）；`validate_url` 拦截 `file://` 和字面量禁用 IP。
   - `config.rs`：URL 规范化、`Debug` 输出不泄漏 `api_key`。
2. **Mock HTTP 集成测试（`crates/nano-agent-openai/tests/`）**：
   - `/chat/completions` 非流式：普通文本、tool calls、`reasoning_content` 往返透传、非法 tool arguments JSON 降级为字符串、401/500 错误体处理。
   - `/chat/completions` SSE 流式：逐 chunk 文本 + `reasoning_content` + 拆碎的多段 `tool_calls` 拼接 + 每包重复带累计 `usage` 的去重校验 + `stream_options` 开关校验。
   - `ChatLoop` 端到端集成：`OpenAiChatModel` + 带 `parameters` schema 的 `FnTool` + `compiled.stream(..., [StreamMode::Messages, StreamMode::Updates])`，验证请求体带了工具 schema、流里收到了逐 token delta、`ToolNode` 执行完回传给模型并输出最终答复。
   - `/embeddings`：多于 32 条自动分批、乱序 `index` 保序归位、空输入短路、`usage` 汇总。
   - `/models` 与 `probe`：三种响应形态解析与去重、401/500/超时探测结果。
   - 重定向与 SSRF 防护：mock server 返回 302 跳到 `http://169.254.169.254`、超过 3 跳、HTTPS 降级拦截。
3. **回归验证**：
   - 全 workspace `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`、`cargo doc --workspace --no-deps`。

---

## 6. 留给实现阶段的细节

- 内部 mock HTTP server 辅助函数写法（轻量 `tokio::net::TcpListener` 即可，不引入新 dev-dependency）。
- 是否同步添加一个简洁示例（如 `crates/nano-agent/examples/openai_chat.rs`）展示 `ChatLoop + OpenAiChatModel + streaming`。
- 示例 `approval_agent` 仅做最小适配（`Message::Assistant { .. }` 兼容），或视需要改为复用 `nano_agent::openai`（默认保持最小改动，不破坏现有示例行为）。

---

## 7. 环境前提说明

当前开发机上尚未安装 `rustc` / `cargo` / `rustup`（`PATH` 及常见目录均未检测到）。审批通过后进入实现与测试阶段前，需要先确认是在本机安装 Rust stable（MSRV 1.88+）以运行完整构建和测试，还是仅编写代码由其他环境构建。
