// Reactive wrapper around dist/js/theme.js (plain ESM registry + persistence, node-tested).

import {
  THEMES as THEMES_JS,
  DEFAULT_THEME as DEFAULT_THEME_JS,
  normalizeTheme as normalizeThemeJs,
  loadTheme as loadThemeJs,
  saveTheme as saveThemeJs,
  applyTheme as applyThemeJs,
} from '../../dist/js/theme.js';

export interface ThemeInfo {
  id: string;
  /** English label key passed to t(...). */
  label: string;
  /** Background swatch shown in the picker. */
  swatch: string;
  /** Accent color shown as the swatch border. */
  accent: string;
}

export const THEMES = THEMES_JS as ThemeInfo[];
export const DEFAULT_THEME = DEFAULT_THEME_JS as string;

function storage(): Storage | null {
  try {
    return typeof window !== 'undefined' && window.localStorage ? window.localStorage : null;
  } catch {
    return null;
  }
}

function root(): HTMLElement | null {
  return typeof document !== 'undefined' ? document.documentElement : null;
}

let current = DEFAULT_THEME_JS as string;
const listeners = new Set<() => void>();

export function normalizeTheme(id: string): string {
  return normalizeThemeJs(id) as string;
}

/** Read the persisted theme, apply it to <html> and remember it as current. Call once at startup. */
export function initTheme(): string {
  current = applyThemeJs(root(), loadThemeJs(storage())) as string;
  return current;
}

export function getTheme(): string {
  return current;
}

export function subscribeTheme(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Switch theme instantly (CSS variables + data-theme attribute), persist and notify subscribers. */
export function setTheme(id: string): string {
  current = applyThemeJs(root(), id) as string;
  saveThemeJs(storage(), current);
  for (const l of listeners) l();
  return current;
}
