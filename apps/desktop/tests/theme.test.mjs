import test from 'node:test';
import assert from 'node:assert/strict';
import {
  THEMES,
  THEME_STORAGE_KEY,
  DEFAULT_THEME,
  normalizeTheme,
  loadTheme,
  saveTheme,
  applyTheme,
} from '../dist/js/theme.js';

test('theme registry: default, cream, bean green and pure black; removed/invalid ids fall back', () => {
  assert.equal(DEFAULT_THEME, 'light');
  assert.deepEqual(
    THEMES.map((t) => t.id),
    ['light', 'cream', 'green', 'black'],
  );
  assert.deepEqual(
    THEMES.map((t) => t.label),
    ['Default', 'Cream', 'Bean green', 'Pure black'],
  );
  for (const t of THEMES) {
    assert.ok(t.label && t.swatch.startsWith('#') && t.accent.startsWith('#'), JSON.stringify(t));
  }
  assert.equal(THEMES.find((t) => t.id === 'green').swatch, '#c7edcc', '豆沙绿 swatch is the classic #C7EDCC');
  assert.equal(THEMES.find((t) => t.id === 'black').swatch, '#000000', 'pure black canvas swatch');
  assert.equal(normalizeTheme('cream'), 'cream');
  assert.equal(normalizeTheme('green'), 'green');
  assert.equal(normalizeTheme('black'), 'black');
  // Removed palettes (豆香 / 豆沙) and unknown values fall back to the default theme.
  assert.equal(normalizeTheme('oat'), 'light');
  assert.equal(normalizeTheme('beans'), 'light');
  assert.equal(normalizeTheme('dark-nope'), 'light');
  assert.equal(normalizeTheme(''), 'light');
  assert.equal(normalizeTheme(null), 'light');
  assert.equal(normalizeTheme(undefined), 'light');
});

test('loadTheme / saveTheme round-trip, normalize persisted values, tolerate broken storage', () => {
  const mem = new Map();
  const storage = {
    getItem: (k) => (mem.has(k) ? mem.get(k) : null),
    setItem: (k, v) => mem.set(k, String(v)),
  };
  assert.equal(loadTheme(storage), 'light');
  saveTheme(storage, 'black');
  assert.equal(mem.get(THEME_STORAGE_KEY), 'black');
  assert.equal(loadTheme(storage), 'black');
  saveTheme(storage, 'green');
  assert.equal(loadTheme(storage), 'green');
  saveTheme(storage, 'beans');
  assert.equal(mem.get(THEME_STORAGE_KEY), 'light', 'a removed palette id normalizes to the default');
  saveTheme(storage, 'not-a-theme');
  assert.equal(mem.get(THEME_STORAGE_KEY), 'light');
  // A persisted id from the removed palette also loads as the default.
  mem.set(THEME_STORAGE_KEY, 'oat');
  assert.equal(loadTheme(storage), 'light');
  assert.equal(loadTheme({ getItem: () => { throw new Error('nope'); } }), 'light');
  assert.doesNotThrow(() => saveTheme({ setItem: () => { throw new Error('quota'); } }, 'green'));
  assert.doesNotThrow(() => saveTheme(null, 'green'));
  assert.equal(loadTheme(null), 'light');
});

test('applyTheme sets data-theme for palettes (incl. black) and removes it for the default', () => {
  const attrs = new Map();
  const el = {
    setAttribute: (k, v) => attrs.set(k, String(v)),
    removeAttribute: (k) => attrs.delete(k),
  };
  assert.equal(applyTheme(el, 'cream'), 'cream');
  assert.equal(attrs.get('data-theme'), 'cream');
  assert.equal(applyTheme(el, 'green'), 'green');
  assert.equal(attrs.get('data-theme'), 'green');
  assert.equal(applyTheme(el, 'black'), 'black');
  assert.equal(attrs.get('data-theme'), 'black');
  assert.equal(applyTheme(el, 'oat'), 'light');
  assert.equal(attrs.has('data-theme'), false);
  assert.equal(applyTheme(el, 'bogus'), 'light');
  assert.equal(attrs.has('data-theme'), false);
  assert.equal(applyTheme(null, 'black'), 'black');
});
