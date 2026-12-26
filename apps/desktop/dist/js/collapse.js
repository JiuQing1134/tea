// Pure helpers for UI collapse state (shared by the React app and node tests).
// One localStorage key holds a map of `{ [regionId]: true }` where `true`
// means "collapsed". Missing entries fall back to a default.

export const COLLAPSED_STORAGE_KEY = 'tessera.ui.collapsed.v1';

/** Parse a stored JSON string into a clean boolean map (tolerates garbage). */
export function parseCollapsed(raw) {
  if (typeof raw !== 'string' || !raw.trim()) return {};
  try {
    const v = JSON.parse(raw);
    if (!v || typeof v !== 'object' || Array.isArray(v)) return {};
    const out = {};
    for (const [k, val] of Object.entries(v)) {
      if (typeof k === 'string' && k && typeof val === 'boolean') out[k] = val;
    }
    return out;
  } catch {
    return {};
  }
}

/** Serialize a boolean map deterministically (only boolean entries). */
export function serializeCollapsed(map) {
  const out = {};
  if (map && typeof map === 'object') {
    for (const k of Object.keys(map).sort()) {
      if (typeof map[k] === 'boolean') out[k] = map[k];
    }
  }
  return JSON.stringify(out);
}

/** Read the persisted map from a Storage-like object (missing/broken → {}). */
export function loadCollapsed(storage) {
  try {
    if (!storage || typeof storage.getItem !== 'function') return {};
    return parseCollapsed(storage.getItem(COLLAPSED_STORAGE_KEY));
  } catch {
    return {};
  }
}

/** Persist the map to a Storage-like object; never throws. */
export function saveCollapsed(storage, map) {
  try {
    if (storage && typeof storage.setItem === 'function') {
      storage.setItem(COLLAPSED_STORAGE_KEY, serializeCollapsed(map));
    }
  } catch {
    /* quota / privacy mode: collapse state simply stays in memory */
  }
}

/** Immutable update helper: returns a new map with `id` set to `collapsed`. */
export function nextCollapsed(map, id, collapsed) {
  const base = map && typeof map === 'object' ? map : {};
  if (base[id] === !!collapsed) return base;
  return { ...base, [id]: !!collapsed };
}

/**
 * Initial sidebar / right-panel visibility on first open.
 * - narrow windows / phones (< 860px): both drawers start closed and open as
 *   overlays, so the chat and composer keep the full width (no empty column);
 * - otherwise the persisted choice wins;
 * - the right panel starts collapsed by default (it is an on-demand drawer:
 *   open it from the top bar / task detail / terminal dock);
 * - the sidebar starts open on windows >= 980px (the rail stays visible).
 */
export function initialChromeState(collapsed, viewportWidth) {
  const map = collapsed && typeof collapsed === 'object' ? collapsed : {};
  const width = Number.isFinite(Number(viewportWidth)) ? Number(viewportWidth) : 1440;
  if (width < 860) return { sidebarOpen: false, rightOpen: false };
  const sidebarOpen = map.sidebar !== undefined ? !map.sidebar : width >= 980;
  const rightOpen = map.right !== undefined ? !map.right : false;
  return { sidebarOpen, rightOpen };
}
