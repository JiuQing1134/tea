// In-browser mock of the `tessera rpc` sidecar.
//
// Used when the UI runs in a plain browser (no Tauri host) — both for demos and
// automated Playwright walkthroughs. It speaks the same JSONL record protocol:
//   response / event / approval_request / stream_delta
// and simulates realistic turns: plan → read → shell (approval) → verify → done.
// It also implements the orchestrator (Bunny-style Items / Tasks) commands:
// item_* / task_* plus pushed task_update + task_delta records and task-scoped
// approval_request records (with task_id).

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function chunkText(text, size = 7) {
  const out = [];
  for (let i = 0; i < text.length; i += size) out.push(text.slice(i, i + size));
  return out;
}

export class MockTransport {
  constructor({ delayMs = 18, workspace = '/demo/tessera-workspace' } = {}) {
    this.delayMs = delayMs;
    this.workspace = workspace;
    this.sessionId = `ses_mock_${Math.random().toString(36).slice(2, 10)}`;
    this.events = [];
    this.seq = 0;
    this.activeTurn = false;
    this.lastOutcome = null;
    this.policyMode = 'workspace-write';
    this.provider = 'mock';
    this.model = 'mock-agent';
    this._lineCb = null;
    this._logCb = null;
    this._exitCb = null;
    this._approvals = new Map(); // request_id -> resolve(decision)
    this._approvalTask = new Map(); // request_id -> task_id (for task approvals)
    this._aprCounter = 0;
    this._callCounter = 0;
    this._cancel = false;
    this._closed = false;
    this._turnChain = Promise.resolve();
    this._promptCount = 0;
    this._diagRound = 0;
    // Orchestrator state persists across start() (workspace-global items/tasks).
    this._steerQueue = new Map();
    this._taskApprovalsUsed = false;
    this._seedOrch();
  }

  // --- transport interface --------------------------------------------------
  onLine(cb) {
    this._lineCb = cb;
  }
  onLog(cb) {
    this._logCb = cb;
  }
  onExit(cb) {
    this._exitCb = cb;
  }

  async start(opts = {}) {
    // Each start() models a fresh sidecar process (the UI may restart it to
    // begin a new session or resume an old one on the same transport object).
    this._closed = false;
    this._cancel = false;
    this.activeTurn = false;
    this._approvals.clear();
    this.events = [];
    this.seq = 0;
    this.lastOutcome = null;
    this._promptCount = 0;
    this._diagRound = 0;
    this.workspace = opts.cwd || this.workspace;
    this.provider = opts.provider || 'mock';
    this.model = opts.model || 'mock-agent';
    this.policyMode = opts.policy_mode || 'workspace-write';
    if (!opts.resume) {
      this.sessionId = `ses_mock_${Math.random().toString(36).slice(2, 10)}`;
    }
    this._seed(Boolean(opts.resume), opts.resume);
    this._log(`mock rpc started (session ${this.sessionId}, workspace ${this.workspace})`);
    return { pid: 0, bin: 'mock', cwd: this.workspace, args: ['rpc', '--cwd', this.workspace] };
  }

  async sendLine(line) {
    if (this._closed) throw new Error('mock rpc is closed');
    let cmd;
    try {
      cmd = JSON.parse(line);
    } catch (e) {
      this._emit({ type: 'response', id: null, command: 'parse', success: false, error: `invalid JSON: ${e.message}` });
      return;
    }
    this._handle(cmd);
  }

  async stop() {
    if (this._closed) return { stopping: false };
    this._closed = true;
    this._cancel = true;
    for (const [, resolve] of this._approvals) {
      resolve({ decision: 'deny', feedback: 'shutdown' });
    }
    this._approvals.clear();
    if (this._exitCb) {
      setTimeout(() => this._exitCb({ pid: 0, code: 0, success: true }), 0);
    }
    return { stopping: true, pid: 0 };
  }

  // --- helpers --------------------------------------------------------------
  _emit(record) {
    if (this._lineCb) this._lineCb(JSON.stringify(record));
  }

  _log(line) {
    if (this._logCb) this._logCb({ stream: 'stderr', line });
  }

  _pushEvent(type, data = {}, tsOverride) {
    this.seq += 1;
    const ev = {
      v: 1,
      id: `evt_mock_${this.seq}`,
      seq: this.seq,
      ts: tsOverride || new Date().toISOString(),
      session_id: this.sessionId,
      parent_id: null,
      type,
      data,
    };
    this.events.push(ev);
    return ev;
  }

  _event(type, data = {}) {
    const ev = this._pushEvent(type, data);
    this._emit({ type: 'event', event: ev });
    return ev;
  }

  _seed(resume, resumeId) {
    const old = new Date(Date.now() - 3600_000).toISOString();
    if (resume) {
      this.sessionId = resumeId || `ses_prev_${Math.random().toString(36).slice(2, 8)}`;
      this._pushEvent('session/created', { cwd: this.workspace, model: this.model, provider: this.provider, transport: 'rpc' }, old);
      this._pushEvent(
        'turn/started',
        { input: 'Summarize what this workspace contains.' },
        old,
      );
      this._pushEvent('message/user', { content: 'Summarize what this workspace contains.' }, old);
      this._pushEvent(
        'message/assistant',
        { blocks: [{ type: 'text', text: 'It is a small demo workspace with a README and a sample Rust library.' }], usage: { input_tokens: 900, output_tokens: 24, cache_read_tokens: 640, cache_creation_tokens: 0 }, stop_reason: 'stop' },
        old,
      );
      this._pushEvent('turn/ended', { outcome: 'finished', text: 'It is a small demo workspace with a README and a sample Rust library.', verified: 'not_required', verifier: 'not_run' }, old);
      this._pushEvent('session/resumed', { cwd: this.workspace, model: this.model, provider: this.provider, transport: 'rpc', recovered_orphan_calls: [] });
      this._log(`mock rpc resumed (session ${this.sessionId}): historical events are not re-streamed; call get_events to hydrate`);
    } else {
      this._pushEvent('session/created', {
        cwd: this.workspace,
        model: this.model,
        provider: this.provider,
        transport: 'rpc',
        trusted: false,
        project_config_loaded: false,
      });
    }
  }

  _respond(id, command, success, data, error) {
    const rec = { type: 'response', id, command, success };
    if (data !== undefined) rec.data = data;
    if (error !== undefined) rec.error = error;
    this._emit(rec);
  }

  _handle(cmd) {
    const id = cmd.id ?? null;
    const type = cmd.type;
    switch (type) {
      case 'get_state':
        this._respond(id, 'get_state', true, {
          session_id: this.sessionId,
          workspace: this.workspace,
          provider: this.provider,
          model: this.model,
          policy_mode: this.policyMode,
          active_turn: this.activeTurn,
          last_seq: this.seq,
          event_count: this.events.length,
          last_outcome: this.lastOutcome,
        });
        break;
      case 'get_events': {
        const after = Number(cmd.after_seq) || 0;
        const limit = Math.min(Math.max(Number(cmd.limit) || 500, 1), 5000);
        const events = this.events.filter((e) => e.seq > after).slice(0, limit);
        this._respond(id, 'get_events', true, { events, last_seq: this.seq, count: events.length });
        break;
      }
      case 'prompt': {
        if (this.activeTurn) {
          this._respond(id, 'prompt', false, undefined, 'turn already running');
          break;
        }
        const text = String(cmd.text ?? '');
        this._respond(id, 'prompt', true, { accepted: true });
        this.activeTurn = true;
        this.lastOutcome = null;
        this._cancel = false;
        this._promptCount += 1;
        this._turnChain = this._turnChain.then(() => this._runTurn(text)).catch(() => {});
        break;
      }
      case 'cancel': {
        const was = this.activeTurn;
        if (was) this._cancel = true;
        for (const [, resolve] of this._approvals) resolve({ decision: 'deny', feedback: 'cancelled' });
        this._approvals.clear();
        this._respond(id, 'cancel', true, { cancelled: was });
        break;
      }
      case 'compact': {
        if (this.activeTurn) {
          this._respond(id, 'compact', false, undefined, 'turn already running');
          break;
        }
        const total = this.events.filter((e) => e.type === 'message/user' || e.type === 'message/assistant').length;
        const msgs = Math.max(0, total - (this._compactDrop || 0));
        if (msgs <= 3) {
          this._respond(id, 'compact', true, { compacted: false, reason: 'nothing to compact', before_messages: msgs });
          break;
        }
        const dropped = Math.max(1, Math.floor(msgs / 2));
        this._compactDrop = (this._compactDrop || 0) + dropped;
        this._event('context/compacted', { manual: true, before_messages: msgs, after_messages: msgs - dropped, dropped_messages: dropped, evidence_records: 1, summary_chars: 120, llm_summary: false });
        this._event('context/checkpoint', { goal: 'demo', pending_asks: [], in_progress: [], next: [], done: ['compact (demo)'], decisions: [], constraints: [], exact_identifiers: [], unverified: [] });
        this._respond(id, 'compact', true, { compacted: true, before_messages: msgs, after_messages: msgs - dropped, dropped_messages: dropped, evidence_records: 1, summary_chars: 120, llm_summary: false });
        break;
      }
      case 'approval_response': {
        const rid = cmd.request_id;
        const resolve = this._approvals.get(rid);
        if (!resolve) {
          this._respond(id, 'approval_response', false, undefined, `no pending approval for \`${rid}\``);
          break;
        }
        this._approvals.delete(rid);
        this._approvalTask.delete(rid);
        this._respond(id, 'approval_response', true, { accepted: true, request_id: rid });
        resolve({ decision: cmd.decision, feedback: cmd.feedback });
        break;
      }
      case 'item_list':
        this._respond(id, 'item_list', true, { items: this._clone(this._items) });
        break;
      case 'item_create': {
        const title = String(cmd.title ?? '').trim();
        if (!title) {
          this._respond(id, 'item_create', false, undefined, 'item title must not be empty');
          break;
        }
        const now = Math.floor(Date.now() / 1000);
        const item = {
          id: `item_${Math.random().toString(36).slice(2, 9)}`,
          title,
          goal: String(cmd.goal ?? ''),
          brief: String(cmd.brief ?? ''),
          projects: Array.isArray(cmd.projects) ? cmd.projects.filter((p) => typeof p === 'string') : [],
          created_at: now,
          updated_at: now,
        };
        this._items = [item, ...this._items];
        this._respond(id, 'item_create', true, { item: this._clone(item) });
        break;
      }
      case 'item_update': {
        const item = this._items.find((i) => i.id === cmd.item_id);
        if (!item) {
          this._respond(id, 'item_update', false, undefined, `no such item: ${cmd.item_id}`);
          break;
        }
        if (cmd.title !== undefined) {
          const t = String(cmd.title).trim();
          if (!t) {
            this._respond(id, 'item_update', false, undefined, 'item title must not be empty');
            break;
          }
          item.title = t;
        }
        if (cmd.goal !== undefined) item.goal = String(cmd.goal);
        if (cmd.brief !== undefined) item.brief = String(cmd.brief);
        if (cmd.projects !== undefined && Array.isArray(cmd.projects)) {
          item.projects = cmd.projects.filter((p) => typeof p === 'string');
        }
        item.updated_at = Math.floor(Date.now() / 1000);
        this._respond(id, 'item_update', true, { item: this._clone(item) });
        break;
      }
      case 'item_delete': {
        const item = this._items.find((i) => i.id === cmd.item_id);
        if (!item) {
          this._respond(id, 'item_delete', false, undefined, `no such item: ${cmd.item_id}`);
          break;
        }
        const gone = this._tasks.filter((t) => t.item_id === item.id).map((t) => t.id);
        for (const tid of gone) {
          this._resolveTaskApprovals(tid, { decision: 'deny', feedback: 'item deleted' });
          this._steerQueue.delete(tid);
        }
        this._tasks = this._tasks.filter((t) => t.item_id !== item.id);
        this._items = this._items.filter((i) => i.id !== item.id);
        this._respond(id, 'item_delete', true, { deleted: true });
        break;
      }
      case 'task_list': {
        const list = cmd.item_id ? this._tasks.filter((t) => t.item_id === cmd.item_id) : this._tasks;
        this._respond(id, 'task_list', true, { tasks: this._clone(list) });
        break;
      }
      case 'task_get': {
        const task = this._taskById(cmd.task_id);
        if (!task) this._respond(id, 'task_get', false, undefined, `no such task: ${cmd.task_id}`);
        else this._respond(id, 'task_get', true, { task: this._clone(task) });
        break;
      }
      case 'task_dispatch': {
        const prompt = String(cmd.prompt ?? '').trim();
        if (!prompt) {
          this._respond(id, 'task_dispatch', false, undefined, 'prompt must not be empty');
          break;
        }
        let item = cmd.item_id ? this._items.find((i) => i.id === cmd.item_id) : null;
        if (cmd.item_id && !item) {
          this._respond(id, 'task_dispatch', false, undefined, `no such item: ${cmd.item_id}`);
          break;
        }
        if (!item && cmd.item_title) {
          const wanted = String(cmd.item_title).trim() || 'Inbox';
          item = this._items.find((i) => i.title === wanted) || null;
          if (!item) {
            const nowT = Math.floor(Date.now() / 1000);
            item = {
              id: `item_${Math.random().toString(36).slice(2, 9)}`,
              title: wanted,
              goal: '',
              brief: '',
              projects: [],
              created_at: nowT,
              updated_at: nowT,
            };
            this._items = [item, ...this._items];
          }
        }
        if (!item) {
          item = this._items.find((i) => i.title === 'Inbox');
          if (!item) {
            const nowT = Math.floor(Date.now() / 1000);
            item = { id: 'item_inbox', title: 'Inbox', goal: 'Quick requests and one-off tasks', brief: '', projects: [], created_at: nowT, updated_at: nowT };
            this._items = [item, ...this._items];
          }
        }
        const now = Math.floor(Date.now() / 1000);
        const title = String(cmd.title ?? '').trim() || (prompt.length > 48 ? `${prompt.slice(0, 47)}…` : prompt);
        const taskId = `task_${Math.random().toString(36).slice(2, 9)}`;
        const isolate = cmd.isolate === undefined || cmd.isolate === null ? true : !!cmd.isolate;
        const worktree = isolate
          ? {
              path: `${String(this.workspace).replace(/\/+$/, '')}/.tessera/worktrees/${taskId}`,
              branch: `tessera/${taskId}`,
              base_ref: 'HEAD',
            }
          : null;
        const task = {
          id: taskId,
          item_id: item.id,
          title,
          prompt,
          status: 'queued',
          session_id: `ses_task_${Math.random().toString(36).slice(2, 10)}`,
          isolate,
          worktree,
          created_at: now,
          updated_at: now,
          started_at: null,
          finished_at: null,
          model: this.model,
          steps: 0,
          tool_calls: 0,
          input_tokens: 0,
          output_tokens: 0,
          cache_read_tokens: 0,
          duration_ms: null,
          summary: null,
          error: null,
          report: null,
        };
        item.updated_at = now;
        this._tasks = [task, ...this._tasks];
        this._respond(id, 'task_dispatch', true, { task: this._clone(task), item: this._clone(item) });
        void this._runMockTask(task.id);
        break;
      }
      case 'task_cancel': {
        const task = this._taskById(cmd.task_id);
        if (!task) {
          this._respond(id, 'task_cancel', false, undefined, `no such task: ${cmd.task_id}`);
          break;
        }
        if (['queued', 'running', 'waiting_approval'].includes(task.status)) {
          const now = Math.floor(Date.now() / 1000);
          task.status = 'cancelled';
          task.updated_at = now;
          task.finished_at = now;
          task.error = 'cancelled by user';
          this._resolveTaskApprovals(task.id, { decision: 'deny', feedback: 'cancelled' });
          this._emitTask(task);
        }
        this._respond(id, 'task_cancel', true, { task: this._clone(task) });
        break;
      }
      case 'task_pause': {
        const task = this._taskById(cmd.task_id);
        if (!task) {
          this._respond(id, 'task_pause', false, undefined, `no such task: ${cmd.task_id}`);
          break;
        }
        if (['queued', 'running', 'waiting_approval'].includes(task.status)) {
          task.status = 'paused';
          task.updated_at = Math.floor(Date.now() / 1000);
          this._resolveTaskApprovals(task.id, { decision: 'deny', feedback: 'task paused' });
          this._emitTask(task);
        }
        this._respond(id, 'task_pause', true, { task: this._clone(task) });
        break;
      }
      case 'task_steer': {
        const task = this._taskById(cmd.task_id);
        if (!task) {
          this._respond(id, 'task_steer', false, undefined, `no such task: ${cmd.task_id}`);
          break;
        }
        const text = String(cmd.text ?? '').trim();
        if (!text) {
          this._respond(id, 'task_steer', false, undefined, 'steer text must not be empty');
          break;
        }
        if (task.status === 'cancelled') {
          this._respond(id, 'task_steer', false, undefined, 'cancelled task cannot be resumed');
          break;
        }
        if (['queued', 'running', 'waiting_approval'].includes(task.status)) {
          const q = this._steerQueue.get(task.id) || [];
          q.push(text);
          this._steerQueue.set(task.id, q);
          this._respond(id, 'task_steer', true, { task: this._clone(task) });
          break;
        }
        // paused / done / failed → start a follow-up turn on the same task.
        task.status = 'running';
        task.updated_at = Math.floor(Date.now() / 1000);
        task.finished_at = null;
        task.error = null;
        this._emitTask(task);
        this._respond(id, 'task_steer', true, { task: this._clone(task) });
        void this._runTaskFollowup(task.id, text);
        break;
      }
      case 'task_cleanup': {
        const task = this._taskById(cmd.task_id);
        if (!task) {
          this._respond(id, 'task_cleanup', false, undefined, `no such task: ${cmd.task_id}`);
          break;
        }
        if (['queued', 'running', 'waiting_approval'].includes(task.status) && !cmd.force) {
          this._respond(id, 'task_cleanup', false, undefined, `task is still active (${task.status}); cancel/pause it first or pass force`);
          break;
        }
        if (!task.worktree) {
          this._respond(id, 'task_cleanup', false, undefined, 'task has no worktree to clean up');
          break;
        }
        if (['queued', 'running', 'waiting_approval'].includes(task.status)) {
          task.status = 'cancelled';
          task.error = 'cancelled by cleanup';
          task.finished_at = Math.floor(Date.now() / 1000);
          this._resolveTaskApprovals(task.id, { decision: 'deny', feedback: 'cleaned up' });
        }
        task.worktree = null;
        task.updated_at = Math.floor(Date.now() / 1000);
        this._emitTask(task);
        this._respond(id, 'task_cleanup', true, { task: this._clone(task) });
        break;
      }
      case 'task_diff': {
        const task = this._taskById(cmd.task_id);
        if (!task) {
          this._respond(id, 'task_diff', false, undefined, `no such task: ${cmd.task_id}`);
          break;
        }
        if (!task.worktree) {
          this._respond(id, 'task_diff', false, undefined, 'task has no worktree');
          break;
        }
        const diff = task.worktree.branch === 'tessera/task_seed_done'
          ? 'diff --git a/docs/notes.md b/docs/notes.md\n--- a/docs/notes.md\n+++ b/docs/notes.md\n@@ -3,3 +3,4 @@\n - Planner + verifier gates are on by default.\n+- Task worktree change: summarized the demo workspace.\n - Office documents are generated natively in Rust.\n'
          : `diff --git a/docs/notes.md b/docs/notes.md\n--- a/docs/notes.md\n+++ b/docs/notes.md\n@@ -3,3 +3,4 @@\n - Planner + verifier gates are on by default.\n+${task.summary || 'Task change.'}\n - Office documents are generated natively in Rust.\n`;
        this._respond(id, 'task_diff', true, { diff });
        break;
      }
      case 'set_policy_mode':
        this._respond(
          id,
          'set_policy_mode',
          false,
          undefined,
          `policy mode \`${cmd.policy_mode || cmd.mode}\` cannot be changed mid-session in RPC v1; start a new session`,
        );
        break;
      case 'shutdown': {
        this._cancel = true;
        for (const [, resolve] of this._approvals) resolve({ decision: 'deny', feedback: 'shutdown' });
        this._approvals.clear();
        this._respond(id, 'shutdown', true, { bye: true });
        this._closed = true;
        if (this._exitCb) {
          setTimeout(() => this._exitCb({ pid: 0, code: 0, success: true }), 0);
        }
        break;
      }
      default:
        this._respond(id, String(type || 'unknown'), false, undefined, `invalid command: unknown type \`${type}\``);
    }
  }

  async _pause(multiplier = 1) {
    if (this.delayMs <= 0) return;
    await sleep(this.delayMs * multiplier);
  }

  _interrupted() {
    return this._cancel || this._closed;
  }

  _endCancelled() {
    this.activeTurn = false;
    this._event('error', { scope: 'turn', code: 'cancelled', message: 'cancelled by caller' });
    this._event('turn/ended', { outcome: 'cancelled' });
    this.lastOutcome = 'cancelled';
  }

  async _stream(itemId, kind, text) {
    for (const chunk of chunkText(text)) {
      if (this._interrupted()) return false;
      this._emit({ type: 'stream_delta', item_id: itemId, kind, delta: chunk });
      await this._pause(0.6);
    }
    return !this._interrupted();
  }

  _usage(input, output, cacheRead) {
    const u = { input_tokens: input, output_tokens: output, cache_read_tokens: cacheRead, cache_creation_tokens: 0 };
    this._event('usage/reported', u);
    // Mirrors the kernel's `context/usage` event (exact provider prompt total + raw category split).
    const total = input + cacheRead;
    const fixed = { system: 1400, rules: 120, memory: 0, skills: 180, volatile: 24, tools_builtin: 2600, tools_mcp: 0 };
    const fixedSum = Object.values(fixed).reduce((a, b) => a + b, 0);
    this._event('context/usage', {
      context_window: 32000,
      reported_input_tokens: total,
      reported_output_tokens: output,
      cache_read_tokens: cacheRead,
      cache_creation_tokens: 0,
      estimated: { ...fixed, messages: Math.max(80, total - fixedSum), total },
      reserve_tokens: 1024,
      safety_tokens: 2048,
    });
    return u;
  }

  /** Publish a language-server style diagnostics pass (Problems panel demo). */
  _publishDiagnostics(diagnostics) {
    this._diagRound += 1;
    const errors = diagnostics.filter((d) => d.severity === 'error').length;
    const warnings = diagnostics.filter((d) => d.severity === 'warning').length;
    const files = [...new Set(diagnostics.map((d) => d.file))];
    this._event('diagnostics/published', {
      source: 'mock-lsp',
      round: this._diagRound,
      available: true,
      requested: files,
      files,
      diagnostics,
      errors,
      warnings,
      total: diagnostics.length,
      note: null,
    });
  }

  _waitApproval(record) {
    return new Promise((resolve) => {
      this._approvals.set(record.id, resolve);
      if (record.task_id) this._approvalTask.set(record.id, record.task_id);
      this._emit(record);
    });
  }

  // --- orchestrator (Items / Tasks) mock helpers ---------------------------
  _clone(v) {
    return JSON.parse(JSON.stringify(v));
  }

  _seedOrch() {
    const now = Math.floor(Date.now() / 1000);
    const old = now - 5400;
    this._items = [
      {
        id: 'item_release',
        title: 'Release notes brief',
        goal: "Summarize this week's changes into a one-page brief",
        brief: 'Deliverables: docs/notes.md · Keep it under one page.',
        projects: [],
        created_at: old - 600,
        updated_at: now - 1200,
      },
      {
        id: 'item_inbox',
        title: 'Inbox',
        goal: 'Quick requests and one-off tasks',
        brief: '',
        projects: [],
        created_at: old - 900,
        updated_at: old - 600,
      },
    ];
    this._tasks = [
      {
        id: 'task_seed_done',
        item_id: 'item_release',
        title: 'Summarize recent changes into docs/notes.md',
        prompt: 'Read README.md and docs/notes.md, then summarize the release notes in one short brief.',
        status: 'done',
        session_id: 'ses_task_seed01',
        isolate: true,
        worktree: {
          path: '/demo/tessera-workspace/.tessera/worktrees/task_seed_done',
          branch: 'tessera/task_seed_done',
          base_ref: 'HEAD',
        },
        created_at: old - 300,
        updated_at: old - 120,
        started_at: old - 290,
        finished_at: old - 120,
        model: this.model,
        steps: 3,
        tool_calls: 2,
        input_tokens: 3120,
        output_tokens: 214,
        cache_read_tokens: 2048,
        duration_ms: 4210,
        summary: 'Drafted the one-page release brief in docs/notes.md.',
        error: null,
        report: {
          summary: 'Drafted the one-page release brief in docs/notes.md.',
          files: ['docs/notes.md'],
          verification: ['read: README.md (ok)', 'verify: cargo test passed — 3 passed, 0 failed'],
          risks: [],
        },
      },
    ];
  }

  _taskById(id) {
    return this._tasks.find((t) => t.id === id) || null;
  }

  _emitTask(task) {
    if (this._closed) return;
    this._emit({ type: 'task_update', task: this._clone(task) });
  }

  _resolveTaskApprovals(taskId, result) {
    for (const [rid, resolve] of [...this._approvals.entries()]) {
      if (this._approvalTask.get(rid) === taskId) {
        this._approvals.delete(rid);
        this._approvalTask.delete(rid);
        resolve(result);
      }
    }
  }

  _taskDeltaStream(taskId, text) {
    return (async () => {
      for (const chunk of chunkText(text, 6)) {
        const t = this._taskById(taskId);
        if (!t || t.status === 'cancelled' || t.status === 'paused') return false;
        if (this._closed) return false;
        this._emit({ type: 'task_delta', task_id: taskId, kind: 'text', delta: chunk });
        await sleep(Math.max(8, this.delayMs * 0.7));
      }
      const t = this._taskById(taskId);
      return !!t && t.status !== 'cancelled' && t.status !== 'paused' && !this._closed;
    })();
  }

  async _runMockTask(taskId) {
    const task = this._taskById(taskId);
    if (!task) return;
    await sleep(Math.max(140, this.delayMs * 9));
    if (task.status === 'cancelled' || task.status === 'paused' || this._closed) return;
    const started = Date.now();
    const now = Math.floor(started / 1000);
    task.status = 'running';
    task.started_at = now;
    task.updated_at = now;
    this._emitTask(task);

    if (!(await this._taskDeltaStream(taskId, 'Reading the workspace files and planning the change. '))) return;

    let approved = true;
    let denyFeedback = '';
    const needApproval = true; // every dispatched task asks once for its shell step
    if (needApproval) {
      task.status = 'waiting_approval';
      task.updated_at = Math.floor(Date.now() / 1000);
      this._emitTask(task);
      const record = {
        type: 'approval_request',
        id: `apr-task-${++this._aprCounter}`,
        task_id: taskId,
        call_id: `call_${++this._callCounter}`,
        tool: 'shell',
        action: 'shell.exec',
        resource: 'cargo test',
        reason: 'Running a shell command requires approval in workspace-write mode.',
        preview: `$ cargo test\n\n(task workspace: ${task.worktree ? task.worktree.path : 'project root'})`,
        rememberable: true,
      };
      const res = await this._waitApproval(record);
      if (task.status === 'cancelled' || task.status === 'paused' || this._closed) return;
      task.status = 'running';
      task.updated_at = Math.floor(Date.now() / 1000);
      this._emitTask(task);
      const dec = res && res.decision === 'deny_with_feedback' ? 'deny' : res && res.decision;
      approved = dec !== 'deny';
      denyFeedback = (res && res.feedback) || '';
    }

    const step2 = approved
      ? 'Running `cargo test` … tests passed (3 passed, 0 failed). '
      : 'Skipping `cargo test` because approval was denied. ';
    if (!(await this._taskDeltaStream(taskId, step2))) return;
    if (!(await this._taskDeltaStream(taskId, 'Writing the summary and report.'))) return;

    const queued = this._steerQueue.get(taskId) || [];
    this._steerQueue.delete(taskId);
    for (const text of queued) {
      if (!(await this._taskDeltaStream(taskId, ` Follow-up: ${text}`))) return;
    }

    const item = this._items.find((i) => i.id === task.item_id);
    const files = item && item.id === 'item_release' ? ['docs/notes.md'] : ['README.md'];
    const done = Math.floor(Date.now() / 1000);
    task.status = 'done';
    task.finished_at = done;
    task.updated_at = done;
    task.steps = 3 + (queued.length ? 1 : 0);
    task.tool_calls = approved ? 2 : 1;
    task.input_tokens = 3620;
    task.output_tokens = 236;
    task.cache_read_tokens = 2560;
    task.duration_ms = Date.now() - started;
    task.summary = approved
      ? 'Completed the task, ran `cargo test` with approval, and verified the result.'
      : `Approval was denied${denyFeedback ? ` (${denyFeedback})` : ''}; the task finished without running the shell command.`;
    if (queued.length) task.summary += ` Follow-up applied: ${queued.join('; ')}`;
    task.report = {
      summary: task.summary,
      files,
      verification: approved
        ? ['read: README.md (ok)', 'shell: cargo test (exit 0)', 'verify: cargo test passed — 3 passed, 0 failed']
        : ['read: README.md (ok)', 'shell: skipped (approval denied)'],
      risks: approved ? [] : ['verification skipped: shell command was denied'],
    };
    this._emitTask(task);
  }

  async _runTaskFollowup(taskId, text) {
    const task = this._taskById(taskId);
    if (!task) return;
    await sleep(Math.max(100, this.delayMs * 6));
    if (task.status !== 'running' || this._closed) return;
    if (!(await this._taskDeltaStream(taskId, `Follow-up: ${text}`))) return;
    if (task.status !== 'running' || this._closed) return;
    const done = Math.floor(Date.now() / 1000);
    task.status = 'done';
    task.finished_at = done;
    task.updated_at = done;
    task.steps = (task.steps || 0) + 1;
    task.output_tokens = (task.output_tokens || 0) + 96;
    task.duration_ms = (task.duration_ms || 0) + 1800;
    task.summary = `${task.summary || ''} Follow-up applied: ${text}`.trim();
    const prev = task.report || { summary: '', files: ['README.md'], verification: [], risks: [] };
    task.report = {
      ...prev,
      summary: task.summary,
      verification: [...(prev.verification || []), `follow-up: ${text}`],
    };
    this._emitTask(task);
  }

  async _runTurn(input) {
    const lc = input.toLowerCase();
    const officeTask = lc.includes('office') || lc.includes('docx') || lc.includes('pptx') || lc.includes('xlsx');
    const failTask = lc.includes('fail') || lc.includes('broken');

    this._event('turn/started', { input });
    this._event('message/user', { content: input });
    if (/subagent|子代理/i.test(input)) {
      // Demo data for the composer's subagents chip + live-events panel.
      const sid = `call_sub_${++this._callCounter}`;
      this._event('subagent/started', { call_id: sid, task: input.slice(0, 160), model: this.model, max_steps: 6, read_only: true, timeout_ms: 60000, depth: 1 });
      const childEvents = [
        { kind: 'step/started', summary: 'step 1' },
        { kind: 'tool/call', summary: 'read {"path":"README.md"}' },
        { kind: 'tool/result', summary: 'ok # Tessera Demo Workspace…' },
        { kind: 'message/assistant', summary: 'The README describes a tiny sample Rust project.' },
        { kind: 'step/started', summary: 'step 2' },
        { kind: 'turn/ended', summary: 'finished' },
      ];
      childEvents.forEach((ev, i) => {
        setTimeout(() => {
          if (this._closed) return;
          this._event('subagent/event', { call_id: sid, seq: i + 1, kind: ev.kind, summary: ev.summary });
        }, 100 * (i + 1));
      });
      setTimeout(() => {
        if (this._closed) return;
        this._event('subagent/ended', {
          call_id: sid,
          outcome: 'finished',
          steps: 2,
          duration_ms: 1900,
          events_file: '',
          input_tokens: 520,
          output_tokens: 96,
          cache_read_tokens: 300,
          cache_creation_tokens: 0,
          requests: 2,
        });
      }, Math.max(800, this.delayMs * 30));
    }
    await this._pause(1.5);
    if (this._interrupted()) return this._endCancelled();

    this._event('plan/updated', {
      goal: input.slice(0, 140),
      done_criteria: [
        'Identify the relevant files before editing',
        'Run the project verification command',
        'Report the outcome with evidence',
      ],
      steps: [
        'Inspect the workspace files',
        officeTask ? 'Create the office document with office_create' : 'Run the test suite (requires approval)',
        'Verify the result and summarize',
      ],
    });

    // --- Step 1: read ---------------------------------------------------------
    this._event('step/started', { step: 1, model: this.model });
    const think1 = 'Let me inspect the workspace before making any changes.';
    const text1 = 'I will start by reading the project README to understand the layout.';
    if (!(await this._stream('step-1', 'reasoning', think1))) return this._suspendOrCancel();
    if (!(await this._stream('step-1', 'text', text1))) return this._suspendOrCancel();
    const call1 = `call_${++this._callCounter}`;
    let usage1 = this._usage(1240, 64, 896);
    this._event('message/assistant', {
      blocks: [
        { type: 'reasoning', text: think1 },
        { type: 'text', text: text1 },
        { type: 'tool_call', id: call1, name: 'read', arguments: { path: 'README.md' } },
      ],
      usage: usage1,
      stop_reason: 'tool_calls',
    });
    this._event('tool/call', { call_id: call1, name: 'read', args: { path: 'README.md' } });
    await this._pause(4);
    if (this._interrupted()) return this._suspendOrCancel();
    this._event('tool/result', {
      call_id: call1,
      status: 'ok',
      preview: '# Tessera Demo Workspace\n\nA tiny sample project used by the desktop walkthrough.\n\n- `src/lib.rs` — sample library\n- `tests/` — unit tests\n',
      truncated: false,
      duration_ms: 3,
    });

    // Language-server style diagnostics pass (Problems panel).
    if (!officeTask) {
      const seedWarning = {
        file: 'src/lib.rs',
        line: 4,
        character: 8,
        severity: 'warning',
        message: 'unused variable: `seed`',
        code: 'unused_variables',
        source: 'mock-lsp',
      };
      const diags = failTask
        ? [
            {
              file: 'tests/demo.rs',
              line: 5,
              character: 20,
              severity: 'error',
              message: 'mismatched types: expected `i32`, found `&str`',
              code: 'E0308',
              source: 'mock-lsp',
            },
            seedWarning,
          ]
        : [seedWarning];
      await this._pause(1);
      if (this._interrupted()) return this._suspendOrCancel();
      this._publishDiagnostics(diags);
    }

    // --- Step 2: shell (approval) OR office create -----------------------------
    this._event('step/started', { step: 2, model: this.model });
    if (officeTask) {
      const callO = `call_${++this._callCounter}`;
      const textO = 'I will generate the Word document from the outline, then run the structural office check.';
      if (!(await this._stream('step-2', 'text', textO))) return this._suspendOrCancel();
      this._usage(1520, 72, 1100);
      this._event('message/assistant', {
        blocks: [
          { type: 'text', text: textO },
          { type: 'tool_call', id: callO, name: 'office_create', arguments: { path: 'docs/demo.docx', markdown: '# Quarterly Report\n\n- Revenue grew 12%\n- Churn fell to 3%\n' } },
        ],
        usage: { input_tokens: 1520, output_tokens: 72, cache_read_tokens: 1100, cache_creation_tokens: 0 },
        stop_reason: 'tool_calls',
      });
      this._event('tool/call', { call_id: callO, name: 'office_create', args: { path: 'docs/demo.docx', format: 'docx' } });
      await this._pause(5);
      this._event('tool/result', {
        call_id: callO,
        status: 'ok',
        preview: `[pre-image: none]\ncreated docs/demo.docx (3 paragraphs)\n[pre-image: art_${callO}; revert with revert(path="docs/demo.docx", artifact="art_${callO}")]`,
        artifact: `art_${callO}`,
        duration_ms: 38,
      });
      this._event('file/changed', { call_id: callO, tool: 'office_create', path: 'docs/demo.docx', artifact: `art_${callO}`, scope_violation: false });

      const callC = `call_${++this._callCounter}`;
      this._event('step/started', { step: 3, model: this.model });
      const textC = 'Now run office_check to confirm the document has no unresolved placeholders.';
      if (!(await this._stream('step-3', 'text', textC))) return this._suspendOrCancel();
      this._event('message/assistant', {
        blocks: [{ type: 'text', text: textC }, { type: 'tool_call', id: callC, name: 'office_check', arguments: { path: 'docs/demo.docx' } }],
        usage: { input_tokens: 1700, output_tokens: 40, cache_read_tokens: 1300, cache_creation_tokens: 0 },
        stop_reason: 'tool_calls',
      });
      this._event('tool/call', { call_id: callC, name: 'office_check', args: { path: 'docs/demo.docx' } });
      await this._pause(4);
      this._event('tool/result', { call_id: callC, status: 'ok', preview: 'format: docx\nxml_parts: 6\nunresolved_placeholders: none\nproblems: none', duration_ms: 21 });
      this._event('verify/result', { call_id: callC, kind: 'office_check', passed: true, status: 'ok', summary: 'docx: no unresolved placeholders; 1 / 1 checks passed' });
      this._event('step/started', { step: 4, model: this.model });
      const finalText = 'Created `docs/demo.docx` from the outline. The structural office check passed and the file previews cleanly in the Office tab.';
      if (!(await this._stream('step-4', 'text', finalText))) return this._suspendOrCancel();
      this._usage(1850, 46, 1400);
      this._event('message/assistant', {
        blocks: [{ type: 'text', text: finalText }],
        usage: { input_tokens: 1850, output_tokens: 46, cache_read_tokens: 1400, cache_creation_tokens: 0 },
        stop_reason: 'stop',
      });
      this.activeTurn = false;
      this.lastOutcome = 'finished';
      this._event('turn/ended', { outcome: 'finished', text: finalText, verified: 'passed', verifier: 'not_run' });
      return;
    }

    const text2 = 'Next I will run the test suite. This needs your approval before executing a shell command.';
    if (!(await this._stream('step-2', 'text', text2))) return this._suspendOrCancel();
    const call2 = `call_${++this._callCounter}`;
    const usage2 = this._usage(1610, 58, 1180);
    this._event('message/assistant', {
      blocks: [
        { type: 'text', text: text2 },
        { type: 'tool_call', id: call2, name: 'shell', arguments: { command: 'cargo test' } },
      ],
      usage: usage2,
      stop_reason: 'tool_calls',
    });
    this._event('tool/call', { call_id: call2, name: 'shell', args: { command: 'cargo test' } });
    await this._pause(2);
    if (this._interrupted()) return this._suspendOrCancel();

    const apr = {
      type: 'approval_request',
      id: `apr-${++this._aprCounter}`,
      call_id: call2,
      tool: 'shell',
      action: 'shell.exec',
      resource: 'cargo test',
      reason: 'Running a shell command requires approval in workspace-write mode.',
      preview: '$ cargo test\n\n(cwd: workspace root; runs the project test suite)',
      rememberable: true,
    };
    this._event('approval/requested', { call_id: call2, tool: 'shell', action: 'shell.exec', resource: 'cargo test', reason: apr.reason, preview: apr.preview });
    const { decision, feedback } = await this._waitApproval(apr);
    const normalized = decision === 'deny_with_feedback' ? 'deny' : decision;
    const decidedLabel =
      normalized === 'allow_once'
        ? 'allow_once'
        : normalized === 'allow_session'
          ? 'allow_session'
          : normalized === 'allow_always'
            ? 'allow_always'
            : 'deny';
    this._event('approval/decided', { call_id: call2, tool: 'shell', decision: decidedLabel, action: 'shell.exec', resource: 'cargo test' });

    if (this._interrupted()) return this._suspendOrCancel();

    if (decidedLabel === 'deny') {
      const why = feedback ? ` (${feedback})` : '';
      this._event('tool/result', {
        call_id: call2,
        status: 'denied',
        preview: `[approval: denied]${why}`,
        duration_ms: 1,
      });
      this._event('step/started', { step: 3, model: this.model });
      const textDeny = `Understood — I will not run \`cargo test\`${why}. Tell me how you would like to proceed (for example, approve a read-only check or adjust the command).`;
      if (!(await this._stream('step-3', 'text', textDeny))) return this._suspendOrCancel();
      this._usage(1900, 44, 1500);
      this._event('message/assistant', {
        blocks: [{ type: 'text', text: textDeny }],
        usage: { input_tokens: 1900, output_tokens: 44, cache_read_tokens: 1500, cache_creation_tokens: 0 },
        stop_reason: 'stop',
      });
      this.activeTurn = false;
      this.lastOutcome = 'finished';
      this._event('turn/ended', { outcome: 'finished', text: textDeny, verified: 'not_required', verifier: 'not_run' });
      return;
    }

    await this._pause(6);
    if (this._interrupted()) return this._suspendOrCancel();
    if (failTask) {
      this._event('tool/result', {
        call_id: call2,
        status: 'error',
        exit_code: 101,
        preview: 'running 3 tests\ntest result: FAILED. 1 passed; 2 failed\n\n---- demo::fails stdout ----\nassertion `left == right` failed: left: 1, right: 2',
        duration_ms: 912,
      });
    } else {
      this._event('tool/result', {
        call_id: call2,
        status: 'ok',
        exit_code: 0,
        preview: '   Compiling demo v0.1.0\n    Finished `test` profile in 0.31s\nrunning 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored',
        duration_ms: 842,
      });
    }

    // --- Step 3: verify --------------------------------------------------------
    this._event('step/started', { step: 3, model: this.model });
    const text3 = failTask
      ? 'The test suite failed, so the work is not done yet. I will record the failure, run the verify tool for the structured result, and report it honestly instead of claiming success.'
      : 'The tests pass. Let me run the verify tool so the completion gate has structured evidence.';
    if (!(await this._stream('step-3', 'text', text3))) return this._suspendOrCancel();
    const call3 = `call_${++this._callCounter}`;
    this._usage(2100, 70, 1700);
    this._event('message/assistant', {
      blocks: [
        { type: 'text', text: text3 },
        { type: 'tool_call', id: call3, name: 'verify', arguments: {} },
      ],
      usage: { input_tokens: 2100, output_tokens: 70, cache_read_tokens: 1700, cache_creation_tokens: 0 },
      stop_reason: 'tool_calls',
    });
    this._event('tool/call', { call_id: call3, name: 'verify', args: {} });
    await this._pause(5);
    if (failTask) {
      this._event('tool/result', {
        call_id: call3,
        status: 'error',
        exit_code: 101,
        preview: 'cargo test: FAILED (exit 101)\n4 tests: 1 passed, 2 failed, 1 ignored',
        duration_ms: 760,
      });
      this._event('verify/result', { call_id: call3, passed: false, status: 'error', exit_code: 101, summary: 'cargo test failed (exit 101): 2 tests failed' });
      this._event('step/started', { step: 4, model: this.model });
      const textFail =
        'Verification failed: `cargo test` exits with code 101 because 2 of 3 tests fail (see the output above). I have not fixed the failing test yet — next step would be to inspect `tests/demo.rs` and correct the assertion before claiming completion.';
      if (!(await this._stream('step-4', 'text', textFail))) return this._suspendOrCancel();
      this._usage(2400, 64, 1900);
      this._event('message/assistant', {
        blocks: [{ type: 'text', text: textFail }],
        usage: { input_tokens: 2400, output_tokens: 64, cache_read_tokens: 1900, cache_creation_tokens: 0 },
        stop_reason: 'stop',
      });
      this.activeTurn = false;
      this.lastOutcome = 'finished';
      this._event('turn/ended', { outcome: 'finished', text: textFail, verified: 'failed', verifier: 'not_run' });
      return;
    }
    this._event('tool/result', { call_id: call3, status: 'ok', exit_code: 0, preview: 'cargo test: ok (3 passed, 0 failed)', duration_ms: 688 });
    this._event('verify/result', { call_id: call3, passed: true, status: 'ok', exit_code: 0, summary: 'cargo test: ok (3 passed, 0 failed)' });

    // --- Step 4: final answer ----------------------------------------------------
    this._event('step/started', { step: 4, model: this.model });
    const finalText =
      'Done. I read `README.md`, ran `cargo test` with your approval, and the verify gate passed (3 passed, 0 failed).\n\n```text\nrunning 3 tests\ntest result: ok. 3 passed; 0 failed\n```\n\nNo files were modified in this turn.';
    if (!(await this._stream('step-4', 'text', finalText))) return this._suspendOrCancel();
    this._usage(2450, 88, 1950);
    this._event('message/assistant', {
      blocks: [{ type: 'text', text: finalText }],
      usage: { input_tokens: 2450, output_tokens: 88, cache_read_tokens: 1950, cache_creation_tokens: 0 },
      stop_reason: 'stop',
    });
    this.activeTurn = false;
    this.lastOutcome = 'finished';
    this._event('turn/ended', { outcome: 'finished', text: finalText, verified: 'passed', verifier: 'not_run' });
  }

  _suspendOrCancel() {
    // Cancel arrived while sleeping/streaming.
    if (!this.activeTurn) return;
    return this._endCancelled();
  }
}
