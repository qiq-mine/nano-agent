# 基准

`run.py` 先跑 `cargo run -p nano-harness --example bench --release`，再跑 `reference_bench.py`，把两边的原始样本写到 `results/`。

```bash
export NANO_HARNESS_BENCH_POSTGRES_URL=postgresql://postgres:postgres@127.0.0.1:5432/postgres
export BENCH_PYTHON=/path/to/venv/bin/python
python benches/run.py
```

对照库版本钉在：

- langgraph 1.3.4
- langgraph-checkpoint-sqlite 3.2.0
- langgraph-checkpoint-postgres 3.3.0

方法：

- 预热 20 次，正式 50 次，取中位数。
- 超步吞吐：32 个节点的链，每次 invoke 把计数加 32，递归上限 40。节点/秒 = 32 / 单次中位耗时。
- 单步调度：只有一个节点的图，测一次 invoke 的墙钟时间。
- checkpoint 写入：连续 `put` 到同一线程，载荷是整数通道 `n` 加 64 字节 `note`。SQLite 写临时文件，不是内存库。
- interrupt 往返：内存检查点。每次用新的 thread id，先跑到 `interrupt`，再 `resume`。往返是同一次试验里两段时间之和的中位数。

本仓库用 `--release`。对照库是 CPython。数字只描述跑出它们的那台机器，见 `results/` 里的 `machine` 字段。
