// In-browser demo host: a virtual workspace + fake session/trust data so the UI
// can be explored (and Playwright-tested) without the Tauri shell.

const DEMO_ROOT = '/demo/tessera-workspace';

const TEXT_FILES = {
  'README.md':
    '# Tessera Demo Workspace\n\nA tiny sample project used by the desktop walkthrough.\n\n- `src/lib.rs` — sample library\n- `tests/demo.rs` — unit tests\n- `examples/demo.py` — Python script for the Debug panel\n- `docs/demo.docx` — Word document (preview)\n- `decks/roadmap.pptx` — slide deck (preview)\n- `sheets/budget.xlsx` — spreadsheet (preview)\n',
  'examples/demo.py':
    'def add(a, b):\n    total = a + b\n    return total\n\ndef main():\n    x = add(2, 3)\n    print(x)\n',
  'src/lib.rs':
    '//! Sample library for the desktop walkthrough.\n\npub fn add(a: i32, b: i32) -> i32 {\n    let seed = 0;\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn adds() {\n        assert_eq!(add(2, 2), 4);\n    }\n}\n',
  'tests/demo.rs':
    'use demo::add;\n\n#[test]\nfn adds_two_numbers() {\n    assert_eq!(add(1, "2"), 3);\n}\n\n#[test]\nfn adds_negatives() {\n    assert_eq!(add(-1, -2), -3);\n}\n',
  'docs/notes.md':
    '# Release notes\n\n- Planner + verifier gates are on by default.\n- Office documents are generated natively in Rust.\n',
  'decks/roadmap.pptx': '',
  'sheets/budget.xlsx': '',
};

const OFFICE_FILES = new Set(['docs/demo.docx', 'decks/roadmap.pptx', 'sheets/budget.xlsx']);

const OFFICE_VIEWS = {
  'docs/demo.docx': {
    kind: 'docx',
    path: 'docs/demo.docx',
    check: { ok: true, format: 'docx', xml_parts: 7, problems: [], unresolved_placeholders: [] },
    paragraphs: [
      'Quarterly Report',
      'Prepared by Tessera desktop demo',
      'Revenue grew 12% quarter over quarter while churn fell to 3%.',
      'Next quarter: expand the office toolchain with template-driven decks and charts.',
    ],
    tables: [
      [
        ['Metric', 'Q1', 'Q2'],
        ['Revenue', '$1.2M', '$1.34M'],
        ['Churn', '4.1%', '3.0%'],
      ],
    ],
  },
  'decks/roadmap.pptx': {
    kind: 'pptx',
    path: 'decks/roadmap.pptx',
    check: { ok: true, format: 'pptx', xml_parts: 9, problems: [], unresolved_placeholders: [] },
    slides: [
      ['Tessera Roadmap', 'Phase 4 — Desktop UI', 'Phase 5 — Sandbox & policy hardening', 'Phase 6 — MCP, subagents, hooks'],
      ['Desktop highlights', 'Sidecar RPC over stdio', 'Approval modal with four decisions', 'Structural Office previews'],
    ],
  },
  'sheets/budget.xlsx': {
    kind: 'xlsx',
    path: 'sheets/budget.xlsx',
    check: { ok: true, format: 'xlsx', xml_parts: 6, problems: [], unresolved_placeholders: [] },
    sheets: [
      {
        name: 'Budget',
        rows: 4,
        cols: 3,
        cells: [
          ['Item', 'Cost', 'Notes'],
          ['Compute', '420', 'monthly'],
          ['Storage', '85', 'monthly'],
          ['Office licence', '0', 'native OOXML'],
        ],
      },
    ],
  },
};

// --- search + Skills/Plugins catalog (browser mock equivalents of the host APIs) ---

const SKILL_CATALOG = [
  {
    name: 'commit-message',
    description: 'Write a clear conventional commit message from the staged diff.',
    content: '# commit-message\n\nUse when the user asks for a commit message.\n\n1. Read `git diff --staged`.\n2. Summarize the intent in one imperative line (<= 72 chars).\n3. Add a short body explaining the why and the verification you ran.\n',
  },
  {
    name: 'code-review-checklist',
    description: 'Review a change against a concise reliability checklist.',
    content: '# code-review-checklist\n\nCheck: read-before-edit, tests updated, verification evidence, no secrets, no weakened assertions.\n',
  },
  {
    name: 'docx-report',
    description: 'Turn an outline into a polished Word report with office_create.',
    content: '# docx-report\n\nUse `office_create(path, markdown)` to build the docx, then `office_check` to confirm there are no unresolved placeholders.\n',
  },
  {
    name: 'release-notes',
    description: 'Project skill: summarize merged changes into release notes grouped by area.',
    content: '# release-notes\n\nProject skill (from `.tessera/skills/release-notes/SKILL.md`): collect changes, group by area, write docs/notes.md.\n',
  },
];

const PLUGIN_CATALOG = [
  {
    name: 'office-kit',
    version: '0.2.0',
    description: 'Templates and helpers for docx / pptx / xlsx deliverables.',
    author: 'Tessera',
    skills: 2,
    hooks: 1,
    mcp: 0,
    content: '# office-kit 0.2.0\n\nManifest\n- skills: docx-report, slide-outline\n- hooks: post_tool (office_check after office_edit)\n- mcp: (none)\n',
  },
  {
    name: 'git-guard',
    version: '0.1.3',
    description: 'Protects test files and checks risky git commands before they run.',
    author: 'Tessera',
    skills: 1,
    hooks: 2,
    mcp: 0,
    content: '# git-guard 0.1.3\n\nManifest\n- skills: commit-message\n- hooks: pre_tool (block edits to tests/, ask before git push)\n- mcp: (none)\n',
  },
  {
    name: 'mcp-bridge',
    version: '0.1.0',
    description: 'Connect Streamable HTTP MCP servers with OAuth 2.1 and tool-list hot reload.',
    author: 'Community',
    skills: 0,
    hooks: 0,
    mcp: 2,
    content: '# mcp-bridge 0.1.0\n\nManifest\n- mcp: docs (https), linear (https + oauth)\n- skills: (none)\n- hooks: (none)\n',
  },
];

function fuzzyScore(query, target) {
  if (!query) return 1;
  const q = query.toLowerCase();
  const t = target.toLowerCase();
  let qi = 0;
  let streak = 0;
  let score = 0;
  for (let ti = 0; ti < t.length && qi < q.length; ti++) {
    if (t[ti] === q[qi]) {
      qi += 1;
      streak += 1;
      score += 4 + streak * 2;
      if (ti === 0 || '/._- '.includes(t[ti - 1])) score += 6;
    } else {
      streak = 0;
    }
  }
  if (qi < q.length) return 0;
  score -= Math.max(0, t.length - q.length) * 0.05;
  const base = t.split('/').pop();
  if (base.startsWith(q)) score += 12;
  return score;
}

function dirsOf(files) {
  const dirs = new Set();
  for (const path of files) {
    const parts = path.split('/');
    for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
  }
  return dirs;
}


// --- Orca-inspired demo data: workspace symbols, parsed git diff, session hits ---

const DEMO_SYMBOLS = [
  { name: 'add', kind: 'function', path: 'src/lib.rs', line: 3, col: 8 },
  { name: 'tests', kind: 'module', path: 'src/lib.rs', line: 9, col: 5 },
  { name: 'adds', kind: 'function', path: 'src/lib.rs', line: 13, col: 8 },
  { name: 'adds_two_numbers', kind: 'function', path: 'tests/demo.rs', line: 4, col: 4 },
  { name: 'adds_negatives', kind: 'function', path: 'tests/demo.rs', line: 9, col: 4 },
  { name: 'Release notes', kind: 'heading', path: 'docs/notes.md', line: 1, col: 3 },
];

const DEMO_WORKING_DIFF = {
  scope: 'working',
  truncated: false,
  files: [
    {
      path: 'src/lib.rs',
      old_path: null,
      status: 'modified',
      additions: 4,
      deletions: 2,
      hunks: [
        {
          header: '@@ -1,7 +1,8 @@',
          old_start: 1,
          old_lines: 7,
          new_start: 1,
          new_lines: 8,
          lines: [
            { kind: 'ctx', old_line: 1, new_line: 1, text: '//! Sample library for the desktop walkthrough.' },
            { kind: 'ctx', old_line: 2, new_line: 2, text: '' },
            { kind: 'del', old_line: 3, new_line: null, text: 'pub fn add(a: i32, b: i32) -> i32 {' },
            { kind: 'add', old_line: null, new_line: 3, text: 'pub fn add(a: i32, b: i32) -> i32 {' },
            { kind: 'add', old_line: null, new_line: 4, text: '    // keep the sum explicit for debugging' },
            { kind: 'ctx', old_line: 4, new_line: 5, text: '    let seed = 0;' },
            { kind: 'del', old_line: 5, new_line: null, text: '    a + b' },
            { kind: 'add', old_line: null, new_line: 6, text: '    let sum = a + b;' },
            { kind: 'add', old_line: null, new_line: 7, text: '    sum' },
            { kind: 'ctx', old_line: 6, new_line: 8, text: '}' },
          ],
        },
      ],
    },
    {
      path: 'docs/notes.md',
      old_path: null,
      status: 'modified',
      additions: 2,
      deletions: 1,
      hunks: [
        {
          header: '@@ -1,4 +1,5 @@',
          old_start: 1,
          old_lines: 4,
          new_start: 1,
          new_lines: 5,
          lines: [
            { kind: 'ctx', old_line: 1, new_line: 1, text: '# Release notes' },
            { kind: 'ctx', old_line: 2, new_line: 2, text: '' },
            { kind: 'del', old_line: 3, new_line: null, text: '- Planner + verifier gates are on by default.' },
            { kind: 'add', old_line: null, new_line: 3, text: '- Planner + verifier gates are on by default.' },
            { kind: 'add', old_line: null, new_line: 4, text: '- Review notes on diff lines can be sent back to the agent.' },
            { kind: 'ctx', old_line: 4, new_line: 5, text: '- Office documents are generated natively in Rust.' },
          ],
        },
      ],
    },
  ],
};

const DEMO_WORKTREE_DIFF = {
  scope: 'working',
  truncated: false,
  files: [
    {
      path: 'docs/notes.md',
      old_path: null,
      status: 'modified',
      additions: 1,
      deletions: 0,
      hunks: [
        {
          header: '@@ -3,4 +3,5 @@',
          old_start: 3,
          old_lines: 4,
          new_start: 3,
          new_lines: 5,
          lines: [
            { kind: 'ctx', old_line: 3, new_line: 3, text: '- Planner + verifier gates are on by default.' },
            { kind: 'add', old_line: null, new_line: 4, text: '- Task worktree change: summarized the demo workspace for the release brief.' },
            { kind: 'ctx', old_line: 4, new_line: 5, text: '- Office documents are generated natively in Rust.' },
            { kind: 'ctx', old_line: 5, new_line: 6, text: '' },
          ],
        },
      ],
    },
  ],
};

const DEMO_STAGED_DIFF = { scope: 'staged', truncated: false, files: [] };
const DEMO_BRANCH_DIFF = { scope: 'branch', truncated: false, files: [] };

const DEMO_SESSION_HITS = [
  { session_id: 'ses_demo_a1b2c3', seq: 7, kind: 'user', snippet: 'Run the tests and verify the result' },
  { session_id: 'ses_demo_a1b2c3', seq: 14, kind: 'assistant', snippet: 'Ran cargo test — 3 passed, 0 failed. Verified the change to src/lib.rs.' },
  { session_id: 'ses_demo_a1b2c3', seq: 15, kind: 'tool', snippet: 'shell: cargo test --all (exit 0)' },
  { session_id: 'ses_demo_d4e5f6', seq: 3, kind: 'user', snippet: 'Summarize what this workspace contains.' },
  { session_id: 'ses_demo_d4e5f6', seq: 9, kind: 'assistant', snippet: 'The workspace has a small Rust library in src/lib.rs, tests in tests/demo.rs, and office documents.' },
  { session_id: 'ses_demo_d4e5f6', seq: 11, kind: 'tool', snippet: 'read: README.md (ok)' },
];

function cloneJson(v) {
  return JSON.parse(JSON.stringify(v));
}

export function createBrowserHost() {
  let root = DEMO_ROOT;
  let trusted = false;
  // Provider profiles (Settings → 模型与 API) in the browser mock: kept in memory and
  // persisted to localStorage so the form survives a reload. Keys are never shown raw
  // (same public view contract as the Rust host's providers_list).
  let providers = [];
  try {
    const raw = typeof localStorage !== 'undefined' ? localStorage.getItem('tessera.browser.providers.v1') : null;
    const parsed = raw ? JSON.parse(raw) : [];
    if (Array.isArray(parsed)) providers = parsed.filter((p) => p && p.id && p.name && p.base_url);
  } catch {
    providers = [];
  }
  const persistProviders = () => {
    try {
      if (typeof localStorage !== 'undefined') localStorage.setItem('tessera.browser.providers.v1', JSON.stringify(providers));
    } catch {
      /* ignore quota / privacy mode */
    }
  };
  const maskKey = (key) => {
    const k = String(key || '').trim();
    if (!k) return '';
    if (k.length <= 8) return '••••';
    return `${k.slice(0, 3)}…${k.slice(-4)}`;
  };
  const publicProfile = (p) => ({
    id: p.id,
    name: p.name,
    note: p.note || '',
    website: p.website || '',
    kind: p.kind,
    base_url: p.base_url,
    auth: p.auth,
    model: p.model || '',
    has_key: Boolean(String(p.api_key || '').trim()),
    key_hint: maskKey(p.api_key),
  });
  const normKind = (k) => {
    const v = String(k || '').trim().toLowerCase();
    if (v === 'anthropic' || v === 'claude' || v === 'anthropic-messages') return 'anthropic';
    if (v === '' || v === 'openai' || v === 'openai-compatible' || v === 'openai_compatible') return 'openai';
    throw new Error(`unknown provider kind \`${k}\` (use openai | anthropic)`);
  };
  const normAuth = (kind, a) => (kind === 'anthropic' ? (String(a || '').trim().toLowerCase() === 'bearer' ? 'bearer' : 'x-api-key') : 'bearer');
  const checkBaseUrl = (u) => {
    const base = String(u || '').trim().replace(/\/+$/, '');
    if (!base) throw new Error('base URL is required');
    if (!/^https?:\/\//i.test(base)) throw new Error('base URL must start with http:// or https://');
    if (/[\s\u0000-\u001f]/.test(base)) throw new Error('base URL must not contain whitespace or control characters');
    return base;
  };
  let sessions = [
    {
      session: 'ses_demo_a1b2c3',
      events: 24,
      last_seq: 24,
      last_outcome: 'finished',
      created_at: new Date(Date.now() - 3600_000).toISOString(),
      model: 'mock-agent',
      provider: 'mock',
      first_prompt: 'Run the tests and verify the result',
    },
    {
      session: 'ses_demo_d4e5f6',
      events: 11,
      last_seq: 11,
      last_outcome: 'finished',
      created_at: new Date(Date.now() - 7200_000).toISOString(),
      model: 'mock-agent',
      provider: 'mock',
      first_prompt: 'Summarize what this workspace contains.',
    },
  ];
  let files = { ...TEXT_FILES };
  for (const p of OFFICE_FILES) files[p] = '';
  let branchCounter = 0;
  // Skills / plugins state (in-memory; install/remove/enable mutate it).
  const installedSkills = new Map([['commit-message', { installed: true }]]);
  const projectSkills = new Set(['release-notes']);
  const installedPlugins = new Map([['office-kit', { enabled: true, path: 'plugins/office-kit' }]]);

  function skillEntry(name) {
    return SKILL_CATALOG.find((s) => s.name === name) || null;
  }
  function pluginEntry(name) {
    return PLUGIN_CATALOG.find((p) => p.name === name) || null;
  }
  function catalogSkill(entry) {
    const isProject = projectSkills.has(entry.name);
    const installed = isProject || installedSkills.has(entry.name);
    const source = isProject ? 'project' : installed ? 'installed' : 'builtin';
    const origin = isProject ? 'workspace' : installed ? 'user' : 'bundled';
    return { name: entry.name, description: entry.description, source, installed, origin, content: entry.content };
  }
  function catalogPlugin(entry) {
    const inst = installedPlugins.get(entry.name);
    return {
      name: entry.name,
      version: entry.version,
      description: entry.description,
      author: entry.author,
      source: inst ? 'installed' : 'builtin',
      installed: !!inst,
      enabled: inst ? !!inst.enabled : false,
      skills: entry.skills,
      hooks: entry.hooks,
      mcp: entry.mcp,
      content: entry.content,
      path: inst ? inst.path : undefined,
    };
  }
  function nameFromArgs(args = {}) {
    if (args.name) return String(args.name).trim();
    const src = args.path || args.url || '';
    if (!src) return '';
    const base = String(src).replace(/[\\/]+$/, '').split(/[\\/]/).pop() || '';
    return base.replace(/\.git$/, '').replace(/^tessera-(skill|plugin)-/, '');
  }

  function relAll() {
    return Object.keys(files);
  }

  // --- debug adapter mock (in-page DAP state machine keyed to examples/demo.py) --
  // Mirrors the host `debug_launch` / `debug_action` / `debug_set_breakpoints` /
  // `debug_state` contract (multi-session + conditional breakpoints):
  // launch adds a session (`dbg_N`) and makes it active; a session stops at its
  // first verified breakpoint on the program (else on entry when stop_on_entry,
  // else runs to exit); next/step_in/step_out advance the current line;
  // continue exits with code 0; eval returns `a*b` → "6".
  let debugSessions = [];
  let debugActiveId = null;
  let debugNextId = 0;

  function debugNormPath(p) {
    let s = String(p || '').trim().replace(/\\/g, '/');
    if (s.startsWith('./')) s = s.slice(2);
    if (s.startsWith(`${root}/`)) s = s.slice(root.length + 1);
    if (s.startsWith(`${DEMO_ROOT}/`)) s = s.slice(DEMO_ROOT.length + 1);
    return s;
  }
  function debugNormCondition(c) {
    return String(c ?? '')
      .replace(/[\r\n]+/g, ' ')
      .trim()
      .slice(0, 500);
  }
  function debugFrames(s) {
    const path = s.program;
    if (s.line <= 4) {
      return [
        { id: 2, name: 'add', path, line: s.line, column: 5 },
        { id: 1, name: 'main', path, line: 6, column: 5 },
      ];
    }
    return [{ id: 1, name: 'main', path, line: s.line, column: 5 }];
  }
  function debugLocals(s, frameId) {
    if (frameId === 1 && s.line <= 4) return [{ name: 'x', value: '5', type: 'int' }];
    if (s.line <= 4) {
      const out = [
        { name: 'a', value: '2', type: 'int' },
        { name: 'b', value: '3', type: 'int' },
      ];
      if (s.line >= 3) out.push({ name: 'total', value: '5', type: 'int' });
      return out;
    }
    return [{ name: 'x', value: '5', type: 'int' }];
  }
  function debugStoppedPayload(s, reason) {
    const frames = debugFrames(s);
    const locals = debugLocals(s);
    const top = frames[0];
    const description =
      reason === 'breakpoint'
        ? `Breakpoint at ${s.program}:${top.line}`
        : reason === 'entry'
          ? 'Paused on entry'
          : reason === 'pause'
            ? 'Paused'
            : 'Step completed';
    return { reason, thread_id: 1, description, text: null, frame: top, frames, locals };
  }
  function debugBpSummary(s) {
    return cloneJson({ verified: s.bpVerified, total: s.breakpoints.length, items: s.breakpoints });
  }
  function debugSessionSummary(s) {
    return {
      session_id: s.id,
      adapter: s.adapter,
      program: s.program,
      state: s.state,
      running: s.state !== 'exited',
    };
  }
  function debugSessionsSummary() {
    return debugSessions.map(debugSessionSummary);
  }
  function debugFindSession(id) {
    return debugSessions.find((x) => x.id === id) || null;
  }
  function debugActiveSession() {
    return debugActiveId ? debugFindSession(debugActiveId) : null;
  }
  function debugTargetSession(targetId) {
    const id = targetId || debugActiveId;
    if (!id) throw new Error('no active debug session');
    const s = debugFindSession(id);
    if (!s) throw new Error(`unknown debug session \`${id}\``);
    return s;
  }
  function debugSessionExtra(s) {
    return { session_id: s.id, active_id: debugActiveId, sessions: debugSessionsSummary() };
  }
  function debugBuildBps(list, prog) {
    return (Array.isArray(list) ? list : [])
      .map((b) => ({
        path: debugNormPath(b && b.path),
        line: Number(b && b.line) || 0,
        condition: debugNormCondition(b && b.condition),
      }))
      .filter((b) => b.path && b.line > 0)
      .map((b) => {
        const item = {
          path: b.path,
          line: b.line,
          verified: b.path === prog || Object.prototype.hasOwnProperty.call(files, b.path),
        };
        if (b.condition) item.condition = b.condition;
        return item;
      });
  }
  function debugApplyBps(s, list) {
    const bps = debugBuildBps(list, s.program);
    s.breakpoints = bps;
    s.bpVerified = bps.filter((b) => b.verified).length;
  }
  function debugStateView() {
    const summaries = debugSessionsSummary();
    const s = debugActiveSession();
    if (!s) {
      return {
        running: false,
        state: 'idle',
        adapter: null,
        program: null,
        breakpoints: { verified: 0, total: 0, items: [] },
        stopped: null,
        exited: null,
        session_id: null,
        active_id: null,
        sessions: summaries,
        frames: [],
        locals: [],
      };
    }
    return {
      running: s.state !== 'exited',
      state: s.state,
      adapter: s.adapter,
      program: s.program,
      breakpoints: debugBpSummary(s),
      stopped: s.stopped ? cloneJson(s.stopped) : null,
      exited: s.exited ? cloneJson(s.exited) : null,
      session_id: s.id,
      active_id: debugActiveId,
      sessions: summaries,
      frames: s.stopped ? cloneJson(s.stopped.frames || []) : [],
      locals: s.stopped ? cloneJson(s.stopped.locals || []) : [],
    };
  }
  function debugExit(s, code) {
    s.state = 'exited';
    s.stopped = null;
    s.line = 0;
    s.exited = { detail: `program exited with code ${code}`, code };
    return {
      running: false,
      state: 'exited',
      exited: cloneJson(s.exited),
      ...debugSessionExtra(s),
    };
  }

  // --- terminal mock (persistent pseudo-shell; mirrors the host terminal_* contract) ---
  let termMock = { running: false, id: 0, shell: 'powershell', cwd: '', output: '', seq: 0, exit_code: null };
  function termView() {
    return cloneJson(termMock);
  }

  return {
    kind: 'browser',
    async appInfo() {
      return {
        name: 'Tessera',
        version: '0.1.0',
        host: 'browser-mock',
        platform: 'web',
        arch: 'wasm',
        tessera_bin: '(mock — running in a plain browser)',
        tessera_bin_error: null,
        soffice: null,
      };
    },
    async setRoot(path) {
      root = String(path || '').trim() || DEMO_ROOT;
      return { root };
    },
    async getRoot() {
      return root;
    },
    async list(path) {
      const rel = String(path || '').replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
      const prefix = rel ? `${rel}/` : '';
      const dirs = dirsOf(relAll());
      const entries = [];
      const seen = new Set();
      for (const p of relAll()) {
        if (!p.startsWith(prefix)) continue;
        const rest = p.slice(prefix.length);
        const seg = rest.split('/')[0];
        if (!seg || seen.has(seg)) continue;
        seen.add(seg);
        const isDir = rest.includes('/');
        if (isDir && rel && `${prefix}${seg}` === rel) continue;
        // Only direct children of `rel`.
        if (rel && `${prefix}${seg}`.split('/').length !== rel.split('/').length + 1) continue;
        entries.push({
          name: seg,
          path: rel ? `${rel}/${seg}` : seg,
          is_dir: isDir,
          size: isDir ? 0 : (files[rel ? `${rel}/${seg}` : seg] || '').length,
        });
      }
      // Include office files that are listed even though not in TEXT_FILES.
      for (const p of OFFICE_FILES) {
        if (!p.startsWith(prefix)) continue;
        const rest = p.slice(prefix.length);
        const seg = rest.split('/')[0];
        if (!seg || seen.has(seg)) continue;
        seen.add(seg);
        const isDir = rest.includes('/');
        entries.push({ name: seg, path: rel ? `${rel}/${seg}` : seg, is_dir: isDir, size: isDir ? 0 : 42000 });
      }
      entries.sort((a, b) => (b.is_dir ? 1 : 0) - (a.is_dir ? 1 : 0) || a.name.localeCompare(b.name));
      return entries;
    },
    async read(path) {
      if (OFFICE_FILES.has(path)) throw new Error(`${path} is a binary office file — preview it instead`);
      if (!(path in files)) throw new Error(`no such file: ${path}`);
      const content = files[path];
      return { path, content, size: content.length, truncated: false };
    },
    async write(path, content) {
      files[path] = String(content);
      return { path, bytes: content.length };
    },
    async officePreview(path) {
      if (!OFFICE_VIEWS[path]) throw new Error(`no office preview for ${path}`);
      if (/\.(docm|pptm|xlsm)$/i.test(path)) throw new Error('macro-enabled files are rejected');
      return OFFICE_VIEWS[path];
    },
    async sessionsList() {
      return sessions.map((s) => ({ ...s }));
    },
    async sessionBranch(session, upto, mode) {
      branchCounter += 1;
      const n = Number(upto) || 0;
      const label = mode === 'rewind' ? 'rewound' : 'forked';
      const newId = `ses_${label.slice(0, 4)}_${n}_${branchCounter}`;
      sessions = [
        {
          session: newId,
          events: n,
          last_seq: n,
          last_outcome: 'finished',
          created_at: new Date().toISOString(),
          model: 'mock-agent',
          provider: 'mock',
          first_prompt: `(${label} from ${session} up to seq ${n})`,
        },
        ...sessions,
      ];
      return {
        action: label,
        from: session,
        session: newId,
        events: n,
        upto_seq: n,
        path: `${root}/.tessera/sessions/${newId}/events.jsonl`,
      };
    },
    async trustStatus() {
      return {
        root,
        config_dir: '(browser mock — no config files are read or written)',
        user_config_path: '(browser mock)',
        project_config_path: `${root}/.tessera/config.toml`,
        trusted,
        project_config_loaded: trusted,
        warnings: [],
        effective: {
          provider: 'mock',
          model: 'mock-agent',
          planner_model: null,
          verifier_model: null,
          policy_mode: 'workspace-write',
          context_window: null,
          plan_first: true,
          no_verify: false,
          scope_allow: null,
          verify_commands: ['cargo test'],
          lsp_enabled: true,
        },
      };
    },
    async trustSet(next) {
      trusted = Boolean(next);
      return this.trustStatus();
    },
    async providerBalance() {
      return {
        provider: 'mock',
        base_url: '(browser mock — no real provider account)',
        supported: false,
        available: null,
        balances: [],
        error:
          'Browser mock has no provider account. In the desktop host or CLI, `tessera balance` queries DeepSeek with TESSERA_API_KEY / DEEPSEEK_API_KEY.',
        transient: false,
      };
    },
    // --- provider profiles (mirrors the host's providers_* commands) ------------
    async providersList() {
      return { profiles: providers.map(publicProfile), path: '(browser mock — localStorage)' };
    },
    async providersSave(profile) {
      const d = profile || {};
      const name = String(d.name || '').trim();
      if (!name) throw new Error('name is required');
      const kind = normKind(d.kind);
      const base_url = checkBaseUrl(d.base_url);
      const auth = normAuth(kind, d.auth);
      const idIn = String(d.id || '').trim();
      const existing = providers.find((p) => p.id === idIn);
      const id = existing ? idIn : `prv_mock_${Math.random().toString(36).slice(2, 8)}`;
      const api_key = String(d.api_key || '').trim() || (existing ? existing.api_key : '');
      const website = String(d.website || '').trim();
      const next = {
        id,
        name,
        note: String(d.note || '').trim(),
        website: website && !/^https?:\/\//i.test(website) ? `https://${website}` : website,
        kind,
        base_url,
        api_key,
        auth,
        model: String(d.model || '').trim(),
      };
      providers = existing ? providers.map((p) => (p.id === id ? next : p)) : [...providers, next];
      persistProviders();
      return { profiles: providers.map(publicProfile), saved_id: id };
    },
    async providersDelete(id) {
      const before = providers.length;
      providers = providers.filter((p) => p.id !== String(id || '').trim());
      if (providers.length === before) throw new Error(`provider profile \`${id}\` not found`);
      persistProviders();
      return { profiles: providers.map(publicProfile) };
    },
    async providersFetchModels(args) {
      const a = args || {};
      const kind = normKind(a.kind);
      checkBaseUrl(a.base_url);
      let key = String(a.api_key || '').trim();
      if (!key && a.id) {
        const found = providers.find((p) => p.id === String(a.id));
        key = found ? found.api_key : '';
      }
      if (!key) throw new Error('missing API key: enter the key first (or save it with the profile)');
      await new Promise((r) => setTimeout(r, 250));
      if (/fail|invalid|offline/i.test(String(a.base_url || ''))) {
        throw new Error('mock: could not reach the endpoint (HTTP 401: invalid api key)');
      }
      const models =
        kind === 'anthropic'
          ? [
              { id: 'claude-sonnet-4-5', display_name: 'Claude Sonnet 4.5' },
              { id: 'claude-opus-5-6', display_name: 'Claude Opus 5.6' },
              { id: 'claude-haiku-5-5', display_name: 'Claude Haiku 5.5' },
            ]
          : [
              { id: 'deepseek-flash' },
              { id: 'deepseek-v4-pro' },
              { id: 'gpt-4o-mini' },
              { id: 'gpt-6.3-astra' },
            ];
      return { kind, base_url: String(a.base_url || '').trim().replace(/\/+$/, ''), models };
    },
    // Native title bar tint is a no-op in the browser mock.
    async setWindowTheme(theme) {
      return { ok: true, theme: String(theme || '') };
    },
    // --- fast search -----------------------------------------------------------
    async search_files({ query = '', limit = 50 } = {}) {
      const q = String(query || '').trim();
      const max = Math.max(1, Math.min(500, Number(limit) || 50));
      const all = relAll();
      const scored = [];
      for (const path of all) {
        if (!q) {
          scored.push({ path, score: 0 });
          continue;
        }
        const sc = fuzzyScore(q, path);
        if (sc > 0) scored.push({ path, score: Number(sc.toFixed(2)) });
      }
      scored.sort((a, b) => (b.score - a.score) || a.path.localeCompare(b.path));
      return { files: scored.slice(0, max), indexed: all.length };
    },
    async search_content({ query = '', case_sensitive = false, regex = false, max_results = 100 } = {}) {
      const q = String(query || '');
      if (!q.trim()) return { matches: [], truncated: false, files_scanned: 0 };
      let re;
      try {
        const pattern = regex ? q : q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        re = new RegExp(pattern, case_sensitive ? 'g' : 'gi');
      } catch (e) {
        throw new Error(`invalid regex: ${(e && e.message) || e}`);
      }
      const max = Math.max(1, Math.min(1000, Number(max_results) || 100));
      const matches = [];
      let truncated = false;
      let files_scanned = 0;
      for (const path of relAll()) {
        if (OFFICE_FILES.has(path)) continue;
        const content = files[path] || '';
        if (!content) continue;
        files_scanned += 1;
        const lines = content.split('\n');
        for (let li = 0; li < lines.length; li++) {
          const line = lines[li];
          re.lastIndex = 0;
          const m = re.exec(line);
          if (!m) continue;
          if (matches.length >= max) {
            truncated = true;
            break;
          }
          matches.push({
            path,
            line: li + 1,
            col: m.index + 1,
            preview: line.trim().slice(0, 240),
          });
        }
        if (truncated) break;
      }
      return { matches, truncated, files_scanned };
    },
    // --- skills ----------------------------------------------------------------
    async skills_list() {
      const skills = [];
      for (const name of installedSkills.keys()) {
        const e = skillEntry(name);
        skills.push({ name, description: e ? e.description : '', path: `skills/${name}/SKILL.md`, source: 'global', origin: 'user' });
      }
      for (const name of projectSkills) {
        const e = skillEntry(name);
        skills.push({ name, description: e ? e.description : '', path: `${root}/.tessera/skills/${name}/SKILL.md`, source: 'project', origin: 'workspace' });
      }
      return { skills };
    },
    async skills_search({ query = '' } = {}) {
      const q = String(query || '').trim().toLowerCase();
      const results = SKILL_CATALOG.map(catalogSkill).filter(
        (s) => !q || s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q),
      );
      return { results };
    },
    async skills_install(args = {}) {
      const name = nameFromArgs(args);
      if (!name) throw new Error('skills_install needs a name, path or url');
      const e = skillEntry(name);
      installedSkills.set(name, { installed: true });
      return { installed: { name, description: e ? e.description : '', path: `skills/${name}/SKILL.md` } };
    },
    async skills_remove({ name }) {
      const n = String(name || '');
      if (projectSkills.delete(n)) return { removed: true };
      if (installedSkills.delete(n)) return { removed: true };
      throw new Error(`skill \`${n}\` is not installed`);
    },
    // --- plugins ---------------------------------------------------------------
    async plugins_list() {
      const plugins = [];
      for (const [name, inst] of installedPlugins) {
        const e = pluginEntry(name) || { version: '0.1.0', description: '', author: '', skills: 0, hooks: 0, mcp: 0 };
        plugins.push({
          name,
          version: e.version,
          description: e.description,
          author: e.author,
          source: 'installed',
          path: inst.path,
          enabled: !!inst.enabled,
          skills: e.skills,
          hooks: e.hooks,
          mcp: e.mcp,
        });
      }
      return { plugins };
    },
    async plugins_search({ query = '' } = {}) {
      const q = String(query || '').trim().toLowerCase();
      const results = PLUGIN_CATALOG.map(catalogPlugin).filter(
        (p) =>
          !q ||
          p.name.toLowerCase().includes(q) ||
          p.description.toLowerCase().includes(q) ||
          String(p.author || '').toLowerCase().includes(q),
      );
      return { results };
    },
    async plugins_install(args = {}) {
      const name = nameFromArgs(args);
      if (!name) throw new Error('plugins_install needs a name, path or url');
      const e = pluginEntry(name);
      const path = args.path || `plugins/${name}`;
      installedPlugins.set(name, { enabled: true, path });
      return {
        installed: {
          name,
          version: e ? e.version : '0.1.0',
          description: e ? e.description : '',
          path,
          enabled: true,
        },
      };
    },
    async plugins_remove({ name }) {
      const n = String(name || '');
      if (!installedPlugins.delete(n)) throw new Error(`plugin \`${n}\` is not installed`);
      return { removed: true };
    },
    async plugins_set_enabled({ name, enabled }) {
      const n = String(name || '');
      const inst = installedPlugins.get(n);
      if (!inst) throw new Error(`plugin \`${n}\` is not installed`);
      inst.enabled = !!enabled;
      const e = pluginEntry(n) || { version: '0.1.0', description: '', author: '', skills: 0, hooks: 0, mcp: 0 };
      return {
        plugin: {
          name: n,
          version: e.version,
          description: e.description,
          author: e.author,
          source: 'installed',
          path: inst.path,
          enabled: inst.enabled,
          skills: e.skills,
          hooks: e.hooks,
          mcp: e.mcp,
        },
      };
    },
    // --- Orca-inspired: symbols, git diff, session search --------------------
    async search_symbols({ query = '', limit = 50 } = {}) {
      const q = String(query || '').trim();
      const max = Math.max(1, Math.min(500, Number(limit) || 50));
      const scored = [];
      for (const sym of DEMO_SYMBOLS) {
        if (!q) {
          scored.push({ ...sym, score: 1 });
          continue;
        }
        const sc = fuzzyScore(q, sym.name);
        if (sc > 0) scored.push({ ...sym, score: Number(sc.toFixed(2)) });
      }
      scored.sort((a, b) => (b.score - a.score) || a.name.localeCompare(b.name) || a.path.localeCompare(b.path) || a.line - b.line);
      return { symbols: scored.slice(0, max), indexed: DEMO_SYMBOLS.length };
    },
    async git_diff({ scope = 'working', root = null } = {}) {
      const sc = ['working', 'staged', 'branch'].includes(scope) ? scope : 'working';
      if (sc === 'staged') return cloneJson(DEMO_STAGED_DIFF);
      if (sc === 'branch') return cloneJson(DEMO_BRANCH_DIFF);
      if (root) return cloneJson(DEMO_WORKTREE_DIFF);
      return cloneJson(DEMO_WORKING_DIFF);
    },
    async sessions_search({ query = '', limit = 50 } = {}) {
      const tokens = String(query || '').trim().toLowerCase().split(/\s+/).filter(Boolean);
      const max = Math.max(1, Math.min(500, Number(limit) || 50));
      if (!tokens.length) return { hits: [] };
      const hits = DEMO_SESSION_HITS.filter((h) => tokens.every((t) => h.snippet.toLowerCase().includes(t))).slice(0, max);
      return { hits: cloneJson(hits) };
    },
    // --- debug adapter (mock DAP; contract matches the Rust host commands) ----
    async debug_launch({ program, args = [], cwd = null, adapter = null, breakpoints = [], stop_on_entry = false } = {}) {
      const raw = String(program || '').trim();
      if (!raw) throw new Error('program is required');
      const prog = debugNormPath(raw);
      const adapterText = String(adapter || '').trim().toLowerCase();
      const adapterId = adapterText.includes('debugpy')
        ? 'debugpy'
        : adapterText.includes('lldb-dap')
          ? 'lldb-dap'
          : 'mock-dap';
      const bps = debugBuildBps(breakpoints, prog);
      const bpSummary = { verified: bps.filter((b) => b.verified).length, total: bps.length, items: bps };
      const firstBp = bps.find((b) => b.verified && b.path === prog);
      let line = 0;
      let reason = null;
      if (firstBp) {
        line = Math.min(7, Math.max(1, firstBp.line));
        reason = 'breakpoint';
      } else if (stop_on_entry) {
        line = 1;
        reason = 'entry';
      }
      const id = `dbg_${++debugNextId}`;
      const s = {
        id,
        adapter: adapterId,
        program: prog,
        args: Array.isArray(args) ? args.map(String) : [],
        cwd: cwd ? debugNormPath(cwd) : null,
        breakpoints: bps,
        bpVerified: bpSummary.verified,
        state: reason ? 'stopped' : 'exited',
        line,
        stopped: null,
        exited: null,
      };
      debugSessions.push(s);
      debugActiveId = id;
      if (!reason) {
        // No breakpoint and not stopping on entry: the program runs to completion.
        s.exited = { detail: 'program exited with code 0', code: 0 };
        return {
          running: false,
          state: 'exited',
          adapter: adapterId,
          program: prog,
          breakpoints: cloneJson(bpSummary),
          exited: cloneJson(s.exited),
          ...debugSessionExtra(s),
        };
      }
      s.stopped = debugStoppedPayload(s, reason);
      return {
        running: true,
        state: 'stopped',
        adapter: adapterId,
        program: prog,
        breakpoints: cloneJson(bpSummary),
        stopped: cloneJson(s.stopped),
        ...debugSessionExtra(s),
      };
    },
    async debug_action({ action, expression, frame_id, thread_id, timeout_ms, session_id } = {}) {
      const act = String(action || '').trim();
      if (act === 'status') return debugStateView();
      if (act === 'select') {
        const id = String(session_id || '').trim();
        if (!id) throw new Error('session_id is required');
        if (!debugFindSession(id)) throw new Error(`unknown debug session \`${id}\``);
        debugActiveId = id;
        return debugStateView();
      }
      if (act === 'terminate') {
        const id = session_id || debugActiveId;
        if (!id) throw new Error('no active debug session');
        const idx = debugSessions.findIndex((x) => x.id === id);
        if (idx < 0) throw new Error(`unknown debug session \`${id}\``);
        debugSessions.splice(idx, 1);
        if (debugActiveId === id) debugActiveId = debugSessions.length ? debugSessions[debugSessions.length - 1].id : null;
        return { ...debugStateView(), terminated: id };
      }
      const s = debugTargetSession(session_id);
      if (act === 'threads') return { threads: [{ id: 1, name: 'main' }] };
      if (act === 'stack') {
        if (s.state !== 'stopped') throw new Error(`cannot read the call stack while the debuggee is ${s.state}; pause or stop it first`);
        return { frames: cloneJson(debugFrames(s)), thread_id: 1 };
      }
      if (act === 'locals') {
        if (s.state !== 'stopped') throw new Error(`cannot read variables while the debuggee is ${s.state}; pause or stop it first`);
        const fid = Number(frame_id) || null;
        return { locals: cloneJson(debugLocals(s, fid)), frame_id: fid || 2 };
      }
      if (act === 'eval') {
        const expr = String(expression || '').trim();
        if (!expr) throw new Error('expression is required');
        const fid = Number(frame_id) || null;
        const locals = s.state === 'stopped' ? debugLocals(s, fid) : [];
        const hit = locals.find((l) => l.name === expr);
        const result = expr === 'a*b' ? '6' : hit ? hit.value : `mock:${expr}`;
        return { expression: expr, result };
      }
      if (['continue', 'next', 'step_in', 'step_out', 'pause'].includes(act)) {
        if (s.state === 'exited') throw new Error('the debuggee has exited; launch the program again');
        if (act === 'pause') throw new Error('cannot pause: the program is already stopped');
        if (s.state !== 'stopped') throw new Error(`cannot ${act}: the program is running`);
        if (act === 'continue') return debugExit(s, 0);
        let next = s.line + 1;
        if (act === 'step_in' && s.line === 6) next = 1; // step into add(2, 3)
        else if (act === 'step_out') next = s.line <= 4 ? 6 : s.line + 1; // leave add -> main
        if (next > 7) return debugExit(s, 0);
        s.line = next;
        s.stopped = debugStoppedPayload(s, 'step');
        return { running: true, state: 'stopped', stopped: cloneJson(s.stopped), ...debugSessionExtra(s) };
      }
      throw new Error(`unknown debug action \`${act}\` (expected continue|next|step_in|step_out|pause|stack|locals|eval|threads|terminate|select|status)`);
    },
    async debug_state() {
      return debugStateView();
    },
    async debug_set_breakpoints({ breakpoints = [], session_id } = {}) {
      if (!debugSessions.length) throw new Error('no active debug session');
      const s = debugTargetSession(session_id);
      debugApplyBps(s, breakpoints);
      return debugStateView();
    },
    // --- terminal mock (persistent pseudo-shell) --------------------------------
    async terminal_start({ shell, cwd } = {}) {
      const sh = String(shell || 'powershell').trim().toLowerCase() === 'cmd' ? 'cmd' : 'powershell';
      termMock = {
        running: true,
        id: termMock.id + 1,
        shell: sh,
        cwd: String(cwd || root),
        output: '',
        seq: 0,
        exit_code: null,
      };
      return termView();
    },
    async terminal_write({ data } = {}) {
      if (!termMock.running) throw new Error('terminal is not running');
      const lines = String(data ?? '')
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter(Boolean);
      for (const line of lines) {
        termMock.output += `> ${line}\n`;
        termMock.seq += 1;
        const low = line.toLowerCase();
        if (low === 'exit' || low.startsWith('exit ')) {
          const code = Number(line.split(/\s+/)[1]);
          termMock.running = false;
          termMock.exit_code = Number.isFinite(code) ? code : 0;
          break;
        }
        const m = /^echo\s+(.*)$/i.exec(line);
        if (m) termMock.output += `${m[1]}\n`;
        else if (low === 'pwd') termMock.output += `${termMock.cwd}\n`;
        else if (low === 'clear' || low === 'cls') termMock.output = '';
        else termMock.output += `mock-shell: ${line}: command not found\n`;
        termMock.seq += 1;
      }
      return termView();
    },
    async terminal_state() {
      return termView();
    },
    async terminal_stop() {
      termMock.running = false;
      termMock.seq += 1;
      return termView();
    },
    async terminal_clear() {
      termMock.output = '';
      termMock.seq += 1;
      return termView();
    },
  };
}
