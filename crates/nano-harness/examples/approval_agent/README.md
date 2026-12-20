# 审批示例

一个会调用工具的对话代理。模型走 OpenAI 兼容的 `POST /chat/completions`。工具执行前用 `interrupt` 停下来等人批准。检查点写在 Postgres。运行过程把 `updates`、`values`、`custom` 流打到标准输出。

## 前置条件

- 本仓库能 `cargo build -p nano-harness --example approval_agent`
- 一个 Postgres，连接串放在 `DATABASE_URL`
- 一个 OpenAI 兼容的 HTTP 服务。密钥、地址、模型名都从环境变量读，不要写进代码

变量格式见 `crates/nano-harness/examples/.env.example`。里面只有键名和占位值。

## 启动

```bash
export OPENAI_BASE_URL=https://api.openai.com/v1
export OPENAI_API_KEY=sk-replace-me
export OPENAI_MODEL=gpt-4o-mini
export DATABASE_URL=postgresql://postgres:postgres@127.0.0.1:5432/postgres

cargo run -p nano-harness --example approval_agent -- "What time is it?"
```

没设 `OPENAI_API_KEY` 或 `DATABASE_URL` 时，进程向 stderr 写明缺哪个变量，退出码 2，不会 panic。

## 预期输出

模型决定调用 `current_time` 之后，标准输出里会有类似这样的行：

```text
custom {"role":"assistant","text":"","tool":"current_time"}
update {"model":{"messages":...}}
paused [{"value":{"kind":"approval","tool":"current_time","arguments":{}},"id":"..."}]
resume with: approval_agent --thread approval-demo --resume true
```

批准后工具返回 `unix_seconds`，模型再答一句，最后一行是 `final {...}`。模型的原话不固定。

拒绝时：

```bash
cargo run -p nano-harness --example approval_agent -- --resume false
```

工具不会执行。图里会补一条 `denied` 的工具消息，模型接着说它没拿到时间。

## 查检查点历史

```bash
cargo run -p nano-harness --example approval_agent -- --history
```

每行是 `checkpoint_id step=<n> messages=<count>`，新的在前。这条命令不读模型密钥，但要有 `DATABASE_URL`。换线程用 `--thread other-id`。
