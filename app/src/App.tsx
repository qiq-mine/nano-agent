import { useEffect, useState } from 'react';
import { Footer } from './components/Footer';
import { TopNav } from './components/TopNav';
import { EvalA2uiDemoPage } from './pages/EvalA2uiDemoPage';
import { readHashRoute, routeRedirectTarget } from './routes';

function readRoute(): string {
  return readHashRoute(window.location.hash);
}

export function App() {
  const [principal, setPrincipal] = useState('reviewer@nano-agent');
  const [route, setRoute] = useState<string>(() => readRoute());

  useEffect(() => {
    const sync = () => setRoute(readRoute());
    window.addEventListener('hashchange', sync);
    return () => window.removeEventListener('hashchange', sync);
  }, []);

  /* 遗留工作台路由（Issue #95，非需求）与未知 hash 一律归一到验证台；
   * 用 location.replace 重定向，不在历史里留下中间路由。 */
  const redirect = routeRedirectTarget(route);
  useEffect(() => {
    if (redirect) window.location.replace(`#${redirect}`);
  }, [redirect]);

  /* Eval + A2UI 验证台是应用内唯一视图（Issue #34） */
  return (
    <div className="min-h-screen bg-[#faf9f5] text-[#141413]">
      <TopNav principal={principal} onPrincipalChange={setPrincipal} activePath={route} />
      <EvalA2uiDemoPage principal={principal} />
      <Footer />
    </div>
  );
}

export default App;
