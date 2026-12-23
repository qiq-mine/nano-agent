# app · nano-agent 前端

LobeHub 风格致敬复刻的 agent 前端：界面结构与设计 token 参考 LobeHub 官方 `DESIGN.md`，代码自研，未复制其源码、素材或品牌资产。

## 功能

- 图标栏（主导航 Rail）
- 会话侧边栏（搜索、新建、最近会话）
- 流式对话（SSE，消息/工具调用/思考态）
- 工具行（参数与结果展开）
- 审批卡（批准 / 本会话免审 / 拒绝）
- 审计面板（事件列表）
- 深色 / 浅色主题切换
- 窄屏抽屉式会话栏

## 运行

后端需先在 `127.0.0.1:8787` 提供 HTTP/SSE 服务；dev 代理将 `/api` 转发至 `8787`。

```bash
npm install
npm run dev      # http://127.0.0.1:5173
npm run build    # 生产构建 + TypeScript 严格校验
npm run typecheck
```

## 字体

Inter（variable）与 JetBrains Mono 通过 `@fontsource` 打包，无需外部网络。

## 限制

- 模型与工具能力取决于后端组装。
- 图标栏中助手/发现/文件/设置等入口为占位，暂无后端功能接入。
- 附件与工具按钮当前无后端功能。