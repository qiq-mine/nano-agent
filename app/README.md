# app · 前端骨架

最小可运行骨架（React 19 + Vite + TypeScript），仅保留构建与挂载入口，**不含任何业务实现与风格设计**。

nano-agent 的产品面是 governed runtime 与稳定 HTTP/SSE 接口（见 [docs/服务HTTP接口.md](../docs/服务HTTP接口.md)）；前端形态由使用方自行实现，可直接使用零依赖 TypeScript SDK（[`sdk/typescript`](../sdk/typescript/)）。

```bash
npm install
npm run dev      # http://localhost:5173
npm run build    # 生产构建 + TypeScript 严格校验
npm run typecheck
```
