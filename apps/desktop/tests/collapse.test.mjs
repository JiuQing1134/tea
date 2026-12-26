import test from 'node:test';
import assert from 'node:assert/strict';
import {
  COLLAPSED_STORAGE_KEY,
  initialChromeState,
  loadCollapsed,
  nextCollapsed,
  parseCollapsed,
  saveCollapsed,
  serializeCollapsed,
} from '../dist/js/collapse.js';

test('parseCollapsed tolerates garbage and keeps only boolean entries', () => {
  assert.deepEqual(parseCollapsed(''), {});
  assert.deepEqual(parseCollapsed('not json'), {});
  assert.deepEqual(parseCollapsed('[true,false]'), {});
  assert.deepEqual(parseCollapsed('null'), {});
  assert.deepEqual(parseCollapsed('{"sidebar":true,"right":false,"bad":"yes","n":1}'), {
    sidebar: true,
    right: false,
  });
});

test('serializeCollapsed sorts keys, drops non-booleans and round-trips', () => {
  const raw = serializeCollapsed({ 'rp-group:idle': true, sidebar: false, junk: 'x' });
  assert.equal(raw, '{"rp-group:idle":true,"sidebar":false}');
  assert.deepEqual(parseCollapsed(raw), { 'rp-group:idle': true, sidebar: false });
  assert.equal(serializeCollapsed(null), '{}');
});

test('nextCollapsed is immutable and returns the same map when unchanged', () => {
  const a = { sidebar: false };
  const b = nextCollapsed(a, 'right', true);
  assert.notEqual(b, a);
  assert.deepEqual(b, { sidebar: false, right: true });
  assert.equal(nextCollapsed(a, 'sidebar', false), a);
  assert.deepEqual(a, { sidebar: false }, 'input map must not be mutated');
});

test('initialChromeState: responsive defaults and persisted preferences win', () => {
  // Wide window: both panels open.
  assert.deepEqual(initialChromeState({}, 1440), { sidebarOpen: true, rightOpen: true });
  // Below 1180: right panel starts collapsed, sidebar stays open.
  assert.deepEqual(initialChromeState({}, 1100), { sidebarOpen: true, rightOpen: false });
  assert.deepEqual(initialChromeState({}, 1180), { sidebarOpen: true, rightOpen: true });
  // Below 980: sidebar starts collapsed too (rail stays visible).
  assert.deepEqual(initialChromeState({}, 900), { sidebarOpen: false, rightOpen: false });
  // Persisted choices override the viewport defaults.
  assert.deepEqual(initialChromeState({ right: false }, 1000), { sidebarOpen: true, rightOpen: true });
  assert.deepEqual(initialChromeState({ sidebar: true, right: true }, 1600), {
    sidebarOpen: false,
    rightOpen: false,
  });
  // Missing/invalid width falls back to the wide default.
  assert.deepEqual(initialChromeState({}, NaN), { sidebarOpen: true, rightOpen: true });
});

test('loadCollapsed / saveCollapsed work with a Storage-like object and never throw', () => {
  const mem = new Map();
  const storage = {
    getItem: (k) => (mem.has(k) ? mem.get(k) : null),
    setItem: (k, v) => mem.set(k, String(v)),
  };
  assert.deepEqual(loadCollapsed(storage), {});
  saveCollapsed(storage, { 'hunk:a.py:@@ -1 +1 @@': true });
  assert.equal(mem.get(COLLAPSED_STORAGE_KEY), '{"hunk:a.py:@@ -1 +1 @@":true}');
  assert.deepEqual(loadCollapsed(storage), { 'hunk:a.py:@@ -1 +1 @@': true });
  // Broken storage implementations are tolerated.
  assert.deepEqual(loadCollapsed({ getItem: () => { throw new Error('nope'); } }), {});
  assert.doesNotThrow(() => saveCollapsed({ setItem: () => { throw new Error('quota'); } }, { a: true }));
  assert.doesNotThrow(() => saveCollapsed(null, { a: true }));
});
