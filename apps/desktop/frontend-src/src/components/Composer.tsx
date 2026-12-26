import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { KeyboardEvent } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { isBusy, basename } from '../logic';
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
import { t } from '../i18n';
import { ContextChip } from './Usage';
import { SubagentsChip } from './Subagents';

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
  const hint = connecting ? t('Starting sidecar…') : workspace ? t('Workspace: {path}', { path: workspace }) : t('Open a workspace folder first.');
  const needsBaseUrl = o.provider === 'openai-compatible' || o.provider === 'anthropic';
  return (
    <div id="composer-start" className="start-pop" data-popover="session-settings">
      <div className="start-pop-head">
        <span>{t("Session settings")}</span>
        <button className="icon-btn" data-action="close-session-settings" onClick={() => controller.toggleSessionSettings()}>
          <CloseIcon size={13} />
        </button>
      </div>
      {o.resume ? (
        <div className="resume-chip">
          {t("Resuming session")}<code>{o.resume}</code>{' '}
          <button className="link" data-action="clear-resume" onClick={() => controller.setOption('resume', null)}>
            {t("start fresh instead")}</button>
        </div>
      ) : null}
      <div className="start-grid">
        <label>
          {t("Provider")}<select id="opt-provider" data-opt="provider" value={o.provider} onChange={(e) => controller.setOption('provider', e.target.value)}>
            {PROVIDERS.map(([v, label]) => (
              <option key={v} value={v}>
                {t(label)}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("Model")}<input
            id="opt-model"
            data-opt="model"
            value={o.model}
            placeholder={t("(provider default)")}
            spellCheck={false}
            onChange={(e) => controller.setOption('model', e.target.value)}
          />
        </label>
        <label>
          {t("Policy")}<select id="opt-policy" data-opt="policy_mode" value={o.policy_mode} onChange={(e) => controller.setOption('policy_mode', e.target.value)}>
            {POLICIES.map((v) => (
              <option key={v} value={v}>
                {v}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("Context window")}<input
            id="opt-context"
            data-opt="context_window"
            value={o.context_window}
            placeholder={t("auto")}
            inputMode="numeric"
            spellCheck={false}
            onChange={(e) => controller.setOption('context_window', e.target.value.replace(/[^0-9]/g, ''))}
          />
        </label>
        {needsBaseUrl ? (
          <label className="span-2">
            {t("Base URL")}<input
              id="opt-base-url"
              data-opt="base_url"
              value={o.base_url}
              placeholder={t("https://…/v1")}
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
          {t("Planner pre-pass")}</label>
        <label className="check">
          <input
            type="checkbox"
            id="opt-verify"
            data-opt="verify_gate"
            checked={o.verify_gate}
            onChange={(e) => controller.setOption('verify_gate', e.target.checked)}
          />{' '}
          {t("Verify-on-stop gate")}</label>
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
          {connecting ? t('Starting…') : t('Start session')}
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
      .filter((task) => isActiveTaskStatus(task.status))
      .slice()
      .sort((a, b) => (order[a.status] ?? 9) - (order[b.status] ?? 9) || (a.created_at || 0) - (b.created_at || 0));
  }, [tasks]);
  const itemName = useMemo(() => {
    const m: Record<string, string> = {};
    for (const i of items) m[i.id] = i.title;
    return m;
  }, [items]);
  if (active.length === 0) return null;
  const waiting = active.filter((task) => task.status === 'waiting_approval');
  const running = active.filter((task) => task.status === 'running' || task.status === 'queued');
  return (
    <div className={`taskbar${open ? ' open' : ''}`} id="taskbar">
      {waiting.slice(0, 1).map((task) => (
        <button
          key={task.id}
          className="task-chip amber"
          data-task-chip={task.id}
          title={t('Open task: {title}', { title: task.title })}
          onClick={() => controller.openTask(task.id)}
        >
          <span className="status-dot amber pulse" />
          <span className="task-chip-label">{t("Awaiting approval")}</span>
          <span className="task-chip-title">· {task.title}</span>
        </button>
      ))}
      {waiting.length === 0
        ? running.slice(0, 1).map((task) => (
            <button
              key={task.id}
              className="task-chip blue"
              data-task-chip={task.id}
              title={t('Open task: {title}', { title: task.title })}
              onClick={() => controller.openTask(task.id)}
            >
              <span className="spinner small" />
              <span className="task-chip-label">{task.status === 'queued' ? t('Queued') : t('Running')}</span>
              <span className="task-chip-title">· {task.title}</span>
            </button>
          ))
        : null}
      <button
        className="task-summary"
        data-action="toggle-task-popover"
        title={t("Active tasks")}
        onClick={() => controller.toggleTaskPopover()}
      >
        <span>
          {running.length}  {t("running ·")} {waiting.length} {t("pending")}</span>
        <ChevronDownIcon size={13} />
      </button>
      {open ? (
        <div className="task-popover" role="dialog" aria-label={t("Active tasks")}>
          <div className="task-popover-head">{t("Active tasks")}</div>
          {active.map((task) => {
            const meta = taskStatusMeta(task.status);
            return (
              <div key={task.id} className="task-pop-row">
                <span className={`status-ico tone-${meta.tone}`}>
                  {task.status === 'waiting_approval' ? <ClockIcon size={14} /> : task.status === 'running' ? <span className="spinner small" /> : <span className="status-dot gray" />}
                </span>
                <button className="task-pop-main" data-task-pop={task.id} onClick={() => { controller.toggleTaskPopover(); controller.openTask(task.id); }}>
                  <span className="task-pop-title">{task.title}</span>
                  <span className="task-pop-meta">
                    {meta.label} · {itemName[task.item_id] || 'Item'} {elapsedText(task) ? `· ${elapsedText(task)}` : ''}
                  </span>
                </button>
                <button className="btn tiny" onClick={() => { controller.toggleTaskPopover(); controller.selectTaskItem(task.item_id); controller.openItemsPanel(); }}>
                  {t("Open item")}</button>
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
    <span className="item-select-wrap" title={t("Item this task is filed under")}>
      <FolderIcon size={13} />
      <select
        id="task-item-select"
        className="item-select"
        aria-label={t("Target item")}
        value={taskItemId || ''}
        onChange={(e) => {
          if (e.target.value === '__new__') {
            controller.openItemModal(null);
            return;
          }
          controller.selectTaskItem(e.target.value || null);
        }}
      >
        <option value="">{t("Inbox")}</option>
        {options.map((i) => (
          <option key={i.id} value={i.id}>
            {i.title}
          </option>
        ))}
        <option value="__new__">{t("＋ New item…")}</option>
      </select>
      <span className="item-select-arrow">
        <ChevronDownIcon size={12} />
      </span>
      <span className="sr-only">{selectedTitle}</span>
    </span>
  );
});

const WorkspaceChip = memo(function WorkspaceChip() {
  const workspace = useStore((s) => s.app.workspace);
  const recent = useStore((s) => s.ui.recentWorkspaces);
  const [open, setOpen] = useState(false);
  const [path, setPath] = useState('');
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const el = ref.current;
      if (el && e.target instanceof Node && !el.contains(e.target)) setOpen(false);
    };
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [open]);
  const name = workspace ? basename(workspace) || workspace : '';
  return (
    <span className="composer-toolbar-item ws-chip-wrap" ref={ref}>
      <button
        type="button"
        className={`tb-chip ws-chip${open ? ' active' : ''}`}
        data-action="workspace-chip"
        title={workspace || t('Workspace')}
        onClick={() => {
          setOpen((v) => !v);
          setPath(workspace || '');
        }}
      >
        <FolderIcon size={13} />
        <span className="ws-chip-name">{name || t('Open workspace…')}</span>
        <ChevronDownIcon size={11} />
      </button>
      {open ? (
        <div className="ws-pop" data-popover="workspace">
          <div className="ws-pop-head">{t('Workspace')}</div>
          {workspace ? (
            <div className="ws-pop-current" title={workspace}>
              {workspace}
            </div>
          ) : null}
          <form
            className="ws-pop-form"
            onSubmit={(e) => {
              e.preventDefault();
              const p = path.trim();
              if (p) {
                void controller.openWorkspace(p);
                setOpen(false);
              }
            }}
          >
            <input
              className="ws-pop-input"
              data-workspace-input
              value={path}
              onChange={(e) => setPath(e.target.value)}
              placeholder={t('Workspace folder path')}
              spellCheck={false}
              autoComplete="off"
            />
            <button type="submit" className="btn small primary" data-action="workspace-open">
              {t('Open')}
            </button>
          </form>
          {recent && recent.length ? (
            <div className="ws-pop-recent">
              <div className="ws-pop-sub">{t('Recent workspaces')}</div>
              {recent.map((r) => (
                <button
                  type="button"
                  key={r}
                  className={`ws-pop-item${r === workspace ? ' active' : ''}`}
                  data-workspace-recent={r}
                  title={r}
                  onClick={() => {
                    if (r !== workspace) void controller.openWorkspace(r);
                    setOpen(false);
                  }}
                >
                  <FolderIcon size={12} />
                  <span className="ws-pop-name">{basename(r) || r}</span>
                  <span className="ws-pop-path">{r}</span>
                </button>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}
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
        <div className="composer-toolbar" id="composer-toolbar">
          <WorkspaceChip />
          <TaskBar />
          <SubagentsChip />
          <ContextChip />
          <span className="composer-toolbar-spacer" />
          {!connected ? (
            <button
              type="button"
              className={`tb-chip model-chip${settingsOpen ? ' active' : ''}`}
              data-action="toolbar-model"
              title={t('Session settings (provider, model, policy)')}
              onClick={() => controller.toggleSessionSettings()}
            >
              <span>{model}</span>
            </button>
          ) : (
            <span className="tb-chip model-chip static" title={`${providerDisplay(provider)} / ${model}`}>
              {model}
            </span>
          )}
        </div>
        {mention ? (
          <div className="mention-pop" id="mention-pop" data-mention-pop role="listbox" aria-label={t("File mentions")}>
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
            {mention.loading && mention.items.length === 0 ? <div className="mention-empty">{t("searching files…")}</div> : null}
            {!mention.loading && mention.items.length === 0 ? <div className="mention-empty">{t("No files match “")}{mention.query}”.</div> : null}
            <div className="mention-hint">{t("↑↓ navigate · Enter/Tab insert · Esc close")}</div>
          </div>
        ) : null}
        <textarea
          id="composer-input"
          ref={taRef}
          rows={1}
          placeholder={
            mode === 'task'
              ? t('Describe a task to dispatch to an item…  (Enter to dispatch)')
              : t('Message Tessera…  (Enter to send · Shift+Enter for a new line)')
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
            <div className="mode-toggle" role="tablist" aria-label={t("Send mode")}>
              <button
                className={`mode-seg${mode === 'chat' ? ' active' : ''}`}
                data-mode="chat"
                role="tab"
                aria-selected={mode === 'chat'}
                onClick={() => setMode('chat')}
              >
                {t("Chat")}</button>
              <button
                className={`mode-seg${mode === 'task' ? ' active' : ''}`}
                data-mode="task"
                role="tab"
                aria-selected={mode === 'task'}
                onClick={() => setMode('task')}
              >
                {t("Task")}</button>
            </div>
            {mode === 'task' ? <ItemSelector /> : null}
            {!connected ? (
              <button
                className={`pill-btn${settingsOpen ? ' active' : ''}`}
                data-action="toggle-session-settings"
                title={t("Session settings (provider, model, policy)")}
                onClick={() => controller.toggleSessionSettings()}
              >
                <SlidersIcon size={14} />
                <span>{connecting ? t('Starting…') : t('Session settings')}</span>
              </button>
            ) : (
              <span className="pill-btn static" data-policy-pill title={t('Policy mode: {policy} (fixed for this session)', { policy })}>
                <ShieldIcon size={14} />
                <span>{policyLabel(policy)}</span>
              </span>
            )}
          </div>
          <div className="composer-right">
            {mode === 'chat' && chatBusy ? (
              <button id="btn-cancel" className="send-btn stop" data-action="cancel-turn" title={t("Stop (cancel the current turn)")} onClick={() => void controller.cancelTurn()}>
                <StopIcon size={14} />
              </button>
            ) : (
              <button
                id="btn-send"
                className="send-btn"
                data-action={mode === 'task' ? 'dispatch-task' : 'send-prompt'}
                data-send-mode={mode}
                title={mode === 'task' ? t('Dispatch task') : t('Send')}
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
          ? t('Task mode · dispatches background work under an Item · {provider}', { provider: providerDisplay(provider) })
          : t('Enter send · Shift+Enter newline · 本机运行，密钥仅走环境变量') +
            (connected && sessionId ? ' · ' + t('session {id}', { id: sessionId.slice(0, 12) }) : '')}
      </div>
    </div>
  );
}

export type { StartOptions };
