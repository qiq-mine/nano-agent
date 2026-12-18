# 图编排引擎 Rust 重构计划

> 状态：S0–S10 已合并。本文保留当时的模块划分，不再作为待办清单。  
> 当前能力、crate 表和基准数字见仓库根目录 README。  
> 对照的图编排库源码提交：`e9711e6a0177877dde3ba2dfa08dbba69f678a7e`（2026-12-15）  
> 写法约定：文档只按功能模块描述，不出现对照库的产品名。

已知还没做的能力记在 issue 里，不在这里继续扩范围：子图节点（#29）、`Command` goto 的超步划分（#30）、`interrupt_before` 的合成载荷（#31）。

## 1. 背景与目标

对照库是一套「有状态、可暂停、可恢复」的图编排运行时：先用 DSL 把节点和边拼成图，再编译成可反复调用的执行器。执行时按「超步」推进——每一步先准备本轮任务，并行跑节点，再把写出合并回状态，必要时把状态落盘。

本计划的目标是：按对照源码的模块边界，用 Rust 重写同一套能力，落在 nano-agent 里。优先复现行为与接口形状，不为了「更 Rust」先做大改。

**成功标准（整体）：**

- 能用类型化状态定义一张图，编译后同步 / 异步调用。
- 支持条件边、并行扇出、动态投递（类似 map）。
- 支持检查点：按会话线程暂停、恢复、查历史、改状态后继续。
- 支持流式输出多种模式。
- 支持节点内主动中断，以及用命令恢复 / 改道。

## 2. 对照范围说明

主要对照 **Python 核心包** 的目录与职责（内部阅读用路径，文档不展开品牌包名）：

| 功能块 | 源码大致位置 | 说明 |
|--------|--------------|------|
| 公共类型 | 核心包 `types` / `errors` / `constants` | 命令、投递、中断、重试策略、快照等 |
| 通道 | 核心包 `channels/` | 状态字段如何合并与落盘 |
| 状态图 DSL | 核心包 `graph/` | `add_node` / `add_edge` / `compile` |
| 超步执行引擎 | 核心包执行器目录 | 循环、任务准备、写出合并、重试 |
| 流式 | 核心包 `stream/` | 多种流片段与多路合并 |
| 函数式封装 | 核心包 `func/` | 入口与任务装饰风格 API |
| 托管值 | 核心包 `managed/` | 运行时只读派生量 |
| 检查点与序列化 | 独立检查点包 `checkpoint/` + `serde/` | 短时记忆与编解码 |
| 跨会话存储 | 检查点包 `store/` | 长时键值 / 检索 |
| 结果缓存 | 检查点包 `cache/` | 节点结果复用 |
| 预置组件 | 预置包 | 工具节点、对话式 agent 模板等 |
| 后端适配 | SQLite / Postgres 检查点子包 | 生产落盘 |

同仓库里的 JS 客户端主要是远端服务调用，**不改变**上述模块边界；本计划以 Python 核心为准。

## 3. 总体原则

1. **先行为后花样**：每个模块先做能测的最小实现，再补优化。
2. **类型前移**：对照库大量 `Any`；Rust 用泛型 + trait，必要时保留 `serde_json::Value` 逃生口，但核心路径要有明确类型。
3. **异步优先、同步可包**：执行引擎以 `async` 为骨架；需要同步 API 时用 runtime 包装，而不是两套逻辑。
4. **持久化与计算分离**：通道 / 引擎不绑定具体数据库；检查点、存储、缓存都是 trait。
5. **一个模块一个验收**：见下文各节「如何算做完」。
6. **crate 边界跟着依赖走**：后面模块可以依赖前面的，反向依赖禁止。

## 4. 建议的 Rust 工程布局

Cargo workspace 按下面的职责拆分。sqlite、postgres、prebuilt 三个 crate 已经在仓库里，不再是后期计划。

```text
nano-agent/
  crates/
    nano-agent-types/       # 错误、公共类型、策略结构体
    nano-agent-channels/    # 通道 trait 与内置实现
    nano-agent-checkpoint/  # 检查点 trait、内存实现、serde 约定
    nano-agent-engine/      # 超步循环、任务调度、读写
    nano-agent-graph/       # 状态图 DSL 与 compile
    nano-agent-stream/      # 流模式与片段类型
    nano-agent-store/       # 跨会话存储 trait + 内存实现
    nano-agent-cache/       # 节点缓存 trait + 内存实现
    nano-agent/             # 对外门面：re-export + 文档示例
  docs/
    rust-图编排重构计划.md   # 本文
```

已经落地的后端和预置 crate：

- `nano-agent-checkpoint-sqlite`
- `nano-agent-checkpoint-postgres`
- `nano-agent-prebuilt`（工具节点、模型循环、审批中断）

依赖方向（单向）：

```text
types ← channels ← checkpoint ← engine ← graph
                 ↖ stream
                 ↖ store / cache（由 engine / graph 在编译时注入）
```

## 5. 按模块的实施节奏

下面按推荐实现顺序写。每一节包含：对照源码在做什么、Rust 侧长什么样、依赖谁、怎么验收。

---

### 模块 A：核心类型与错误

**对照源码在做什么**

- 定义图内外都会用到的结构：动态投递（指定目标节点 + 自定义参数）、命令（改状态 / 跳转 / 恢复中断）、中断载荷、状态快照、重试 / 超时 / 缓存策略、流片段枚举等。
- 统一错误类型：空通道、无效图、中断、超时等。

**Rust 形态**

- crate：`nano-agent-types`
- 核心类型示例：
  - `Send { node: NodeId, arg: T }`
  - `Command { update, goto, resume, graph }`
  - `Interrupt { id, value }`
  - `RetryPolicy` / `TimeoutPolicy` / `CachePolicy`
  - `StateSnapshot`（配置、值、下一组任务、父检查点等）
  - `StreamMode` 与各类 `StreamPart`
- 错误：`thiserror` 枚举，可转换为对外稳定错误码。
- 节点名用 newtype：`NodeId(String)` 或 `&'static str` + owned 两种。

**依赖**：无（workspace 最底层）。

**如何算做完**

- 单元测试覆盖类型的序列化往返（至少 JSON）。
- 文档里有一张「类型 ↔ 对照源码概念」对照表（仍不写产品名）。

---

### 模块 B：通道（状态合并单元）

**对照源码在做什么**

通道是「状态里一个字段」的存储与合并规则。每个通道至少能：

- `get` / `update` / `checkpoint` / `from_checkpoint` / `is_available`
- 可选 `consume` / `finish`（屏障、一次性值）

常见实现：

| 通道 | 行为 |
|------|------|
| 最后值 | 本超步多次写入只保留最后一个；未写则不可读 |
| 二元聚合 | 用用户提供的 `(acc, delta) -> acc` 归约，常用于消息列表 |
| 主题 | 收集本步或累计多步的多条值 |
| 短暂值 | 只在本超步有效，步末清空 |
| 任意值 | 本超步有写就覆盖，不要求「只能写一次」 |
| 命名屏障 | 等到一组名字都到齐才可读 |
| 无跟踪值 | 参与计算但不进检查点 |
| 增量通道 | 检查点存增量，定期打快照（偏后期） |

状态图里每个字段会映射到一种通道；「注解里的 reducer」对应二元聚合。

**Rust 形态**

- crate：`nano-agent-channels`
- trait：

```rust
pub trait Channel: Send + Sync {
    type Value;
    type Update;
    type Checkpoint: Serialize + DeserializeOwned;

    fn get(&self) -> Result<&Self::Value, ChannelError>;
    fn is_available(&self) -> bool;
    fn update(&mut self, values: &[Self::Update]) -> Result<(), ChannelError>;
    fn checkpoint(&self) -> Self::Checkpoint;
    fn from_checkpoint(ckpt: Self::Checkpoint) -> Self;
    fn consume(&mut self) -> bool { false }
    fn finish(&mut self) -> bool { false }
}
```

- 先实现：`LastValue`、`BinaryOpAggregate`、`Topic`、`EphemeralValue`、`AnyValue`、`NamedBarrier`、`Untracked`。
- `Delta` 放到检查点稳定之后再做。

**依赖**：`nano-agent-types`。

**如何算做完**

- 每个内置通道有表驱动测试：写入序列 → 可读值 → checkpoint 往返后行为一致。
- 并发写入同一通道的规则写进文档（单线程更新 vs 引擎侧合并）。

---

### 模块 C：序列化与检查点

**对照源码在做什么**

- 检查点是一次超步边界上的状态快照，大致包含：版本、id、时间戳、各通道当前值、通道版本号、已见版本、待投递列表等。
- 元数据记录来源（输入 / 循环 / 手动更新 / 分叉）、步号、父检查点、run id。
- `BaseCheckpointSaver`：按 `thread_id`（及可选 `checkpoint_ns`）存取；支持列出历史、写入 pending writes、异步接口。
- 序列化协议：`dumps_typed` / `loads_typed` → `(type_tag, bytes)`，便于混用 JSON / msgpack / 加密包装。
- 内存实现先落地；SQLite / Postgres 是适配器。

**Rust 形态**

- crate：`nano-agent-checkpoint`
- 数据结构：`Checkpoint`、`CheckpointMetadata`、`CheckpointTuple`、`PendingWrite`、`ChannelVersions`。
- trait：

```rust
#[async_trait]
pub trait CheckpointSaver: Send + Sync {
    async fn get_tuple(&self, config: &RunnableConfig) -> Result<Option<CheckpointTuple>>;
    async fn list(&self, config: &RunnableConfig, opts: ListOpts) -> Result<Vec<CheckpointTuple>>;
    async fn put(&self, config: &RunnableConfig, checkpoint: Checkpoint, metadata: CheckpointMetadata, new_versions: ChannelVersions) -> Result<RunnableConfig>;
    async fn put_writes(&self, config: &RunnableConfig, writes: &[PendingWrite], task_id: &str) -> Result<()>;
}
```

- `Serializer` trait：`dumps_typed` / `loads_typed`；默认提供 JSON；可选 bincode / postcard（注意跨语言兼容时以 JSON 为交换格式）。
- 先做 `MemorySaver`。

**依赖**：`types`、`channels`（通道值如何塞进 `channel_values`）。

**如何算做完**

- 内存检查点：put → get → list 顺序正确；pending writes 可回放。
- 序列化：自定义类型注册 type tag；未知 tag 有明确错误。
- 固定一份「检查点 JSON 样例」作为兼容性金样（后续后端不得无故改字段语义）。

---

### 模块 D：分步并行执行引擎（超步）

**对照源码在做什么**

这是运行时心脏。编译后的图是一组「节点 + 通道 + 触发规则」。主循环大致是：

1. 从检查点恢复通道，或从输入写入入口通道。
2. **准备本超步任务**：看哪些节点的触发通道版本有更新；处理动态投递；处理中断前后。
3. **并行执行**就绪任务（线程池 / async 任务）；支持重试、超时、缓存命中跳过。
4. **合并写出**：节点返回的字典 / 命令 / 投递写入对应通道；更新版本号。
5. 按策略写检查点（同步 / 异步 / 仅退出时）。
6. 若命中「节点前 / 节点后中断」或节点内 `interrupt`，停住并返回中断信息。
7. 没有新任务则结束，组装输出。

还包含：子图命名空间、错误处理节点、debug 流、图可视化数据导出、`get_state` / `update_state` / 历史遍历。

**Rust 形态**

- crate：`nano-agent-engine`
- 核心类型：`NodeSpec`（读哪些通道、写哪些通道、可运行体、重试策略）、`Engine`（持有节点表与通道表）、`SuperstepLoop`。
- 可运行体：

```rust
#[async_trait]
pub trait NodeFn: Send + Sync {
    type State;
    type Output;
    async fn call(&self, ctx: &NodeContext, input: Self::State) -> Result<Self::Output, NodeError>;
}
```

- 调度：`prepare_next_tasks`、`apply_writes` 做成纯函数 + 明确输入输出，便于单测。
- 执行：`tokio` 任务组；可配置最大并发。
- 对外协议（trait）：`invoke`、`stream`、`get_state`、`update_state`、`get_state_history`。

**依赖**：`types`、`channels`、`checkpoint`；流式类型可先依赖 `types` 里的枚举，完整 mux 放到模块 F。

**如何算做完**

- 手写一张「三节点」图（不经过 DSL）：扇入、扇出、条件跳过；断言超步次数与最终通道值。
- 注入 `MemorySaver`：跑到一半中断 → 进程内重建 Engine → 从同一 `thread_id` 恢复继续，结果与不停顿一致。
- 失败重试：按 `RetryPolicy` 次数与间隔可测。

---

### 模块 E：状态图 DSL 与编译

**对照源码在做什么**

- 用户侧 API：`StateGraph::new(state_schema)`，`add_node`、`add_edge`、`add_conditional_edges`、`add_sequence`、入口 / 结束点、`validate`、`compile`。
- 状态 schema 决定通道：普通字段 → 最后值；带 reducer 注解 → 二元聚合；特殊消息列表等有约定。
- `compile` 产出可执行对象：挂上检查点 / 缓存 / 存储，配置 interrupt_before / interrupt_after，把节点与边翻译成引擎的读写订阅关系。

**Rust 形态**

- crate：`nano-agent-graph`
- `StateGraph<S>` builder；`S: GraphState`（派生宏或手工实现：字段 → 通道定义）。
- 建议提供 `#[derive(GraphState)]`（后期宏 crate），第一期可用手工 `impl GraphState for MyState`。
- `compile(CompileOptions) -> CompiledGraph<S>`，内部只生成 `Engine` 配置。
- 条件边：`Fn(&S) -> Next`，`Next` 为节点名、节点名列表、或 `Send` 列表。

**依赖**：`engine`、`channels`、`types`。

**如何算做完**

- 用 DSL 建图，行为与模块 D 手写引擎图一致。
- `validate` 能抓住：空图、不可达结束、边指向不存在节点、条件边未覆盖的默认问题（按我们选定的严格度）。
- 文档示例：线性图、条件分支、并行扇出再汇合。

---

### 模块 F：流式输出

**对照源码在做什么**

- 多种流模式：完整状态值、每次更新、消息、自定义、检查点、任务起止、debug、工具相关等。
- 运行中多路事件经 mux / 转换器变成对外 `StreamPart`。
- 同步迭代器与异步迭代器都有。

**Rust 形态**

- crate：`nano-agent-stream`
- `StreamMode` bitflags 或 `HashSet`。
- `StreamPart` 枚举；`StreamHandle` 基于 `tokio::sync::mpsc` 或 `futures::Stream`。
- Engine 的 `stream` 方法按模式过滤推送。

**依赖**：`types`；与 `engine` 集成。

**如何算做完**

- 订阅 `updates` + `values`，断言片段顺序与最终 `invoke` 结果一致。
- 自定义写入（节点里 `writer.send`）能出现在 `custom` 模式。

---

### 模块 G：中断、命令与人工介入

**对照源码在做什么**

- 节点内调用中断：抛出 / 返回中断载荷，引擎把图停在检查点，并把中断暴露给调用方。
- 恢复：再次 `invoke`/`stream` 时带上 `Command { resume: ... }`，或按中断 id 提供映射。
- `Command` 还可：批量改状态、`goto` 指定下一节点、向父图发命令、携带 `Send`。
- 编译期 `interrupt_before` / `interrupt_after`：不改节点代码也能在边界停下。

**Rust 形态**

- 放在 `types` + `engine` 行为扩展（不必单独 crate）。
- `interrupt(value) -> Result<Infallible, GraphInterrupt>` 或 `ctx.interrupt(value).await?`。
- 恢复路径与检查点强绑定：无 checkpointer 则拒绝「可恢复中断」。

**依赖**：模块 C、D、E 完成后再做完整路径；可在 D 阶段留 hook。

**如何算做完**

- 节点问一个问题 → 中断 → 外部给答案 → 恢复 → 最终状态含答案。
- `interrupt_before` 指定节点名，执行停在该节点前，`update_state` 后继续。

---

### 模块 H：跨会话存储与节点缓存

**对照源码在做什么**

- **Store**：按命名空间元组 + key 存长时数据；支持搜索、列命名空间、TTL；供节点跨 thread 读写。
- **Cache**：按命名空间 + 哈希键缓存节点输出，带 TTL；`CachePolicy` 决定是否命中。

**Rust 形态**

- crate：`nano-agent-store`、`nano-agent-cache`（或合并为 `nano-agent-memory` 再 export）。
- `Store` / `Cache` async trait；内存实现；后续 Redis 等另 crate。
- `compile` 时注入；`NodeContext` 暴露 `store`。

**依赖**：`types`、序列化；引擎在执行任务前后查缓存。

**如何算做完**

- Store：put/get/search/list_namespaces 单测。
- Cache：同一输入二次执行不进节点函数（用计数器断言）。

---

### 模块 I：函数式入口（可选增强）

**对照源码在做什么**

- 用装饰器把普通函数变成「入口」或「可检查点任务」，少写显式图，适合线性 / 轻微分支流程。

**Rust 形态**

- 可在 `nano-agent-graph` 提供 `entrypoint` 宏或 builder；第一期可用「单节点图」模拟，不阻塞主线。

**依赖**：E、G。

**如何算做完**

- 一个异步函数作为入口，内部 await 两个 task，检查点可在 task 边界恢复。

---

### 模块 J：预置组件与持久化后端（后期）

**预置组件（对照预置包）**

- 工具节点、对话循环模板、中断辅助等。
- 建议独立 crate，依赖稳定后的 graph API；**不要**在引擎未稳时写死。

**持久化后端**

- SQLite / Postgres 检查点适配：表结构、迁移、并发写入、与内存实现的一致性测试（对照库有 conformance 测试思路，可借鉴「同一测试套跑多种 saver」）。

**如何算做完**

- 同一 conformance 套件：`MemorySaver` / `SqliteSaver` / `PostgresSaver` 全绿。
- 预置工具节点：给定假模型与假工具，跑通一轮「模型 → 工具 → 模型」。

---

## 6. 阶段总表（推荐节奏）

| 阶段 | 状态 | 模块 | 交付物 |
|------|------|------|--------|
| S0 | 已完成 | 仓库 | workspace、CI、门面 crate |
| S1 | 已完成 | A 类型 | 类型与错误、JSON 往返 |
| S2 | 已完成 | B 通道 | 内置通道 + 测试 |
| S3 | 已完成 | C 检查点 | trait + MemorySaver + serde |
| S4 | 已完成 | D 引擎 | 超步循环、invoke、基础恢复 |
| S5 | 已完成 | E DSL | StateGraph → compile |
| S6 | 已完成 | F 流式 | stream API |
| S7 | 已完成 | G 中断与命令 | 人工介入闭环 |
| S8 | 已完成 | H 存储与缓存 | Store/Cache 内存实现 |
| S9 | 已完成 | I 函数式 | 入口与任务 |
| S10 | 已完成 | J 后端与预置 | SQLite/Postgres、prebuilt |

每阶段结束：合并前必须有「可运行示例 + 自动化测试」；示例放在 `examples/`。

## 7. 明确不做（本计划范围外）

- 对照库的托管云服务协议、CLI、可视化工作室。
- 与某一家模型厂商 SDK 绑死（模型调用应是用户节点代码的事）。
- 保证与对照库检查点字节级兼容（字段语义可对齐，不承诺可互换读取）。
- 第一期不做增量通道的完整快照链优化。
- 第一期不做分布式多机调度（单进程 async 即可）。

## 8. 风险与对策

| 风险 | 为什么难 | 对策 |
|------|----------|------|
| 动态类型 → 静态类型 | 对照库节点输入输出很活 | 图级泛型 `S`；节点输出用 `StateUpdate` / `Command`；必要时 `JsonValue` 仅出现在边界 |
| 异步运行时 | 节点可能同步或异步 | 统一 `async`；同步节点用 `spawn_blocking` 或即时 future |
| 检查点兼容 | 字段演进、加密、多后端 | 版本号 `v`；金样测试；serde 与存储分层 |
| 流式背压 | 节点快、消费者慢 | 有界 channel；文档说明丢弃 / 阻塞策略 |
| 超步语义细微差别 | 版本号、pending writes、子图命名空间 | 把 `prepare_next_tasks` / `apply_writes` 做成纯函数并对拍测试用例 |
| 宏与诊断 | derive 报错难读 | 第一期手工 impl；宏放到 DSL 稳定后 |
| 范围膨胀 | 预置 agent、多后端一拥而上 | 严格按阶段表；J 之前不合并预置 |

## 9. 验证策略（贯穿各阶段）

1. **单元测试**：通道、serde、纯调度函数。
2. **图级集成测试**：`examples/` 与 `tests/` 共用场景。
3. **恢复对拍**：同输入下「一次跑完」vs「中断多次恢复」最终状态一致。
4. **conformance**：多种 `CheckpointSaver` 共用一套测试。
5. **文档测试**：`rustdoc` 示例 `cargo test --doc`。

## 10. 第一步记录（S0 + S1，已完成）

下面是开工时的步骤，都已经做完：

1. 建好 workspace 与 crate，开 `deny(warnings)` 与基础 CI。
2. 落地 `nano-agent-types`：`NodeId`、`Send`、`Command`、`Interrupt`、`RetryPolicy`、错误枚举。
3. 类型对照表见 [类型对照表.md](类型对照表.md)。
4. 模型调用留在示例里，用环境变量读密钥，不进库的依赖。

---

## 附录 A：超步循环（概念伪代码）

```text
恢复或创建 channels
把 input 写入入口通道
loop {
  tasks = 准备本超步就绪任务(channels, 版本号, 待投递)
  if tasks 为空 { break }
  if 命中节点前中断 { 存检查点; return Interrupted }
  results = 并行执行(tasks)  // 重试 / 超时 / 缓存
  合并写出(results → channels)  // 含 Command / Send
  按 Durability 存检查点
  if 命中节点后中断或节点内中断 { return Interrupted }
}
return 从输出通道组装的 GraphOutput
```

## 附录 B：模块依赖一览

```text
A 类型
 └── B 通道
      └── C 检查点
           └── D 引擎 ←── F 流式
                └── E 状态图 DSL
                     ├── G 中断与命令（行为）
                     ├── H 存储 / 缓存（注入）
                     ├── I 函数式（可选）
                     └── J 预置与外部后端
```

## 附录 C：对照源码记录

- 对照提交：`e9711e6a0177877dde3ba2dfa08dbba69f678a7e`
- 对照日期：2026-12-15
- 阅读重点：核心包 channels / graph / 执行器循环与算法、检查点包 base + serde + memory、预置包仅作后期范围参考
