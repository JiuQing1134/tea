import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { KeyboardEvent } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { isBusy } from '../logic';
import {
  SendIcon,
  StopIcon,
  PlusIcon,
  ChevronDownIcon,
  ShieldIcon,
  SlidersIcon,
  ClockIcon,
  CloseIcon,
  CheckCircleIcon,
  FolderIcon,
  XCircleIcon,
  FileIcon,
} from '../icons';
import { defaultModelForProvider, isActiveTaskStatus, policyLabel, providerDisplay, taskStatusMeta } from '../util';
import type { ComposerMode, StartOptions, Task } from '../types';

const PROVIDERS: Array<[string, string]> = [
  ['mock', 'Mock (no key)'],
  ['deepseek', 'DeepSeek'],
  ['openai-compatible', 'OpenAI-compatible'],
  ['anthropic', 'Anthropic'],
];
const POLICIES = ['workspace-write', 'read-only', 'full-access'];

const StartOptionsPopover = memo(function StartOptionsPopover() {
  const o = useStore((s) => s.ui.options);
  const connecting = useStore((s) => s.ui.connecting);
  const startError = useStore((s) => s.ui.startError);
  const workspace = useStore((s) => s.app.workspace);
  const hint = connecting ? 'Starting sidecar…' : workspace ? `Workspace: ${workspace}` : 'Open a workspace folder first.';
  const needsBaseUrl = o.provider === 'openai-compatible' || o.provider === 'anthropic';
  return (
    <div id="composer-start" className="start-pop" data-popover="session-settings">
      <div className="start-pop-head">
        <span>Session settings</span>
        <button className="icon-btn" data-action="close-session-settings" onClick={() => controller.toggleSessionSettings()}>
          <CloseIcon size={13} />
        </button>
      </div>
      {o.resume ? (
        <div className="resume-chip">
          Resuming session <code>{o.resume}</code>{' '}
          <button className="link" data-action="clear-resume" onClick={() => controller.setOption('resume', null)}>
            start fresh instead
          </button>
        </div>
      ) : null}
      <div className="start-grid">
        <label>
          Provider
          <select id="opt-provider" data-opt="provider" value={o.provider} onChange={(e) => controller.setOption('provider', e.target.value)}>
            {PROVIDERS.map(([v, label]) => (
              <option key={v} value={v}>
                {label}
              </option>
            ))}
          </select>
        </label>
        <label>
          Model
          <input
            id="opt-model"
            data-opt="model"
            value={o.model}
            placeholder="(provider default)"
            spellCheck={false}
            onChange={(e) => controller.setOption('model', e.target.value)}
          />
        </label>
        <label>
          Policy
          <select id="opt-policy" data-opt="policy_mode" value={o.policy_mode} onChange={(e) => controller.setOption('policy_mode', e.target.value)}>
            {POLICIES.map((v) => (
              <option key={v} value={v}>
                {v}
              </option>
            ))}
          </select>
        </label>
        <label>
          Context window
          <input
            id="opt-context"
            data-opt="context_window"
            value={o.context_window}
            placeholder="auto"
            inputMode="numeric"
            spellCheck={false}
            onChange={(e) => controller.setOption('context_window', e.target.value.replace(/[^0-9]/g, ''))}
          />
        </label>
        {needsBaseUrl ? (
          <label className="span-2">
            Base URL
            <input
              id="opt-base-url"
              data-opt="base_url"
              value={o.base_url}
              placeholder="https://…/v1"
              spellCheck={false}
              onChange={(e) => controller.setOption('base_url', e.target.value)}
            />
          </label>
        ) : null}
      </div>
      <div className="start-checks">
        <label className="check">
          <input
            type="checkbox"
            id="opt-plan"
            data-opt="plan_first"
            checked={o.plan_first}
            onChange={(e) => controller.setOption('plan_first', e.target.checked)}
          />{' '}
          Planner pre-pass
        </label>
        <label className="check">
          <input
            type="checkbox"
            id="opt-verify"
            data-opt="verify_gate"
            checked={o.verify_gate}
            onChange={(e) => controller.setOption('verify_gate', e.target.checked)}
          />{' '}
          Verify-on-stop gate
        </label>
      </div>
      <div className="start-row">
        <button
          id="btn-start"
          className="btn primary"
          data-action="start-session"
          disabled={connecting}
          onClick={() => {
            void controller.startSession({ resume: o.resume || null });
          }}
        >
          {connecting ? 'Starting…' : 'Start session'}
        </button>
        <span className="hint" id="start-hint">
          {hint}
        </span>
      </div>
      {startError ? <div className="start-error">{startError}</div> : null}
    </div>
  );
});

function elapsedText(task: Task): string {
  if (task.duration_ms) return `${(task.duration_ms / 1000).toFixed(1)}s`;
  if (task.status === 'running' && task.started_at) {
    const sec = Math.max(0, Math.floor(Date.now() / 1000 - task.started_at));
    return `${sec}s`;
  }
  return '';
}

/** Task status bar above the composer: attention chips + expandable popover. */
export const TaskBar = memo(function TaskBar() {
  const tasks = useStore((s) => s.app.orch.tasks);
  const items = useStore((s) => s.app.orch.items);
  const open = useStore((s) => s.ui.taskPopoverOpen);
  const active = useMemo(() => {
    const order: Record<string, number> = { waiting_approval: 0, running: 1, queued: 2 };
    return tasks
      .filter((t) => isActiveTaskStatus(t.status))
      .slice()
      .sort((a, b) => (order[a.status] ?? 9) - (order[b.status] ?? 9) || (a.created_at || 0) - (b.created_at || 0));
  }, [tasks]);
  const itemName = useMemo(() => {
    const m: Record<string, string> = {};
    for (const i of items) m[i.id] = i.title;
    return m;
  }, [items]);
  if (active.length === 0) return null;
  const waiting = active.filter((t) => t.status === 'waiting_approval');
  const running = active.filter((t) => t.status === 'running' || t.status === 'queued');
  return (
    <div className={`taskbar${open ? ' open' : ''}`} id="taskbar">
      {waiting.slice(0, 1).map((t) => (
        <button
          key={t.id}
          className="task-chip amber"
          data-task-chip={t.id}
          title={`Open task: ${t.title}`}
          onClick={() => controller.openTask(t.id)}
        >
          <span className="status-dot amber pulse" />
          <span className="task-chip-label">Awaiting approval</span>
          <span className="task-chip-title">· {t.title}</span>
        </button>
      ))}
      {waiting.length === 0
        ? running.slice(0, 1).map((t) => (
            <button
              key={t.id}
              className="task-chip blue"
              data-task-chip={t.id}
              title={`Open task: ${t.title}`}
              onClick={() => controller.openTask(t.id)}
            >
              <span className="spinner small" />
              <span className="task-chip-label">{t.status === 'queued' ? 'Queued' : 'Running'}</span>
              <span className="task-chip-title">· {t.title}</span>
            </button>
          ))
        : null}
      <button
        className="task-summary"
        data-action="toggle-task-popover"
        title="Active tasks"
        onClick={() => controller.toggleTaskPopover()}
      >
        <span>
          {running.length} running · {waiting.length} pending
        </span>
        <ChevronDownIcon size={13} />
      </button>
      {open ? (
        <div className="task-popover" role="dialog" aria-label="Active tasks">
          <div className="task-popover-head">Active tasks</div>
          {active.map((t) => {
            const meta = taskStatusMeta(t.status);
            return (
              <div key={t.id} className="task-pop-row">
                <span className={`status-ico tone-${meta.tone}`}>
                  {t.status === 'waiting_approval' ? <ClockIcon size={14} /> : t.status === 'running' ? <span className="spinner small" /> : <span className="status-dot gray" />}
                </span>
                <button className="task-pop-main" data-task-pop={t.id} onClick={() => { controller.toggleTaskPopover(); controller.openTask(t.id); }}>
                  <span className="task-pop-title">{t.title}</span>
                  <span className="task-pop-meta">
                    {meta.label} · {itemName[t.item_id] || 'Item'} {elapsedText(t) ? `· ${elapsedText(t)}` : ''}
                  </span>
                </button>
                <button className="btn tiny" onClick={() => { controller.toggleTaskPopover(); controller.selectTaskItem(t.item_id); controller.openItemsPanel(); }}>
                  Open item
                </button>
              </div>
            );
          })}
        </div>
      ) : null}
    </div>
  );
});

const ItemSelector = memo(function ItemSelector() {
  const items = useStore((s) => s.app.orch.items);
  const taskItemId = useStore((s) => s.ui.taskItemId);
  const options = useMemo(() => items.filter((i) => i.title !== 'Inbox'), [items]);
  const selectedTitle = taskItemId ? items.find((i) => i.id === taskItemId)?.title || 'Inbox' : 'Inbox';
  return (
    <span className="item-select-wrap" title="Item this task is filed under">
      <FolderIcon size={13} />
      <select
        id="task-item-select"
        className="item-select"
        aria-label="Target item"
        value={taskItemId || ''}
        onChange={(e) => {
          if (e.target.value === '__new__') {
            controller.openItemModal(null);
            return;
          }
          controller.selectTaskItem(e.target.value || null);
        }}
      >
        <option value="">Inbox</option>
        {options.map((i) => (
          <option key={i.id} value={i.id}>
            {i.title}
          </option>
        ))}
        <option value="__new__">＋ New item…</option>
      </select>
      <span className="item-select-arrow">
        <ChevronDownIcon size={12} />
      </span>
      <span className="sr-only">{selectedTitle}</span>
    </span>
  );
});

export function Composer() {
  const connection = useStore((s) => s.app.connection);
  const busy = useStore((s) => isBusy(s.app));
  const connecting = useStore((s) => s.ui.connecting);
  const mode = useStore((s) => s.ui.composerMode);
  const settingsOpen = useStore((s) => s.ui.sessionSettingsOpen);
  const providerName = useStore((s) => s.app.providerName);
  const modelName = useStore((s) => s.app.modelName);
  const policyMode = useStore((s) => s.app.policyMode);
  const optProvider = useStore((s) => s.ui.options.provider);
  const optModel = useStore((s) => s.ui.options.model);
  const optPolicy = useStore((s) => s.ui.options.policy_mode);
  const sessionId = useStore((s) => s.app.sessionId);
  const draft = useSyncExternalStore(controller.subscribeComposerDraft, controller.getComposerDraft, controller.getComposerDraft);
  const taRef = useRef<HTMLTextAreaElement>(null);
  // Composer `@` file mention popup (Orca/VS Code-style references).
  const [mention, setMention] = useState<{
    start: number;
    query: string;
    items: Array<{ path: string }>;
    active: number;
    loading: boolean;
  } | null>(null);
  const mentionSeq = useRef(0);
  const mentionTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const connected = connection === 'connected';
  const provider = connected ? providerName || optProvider : optProvider;
  const model = connected ? modelName || optModel || defaultModelForProvider(provider) : optModel || defaultModelForProvider(provider);
  const policy = connected ? policyMode || optPolicy : optPolicy;
  const chatBusy = connected && busy;
  const canSend = draft.trim().length > 0 && !connecting && !(mode === 'chat' && chatBusy);

  // Auto-grow the textarea up to ~6 lines.
  useLayoutEffect(() => {
    const ta = taRef.current;
    if (!ta) return;
    ta.style.height = 'auto';
    ta.style.height = `${Math.min(ta.scrollHeight, 132)}px`;
  }, [draft]);

  useEffect(() => {
    if (connected) return;
    taRef.current?.focus();
  }, [connected]);

  // Focus requests (e.g. "Send review notes to agent" fills the composer).
  useEffect(() => {
    const onFocusRequest = () => taRef.current?.focus();
    window.addEventListener('tessera-focus-composer', onFocusRequest as EventListener);
    return () => window.removeEventListener('tessera-focus-composer', onFocusRequest as EventListener);
  }, []);

  // Close the mention popup if the draft is replaced externally (e.g. review notes).
  useEffect(() => {
    if (!mention) return;
    const seg = draft.slice(mention.start, mention.start + 1 + mention.query.length);
    if (seg !== '@' + mention.query) setMention(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft]);

  useEffect(
    () => () => {
      if (mentionTimer.current) clearTimeout(mentionTimer.current);
    },
    [],
  );

  const refreshMention = (text: string, caret: number) => {
    if (mentionTimer.current) clearTimeout(mentionTimer.current);
    const before = text.slice(0, caret);
    const m = /(^|[\s(])(@[A-Za-z0-9_./\\-]*)$/.exec(before);
    if (!m) {
      mentionSeq.current += 1;
      setMention(null);
      return;
    }
    const token = m[2];
    const start = caret - token.length;
    const query = token.slice(1);
    const seq = ++mentionSeq.current;
    setMention((prev) => ({
      start,
      query,
      items: prev && prev.start === start ? prev.items : [],
      active: 0,
      loading: true,
    }));
    mentionTimer.current = setTimeout(async () => {
      try {
        const r = await controller.searchFiles({ query, limit: 8 });
        if (seq !== mentionSeq.current) return;
        const raw: any[] = r && Array.isArray(r.files) ? r.files : [];
        const items = raw
          .map((f) => (typeof f === 'string' ? { path: f } : { path: String(f && f.path ? f.path : '') }))
          .filter((f) => f.path);
        setMention((prev) => (prev && prev.start === start && seq === mentionSeq.current ? { ...prev, items, active: 0, loading: false } : prev));
      } catch {
        if (seq !== mentionSeq.current) return;
        setMention((prev) => (prev && prev.start === start ? { ...prev, items: [], loading: false } : prev));
      }
    }, 120);
  };

  const pickMention = (item: { path: string }) => {
    if (!mention) return;
    const before = draft.slice(0, mention.start);
    const after = draft.slice(mention.start + 1 + mention.query.length);
    const inserted = `@${item.path} `;
    const next = before + inserted + after;
    controller.setComposerDraft(next);
    setMention(null);
    const pos = before.length + inserted.length;
    setTimeout(() => {
      const ta = taRef.current;
      if (!ta) return;
      ta.focus();
      try {
        ta.setSelectionRange(pos, pos);
      } catch {
        /* ignore */
      }
    }, 0);
  };

  const send = async () => {
    const text = draft.trim();
    if (!text || connecting) return;
    if (mode === 'task') {
      const itemId = store.getState().ui.taskItemId;
      const ok = await controller.dispatchTask(text, itemId);
      if (ok) controller.setComposerDraft('');
    } else {
      if (connected && busy) return;
      const ok = await controller.sendPrompt(text);
      if (ok) controller.setComposerDraft('');
      else if (!ok) {
        // If session start failed, keep the draft so the user can retry.
      }
    }
    taRef.current?.focus();
  };

  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (mention) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setMention((m) => (m ? { ...m, active: Math.min(Math.max(0, m.items.length - 1), m.active + 1) } : m));
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setMention((m) => (m ? { ...m, active: Math.max(0, m.active - 1) } : m));
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setMention(null);
        return;
      }
      if ((e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey && mention.items.length > 0) {
        e.preventDefault();
        pickMention(mention.items[Math.min(mention.active, mention.items.length - 1)]);
        return;
      }
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void send();
    }
  };

  const setMode = (m: ComposerMode) => controller.setComposerMode(m);

  return (
    <div className="composer" id="composer">
      <div id="composer-input-wrap" className="composer-card">
        {mention ? (
          <div className="mention-pop" id="mention-pop" data-mention-pop role="listbox" aria-label="File mentions">
            {mention.items.map((it, i) => (
              <button
                type="button"
                key={it.path}
                className={`mention-row${i === mention.active ? ' active' : ''}`}
                role="option"
                aria-selected={i === mention.active}
                data-mention-file={it.path}
                onMouseEnter={() => setMention((m) => (m ? { ...m, active: i } : m))}
                onMouseDown={(e) => {
                  e.preventDefault();
                  pickMention(it);
                }}
              >
                <FileIcon size={13} />
                <span className="mention-path">{it.path}</span>
              </button>
            ))}
            {mention.loading && mention.items.length === 0 ? <div className="mention-empty">searching files…</div> : null}
            {!mention.loading && mention.items.length === 0 ? <div className="mention-empty">No files match “{mention.query}”.</div> : null}
            <div className="mention-hint">↑↓ navigate · Enter/Tab insert · Esc close</div>
          </div>
        ) : null}
        <textarea
          id="composer-input"
          ref={taRef}
          rows={1}
          placeholder={
            mode === 'task'
              ? 'Describe a task to dispatch to an item…  (Enter to dispatch)'
              : 'Message Tessera…  (Enter to send · Shift+Enter for a new line)'
          }
          spellCheck={false}
          value={draft}
          onChange={(e) => {
            const v = e.target.value;
            controller.setComposerDraft(v);
            refreshMention(v, e.target.selectionStart ?? v.length);
            if (e.target.selectionStart == null) mentionSeq.current += 1;
          }}
          onKeyDown={onKeyDown}
          onBlur={() => setTimeout(() => setMention(null), 150)}
        />
        <div className="composer-actions">
          <div className="composer-left">
            <div className="mode-toggle" role="tablist" aria-label="Send mode">
              <button
                className={`mode-seg${mode === 'chat' ? ' active' : ''}`}
                data-mode="chat"
                role="tab"
                aria-selected={mode === 'chat'}
                onClick={() => setMode('chat')}
              >
                Chat
              </button>
              <button
                className={`mode-seg${mode === 'task' ? ' active' : ''}`}
                data-mode="task"
                role="tab"
                aria-selected={mode === 'task'}
                onClick={() => setMode('task')}
              >
                Task
              </button>
            </div>
            {mode === 'task' ? <ItemSelector /> : null}
            {!connected ? (
              <button
                className={`pill-btn${settingsOpen ? ' active' : ''}`}
                data-action="toggle-session-settings"
                title="Session settings (provider, model, policy)"
                onClick={() => controller.toggleSessionSettings()}
              >
                <SlidersIcon size={14} />
                <span>{connecting ? 'Starting…' : 'Session settings'}</span>
              </button>
            ) : (
              <span className="pill-btn static" data-policy-pill title={`Policy mode: ${policy} (fixed for this session)`}>
                <ShieldIcon size={14} />
                <span>{policyLabel(policy)}</span>
              </span>
            )}
          </div>
          <div className="composer-right">
            <span className="model-pill" title={`${providerDisplay(provider)} / ${model}`}>
              {model}
            </span>
            {mode === 'chat' && chatBusy ? (
              <button id="btn-cancel" className="send-btn stop" data-action="cancel-turn" title="Stop (cancel the current turn)" onClick={() => void controller.cancelTurn()}>
                <StopIcon size={14} />
              </button>
            ) : (
              <button
                id="btn-send"
                className="send-btn"
                data-action={mode === 'task' ? 'dispatch-task' : 'send-prompt'}
                data-send-mode={mode}
                title={mode === 'task' ? 'Dispatch task' : 'Send'}
                disabled={!canSend}
                onClick={() => void send()}
              >
                <SendIcon size={17} />
              </button>
            )}
          </div>
        </div>
        {settingsOpen && !connected ? <StartOptionsPopover /> : null}
      </div>
      <div className="composer-foot" id="composer-hint">
        {mode === 'task'
          ? `Task mode · dispatches background work under an Item · ${providerDisplay(provider)}`
          : `Enter send · Shift+Enter newline · 本机运行，密钥仅走环境变量${
              connected && sessionId ? ` · session ${sessionId.slice(0, 12)}` : ''
            }`}
      </div>
    </div>
  );
}

export type { StartOptions };
