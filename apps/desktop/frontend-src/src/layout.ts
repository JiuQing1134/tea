// User-resizable left sidebar / right panel widths (persisted in localStorage).
// Defaults still come from dist/styles.css (incl. responsive media queries); a persisted
// width is applied through `--side-w-user` / `--right-w-user` + `has-side-w` / `has-right-w`
// classes on `.shell`, which win over the responsive defaults but never over the
// `.sidebar-closed` / `.right-closed` zero-width rules.

export interface PanelWidths {
  side?: number;
  right?: number;
}

export const PANEL_WIDTHS_KEY = 'tessera.ui.panelWidths.v1';
export const SIDE_MIN = 168;
export const SIDE_MAX = 340;
export const RIGHT_MIN = 220;
export const RIGHT_MAX = 420;
/** The centre column (chat / editor) keeps at least this many px. */
export const MAIN_MIN = 360;
const RAIL_WIDTH = 52;

/** Clamp a dragged panel width to its own range, the viewport and the centre-column minimum. */
export function clampPanelWidth(which: 'side' | 'right', want: number, viewportW: number, otherOpenWidth: number): number {
  const lo = which === 'side' ? SIDE_MIN : RIGHT_MIN;
  const hiBase = which === 'side' ? SIDE_MAX : RIGHT_MAX;
  const vw = Number.isFinite(viewportW) && viewportW > 0 ? viewportW : 1440;
  const other = Math.max(0, Number(otherOpenWidth) || 0);
  const hi = Math.max(lo, Math.min(hiBase, vw - RAIL_WIDTH - MAIN_MIN - other));
  const n = Number.isFinite(want) ? want : lo;
  return Math.round(Math.max(lo, Math.min(hi, n)));
}

export function loadPanelWidths(): PanelWidths {
  try {
    const raw = typeof window !== 'undefined' && window.localStorage ? window.localStorage.getItem(PANEL_WIDTHS_KEY) : null;
    if (!raw) return {};
    const v = JSON.parse(raw);
    const out: PanelWidths = {};
    if (v && typeof v === 'object') {
      if (typeof v.side === 'number' && v.side > 0) out.side = Math.round(v.side);
      if (typeof v.right === 'number' && v.right > 0) out.right = Math.round(v.right);
    }
    return out;
  } catch {
    return {};
  }
}

export function savePanelWidths(w: PanelWidths): void {
  try {
    const out: PanelWidths = {};
    if (typeof w.side === 'number' && w.side > 0) out.side = Math.round(w.side);
    if (typeof w.right === 'number' && w.right > 0) out.right = Math.round(w.right);
    if (typeof window !== 'undefined' && window.localStorage) window.localStorage.setItem(PANEL_WIDTHS_KEY, JSON.stringify(out));
  } catch {
    /* quota / privacy mode */
  }
}

/** Apply persisted widths to the `.shell` element (or clear them when undefined). */
export function applyPanelWidths(el: HTMLElement, w: PanelWidths): void {
  if (typeof w.side === 'number' && w.side > 0) {
    el.style.setProperty('--side-w-user', Math.round(w.side) + 'px');
    el.classList.add('has-side-w');
  } else {
    el.style.removeProperty('--side-w-user');
    el.classList.remove('has-side-w');
  }
  if (typeof w.right === 'number' && w.right > 0) {
    el.style.setProperty('--right-w-user', Math.round(w.right) + 'px');
    el.classList.add('has-right-w');
  } else {
    el.style.removeProperty('--right-w-user');
    el.classList.remove('has-right-w');
  }
}
