// Imperative controller: RPC client + host bridge + all async actions.
// Components call these functions; they only touch the external store
// (never the DOM), so the React tree is driven purely by state changes.

import { store, isMock } from './store';
import { t } from './i18n';
import { persistCollapsed } from './collapse';
import { defaultModelForProvider } from './util';
import {
  createRpcClient,
  createMockTransport,
  createTauriHost,
  createTauriTransport,
  createBrowserHost,
  formatReviewNotes,
  parseBreakpoint,
  splitArgs,
  basename,
  isOfficePath,
  breakpointSpec,
  toggleBreakpoint,
  setBreakpointCondition,
} from './logic';
import type {
  ActivityTab,
  ComposerMode,
  DebugActionArgs,
  DebugBreakpoint,
  DebugEvalResult,
  DebugExited,
  DebugForm,
  DebugFrame,
  DebugLaunchArgs,
  DebugLocal,
  DebugLogEntry,
  DebugSessionInfo,
  DebugState,
  DebugStatus,
  DebugStopped,
  FileState,
  HostBridge,
  Item,
  PluginResult,
  ProviderDraft,
  ReviewNote,
  SettingsPage,
  SidebarPanel,
  SkillResult,
  StartOptions,
  Tab,
  Task,
  TerminalState,
} from './types';

function errMsg(e: unknown): string {
  if (e === null || e === undefined) return 'unknown error';
  if (typeof e === 'string') return e;
  if (typeof e === 'object' && (e as any).message) return String((e as any).message);
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

const tauri = typeof window !== 'undefined' && (window as any).__TAURI__ && (window as any).__TAURI__.core ? (window as any).__TAURI__ : null;
const host: HostBridge = tauri ? createTauriHost(tauri) : createBrowserHost();
const transport: any = tauri ? createTauriTransport(tauri) : createMockTransport({ delayMs: 16 });

/** Latest editor contents per path (kept out of React state to avoid per-keystroke re-renders). */
const drafts = new Map<string, string>();
let fileNonce = 0;
let exitWaiters: Array<() => void> = [];

export function addToast(level: string, text: string): void {
  store.dispatch({ type: 'toast', level, text });
}

// --- recent workspaces (persisted; shown in the composer workspace chip) -------

const RECENT_WS_KEY = 'tessera.ui.recentWorkspaces.v1';

function loadRecentWorkspaces(): string[] {
  try {
    const raw = typeof window !== 'undefined' && window.localStorage ? window.localStorage.getItem(RECENT_WS_KEY) : null;
    const v = raw ? JSON.parse(raw) : [];
    return Array.isArray(v) ? v.filter((x: any) => typeof x === 'string' && x).slice(0, 6) : [];
  } catch {
    return [];
  }
}

function rememberWorkspace(path: string): void {
  const p = String(path || '').trim();
  if (!p) return;
  const prev = store.getState().ui.recentWorkspaces || [];
  const next = [p, ...prev.filter((x) => x !== p)].slice(0, 6);
  try {
    if (typeof window !== 'undefined' && window.localStorage) window.localStorage.setItem(RECENT_WS_KEY, JSON.stringify(next));
  } catch {
    /* ignore */
  }
  store.patchUi({ recentWorkspaces: next });
}

export function getDraft(path: string): string | undefined {
  return drafts.get(path);
}

const client = createRpcClient(transport, {
  onRecord: (record: any) => {
    store.dispatch({ type: 'rpc/record', record });
    // Keep the pinned session list current: refresh when a turn finishes so the
    // new session's prompt title / event count show up without a manual refresh.
    if (record && record.type === 'event' && record.event && record.event.type === 'turn/ended') void refreshSessions();
  },
  onLog: (entry: any) => store.dispatch({ type: 'log', stream: entry && entry.stream, line: entry && entry.line }),
  onExit: (info: any) => {
    store.dispatch({ type: 'rpc/exit', info });
    const waiters = exitWaiters.splice(0);
    for (const w of waiters) w();
    if (info && info.code !== 0 && info.code !== null && info.code !== undefined) {
      addToast('warn', t('Sidecar exited with code {code}', { code: info.code }));
    }
  },
  onProtocolError: (msg: string) => addToast('warn', t('Malformed record from sidecar: {msg}', { msg })),
});

// --- UI state helpers ---------------------------------------------------------

export function setPanel(panel: SidebarPanel): void {
  const ui = store.getState().ui;
  if (panel === 'chats') {
    // Clicking the active Chat icon again collapses the sidebar.
    if (ui.panel === 'chats' && !ui.settingsOpen && ui.sidebarOpen) {
      setSidebarOpen(false);
      return;
    }
    if (!ui.sidebarOpen) setSidebarOpen(true);
    store.patchUi({ panel: 'chats', settingsOpen: false });
    void refreshSessions();
    return;
  }
  // Stacked sidebar (tool view on top, session list below): clicking the active
  // function icon again closes the tool view and returns to the session list.
  if (ui.panel === panel && !ui.settingsOpen && ui.sidebarOpen) {
    store.patchUi({ panel: 'chats', settingsOpen: false });
    void refreshSessions();
    return;
  }
  if (!ui.sidebarOpen) setSidebarOpen(true);
  store.patchUi({ panel, settingsOpen: false });
  if (panel === 'search') {
    if (store.getState().ui.searchIndexed == null) void refreshSearchIndex();
  }
  if (panel === 'debug') {
    void debugRefreshState();
    debugPrefillProgram();
  }
  if (panel === 'skills') void searchSkills(store.getState().ui.skills.query);
  if (panel === 'plugins') void searchPlugins(store.getState().ui.plugins.query);
}

export function setSidebarOpen(open: boolean): void {
  persistCollapsed('sidebar', !open);
  if (store.getState().ui.sidebarOpen !== !!open) store.patchUi({ sidebarOpen: !!open });
}

export function toggleSidebar(): void {
  setSidebarOpen(!store.getState().ui.sidebarOpen);
}

export function openSearchPanel(): void {
  setSidebarOpen(true);
  store.patchUi({
    panel: 'search',
    settingsOpen: false,
    searchFocusNonce: store.getState().ui.searchFocusNonce + 1,
  });
  if (store.getState().ui.searchIndexed == null) void refreshSearchIndex();
}

export function openQuickOpen(open = true, mode: 'files' | 'symbols' = 'files'): void {
  store.patchUi({ quickOpenOpen: open, quickOpenMode: mode });
}

export function setSearchIndexed(n: number | null): void {
  const val = n == null || !Number.isFinite(Number(n)) ? null : Number(n);
  if (store.getState().ui.searchIndexed === val) return;
  store.patchUi({ searchIndexed: val });
}

/** Find in Files: workspace content search (host Rust command / browser mock). */
export async function searchContent(args: { query: string; case_sensitive?: boolean; regex?: boolean; max_results?: number }): Promise<any> {
  return host.search_content(args);
}

/** Quick Open: fuzzy file-name search (host Rust command / browser mock). */
export async function searchFiles(args: { query: string; limit?: number }): Promise<any> {
  const r = await host.search_files(args);
  if (r && typeof r.indexed === 'number') setSearchIndexed(r.indexed);
  return r;
}

// --- Orca-inspired: symbols, diff, session search, review notes ---------------

/** Workspace symbol search (fuzzy over declaration names). */
export async function searchSymbols(args: { query: string; limit?: number }): Promise<any> {
  return host.search_symbols(args);
}

/** Parsed git diff for the workspace (or a task worktree root). */
export async function getGitDiff(args: { scope?: 'working' | 'staged' | 'branch'; root?: string }): Promise<any> {
  return host.git_diff(args);
}

/** Search across past session histories (events.jsonl). */
export async function sessionsSearch(args: { query: string; limit?: number }): Promise<any> {
  return host.sessions_search(args);
}

/** Open the Changes (diff review) view for the workspace. */
export function openChanges(): void {
  store.patchUi({ panel: 'changes', changesBanner: null, settingsOpen: false });
}

/** Show a task worktree's diff in the Changes view. */
export function openTaskWorktreeDiff(task: Task): void {
  if (!task.worktree) return;
  store.setUi((ui) => ({
    ...ui,
    panel: 'changes',
    settingsOpen: false,
    changesBanner: { root: task.worktree!.path, branch: task.worktree!.branch, taskId: task.id },
    changesNonce: ui.changesNonce + 1,
  }));
  addToast('info', t('Showing worktree diff · {branch}', { branch: task.worktree.branch }));
}

export function closeChangesBanner(): void {
  store.setUi((ui) => ({ ...ui, changesBanner: null, changesNonce: ui.changesNonce + 1 }));
}

/** Remove a task's git worktree (RPC task_cleanup). */
export async function cleanupWorktree(taskId: string, opts: { force?: boolean; delete_branch?: boolean } = {}): Promise<void> {
  const cmd: any = { type: 'task_cleanup', task_id: taskId };
  if (opts.force) cmd.force = true;
  if (opts.delete_branch) cmd.delete_branch = true;
  try {
    const r = await client.send(cmd, { timeoutMs: 15000 });
    if (r && r.success && r.data && r.data.task) {
      store.dispatch({ type: 'orch/task', task: r.data.task });
      addToast('success', t('Worktree cleaned up · {title}', { title: r.data.task.title || taskId }));
    } else {
      addToast('error', t('Cleanup failed: {error}', { error: (r && r.error) || t('unknown error') }));
    }
  } catch (e) {
    addToast('error', t('Cleanup failed: {error}', { error: errMsg(e) }));
  }
}

/** Format review notes as Markdown and drop them into the chat composer. */
export function sendReviewNotes(notes: ReviewNote[]): boolean {
  const md = formatReviewNotes(notes);
  if (!md) {
    addToast('warn', t('Write at least one review note first'));
    return false;
  }
  const count = (Array.isArray(notes) ? notes : []).filter((n) => n && String(n.body || '').trim()).length;
  store.setUi((ui) => ({ ...ui, panel: 'chats', settingsOpen: false, activeTab: 'agent', composerMode: 'chat' }));
  fillComposer(md);
  setTimeout(() => {
    if (typeof window !== 'undefined') window.dispatchEvent(new CustomEvent('tessera-focus-composer'));
  }, 0);
  addToast('success', t('Review notes added to composer ({count})', { count }));
  return true;
}

/** Resume a session from a session-search hit. */
export async function resumeSessionHit(sessionId: string): Promise<void> {
  addToast('info', t('Resuming session {session}…', { session: sessionId }));
  await startSession({ resume: sessionId });
}

/** Query the search index size without returning results (fast). */
export async function refreshSearchIndex(): Promise<void> {
  try {
    const r = await host.search_files({ query: '', limit: 1 });
    if (r && typeof r.indexed === 'number') setSearchIndexed(r.indexed);
  } catch {
    setSearchIndexed(null);
  }
}

// --- skills & plugins catalogs ------------------------------------------------

let skillsSeq = 0;
export async function searchSkills(query: string): Promise<void> {
  const q = String(query ?? '');
  const seq = ++skillsSeq;
  store.setUi((ui) => ({ ...ui, skills: { ...ui.skills, status: 'loading', query: q, error: '' } }));
  try {
    const res = await host.skills_search({ query: q });
    if (seq !== skillsSeq) return;
    const results: SkillResult[] = res && Array.isArray(res.results) ? res.results : [];
    store.setUi((ui) => ({ ...ui, skills: { ...ui.skills, status: 'ready', results, query: q, error: '' } }));
  } catch (e) {
    if (seq !== skillsSeq) return;
    store.setUi((ui) => ({ ...ui, skills: { ...ui.skills, status: 'error', query: q, error: errMsg(e) } }));
  }
}

export function setSkillsFilter(filter: 'all' | 'installed'): void {
  store.setUi((ui) => ({ ...ui, skills: { ...ui.skills, filter } }));
}

export async function installSkill(name: string): Promise<void> {
  try {
    const r = await host.skills_install({ name });
    const installed = (r && r.installed) || { name };
    addToast('success', t('Installed skill · {name}', { name: installed.name || name }));
    await searchSkills(store.getState().ui.skills.query);
  } catch (e) {
    addToast('error', t('Skill install failed: {error}', { error: errMsg(e) }));
  }
}

export async function removeSkill(name: string): Promise<void> {
  try {
    await host.skills_remove({ name });
    addToast('success', t('Removed skill · {name}', { name }));
    await searchSkills(store.getState().ui.skills.query);
  } catch (e) {
    addToast('error', t('Skill remove failed: {error}', { error: errMsg(e) }));
  }
}

let pluginsSeq = 0;
export async function searchPlugins(query: string): Promise<void> {
  const q = String(query ?? '');
  const seq = ++pluginsSeq;
  store.setUi((ui) => ({ ...ui, plugins: { ...ui.plugins, status: 'loading', query: q, error: '' } }));
  try {
    const res = await host.plugins_search({ query: q });
    if (seq !== pluginsSeq) return;
    const results: PluginResult[] = res && Array.isArray(res.results) ? res.results : [];
    store.setUi((ui) => ({ ...ui, plugins: { ...ui.plugins, status: 'ready', results, query: q, error: '' } }));
  } catch (e) {
    if (seq !== pluginsSeq) return;
    store.setUi((ui) => ({ ...ui, plugins: { ...ui.plugins, status: 'error', query: q, error: errMsg(e) } }));
  }
}

export function setPluginsFilter(filter: 'all' | 'installed'): void {
  store.setUi((ui) => ({ ...ui, plugins: { ...ui.plugins, filter } }));
}

export async function installPlugin(name: string): Promise<void> {
  try {
    const r = await host.plugins_install({ name });
    const installed = (r && r.installed) || { name };
    addToast('success', t('Installed plugin · {name}', { name: installed.name || name }));
    await searchPlugins(store.getState().ui.plugins.query);
  } catch (e) {
    addToast('error', t('Plugin install failed: {error}', { error: errMsg(e) }));
  }
}

export async function removePlugin(name: string): Promise<void> {
  try {
    await host.plugins_remove({ name });
    addToast('success', t('Removed plugin · {name}', { name }));
    await searchPlugins(store.getState().ui.plugins.query);
  } catch (e) {
    addToast('error', t('Plugin remove failed: {error}', { error: errMsg(e) }));
  }
}

export async function setPluginEnabled(name: string, enabled: boolean): Promise<void> {
  try {
    await host.plugins_set_enabled({ name, enabled });
    addToast('info', t('{state} plugin · {name}', { state: enabled ? t('Enabled') : t('Disabled'), name }));
    await searchPlugins(store.getState().ui.plugins.query);
  } catch (e) {
    addToast('error', t('Plugin update failed: {error}', { error: errMsg(e) }));
  }
}

export function setRightOpen(open: boolean): void {
  persistCollapsed('right', !open);
  if (store.getState().ui.rightOpen !== !!open) store.patchUi({ rightOpen: !!open });
}

export function openItemsPanel(): void {
  setRightTab('items');
}

export function setRightTab(tab: 'items' | 'activity'): void {
  persistCollapsed('right', false);
  store.patchUi({ rightOpen: true, rightTab: tab });
}

export function toggleRight(): void {
  setRightOpen(!store.getState().ui.rightOpen);
}

export function setActivityTab(tab: ActivityTab): void {
  setRightOpen(true);
  store.patchUi({ rightTab: 'activity', activityTab: tab });
}

export function openSettings(page: SettingsPage = 'home'): void {
  store.patchUi({ settingsOpen: true, settingsPage: page, itemModal: { open: false, editing: null } });
  void refreshSettings();
}

export function closeSettings(): void {
  store.patchUi({ settingsOpen: false });
}

/** Switch the Settings hub to one page ('home' = the category buttons). */
export function setSettingsPage(page: SettingsPage): void {
  store.patchUi({ settingsPage: page });
}

/** Ask the Tauri host to tint the native title bar to match the active theme (round 20). */
export async function setWindowTheme(theme: string): Promise<void> {
  try {
    await host.setWindowTheme(theme);
  } catch {
    /* older host or browser mock: ignore */
  }
}

/** Reload saved provider profiles (public views: has_key / key_hint only) from the host. */
export async function refreshProfiles(): Promise<void> {
  try {
    const r = await host.providersList();
    const list = r && Array.isArray(r.profiles) ? r.profiles : [];
    store.patchUi({ profiles: list });
  } catch {
    store.patchUi({ profiles: [] });
  }
}

/** Create or update a provider profile (Settings → 模型与 API). */
export async function saveProvider(draft: ProviderDraft): Promise<{ ok: boolean; error?: string; id?: string }> {
  try {
    const r = await host.providersSave(draft);
    store.patchUi({ profiles: r && Array.isArray(r.profiles) ? r.profiles : [] });
    addToast('success', draft.id ? t('Provider saved') : t('Provider added'));
    return { ok: true, id: r && r.saved_id };
  } catch (e) {
    return { ok: false, error: errMsg(e) };
  }
}

export async function deleteProvider(id: string): Promise<{ ok: boolean; error?: string }> {
  try {
    const r = await host.providersDelete(id);
    store.patchUi({ profiles: r && Array.isArray(r.profiles) ? r.profiles : [] });
    addToast('success', t('Provider deleted'));
    return { ok: true };
  } catch (e) {
    const error = errMsg(e);
    addToast('error', t('Delete failed: {error}', { error }));
    return { ok: false, error };
  }
}

/** Ask the host to list models exposed by an endpoint (tessera models; key stays host-side). */
export async function fetchProviderModels(args: {
  id?: string;
  kind: string;
  base_url: string;
  auth?: string;
  api_key?: string;
}): Promise<{ ok: boolean; models?: Array<{ id: string; display_name?: string }>; error?: string }> {
  try {
    const r = await host.providersFetchModels(args);
    return { ok: true, models: r && Array.isArray(r.models) ? r.models : [] };
  } catch (e) {
    return { ok: false, error: errMsg(e) };
  }
}

/** Start a fresh chat: stop any running sidecar, clear the timeline, keep Items/Tasks. */
export async function newChat(): Promise<void> {
  const st = store.getState();
  if (st.ui.connecting) return;
  if (st.app.connection === 'connected' || st.app.connection === 'starting') {
    await stopSession({ silent: true });
  }
  store.dispatch({ type: 'timeline/reset' });
  store.dispatch({ type: 'connection', status: 'disconnected' });
  store.setUi((ui) => ({
    ...ui,
    activeTab: 'agent',
    rightTab: 'items',
    taskDetailId: null,
    activeProfileId: null,
    options: { ...ui.options, resume: null },
    scrollNonce: ui.scrollNonce + 1,
  }));
}

// --- composer draft (module-level external store; avoids whole-tree re-renders per keystroke) ---
let composerDraft = '';
const draftListeners = new Set<() => void>();
export function getComposerDraft(): string {
  return composerDraft;
}
export function subscribeComposerDraft(cb: () => void): () => void {
  draftListeners.add(cb);
  return () => {
    draftListeners.delete(cb);
  };
}
export function setComposerDraft(text: string): void {
  const next = String(text ?? '');
  if (next === composerDraft) return;
  composerDraft = next;
  for (const l of draftListeners) l();
}
export function fillComposer(text: string): void {
  store.patchUi({ composerMode: 'chat' });
  setComposerDraft(text);
}

/** Insert a saved prompt into the composer and focus it. */
export function usePrompt(text: string): void {
  fillComposer(text);
  try {
    if (typeof window !== 'undefined') window.dispatchEvent(new Event('tessera-focus-composer'));
  } catch {
    /* ignore */
  }
}

/** Ask the sidecar to compact the current session context now (RPC `compact`). */
export async function compactContext(): Promise<void> {
  try {
    const r = await client.send({ type: 'compact' }, { timeoutMs: 60000 });
    if (r && r.success && r.data) {
      if (r.data.compacted) {
        addToast('success', t('Context compacted — {dropped} messages folded; usage refreshes on the next model call.', { dropped: Number(r.data.dropped_messages) || 0 }));
      } else {
        addToast('info', t('Nothing to compact yet.'));
      }
    } else {
      addToast('error', t('Compact failed: {error}', { error: (r && r.error) || t('unknown error') }));
    }
  } catch (e) {
    addToast('error', t('Compact failed: {error}', { error: errMsg(e) }));
  }
}


export function setActiveTab(id: string): void {
  store.patchUi({ activeTab: id });
  const tab = store.getState().ui.tabs.find((t) => t.id === id);
  if (tab && tab.kind === 'terminal') {
    const ui = store.getState().ui;
    if (!ui.terminal.open) terminalPatch({ open: true });
    void terminalEnsureRunning();
  }
}

export function setOption<K extends keyof StartOptions>(key: K, value: StartOptions[K]): void {
  store.setUi((ui) => ({ ...ui, options: { ...ui.options, [key]: value } }));
}

/** Switch provider from the composer model picker; resets the model so the new provider's default applies. */
export function setProvider(provider: string): void {
  store.setUi((ui) => ({ ...ui, options: { ...ui.options, provider, model: '' } }));
}

export function setBottomTab(tab: ActivityTab): void {
  setActivityTab(tab);
}

export function toggleBottom(): void {
  toggleRight();
}

export function toggleProblems(): void {
  const ui = store.getState().ui;
  const showing = ui.rightOpen && ui.rightTab === 'activity' && ui.activityTab === 'problems';
  if (showing) {
    setRightOpen(false);
  } else {
    setRightOpen(true);
    store.patchUi({ rightTab: 'activity', activityTab: 'problems' });
  }
}

export function setBranchSeq(session: string, seq: number): void {
  store.setUi((ui) => ({ ...ui, branchDraft: { ...ui.branchDraft, [session]: { seq: Math.max(1, Number(seq) || 1) } } }));
}

export function copyText(text: string): void {
  if (!text) return;
  if (navigator.clipboard) {
    navigator.clipboard.writeText(text).then(
      () => addToast('info', t('Copied {text}', { text })),
      () => addToast('warn', t('Clipboard unavailable')),
    );
  }
}

// --- session lifecycle --------------------------------------------------------

function waitForExit(timeoutMs = 2000): Promise<void> {
  const conn = store.getState().app.connection;
  if (conn === 'exited' || conn === 'disconnected') return Promise.resolve();
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      resolve();
    };
    exitWaiters.push(finish);
    setTimeout(finish, timeoutMs);
  });
}

export async function stopSession({ silent = false }: { silent?: boolean } = {}): Promise<void> {
  const conn = store.getState().app.connection;
  if (conn !== 'connected' && conn !== 'starting') return;
  try {
    await client.shutdown();
  } catch {
    /* ignore: we still close the pipe below */
  }
  try {
    await client.stop();
  } catch {
    /* ignore */
  }
  await waitForExit(2000);
  if (!silent) store.dispatch({ type: 'connection', status: 'disconnected' });
}

export async function startSession({ resume = null }: { resume?: string | null } = {}): Promise<void> {
  const cur = store.getState();
  if (cur.ui.connecting) return;
  const opts: StartOptions = { ...cur.ui.options, resume: resume || null };
  store.patchUi({ options: opts });
  if (!cur.app.workspace) {
    store.patchUi({ startError: 'Open a workspace folder first (use the workspace button in the composer).' });
    return;
  }
  store.setUi((ui) => ({ ...ui, connecting: true, startError: '', activeTab: 'agent', scrollNonce: ui.scrollNonce + 1 }));

  // Replace any running sidecar (one RPC process at a time).
  const conn = store.getState().app.connection;
  if (conn !== 'disconnected' && conn !== 'exited') {
    await stopSession({ silent: true });
  }
  store.dispatch({ type: 'timeline/reset' });
  store.dispatch({ type: 'connection', status: 'starting' });

  // A saved provider profile (`profile:<id>`) is resolved by the host: it supplies the
  // provider kind, base URL and model default, and passes the API key to the sidecar
  // through the child process environment (the key never enters the UI or argv).
  const profileId = opts.provider.startsWith('profile:') ? opts.provider.slice('profile:'.length) : '';
  const profile = profileId ? cur.ui.profiles.find((p) => p.id === profileId) : null;
  const startOpts: Record<string, unknown> = {
    cwd: store.getState().app.workspace,
    provider: opts.provider,
    model: opts.model || null,
    policy_mode: opts.policy_mode,
    no_verify: !opts.verify_gate,
    no_plan: !opts.plan_first,
    resume: opts.resume || null,
  };
  if (profileId) {
    startOpts.profile_id = profileId;
    startOpts.provider = profile ? profile.kind : 'anthropic';
    if (!opts.model && profile && profile.model) startOpts.model = profile.model;
  } else if (opts.base_url) {
    startOpts.base_url = opts.base_url;
  }
  if (opts.context_window && Number(opts.context_window) > 0) startOpts.context_window = Number(opts.context_window);

  try {
    const info = await client.start(startOpts);
    store.dispatch({ type: 'connection', status: 'connected' });
    store.patchUi({ activeProfileId: profileId || null });
    const st = await client.getState();
    if (st && st.success && st.data) store.dispatch({ type: 'session/state', data: st.data });
    const ev = await client.getEvents(0, 4000);
    if (ev && ev.success && ev.data && Array.isArray(ev.data.events) && ev.data.events.length) {
      store.dispatch({ type: 'events/hydrate', events: ev.data.events });
    }
    store.patchUi({ startError: '' });
    addToast('success', t('Session started') + (opts.resume ? t(' (resumed {session})', { session: opts.resume }) : '') + (info && info.pid ? t(' — pid {pid}', { pid: info.pid }) : ''));
    void refreshOrch();
    // Keep the pinned session list in sync (the new session log already exists on disk).
    void refreshSessions();
  } catch (e) {
    const msg = errMsg(e);
    store.patchUi({ startError: msg });
    store.dispatch({ type: 'connection', status: 'disconnected' });
    addToast('error', t('Failed to start session: {error}', { error: msg }));
  } finally {
    store.patchUi({ connecting: false });
  }
}

/**
 * Apply the provider/model selected in the model picker to the live session
 * (round 16, FreeHand borrow: switch models inside a conversation). The sidecar
 * restarts with the same session resumed, so history stays and the next model
 * call uses the new provider/model. Refuses while a turn is running.
 */
export async function applyModelToSession(): Promise<void> {
  const st = store.getState();
  if (st.ui.connecting) return;
  const sid = st.app.sessionId || st.ui.options.resume || '';
  if (st.app.connection !== 'connected' || !sid) {
    addToast('warn', t('Start a session first; the model switch applies to the active conversation.'));
    return;
  }
  if (st.app.busy) {
    addToast('warn', t('Wait for the current turn to finish before switching the model.'));
    return;
  }
  const opts = st.ui.options;
  const model = opts.model || defaultModelForProvider(opts.provider);
  await startSession({ resume: sid });
  if (store.getState().app.connection === 'connected') {
    addToast('success', t('Switched to {model} in this session', { model }));
  }
}

export async function sendPrompt(text: string): Promise<boolean> {
  const st = store.getState();
  const trimmed = text.trim();
  if (!trimmed || st.ui.connecting) return false;
  // Not connected yet: start the sidecar automatically, then send.
  if (st.app.connection !== 'connected') {
    if (!st.app.workspace) {
      addToast('warn', t('Open a workspace folder first'));
      return false;
    }
    await startSession({ resume: st.ui.options.resume || null });
    if (store.getState().app.connection !== 'connected') return false;
  }
  if (store.getState().app.busy) {
    addToast('warn', t('Tessera is still working — wait or press Stop first'));
    return false;
  }
  store.setUi((ui) => ({ ...ui, scrollNonce: ui.scrollNonce + 1 }));
  const r = await client.prompt(trimmed);
  if (!(r && r.success)) addToast('error', t('Prompt failed: {error}', { error: (r && r.error) || t('unknown error') }));
  return !!(r && r.success);
}

export async function cancelTurn(): Promise<void> {
  await client.cancel();
}

export async function respondApproval(id: string, decision: string, feedback: string): Promise<void> {
  if (store.getState().ui.approvalBusy || !id) return;
  const fb = decision === 'deny_with_feedback' ? String(feedback || '').trim() : '';
  store.patchUi({ approvalBusy: true });
  const r = await client.approvalResponse(id, decision, fb || undefined);
  store.patchUi({ approvalBusy: false });
  if (r && r.success) {
    store.dispatch({
      type: 'approval/answer',
      id,
      decision: decision === 'deny_with_feedback' || decision === 'deny' ? 'deny' : decision,
      feedback: fb || null,
    });
  } else {
    addToast('error', t('Approval not accepted: {error}', { error: (r && r.error) || t('unknown error') }));
  }
}

// --- workspace / explorer -----------------------------------------------------

export async function openWorkspace(path: string): Promise<void> {
  const p = String(path || '').trim();
  if (!p) {
    addToast('warn', t('Enter a workspace folder path'));
    return;
  }
  try {
    const res = await host.setRoot(p);
    const root = (res && res.root) || p;
    store.dispatch({ type: 'workspace/set', root });
    rememberWorkspace(root);
    store.patchUi({
      treeChildren: {},
      treeExpanded: [],
      balance: { status: 'idle', report: null, error: null },
      pendingJump: null,
    });
    await loadTree('');
    void refreshTrust();
    void refreshSessions();
  } catch (e) {
    addToast('error', t('Cannot open workspace: {error}', { error: errMsg(e) }));
  }
}

async function loadTree(rel: string): Promise<void> {
  let entries: any[] = [];
  try {
    const res = await host.list(rel || null);
    entries = Array.isArray(res) ? res : [];
  } catch (e) {
    addToast('error', t('List failed: {error}', { error: errMsg(e) }));
  }
  store.setUi((ui) => ({ ...ui, treeChildren: { ...ui.treeChildren, [rel]: entries } }));
}

export async function toggleDir(rel: string): Promise<void> {
  const ui = store.getState().ui;
  if (ui.treeExpanded.includes(rel)) {
    store.patchUi({ treeExpanded: ui.treeExpanded.filter((x) => x !== rel) });
    return;
  }
  const next = [...ui.treeExpanded, rel];
  if (Object.prototype.hasOwnProperty.call(ui.treeChildren, rel)) {
    store.patchUi({ treeExpanded: next });
    return;
  }
  store.patchUi({ treeExpanded: next, treeChildren: { ...ui.treeChildren, [rel]: null } });
  await loadTree(rel);
}

export async function refreshExplorer(): Promise<void> {
  const st = store.getState();
  if (!st.app.workspace) return;
  const expanded = [...st.ui.treeExpanded];
  store.patchUi({ treeChildren: {} });
  await loadTree('');
  for (const rel of expanded) await loadTree(rel);
}

// --- files / editor -----------------------------------------------------------

function fileTabId(path: string): string {
  return `file:${path}`;
}

function withTab(tabs: Tab[], path: string): Tab[] {
  const id = fileTabId(path);
  return tabs.some((t) => t.id === id) ? tabs : [...tabs, { id, kind: 'file', title: basename(path), path }];
}

export async function openFile(path: string): Promise<void> {
  const id = fileTabId(path);
  const ui = store.getState().ui;
  const tabs = withTab(ui.tabs, path);
  if (!ui.files[path]) {
    store.setUi((u) => ({
      ...u,
      tabs,
      activeTab: id,
      files: { ...u.files, [path]: { status: 'loading', nonce: ++fileNonce } },
    }));
    await loadFile(path);
  } else {
    store.patchUi({ tabs, activeTab: id });
  }
}

async function loadFile(path: string): Promise<void> {
  let f: FileState;
  try {
    if (isOfficePath(path)) {
      const view = await host.officePreview(path);
      f = { status: 'ready', office: view, content: '', original: '', dirty: false, nonce: ++fileNonce };
    } else {
      const r = await host.read(path);
      const content = (r && r.content) || '';
      drafts.set(path, content);
      f = {
        status: 'ready',
        content,
        original: content,
        dirty: false,
        truncated: !!(r && r.truncated),
        size: (r && r.size) || 0,
        nonce: ++fileNonce,
      };
    }
  } catch (e) {
    f = { status: 'error', error: errMsg(e), nonce: ++fileNonce };
  }
  store.setUi((ui) => ({ ...ui, files: { ...ui.files, [path]: f } }));
}

/** Open a file from an external reference (Problems panel) and jump to a 1-based line / 0-based column. */
export async function openProblem(path: string, line: number, col: number): Promise<void> {
  const id = fileTabId(path);
  const ui = store.getState().ui;
  const tabs = withTab(ui.tabs, path);
  if (!ui.files[path]) {
    store.setUi((u) => ({
      ...u,
      tabs,
      activeTab: id,
      files: { ...u.files, [path]: { status: 'loading', nonce: ++fileNonce } },
    }));
    await loadFile(path);
  } else {
    store.patchUi({ tabs, activeTab: id });
  }
  store.patchUi({ pendingJump: { path, line: Number(line) || 1, col: Number(col) || 0, id: Date.now() + Math.random() } });
}

export function clearPendingJump(id: number): void {
  const pj = store.getState().ui.pendingJump;
  if (pj && pj.id === id) store.patchUi({ pendingJump: null });
}

/** Called by the editor (CodeMirror or textarea) on every content change. */
export function editorChange(path: string, text: string): void {
  drafts.set(path, text);
  const ui = store.getState().ui;
  const f = ui.files[path];
  if (!f || f.status !== 'ready') return;
  const dirty = text !== (f.original ?? '');
  if (dirty !== f.dirty) {
    store.setUi((u) => ({
      ...u,
      files: { ...u.files, [path]: { ...u.files[path], dirty } },
    }));
  }
}

export function closeTab(id: string): void {
  const ui = store.getState().ui;
  const idx = ui.tabs.findIndex((t) => t.id === id);
  if (idx < 0) return;
  const gone = ui.tabs[idx];
  if (gone.kind === 'terminal') {
    const tabs = ui.tabs.filter((_, i) => i !== idx);
    const activeTab = ui.activeTab === id ? tabs[Math.max(0, idx - 1)]?.id || 'agent' : ui.activeTab;
    store.patchUi({ tabs, activeTab });
    terminalPatch({ open: false });
    return;
  }
  if (gone.kind !== 'file') return;
  const tabs = ui.tabs.filter((_, i) => i !== idx);
  const files = { ...ui.files };
  if (gone.path) {
    delete files[gone.path];
    drafts.delete(gone.path);
  }
  const activeTab = ui.activeTab === id ? tabs[Math.max(0, idx - 1)]?.id || 'agent' : ui.activeTab;
  store.patchUi({ tabs, files, activeTab });
}

export async function saveActiveFile(): Promise<void> {
  const ui = store.getState().ui;
  const tab = ui.tabs.find((t) => t.id === ui.activeTab && t.kind === 'file');
  if (!tab || !tab.path) return;
  const path = tab.path;
  const f = ui.files[path];
  if (!f || f.status !== 'ready' || f.office || f.truncated || !f.dirty) return;
  const content = drafts.get(path) ?? f.content ?? '';
  try {
    await host.write(path, content);
    drafts.set(path, content);
    store.setUi((u) => {
      const cur = u.files[path];
      if (!cur) return u;
      return {
        ...u,
        files: { ...u.files, [path]: { ...cur, content, original: content, dirty: false, nonce: ++fileNonce } },
      };
    });
    addToast('success', t('Saved {path}', { path }));
  } catch (e) {
    addToast('error', t('Save failed: {error}', { error: errMsg(e) }));
  }
}

// --- debug panel (DAP) ---------------------------------------------------------

let debugLogSeq = 0;
const DEBUG_SOURCE_RE = /\.(py|pyw|rs|c|cc|cpp|cxx)$/i;

function debugPatch(partial: Partial<DebugState>): void {
  store.patchUi((ui) => ({ debug: { ...ui.debug, ...partial } }));
}

function debugLog(kind: DebugLogEntry['kind'], text: string): void {
  const entry: DebugLogEntry = { id: ++debugLogSeq, kind, text, at: Date.now() };
  store.patchUi((ui) => ({ debug: { ...ui.debug, log: [...ui.debug.log, entry].slice(-200) } }));
}

/** Merge adapter `verified` flags onto the UI breakpoint list (matched by path + line). */
function debugMergeBreakpoints(list: DebugBreakpoint[], resBp: any): DebugBreakpoint[] {
  const items: any[] = resBp && Array.isArray(resBp.items) ? resBp.items : [];
  return list.map((b) => {
    const hit = items.find((it) => it && it.path === b.path && Number(it.line) === b.line);
    return hit ? { ...b, verified: !!hit.verified } : { ...b, verified: undefined };
  });
}

/** Parse a host `sessions` summary array (multi-session Debug panel). */
function debugParseSessions(raw: any): DebugSessionInfo[] | null {
  if (!Array.isArray(raw)) return null;
  const out: DebugSessionInfo[] = [];
  for (const s of raw) {
    if (!s || typeof s !== 'object' || !s.session_id) continue;
    out.push({
      session_id: String(s.session_id),
      program: String(s.program || ''),
      adapter: String(s.adapter || ''),
      state: String(s.state || 'idle'),
      running: !!s.running,
    });
  }
  return out;
}

/** Convert a host `debug_launch` / `debug_action` / `debug_state` payload into UI state. */
function debugFromHost(res: any, cur: DebugState): Partial<DebugState> {
  const patch: Partial<DebugState> = {};
  if (!res || typeof res !== 'object') return patch;
  const sessions = debugParseSessions(res.sessions);
  if (sessions) patch.sessions = sessions;
  const activeId = typeof res.active_id === 'string' ? res.active_id : null;
  if (activeId !== null) patch.activeSessionId = activeId;
  else if (sessions && sessions.length === 0) patch.activeSessionId = null;
  const state = typeof res.state === 'string' ? res.state : '';
  if (state === 'idle') {
    return {
      ...patch,
      session: false,
      running: false,
      status: 'idle',
      adapter: '',
      program: '',
      stopped: null,
      exited: null,
      frames: [],
      locals: [],
      selectedFrameId: null,
      sessions: sessions || [],
      activeSessionId: null,
    };
  }
  if (state) {
    patch.session = true;
    patch.status = state as DebugStatus;
  }
  if (typeof res.running === 'boolean') patch.running = res.running;
  if (typeof res.adapter === 'string') patch.adapter = res.adapter;
  if (typeof res.program === 'string') patch.program = res.program;
  if (typeof res.session_id === 'string' && !res.active_id) patch.activeSessionId = res.session_id;
  if (res.breakpoints && Array.isArray(res.breakpoints.items)) {
    patch.breakpoints = debugMergeBreakpoints(cur.breakpoints, res.breakpoints);
  }
  let stoppedApplied = false;
  if ('stopped' in res) {
    const st = res.stopped as DebugStopped | null;
    if (st && typeof st === 'object') {
      const frames: DebugFrame[] = Array.isArray(st.frames) ? st.frames : st.frame ? [st.frame] : [];
      const locals: DebugLocal[] = Array.isArray(st.locals) ? st.locals : [];
      const topId = st.frame && typeof st.frame.id === 'number' ? st.frame.id : frames[0] ? frames[0].id : null;
      patch.stopped = { ...st, frames, locals };
      patch.frames = frames;
      patch.locals = locals;
      patch.selectedFrameId = topId;
      patch.exited = null;
      stoppedApplied = true;
    } else if (st === null) {
      patch.stopped = null;
    }
  }
  // `status` / `select` responses carry cached frames+locals at the top level
  // (no `stopped` object since nothing changed): restore them for the UI.
  if (!stoppedApplied && state === 'stopped' && patch.stopped === undefined) {
    if (Array.isArray(res.frames)) {
      const frames = res.frames as DebugFrame[];
      const locals = Array.isArray(res.locals) ? (res.locals as DebugLocal[]) : [];
      patch.frames = frames;
      patch.locals = locals;
      patch.selectedFrameId = frames[0] ? frames[0].id : null;
    }
  }
  if ('exited' in res) {
    const ex = res.exited as DebugExited | null;
    if (ex && typeof ex === 'object') {
      patch.exited = ex;
      patch.stopped = null;
      patch.frames = [];
      patch.locals = [];
      patch.selectedFrameId = null;
    } else if (ex === null && patch.stopped) {
      patch.exited = null;
    }
  }
  return patch;
}

/** Log an outcome + auto-open the stopped frame's file (skipped for passive `status` sync). */
function debugApplyOutcome(res: any, context: 'launch' | 'step' | 'continue' | 'pause' | 'status'): void {
  if (!res || typeof res !== 'object') return;
  if (res.stopped && typeof res.stopped === 'object') {
    const st = res.stopped as DebugStopped;
    const f = st.frame;
    const where = f ? `${f.name} · ${f.path}:${f.line}` : 'paused';
    debugLog('stop', `Paused (${st.reason || 'stop'}) at ${where}`);
    if (context !== 'status' && f && f.path) {
      void openProblem(f.path, f.line, Math.max(0, (f.column || 1) - 1));
    }
  } else if (res.exited && typeof res.exited === 'object') {
    const ex = res.exited as DebugExited;
    const code = ex.code !== null && ex.code !== undefined ? ` (code ${ex.code})` : '';
    debugLog('exit', `Program exited${code}${ex.detail ? ` — ${ex.detail}` : ''}`);
  } else if (res.state === 'running' && res.note) {
    debugLog('info', String(res.note));
  }
}

/** Prefill the program input from the active editor file (if debuggable) or the last launch. */
export function debugPrefillProgram(): void {
  const dbg = store.getState().ui.debug;
  if (dbg.form.program.trim()) return;
  const ui = store.getState().ui;
  const tab = ui.tabs.find((t) => t.id === ui.activeTab && t.kind === 'file');
  const guess = tab && tab.path && DEBUG_SOURCE_RE.test(tab.path) ? tab.path : dbg.lastProgram;
  if (guess) debugSetForm({ program: guess });
}

export function debugSetForm(patch: Partial<DebugForm>): void {
  store.patchUi((ui) => ({ debug: { ...ui.debug, form: { ...ui.debug.form, ...patch } } }));
}

/** Push the current breakpoint list (with conditions) to the active host session. */
async function debugSyncBreakpoints(): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (!dbg.session) return;
  try {
    const res = await host.debug_set_breakpoints({
      breakpoints: dbg.breakpoints.map((b) => breakpointSpec(b)),
      session_id: dbg.activeSessionId || undefined,
    });
    if (res && typeof res === 'object') {
      const cur = store.getState().ui.debug;
      const patch = debugFromHost(res, cur);
      store.patchUi((ui) => ({ debug: { ...ui.debug, ...patch } }));
    }
  } catch (e) {
    debugLog('warn', `Breakpoint sync failed: ${errMsg(e)}`);
  }
}

export function debugAddBreakpoint(input: string): boolean {
  const bp = parseBreakpoint(input);
  if (!bp) {
    addToast('warn', t('Invalid breakpoint "{input}" — use path:line (e.g. examples/demo.py:3)', { input: String(input || '').trim() }));
    return false;
  }
  const dbg = store.getState().ui.debug;
  if (dbg.breakpoints.some((b) => b.path === bp.path && b.line === bp.line)) return true;
  debugPatch({ breakpoints: [...dbg.breakpoints, bp], error: '' });
  void debugSyncBreakpoints();
  return true;
}

/** Toggle a breakpoint from the editor gutter (adds when absent, removes when present). */
export function debugToggleBreakpointAtLine(path: string, line: number): boolean {
  const n = Number(line) || 0;
  if (!path || n <= 0) return false;
  const dbg = store.getState().ui.debug;
  const had = dbg.breakpoints.some((b) => b.path === path && b.line === n);
  debugPatch({ breakpoints: toggleBreakpoint(dbg.breakpoints, path, n), error: '' });
  debugLog('info', `${had ? 'Removed' : 'Added'} breakpoint ${path}:${n}`);
  void debugSyncBreakpoints();
  return !had;
}

/** Set (or clear, with an empty value) the condition of an existing breakpoint. */
export function debugSetBreakpointCondition(path: string, line: number, condition: string): void {
  const dbg = store.getState().ui.debug;
  const next = setBreakpointCondition(dbg.breakpoints, path, line, condition);
  debugPatch({ breakpoints: next, error: '' });
  const bp = next.find((b) => b.path === path && b.line === line);
  debugLog('info', bp && bp.condition ? `Breakpoint ${path}:${line} condition: ${bp.condition}` : `Breakpoint ${path}:${line} is unconditional`);
  void debugSyncBreakpoints();
}

/** 1-based cursor line from the mounted CodeMirror editor (or the textarea fallback). */
function editorCursorLine(): number | null {
  const ext = typeof window !== 'undefined' ? (window as any).TesseraEditor : null;
  if (ext && typeof ext.isMounted === 'function' && ext.isMounted() && typeof ext.getCursor === 'function') {
    try {
      const cur = ext.getCursor();
      if (cur && Number(cur.line) >= 1) return Number(cur.line);
    } catch {
      /* fall through to the textarea */
    }
  }
  if (typeof document !== 'undefined') {
    const ta = document.getElementById('editor-textarea') as HTMLTextAreaElement | null;
    if (ta && typeof ta.selectionStart === 'number') {
      return ta.value.slice(0, ta.selectionStart).split('\n').length;
    }
  }
  return null;
}

export function debugAddBreakpointAtCursor(): boolean {
  const ui = store.getState().ui;
  const tab = ui.tabs.find((t) => t.id === ui.activeTab && t.kind === 'file');
  if (!tab || !tab.path) {
    addToast('info', t('Open a source file tab first, then add a breakpoint at the cursor.'));
    return false;
  }
  const f = ui.files[tab.path];
  if (f && f.office) {
    addToast('info', t('Office previews cannot have breakpoints — open a source file tab.'));
    return false;
  }
  const line = editorCursorLine();
  if (!line) {
    addToast('warn', t('Could not read the editor cursor position.'));
    return false;
  }
  const already = store.getState().ui.debug.breakpoints.some((b) => b.path === tab.path && b.line === line);
  const ok = debugAddBreakpoint(`${tab.path}:${line}`);
  if (ok) {
    addToast('info', already ? t('Breakpoint already set at {path}:{line}', { path: tab.path, line }) : t('Breakpoint added at {path}:{line}', { path: tab.path, line }));
  }
  return ok;
}

export function debugRemoveBreakpoint(path: string, line: number): void {
  const dbg = store.getState().ui.debug;
  debugPatch({ breakpoints: dbg.breakpoints.filter((b) => !(b.path === path && b.line === line)) });
  void debugSyncBreakpoints();
}

export function debugClearBreakpoints(): void {
  debugPatch({ breakpoints: [] });
  void debugSyncBreakpoints();
}

export function debugSetEvalInput(text: string): void {
  store.patchUi((ui) => ({ debug: { ...ui.debug, evalInput: text } }));
}

export async function debugLaunch(): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (dbg.busy) return;
  const program = dbg.form.program.trim();
  if (!program) {
    debugPatch({ error: 'Enter a program to debug (e.g. examples/demo.py).' });
    return;
  }
  const args = splitArgs(dbg.form.args);
  const adapter = dbg.form.adapter.trim();
  const breakpoints = dbg.breakpoints.map((b) => breakpointSpec(b));
  debugPatch({ busy: true, error: '', stopped: null, exited: null, frames: [], locals: [], selectedFrameId: null });
  debugLog(
    'info',
    `Launch ${program}${args.length ? ` ${args.join(' ')}` : ''}${breakpoints.length ? ` · ${breakpoints.length} breakpoint${breakpoints.length === 1 ? '' : 's'}` : ''}${adapter ? ` · adapter ${adapter}` : ''}`,
  );
  try {
    const req: DebugLaunchArgs = {
      program,
      args,
      adapter: adapter || undefined,
      breakpoints,
      stop_on_entry: dbg.form.stop_on_entry,
    };
    const res = await host.debug_launch(req);
    const cur = store.getState().ui.debug;
    const patch = debugFromHost(res, cur);
    const next: Partial<DebugState> = {
      ...patch,
      form: { ...cur.form, program },
      lastProgram: program,
      busy: false,
      error: '',
      adapter: patch.adapter || cur.adapter || 'dap',
    };
    if (res && res.state === 'exited') {
      next.session = true;
      next.running = false;
      next.status = 'exited';
      next.stopped = null;
      next.frames = [];
      next.locals = [];
      next.selectedFrameId = null;
    }
    store.patchUi((ui) => ({ debug: { ...ui.debug, ...next } }));
    debugApplyOutcome(res, 'launch');
  } catch (e) {
    const msg = errMsg(e);
    debugPatch({ busy: false, error: msg });
    debugLog('error', `Launch failed: ${msg}`);
    addToast('error', t('Debug launch failed: {error}', { error: msg }));
  }
}

async function debugRunControl(action: 'continue' | 'next' | 'step_in' | 'step_out' | 'pause'): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (dbg.busy || !dbg.session) return;
  debugPatch({ busy: true, error: '' });
  debugLog('info', `▶ ${action.replace('_', ' ')}`);
  try {
    const res = await host.debug_action({ action });
    const cur = store.getState().ui.debug;
    const patch = debugFromHost(res, cur);
    const state = res && typeof res.state === 'string' ? res.state : '';
    if (state === 'running') {
      patch.stopped = null;
      patch.frames = [];
      patch.locals = [];
      patch.selectedFrameId = null;
    } else if (state === 'exited') {
      patch.session = true;
      patch.running = false;
      patch.status = 'exited';
      patch.stopped = null;
      patch.exited = res.exited || { detail: 'program exited', code: null };
      patch.frames = [];
      patch.locals = [];
      patch.selectedFrameId = null;
    }
    store.patchUi((ui) => ({ debug: { ...ui.debug, ...patch, busy: false, error: '' } }));
    debugApplyOutcome(res, action === 'continue' ? 'continue' : action === 'pause' ? 'pause' : 'step');
  } catch (e) {
    const msg = errMsg(e);
    debugPatch({ busy: false, error: msg });
    debugLog('error', `${action} failed: ${msg}`);
    addToast('error', t('Debug {action} failed: {error}', { action, error: msg }));
  }
}

export const debugContinue = (): Promise<void> => debugRunControl('continue');
export const debugNext = (): Promise<void> => debugRunControl('next');
export const debugStepIn = (): Promise<void> => debugRunControl('step_in');
export const debugStepOut = (): Promise<void> => debugRunControl('step_out');
export const debugPause = (): Promise<void> => debugRunControl('pause');

export async function debugStop(sessionId?: string): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (dbg.busy || !dbg.session) return;
  const target = sessionId || dbg.activeSessionId || undefined;
  debugPatch({ busy: true, error: '' });
  try {
    const req: DebugActionArgs = { action: 'terminate' };
    if (target) req.session_id = target;
    const res = await host.debug_action(req);
    const cur = store.getState().ui.debug;
    const terminated = res && typeof res.terminated === 'string' ? res.terminated : target || '';
    const patch = debugFromHost(res, cur);
    const next: Partial<DebugState> = { ...patch, busy: false, error: '' };
    if (!res || res.state === 'idle' || !res.state) {
      Object.assign(next, {
        session: false,
        running: false,
        status: 'idle' as DebugStatus,
        adapter: '',
        program: '',
        stopped: null,
        exited: null,
        frames: [],
        locals: [],
        threads: [],
        selectedFrameId: null,
        activeSessionId: null,
        sessions: res && Array.isArray(res.sessions) ? debugParseSessions(res.sessions) || [] : [],
      });
    } else if (res.state === 'exited') {
      Object.assign(next, {
        session: true,
        running: false,
        status: 'exited' as DebugStatus,
        stopped: null,
        frames: [],
        locals: [],
        selectedFrameId: null,
        exited: res.exited || { detail: 'program exited', code: null },
      });
    } else {
      next.session = true;
      next.status = res.state as DebugStatus;
    }
    store.patchUi((ui) => ({ debug: { ...ui.debug, ...next } }));
    debugLog('info', `Session ${terminated || '?'} terminated`);
    if (terminated) addToast('info', t('Debug session {session} terminated', { session: terminated }));
  } catch (e) {
    const msg = errMsg(e);
    debugPatch({ busy: false, error: msg });
    debugLog('error', `Terminate failed: ${msg}`);
    addToast('error', t('Debug terminate failed: {error}', { error: msg }));
  }
}

/** Switch the active debug session (multi-session Debug panel). */
export async function debugSelectSession(sessionId: string): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (dbg.busy || !sessionId || sessionId === dbg.activeSessionId) return;
  debugPatch({ busy: true, error: '' });
  try {
    const res = await host.debug_action({ action: 'select', session_id: sessionId });
    const cur = store.getState().ui.debug;
    const patch = debugFromHost(res, cur);
    store.patchUi((ui) => ({ debug: { ...ui.debug, ...patch, busy: false, error: '' } }));
    debugLog('info', `Switched to session ${sessionId}`);
  } catch (e) {
    const msg = errMsg(e);
    debugPatch({ busy: false, error: msg });
    debugLog('error', `select failed: ${msg}`);
    addToast('error', t('Debug session switch failed: {error}', { error: msg }));
  }
}

export async function debugEvaluate(exprOverride?: string): Promise<void> {
  const dbg = store.getState().ui.debug;
  const expression = (exprOverride ?? dbg.evalInput).trim();
  if (!expression) return;
  if (!dbg.session) {
    debugPatch({ error: 'Launch a debug session before evaluating expressions.' });
    return;
  }
  if (dbg.busy) return;
  const frameId = dbg.selectedFrameId ?? (dbg.stopped && dbg.stopped.frame ? dbg.stopped.frame.id : undefined);
  debugPatch({ busy: true, error: '' });
  try {
    const req: DebugActionArgs = { action: 'eval', expression };
    if (frameId) req.frame_id = frameId;
    const res = await host.debug_action(req);
    const entry: DebugEvalResult =
      res && res.error !== undefined
        ? { expression: String(res.expression || expression), error: String(res.error) }
        : { expression: String((res && res.expression) || expression), result: String(res && res.result !== undefined ? res.result : '') };
    const cur = store.getState().ui.debug;
    store.patchUi((ui) => ({
      debug: { ...ui.debug, busy: false, error: '', watches: [entry, ...cur.watches].slice(0, 30), evalInput: '' },
    }));
    if (entry.error !== undefined) debugLog('warn', `${entry.expression} → error: ${entry.error}`);
    else debugLog('eval', `${entry.expression} → ${entry.result}`);
  } catch (e) {
    const msg = errMsg(e);
    const cur = store.getState().ui.debug;
    const entry: DebugEvalResult = { expression, error: msg };
    store.patchUi((ui) => ({
      debug: { ...ui.debug, busy: false, watches: [entry, ...cur.watches].slice(0, 30) },
    }));
    debugLog('error', `eval failed: ${msg}`);
  }
}

/** Select a call-stack frame: open its file/line and load that frame's locals. */
export async function debugSelectFrame(frame: DebugFrame): Promise<void> {
  const dbg = store.getState().ui.debug;
  if (!dbg.session) return;
  debugPatch({ selectedFrameId: frame.id });
  if (frame.path) void openProblem(frame.path, frame.line, Math.max(0, (frame.column || 1) - 1));
  if (dbg.status !== 'stopped' || dbg.busy) return;
  try {
    const res = await host.debug_action({ action: 'locals', frame_id: frame.id });
    const locals: DebugLocal[] = res && Array.isArray(res.locals) ? res.locals : [];
    if (store.getState().ui.debug.selectedFrameId === frame.id) debugPatch({ locals });
  } catch (e) {
    debugLog('warn', `locals(${frame.id}) failed: ${errMsg(e)}`);
  }
}

/** Sync the panel with the host's session (e.g. when the Debug rail icon is clicked). */
export async function debugRefreshState(): Promise<void> {
  if (store.getState().ui.debug.busy) return;
  try {
    const res = await host.debug_state();
    if (!res || typeof res !== 'object') return;
    const cur = store.getState().ui.debug;
    const state = typeof res.state === 'string' ? res.state : '';
    if (state === 'idle' || (!state && !res.running)) {
      const idlePatch = debugFromHost(res, cur);
      store.patchUi((ui) => ({
        debug: {
          ...ui.debug,
          ...idlePatch,
          session: false,
          running: false,
          status: 'idle',
          adapter: '',
          program: '',
          stopped: null,
          exited: null,
          frames: [],
          locals: [],
          selectedFrameId: null,
        },
      }));
      return;
    }
    const patch = debugFromHost(res, cur);
    const nextStatus = (patch.status || cur.status) as DebugStatus;
    if (nextStatus === 'exited') {
      patch.session = true;
      patch.running = false;
      patch.status = 'exited';
      patch.stopped = null;
      patch.frames = [];
      patch.locals = [];
      patch.selectedFrameId = null;
    }
    store.patchUi((ui) => ({ debug: { ...ui.debug, ...patch } }));
  } catch {
    // Best-effort sync: keep local state when the host cannot answer.
  }
}

// --- terminal panel -------------------------------------------------------------

let terminalPolling = false;
let terminalPollTimer: ReturnType<typeof setTimeout> | null = null;

function terminalPatch(partial: Partial<TerminalState>): void {
  store.patchUi((ui) => ({ terminal: { ...ui.terminal, ...partial } }));
}

/** Map a host terminal state payload (`{running,id,shell,cwd,output,seq,exit_code}`) onto UI state. */
function terminalFromHost(res: any, cur: TerminalState): Partial<TerminalState> {
  const patch: Partial<TerminalState> = { starting: false, error: '' };
  if (!res || typeof res !== 'object') return patch;
  const id = Number(res.id) || 0;
  if (id !== cur.id) {
    patch.id = id;
    patch.output = typeof res.output === 'string' ? res.output : '';
    patch.seq = Number(res.seq) || 0;
    patch.exitCode = res.exit_code === null || res.exit_code === undefined ? null : Number(res.exit_code);
  } else {
    if (typeof res.output === 'string') {
      patch.output = res.output;
      patch.seq = Number(res.seq) || 0;
    }
    patch.exitCode = res.exit_code === null || res.exit_code === undefined ? null : Number(res.exit_code);
  }
  if (typeof res.running === 'boolean') patch.running = res.running;
  if (typeof res.shell === 'string' && res.shell) patch.shell = res.shell;
  if (typeof res.cwd === 'string') patch.cwd = res.cwd;
  return patch;
}

function terminalApply(res: any): void {
  const now = store.getState().ui.terminal;
  const patch = terminalFromHost(res, now);
  let changed = false;
  for (const [k, v] of Object.entries(patch)) {
    if ((now as any)[k] !== v) {
      changed = true;
      break;
    }
  }
  if (changed) store.patchUi((ui) => ({ terminal: { ...ui.terminal, ...patch } }));
}

function scheduleTerminalPoll(): void {
  if (typeof setTimeout !== 'function') return;
  if (terminalPollTimer) clearTimeout(terminalPollTimer);
  terminalPollTimer = setTimeout(() => {
    terminalPollTimer = null;
    void terminalPoll();
  }, 120);
}

/** Poll the host terminal buffer (the panel polls every 250ms while open). */
export async function terminalPoll(): Promise<void> {
  const cur = store.getState().ui.terminal;
  if (!cur.open || terminalPolling || cur.starting) return;
  terminalPolling = true;
  try {
    const res = await host.terminal_state();
    terminalApply(res);
  } catch {
    /* best-effort: keep the last known state */
  } finally {
    terminalPolling = false;
  }
}

export async function terminalStart(shellOverride?: string): Promise<void> {
  const term = store.getState().ui.terminal;
  const shell = (shellOverride || term.shell || 'powershell').trim() || 'powershell';
  terminalPatch({ starting: true, error: '', shell });
  try {
    const ws = store.getState().app.workspace || undefined;
    const res = await host.terminal_start({ shell, cwd: ws });
    const cur = store.getState().ui.terminal;
    const patch = terminalFromHost(res, cur);
    store.patchUi((ui) => ({
      terminal: {
        ...ui.terminal,
        ...patch,
        shell: (res && typeof res.shell === 'string' && res.shell) || shell,
        output: typeof res.output === 'string' ? res.output : '',
        seq: Number(res.seq) || 0,
        exitCode: res.exit_code === null || res.exit_code === undefined ? null : Number(res.exit_code),
        starting: false,
        error: '',
      },
    }));
  } catch (e) {
    const msg = errMsg(e);
    terminalPatch({ starting: false, running: false, error: msg });
    addToast('error', t('Terminal failed to start: {error}', { error: msg }));
  }
}

/** True when the terminal is open as an editor tab (kind: 'terminal'). */
export function hasEditorTerminalTab(): boolean {
  return store.getState().ui.tabs.some((t) => t.kind === 'terminal');
}

/** Sync with the host and start the shell if needed (shared by dock + editor tab). */
async function terminalEnsureRunning(): Promise<void> {
  const cur = store.getState().ui.terminal;
  if (cur.running) {
    void terminalPoll();
    return;
  }
  // Sync with the host before auto-starting: a shell may already be running
  // (panel closed while the process stayed alive, or a reloaded webview).
  try {
    const res = await host.terminal_state();
    terminalApply(res);
    const now = store.getState().ui.terminal;
    if (!now.running && !now.starting) await terminalStart(now.shell);
  } catch {
    if (!store.getState().ui.terminal.running) await terminalStart(cur.shell);
  }
}

/** Open the terminal dock at the bottom of the right panel (opens the panel if collapsed). */
export async function terminalOpen(): Promise<void> {
  const ui = store.getState().ui;
  if (ui.tabs.some((t) => t.kind === 'terminal')) {
    // Already open as an editor tab: just focus it.
    store.patchUi({ activeTab: 'terminal', terminal: { ...ui.terminal, open: true } });
    await terminalEnsureRunning();
    return;
  }
  persistCollapsed('right', false);
  if (!ui.rightOpen) store.patchUi({ rightOpen: true });
  if (!ui.terminal.open) terminalPatch({ open: true });
  await terminalEnsureRunning();
}

/** Open the terminal as an editor tab (full editor area); same host shell, no restart. */
export async function terminalOpenInEditor(): Promise<void> {
  const ui = store.getState().ui;
  const exists = ui.tabs.some((t) => t.kind === 'terminal');
  const tabs = exists ? ui.tabs : [...ui.tabs, { id: 'terminal', kind: 'terminal' as const, title: 'Terminal' }];
  store.patchUi({ tabs, activeTab: 'terminal', terminal: { ...ui.terminal, open: true } });
  await terminalEnsureRunning();
}

/** Move the terminal from the editor tab back to the right-panel dock. */
export function terminalDockToSidebar(): void {
  const ui = store.getState().ui;
  const tabs = ui.tabs.filter((t) => t.kind !== 'terminal');
  persistCollapsed('right', false);
  store.patchUi({
    tabs,
    activeTab: ui.activeTab === 'terminal' ? 'agent' : ui.activeTab,
    rightOpen: true,
    terminal: { ...ui.terminal, open: true },
  });
  void terminalEnsureRunning();
}

/** Ctrl+` / status-bar toggle: editor tab = flip focus; dock = open/close. */
export function terminalToggle(): void {
  const ui = store.getState().ui;
  const hasTab = ui.tabs.some((t) => t.kind === 'terminal');
  if (hasTab) {
    if (ui.activeTab === 'terminal') {
      store.patchUi({ activeTab: 'agent' });
    } else {
      store.patchUi({ activeTab: 'terminal', terminal: { ...ui.terminal, open: true } });
      void terminalEnsureRunning();
    }
    return;
  }
  if (ui.terminal.open && ui.rightOpen) {
    terminalPatch({ open: false });
    return;
  }
  void terminalOpen();
}

export function terminalClose(): void {
  const ui = store.getState().ui;
  const tabs = ui.tabs.filter((t) => t.kind !== 'terminal');
  const activeTab = ui.activeTab === 'terminal' ? 'agent' : ui.activeTab;
  store.patchUi({ tabs, activeTab });
  terminalPatch({ open: false });
}

export async function terminalWriteLine(data: string): Promise<void> {
  let term = store.getState().ui.terminal;
  if (!term.running) {
    await terminalStart(term.shell);
    term = store.getState().ui.terminal;
    if (!term.running) return;
  }
  try {
    const res = await host.terminal_write({ data });
    terminalApply(res);
  } catch (e) {
    terminalPatch({ error: errMsg(e) });
  }
  scheduleTerminalPoll();
}

export function terminalSetInput(text: string): void {
  store.patchUi((ui) => ({ terminal: { ...ui.terminal, input: text, histIndex: null } }));
}

export function terminalHistory(step: number): void {
  const term = store.getState().ui.terminal;
  const h = term.history;
  if (!h.length) return;
  let idx: number | null;
  if (term.histIndex === null) {
    if (step > 0) return;
    idx = h.length - 1;
  } else {
    idx = term.histIndex + step;
  }
  if (idx < 0) idx = 0;
  if (idx >= h.length) {
    store.patchUi((ui) => ({ terminal: { ...ui.terminal, histIndex: null, input: '' } }));
    return;
  }
  store.patchUi((ui) => ({ terminal: { ...ui.terminal, histIndex: idx, input: h[idx] } }));
}

export async function terminalSubmit(): Promise<void> {
  const term = store.getState().ui.terminal;
  const line = term.input;
  if (!line.trim()) return;
  const history = term.history[term.history.length - 1] === line ? term.history : [...term.history, line].slice(-60);
  terminalPatch({ input: '', history, histIndex: null });
  await terminalWriteLine(`${line}\r\n`);
}

export async function terminalStop(): Promise<void> {
  try {
    const res = await host.terminal_stop();
    terminalApply(res);
  } catch (e) {
    terminalPatch({ error: errMsg(e) });
  }
}

export async function terminalClear(): Promise<void> {
  try {
    const res = await host.terminal_clear();
    terminalApply(res);
  } catch (e) {
    terminalPatch({ error: errMsg(e) });
  }
}

export async function terminalSetShell(shell: string): Promise<void> {
  const next = shell === 'cmd' ? 'cmd' : 'powershell';
  const term = store.getState().ui.terminal;
  if (next === term.shell) return;
  terminalPatch({ shell: next });
  if (term.running) await terminalStart(next);
}

// --- sessions panel -----------------------------------------------------------

export async function refreshSessions(): Promise<void> {
  const st = store.getState();
  if (!st.app.workspace) {
    store.patchUi({ sessions: [] });
    return;
  }
  try {
    const list = await host.sessionsList();
    const sessions = Array.isArray(list) ? list : [];
    store.setUi((ui) => {
      const branchDraft = { ...ui.branchDraft };
      for (const s of sessions) {
        const id = s && s.session;
        if (id && !branchDraft[id]) branchDraft[id] = { seq: s.last_seq ?? 1 };
      }
      return { ...ui, sessions, sessionsError: '', branchDraft };
    });
  } catch (e) {
    store.patchUi({ sessionsError: errMsg(e) });
  }
}

export async function branchSession(session: string, upto: number, mode: 'fork' | 'rewind'): Promise<void> {
  const seq = Math.max(1, Number(upto) || 1);
  try {
    const res = await host.sessionBranch(session, seq, mode);
    addToast('success', t('{action} {session} → {branch} ({count} events)', { action: mode === 'fork' ? t('Forked') : t('Rewound'), session, branch: res.session, count: res.events }));
    await refreshSessions();
  } catch (e) {
    addToast('error', t('{action} failed: {error}', { action: mode, error: errMsg(e) }));
  }
}

// --- trust / settings ---------------------------------------------------------

export async function refreshTrust(): Promise<void> {
  if (!store.getState().app.workspace) {
    store.patchUi({ trust: null });
    return;
  }
  try {
    const trust = await host.trustStatus();
    store.patchUi({ trust, trustError: '' });
  } catch (e) {
    store.patchUi({ trust: null, trustError: errMsg(e) });
  }
}

export async function setTrust(trusted: boolean): Promise<void> {
  try {
    const trust = await host.trustSet(trusted);
    store.patchUi({ trust, trustError: '' });
    addToast('success', trusted ? t('Workspace trusted — project config will load for new sessions') : t('Workspace trust revoked'));
  } catch (e) {
    addToast('error', t('Trust update failed: {error}', { error: errMsg(e) }));
  }
}

export async function refreshSettings(): Promise<void> {
  try {
    const hostInfo = await host.appInfo();
    store.patchUi({ hostInfo });
  } catch (e) {
    store.patchUi({ hostInfo: { name: 'Tessera', version: '?', host: 'unknown', platform: '?', tessera_bin_error: errMsg(e) } });
  }
  await refreshTrust();
  await refreshProfiles();
}

export async function refreshBalance(): Promise<void> {
  store.patchUi({ balance: { status: 'loading', report: null, error: null } });
  try {
    const report = await host.providerBalance();
    store.patchUi({ balance: { status: 'ready', report, error: null } });
  } catch (e) {
    store.patchUi({ balance: { status: 'error', report: null, error: errMsg(e) } });
  }
}

// --- orchestrator: Items / Tasks (Bunny-inspired) -----------------------------

function upsertItem(items: Item[], item: Item): Item[] {
  const idx = items.findIndex((x) => x.id === item.id);
  return idx >= 0 ? items.map((x, i) => (i === idx ? item : x)) : [item, ...items];
}

/** Pull items + tasks from the sidecar (or mock transport). Silent on older sidecars. */
export async function refreshOrch(): Promise<void> {
  try {
    const ir = await client.send({ type: 'item_list' }, { timeoutMs: 5000 });
    if (ir && ir.success && ir.data && Array.isArray(ir.data.items)) {
      store.dispatch({ type: 'orch/items', items: ir.data.items });
    }
    const tr = await client.send({ type: 'task_list' }, { timeoutMs: 5000 });
    if (tr && tr.success && tr.data && Array.isArray(tr.data.tasks)) {
      store.dispatch({ type: 'orch/tasks', tasks: tr.data.tasks });
    }
  } catch {
    /* orchestrator unavailable: leave the panels empty */
  }
}

export function openItemModal(item: Item | null): void {
  store.patchUi({ itemModal: { open: true, editing: item }, settingsOpen: false });
}

export function closeItemModal(): void {
  store.patchUi({ itemModal: { open: false, editing: null } });
}

export async function saveItem(input: { title: string; goal: string; brief: string; projects: string[] }, editingId?: string | null): Promise<boolean> {
  const title = input.title.trim();
  if (!title) {
    addToast('warn', t('Item title must not be empty'));
    return false;
  }
  const cmd: any = editingId
    ? { type: 'item_update', item_id: editingId, title, goal: input.goal, brief: input.brief, projects: input.projects }
    : { type: 'item_create', title, goal: input.goal, brief: input.brief, projects: input.projects };
  const r = await client.send(cmd, { timeoutMs: 8000 });
  if (r && r.success && r.data && r.data.item) {
    const item = r.data.item as Item;
    const cur = store.getState().app.orch.items;
    store.dispatch({ type: 'orch/items', items: upsertItem(cur, item) });
    store.setUi((ui) => ({
      ...ui,
      itemModal: { open: false, editing: null },
      taskItemId: editingId ? ui.taskItemId : item.id,
      itemExpanded: { ...ui.itemExpanded, [item.id]: true },
    }));
    addToast('success', t('{action} · {title}', { action: editingId ? t('Item updated') : t('Item created'), title: item.title }));
    return true;
  }
  addToast('error', t('Item save failed: {error}', { error: (r && r.error) || t('unknown error') }));
  return false;
}

export async function deleteItem(id: string): Promise<boolean> {
  const r = await client.send({ type: 'item_delete', item_id: id }, { timeoutMs: 8000 });
  if (r && r.success) {
    const ui = store.getState().ui;
    store.dispatch({
      type: 'orch/items',
      items: store.getState().app.orch.items.filter((i) => i.id !== id),
    });
    store.dispatch({
      type: 'orch/tasks',
      tasks: store.getState().app.orch.tasks.filter((t) => t.item_id !== id),
    });
    store.setUi((u) => ({
      ...u,
      itemModal: { open: false, editing: null },
      taskItemId: u.taskItemId === id ? null : u.taskItemId,
      taskDetailId: u.taskDetailId && !store.getState().app.orch.tasks.some((t) => t.id === u.taskDetailId) ? null : u.taskDetailId,
    }));
    void ui;
    addToast('success', t('Item deleted'));
    return true;
  }
  addToast('error', t('Item delete failed: {error}', { error: (r && r.error) || t('unknown error') }));
  return false;
}

export function setComposerMode(mode: ComposerMode): void {
  store.patchUi({ composerMode: mode });
}

export function selectTaskItem(id: string | null): void {
  store.patchUi({ taskItemId: id || null });
}

export function openTask(id: string): void {
  setRightOpen(true);
  store.patchUi({ taskDetailId: id, rightTab: 'items' });
}

export function closeTask(): void {
  store.patchUi({ taskDetailId: null });
}

export function toggleTaskPopover(): void {
  store.setUi((ui) => ({ ...ui, taskPopoverOpen: !ui.taskPopoverOpen }));
}

export function setItemSearch(text: string): void {
  store.patchUi({ itemSearch: String(text ?? '') });
}

export function toggleItemExpanded(id: string): void {
  store.setUi((ui) => {
    const cur = ui.itemExpanded[id] !== false; // missing = expanded
    return { ...ui, itemExpanded: { ...ui.itemExpanded, [id]: !cur } };
  });
}

/** Dispatch a new task into an Item (or Inbox when itemId is null/empty). */
export async function dispatchTask(text: string, itemId?: string | null): Promise<boolean> {
  const prompt = text.trim();
  if (!prompt) return false;
  const st = store.getState();
  if (!st.app.workspace) {
    addToast('warn', t('Open a workspace folder first'));
    return false;
  }
  // In the Tauri host the dispatcher lives inside the sidecar; start it first.
  if (st.app.connection !== 'connected' && !isMock) {
    await startSession();
    if (store.getState().app.connection !== 'connected') return false;
  }
  const cmd: any = { type: 'task_dispatch', prompt };
  if (itemId) cmd.item_id = itemId;
  const r = await client.send(cmd, { timeoutMs: 15000 });
  if (r && r.success && r.data && r.data.task) {
    store.dispatch({ type: 'orch/task', task: r.data.task });
    if (r.data.item) {
      store.dispatch({ type: 'orch/items', items: upsertItem(store.getState().app.orch.items, r.data.item) });
    }
    addToast('success', t('Task dispatched · {title}', { title: r.data.task.title }));
    return true;
  }
  addToast('error', t('Dispatch failed: {error}', { error: (r && r.error) || t('unknown error') }));
  return false;
}

export async function cancelTask(id: string): Promise<void> {
  const r = await client.send({ type: 'task_cancel', task_id: id }, { timeoutMs: 8000 });
  if (r && r.success && r.data && r.data.task) {
    store.dispatch({ type: 'orch/task', task: r.data.task });
  } else {
    addToast('error', t('Cancel failed: {error}', { error: (r && r.error) || t('unknown error') }));
  }
}

export async function pauseTask(id: string): Promise<void> {
  const r = await client.send({ type: 'task_pause', task_id: id }, { timeoutMs: 8000 });
  if (r && r.success && r.data && r.data.task) {
    store.dispatch({ type: 'orch/task', task: r.data.task });
    addToast('info', t('Task paused · {title}', { title: r.data.task.title }));
  } else {
    addToast('error', t('Pause failed: {error}', { error: (r && r.error) || t('unknown error') }));
  }
}

export async function steerTask(id: string, text: string): Promise<boolean> {
  const trimmed = text.trim();
  if (!trimmed) return false;
  const r = await client.send({ type: 'task_steer', task_id: id, text: t }, { timeoutMs: 10000 });
  if (r && r.success && r.data && r.data.task) {
    store.dispatch({ type: 'orch/task', task: r.data.task });
    addToast('success', t('Follow-up sent to task'));
    return true;
  }
  addToast('error', t('Steer failed: {error}', { error: (r && r.error) || t('unknown error') }));
  return false;
}

// --- boot ---------------------------------------------------------------------

let booted = false;
export async function init(): Promise<void> {
  if (booted) return;
  booted = true;
  store.patchUi({ recentWorkspaces: loadRecentWorkspaces() });
  try {
    const hostInfo = await host.appInfo();
    store.patchUi({ hostInfo });
    void refreshBalance();
  } catch (e) {
    store.patchUi({ hostInfo: { name: 'Tessera', version: '?', host: 'unknown', platform: '?', tessera_bin_error: errMsg(e) } });
  }
  void refreshProfiles();
  try {
    let root = await host.getRoot();
    if (!root && isMock) {
      const r = await host.setRoot('/demo/tessera-workspace');
      root = (r && r.root) || '/demo/tessera-workspace';
    }
    if (root) {
      store.dispatch({ type: 'workspace/set', root });
      rememberWorkspace(root);
      await loadTree('');
      void refreshTrust();
      void refreshSessions();
    }
    // Browser mock: the simulated sidecar is available before any chat session
    // starts, so populated Items/Tasks show up immediately.
    if (isMock) void refreshOrch();
  } catch (e) {
    addToast('error', t('Workspace init failed: {error}', { error: errMsg(e) }));
  }
}

export const controller = {
  setPanel,
  setSidebarOpen,
  toggleSidebar,
  setRightOpen,
  openSearchPanel,
  openQuickOpen,
  setSearchIndexed,
  refreshSearchIndex,
  searchContent,
  searchFiles,
  searchSymbols,
  getGitDiff,
  sessionsSearch,
  openChanges,
  openTaskWorktreeDiff,
  closeChangesBanner,
  cleanupWorktree,
  sendReviewNotes,
  resumeSessionHit,
  searchSkills,
  setSkillsFilter,
  installSkill,
  removeSkill,
  searchPlugins,
  setPluginsFilter,
  installPlugin,
  removePlugin,
  setPluginEnabled,
  openItemsPanel,
  setRightTab,
  toggleRight,
  setActivityTab,
  openSettings,
  closeSettings,
  setSettingsPage,
  setWindowTheme,
  refreshProfiles,
  saveProvider,
  deleteProvider,
  fetchProviderModels,
  newChat,
  getComposerDraft,
  subscribeComposerDraft,
  setComposerDraft,
  fillComposer,
  setActiveTab,
  setOption,
  setProvider,
  setBottomTab,
  toggleBottom,
  toggleProblems,
  setBranchSeq,
  copyText,
  stopSession,
  startSession,
  applyModelToSession,
  sendPrompt,
  cancelTurn,
  respondApproval,
  openWorkspace,
  toggleDir,
  refreshExplorer,
  openFile,
  openProblem,
  clearPendingJump,
  editorChange,
  closeTab,
  saveActiveFile,
  // debug panel
  debugPrefillProgram,
  debugSetForm,
  debugAddBreakpoint,
  debugAddBreakpointAtCursor,
  debugToggleBreakpointAtLine,
  debugSetBreakpointCondition,
  debugRemoveBreakpoint,
  debugClearBreakpoints,
  debugSetEvalInput,
  debugLaunch,
  debugContinue,
  debugNext,
  debugStepIn,
  debugStepOut,
  debugPause,
  debugStop,
  debugSelectSession,
  debugEvaluate,
  debugSelectFrame,
  debugRefreshState,
  // terminal panel
  terminalToggle,
  terminalClose,
  terminalStart,
  terminalOpen,
  terminalOpenInEditor,
  terminalDockToSidebar,
  terminalPoll,
  usePrompt,
  compactContext,
  terminalWriteLine,
  terminalSubmit,
  terminalStop,
  terminalClear,
  terminalSetShell,
  terminalSetInput,
  terminalHistory,
  refreshSessions,
  branchSession,
  refreshTrust,
  setTrust,
  refreshSettings,
  refreshBalance,
  refreshOrch,
  openItemModal,
  closeItemModal,
  saveItem,
  deleteItem,
  setComposerMode,
  selectTaskItem,
  openTask,
  closeTask,
  toggleTaskPopover,
  setItemSearch,
  toggleItemExpanded,
  dispatchTask,
  cancelTask,
  pauseTask,
  steerTask,
  init,
  addToast,
  getDraft,
};
