import { describe, expect, it } from 'vitest';
import {
  CANONICAL_ROUTE,
  LEGACY_WORKBENCH_ROUTES,
  readHashRoute,
  routeRedirectTarget,
} from './routes';

describe('readHashRoute 容错解析', () => {
  it('空 hash、裸 #、纯空白都归到根路由', () => {
    expect(readHashRoute('')).toBe('/');
    expect(readHashRoute('#')).toBe('/');
    expect(readHashRoute('   ')).toBe('/');
    expect(readHashRoute('#   ')).toBe('/');
  });

  it('缺斜杠的 hash 自动补齐（#inbox → /inbox）', () => {
    expect(readHashRoute('#inbox')).toBe('/inbox');
    expect(readHashRoute('##inbox')).toBe('/inbox');
  });

  it('首尾空白被剔除，正常路由原样返回', () => {
    expect(readHashRoute('  #/eval-a2ui-demo  ')).toBe('/eval-a2ui-demo');
    expect(readHashRoute('#/eval-a2ui-demo')).toBe('/eval-a2ui-demo');
  });
});

describe('routeRedirectTarget 路由归一', () => {
  it('验证台本身是终点，不重定向', () => {
    expect(routeRedirectTarget(CANONICAL_ROUTE)).toBeNull();
  });

  it('全部遗留工作台路由重定向到验证台', () => {
    for (const legacy of LEGACY_WORKBENCH_ROUTES) {
      expect(routeRedirectTarget(legacy)).toBe(CANONICAL_ROUTE);
    }
  });

  it('未知 hash 也归一到验证台，不渲染空白页', () => {
    expect(routeRedirectTarget('/whatever-garbage')).toBe(CANONICAL_ROUTE);
  });
});
