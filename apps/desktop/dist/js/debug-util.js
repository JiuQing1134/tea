// Pure helpers for the Debug panel (breakpoint specs, launch arguments, status
// labels). Kept as plain ESM in dist/js so `node --test` can import them
// directly, mirroring the other logic modules.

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

export function formatBreakpoint(bp) {
  return `${bp.path}:${bp.line}`;
}

/**
 * Split a launch-arguments string into argv tokens: whitespace separated,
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
