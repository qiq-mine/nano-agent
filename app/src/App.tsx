import { useEffect, useState } from 'react';
import { Footer } from './components/Footer';
import { TopNav } from './components/TopNav';
import { EvalA2uiDemoPage } from './pages/EvalA2uiDemoPage';
import { WorkbenchPage } from './pages/WorkbenchPage';

function readRoute(): string {
  const hash = window.location.hash.replace(/^#/, '');
  if (!hash) {
    return '/';
  }
  return hash;
}

export function App() {
  const [principal, setPrincipal] = useState('reviewer@nano-agent');
  const [route, setRoute] = useState<string>(() => readRoute());

  useEffect(() => {
    const sync = () => setRoute(readRoute());
    window.addEventListener('hashchange', sync);
    return () => window.removeEventListener('hashchange', sync);
  }, []);

  /* Eval + A2UI 验证台保留为独立路由（Issue #34，不破坏既有测试） */
  if (route.startsWith('/eval-a2ui-demo')) {
    return (
      <div className="min-h-screen bg-[#faf9f5] text-[#141413]">
        <TopNav
          principal={principal}
          onPrincipalChange={setPrincipal}
          activePath={route}
        />
        <EvalA2uiDemoPage principal={principal} />
        <Footer />
      </div>
    );
  }

  /* 登录后主界面：governed agent 工作台（Issue #95） */
  return (
    <WorkbenchPage route={route} principal={principal} onPrincipalChange={setPrincipal} />
  );
}

export default App;
