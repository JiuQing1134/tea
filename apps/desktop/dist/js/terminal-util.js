// Pure helpers for the desktop terminal panel. Plain ESM in dist/js so
// `node --test` can import them directly, like the other logic modules.

/**
 * Normalize terminal output for display in a <pre>: CRLF → LF and drop lone
 * carriage returns (progress redraws collapse to the final text instead of
 * leaving stray CR glyphs).
 */
export function sanitizeTerminalText(text) {
  return String(text ?? '')
    .replace(/\r\n/g, '\n')
    .replace(/\r/g, '');
}

/**
 * Keep only the last `maxChars` characters of `text` (never splitting a
 * surrogate pair). Returns `{ text, truncated }`. The host already caps its
 * buffer at 200k chars; this keeps the rendered DOM small.
 */
export function tailTerminalOutput(text, maxChars = 60000) {
  const s = String(text ?? '');
  const max = Math.max(1000, Number(maxChars) || 60000);
  if (s.length <= max) return { text: s, truncated: false };
  let start = s.length - max;
  const code = s.charCodeAt(start);
  if (code >= 0xdc00 && code <= 0xdfff) start += 1;
  return { text: s.slice(start), truncated: true };
}

/** Status label for the terminal panel header. */
export function terminalStatusLabel(term) {
  if (!term) return 'Idle';
  if (term.starting) return 'Starting…';
  if (term.running) return 'Running';
  if (term.id && term.exitCode !== null && term.exitCode !== undefined) return `Exited (${term.exitCode})`;
  if (term.id) return 'Stopped';
  return 'Idle';
}

/** Shorten a cwd for display in the terminal header (keeps the tail). */
export function shortCwd(cwd, max = 46) {
  const s = String(cwd ?? '');
  if (s.length <= max) return s;
  return `…${s.slice(s.length - max + 1)}`;
}

/**
 * Split terminal input into lines for `exit` detection in the browser mock
 * (and for history bookkeeping): trims whitespace; empty lines are skipped.
 */
export function terminalInputLines(data) {
  return String(data ?? '')
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
}
