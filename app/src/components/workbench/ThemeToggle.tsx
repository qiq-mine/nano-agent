import { useEffect, useState } from 'react';
import { Check, Monitor, Moon, Sun } from 'lucide-react';
import {
  THEME_OPTIONS,
  getThemePreference,
  setThemePreference,
  watchSystemTheme,
  type ThemePreference,
} from '../../theme';

interface ThemeToggleProps {
  /** 紧凑模式用于左栏底部 */
  compact?: boolean;
}

/** 明 / 暗 / 跟随系统三段切换；偏好存 localStorage。 */
export function ThemeToggle({ compact = false }: ThemeToggleProps) {
  const [preference, setPreference] = useState<ThemePreference>(() => getThemePreference());

  useEffect(() => {
    return watchSystemTheme(preference, () => {});
  }, [preference]);

  const icons: Record<ThemePreference, typeof Sun> = {
    light: Sun,
    dark: Moon,
    system: Monitor,
  };

  return (
    <div
      role="radiogroup"
      aria-label="主题"
      className={`inline-flex items-center gap-0.5 rounded-lg border border-[var(--color-hairline)] bg-[var(--color-surface-soft)] p-0.5 ${
        compact ? '' : 'w-full justify-between'
      }`}
    >
      {THEME_OPTIONS.map((option) => {
        const Icon = icons[option.value];
        const active = preference === option.value;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={active}
            onClick={() => {
              setPreference(option.value);
              setThemePreference(option.value);
            }}
            title={option.label}
            className={`flex cursor-pointer items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[12px] font-medium transition-colors ${
              active
                ? 'bg-[var(--color-surface-card)] text-[var(--color-ink)] shadow-none border border-[var(--color-hairline)]'
                : 'border border-transparent text-[var(--color-muted)] hover:text-[var(--color-ink)]'
            }`}
          >
            <Icon size={compact ? 13 : 14} />
            {compact ? null : <span>{option.label}</span>}
            {active ? <Check size={11} className="text-[var(--color-success)]" /> : null}
          </button>
        );
      })}
    </div>
  );
}
