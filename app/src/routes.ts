/**
 * 路由归一化（验证台为唯一视图，Issue #34）。
 * 纯函数，不触碰 window，便于单测。
 */

/** 验证台是应用内唯一规范路由。 */
export const CANONICAL_ROUTE = '/eval-a2ui-demo';

/** 已退役工作台（Issue #95，非需求）的遗留路由，统一重定向到验证台。 */
export const LEGACY_WORKBENCH_ROUTES = [
  '/',
  '/inbox',
  '/automation',
  '/audit',
  '/settings',
] as const;

/** 从原始 location.hash 读出路由：容忍空串、裸 '#'、缺斜杠（'#inbox'）与首尾空白。 */
export function readHashRoute(rawHash: string): string {
  const hash = rawHash.trim();
  if (!hash || hash === '#') return '/';
  const route = hash.replace(/^#+/, '');
  if (!route) return '/';
  return route.startsWith('/') ? route : `/${route}`;
}

/**
 * 计算重定向目标：只有验证台本身是终点；
 * 其余一切（遗留工作台路由、未知 hash）都归一到验证台，避免渲染空白页。
 * 返回 null 表示无需重定向。
 */
export function routeRedirectTarget(route: string): string | null {
  if (route === CANONICAL_ROUTE) return null;
  return CANONICAL_ROUTE;
}
