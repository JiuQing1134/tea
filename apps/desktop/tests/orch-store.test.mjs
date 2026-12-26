import test from 'node:test';
import assert from 'node:assert/strict';
import { initialState, reduce } from '../dist/js/store.js';
import { RpcClient } from '../dist/js/rpc-client.js';
import { MockTransport } from '../dist/js/mock-transport.js';

const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitFor(fn, label = 'condition', timeout = 4000) {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    if (fn()) return;
    await wait(5);
  }
  throw new Error(`timeout waiting for ${label}`);
}

function task(over = {}) {
  return {
    id: 'task_a',
    item_id: 'item_inbox',
    title: 'Do something',
    prompt: 'do something',
    status: 'queued',
    session_id: 'ses_task_a',
    created_at: 100,
    updated_at: 100,
    started_at: null,
    finished_at: null,
    model: 'mock-agent',
    steps: 0,
    tool_calls: 0,
    input_tokens: 0,
    output_tokens: 0,
    cache_read_tokens: 0,
    duration_ms: null,
    summary: null,
    error: null,
    report: null,
    ...over,
  };
}

test('task_update upserts tasks, task_delta accumulates, terminal status clears the buffer', () => {
  let st = initialState();
  st = reduce(st, { type: 'rpc/record', record: { type: 'task_update', task: task() } });
  assert.equal(st.orch.tasks.length, 1);
  assert.equal(st.orch.tasks[0].status, 'queued');

  st = reduce(st, { type: 'rpc/record', record: { type: 'task_update', task: task({ status: 'running', started_at: 101 }) } });
  assert.equal(st.orch.tasks.length, 1, 'same id updates in place');
  assert.equal(st.orch.tasks[0].status, 'running');

  st = reduce(st, { type: 'rpc/record', record: { type: 'task_delta', task_id: 'task_a', kind: 'text', delta: 'Hel' } });
  st = reduce(st, { type: 'rpc/record', record: { type: 'task_delta', task_id: 'task_a', kind: 'text', delta: 'lo' } });
  assert.equal(st.orch.streams.task_a, 'Hello');

  st = reduce(st, { type: 'rpc/record', record: { type: 'task_update', task: task({ status: 'done', summary: 'ok' }) } });
  assert.equal(st.orch.tasks[0].status, 'done');
  assert.equal(st.orch.streams.task_a, undefined, 'terminal status clears the live delta buffer');

  // A second task gets appended; orch/items and orch/tasks actions replace slices.
  st = reduce(st, {
    type: 'rpc/record',
    record: { type: 'task_update', task: task({ id: 'task_b', title: 'Second' }) },
  });
  assert.deepEqual(st.orch.tasks.map((t) => t.id), ['task_a', 'task_b']);

  const items = [{ id: 'item_inbox', title: 'Inbox', goal: '', brief: '', projects: [], created_at: 1, updated_at: 1 }];
  st = reduce(st, { type: 'orch/items', items });
  assert.equal(st.orch.items, items);
  assert.equal(st.orch.tasks.length, 2, 'items update keeps tasks');

  st = reduce(st, { type: 'orch/tasks', tasks: [task({ id: 'task_c' })] });
  assert.deepEqual(st.orch.tasks.map((t) => t.id), ['task_c']);

  // Single-task upsert action (used for dispatch / cancel / steer responses).
  st = reduce(st, { type: 'orch/task', task: task({ id: 'task_d', status: 'paused' }) });
  assert.deepEqual(st.orch.tasks.map((t) => t.id), ['task_c', 'task_d']);
});

test('task-scoped approval_request carries task_id and is answered like a normal approval', () => {
  let st = initialState();
  st = reduce(st, {
    type: 'rpc/record',
    record: {
      type: 'approval_request',
      id: 'apr-task-1',
      task_id: 'task_a',
      call_id: 'call_1',
      tool: 'shell',
      action: 'shell.exec',
      resource: 'cargo test',
      reason: 'needs approval',
      preview: '$ cargo test',
      rememberable: true,
    },
  });
  assert.equal(st.pendingApprovals.length, 1);
  assert.equal(st.pendingApprovals[0].task_id, 'task_a');

  // Regular chat approvals default task_id to null.
  st = reduce(st, {
    type: 'rpc/record',
    record: { type: 'approval_request', id: 'apr-chat-1', call_id: 'c2', tool: 'read', action: 'fs.read', resource: 'a.txt' },
  });
  assert.equal(st.pendingApprovals[1].task_id, null);

  st = reduce(st, { type: 'approval/answer', id: 'apr-task-1', decision: 'allow_once', feedback: null });
  assert.deepEqual(st.pendingApprovals.map((a) => a.id), ['apr-chat-1']);
  assert.equal(st.approvalHistory.at(-1).decision, 'allow_once');
  assert.equal(st.approvalHistory.at(-1).task_id, undefined, 'history shape stays unchanged');
});

test('resetTimeline preserves orchestrator items/tasks across session restarts', () => {
  let st = initialState();
  st = reduce(st, { type: 'orch/items', items: [{ id: 'item_x', title: 'X' }] });
  st = reduce(st, { type: 'rpc/record', record: { type: 'task_update', task: task() } });
  st = reduce(st, { type: 'rpc/record', record: { type: 'task_delta', task_id: 'task_a', delta: 'partial' } });
  st = reduce(st, { type: 'connection', status: 'connected' });
  const next = reduce(st, { type: 'timeline/reset' });
  assert.equal(next.orch.items.length, 1);
  assert.equal(next.orch.tasks.length, 1);
  assert.deepEqual(next.orch.streams, {}, 'transient task deltas are dropped on reset');
  assert.equal(next.items.length, 0);
});

test('mock transport: dispatch → task_update running/waiting_approval → approve → done with report', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  let state = initialState();
  const approvals = [];
  const statuses = [];
  const client = new RpcClient(transport, {
    onRecord(record) {
      state = reduce(state, { type: 'rpc/record', record });
      if (record.type === 'task_update' && record.task) statuses.push(record.task.status);
      if (record.type === 'approval_request' && record.task_id) {
        approvals.push(record);
        void client.approvalResponse(record.id, 'allow_once');
      }
    },
  });

  const items = await client.itemList();
  assert.equal(items.success, true);
  assert.ok(items.data.items.some((i) => i.id === 'item_release' && i.title === 'Release notes brief'));
  state = reduce(state, { type: 'orch/items', items: items.data.items });
  const listed = await client.taskList();
  assert.equal(listed.success, true);
  assert.equal(listed.data.tasks[0].status, 'done');
  state = reduce(state, { type: 'orch/tasks', tasks: listed.data.tasks });

  const disp = await client.taskDispatch({ prompt: 'Write the release brief', item_id: 'item_release' });
  assert.equal(disp.success, true);
  assert.equal(disp.data.task.status, 'queued');
  assert.equal(disp.data.item.id, 'item_release');
  const taskId = disp.data.task.id;
  state = reduce(state, { type: 'orch/task', task: disp.data.task });

  await waitFor(() => approvals.length === 1, 'task approval request');
  assert.equal(approvals[0].task_id, taskId);
  assert.equal(approvals[0].tool, 'shell');
  assert.ok(statuses.includes('waiting_approval'), 'task_update waiting_approval was emitted');

  await waitFor(
    () => {
      const t = state.orch.tasks.find((x) => x.id === taskId);
      return t && t.status === 'done';
    },
    'task done',
  );
  const done = state.orch.tasks.find((x) => x.id === taskId);
  assert.equal(statuses[0], 'running');
  assert.ok(statuses.includes('waiting_approval'));
  assert.equal(statuses.at(-1), 'done');
  assert.equal(done.report.files[0], 'docs/notes.md');
  assert.ok(done.report.verification.join(' ').includes('cargo test'));
  assert.deepEqual(done.report.risks, []);
  assert.ok(done.steps >= 3 && done.input_tokens > 0);
  assert.equal(state.orch.streams[taskId], undefined, 'delta buffer cleared once done');

  // Follow-up steer on a finished task starts another turn and completes again.
  const steer = await client.taskSteer(taskId, 'make it shorter');
  assert.equal(steer.success, true);
  assert.equal(steer.data.task.status, 'running');
  await waitFor(
    () => {
      const t = state.orch.tasks.find((x) => x.id === taskId);
      return t && t.status === 'done' && String(t.summary || '').includes('make it shorter');
    },
    'steered follow-up done',
  );
});

test('mock transport: item CRUD, pause/cancel, deny approval, and steer on cancelled task', async () => {
  const transport = new MockTransport({ delayMs: 0, workspace: '/w' });
  const records = [];
  const client = new RpcClient(transport, { onRecord: (r) => records.push(r) });

  const created = await client.itemCreate({ title: 'Quarterly report', goal: 'Draft Q4', brief: 'One page' });
  assert.equal(created.success, true);
  const itemId = created.data.item.id;
  const upd = await client.itemUpdate(itemId, { goal: 'Draft Q4 summary', projects: ['/p'] });
  assert.equal(upd.success, true);
  assert.equal(upd.data.item.goal, 'Draft Q4 summary');
  assert.deepEqual(upd.data.item.projects, ['/p']);

  // Dispatch into the new item; deny the approval → task done with a risk note.
  const disp = await client.taskDispatch({ prompt: 'Draft the report', item_id: itemId });
  const taskId = disp.data.task.id;
  await waitFor(() => records.some((r) => r.type === 'approval_request' && r.task_id === taskId), 'approval for task');
  const apr = records.find((r) => r.type === 'approval_request' && r.task_id === taskId);
  await client.approvalResponse(apr.id, 'deny_with_feedback', 'do not run tests');
  await waitFor(
    () => records.some((r) => r.type === 'task_update' && r.task.id === taskId && r.task.status === 'done'),
    'denied task done',
  );
  const done = records.filter((r) => r.type === 'task_update' && r.task.id === taskId).at(-1).task;
  assert.ok(done.summary.includes('Approval was denied'));
  assert.ok(done.report.risks.length >= 1);

  // Second task: pause while waiting for approval, then steer to resume.
  const d2 = await client.taskDispatch({ prompt: 'Second task', item_id: itemId });
  const t2 = d2.data.task.id;
  await waitFor(() => records.some((r) => r.type === 'task_update' && r.task.id === t2 && r.task.status === 'waiting_approval'), 't2 waiting');
  const paused = await client.taskPause(t2);
  assert.equal(paused.success, true);
  assert.equal(paused.data.task.status, 'paused');
  const st2 = await client.taskSteer(t2, 'continue please');
  assert.equal(st2.success, true);
  assert.equal(st2.data.task.status, 'running');
  await waitFor(() => records.some((r) => r.type === 'task_update' && r.task.id === t2 && r.task.status === 'done' && String(r.task.summary).includes('continue please')), 't2 done after steer');

  // Third task: cancel then steer is rejected.
  const d3 = await client.taskDispatch({ prompt: 'Third task', item_id: itemId });
  const t3 = d3.data.task.id;
  const cancelled = await client.taskCancel(t3);
  assert.equal(cancelled.success, true);
  assert.equal(cancelled.data.task.status, 'cancelled');
  const bad = await client.taskSteer(t3, 'resume?');
  assert.equal(bad.success, false);
  assert.match(bad.error, /cancelled/);

  // Deleting the item removes its tasks.
  const del = await client.itemDelete(itemId);
  assert.equal(del.success, true);
  const tl = await client.taskList(itemId);
  assert.equal(tl.success, true);
  assert.equal(tl.data.tasks.length, 0);
});
