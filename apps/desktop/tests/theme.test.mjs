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

test('theme registry: default plus the eye-care palettes, invalid ids fall back', () => {
  assert.equal(DEFAULT_THEME, 'light');
  assert.deepEqual(
    THEMES.map((t) => t.id),
    ['light', 'cream', 'green', 'oat', 'beans'],
  );
  for (const t of THEMES) {
    assert.ok(t.label && t.swatch.startsWith('#') && t.accent.startsWith('#'), JSON.stringify(t));
  }
  assert.equal(normalizeTheme('cream'), 'cream');
  assert.equal(normalizeTheme('green'), 'green');
  assert.equal(normalizeTheme('oat'), 'oat');
  assert.equal(normalizeTheme('beans'), 'beans');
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
  saveTheme(storage, 'beans');
  assert.equal(mem.get(THEME_STORAGE_KEY), 'beans');
  assert.equal(loadTheme(storage), 'beans');
  saveTheme(storage, 'not-a-theme');
  assert.equal(mem.get(THEME_STORAGE_KEY), 'light');
  assert.equal(loadTheme({ getItem: () => { throw new Error('nope'); } }), 'light');
  assert.doesNotThrow(() => saveTheme({ setItem: () => { throw new Error('quota'); } }, 'green'));
  assert.doesNotThrow(() => saveTheme(null, 'green'));
  assert.equal(loadTheme(null), 'light');
});

test('applyTheme sets data-theme for palettes and removes it for the default', () => {
  const attrs = new Map();
  const el = {
    setAttribute: (k, v) => attrs.set(k, String(v)),
    removeAttribute: (k) => attrs.delete(k),
  };
  assert.equal(applyTheme(el, 'cream'), 'cream');
  assert.equal(attrs.get('data-theme'), 'cream');
  assert.equal(applyTheme(el, 'green'), 'green');
  assert.equal(attrs.get('data-theme'), 'green');
  assert.equal(applyTheme(el, 'bogus'), 'light');
  assert.equal(attrs.has('data-theme'), false);
  assert.equal(applyTheme(null, 'oat'), 'oat');
});
