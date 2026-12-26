// Pure helpers for the Debug panel (breakpoint specs, launch arguments, status
// labels, breakpoint conditions, keyboard shortcuts). Kept as plain ESM in
// dist/js so `node --test` can import them directly, mirroring the other
// logic modules.

/**
 * Parse a `path:line` breakpoint spec (Windows drive letters are fine because
 * the line is taken after the LAST colon). Returns `{ path, line }` (path is
 * normalized to forward slashes, without a leading `./`) or `null` when invalid.
 */
export function parseBreakpoint(input) {
  const raw = String(input ?? '').trim();
  if (!raw) return null;
  const idx = raw.lastIndexOf(':');
  if (idx <= 0 || idx === raw.length - 1) return null;
  const path = raw.slice(0, idx).trim().replace(/\\/g, '/').replace(/^\.\//, '');
  const lineText = raw.slice(idx + 1).trim();
  if (!path || !/^\d+$/.test(lineText)) return null;
  const line = Number(lineText);
  if (!Number.isInteger(line) || line <= 0) return null;
  return { path, line };
}

/** Normalize a breakpoint condition: single line, trimmed, ≤500 chars. */
export function normalizeCondition(condition) {
  return String(condition ?? '')
    .replace(/[\r\n]+/g, ' ')
    .trim()
    .slice(0, 500);
}

/** `{ path, line }` (plus `condition` when non-empty) sent to the host. */
export function breakpointSpec(bp) {
  const out = { path: bp.path, line: bp.line };
  const cond = normalizeCondition(bp && bp.condition);
  if (cond) out.condition = cond;
  return out;
}

/** Human-readable breakpoint label: `path:line` or `path:line if <condition>`. */
export function formatBreakpoint(bp) {
  const base = `${bp.path}:${bp.line}`;
  const cond = normalizeCondition(bp && bp.condition);
  return cond ? `${base} if ${cond}` : base;
}

/** Toggle a breakpoint at `path:line` (returns a new list; keeps existing conditions). */
export function toggleBreakpoint(list, path, line) {
  const bps = Array.isArray(list) ? list : [];
  if (bps.some((b) => b && b.path === path && b.line === line)) {
    return bps.filter((b) => !(b && b.path === path && b.line === line));
  }
  return [...bps, { path, line }];
}

/** Set (or clear, when empty) the condition of an existing breakpoint. */
export function setBreakpointCondition(list, path, line, condition) {
  const cond = normalizeCondition(condition);
  return (Array.isArray(list) ? list : []).map((b) => {
    if (!b || b.path !== path || b.line !== line) return b;
    const next = { ...b };
    if (cond) next.condition = cond;
    else delete next.condition;
    return next;
  });
}

/** Breakpoints of one file shaped for the editor gutter: `[{ line, verified, condition }]`. */
/**
 * True when a tab path and a stop-frame path refer to the same source file.
 * Frames from adapters may be absolute (`C:/ws/examples/demo.py`) while tabs
 * use workspace-relative paths (`examples/demo.py`); compares normalized
 * suffixes.
 */
export function sourcePathMatches(tabPath, framePath) {
  const norm = (p) =>
    String(p ?? "")
      .replace(/\\/g, "/")
      .replace(/^\.\//, "");
  const a = norm(tabPath);
  const b = norm(framePath);
  if (!a || !b) return false;
  return a === b || b.endsWith(`/${a}`) || a.endsWith(`/${b}`);
}

export function breakpointLinesForFile(list, path) {
  return (Array.isArray(list) ? list : [])
    .filter((b) => b && b.path === path)
    .map((b) => ({
      line: Number(b.line) || 0,
      verified: b.verified === true ? true : b.verified === false ? false : null,
      condition: normalizeCondition(b.condition),
    }))
    .filter((b) => b.line > 0)
    .sort((a, b) => a.line - b.line);
}

/**
 * Map a launch-arguments string into argv tokens: whitespace separated,
 * single or double quotes group tokens, an empty quoted token is preserved.
 */
export function splitArgs(input) {
  const s = String(input ?? '');
  const out = [];
  let cur = '';
  let quote = null;
  let active = false;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote) {
      if (c === quote) {
        quote = null;
      } else {
        cur += c;
      }
      continue;
    }
    if (c === '"' || c === "'") {
      quote = c;
      active = true;
      continue;
    }
    if (/\s/.test(c)) {
      if (active || cur) {
        out.push(cur);
        cur = '';
        active = false;
      }
      continue;
    }
    cur += c;
    active = true;
  }
  if (active || cur) out.push(cur);
  return out;
}

/**
 * Status pill text for the Debug panel:
 *   Idle | Paused at <fn> · <path>:<line> | Running… | Exited (N) | Terminated
 * `dbg` is the UI debug slice `{ session, status, stopped, exited }`.
 */
export function debugStatusLabel(dbg) {
  if (!dbg || !dbg.session) return 'Idle';
  if (dbg.status === 'stopped') {
    const f = dbg.stopped && dbg.stopped.frame;
    if (f && f.path) return `Paused at ${f.name} · ${f.path}:${f.line}`;
    if (f && f.name) return `Paused at ${f.name}`;
    return 'Paused';
  }
  if (dbg.status === 'running') return 'Running…';
  if (dbg.status === 'exited') {
    const code = dbg.exited && dbg.exited.code;
    return code === null || code === undefined ? 'Exited' : `Exited (${code})`;
  }
  if (dbg.status === 'terminated') return 'Terminated';
  return 'Idle';
}

/**
 * VS Code-style debug keyboard shortcuts (pure, so node --test can cover it).
 * `evt` is a KeyboardEvent-like object `{ key, code?, shiftKey?, ctrlKey?, metaKey?, altKey? }`
 * and `dbg` the UI debug slice `{ session, status, busy }`.
 * Returns one of: 'launch' | 'continue' | 'stop' | 'next' | 'step_in' |
 * 'step_out' | 'toggle_terminal' | null.
 *   F5            → continue when paused; launch otherwise (idle / exited / no session)
 *   Shift+F5      → stop (terminate active session)
 *   F10           → step over (next)
 *   F11 / Shift+F11 → step in / step out
 *   Ctrl+`        → toggle terminal panel
 */
export function debugShortcutAction(evt, dbg) {
  if (!evt) return null;
  const key = String(evt.key ?? '');
  const mod = !!(evt.ctrlKey || evt.metaKey);
  const shift = !!evt.shiftKey;
  const alt = !!evt.altKey;
  if (mod && !shift && !alt && (key === '`' || evt.code === 'Backquote')) return 'toggle_terminal';
  if (mod || alt) return null;
  const d = dbg || {};
  if (d.busy) return null;
  const active = !!d.session;
  if (key === 'F5') {
    if (!shift) {
      if (active && d.status === 'stopped') return 'continue';
      if (active && d.status === 'running') return null;
      return 'launch';
    }
    return active ? 'stop' : null;
  }
  if (key === 'F10') {
    return active && d.status === 'stopped' ? 'next' : null;
  }
  if (key === 'F11') {
    if (!active || d.status !== 'stopped') return null;
    return shift ? 'step_out' : 'step_in';
  }
  return null;
}
