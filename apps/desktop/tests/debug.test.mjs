import test from 'node:test';
import assert from 'node:assert/strict';
import { createBrowserHost } from '../dist/js/host-browser.js';
import { createTauriHost } from '../dist/js/host-tauri.js';
import {
  parseBreakpoint,
  formatBreakpoint,
  splitArgs,
  debugStatusLabel,
  normalizeCondition,
  breakpointSpec,
  toggleBreakpoint,
  setBreakpointCondition,
  breakpointLinesForFile,
  sourcePathMatches,
  debugShortcutAction,
} from '../dist/js/debug-util.js';

test('debug-util: breakpoint specs, launch args and status labels', () => {
  assert.deepEqual(parseBreakpoint('examples/demo.py:3'), { path: 'examples/demo.py', line: 3 });
  assert.deepEqual(parseBreakpoint('  ./src\\lib.rs:12  '), { path: 'src/lib.rs', line: 12 });
  assert.deepEqual(parseBreakpoint('C:\\work\\app.py:7'), { path: 'C:/work/app.py', line: 7 });
  assert.deepEqual(parseBreakpoint('examples/demo.py: 5'), { path: 'examples/demo.py', line: 5 });
  assert.equal(parseBreakpoint(''), null);
  assert.equal(parseBreakpoint('examples/demo.py'), null, 'no :line');
  assert.equal(parseBreakpoint('examples/demo.py:0'), null, 'lines are 1-based');
  assert.equal(parseBreakpoint('examples/demo.py:abc'), null);
  assert.equal(parseBreakpoint(':3'), null);
  assert.equal(formatBreakpoint({ path: 'examples/demo.py', line: 3 }), 'examples/demo.py:3');

  assert.deepEqual(splitArgs(''), []);
  assert.deepEqual(splitArgs('  --flag   value  '), ['--flag', 'value']);
  assert.deepEqual(splitArgs('--name "two words" --empty "" \'single q\''), ['--name', 'two words', '--empty', '', 'single q']);

  assert.equal(debugStatusLabel(null), 'Idle');
  assert.equal(debugStatusLabel({ session: false, status: 'idle' }), 'Idle');
  assert.equal(
    debugStatusLabel({
      session: true,
      status: 'stopped',
      stopped: { frame: { name: 'add', path: 'examples/demo.py', line: 3 } },
    }),
    'Paused at add · examples/demo.py:3',
  );
  assert.equal(debugStatusLabel({ session: true, status: 'running' }), 'Running…');
  assert.equal(debugStatusLabel({ session: true, status: 'exited', exited: { code: 0 } }), 'Exited (0)');
  assert.equal(debugStatusLabel({ session: true, status: 'exited', exited: { code: null } }), 'Exited');
});

test('browser host: debug_launch stops at the first breakpoint with frames and locals', async () => {
  const h = createBrowserHost();
  // Nothing running yet.
  const idle = await h.debug_state();
  assert.equal(idle.running, false);
  assert.equal(idle.state, 'idle');
  await assert.rejects(() => h.debug_action({ action: 'continue' }), /no active debug session/);
  await assert.rejects(() => h.debug_launch({ program: '  ' }), /program is required/);

  // examples/demo.py ships in the mock workspace.
  const demo = await h.read('examples/demo.py');
  assert.ok(demo.content.startsWith('def add(a, b):'));

  const res = await h.debug_launch({
    program: 'examples/demo.py',
    args: ['--flag', '1'],
    breakpoints: [{ path: 'examples/demo.py', line: 3 }],
    stop_on_entry: false,
  });
  assert.equal(res.running, true);
  assert.equal(res.state, 'stopped');
  assert.equal(res.adapter, 'mock-dap');
  assert.equal(res.program, 'examples/demo.py');
  assert.deepEqual(res.breakpoints, {
    verified: 1,
    total: 1,
    items: [{ path: 'examples/demo.py', line: 3, verified: true }],
  });
  const stopped = res.stopped;
  assert.equal(stopped.reason, 'breakpoint');
  assert.equal(stopped.thread_id, 1);
  assert.equal(stopped.frame.id, 2);
  assert.equal(stopped.frame.name, 'add');
  assert.equal(stopped.frame.path, 'examples/demo.py');
  assert.equal(stopped.frame.line, 3);
  assert.equal(stopped.frame.column, 5);
  assert.equal(stopped.frames.length, 2, 'call stack: add -> main');
  assert.deepEqual(
    stopped.frames.map((f) => [f.name, f.line]),
    [
      ['add', 3],
      ['main', 6],
    ],
  );
  assert.deepEqual(
    stopped.locals.map((l) => [l.name, l.value]),
    [
      ['a', '2'],
      ['b', '3'],
      ['total', '5'],
    ],
  );

  // State reflects the paused session.
  const state = await h.debug_state();
  assert.equal(state.running, true);
  assert.equal(state.state, 'stopped');
  assert.equal(state.adapter, 'mock-dap');
  assert.equal(state.stopped.frame.line, 3);
  assert.equal(state.breakpoints.verified, 1);
  assert.equal(state.exited, null);

  // Unknown breakpoint files are reported as unverified.
  const other = await h.debug_launch({
    program: 'examples/demo.py',
    breakpoints: [
      { path: 'examples/demo.py', line: 3 },
      { path: 'no/such/file.py', line: 9 },
    ],
  });
  assert.deepEqual(other.breakpoints, {
    verified: 1,
    total: 2,
    items: [
      { path: 'examples/demo.py', line: 3, verified: true },
      { path: 'no/such/file.py', line: 9, verified: false },
    ],
  });

  // stop_on_entry with no breakpoints stops at line 1; no breakpoints and no
  // stop_on_entry runs straight to exit.
  const entry = await h.debug_launch({ program: 'examples/demo.py', stop_on_entry: true, breakpoints: [] });
  assert.equal(entry.state, 'stopped');
  assert.equal(entry.stopped.reason, 'entry');
  assert.equal(entry.stopped.frame.line, 1);
  assert.equal(entry.stopped.frame.name, 'add');
  const ran = await h.debug_launch({ program: 'examples/demo.py', breakpoints: [], stop_on_entry: false });
  assert.equal(ran.running, false);
  assert.equal(ran.state, 'exited');
  assert.equal(ran.exited.code, 0);
  assert.equal(ran.stopped, undefined);
});

test('browser host: stepping, frames, locals, eval and threads', async () => {
  const h = createBrowserHost();
  await h.debug_launch({ program: 'examples/demo.py', breakpoints: [{ path: 'examples/demo.py', line: 3 }] });

  // Evaluate in the current (add) frame.
  const ev1 = await h.debug_action({ action: 'eval', expression: 'a*b' });
  assert.deepEqual(ev1, { expression: 'a*b', result: '6' });
  const ev2 = await h.debug_action({ action: 'eval', expression: 'total' });
  assert.deepEqual(ev2, { expression: 'total', result: '5' });
  const ev3 = await h.debug_action({ action: 'eval', expression: 'mystery + 1' });
  assert.deepEqual(ev3, { expression: 'mystery + 1', result: 'mock:mystery + 1' });
  await assert.rejects(() => h.debug_action({ action: 'eval', expression: '   ' }), /expression is required/);

  // next -> line 4 (still inside add).
  const next = await h.debug_action({ action: 'next' });
  assert.equal(next.running, true);
  assert.equal(next.state, 'stopped');
  assert.equal(next.stopped.reason, 'step');
  assert.equal(next.stopped.frame.name, 'add');
  assert.equal(next.stopped.frame.line, 4);

  // stack / locals / threads.
  const stack = await h.debug_action({ action: 'stack' });
  assert.equal(stack.thread_id, 1);
  assert.deepEqual(stack.frames.map((f) => [f.id, f.name, f.line]), [
    [2, 'add', 4],
    [1, 'main', 6],
  ]);
  const topLocals = await h.debug_action({ action: 'locals', frame_id: 2 });
  assert.deepEqual(topLocals.locals.map((l) => l.name), ['a', 'b', 'total']);
  const callerLocals = await h.debug_action({ action: 'locals', frame_id: 1 });
  assert.deepEqual(callerLocals.locals, [{ name: 'x', value: '5', type: 'int' }]);
  const threads = await h.debug_action({ action: 'threads' });
  assert.deepEqual(threads, { threads: [{ id: 1, name: 'main' }] });

  // step_out leaves add for main's call site (line 6).
  const out = await h.debug_action({ action: 'step_out' });
  assert.equal(out.stopped.reason, 'step');
  assert.equal(out.stopped.frame.name, 'main');
  assert.equal(out.stopped.frame.line, 6);
  assert.deepEqual(out.stopped.frames.map((f) => f.name), ['main']);
  assert.deepEqual(out.stopped.locals, [{ name: 'x', value: '5', type: 'int' }]);

  // step_in on `x = add(2, 3)` enters add(2, 3) at line 1; a second step_in moves to line 2.
  const into = await h.debug_action({ action: 'step_in' });
  assert.equal(into.stopped.frame.name, 'add');
  assert.equal(into.stopped.frame.line, 1);
  assert.deepEqual(into.stopped.locals.map((l) => l.name), ['a', 'b']);
  const into2 = await h.debug_action({ action: 'step_in' });
  assert.equal(into2.stopped.frame.line, 2);

  // Stepping past the last line (7) finishes the program.
  for (const expected of [3, 4, 5, 6, 7]) {
    const r = await h.debug_action({ action: 'next' });
    assert.equal(r.state, 'stopped');
    assert.equal(r.stopped.frame.line, expected);
  }
  const done = await h.debug_action({ action: 'next' });
  assert.equal(done.running, false);
  assert.equal(done.state, 'exited');
  assert.equal(done.exited.code, 0);
  await assert.rejects(() => h.debug_action({ action: 'pause' }), /exited/);
  await assert.rejects(() => h.debug_action({ action: 'stack' }), /exited/);
});

test('browser host: continue, exited state, terminate and status', async () => {
  const h = createBrowserHost();
  const launched = await h.debug_launch({
    program: 'examples/demo.py',
    adapter: 'python -m debugpy.adapter',
    breakpoints: [{ path: 'examples/demo.py', line: 3 }],
  });
  assert.equal(launched.adapter, 'debugpy');

  await assert.rejects(() => h.debug_action({ action: 'pause' }), /already stopped/);
  const cont = await h.debug_action({ action: 'continue' });
  assert.equal(cont.running, false);
  assert.equal(cont.state, 'exited');
  assert.deepEqual(cont.exited, { detail: 'program exited with code 0', code: 0 });
  assert.equal(cont.session_id, 'dbg_1');
  assert.equal(cont.sessions.length, 1);

  const state = await h.debug_action({ action: 'status' });
  assert.equal(state.running, false);
  assert.equal(state.state, 'exited');
  assert.equal(state.stopped, null);
  assert.equal(state.exited.code, 0);
  assert.equal(state.program, 'examples/demo.py');

  // The exited session can still be terminated (clears the slot -> idle).
  const term = await h.debug_action({ action: 'terminate' });
  assert.equal(term.terminated, 'dbg_1');
  assert.equal(term.state, 'idle');
  assert.equal(term.running, false);
  assert.deepEqual(term.sessions, []);
  assert.equal((await h.debug_state()).state, 'idle');
  await assert.rejects(() => h.debug_action({ action: 'terminate' }), /no active debug session/);
  await assert.rejects(() => h.debug_action({ action: 'continue' }), /no active debug session/);
  await assert.rejects(() => h.debug_action({ action: 'bogus' }), /no active debug session/);

  // Launching again while a session is active adds a new session (multi-session).
  await h.debug_launch({ program: 'examples/demo.py', breakpoints: [{ path: 'examples/demo.py', line: 3 }] });
  const relaunched = await h.debug_launch({
    program: 'examples/demo.py',
    breakpoints: [{ path: 'examples/demo.py', line: 6 }],
  });
  assert.equal(relaunched.state, 'stopped');
  assert.equal(relaunched.stopped.frame.name, 'main');
  assert.equal(relaunched.stopped.frame.line, 6);
  assert.equal(relaunched.sessions.length, 2, 'previous session stays open alongside the new one');
  assert.equal(relaunched.active_id, relaunched.session_id);
  await assert.rejects(() => h.debug_action({ action: 'nope' }), /unknown debug action/);
});

test('tauri host bridge invokes debug_launch / debug_action / debug_state with exact args', async () => {
  const calls = [];
  const tauri = {
    core: {
      invoke: (cmd, args) => {
        calls.push([cmd, args]);
        return Promise.resolve({ ok: true, state: 'idle' });
      },
    },
  };
  const h = createTauriHost(tauri);
  await h.debug_state();
  await h.debug_launch({
    program: 'examples/demo.py',
    args: ['--flag'],
    adapter: undefined,
    cwd: undefined,
    breakpoints: [{ path: 'examples/demo.py', line: 3 }],
    stop_on_entry: true,
  });
  await h.debug_action({ action: 'eval', expression: 'a*b', frame_id: 2, thread_id: undefined });
  await h.debug_action({ action: 'next' });
  assert.deepEqual(
    calls.map(([cmd]) => cmd),
    ['debug_state', 'debug_launch', 'debug_action', 'debug_action'],
  );
  assert.deepEqual(calls[0][1], {});
  assert.deepEqual(calls[1][1], {
    program: 'examples/demo.py',
    args: ['--flag'],
    breakpoints: [{ path: 'examples/demo.py', line: 3 }],
    stop_on_entry: true,
  });
  assert.deepEqual(calls[2][1], { action: 'eval', expression: 'a*b', frame_id: 2 });
  assert.deepEqual(calls[3][1], { action: 'next' });
});

test('tauri host bridge forwards debug_set_breakpoints and terminal_* commands', async () => {
  const calls = [];
  const tauri = {
    core: {
      invoke: (cmd, args) => {
        calls.push([cmd, args]);
        return Promise.resolve({});
      },
    },
  };
  const h = createTauriHost(tauri);
  await h.debug_set_breakpoints({ breakpoints: [{ path: 'a.py', line: 1, condition: 'x > 0' }], session_id: 'dbg_1' });
  await h.terminal_start({ shell: 'cmd' });
  await h.terminal_write({ data: 'echo hi\r\n' });
  await h.terminal_state();
  await h.terminal_stop();
  await h.terminal_clear();
  assert.deepEqual(
    calls.map(([cmd]) => cmd),
    ['debug_set_breakpoints', 'terminal_start', 'terminal_write', 'terminal_state', 'terminal_stop', 'terminal_clear'],
  );
  assert.deepEqual(calls[0][1], { breakpoints: [{ path: 'a.py', line: 1, condition: 'x > 0' }], session_id: 'dbg_1' });
  assert.deepEqual(calls[1][1], { shell: 'cmd' });
  assert.deepEqual(calls[2][1], { data: 'echo hi\r\n' });
  assert.deepEqual(calls[3][1], {});
  assert.deepEqual(calls[4][1], {});
  assert.deepEqual(calls[5][1], {});
});

test('debug-util: conditions, breakpoint list ops, path matching and shortcuts', () => {
  assert.equal(normalizeCondition('  a > 2 \n'), 'a > 2');
  assert.equal(normalizeCondition('   '), '');
  assert.deepEqual(breakpointSpec({ path: 'a.py', line: 3 }), { path: 'a.py', line: 3 });
  assert.deepEqual(breakpointSpec({ path: 'a.py', line: 3, condition: '  a > 2\n' }), { path: 'a.py', line: 3, condition: 'a > 2' });
  assert.equal(formatBreakpoint({ path: 'a.py', line: 3 }), 'a.py:3');
  assert.equal(formatBreakpoint({ path: 'a.py', line: 3, condition: 'x == 1' }), 'a.py:3 if x == 1');

  let bps = [];
  bps = toggleBreakpoint(bps, 'a.py', 3);
  assert.deepEqual(bps, [{ path: 'a.py', line: 3 }]);
  bps = toggleBreakpoint(bps, 'a.py', 5);
  bps = setBreakpointCondition(bps, 'a.py', 5, ' x > 1 ');
  assert.deepEqual(bps, [{ path: 'a.py', line: 3 }, { path: 'a.py', line: 5, condition: 'x > 1' }]);
  const updated = setBreakpointCondition(bps, 'a.py', 5, '   ');
  assert.deepEqual(updated[1], { path: 'a.py', line: 5 });
  bps = toggleBreakpoint(updated, 'a.py', 3);
  assert.deepEqual(bps, [{ path: 'a.py', line: 5 }]);
  assert.deepEqual(
    breakpointLinesForFile(
      [
        { path: 'a.py', line: 9, verified: true, condition: 'c' },
        { path: 'b.py', line: 1 },
        { path: 'a.py', line: 2, verified: false },
      ],
      'a.py',
    ),
    [
      { line: 2, verified: false, condition: '' },
      { line: 9, verified: true, condition: 'c' },
    ],
  );
  assert.equal(sourcePathMatches('examples/demo.py', 'C:\\work\\examples\\demo.py'), true);
  assert.equal(sourcePathMatches('demo.py', 'examples/demo.py'), true);
  assert.equal(sourcePathMatches('examples/a.py', 'examples/ab.py'), false);

  // Keyboard shortcuts (F5 / Shift+F5 / F10 / F11 / Shift+F11 / Ctrl+`).
  const k = (key, extra = {}) => ({ key, ...extra });
  const stopped = { session: true, status: 'stopped', busy: false };
  const running = { session: true, status: 'running', busy: false };
  const idle = { session: false, status: 'idle', busy: false };
  const exited = { session: true, status: 'exited', busy: false };
  assert.equal(debugShortcutAction(k('F5'), stopped), 'continue');
  assert.equal(debugShortcutAction(k('F5'), running), null);
  assert.equal(debugShortcutAction(k('F5'), idle), 'launch');
  assert.equal(debugShortcutAction(k('F5'), exited), 'launch');
  assert.equal(debugShortcutAction(k('F5', { shiftKey: true }), stopped), 'stop');
  assert.equal(debugShortcutAction(k('F5', { shiftKey: true }), idle), null);
  assert.equal(debugShortcutAction(k('F10'), stopped), 'next');
  assert.equal(debugShortcutAction(k('F10'), running), null);
  assert.equal(debugShortcutAction(k('F11'), stopped), 'step_in');
  assert.equal(debugShortcutAction(k('F11', { shiftKey: true }), stopped), 'step_out');
  assert.equal(debugShortcutAction(k('F11'), running), null);
  assert.equal(debugShortcutAction(k('F5'), { ...stopped, busy: true }), null);
  assert.equal(debugShortcutAction(k('`', { ctrlKey: true }), idle), 'toggle_terminal');
  assert.equal(debugShortcutAction(k('`', { metaKey: true }), stopped), 'toggle_terminal');
  assert.equal(debugShortcutAction(k('p', { ctrlKey: true }), stopped), null);
});

test('browser host: multi-session debug, conditions and live breakpoint sync', async () => {
  const h = createBrowserHost();
  const s1 = await h.debug_launch({
    program: 'examples/demo.py',
    breakpoints: [{ path: 'examples/demo.py', line: 3, condition: 'a > 1' }],
  });
  assert.equal(s1.session_id, 'dbg_1');
  assert.equal(s1.active_id, 'dbg_1');
  assert.deepEqual(s1.breakpoints.items, [{ path: 'examples/demo.py', line: 3, verified: true, condition: 'a > 1' }]);
  assert.equal(s1.sessions.length, 1);
  assert.equal(s1.sessions[0].state, 'stopped');

  // Second launch adds a session and becomes active; the first keeps its state.
  const s2 = await h.debug_launch({ program: 'examples/demo.py', breakpoints: [{ path: 'examples/demo.py', line: 6 }] });
  assert.equal(s2.session_id, 'dbg_2');
  assert.equal(s2.active_id, 'dbg_2');
  assert.equal(s2.sessions.length, 2);
  assert.deepEqual(s2.sessions.map((s) => s.session_id), ['dbg_1', 'dbg_2']);
  assert.equal(s2.stopped.frame.name, 'main');
  assert.equal(s2.stopped.frame.line, 6);

  // Select the first session: its stopped state, frames and locals are restored.
  const sel = await h.debug_action({ action: 'select', session_id: 'dbg_1' });
  assert.equal(sel.active_id, 'dbg_1');
  assert.equal(sel.session_id, 'dbg_1');
  assert.equal(sel.stopped.frame.name, 'add');
  assert.equal(sel.stopped.frame.line, 3);
  assert.deepEqual(sel.frames.map((f) => f.name), ['add', 'main']);
  assert.equal(sel.locals.find((l) => l.name === 'total').value, '5');
  await assert.rejects(() => h.debug_action({ action: 'select', session_id: 'nope' }), /unknown debug session/);
  await assert.rejects(() => h.debug_action({ action: 'select' }), /session_id is required/);

  // Live breakpoint sync on the active session (conditions included, unknown file unverified).
  const synced = await h.debug_set_breakpoints({
    breakpoints: [{ path: 'examples/demo.py', line: 4, condition: 'total > 2' }, { path: 'other.py', line: 1 }],
  });
  assert.equal(synced.session_id, 'dbg_1');
  assert.deepEqual(synced.breakpoints, {
    verified: 1,
    total: 2,
    items: [
      { path: 'examples/demo.py', line: 4, verified: true, condition: 'total > 2' },
      { path: 'other.py', line: 1, verified: false },
    ],
  });
  // Targeting a specific (non-active) session: the response still describes the
  // active session; selecting the target afterwards shows its updated breakpoints.
  const synced2 = await h.debug_set_breakpoints({ session_id: 'dbg_2', breakpoints: [] });
  assert.equal(synced2.session_id, 'dbg_1', 'active session unchanged when syncing another session');
  const sel2 = await h.debug_action({ action: 'select', session_id: 'dbg_2' });
  assert.equal(sel2.breakpoints.total, 0);
  await h.debug_action({ action: 'select', session_id: 'dbg_1' });

  // Step on the selected session (dbg_1) and confirm active ids + sessions are returned.
  const next = await h.debug_action({ action: 'next' });
  assert.equal(next.session_id, 'dbg_1');
  assert.equal(next.stopped.frame.line, 4);

  // Terminate the active session -> the most recent remaining session becomes active.
  const term1 = await h.debug_action({ action: 'terminate' });
  assert.equal(term1.terminated, 'dbg_1');
  assert.equal(term1.active_id, 'dbg_2');
  assert.equal(term1.session_id, 'dbg_2');
  assert.equal(term1.sessions.length, 1);
  assert.equal(term1.state, 'stopped');
  assert.equal(term1.stopped.frame.line, 6);

  // Terminate by explicit id / the last session -> idle.
  const term2 = await h.debug_action({ action: 'terminate', session_id: 'dbg_2' });
  assert.equal(term2.terminated, 'dbg_2');
  assert.equal(term2.state, 'idle');
  assert.equal(term2.running, false);
  assert.deepEqual(term2.sessions, []);
  await assert.rejects(() => h.debug_set_breakpoints({ breakpoints: [] }), /no active debug session/);
});
