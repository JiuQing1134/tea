// Pure state reducer for the Tessera desktop UI.
// No DOM access here: everything is driven by RPC records + local actions so
// the same logic is exercised by Node tests and by the browser/Tauri app.

const MAX_EVENTS = 5000;
const MAX_ITEMS = 2000;
const MAX_LOG = 500;
const MAX_ERRORS = 50;
const MAX_STREAM_CHARS = 400000;
const MAX_TASK_STREAM_CHARS = 120000;

export function initialState(overrides = {}) {
  return {
    connection: 'disconnected', // disconnected | starting | connected | exited
    session: null,
    sessionId: null,
    workspace: '',
    providerName: '',
    modelName: '',
    policyMode: '',
    busy: false,
    step: 0,
    items: [],
    events: [],
    lastSeq: 0,
    stream: {}, // item_id -> { text, reasoning }
    pendingApprovals: [],
    approvalHistory: [],
    plan: null,
    verify: null,
    usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, requests: 0 },
    // Latest `context/usage` event: exact provider-reported prompt total + raw category estimates.
    context: null,
    // `subagent` tool invocations (from subagent/started + subagent/ended events).
    subagents: [],
    outcome: null,
    toolNames: {},
    problems: [], // latest diagnostics list (from diagnostics/published)
    problemInfo: null, // { source, round, errors, warnings, total, note, files, seq }
    problemUnavailable: null, // reason from diagnostics/unavailable
    log: [],
    errors: [],
    toasts: [],
    // Orchestrator state (Bunny-inspired Items / Tasks): items list, task
    // snapshots keyed by id order, and live task_delta buffers per task id.
    orch: { items: [], tasks: [], streams: {} },
    ...overrides,
  };
}

/** Upsert a task snapshot into the orchestrator slice (pure; stable order). */
function upsertTask(orch, task) {
  const idx = orch.tasks.findIndex((t) => t.id === task.id);
  const prev = idx >= 0 ? orch.tasks[idx] : null;
  if (prev && prev === task) return orch;
  const tasks = idx >= 0 ? orch.tasks.map((t, i) => (i === idx ? task : t)) : [...orch.tasks, task];
  let streams = orch.streams;
  const status = String(task.status || '');
  const terminal = status === 'done' || status === 'failed' || status === 'cancelled' || status === 'paused';
  if (terminal && streams[task.id]) {
    const next = { ...streams };
    delete next[task.id];
    streams = next;
  } else if (prev && !terminal && status === 'running' && prev.status !== 'running' && prev.status !== 'waiting_approval' && streams[task.id]) {
    // A new turn started (e.g. after pause + steer): drop the previous turn's buffer.
    const next = { ...streams };
    delete next[task.id];
    streams = next;
  }
  return { tasks, items: orch.items, streams };
}

export function resetTimeline(state) {
  return {
    ...initialState(),
    connection: state.connection,
    workspace: state.workspace,
    providerName: state.providerName,
    modelName: state.modelName,
    policyMode: state.policyMode,
    log: state.log,
    orch: { ...state.orch, streams: {} },
  };
}

function strArray(v) {
  return Array.isArray(v) ? v.filter((x) => typeof x === 'string') : [];
}

function pushNotice(items, ev, level, title, detail = '') {
  return capItems([
    ...items,
    {
      id: `notice-${ev.seq}`,
      kind: 'notice',
      level,
      title,
      detail: String(detail ?? ''),
      seq: ev.seq,
      ts: ev.ts || null,
    },
  ]);
}

function capItems(items) {
  return items.length > MAX_ITEMS ? items.slice(items.length - MAX_ITEMS) : items;
}

function sessionFromGetState(state, data) {
  return {
    ...state,
    session: data,
    sessionId: data.session_id || state.sessionId,
    workspace: data.workspace || state.workspace,
    providerName: data.provider || state.providerName,
    modelName: data.model || state.modelName,
    policyMode: data.policy_mode || state.policyMode,
  };
}

export function applyRecord(state, record) {
  if (!record || typeof record !== 'object') return state;
  switch (record.type) {
    case 'stream_delta': {
      if (typeof record.delta !== 'string') return state;
      const itemId = String(record.item_id || 'stream');
      const prev = state.stream[itemId] || { text: '', reasoning: '' };
      const kind = record.kind === 'reasoning' ? 'reasoning' : 'text';
      const room = MAX_STREAM_CHARS - (prev.text.length + prev.reasoning.length);
      if (room <= 0) return state;
      const delta = record.delta.length > room ? record.delta.slice(0, room) : record.delta;
      const next = { ...prev, [kind]: prev[kind] + delta };
      return { ...state, stream: { ...state.stream, [itemId]: next } };
    }
    case 'approval_request': {
      if (!record.id) return state;
      if (state.pendingApprovals.some((a) => a.id === record.id)) return state;
      const req = {
        id: record.id,
        call_id: record.call_id || '',
        tool: record.tool || '',
        action: record.action || '',
        resource: record.resource || '',
        reason: record.reason || '',
        preview: record.preview || '',
        rememberable: record.rememberable !== false,
        // Task-scoped approvals carry the originating task id (optional).
        task_id: record.task_id || null,
      };
      return { ...state, pendingApprovals: [...state.pendingApprovals, req] };
    }
    case 'task_update': {
      const task = record.task;
      if (!task || typeof task !== 'object' || !task.id) return state;
      return { ...state, orch: upsertTask(state.orch, task) };
    }
    case 'task_delta': {
      if (typeof record.delta !== 'string' || !record.task_id) return state;
      const id = String(record.task_id);
      const prev = state.orch.streams[id] || '';
      const room = MAX_TASK_STREAM_CHARS - prev.length;
      if (room <= 0) return state;
      const delta = record.delta.length > room ? record.delta.slice(0, room) : record.delta;
      return {
        ...state,
        orch: { ...state.orch, streams: { ...state.orch.streams, [id]: prev + delta } },
      };
    }
    case 'event':
      return applyEvent(state, record.event);
    case 'response': {
      if (record.success !== false) return state;
      // Older sidecars do not know the orchestrator commands: stay quiet about
      // "invalid command / unknown type" for item_*/task_* instead of toasting.
      const cmdName = String(record.command || '');
      const msg = String(record.error || '');
      if (/^(item|task)_/.test(cmdName) && /unknown type|invalid command|not supported|unknown command/i.test(msg)) {
        return state;
      }
      const err = {
        id: record.id || null,
        command: record.command || 'unknown',
        error: record.error || 'unknown error',
        at: Date.now(),
      };
      const errors = [...state.errors, err].slice(-MAX_ERRORS);
      return {
        ...state,
        errors,
        toasts: [
          ...state.toasts,
          { id: `err-${errors.length}-${err.at}`, level: 'error', text: `${err.command}: ${err.error}` },
        ].slice(-5),
      };
    }
    default:
      return state;
  }
}

export function applyEvent(state, ev) {
  if (!ev || typeof ev !== 'object' || typeof ev.type !== 'string' || typeof ev.seq !== 'number') {
    return state;
  }
  if (state.events.some((e) => e.seq === ev.seq)) return state;
  const d = ev.data && typeof ev.data === 'object' ? ev.data : {};
  let events = [...state.events, ev];
  if (events.length > MAX_EVENTS) events = events.slice(events.length - MAX_EVENTS);
  if (events.length > 1 && events[events.length - 2].seq > ev.seq) {
    events = [...events].sort((a, b) => a.seq - b.seq);
  }
  let next = { ...state, events, lastSeq: Math.max(state.lastSeq, ev.seq) };
  const items = next.items;

  switch (ev.type) {
    case 'turn/started':
      next = {
        ...next,
        busy: true,
        step: 0,
        outcome: null,
        verify: null,
        stream: {},
        plan: next.plan, // keep last plan visible until replaced
        items: capItems([
          ...items,
          { id: `user-${ev.seq}`, kind: 'user', text: String(d.input ?? ''), seq: ev.seq, ts: ev.ts || null },
        ]),
      };
      break;
    case 'plan/updated':
      next = {
        ...next,
        plan: {
          goal: String(d.goal ?? ''),
          done_criteria: strArray(d.done_criteria),
          steps: strArray(d.steps),
        },
      };
      break;
    case 'plan/fallback':
      next = {
        ...next,
        items: [
          ...items,
          {
            id: `notice-${ev.seq}`,
            kind: 'notice',
            level: 'info',
            title: 'Plan skipped',
            detail: String(d.error ?? ''),
            seq: ev.seq,
          },
        ],
      };
      break;
    case 'step/started':
      next = { ...next, step: Number(d.step) || next.step };
      break;
    case 'message/assistant': {
      const blocks = Array.isArray(d.blocks) ? d.blocks : [];
      const text = blocks
        .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
        .map((b) => b.text)
        .join('');
      const reasoning = blocks
        .filter((b) => b && b.type === 'reasoning' && typeof b.text === 'string')
        .map((b) => b.text)
        .join('');
      const toolCalls = blocks.filter((b) => b && b.type === 'tool_call');
      const toolNames = { ...next.toolNames };
      for (const tc of toolCalls) {
        if (tc.id) toolNames[tc.id] = tc.name || 'tool';
      }
      let nextItems = items;
      if (text.trim() || reasoning.trim()) {
        nextItems = capItems([
          ...items,
          {
            id: `assistant-${ev.seq}`,
            kind: 'assistant',
            text,
            reasoning,
            usage: d.usage || null,
            stopReason: d.stop_reason || null,
            seq: ev.seq,
            ts: ev.ts || null,
          },
        ]);
      }
      next = { ...next, toolNames, items: nextItems, stream: {} };
      break;
    }
    case 'tool/call': {
      const callId = String(d.call_id ?? '');
      if (!callId) break;
      const toolNames = { ...next.toolNames, [callId]: String(d.name ?? 'tool') };
      if (items.some((it) => it.kind === 'tool' && it.call_id === callId)) {
        next = { ...next, toolNames };
        break;
      }
      next = {
        ...next,
        toolNames,
        items: capItems([
          ...items,
          {
            id: `tool-${callId}`,
            kind: 'tool',
            call_id: callId,
            name: String(d.name ?? 'tool'),
            args: d.args ?? d.arguments ?? {},
            status: 'running',
            preview: '',
            seq: ev.seq,
          },
        ]),
      };
      break;
    }
    case 'tool/result': {
      const callId = String(d.call_id ?? '');
      const idx = items.findIndex((it) => it.kind === 'tool' && it.call_id === callId);
      const patch = {
        status: String(d.status ?? 'unknown'),
        exit_code: d.exit_code ?? null,
        preview: String(d.preview ?? ''),
        artifact: d.artifact ?? null,
        stdout_handle: d.stdout_handle ?? null,
        stderr_head: d.stderr_head ?? null,
        truncated: !!d.truncated,
        duration_ms: Number(d.duration_ms) || 0,
        resultSeq: ev.seq,
      };
      if (idx >= 0) {
        const copy = [...items];
        copy[idx] = { ...copy[idx], ...patch };
        next = { ...next, items: copy };
      } else {
        next = {
          ...next,
          items: capItems([
            ...items,
            {
              id: `tool-${callId || ev.seq}`,
              kind: 'tool',
              call_id: callId,
              name: next.toolNames[callId] || 'tool',
              args: {},
              seq: ev.seq,
              ...patch,
            },
          ]),
        };
      }
      break;
    }
    case 'verify/required':
      next = {
        ...next,
        verify: { status: 'required', hint: String(d.hint ?? ''), attempt: d.attempt ?? 1 },
      };
      next = {
        ...next,
        items: pushNotice(items, ev, 'info', 'Verification required', d.hint || 'run verify before finishing'),
      };
      break;
    case 'verify/result': {
      const passed = !!d.passed;
      next = {
        ...next,
        verify: {
          ...(next.verify || {}),
          status: passed ? 'passed' : 'failed',
          passed,
          kind: d.kind || 'verify',
          summary: String(d.summary ?? ''),
          exit_code: d.exit_code ?? null,
          call_id: d.call_id ?? null,
        },
      };
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          passed ? 'success' : 'error',
          `Verification ${passed ? 'passed' : 'failed'}${d.kind === 'office_check' ? ' (office check)' : ''}`,
          d.summary || '',
        ),
      };
      break;
    }
    case 'verifier/verdict': {
      const pass = !!d.pass;
      next = {
        ...next,
        verify: {
          ...(next.verify || {}),
          verifier: { pass, failures: strArray(d.failures), evidence: strArray(d.evidence) },
        },
      };
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          pass ? 'success' : 'warn',
          `Independent verifier: ${pass ? 'pass' : 'rejected'}`,
          strArray(d.failures).join('; '),
        ),
      };
      break;
    }
    case 'usage/reported': {
      const u = next.usage;
      next = {
        ...next,
        usage: {
          input: u.input + (Number(d.input_tokens) || 0),
          output: u.output + (Number(d.output_tokens) || 0),
          cacheRead: u.cacheRead + (Number(d.cache_read_tokens) || 0),
          cacheWrite: u.cacheWrite + (Number(d.cache_creation_tokens) || 0),
          requests: u.requests + 1,
        },
      };
      break;
    }
    case 'context/usage': {
      next = { ...next, context: { ...d, seq: ev.seq, ts: ev.ts || null } };
      break;
    }
    case 'subagent/started': {
      const id = String(d.call_id ?? '');
      if (!id) break;
      const prev = next.subagents.find((x) => x.call_id === id);
      const entry = {
        ...(prev || {}),
        call_id: id,
        task: String(d.task ?? ''),
        model: String(d.model ?? ''),
        max_steps: d.max_steps ?? null,
        read_only: !!d.read_only,
        timeout_ms: d.timeout_ms ?? null,
        depth: Number(d.depth) || 1,
        status: 'running',
        started_seq: ev.seq,
        started_at: ev.ts || null,
      };
      next = {
        ...next,
        subagents: prev ? next.subagents.map((x) => (x.call_id === id ? entry : x)) : [...next.subagents, entry],
      };
      break;
    }
    case 'subagent/event': {
      // Child event pushed from the parent log (`subagent/event`); keep the last 200 per subagent.
      const id = String(d.call_id ?? '');
      if (!id) break;
      const prev = next.subagents.find((x) => x.call_id === id);
      const base = prev || { call_id: id, task: '', status: 'running' };
      const item = { seq: Number(d.seq) || 0, kind: String(d.kind ?? ''), summary: String(d.summary ?? '') };
      const entry = { ...base, events: [...(base.events || []), item].slice(-200) };
      next = {
        ...next,
        subagents: prev ? next.subagents.map((x) => (x.call_id === id ? entry : x)) : [...next.subagents, entry],
      };
      break;
    }
    case 'subagent/ended': {
      const id = String(d.call_id ?? '');
      if (!id) break;
      const prev = next.subagents.find((x) => x.call_id === id);
      const entry = {
        ...(prev || { call_id: id, task: '', status: 'running' }),
        call_id: id,
        status: String(d.outcome ?? 'finished'),
        outcome: String(d.outcome ?? ''),
        steps: Number(d.steps) || 0,
        duration_ms: Number(d.duration_ms) || 0,
        events_file: String(d.events_file ?? ''),
        input_tokens: Number(d.input_tokens) || 0,
        output_tokens: Number(d.output_tokens) || 0,
        cache_read_tokens: Number(d.cache_read_tokens) || 0,
        cache_creation_tokens: Number(d.cache_creation_tokens) || 0,
        requests: Number(d.requests) || 0,
        ended_seq: ev.seq,
        ended_at: ev.ts || null,
      };
      next = {
        ...next,
        subagents: prev ? next.subagents.map((x) => (x.call_id === id ? entry : x)) : [...next.subagents, entry],
      };
      break;
    }
    case 'turn/ended':
      next = {
        ...next,
        busy: false,
        stream: {},
        pendingApprovals: [],
        outcome: {
          outcome: String(d.outcome ?? 'unknown'),
          text: typeof d.text === 'string' ? d.text : '',
          verified: d.verified ?? null,
          verifier: d.verifier ?? null,
          message: d.message ?? null,
          seq: ev.seq,
        },
      };
      break;
    case 'loop/detected':
      next = {
        ...next,
        items: pushNotice(items, ev, 'warn', 'Loop guard', d.kind || d.message || JSON.stringify(d)),
      };
      break;
    case 'attempt/escalated':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'warn',
          'Attempt escalated',
          `${d.signature || ''} level=${d.level ?? '?'} action=${d.action || ''}`.trim(),
        ),
      };
      break;
    case 'root_cause/recorded':
      next = {
        ...next,
        items: pushNotice(items, ev, 'info', 'Root cause recorded', d.root_cause || d.signature || ''),
      };
      break;
    case 'scope/violation':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'error',
          'Scope violation',
          `${d.path || ''} (allowed: ${strArray(d.allowed).join(', ') || 'none'})`,
        ),
      };
      break;
    case 'citation/invalid':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'warn',
          'Citation check',
          strArray(d.refs).join(', ') || d.message || JSON.stringify(d),
        ),
      };
      break;
    case 'context/compacted':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'info',
          'Context compacted',
          d.before_tokens !== undefined
            ? `${d.before_tokens} → ${d.after_tokens} tokens`
            : d.before_messages !== undefined
              ? `${d.before_messages} → ${d.after_messages !== undefined ? d.after_messages : Math.max(0, (Number(d.before_messages) || 0) - (Number(d.dropped_messages) || 0))} messages · ${d.dropped_messages ?? 0} folded${d.manual ? ' · manual' : ''}`
              : JSON.stringify(d),
        ),
      };
      break;
    case 'context/edit': {
      // Model-managed context (round 16): the model dropped or replaced part of
      // its own history via the `context` tool.
      const from = d.from ?? '?';
      const to = d.to ?? '?';
      const n = d.messages ?? 0;
      const saved = d.tokens_saved_est ?? 0;
      const detail =
        d.action === 'replace'
          ? `#${from}–#${to} (${n} message(s)) replaced by a ${d.summary_chars ?? 0}-char summary · ~${saved} tokens saved`
          : `#${from}–#${to} (${n} message(s)) dropped · ~${saved} tokens saved`;
      next = {
        ...next,
        items: pushNotice(items, ev, 'info', 'Context edited by model', detail),
      };
      break;
    }
    case 'model/retry':
      next = {
        ...next,
        items: pushNotice(items, ev, 'info', 'Model retry', `attempt ${d.attempt ?? '?'}: ${d.error || d.reason || ''}`),
      };
      break;
    case 'error':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'error',
          `Error${d.code ? ` · ${d.code}` : ''}`,
          d.message ?? '',
        ),
      };
      break;
    case 'diagnostics/published': {
      const sevOk = new Set(['error', 'warning', 'info', 'hint']);
      const rawList = Array.isArray(d.diagnostics) ? d.diagnostics : [];
      const problems = rawList
        .filter((x) => x && typeof x === 'object')
        .map((x, i) => ({
          file: String(x.file || ''),
          line: Math.max(1, Number(x.line) || 1),
          character: Math.max(0, Number(x.character) || 0),
          severity: sevOk.has(x.severity) ? x.severity : 'info',
          message: String(x.message || ''),
          code: x.code === undefined || x.code === null ? null : String(x.code),
          source: x.source === undefined || x.source === null ? null : String(x.source),
          seq: ev.seq,
          idx: i,
        }))
        .slice(0, 500);
      const errs = problems.filter((p) => p.severity === 'error').length;
      const warns = problems.filter((p) => p.severity === 'warning').length;
      const info = {
        source: String(d.source || 'lsp'),
        round: d.round ?? null,
        errors: Number.isFinite(Number(d.errors)) ? Number(d.errors) : errs,
        warnings: Number.isFinite(Number(d.warnings)) ? Number(d.warnings) : warns,
        total: Number.isFinite(Number(d.total)) ? Number(d.total) : problems.length,
        note: typeof d.note === 'string' && d.note ? d.note : null,
        files: strArray(d.files),
        seq: ev.seq,
      };
      next = { ...next, problems, problemInfo: info, problemUnavailable: null };
      if (info.errors > 0) {
        const detail = problems
          .filter((p) => p.severity === 'error')
          .slice(0, 4)
          .map((p) => `${p.file}:${p.line}:${p.character} ${p.message}`)
          .join('\n');
        next = {
          ...next,
          items: pushNotice(items, ev, 'error', `LSP diagnostics: ${info.errors} error(s)`, detail),
        };
      }
      break;
    }
    case 'diagnostics/required':
      next = {
        ...next,
        items: pushNotice(
          items,
          ev,
          'warn',
          'Diagnostics gate',
          `${d.errors ?? '?'} language-server error(s) remain in changed files — fix them before finishing`,
        ),
      };
      break;
    case 'diagnostics/unavailable':
      next = {
        ...next,
        problemUnavailable: String(d.reason || 'language server unavailable'),
        items: pushNotice(
          items,
          ev,
          'info',
          'LSP diagnostics unavailable',
          String(d.reason || 'degraded to build/test verification'),
        ),
      };
      break;
    case 'session/created':
    case 'session/resumed':
      if (!next.sessionId && typeof ev.session_id === 'string' && ev.session_id) {
        next = { ...next, sessionId: ev.session_id };
      }
      break;
    default:
      break;
  }
  return next;
}

/** Fold a list of historical events into a clean timeline (used after resume / reconnect). */
export function hydrateEvents(state, events) {
  const sorted = Array.isArray(events) ? [...events].sort((a, b) => (a.seq || 0) - (b.seq || 0)) : [];
  let next = {
    ...resetTimeline(state),
    lastSeq: 0,
    connection: state.connection,
  };
  for (const ev of sorted) {
    next = applyEvent(next, ev);
  }
  // Preserve session metadata established via get_state / session state; the
  // event fold only rebuilds the timeline.
  return {
    ...next,
    session: state.session || next.session,
    sessionId: state.sessionId || next.sessionId,
    workspace: state.workspace || next.workspace,
    providerName: state.providerName || next.providerName,
    modelName: state.modelName || next.modelName,
    policyMode: state.policyMode || next.policyMode,
    log: state.log,
  };
}

export function reduce(state, action) {
  if (!action || typeof action !== 'object') return state;
  switch (action.type) {
    case 'rpc/record':
      return applyRecord(state, action.record);
    case 'session/state':
      return sessionFromGetState(state, action.data || {});
    case 'events/hydrate':
      return hydrateEvents(state, action.events);
    case 'timeline/reset':
      return resetTimeline(state);
    case 'connection':
      return { ...state, connection: action.status };
    case 'log': {
      const entry = {
        stream: action.stream || 'stdout',
        line: String(action.line ?? ''),
        at: Date.now(),
      };
      const log = [...state.log, entry];
      return { ...state, log: log.length > MAX_LOG ? log.slice(log.length - MAX_LOG) : log };
    }
    case 'approval/answer': {
      const req = state.pendingApprovals.find((a) => a.id === action.id);
      const pendingApprovals = state.pendingApprovals.filter((a) => a.id !== action.id);
      const history = req
        ? [
            ...state.approvalHistory,
            {
              id: req.id,
              call_id: req.call_id,
              tool: req.tool,
              action: req.action,
              resource: req.resource,
              decision: action.decision,
              feedback: action.feedback || null,
              at: Date.now(),
            },
          ]
        : state.approvalHistory;
      return { ...state, pendingApprovals, approvalHistory: history };
    }
    case 'toast': {
      const id = action.id || `t-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
      return {
        ...state,
        toasts: [...state.toasts, { id, level: action.level || 'info', text: String(action.text ?? '') }].slice(-5),
      };
    }
    case 'toast/dismiss':
      return { ...state, toasts: state.toasts.filter((t) => t.id !== action.id) };
    case 'rpc/exit':
      return {
        ...state,
        connection: 'exited',
        busy: false,
        stream: {},
        pendingApprovals: [],
        session: state.session ? { ...state.session, active_turn: false } : null,
      };
    case 'orch/items': {
      const items = Array.isArray(action.items) ? action.items : [];
      if (items === state.orch.items) return state;
      return { ...state, orch: { ...state.orch, items } };
    }
    case 'orch/tasks': {
      const tasks = Array.isArray(action.tasks) ? action.tasks : [];
      return { ...state, orch: { ...state.orch, tasks } };
    }
    case 'orch/task': {
      const task = action.task;
      if (!task || !task.id) return state;
      return { ...state, orch: upsertTask(state.orch, task) };
    }
    case 'workspace/set':
      return { ...state, workspace: action.root || '' };
    default:
      return state;
  }
}

/** Derived helper: is a turn currently in flight? */
export function isBusy(state) {
  return !!(state.busy || (state.session && state.session.active_turn));
}
