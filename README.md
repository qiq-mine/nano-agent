# nano-agent

用 Rust 重写的图编排引擎：有状态、可暂停、可恢复，按超步推进执行。

最低支持的 Rust 版本（MSRV）是 **1.88**。代码使用了 1.88 才稳定的 let-chain（`if let ... &&`），不把这些写法改回嵌套 `if`。

当前处于仓库骨架阶段（workspace + 占位 crate），实现计划见 [docs/rust-图编排重构计划.md](docs/rust-图编排重构计划.md)。

## 本地开发

```bash
cargo build --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
cargo run -p nano-agent --example skeleton
```

## Workspace 布局

- `crates/nano-agent-types`：错误与公共类型
- `crates/nano-agent-channels`：通道 trait 与内置实现
- `crates/nano-agent-checkpoint`：检查点 trait、内存实现与序列化约定
- `crates/nano-agent-engine`：超步执行引擎
- `crates/nano-agent-graph`：状态图 DSL 与编译
- `crates/nano-agent-stream`：流式输出模式与片段
- `crates/nano-agent-store`：跨会话存储
- `crates/nano-agent-cache`：节点结果缓存
- `crates/nano-agent`：对外门面 crate
