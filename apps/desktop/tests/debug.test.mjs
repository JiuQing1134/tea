import test from 'node:test';
import assert from 'node:assert/strict';
import { createBrowserHost } from '../dist/js/host-browser.js';
import { createTauriHost } from '../dist/js/host-tauri.js';
import { parseBreakpoint, formatBreakpoint, splitArgs, debugStatusLabel } from '../dist/js/debug-util.js';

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
  assert.deepEqual(cont, {
    running: false,
    state: 'exited',
    exited: { detail: 'program exited with code 0', code: 0 },
  });

  const state = await h.debug_action({ action: 'status' });
  assert.equal(state.running, false);
  assert.equal(state.state, 'exited');
  assert.equal(state.stopped, null);
  assert.equal(state.exited.code, 0);
  assert.equal(state.program, 'examples/demo.py');

  // The exited session can still be terminated (clears the slot).
  const term = await h.debug_action({ action: 'terminate' });
  assert.deepEqual(term, { running: false });
  assert.equal((await h.debug_state()).state, 'idle');
  await assert.rejects(() => h.debug_action({ action: 'terminate' }), /no active debug session/);
  await assert.rejects(() => h.debug_action({ action: 'continue' }), /no active debug session/);
  await assert.rejects(() => h.debug_action({ action: 'bogus' }), /no active debug session/);

  // Launching again while a session is active replaces it.
  await h.debug_launch({ program: 'examples/demo.py', breakpoints: [{ path: 'examples/demo.py', line: 3 }] });
  const relaunched = await h.debug_launch({
    program: 'examples/demo.py',
    breakpoints: [{ path: 'examples/demo.py', line: 6 }],
  });
  assert.equal(relaunched.state, 'stopped');
  assert.equal(relaunched.stopped.frame.name, 'main');
  assert.equal(relaunched.stopped.frame.line, 6);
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
