// Reactive collapse state layered over dist/js/collapse.js (the pure helpers
// that node tests import directly). All collapse flags live in ONE persisted
// localStorage map (`tessera.ui.collapsed.v1`); toggling one region notifies
// subscribers, but `useSyncExternalStore` bails out for every region whose
// boolean snapshot did not change — so only the toggled component re-renders.

import { useCallback, useSyncExternalStore } from 'react';
import { loadCollapsed, nextCollapsed, saveCollapsed, initialChromeState } from '../../dist/js/collapse.js';

function storage(): Storage | null {
  try {
    return typeof window !== 'undefined' && window.localStorage ? window.localStorage : null;
  } catch {
    return null;
  }
}

let map: Record<string, boolean> = loadCollapsed(storage());
const listeners = new Set<() => void>();

function emit(): void {
  for (const l of listeners) l();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** True when the region `id` is collapsed. `defaultOpen` applies when the map has no entry. */
export function isCollapsed(id: string, defaultOpen = true): boolean {
  const v = map[id];
  return v !== undefined ? v : !defaultOpen;
}

/** Persist + notify a single region's collapsed flag. */
export function setCollapsed(id: string, collapsed: boolean): void {
  const next = nextCollapsed(map, id, collapsed);
  if (next === map) return;
  map = next;
  saveCollapsed(storage(), map);
  emit();
}

/** Flip a region; used by controller for the main sidebar/right panel too. */
export function persistCollapsed(id: string, collapsed: boolean): void {
  setCollapsed(id, collapsed);
}

/** Initial sidebar/right-panel visibility for the first open (persisted choice wins). */
export function readInitialChrome(): { sidebarOpen: boolean; rightOpen: boolean } {
  const width = typeof window !== 'undefined' ? window.innerWidth : 1440;
  return initialChromeState(map, width);
}

/** React hook: `[open, toggle]` for a collapsible region, persisted under one key. */
export function useCollapsed(id: string, defaultOpen = true): [boolean, () => void] {
  // Snapshot is "is open": missing-map defaultOpen=true → open.
  const getSnapshot = useCallback(() => !isCollapsed(id, defaultOpen), [id, defaultOpen]);
  const open = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const toggle = useCallback(() => setCollapsed(id, !isCollapsed(id, defaultOpen)), [id, defaultOpen]);
  return [open, toggle];
}
