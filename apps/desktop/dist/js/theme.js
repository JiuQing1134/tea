// UI theme registry + persistence (plain ESM: shared by the React app and node tests).
// The active theme is applied as `data-theme="<id>"` on <html>; the default theme removes the
// attribute so the base :root palette in dist/styles.css applies. Palettes live in CSS only.
// Themes (round 17): Default (airy blue-white), Cream (米黄 warm paper), Bean green (豆沙绿 #C7EDCC
// eye-care paper) and Pure black (纯黑 OLED dark). The earlier "Soy milk" / "Bean paste" palettes
// were removed at the user's request; persisted ids that no longer exist fall back to the default.

export const THEME_STORAGE_KEY = 'tessera.ui.theme.v1';
export const DEFAULT_THEME = 'light';

/** id, English label key (translated via t(label)), swatch color, accent color (for the picker dot). */
export const THEMES = [
  { id: 'light', label: 'Default', swatch: '#f7f9fc', accent: '#3b9bff' },
  { id: 'cream', label: 'Cream', swatch: '#f5eedd', accent: '#8a5a1e' },
  { id: 'green', label: 'Bean green', swatch: '#c7edcc', accent: '#2f7d4f' },
  { id: 'black', label: 'Pure black', swatch: '#000000', accent: '#3b9bff' },
];

export function normalizeTheme(id) {
  const s = String(id == null ? '' : id);
  return THEMES.some((t) => t.id === s) ? s : DEFAULT_THEME;
}

export function loadTheme(storage) {
  try {
    if (!storage || typeof storage.getItem !== 'function') return DEFAULT_THEME;
    return normalizeTheme(storage.getItem(THEME_STORAGE_KEY));
  } catch {
    return DEFAULT_THEME;
  }
}

export function saveTheme(storage, id) {
  try {
    if (storage && typeof storage.setItem === 'function') storage.setItem(THEME_STORAGE_KEY, normalizeTheme(id));
  } catch {
    /* quota / privacy mode */
  }
}

/** Apply the theme to an element (document.documentElement); returns the normalized id. */
export function applyTheme(el, id) {
  const v = normalizeTheme(id);
  if (!el) return v;
  try {
    if (v === DEFAULT_THEME) el.removeAttribute('data-theme');
    else el.setAttribute('data-theme', v);
  } catch {
    /* ignore */
  }
  return v;
}
