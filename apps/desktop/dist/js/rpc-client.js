// JSONL RPC client: line parsing, request/response correlation by `id`, and
// transport abstraction. Works with the Tauri host transport and the in-browser
// mock transport alike.

export function parseLine(line) {
  const trimmed = String(line ?? '').trim();
  if (!trimmed) return { ok: false, error: 'empty line' };
  try {
    const value = JSON.parse(trimmed);
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
      return { ok: false, error: 'record must be a JSON object' };
    }
    return { ok: true, value };
  } catch (e) {
    return { ok: false, error: String((e && e.message) || e) };
  }
}

export class RpcClient {
  /**
   * @param transport { start(opts), sendLine(line), stop(), onLine(cb), onLog(cb), onExit(cb) }
   * @param handlers { onRecord(record), onLog(entry), onExit(info), onProtocolError(message) }
   */
  constructor(transport, handlers = {}) {
    this.transport = transport;
    this.handlers = handlers;
    this.nextId = 1;
    this.pending = new Map();
    this.started = false;
    transport.onLine((line) => this.handleLine(line));
    transport.onLog((entry) => {
      if (this.handlers.onLog) this.handlers.onLog(entry);
    });
    transport.onExit((info) => {
      this.started = false;
      this.rejectAll(`rpc exited${info && info.code !== undefined && info.code !== null ? ` (code ${info.code})` : ''}`);
      if (this.handlers.onExit) this.handlers.onExit(info);
    });
  }

  async start(opts) {
    this.started = true;
    return this.transport.start(opts);
  }

  async stop() {
    this.started = false;
    return this.transport.stop();
  }

  /** Send a command; resolves with the matching `response` record (never rejects on RPC-level failure). */
  send(command, { timeoutMs = 30000 } = {}) {
    const id = `c${this.nextId++}`;
    const payload = { id, ...command };
    return new Promise((resolve, reject) => {
      let timer = null;
      if (timeoutMs > 0) {
        timer = setTimeout(() => {
          if (this.pending.has(id)) {
            this.pending.delete(id);
            resolve({
              type: 'response',
              id,
              command: command.type,
              success: false,
              error: `timed out waiting for response to ${command.type}`,
            });
          }
        }, timeoutMs);
        if (timer && typeof timer.unref === 'function') timer.unref();
      }
      this.pending.set(id, { resolve, reject, timer, command: command.type });
      const fail = (e) => {
        const p = this.pending.get(id);
        if (!p) return;
        this.pending.delete(id);
        if (p.timer) clearTimeout(p.timer);
        resolve({
          type: 'response',
          id,
          command: command.type,
          success: false,
          error: String((e && e.message) || e),
        });
      };
      try {
        const res = this.transport.sendLine(JSON.stringify(payload));
        if (res && typeof res.then === 'function') res.then(undefined, fail);
      } catch (e) {
        fail(e);
      }
    });
  }

  handleLine(line) {
    const parsed = parseLine(line);
    if (!parsed.ok) {
      if (this.handlers.onProtocolError) this.handlers.onProtocolError(parsed.error);
      return null;
    }
    return this.handleRecord(parsed.value);
  }

  handleRecord(record) {
    if (
      record &&
      record.type === 'response' &&
      record.id !== undefined &&
      record.id !== null &&
      this.pending.has(record.id)
    ) {
      const p = this.pending.get(record.id);
      this.pending.delete(record.id);
      if (p.timer) clearTimeout(p.timer);
      p.resolve(record);
    }
    if (this.handlers.onRecord) this.handlers.onRecord(record);
    return record;
  }

  rejectAll(reason) {
    for (const [id, p] of this.pending) {
      this.pending.delete(id);
      if (p.timer) clearTimeout(p.timer);
      p.resolve({ type: 'response', id, command: p.command, success: false, error: reason });
    }
  }

  // Convenience wrappers -----------------------------------------------------
  getState() {
    return this.send({ type: 'get_state' });
  }
  getEvents(afterSeq = 0, limit = 2000) {
    return this.send({ type: 'get_events', after_seq: afterSeq, limit });
  }
  prompt(text) {
    return this.send({ type: 'prompt', text }, { timeoutMs: 15000 });
  }
  cancel() {
    return this.send({ type: 'cancel' });
  }
  approvalResponse(requestId, decision, feedback) {
    const cmd = { type: 'approval_response', request_id: requestId, decision };
    if (feedback !== undefined && feedback !== null && feedback !== '') cmd.feedback = feedback;
    return this.send(cmd);
  }
  setPolicyMode(mode) {
    return this.send({ type: 'set_policy_mode', mode });
  }
  shutdown() {
    return this.send({ type: 'shutdown' }, { timeoutMs: 5000 });
  }

  // --- orchestrator (Items / Tasks) ----------------------------------------
  itemList() {
    return this.send({ type: 'item_list' }, { timeoutMs: 8000 });
  }
  itemCreate(item) {
    const cmd = { type: 'item_create', title: item.title };
    if (item.goal !== undefined) cmd.goal = item.goal;
    if (item.brief !== undefined) cmd.brief = item.brief;
    if (item.projects !== undefined) cmd.projects = item.projects;
    return this.send(cmd, { timeoutMs: 10000 });
  }
  itemUpdate(itemId, patch = {}) {
    const cmd = { type: 'item_update', item_id: itemId };
    for (const k of ['title', 'goal', 'brief', 'projects']) {
      if (patch[k] !== undefined) cmd[k] = patch[k];
    }
    return this.send(cmd, { timeoutMs: 10000 });
  }
  itemDelete(itemId) {
    return this.send({ type: 'item_delete', item_id: itemId }, { timeoutMs: 10000 });
  }
  taskList(itemId) {
    const cmd = { type: 'task_list' };
    if (itemId) cmd.item_id = itemId;
    return this.send(cmd, { timeoutMs: 8000 });
  }
  taskGet(taskId) {
    return this.send({ type: 'task_get', task_id: taskId }, { timeoutMs: 8000 });
  }
  taskDispatch(payload) {
    const cmd = { type: 'task_dispatch', prompt: payload.prompt };
    if (payload.item_id) cmd.item_id = payload.item_id;
    if (payload.item_title) cmd.item_title = payload.item_title;
    if (payload.title) cmd.title = payload.title;
    if (payload.isolate !== undefined && payload.isolate !== null) cmd.isolate = !!payload.isolate;
    return this.send(cmd, { timeoutMs: 15000 });
  }
  taskCancel(taskId) {
    return this.send({ type: 'task_cancel', task_id: taskId }, { timeoutMs: 10000 });
  }
  taskPause(taskId) {
    return this.send({ type: 'task_pause', task_id: taskId }, { timeoutMs: 10000 });
  }
  taskSteer(taskId, text) {
    return this.send({ type: 'task_steer', task_id: taskId, text }, { timeoutMs: 15000 });
  }
  taskCleanup(taskId, opts = {}) {
    const cmd = { type: 'task_cleanup', task_id: taskId };
    if (opts.force) cmd.force = true;
    if (opts.delete_branch) cmd.delete_branch = true;
    return this.send(cmd, { timeoutMs: 15000 });
  }
  taskDiff(taskId) {
    return this.send({ type: 'task_diff', task_id: taskId }, { timeoutMs: 15000 });
  }
}
