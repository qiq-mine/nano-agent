# 发布清单 0.1.0

还没有执行 `cargo publish`。下面的顺序是依赖顺序：后一个 crate 的 registry 依赖要等前一个已经在 crates.io 上。

`nano-agent` 这个名字在 crates.io 上已经被另一个无关的 crate 占用（0.1.0–0.1.2，2026-03 发布）。门面 crate 在改名之前不能发布。其余 `nano-agent-*` 名字目前没有被占用。改名会改变用户依赖的包名，所以先停在这里等确认。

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

本机 Cargo 把 crates.io 换成了 rsproxy，dry-run 要加 `--registry crates-io`：

```bash
cargo publish -p <crate-name> --dry-run --locked --registry crates-io
```

2026-12-18 的结果：

- `nano-agent-types`：通过。打包 17 个文件，72.3KiB，验证编译成功，`aborting upload due to dry run`。
- 其余 crate：清单检查在「依赖还没出现在 crates.io」这一步停下，例如 `no matching package named nano-agent-types`。这是按顺序真发时才会逐个消失的错误，不是清单缺字段。
- `nano-agent`：除了上面的依赖错误，crates.io 上已经有同名 crate（0.1.0–0.1.2，2026-03，内容和本仓库无关）。这个名字不能用来发布。

确认新的门面名字、许可证（现在是 MIT OR Apache-2.0）和这份清单之后，再按顺序去掉 `--dry-run`。不要跳步，也不要先发门面。

`nano-agent` 的 readme 指向仓库根目录的 `README.md`。
