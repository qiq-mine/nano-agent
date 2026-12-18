# 对照测试

同一批图在对照库和本仓库各跑一遍，比较最终状态、按超步分组的节点序列（超步内按名字排序，所以并行段按集合比），以及 interrupt 载荷（比 value，不比 id）。

对照库钉死为 **langgraph 1.3.4**（2026-12-18 可安装的最新版本）。计划文档里的源码对照提交不作为安装坐标；这里以能 `pip install` 的版本为准。

```bash
python3 -m venv .venv
.venv/bin/pip install -r tests/conformance/requirements.txt
.venv/bin/python tests/conformance/reference_cases.py > /tmp/ref.json
cargo run -p nano-agent --example conformance --locked --quiet > /tmp/ours.json
.venv/bin/python tests/conformance/compare.py /tmp/ref.json /tmp/ours.json
```

跑不通的字段留在两边的输出里，`known_difference` 指向 issue，不从列表里删。`ignore` 只跳过标明的字段，其余字段仍然比较。

| 用例 | 结果 |
| --- | --- |
| linear, conditional, parallel, send, interrupt, retry, stream | 一致 |
| command_goto | 最终状态和 interrupt 载荷一致。goto 目标的超步不同，见 issue #30 |
| checkpoint_history | 最终状态和节点序列一致。`interrupt_before` 的载荷不同，见 issue #31 |
| subgraph | 本仓库没有子图节点。对照库的结果仍写在报告里，见 issue #29 |
