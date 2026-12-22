/**
 * 前端骨架：仅保留构建与挂载入口。
 *
 * nano-agent 的产品面是 governed runtime 与稳定的 HTTP/SSE 接口
 * （见 docs/服务HTTP接口.md 与 sdk/typescript）。前端形态由使用方
 * 自行实现；本目录只提供最小可运行骨架，不含任何业务实现与风格设计。
 */
export function App() {
  return (
    <main>
      <h1>nano-agent</h1>
      <p>前端骨架。运行时接入入口：nano_agent::service::http 与 sdk/typescript。</p>
    </main>
  );
}

export default App;
