// Pure formatting helpers shared by the renderer and Node tests.

export function escapeHtml(value) {
  const s = value === null || value === undefined ? '' : String(value);
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function basename(path) {
  const p = String(path || '').replace(/\\/g, '/');
  const i = p.lastIndexOf('/');
  return i >= 0 ? p.slice(i + 1) : p;
}

export function dirname(path) {
  const p = String(path || '').replace(/\\/g, '/');
  const i = p.lastIndexOf('/');
  return i > 0 ? p.slice(0, i) : i === 0 ? '/' : '';
}

export function ext(path) {
  const b = basename(path);
  const i = b.lastIndexOf('.');
  return i > 0 ? b.slice(i + 1).toLowerCase() : '';
}

export function isOfficePath(path) {
  return ['docx', 'pptx', 'xlsx'].includes(ext(path));
}

export function fmtBytes(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KB`;
  return `${(v / 1024 / 1024).toFixed(1)} MB`;
}

export function fmtDuration(ms) {
  const v = Number(ms) || 0;
  if (v < 1000) return `${v} ms`;
  return `${(v / 1000).toFixed(2)} s`;
}

export function fmtTokens(n) {
  const v = Number(n) || 0;
  if (v < 1000) return String(v);
  if (v < 1000000) return `${(v / 1000).toFixed(1)}k`;
  return `${(v / 1000000).toFixed(2)}M`;
}

export function truncate(s, n = 160) {
  const str = String(s === null || s === undefined ? '' : s);
  return str.length > n ? `${str.slice(0, n - 1)}…` : str;
}

export function shortJson(value, max = 140) {
  let s;
  try {
    s = typeof value === 'string' ? value : JSON.stringify(value);
  } catch {
    s = String(value);
  }
  if (s === undefined) s = 'null';
  return truncate(s, max);
}

export function prettyJson(value, max = 4000) {
  let s;
  try {
    s = JSON.stringify(value, null, 2);
  } catch {
    s = String(value);
  }
  return truncate(s, max);
}

export function fmtTime(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return String(iso);
  return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

const TOOL_LABELS = {
  read: 'Read',
  write: 'Write',
  edit: 'Edit',
  revert: 'Revert',
  shell: 'Shell',
  verify: 'Verify',
  office_read: 'Office read',
  office_create: 'Office create',
  office_edit: 'Office edit',
  office_check: 'Office check',
  todo: 'Todo',
  glob: 'Glob',
  grep: 'Grep',
  skill: 'Skill',
};

export function toolLabel(name) {
  return TOOL_LABELS[name] || String(name || 'tool');
}

export function statusLabel(status) {
  switch (status) {
    case 'ok':
      return 'OK';
    case 'error':
      return 'Error';
    case 'timeout':
      return 'Timeout';
    case 'denied':
      return 'Denied';
    case 'truncated':
      return 'Truncated';
    case 'unknown':
      return 'Unknown';
    case 'running':
      return 'Running';
    default:
      return String(status || 'unknown');
  }
}

export function decisionLabel(decision) {
  switch (decision) {
    case 'allow_once':
      return 'Allowed once';
    case 'allow_session':
      return 'Allowed for session';
    case 'allow_always':
      return 'Always allowed';
    case 'allow_session_cached':
      return 'Allowed (session grant)';
    case 'deny':
      return 'Denied';
    default:
      return String(decision || '');
  }
}

/** One-line summary of a tool call's arguments for the card header. */
export function argsSummary(name, args) {
  const a = args && typeof args === 'object' ? args : {};
  if (typeof a.command === 'string') return truncate(a.command, 120);
  if (typeof a.path === 'string') return truncate(a.path, 120);
  if (typeof a.pattern === 'string') return truncate(a.pattern, 120);
  if (a.commands && Array.isArray(a.commands)) return truncate(a.commands.join(' && '), 120);
  if (typeof a.query === 'string') return truncate(a.query, 120);
  if (name === 'skill' && typeof a.name === 'string') return truncate(a.name, 120);
  return shortJson(a, 120);
}

/** One-line summary of an event for the Events panel. */
export function eventSummary(ev) {
  if (!ev || typeof ev !== 'object') return '';
  const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
  switch (ev.type) {
    case 'turn/started':
      return `input: ${truncate(d.input, 80)}`;
    case 'message/user':
      return truncate(d.content, 90);
    case 'message/assistant':
      return truncate(
        (Array.isArray(d.blocks) ? d.blocks : [])
          .filter((b) => b && b.type === 'text')
          .map((b) => b.text)
          .join(' '),
        90,
      );
    case 'tool/call':
      return `${d.name}(${shortJson(d.args, 70)})`;
    case 'tool/result':
      return `${d.status} exit=${d.exit_code ?? '-'} ${truncate(String(d.preview || '').replace(/\s+/g, ' '), 70)}`;
    case 'plan/updated':
      return `goal: ${truncate(d.goal, 80)} (${Array.isArray(d.steps) ? d.steps.length : 0} steps)`;
    case 'plan/fallback':
      return truncate(d.error, 90);
    case 'verify/required':
      return truncate(d.hint || 'verification required', 90);
    case 'verify/result':
      return `${d.passed ? 'passed' : 'FAILED'} ${d.kind || ''} ${truncate(d.summary, 70)}`;
    case 'verifier/verdict':
      return `${d.pass ? 'pass' : 'REJECT'} ${(d.failures || []).join('; ')}`;
    case 'turn/ended':
      return `${d.outcome}${d.verified ? ` verified=${d.verified}` : ''} ${truncate(d.text || d.message || '', 70)}`;
    case 'approval/requested':
      return `${d.tool} ${d.action} ${truncate(d.resource, 60)}`;
    case 'approval/decided':
      return `${d.decision} ${d.tool} ${truncate(d.resource, 60)}`;
    case 'usage/reported':
      return `in=${d.input_tokens ?? 0} out=${d.output_tokens ?? 0} cache_read=${d.cache_read_tokens ?? 0}`;
    case 'file/changed':
      return `${d.tool} ${d.path}`;
    case 'scope/violation':
      return `${d.path} outside declared scope`;
    case 'loop/detected':
      return truncate(d.kind || d.message || shortJson(d, 80), 90);
    case 'attempt/escalated':
      return truncate(d.signature || shortJson(d, 80), 90);
    case 'context/compacted':
      return `compacted ${d.before_tokens ?? '?'} -> ${d.after_tokens ?? '?'} tokens`;
    case 'error':
      return `${d.code || d.scope || 'error'}: ${truncate(d.message, 80)}`;
    case 'diagnostics/published':
      return `${d.errors ?? 0} error(s), ${d.warnings ?? 0} warning(s)${d.note ? ` — ${truncate(d.note, 60)}` : ''}`;
    case 'diagnostics/required':
      return `${d.errors ?? '?'} error(s) remain — intercept #${d.attempt ?? 1}`;
    case 'diagnostics/unavailable':
      return truncate(d.reason, 90);
    default:
      return shortJson(d, 90);
  }
}

/**
 * Minimal, XSS-safe Markdown rendering for assistant text:
 * fenced code blocks, inline code, bold, headings, list items, paragraphs.
 * Everything is HTML-escaped first; only a small fixed set of tags is emitted.
 */
export function renderMarkdown(text) {
  const src = String(text ?? '').replace(/\r\n?/g, '\n');
  const parts = [];
  const fence = /```([\w+-]*)\n?([\s\S]*?)(?:```|$)/g;
  let last = 0;
  let m;
  while ((m = fence.exec(src)) !== null) {
    if (m.index > last) parts.push({ kind: 'text', value: src.slice(last, m.index) });
    const open = src.slice(m.index, m.index + 3 + m[1].length + 1);
    const closed = src.slice(m.index + m[0].length - 3, m.index + m[0].length) === '```';
    if (!closed) {
      // Streaming: an unterminated fence may actually be inline backticks.
      if (open.includes('\n')) parts.push({ kind: 'code', lang: m[1], value: m[2] });
      else parts.push({ kind: 'text', value: src.slice(m.index) });
      last = src.length;
      break;
    }
    parts.push({ kind: 'code', lang: m[1], value: m[2] });
    last = m.index + m[0].length;
  }
  if (last < src.length) parts.push({ kind: 'text', value: src.slice(last) });

  const out = [];
  for (const part of parts) {
    if (part.kind === 'code') {
      const cls = part.lang ? ` class="lang-${escapeHtml(part.lang)}"` : '';
      out.push(`<pre class="md-code"><code${cls}>${escapeHtml(part.value.replace(/\n$/, ''))}</code></pre>`);
      continue;
    }
    out.push(renderTextBlock(part.value));
  }
  return out.join('');
}

function renderTextBlock(text) {
  const lines = text.split('\n');
  const html = [];
  let para = [];
  let list = null; // 'ul' | 'ol' | null
  const flushPara = () => {
    if (para.length) {
      html.push(`<p>${inline(para.join(' '))}</p>`);
      para = [];
    }
  };
  const closeList = () => {
    if (list) {
      html.push(`</${list}>`);
      list = null;
    }
  };
  for (const raw of lines) {
    const line = raw.replace(/\s+$/, '');
    if (!line.trim()) {
      flushPara();
      closeList();
      continue;
    }
    const h = /^(#{1,4})\s+(.*)$/.exec(line);
    if (h) {
      flushPara();
      closeList();
      const level = h[1].length + 1;
      html.push(`<h${level}>${inline(h[2])}</h${level}>`);
      continue;
    }
    const ul = /^\s*[-*+]\s+(.*)$/.exec(line);
    const ol = /^\s*(\d+)[.)]\s+(.*)$/.exec(line);
    if (ul || ol) {
      flushPara();
      const want = ul ? 'ul' : 'ol';
      if (list !== want) {
        closeList();
        html.push(`<${want}>`);
        list = want;
      }
      html.push(`<li>${inline((ul ? ul[1] : ol[2]))}</li>`);
      continue;
    }
    closeList();
    para.push(line);
  }
  flushPara();
  closeList();
  return html.join('');
}

function inline(text) {
  let s = escapeHtml(text);
  // inline code first, protecting its contents from bold replacement
  const codes = [];
  s = s.replace(/`([^`\n]+)`/g, (_m, c) => {
    codes.push(c);
    return `\u0000${codes.length - 1}\u0000`;
  });
  s = s.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/\u0000(\d+)\u0000/g, (_m, i) => `<code>${codes[Number(i)]}</code>`);
  return s;
}


/**
 * Format diff review notes (Orca-style line-anchored comments) as Markdown
 * suitable for sending back to the agent in the composer.
 * Each note: { path, side: 'new'|'old', line, quote?, body }.
 * Notes with an empty body are ignored.
 */
export function formatReviewNotes(notes) {
  const list = (Array.isArray(notes) ? notes : [])
    .filter((n) => n && String(n.body || '').trim() && n.path && Number.isFinite(Number(n.line)))
    .slice()
    .sort((a, b) => String(a.path).localeCompare(String(b.path)) || Number(a.line) - Number(b.line));
  if (!list.length) return '';
  const lines = ['Review notes on the current diff:', ''];
  for (const n of list) {
    const side = n.side === 'old' ? 'old' : 'new';
    const body = String(n.body).trim().replace(/\r\n/g, '\n').split('\n').join('\n  ');
    lines.push(`- \`${n.path}:${Number(n.line)}\` (${side}): ${body}`);
    const quote = String(n.quote || '').replace(/\r?\n/g, ' ').trim();
    if (quote) lines.push(`  > ${quote.slice(0, 240)}`);
  }
  return lines.join('\n');
}
