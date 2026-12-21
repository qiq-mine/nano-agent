/**
 * 主题偏好：明 / 暗 / 跟随系统。
 * 偏好存 localStorage（nano-agent-theme），首帧前由 index.html 内联脚本应用
 * data-theme 属性，避免切换闪烁。
 */

export type ThemePreference = 'light' | 'dark' | 'system';

const STORAGE_KEY = 'nano-agent-theme';

export const THEME_OPTIONS: Array<{ value: ThemePreference; label: string }> = [
  { value: 'light', label: '浅色' },
  { value: 'dark', label: '深色' },
  { value: 'system', label: '跟随系统' },
];

function systemPrefersDark(): boolean {
  return window.matchMedia('(prefers-color-scheme: dark)').matches;
}

export function getThemePreference(): ThemePreference {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw === 'light' || raw === 'dark' || raw === 'system') return raw;
  } catch {
    /* ignore */
  }
  return 'system';
}

export function applyTheme(preference: ThemePreference): void {
  const dark =
    preference === 'dark' || (preference === 'system' && systemPrefersDark());
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
}

export function setThemePreference(preference: ThemePreference): void {
  try {
    localStorage.setItem(STORAGE_KEY, preference);
  } catch {
    /* ignore */
  }
  applyTheme(preference);
}

/** 跟随系统模式下监听系统主题变化；返回清理函数。 */
export function watchSystemTheme(preference: ThemePreference, onChange: () => void): () => void {
  if (preference !== 'system') return () => {};
  const media = window.matchMedia('(prefers-color-scheme: dark)');
  const listener = () => {
    applyTheme('system');
    onChange();
  };
  media.addEventListener('change', listener);
  return () => media.removeEventListener('change', listener);
}
