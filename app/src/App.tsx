import { useEffect, useState } from 'react';
import { Footer } from './components/Footer';
import { TopNav } from './components/TopNav';
import { EvalA2uiDemoPage } from './pages/EvalA2uiDemoPage';

function readRoute(): string {
  const hash = window.location.hash.replace(/^#/, '');
  if (!hash || hash === '/') {
    return '/eval-a2ui-demo';
  }
  return hash;
}

export function App() {
  const [principal, setPrincipal] = useState('reviewer@nano-harness');
  const [route, setRoute] = useState<string>(() => readRoute());

  useEffect(() => {
    const sync = () => setRoute(readRoute());
    window.addEventListener('hashchange', sync);
    if (!window.location.hash) {
      window.location.hash = '#/eval-a2ui-demo';
    }
    return () => window.removeEventListener('hashchange', sync);
  }, []);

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

export default App;
