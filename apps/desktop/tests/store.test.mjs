import test from 'node:test';
import assert from 'node:assert/strict';
import { applyRecord, hydrateEvents, initialState, isBusy, reduce, resetTimeline } from '../dist/js/store.js';

function ev(seq, type, data = {}) {
  return { v: 1, id: `e${seq}`, seq, ts: '2026-01-01T00:00:00Z', session_id: 'ses_t', parent_id: null, type, data };
}
function feed(state, ...records) {
  return records.reduce((s, r) => applyRecord(s, r), state);
}
function eventRec(seq, type, data) {
  return { type: 'event', event: ev(seq, type, data) };
}

test('stream_delta accumulates by item and kind, then clears on message/assistant', () => {
  let s = initialState();
  s = feed(
    s,
    { type: 'stream_delta', item_id: 'step-1', kind: 'reasoning', delta: 'think ' },
    { type: 'stream_delta', item_id: 'step-1', kind: 'reasoning', delta: 'more' },
    { type: 'stream_delta', item_id: 'step-1', kind: 'text', delta: 'Hel' },
    { type: 'stream_delta', item_id: 'step-1', kind: 'text', delta: 'lo' },
  );
  assert.deepEqual(s.stream['step-1'], { text: 'Hello', reasoning: 'think more' });
  s = feed(
    s,
    eventRec(1, 'message/assistant', {
      blocks: [
        { type: 'reasoning', text: 'think more' },
        { type: 'text', text: 'Hello' },
        { type: 'tool_call', id: 'c1', name: 'read', arguments: { path: 'a.txt' } },
      ],
      usage: { input_tokens: 10, output_tokens: 2 },
      stop_reason: 'tool_calls',
    }),
  );
  assert.deepEqual(s.stream, {}, 'stream buffers are cleared once the committed message arrives');
  assert.equal(s.items.length, 1);
  assert.equal(s.items[0].kind, 'assistant');
  assert.equal(s.items[0].text, 'Hello');
  assert.equal(s.items[0].reasoning, 'think more');
  assert.equal(s.toolNames.c1, 'read');
});

test('tool/call and tool/result pair up; duplicate events are ignored', () => {
  let s = initialState();
  s = feed(
    s,
    eventRec(1, 'tool/call', { call_id: 'c1', name: 'shell', args: { command: 'cargo test' } }),
    eventRec(1, 'tool/call', { call_id: 'c1', name: 'shell', args: { command: 'cargo test' } }), // dup
  );
  assert.equal(s.items.length, 1);
  assert.equal(s.items[0].status, 'running');
  assert.equal(isBusy(s), false);

  s = feed(
    s,
    eventRec(2, 'tool/result', {
      call_id: 'c1',
      status: 'error',
      exit_code: 101,
      preview: 'test failed',
      truncated: true,
      duration_ms: 42,
    }),
  );
  assert.equal(s.items.length, 1);
  assert.equal(s.items[0].status, 'error');
  assert.equal(s.items[0].exit_code, 101);
  assert.equal(s.items[0].preview, 'test failed');
  assert.equal(s.items[0].truncated, true);
  assert.equal(s.items[0].duration_ms, 42);
  assert.equal(s.events.length, 2);
  assert.equal(s.lastSeq, 2);
});

test('orphan tool/result still renders a card using the name learned from the assistant message', () => {
  let s = initialState();
  s = feed(
    s,
    eventRec(1, 'message/assistant', {
      blocks: [{ type: 'tool_call', id: 'c9', name: 'verify', arguments: {} }],
      stop_reason: 'tool_calls',
    }),
  );
  assert.equal(s.items.length, 0, 'tool-call-only assistant message adds no empty bubble');
  s = feed(s, eventRec(2, 'tool/result', { call_id: 'c9', status: 'ok', preview: 'ok' }));
  assert.equal(s.items.length, 1);
  assert.equal(s.items[0].name, 'verify');
  assert.equal(s.items[0].status, 'ok');
});

test('approval requests are deduped, answered locally, and cleared when the turn ends', () => {
  let s = initialState();
  const req = {
    type: 'approval_request',
    id: 'apr-1',
    call_id: 'c2',
    tool: 'shell',
    action: 'shell.exec',
    resource: 'cargo test',
    reason: 'needs approval',
    preview: '$ cargo test',
  };
  s = feed(s, req, req);
  assert.equal(s.pendingApprovals.length, 1);
  s = reduce(s, { type: 'approval/answer', id: 'apr-1', decision: 'allow_once', feedback: null });
  assert.equal(s.pendingApprovals.length, 0);
  assert.equal(s.approvalHistory.length, 1);
  assert.equal(s.approvalHistory[0].decision, 'allow_once');
  assert.equal(s.approvalHistory[0].resource, 'cargo test');

  s = feed(s, { ...req, id: 'apr-2', call_id: 'c3', rememberable: false });
  assert.equal(s.pendingApprovals.length, 1);
  assert.equal(s.pendingApprovals[0].rememberable, false, 'non-rememberable flag is kept for the modal');
  s = feed(s, eventRec(5, 'turn/ended', { outcome: 'cancelled' }));
  assert.equal(s.pendingApprovals.length, 0, 'pending approvals never outlive a turn');
  assert.equal(s.outcome.outcome, 'cancelled');
});

test('plan, verify gate, verifier verdict, usage and notices', () => {
  let s = initialState();
  s = feed(
    s,
    eventRec(1, 'turn/started', { input: 'fix bug' }),
    eventRec(2, 'plan/updated', { goal: 'fix bug', done_criteria: ['tests pass'], steps: ['read', 'edit', 'verify'] }),
  );
  assert.equal(isBusy(s), true);
  assert.equal(s.items[0].kind, 'user');
  assert.equal(s.plan.goal, 'fix bug');
  assert.deepEqual(s.plan.steps, ['read', 'edit', 'verify']);

  s = feed(
    s,
    eventRec(3, 'usage/reported', { input_tokens: 100, output_tokens: 20, cache_read_tokens: 80, cache_creation_tokens: 0 }),
    eventRec(4, 'verify/required', { attempt: 1, files_changed: true, hint: 'run verify' }),
    eventRec(5, 'verify/result', { call_id: 'c1', passed: false, status: 'error', exit_code: 101, summary: 'tests failed' }),
    eventRec(6, 'verify/result', { call_id: 'c2', passed: true, status: 'ok', exit_code: 0, summary: 'tests ok' }),
    eventRec(7, 'verifier/verdict', { pass: false, failures: ['no evidence'], evidence: [] }),
    eventRec(8, 'loop/detected', { kind: 'repeated_call', message: 'same call 3x' }),
    eventRec(9, 'scope/violation', { path: 'src/a.rs', allowed: ['tests/**'] }),
    eventRec(10, 'turn/ended', { outcome: 'finished', text: 'done', verified: 'passed', verifier: 'pass' }),
  );
  assert.equal(s.verify.status, 'passed');
  assert.equal(s.verify.verifier.pass, false);
  assert.deepEqual(s.verify.verifier.failures, ['no evidence']);
  assert.deepEqual(s.usage, { input: 100, output: 20, cacheRead: 80, cacheWrite: 0, requests: 1 });
  assert.equal(s.outcome.outcome, 'finished');
  assert.equal(s.outcome.verified, 'passed');
  assert.equal(isBusy(s), false);
  const notices = s.items.filter((i) => i.kind === 'notice');
  const titles = notices.map((n) => n.title);
  assert.ok(titles.includes('Verification required'));
  assert.ok(titles.includes('Verification failed'));
  assert.ok(titles.includes('Verification passed'));
  assert.ok(titles.includes('Independent verifier: rejected'));
  assert.ok(titles.includes('Loop guard'));
  assert.ok(titles.includes('Scope violation'));
});

test('failed responses become errors + toasts; toasts can be dismissed', () => {
  let s = initialState();
  s = feed(s, { type: 'response', id: 'c1', command: 'set_policy_mode', success: false, error: 'cannot change mid-session' });
  assert.equal(s.errors.length, 1);
  assert.equal(s.errors[0].command, 'set_policy_mode');
  assert.equal(s.toasts.length, 1);
  assert.match(s.toasts[0].text, /cannot change mid-session/);
  s = reduce(s, { type: 'toast/dismiss', id: s.toasts[0].id });
  assert.equal(s.toasts.length, 0);
  // successful responses are ignored
  s = feed(s, { type: 'response', id: 'c2', command: 'get_state', success: true, data: {} });
  assert.equal(s.errors.length, 1);
});

test('hydrateEvents rebuilds the timeline from history and dedupes live events by seq', () => {
  let s = initialState({ connection: 'connected' });
  const history = [
    ev(1, 'session/created', { cwd: '/w', model: 'mock' }),
    ev(2, 'turn/started', { input: 'old question' }),
    ev(3, 'message/user', { content: 'old question' }),
    ev(4, 'message/assistant', { blocks: [{ type: 'text', text: 'old answer' }], usage: { input_tokens: 5, output_tokens: 2 } }),
    ev(5, 'turn/ended', { outcome: 'finished', text: 'old answer', verified: 'not_required' }),
  ];
  s = hydrateEvents(s, history);
  assert.equal(s.events.length, 5);
  assert.equal(s.lastSeq, 5);
  assert.equal(s.items.length, 2);
  assert.equal(s.items[0].kind, 'user');
  assert.equal(s.items[1].kind, 'assistant');
  assert.equal(s.outcome.text, 'old answer');
  assert.equal(s.connection, 'connected');

  // A live event with an already-seen seq is ignored (no duplicates after hydrate + tick).
  s = feed(s, eventRec(5, 'turn/ended', { outcome: 'finished', text: 'old answer' }));
  assert.equal(s.events.length, 5);
  assert.equal(s.items.length, 2);

  // New live events append normally.
  s = feed(s, eventRec(6, 'turn/started', { input: 'new question' }));
  assert.equal(s.events.length, 6);
  assert.equal(s.items.length, 3);
  assert.equal(isBusy(s), true);
});

test('diagnostics/published populates problems, clean passes replace them, unavailable degrades', () => {
  let s = initialState();
  s = feed(
    s,
    eventRec(1, 'diagnostics/published', {
      source: 'lsp',
      round: 1,
      available: true,
      files: ['src/a.rs'],
      requested: ['src/a.rs'],
      diagnostics: [
        { file: 'src/a.rs', line: 2, character: 4, severity: 'error', message: 'bad token', code: 'E001', source: 'fake-lsp' },
        { file: 'src/a.rs', line: 3, character: 0, severity: 'warning', message: 'unused' },
      ],
      errors: 1,
      warnings: 1,
      total: 2,
      note: null,
    }),
  );
  assert.equal(s.problems.length, 2);
  assert.deepEqual(
    [s.problemInfo.source, s.problemInfo.round, s.problemInfo.errors, s.problemInfo.warnings, s.problemInfo.total],
    ['lsp', 1, 1, 1, 2],
  );
  assert.equal(s.problems[0].file, 'src/a.rs');
  assert.equal(s.problems[0].line, 2);
  assert.equal(s.problems[0].character, 4);
  assert.equal(s.problems[0].code, 'E001');
  assert.equal(s.problems[1].code, null);
  const errNotice = s.items.find((i) => i.kind === 'notice' && i.level === 'error');
  assert.ok(errNotice, 'errors add a notice item');
  assert.match(errNotice.title, /LSP diagnostics: 1 error/);
  assert.match(errNotice.detail, /src\/a\.rs:2:4 bad token/);

  // The diagnostics gate interception adds a warning notice.
  s = feed(s, eventRec(2, 'diagnostics/required', { attempt: 1, errors: 1, hint: 'fix errors' }));
  assert.ok(s.items.some((i) => i.kind === 'notice' && i.title === 'Diagnostics gate'));

  // A clean pass replaces the problem list and adds no notice.
  const itemsBefore = s.items.length;
  s = feed(
    s,
    eventRec(3, 'diagnostics/published', {
      source: 'lsp',
      round: 2,
      available: true,
      files: ['src/a.rs'],
      diagnostics: [],
      errors: 0,
      warnings: 0,
      total: 0,
      note: null,
    }),
  );
  assert.equal(s.problems.length, 0);
  assert.equal(s.problemInfo.round, 2);
  assert.equal(s.problemInfo.errors, 0);
  assert.equal(s.items.length, itemsBefore);

  // A timeout note is preserved in the info banner.
  s = feed(
    s,
    eventRec(4, 'diagnostics/published', {
      source: 'lsp',
      round: 3,
      available: true,
      diagnostics: [],
      errors: 0,
      warnings: 0,
      total: 0,
      note: 'no diagnostics published within 8000 ms',
    }),
  );
  assert.equal(s.problemInfo.note, 'no diagnostics published within 8000 ms');

  // Unavailable server: no problems, reason recorded, info notice.
  s = feed(s, eventRec(5, 'diagnostics/unavailable', { source: 'lsp', round: 4, reason: 'failed to start rust-analyzer' }));
  assert.equal(s.problemUnavailable, 'failed to start rust-analyzer');
  assert.ok(s.items.some((i) => i.kind === 'notice' && i.title === 'LSP diagnostics unavailable'));

  // timeline/reset clears diagnostics state.
  s = resetTimeline(s);
  assert.deepEqual(s.problems, []);
  assert.equal(s.problemInfo, null);
  assert.equal(s.problemUnavailable, null);
});

test('rpc/exit and timeline/reset clean transient state', () => {
  let s = initialState({ connection: 'connected', sessionId: 'ses_1', providerName: 'mock', busy: true });
  s = feed(s, { type: 'approval_request', id: 'apr-1', tool: 'shell' });
  s = reduce(s, { type: 'rpc/exit' });
  assert.equal(s.connection, 'exited');
  assert.equal(s.busy, false);
  assert.equal(s.pendingApprovals.length, 0);
  s = resetTimeline(s);
  assert.equal(s.connection, 'exited');
  assert.equal(s.sessionId, null);
  assert.deepEqual(s.items, []);
});

test('context/edit from the model-managed context tool becomes an info notice', () => {
  let s = initialState();
  s = feed(
    s,
    eventRec(1, 'context/edit', {
      action: 'drop',
      from: 2,
      to: 3,
      messages: 2,
      tokens_before_est: 5000,
      tokens_after_est: 1200,
      tokens_saved_est: 3800,
      source: 'model',
      call_id: 'c2',
    }),
  );
  let notice = s.items.find((i) => i.kind === 'notice');
  assert.ok(notice, 'drop notice expected');
  assert.equal(notice.title, 'Context edited by model');
  assert.match(notice.detail, /#2–#3 \(2 message\(s\)\) dropped · ~3800 tokens saved/);

  s = feed(
    s,
    eventRec(2, 'context/edit', {
      action: 'replace',
      from: 1,
      to: 3,
      messages: 3,
      summary_chars: 50,
      tokens_saved_est: 900,
      source: 'model',
      call_id: 'c3',
    }),
  );
  const replace = s.items.filter((i) => i.kind === 'notice').pop();
  assert.equal(replace.title, 'Context edited by model');
  assert.match(replace.detail, /#1–#3 \(3 message\(s\)\) replaced by a 50-char summary · ~900 tokens saved/);
});
