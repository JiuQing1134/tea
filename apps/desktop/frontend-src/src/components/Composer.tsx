import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { KeyboardEvent } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { isBusy, basename } from '../logic';
import {
  SendIcon,
  StopIcon,
  ChevronDownIcon,
  ClockIcon,
  CloseIcon,
  FolderIcon,
  FileIcon,
  HistoryIcon,
} from '../icons';
import { defaultModelForProvider, isActiveTaskStatus, policyLabel, providerDisplay, taskStatusMeta } from '../util';
import { contextWindowFor, fmtTokensShort, pricingFor } from '../pricing';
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

/** Display label of the provider the current session is running on (profile name when known). */
function providerLabelOfActive(kind: string, profile: { name: string } | null): string {
  return profile ? profile.name : providerDisplay(kind);
}

/** Map a profile kind (`openai` | `anthropic`) to the provider name the sidecar reports. */
function kindToProvider(kind: string): string {
  return kind === 'openai' ? 'openai-compatible' : kind;
}

/** True when a saved profile belongs to the provider kind the live session reports. */
function profileMatchesProvider(profile: { kind: string } | null, activeProvider: string): boolean {
  if (!profile) return false;
  const k = kindToProvider(profile.kind);
  return k === activeProvider || profile.kind === activeProvider;
}

function elapsedText(task: Task): string {
  if (task.duration_ms) return `${(task.duration_ms / 1000).toFixed(1)}s`;
  if (task.status === 'running' && task.started_at) {
    const sec = Math.max(0, Math.floor(Date.now() / 1000 - task.started_at));
    return `${sec}s`;
  }
  return '';
}

/** Task status bar: only rendered while background tasks are active (attention chips + popover). */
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

/** Workspace picker inside the composer bottom bar (switch folder / recent workspaces). */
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
              autoFocus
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

/**
 * Bottom-right model button: shows the active provider · model and opens a
 * one-row picker (provider + model; Base URL only when the provider needs one).
 * Policy, context window, planner and verify gate live in Settings.
 */
const ModelPicker = memo(function ModelPicker() {
  const o = useStore((s) => s.ui.options);
  const profiles = useStore((s) => s.ui.profiles);
  const activeProfileId = useStore((s) => s.ui.activeProfileId);
  const connection = useStore((s) => s.app.connection);
  const connecting = useStore((s) => s.ui.connecting);
  const providerName = useStore((s) => s.app.providerName);
  const modelName = useStore((s) => s.app.modelName);
  const policyMode = useStore((s) => s.app.policyMode);
  const [open, setOpen] = useState(false);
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

  const connected = connection === 'connected';
  // A saved provider profile (Settings → 模型与 API) is selected with `profile:<id>`.
  const selProfile = o.provider.startsWith('profile:') ? profiles.find((p) => 'profile:' + p.id === o.provider) || null : null;
  // Provider name the selected profile resolves to (openai → openai-compatible, anthropic → anthropic).
  const selKind = kindToProvider(selProfile ? selProfile.kind : o.provider);
  const profileDefault = selProfile ? selProfile.model || (selProfile.kind === 'anthropic' ? 'claude-sonnet-4-5' : defaultModelForProvider('deepseek')) : '';
  const selDefault = selProfile ? profileDefault : defaultModelForProvider(o.provider);
  const activeProvider = providerName || selKind;
  const activeModel = modelName || o.model || selDefault;
  const selModel = o.model || selDefault;
  const showProvider = connected ? activeProvider : selKind;
  const activeProfile = connected && activeProfileId ? profiles.find((p) => p.id === activeProfileId) || null : null;
  const showProfile = connected ? (profileMatchesProvider(activeProfile, activeProvider) ? activeProfile : null) : selProfile;
  const providerLabel = showProfile ? showProfile.name : providerDisplay(showProvider);
  const needsBaseUrl = !selProfile && (o.provider === 'openai-compatible' || o.provider === 'anthropic');
  const differs = connected && (selKind !== activeProvider || selModel !== activeModel);
  const policy = connected ? policyMode || o.policy_mode : o.policy_mode;
  const pricing = pricingFor(selModel);
  const ctxWindow = contextWindowFor(selModel);
  // The session that "Apply to this session" resumes: the live one, or a pending resume target.
  const applyTarget = connected ? modelName || activeModel : '';
  const canApply = connected && !!activeProvider;

  return (
    <span className="composer-toolbar-item model-picker-wrap" ref={ref}>
      <button
        type="button"
        className={`tb-chip model-pick${open ? ' active' : ''}`}
        data-action="model-picker"
        data-provider={showProfile ? 'profile:' + showProfile.id : showProvider}
        data-model={connected ? activeModel : selModel}
        title={t('Switch provider & model')}
        disabled={connecting}
        onClick={() => setOpen((v) => !v)}
      >
        {connecting ? (
          <span className="mp-model">{t('Starting…')}</span>
        ) : (
          <>
            <span className="mp-prov">{providerLabel}</span>
            <span className="mp-sep">·</span>
            <span className="mp-model">{connected ? activeModel : selModel}</span>
          </>
        )}
        <ChevronDownIcon size={11} />
      </button>
      {open ? (
        <div className="model-pop" id="model-pop" data-popover="model-picker">
          <div className="mp-row">
            <select
              id="opt-provider"
              data-opt="provider"
              aria-label={t('Provider')}
              value={o.provider}
              onChange={(e) => controller.setProvider(e.target.value)}
            >
              {PROVIDERS.map(([v, label]) => (
                <option key={v} value={v}>
                  {t(label)}
                </option>
              ))}
              {profiles.length ? (
                <optgroup label={t('Saved providers')}>
                  {profiles.map((p) => (
                    <option key={p.id} value={`profile:${p.id}`}>
                      {p.name}
                    </option>
                  ))}
                </optgroup>
              ) : null}
            </select>
            <input
              id="opt-model"
              data-opt="model"
              aria-label={t('Model')}
              value={o.model}
              placeholder={selDefault}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => controller.setOption('model', e.target.value)}
            />
          </div>
          {needsBaseUrl ? (
            <input
              id="opt-base-url"
              data-opt="base_url"
              className="mp-url"
              aria-label={t('Base URL')}
              value={o.base_url}
              placeholder={t('Base URL')}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => controller.setOption('base_url', e.target.value)}
            />
          ) : null}
          {selProfile ? (
            <div className="mp-profile" data-profile-note data-profile-id={selProfile.id}>
              <div className="mp-profile-line">
                <span className="mp-profile-label">{t('Endpoint')}</span>
                <code className="mp-profile-url" title={selProfile.base_url}>{selProfile.base_url}</code>
              </div>
              <div className="mp-profile-foot">
                <span className="mp-profile-key" data-profile-key={selProfile.has_key ? 'saved' : 'none'}>
                  {selProfile.has_key ? t('API key saved ({hint})', { hint: selProfile.key_hint }) : t('No API key saved')}
                </span>
                <button
                  type="button"
                  className="link mp-settings-link"
                  data-action="model-open-providers"
                  onClick={() => {
                    setOpen(false);
                    controller.openSettings('providers');
                  }}
                >
                  {t('Manage providers…')}
                </button>
              </div>
            </div>
          ) : null}
          {pricing ? (
            <div className="mp-price" data-model-price>
              <span className="mp-price-line">
                {t('Price / 1M tokens (CNY): in ¥{input} · cache read ¥{cacheRead} · cache write ¥{cacheWrite} · out ¥{output}', {
                  input: String(pricing.input),
                  cacheRead: String(pricing.cacheRead),
                  cacheWrite: String(pricing.cacheWrite),
                  output: String(pricing.output),
                })}
              </span>
              {ctxWindow ? (
                <span className="mp-ctx" data-model-context>
                  {t('Context window')}: {fmtTokensShort(ctxWindow)}
                </span>
              ) : null}
            </div>
          ) : null}
          {differs ? (
            <div className="mp-note" data-model-pending>
              <span>
                {t('Current session uses {active}.', {
                  active: `${providerLabelOfActive(activeProvider, activeProfile)} · ${activeModel}`,
                })}
              </span>
              <div className="mp-note-actions">
                <button
                  type="button"
                  className="btn small primary"
                  data-action="model-apply-session"
                  data-apply-target={applyTarget}
                  disabled={!canApply}
                  title={t('Apply to this session')}
                  onClick={() => {
                    setOpen(false);
                    void controller.applyModelToSession();
                  }}
                >
                  {t('Apply to this session')}
                </button>
                <button
                  type="button"
                  className="btn small"
                  data-action="model-new-chat"
                  onClick={() => {
                    setOpen(false);
                    void controller.newChat();
                  }}
                >
                  {t('New chat')}
                </button>
              </div>
            </div>
          ) : null}
          <div className="mp-foot">
            <span className="mp-meta">
              {t('Policy')}: {policyLabel(policy)}
            </span>
            <button
              type="button"
              className="link mp-settings-link"
              data-action="model-open-settings"
              onClick={() => {
                setOpen(false);
                controller.openSettings();
              }}
            >
              {t('All settings…')}
            </button>
          </div>
        </div>
      ) : null}
    </span>
  );
});

/** Pending resume target (only shown while disconnected; × starts fresh instead). */
const ResumeChip = memo(function ResumeChip({ id }: { id: string }) {
  return (
    <span className="composer-toolbar-item">
      <span className="tb-chip resume-pill" data-resume-chip={id} title={t('Resuming session') + ': ' + id}>
        <HistoryIcon size={13} />
        <span className="resume-pill-id">{id.slice(0, 10)}…</span>
        <button
          type="button"
          className="resume-clear"
          data-action="clear-resume"
          title={t('start fresh instead')}
          aria-label={t('start fresh instead')}
          onClick={() => controller.setOption('resume', null)}
        >
          <CloseIcon size={11} />
        </button>
      </span>
    </span>
  );
});

export function Composer() {
  const connection = useStore((s) => s.app.connection);
  const busy = useStore((s) => isBusy(s.app));
  const connecting = useStore((s) => s.ui.connecting);
  const mode = useStore((s) => s.ui.composerMode);
  const resume = useStore((s) => s.ui.options.resume);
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
      // Not connected yet: sendPrompt starts the sidecar automatically with the
      // current provider/model and Settings defaults, then sends the prompt.
      const ok = await controller.sendPrompt(text);
      if (ok) controller.setComposerDraft('');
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
        <div className="composer-actions composer-toolbar composer-bottom" id="composer-toolbar">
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
            <WorkspaceChip />
            <ContextChip />
            <SubagentsChip />
            <TaskBar />
            {!connected && resume ? <ResumeChip id={resume} /> : null}
          </div>
          <div className="composer-right">
            <ModelPicker />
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
      </div>
    </div>
  );
}

export type { StartOptions };
