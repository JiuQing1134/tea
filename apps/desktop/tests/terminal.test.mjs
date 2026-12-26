import test from 'node:test';
import assert from 'node:assert/strict';
import { createBrowserHost } from '../dist/js/host-browser.js';
import {
  sanitizeTerminalText,
  tailTerminalOutput,
  terminalStatusLabel,
  shortCwd,
  terminalInputLines,
} from '../dist/js/terminal-util.js';

test('terminal-util: sanitize, tail, labels and cwd', () => {
  assert.equal(sanitizeTerminalText('a\r\nb\rc\n'), 'a\nbc\n');
  const long = `${'x'.repeat(5000)}TAIL`;
  const t = tailTerminalOutput(long, 1000);
  assert.equal(t.truncated, true);
  assert.ok(t.text.length <= 1001);
  assert.ok(t.text.endsWith('TAIL'));
  assert.equal(tailTerminalOutput('short', 1000).truncated, false);
  assert.equal(tailTerminalOutput('short', 1000).text, 'short');
  assert.equal(terminalStatusLabel(null), 'Idle');
  assert.equal(terminalStatusLabel({ id: 0, running: false }), 'Idle');
  assert.equal(terminalStatusLabel({ id: 1, running: true, starting: false }), 'Running');
  assert.equal(terminalStatusLabel({ id: 1, running: false, starting: true }), 'Starting…');
  assert.equal(terminalStatusLabel({ id: 1, running: false, exitCode: 7 }), 'Exited (7)');
  assert.equal(terminalStatusLabel({ id: 1, running: false, exitCode: null }), 'Stopped');
  const short = shortCwd('C:/a/very/long/path', 10);
  assert.ok(short.length <= 10, short);
  assert.ok(short.endsWith('path'), short);
  assert.deepEqual(terminalInputLines('echo a\r\n\r\n  pwd  \n'), ['echo a', 'pwd']);
});

test('browser host: terminal start / write / state / stop / clear contract', async () => {
  const h = createBrowserHost();
  const idle = await h.terminal_state();
  assert.equal(idle.running, false);
  assert.equal(idle.id, 0);
  await assert.rejects(() => h.terminal_write({ data: 'echo x\n' }), /terminal is not running/);

  const started = await h.terminal_start({});
  assert.equal(started.running, true);
  assert.equal(started.id, 1);
  assert.equal(started.shell, 'powershell');
  assert.ok(started.cwd.length > 0);
  assert.equal(started.seq, 0);

  const w1 = await h.terminal_write({ data: 'echo hello-terminal\r\n' });
  assert.equal(w1.running, true);
  assert.ok(w1.output.includes('hello-terminal'));
  assert.ok(w1.seq > 0);
  const w2 = await h.terminal_write({ data: 'pwd\n' });
  assert.ok(w2.output.includes(started.cwd));
  const w3 = await h.terminal_write({ data: 'frobnicate\n' });
  assert.ok(w3.output.includes('command not found'));

  const st = await h.terminal_state();
  assert.equal(st.output, w3.output);
  assert.equal(st.seq, w3.seq);

  const cleared = await h.terminal_clear();
  assert.equal(cleared.output, '');
  assert.equal(cleared.running, true);

  // `exit N` ends the shell with its exit code; write then fails; restart bumps id.
  const ex = await h.terminal_write({ data: 'exit 7\n' });
  assert.equal(ex.running, false);
  assert.equal(ex.exit_code, 7);
  await assert.rejects(() => h.terminal_write({ data: 'echo nope\n' }), /terminal is not running/);
  const restarted = await h.terminal_start({ shell: 'cmd' });
  assert.equal(restarted.running, true);
  assert.equal(restarted.id, 2);
  assert.equal(restarted.shell, 'cmd');
  assert.equal(restarted.output, '');
  const stopped = await h.terminal_stop();
  assert.equal(stopped.running, false);
});
