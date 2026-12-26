import test from 'node:test';
import assert from 'node:assert/strict';
import { applyRecord, initialState, reduce } from '../dist/js/store.js';

function ev(seq, type, data = {}) {
  return { v: 1, id: `e${seq}`, seq, ts: '2026-01-01T00:00:00Z', session_id: 'ses_t', parent_id: null, type, data };
}
function feed(state, ...events) {
  return events.reduce((st, e) => applyRecord(st, { type: 'event', event: e }), state);
}

test('subagent/started + subagent/ended fold into app.subagents', () => {
  let s = initialState();
  assert.deepEqual(s.subagents, []);
  s = feed(s, ev(1, 'subagent/started', { call_id: 'c1', task: 'find x', model: 'm-1', max_steps: 5, read_only: true, timeout_ms: 1000, depth: 1 }));
  assert.equal(s.subagents.length, 1);
  assert.equal(s.subagents[0].status, 'running');
  assert.equal(s.subagents[0].task, 'find x');
  assert.equal(s.subagents[0].model, 'm-1');
  assert.equal(s.subagents[0].steps, undefined);
  s = feed(s, ev(2, 'subagent/ended', {
      call_id: 'c1',
      outcome: 'finished',
      steps: 3,
      duration_ms: 1200,
      events_file: 'f.jsonl',
      input_tokens: 10,
      output_tokens: 5,
      cache_read_tokens: 2,
      cache_creation_tokens: 0,
      requests: 1,
    }));
  assert.equal(s.subagents.length, 1, 'ended updates the existing entry');
  assert.equal(s.subagents[0].status, 'finished');
  assert.equal(s.subagents[0].steps, 3);
  assert.equal(s.subagents[0].duration_ms, 1200);
  assert.equal(s.subagents[0].output_tokens, 5);
  assert.equal(s.subagents[0].events_file, 'f.jsonl');
  assert.equal(s.subagents[0].task, 'find x', 'started fields are kept');
});

test('subagent/ended without a prior started still records the subagent (replayed history)', () => {
  let s = initialState();
  s = feed(s, ev(1, 'subagent/ended', { call_id: 'c2', outcome: 'error', steps: 1, duration_ms: 10 }));
  assert.equal(s.subagents.length, 1);
  assert.equal(s.subagents[0].status, 'error');
});

test('context/usage event stores the latest context snapshot', () => {
  let s = initialState();
  assert.equal(s.context, null);
  s = feed(s, ev(1, 'context/usage', {
      context_window: 32000,
      reported_input_tokens: 2000,
      reported_output_tokens: 64,
      cache_read_tokens: 900,
      cache_creation_tokens: 0,
      estimated: { system: 100, tools_builtin: 400, messages: 1500, total: 2000 },
      reserve_tokens: 1024,
      safety_tokens: 2048,
    }));
  assert.equal(s.context.reported_input_tokens, 2000);
  assert.equal(s.context.context_window, 32000);
  assert.equal(s.context.estimated.messages, 1500);
  assert.equal(s.context.seq, 1);
  // A newer snapshot replaces the previous one.
  s = feed(s, ev(2, 'context/usage', { context_window: 32000, reported_input_tokens: 2500, estimated: {} }));
  assert.equal(s.context.reported_input_tokens, 2500);
  assert.equal(s.context.seq, 2);
});

test('timeline reset clears subagents and context (new chat)', () => {
  let s = initialState();
  s = reduce(s, { type: 'event', event: ev(1, 'subagent/started', { call_id: 'c1', task: 't' }) });
  s = reduce(s, { type: 'event', event: ev(2, 'context/usage', { reported_input_tokens: 10 }) });
  s = reduce(s, { type: 'timeline/reset' });
  assert.deepEqual(s.subagents, []);
  assert.equal(s.context, null);
});
