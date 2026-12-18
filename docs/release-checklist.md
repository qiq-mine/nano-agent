# 发布清单 0.1.0

还没有执行 `cargo publish`。下面的顺序是依赖顺序：后一个 crate 的 registry 依赖要等前一个已经在 crates.io 上。

1. `nano-agent-types`
2. `nano-agent-channels`
3. `nano-agent-checkpoint`（dev-dependency 用到 channels）
4. `nano-agent-stream`
5. `nano-agent-store`
6. `nano-agent-cache`
7. `nano-agent-checkpoint-sqlite`
8. `nano-agent-checkpoint-postgres`
9. `nano-agent-engine`
10. `nano-agent-graph`
11. `nano-agent-prebuilt`
12. `nano-agent`

每个 crate：

```bash
cargo publish -p <crate-name> --dry-run
```

确认 dry-run 通过并且版本号、许可证（MIT OR Apache-2.0）、README 都是要发出去的内容之后，再去掉 `--dry-run`，按上面的顺序真正发布。不要跳步。

`nano-agent` 的 readme 指向仓库根目录的 `README.md`。
