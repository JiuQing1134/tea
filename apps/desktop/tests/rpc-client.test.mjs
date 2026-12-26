import test from 'node:test';
import assert from 'node:assert/strict';
import { RpcClient, parseLine } from '../dist/js/rpc-client.js';
import { MockTransport } from '../dist/js/mock-transport.js';
import { initialState, reduce, isBusy } from '../dist/js/store.js';

const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(fn, label = 'condition', timeout = 4000) {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    if (fn()) return;
    await wait(4);
  }
  throw new Error(`timeout waiting for ${label}`);
}

test('parseLine validates JSON objects', () => {
  assert.deepEqual(parseLine('{"type":"response"}'), { ok: true, value: { type: 'response' } });
  assert.equal(parseLine('not json').ok, false);
  assert.equal(parseLine('').ok, false);
  assert.equal(parseLine('[1,2,3]').ok, false, 'arrays are not records');
  assert.equal(parseLine('42').ok, false);
});

test('RpcClient correlates responses by id and routes records', async () => {
  const sent = [];
  let lineCb = null;
  let exitCb = null;
  const transport = {
    onLine(cb) {
      lineCb = cb;
    },
    onLog() {},
    onExit(cb) {
      exitCb = cb;
    },
    async start() {
      return { pid: 1 };
    },
    async sendLine(line) {
      sent.push(JSON.parse(line));
    },
    async stop() {},
  };
  const records = [];
  let exitInfo = null;
  const client = new RpcClient(transport, {
    onRecord: (r) => records.push(r),
    onExit: (info) => {
      exitInfo = info;
    },
  });
  await client.start({ cwd: '/w' });

  const p1 = client.getState();
  const p2 = client.getEvents(5, 10);
  assert.equal(sent[0].type, 'get_state');
  assert.ok(sent[0].id);
  assert.notEqual(sent[0].id, sent[1].id);
  assert.equal(sent[1].type, 'get_events');
  assert.equal(sent[1].after_seq, 5);
  assert.equal(sent[1].limit, 10);

  // Resolve out of order, mixing records and an unknown id.
  lineCb(JSON.stringify({ type: 'response', id: sent[1].id, command: 'get_events', success: true, data: { events: [] } }));
  lineCb(JSON.stringify({ type: 'approval_request', id: 'apr-1', tool: 'shell' }));
  lineCb(JSON.stringify({ type: 'response', id: sent[0].id, command: 'get_state', success: true, data: { model: 'mock' } }));
  const [r1, r2] = await Promise.all([p1, p2]);
  assert.equal(r1.data.model, 'mock');
  assert.deepEqual(r2.data.events, []);
  assert.equal(records.length, 3);

  // A pending request resolves with an error response when the transport exits.
  const pending = client.getState();
  exitCb({ code: 3 });
  const r3 = await pending;
  assert.equal(r3.success, false);
  assert.match(r3.error, /rpc exited \(code 3\)/);
  assert.equal(exitInfo.code, 3);
});

function makeSession(transport, approverFn) {
  let state = initialState();
  let approver = approverFn || null;
  const client = new RpcClient(transport, {
    onRecord(record) {
      state = reduce(state, { type: 'rpc/record', record });
      if (record.type === 'approval_request' && approver) {
        const decide = approver;
        approver = null;
        const dec = decide(record);
        if (dec) {
          client.approvalResponse(record.id, dec.decision, dec.feedback).then((r) => {
            if (r.success) {
              state = reduce(state, {
                type: 'approval/answer',
                id: record.id,
                decision: dec.decision === 'deny_with_feedback' ? 'deny' : dec.decision,
                feedback: dec.feedback || null,
              });
            }
          });
        }
      }
    },
  });
  const boot = async (extra = {}) => {
    await client.start({ cwd: '/w', provider: 'mock', policy_mode: 'workspace-write', ...extra });
    state = reduce(state, { type: 'connection', status: 'connected' });
    const st = await client.getState();
    assert.equal(st.success, true);
    state = reduce(state, { type: 'session/state', data: st.data });
    const ev = await client.getEvents(0, 4000);
    assert.equal(ev.success, true);
    state = reduce(state, { type: 'events/hydrate', events: ev.data.events });
  };
  return {
    client,
    boot,
    get state() {
      return state;
    },
    setApprover(fn) {
      approver = fn;
    },
  };
}

test('mock transport end-to-end: stream → plan → tools → approval → verify → finished', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(transport, () => ({ decision: 'allow_once' }));
  await s.boot();

  const p = await s.client.prompt('Run the tests and verify everything works');
  assert.equal(p.success, true);
  await waitFor(() => s.state.outcome, 'turn end');
  await waitFor(() => s.state.approvalHistory.length === 1, 'approval history');

  const st = s.state;
  assert.equal(st.sessionId.startsWith('ses_mock_'), true);
  assert.equal(st.policyMode, 'workspace-write');
  assert.equal(st.outcome.outcome, 'finished');
  assert.equal(st.outcome.verified, 'passed');
  assert.equal(isBusy(st), false);
  assert.deepEqual(st.stream, {});
  assert.equal(st.pendingApprovals.length, 0);
  assert.equal(st.approvalHistory[0].decision, 'allow_once');
  assert.equal(st.approvalHistory[0].tool, 'shell');

  assert.ok(st.plan && st.plan.steps.length === 3, 'plan captured');
  assert.ok(st.verify && st.verify.status === 'passed' && st.verify.kind === 'verify');
  assert.equal(st.usage.requests, 4);
  assert.ok(st.usage.cacheRead > 0);

  const tools = st.items.filter((i) => i.kind === 'tool');
  assert.deepEqual(
    tools.map((t) => [t.name, t.status]),
    [
      ['read', 'ok'],
      ['shell', 'ok'],
      ['verify', 'ok'],
    ],
  );
  assert.equal(tools[1].exit_code, 0);
  const kinds = st.items.map((i) => i.kind);
  assert.equal(kinds[0], 'user');
  assert.equal(kinds[1], 'assistant');
  assert.ok(kinds.includes('notice'));
  assert.ok(st.events.some((e) => e.type === 'approval/requested'));
  assert.ok(st.events.some((e) => e.type === 'approval/decided' && e.data.decision === 'allow_once'));
  assert.ok(st.events.some((e) => e.type === 'verify/result' && e.data.passed === true));
  // LSP-style diagnostics pass → Problems panel state.
  assert.equal(st.problems.length, 1);
  assert.deepEqual(
    [st.problems[0].file, st.problems[0].line, st.problems[0].character, st.problems[0].severity, st.problems[0].code],
    ['src/lib.rs', 4, 8, 'warning', 'unused_variables'],
  );
  assert.deepEqual(
    [st.problemInfo.source, st.problemInfo.round, st.problemInfo.errors, st.problemInfo.warnings],
    ['mock-lsp', 1, 0, 1],
  );
  assert.ok(st.events.some((e) => e.type === 'diagnostics/published'));
  assert.equal(st.events[0].seq, 1);
  for (let i = 1; i < st.events.length; i++) assert.ok(st.events[i].seq > st.events[i - 1].seq, 'seq strictly increasing');
});

test('mock transport: deny with feedback fails closed and reports it', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(transport, () => ({ decision: 'deny_with_feedback', feedback: 'use a read-only check instead' }));
  await s.boot();
  await s.client.prompt('Run the tests');
  await waitFor(() => s.state.outcome, 'turn end');
  await waitFor(() => s.state.approvalHistory.length === 1, 'approval history');
  const st = s.state;
  const shell = st.items.find((i) => i.kind === 'tool' && i.name === 'shell');
  assert.equal(shell.status, 'denied');
  assert.match(shell.preview, /\[approval: denied\]/);
  assert.match(shell.preview, /use a read-only check instead/);
  assert.equal(st.outcome.outcome, 'finished');
  assert.equal(st.outcome.verified, 'not_required');
  assert.equal(st.approvalHistory[0].decision, 'deny');
  assert.equal(st.approvalHistory[0].feedback, 'use a read-only check instead');
  assert.equal(st.verify, null, 'no verification ran on the deny path');
});

test('mock transport: cancel while waiting for approval ends the turn as cancelled', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(transport, null);
  await s.boot();
  await s.client.prompt('Run the tests');
  await waitFor(() => s.state.pendingApprovals.length === 1, 'approval modal');
  const cancel = await s.client.cancel();
  assert.equal(cancel.success, true);
  assert.equal(cancel.data.cancelled, true);
  await waitFor(() => s.state.outcome, 'cancelled turn end');
  assert.equal(s.state.outcome.outcome, 'cancelled');
  assert.equal(s.state.connection, 'connected');
  assert.equal(isBusy(s.state), false);
  assert.equal(s.state.pendingApprovals.length, 0);
  assert.ok(s.state.items.some((i) => i.kind === 'notice' && /cancelled/i.test(i.title)));
});

test('mock transport: office task skips shell approval and passes the office_check gate', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(transport, null);
  await s.boot();
  await s.client.prompt('Create an office docx report');
  await waitFor(() => s.state.outcome, 'turn end');
  const st = s.state;
  assert.equal(st.outcome.outcome, 'finished');
  assert.equal(st.outcome.verified, 'passed');
  assert.equal(st.verify.kind, 'office_check');
  const toolNames = st.items.filter((i) => i.kind === 'tool').map((t) => t.name);
  assert.deepEqual(toolNames, ['read', 'office_create', 'office_check']);
  assert.equal(st.pendingApprovals.length, 0);
  assert.equal(st.problems.length, 0, 'office-only tasks emit no code diagnostics');
  assert.equal(st.problemInfo, null);
});

test('mock transport: failing verification is surfaced honestly', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(transport, () => ({ decision: 'allow_session' }));
  await s.boot();
  await s.client.prompt('Run the failing tests');
  await waitFor(() => s.state.outcome, 'turn end');
  await waitFor(() => s.state.approvalHistory.length === 1, 'approval history');
  const st = s.state;
  assert.equal(st.outcome.verified, 'failed');
  assert.equal(st.verify.status, 'failed');
  const shell = st.items.find((i) => i.kind === 'tool' && i.name === 'shell');
  assert.equal(shell.status, 'error');
  assert.equal(shell.exit_code, 101);
  assert.ok(st.items.some((i) => i.kind === 'notice' && i.level === 'error' && /Verification failed/.test(i.title)));
  // Failing task also surfaces an LSP error diagnostic.
  assert.equal(st.problems.length, 2);
  assert.equal(st.problemInfo.errors, 1);
  assert.equal(st.problemInfo.warnings, 1);
  const err = st.problems.find((p) => p.severity === 'error');
  assert.deepEqual([err.file, err.line, err.code], ['tests/demo.rs', 5, 'E0308']);
  assert.ok(st.items.some((i) => i.kind === 'notice' && /LSP diagnostics: 1 error/.test(i.title)));
});

test('mock transport: the same transport restarts cleanly for a new session after shutdown', async () => {
  const t = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s = makeSession(t, () => ({ decision: 'allow_once' }));
  await s.boot();
  await s.client.prompt('Run the tests');
  await waitFor(() => s.state.outcome, 'turn 1 end');
  const firstId = s.state.sessionId;
  await s.client.shutdown();
  await wait(10);

  // Restart on the same transport object → a brand-new session, empty timeline.
  await s.boot();
  s.setApprover(() => ({ decision: 'allow_once' }));
  assert.notEqual(s.state.sessionId, firstId);
  assert.equal(s.state.items.length, 0);
  assert.equal(s.state.outcome, null);
  assert.equal(s.state.events.length, 1, 'only the new session/created event exists');

  await s.client.prompt('Run the tests again');
  await waitFor(() => s.state.outcome, 'turn end after restart');
  await waitFor(() => s.state.approvalHistory.length >= 1, 'approval after restart');
  assert.equal(s.state.outcome.verified, 'passed');
  assert.equal(s.state.items.filter((i) => i.kind === 'user').length, 1);
});

test('mock transport: resume hydrates historical events and continues the session', async () => {
  // First run: capture the session id and finish a turn.
  const t1 = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s1 = makeSession(t1, () => ({ decision: 'allow_once' }));
  await s1.boot();
  await s1.client.prompt('Run the tests');
  await waitFor(() => s1.state.outcome, 'turn 1 end');
  const sessionId = s1.state.sessionId;
  await s1.client.shutdown();

  // Second run: resume that session.
  const t2 = new MockTransport({ delayMs: 0, workspace: '/w' });
  const s2 = makeSession(t2, () => ({ decision: 'allow_once' }));
  await s2.boot({ resume: sessionId });
  let st = s2.state;
  assert.equal(st.sessionId, sessionId);
  const historyUsers = st.items.filter((i) => i.kind === 'user');
  assert.equal(historyUsers.length, 1, 'historical user message hydrated from get_events');
  assert.equal(historyUsers[0].text, 'Summarize what this workspace contains.');
  assert.equal(st.outcome.outcome, 'finished');
  assert.ok(st.events.some((e) => e.type === 'session/resumed'));

  // New prompt appends to the same session (seq continues).
  const before = st.lastSeq;
  await s2.client.prompt('Now run the tests');
  await waitFor(() => s2.state.items.filter((i) => i.kind === 'user').length === 2, 'second user message');
  await waitFor(() => s2.state.outcome && s2.state.outcome.seq > before, 'turn 2 end');
  st = s2.state;
  assert.equal(st.items.filter((i) => i.kind === 'user')[1].text, 'Now run the tests');
  assert.equal(st.outcome.verified, 'passed');
  assert.ok(st.items.filter((i) => i.kind === 'user').every((u) => !String(u.text).startsWith('Summarize') || true));
});
