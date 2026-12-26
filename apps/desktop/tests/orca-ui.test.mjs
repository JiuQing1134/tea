import test from 'node:test';
import assert from 'node:assert/strict';
import { formatReviewNotes } from '../dist/js/format.js';
import { createBrowserHost } from '../dist/js/host-browser.js';
import { createTauriHost } from '../dist/js/host-tauri.js';
import { MockTransport } from '../dist/js/mock-transport.js';
import { RpcClient } from '../dist/js/rpc-client.js';

const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(fn, label = 'condition', timeout = 4000) {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    if (fn()) return;
    await wait(5);
  }
  throw new Error(`timeout waiting for ${label}`);
}

test('formatReviewNotes renders Orca-style markdown sorted by path/line and skips empty bodies', () => {
  const notes = [
    { id: 'n2', path: 'src/lib.rs', side: 'new', line: 6, quote: '    let sum = a + b;', body: 'Use checked_add to avoid overflow.' },
    { id: 'n1', path: 'docs/notes.md', side: 'old', line: 3, quote: 'old line', body: 'Keep this line as it was.\nSecond line.' },
    { id: 'n3', path: 'README.md', side: 'new', line: 1, quote: 'x', body: '   ' },
    { id: 'n4', path: 'src/lib.rs', side: 'new', line: 4, quote: '', body: 'Drop the debug comment.' },
  ];
  const md = formatReviewNotes(notes);
  assert.equal(
    md,
    [
      'Review notes on the current diff:',
      '',
      '- `docs/notes.md:3` (old): Keep this line as it was.',
      '  Second line.',
      '  > old line',
      '- `src/lib.rs:4` (new): Drop the debug comment.',
      '- `src/lib.rs:6` (new): Use checked_add to avoid overflow.',
      '  > let sum = a + b;',
    ].join('\n'),
  );
  assert.equal(formatReviewNotes([]), '');
  assert.equal(formatReviewNotes([{ path: 'a', line: 1, body: '' }]), '');
});

test('browser host: search_symbols ranks names and reports indexed count', async () => {
  const h = createBrowserHost();
  const r = await h.search_symbols({ query: 'add', limit: 10 });
  assert.ok(r.indexed >= 5, `indexed ${r.indexed}`);
  assert.equal(r.symbols[0].name, 'add');
  assert.equal(r.symbols[0].kind, 'function');
  assert.equal(r.symbols[0].path, 'src/lib.rs');
  assert.equal(r.symbols[0].line, 3);
  assert.ok(r.symbols[0].col >= 1);
  assert.ok(r.symbols.some((s) => s.path === 'tests/demo.rs'));

  const none = await h.search_symbols({ query: 'zzzz-nothing' });
  assert.deepEqual(none.symbols, []);
  const all = await h.search_symbols({ query: '', limit: 100 });
  assert.equal(all.symbols.length, all.indexed);
});

test('browser host: git_diff returns parsed working diff with 2 files and empty staged/branch', async () => {
  const h = createBrowserHost();
  const w = await h.git_diff({ scope: 'working' });
  assert.equal(w.scope, 'working');
  assert.equal(w.files.length, 2);
  const lib = w.files.find((f) => f.path === 'src/lib.rs');
  assert.ok(lib);
  assert.equal(lib.status, 'modified');
  assert.equal(lib.additions, 4);
  assert.equal(lib.deletions, 2);
  assert.equal(lib.hunks.length, 1);
  assert.ok(lib.hunks[0].header.startsWith('@@'));
  assert.ok(lib.hunks[0].lines.some((l) => l.kind === 'add' && l.new_line === 6 && l.text.includes('let sum')));
  assert.ok(lib.hunks[0].lines.some((l) => l.kind === 'del' && l.old_line === 5));
  assert.ok(lib.hunks[0].lines.some((l) => l.kind === 'ctx' && l.old_line === 1 && l.new_line === 1));

  assert.deepEqual((await h.git_diff({ scope: 'staged' })).files, []);
  assert.deepEqual((await h.git_diff({ scope: 'branch' })).files, []);
  const wt = await h.git_diff({ scope: 'working', root: '/demo/tessera-workspace/.tessera/worktrees/task_x' });
  assert.equal(wt.files.length, 1);
  assert.equal(wt.files[0].path, 'docs/notes.md');
});

test('browser host: sessions_search matches tokens across past session hits', async () => {
  const h = createBrowserHost();
  assert.deepEqual((await h.sessions_search({ query: '   ' })).hits, []);
  const hits = await h.sessions_search({ query: 'verify' });
  assert.ok(hits.hits.length >= 1);
  assert.equal(hits.hits[0].session_id, 'ses_demo_a1b2c3');
  assert.ok(hits.hits[0].snippet.toLowerCase().includes('verify'));
  assert.ok(['user', 'assistant', 'tool'].includes(hits.hits[0].kind));

  const multi = await h.sessions_search({ query: 'cargo test' });
  assert.ok(multi.hits.length >= 1);
  assert.ok(multi.hits.every((x) => x.snippet.toLowerCase().includes('cargo test')));
  assert.deepEqual((await h.sessions_search({ query: 'zzzz-nothing' })).hits, []);
  const limited = await h.sessions_search({ query: 'the', limit: 1 });
  assert.ok(limited.hits.length <= 1);
});

test('tauri host bridge invokes search_symbols / git_diff / sessions_search with exact names', async () => {
  const calls = [];
  const tauri = {
    core: {
      invoke: (cmd, args) => {
        calls.push([cmd, args]);
        return Promise.resolve({ ok: true });
      },
    },
  };
  const h = createTauriHost(tauri);
  await h.search_symbols({ query: 'add', limit: 20 });
  await h.git_diff({ scope: 'working', root: '/w/.tessera/worktrees/t1' });
  await h.sessions_search({ query: 'verify', limit: 30 });
  await h.git_diff({ scope: 'staged', root: undefined });
  assert.deepEqual(
    calls.map(([cmd]) => cmd),
    ['search_symbols', 'git_diff', 'sessions_search', 'git_diff'],
  );
  assert.deepEqual(calls[0][1], { query: 'add', limit: 20 });
  assert.deepEqual(calls[1][1], { scope: 'working', root: '/w/.tessera/worktrees/t1' });
  assert.deepEqual(calls[2][1], { query: 'verify', limit: 30 });
  assert.deepEqual(calls[3][1], { scope: 'staged' }, 'undefined optional args are stripped');
});

test('mock transport: dispatch creates a worktree, cleanup removes it, task_diff returns a patch', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const records = [];
  let state = null;
  const client = new RpcClient(transport, {
    onRecord(record) {
      records.push(record);
      if (record.type === 'approval_request' && record.task_id) {
        void client.approvalResponse(record.id, 'allow_once');
      }
      if (record.type === 'task_update' && record.task && state) {
        const idx = state.tasks.findIndex((t) => t.id === record.task.id);
        state = { tasks: idx >= 0 ? state.tasks.map((t, i) => (i === idx ? record.task : t)) : [...state.tasks, record.task] };
      }
    },
  });
  const listed = await client.taskList();
  state = { tasks: listed.data.tasks };
  // The seeded done task carries a worktree.
  const seed = listed.data.tasks.find((t) => t.id === 'task_seed_done');
  assert.ok(seed && seed.worktree && seed.worktree.branch === 'tessera/task_seed_done');

  const disp = await client.taskDispatch({ prompt: 'Write the brief', item_id: 'item_release' });
  assert.equal(disp.success, true);
  const taskId = disp.data.task.id;
  assert.equal(disp.data.task.isolate, true);
  assert.equal(disp.data.task.worktree.branch, `tessera/${taskId}`);
  assert.equal(disp.data.task.worktree.path, `/w/.tessera/worktrees/${taskId}`);
  state.tasks = [...state.tasks, disp.data.task];
  await waitFor(() => {
    const t = state.tasks.find((x) => x.id === taskId);
    return t && t.status === 'done';
  }, 'task done');

  const diff = await client.taskDiff(taskId);
  assert.equal(diff.success, true);
  assert.ok(diff.data.diff.includes('diff --git a/docs/notes.md b/docs/notes.md'));
  assert.ok(diff.data.diff.includes('@@'));

  const cleaned = await client.taskCleanup(taskId);
  assert.equal(cleaned.success, true);
  assert.equal(cleaned.data.task.worktree, null);
  assert.ok(records.some((r) => r.type === 'task_update' && r.task.id === taskId && r.task.worktree === null));

  // Cleaning up again fails clearly; tasks without a worktree cannot be cleaned.
  const again = await client.taskCleanup(taskId);
  assert.equal(again.success, false);
  assert.match(again.error, /no worktree/);

  // isolate: false skips worktree creation and cleanup is rejected.
  const plain = await client.taskDispatch({ prompt: 'No worktree please', item_id: 'item_release', isolate: false });
  assert.equal(plain.success, true);
  assert.equal(plain.data.task.isolate, false);
  assert.equal(plain.data.task.worktree, null);
  state.tasks = [...state.tasks, plain.data.task];
  assert.equal((await client.taskCleanup(plain.data.task.id, { force: true })).success, false);
});
