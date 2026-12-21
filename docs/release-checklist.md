# 发布清单 0.2.0

还没有执行 `cargo publish`。下面的顺序是依赖顺序：后一个 crate 的 registry 依赖要等前一个已经在 crates.io 上。

2026-12-20 已复核当时的门面名 `nano-harness` 以及 `nano-types`、`nano-channels`、`nano-checkpoint`、`nano-stream`、`nano-store`、`nano-cache`、`nano-checkpoint-sqlite`、`nano-checkpoint-postgres`、`nano-engine`、`nano-graph`、`nano-prebuilt`、`nano-openai`、`nano-a2ui` 在 crates.io 上均未被占用。0.2.0 门面改回 `nano-agent`，并新增 `nano-runtime`、`nano-store-sqlite`、`nano-sandbox-docker`、`nano-mcp`、`nano-provider`、`nano-service`，发布前再复核一次。

1. `nano-types`
2. `nano-channels`
3. `nano-checkpoint`（dev-dependency 用到 channels）
4. `nano-stream`
5. `nano-store`
6. `nano-cache`
7. `nano-checkpoint-sqlite`
8. `nano-checkpoint-postgres`
9. `nano-engine`
10. `nano-graph`
11. `nano-prebuilt`
12. `nano-openai`
13. `nano-provider`
14. `nano-a2ui`
15. `nano-store-sqlite`
16. `nano-mcp`
17. `nano-runtime`
18. `nano-sandbox-docker`
19. `nano-service`
20. `nano-agent`

本机 Cargo 把 crates.io 换成了 rsproxy，dry-run 要加 `--registry crates-io`：

```bash
cargo publish -p <crate-name> --dry-run --locked --registry crates-io
```

2026-12-18 的 dry-run 是在旧包名下做的，结果仅作参考：

- 旧 `nano-agent-types`：通过。打包 17 个文件，72.3KiB，验证编译成功，`aborting upload due to dry run`。
- 其余 crate：清单检查在「依赖还没出现在 crates.io」这一步停下，例如 `no matching package named nano-agent-types`。这是按顺序真发时才会逐个消失的错误，不是清单缺字段。
- 旧门面 `nano-agent` 与 crates.io 上已有的同名 crate 冲突。统一改名为 `nano-harness` 后该冲突已解除。0.2.0 产品命名对齐后，门面 crate 改回 `nano-agent`。

确认包名、许可证（现在是 Apache-2.0）和这份清单之后，再按顺序去掉 `--dry-run`。不要跳步，也不要先发门面。

`nano-agent` 的 readme 指向仓库根目录的 `README.md`。

TypeScript SDK 不在 crates.io 发布；发布前运行 `cd sdk/typescript && npm ci && npm run typecheck && npm test`（依赖变更时先用 `npm install` 更新已提交的 `package-lock.json`）。`@nano-agent/sdk` 若发布到 npm，发布前需另行复核包名与 registry 配置。

发布前同时运行 `cargo run -p nano-agent --example full_app --locked` 与 `cargo test -p nano-agent --test full_app --locked`，确认 Builder skill 通过 `SkillEvaluator`、文档链接与完整示例可用。
