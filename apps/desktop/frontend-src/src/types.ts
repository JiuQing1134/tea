// Shared TypeScript types for the React desktop UI.
// The pure logic modules (store/rpc-client/format/mock-transport/host-*) stay
// in dist/js/*.js and are imported through `logic.ts`; these types describe the
// data shapes that flow through them.

export interface StreamPart {
  text?: string;
  reasoning?: string;
}

export interface TimelineItem {
  id: string;
  kind: 'user' | 'assistant' | 'tool' | 'notice';
  [key: string]: any;
}

export interface ApprovalRequest {
  id: string;
  call_id: string;
  tool: string;
  action: string;
  resource: string;
  reason: string;
  preview: string;
  rememberable: boolean;
  /** Originating orchestrator task id when the approval belongs to a dispatched task. */
  task_id?: string | null;
}

export type TaskStatus = 'queued' | 'running' | 'waiting_approval' | 'paused' | 'done' | 'failed' | 'cancelled';

export interface Item {
  id: string;
  title: string;
  goal: string;
  brief: string;
  projects: string[];
  created_at: number;
  updated_at: number;
}

export interface TaskReport {
  summary: string;
  files: string[];
  verification: string[];
  risks: string[];
}

export interface TaskWorktree {
  path: string;
  branch: string;
  base_ref?: string | null;
}

export interface Task {
  id: string;
  item_id: string;
  title: string;
  prompt: string;
  status: TaskStatus | string;
  session_id: string;
  /** Whether the task runs in its own git worktree (Orca-style isolation). */
  isolate?: boolean;
  worktree?: TaskWorktree | null;
  created_at: number;
  updated_at: number;
  started_at?: number | null;
  finished_at?: number | null;
  model: string;
  steps: number;
  tool_calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  duration_ms?: number | null;
  summary?: string | null;
  error?: string | null;
  report?: TaskReport | null;
}

export interface OrchState {
  items: Item[];
  tasks: Task[];
  /** Live task_delta buffers per task id (cleared on terminal status). */
  streams: Record<string, string>;
}

export interface Plan {
  goal: string;
  done_criteria: string[];
  steps: string[];
}

export interface VerifyState {
  status?: string;
  passed?: boolean;
  kind?: string;
  summary?: string;
  exit_code?: number | null;
  call_id?: string | null;
  hint?: string;
  attempt?: number;
  verifier?: { pass: boolean; failures: string[]; evidence?: string[] };
}

export interface Outcome {
  outcome: string;
  text?: string;
  verified?: string | null;
  verifier?: string | null;
  message?: string | null;
  seq?: number;
}

export interface Usage {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  requests: number;
}

export interface Problem {
  file: string;
  line: number;
  character: number;
  severity: string;
  message: string;
  code: string | null;
  source: string | null;
  seq: number;
  idx: number;
}

export interface ProblemInfo {
  source: string;
  round: number | null;
  errors: number;
  warnings: number;
  total: number;
  note: string | null;
  files: string[];
  seq: number;
}

export interface LogEntry {
  stream: string;
  line: string;
  at: number;
}

export interface Toast {
  id: string;
  level: string;
  text: string;
}

export interface AppState {
  connection: 'disconnected' | 'starting' | 'connected' | 'exited' | string;
  session: any;
  sessionId: string | null;
  workspace: string;
  providerName: string;
  modelName: string;
  policyMode: string;
  busy: boolean;
  step: number;
  items: TimelineItem[];
  events: any[];
  lastSeq: number;
  stream: Record<string, StreamPart>;
  pendingApprovals: ApprovalRequest[];
  approvalHistory: any[];
  plan: Plan | null;
  verify: VerifyState | null;
  usage: Usage;
  context: ContextUsage | null;
  subagents: SubagentInfo[];
  outcome: Outcome | null;
  toolNames: Record<string, string>;
  problems: Problem[];
  problemInfo: ProblemInfo | null;
  problemUnavailable: string | null;
  log: LogEntry[];
  errors: any[];
  toasts: Toast[];
  orch: OrchState;
}

export interface Tab {
  id: string;
  kind: 'agent' | 'file' | 'terminal';
  title: string;
  path?: string;
}

/** One `subagent` tool invocation (from subagent/started + subagent/ended events). */
export interface SubagentInfo {
  call_id: string;
  task: string;
  model?: string;
  max_steps?: number | null;
  read_only?: boolean;
  timeout_ms?: number | null;
  depth?: number;
  /** running | finished | max_steps | cancelled | error | timeout */
  status: string;
  steps?: number;
  duration_ms?: number;
  events_file?: string;
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  cache_creation_tokens?: number;
  requests?: number;
  started_seq?: number;
  ended_seq?: number;
  started_at?: string | null;
  ended_at?: string | null;
  /** Child events pushed from the parent log (`subagent/event`), newest last (capped at 200). */
  events?: Array<{ seq?: number; kind: string; summary: string }>;
}

/** Latest `context/usage` event: exact provider-reported prompt total + raw category estimates. */
export interface ContextUsage {
  context_window?: number | null;
  reported_input_tokens: number;
  reported_output_tokens?: number;
  cache_read_tokens?: number;
  cache_creation_tokens?: number;
  estimated?: {
    system?: number;
    rules?: number;
    memory?: number;
    skills?: number;
    volatile?: number;
    tools_builtin?: number;
    tools_mcp?: number;
    messages?: number;
    total?: number;
  };
  reserve_tokens?: number | null;
  safety_tokens?: number | null;
  seq?: number;
  ts?: string | null;
}

export interface FileState {
  status: 'loading' | 'ready' | 'error';
  content?: string;
  original?: string;
  dirty?: boolean;
  truncated?: boolean;
  size?: number;
  office?: any;
  error?: string;
  nonce: number;
}

export interface TreeEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size?: number;
}

export interface StartOptions {
  provider: string;
  model: string;
  policy_mode: string;
  plan_first: boolean;
  verify_gate: boolean;
  base_url: string;
  context_window: string;
  resume: string | null;
}

export interface BalanceState {
  status: 'idle' | 'loading' | 'ready' | 'error';
  report: any | null;
  error: string | null;
}

export interface PendingJump {
  path: string;
  line: number;
  col: number;
  id: number;
}

export type SidebarPanel = 'chats' | 'search' | 'files' | 'changes' | 'debug' | 'skills' | 'plugins' | 'prompts';

// --- Debug panel (DAP) ---------------------------------------------------------

export interface DebugBreakpoint {
  path: string;
  line: number;
  /** Optional conditional-breakpoint expression (DAP `condition`); empty/absent = unconditional. */
  condition?: string;
  /** Set by the adapter after launch: true = bound, false = rejected, undefined = not launched yet. */
  verified?: boolean;
}

/** Summary of one host debug session (multi-session Debug panel). */
export interface DebugSessionInfo {
  session_id: string;
  program: string;
  adapter: string;
  state: string;
  running: boolean;
}

export interface DebugFrame {
  id: number;
  name: string;
  path: string;
  line: number;
  column: number;
}

export interface DebugLocal {
  name: string;
  value: string;
  type?: string;
}

export interface DebugStopped {
  reason: string;
  thread_id?: number;
  description?: string | null;
  text?: string | null;
  frame?: DebugFrame;
  frames: DebugFrame[];
  locals: DebugLocal[];
}

export interface DebugExited {
  detail?: string;
  code?: number | null;
}

export interface DebugThread {
  id: number;
  name: string;
}

export interface DebugEvalResult {
  expression: string;
  result?: string;
  error?: string;
}

export type DebugStatus = 'idle' | 'running' | 'stopped' | 'exited' | 'terminated';

export interface DebugForm {
  program: string;
  args: string;
  adapter: string;
  stop_on_entry: boolean;
}

export interface DebugLogEntry {
  id: number;
  kind: 'info' | 'stop' | 'step' | 'eval' | 'ok' | 'warn' | 'error' | 'exit';
  text: string;
  at: number;
}

export interface DebugState {
  /** A debug session exists on the host (stopped, running, or exited-but-not-cleared). */
  session: boolean;
  /** The program is live (true while running or stopped; false once exited/idle). */
  running: boolean;
  status: DebugStatus;
  adapter: string;
  program: string;
  breakpoints: DebugBreakpoint[];
  stopped: DebugStopped | null;
  exited: DebugExited | null;
  frames: DebugFrame[];
  locals: DebugLocal[];
  threads: DebugThread[];
  selectedFrameId: number | null;
  busy: boolean;
  error: string;
  form: DebugForm;
  /** Evaluate / watch history, newest first. */
  watches: DebugEvalResult[];
  evalInput: string;
  log: DebugLogEntry[];
  /** Last program launched (prefills the form for a fresh workspace). */
  lastProgram: string;
  /** All host debug sessions (most recent last); empty when none. */
  sessions: DebugSessionInfo[];
  /** Host id of the session the other fields describe (null when none). */
  activeSessionId: string | null;
}

export interface DebugLaunchArgs {
  program: string;
  args?: string[];
  cwd?: string;
  adapter?: string;
  breakpoints?: { path: string; line: number; condition?: string }[];
  stop_on_entry?: boolean;
}

export interface DebugActionArgs {
  action: string;
  expression?: string;
  frame_id?: number;
  thread_id?: number;
  timeout_ms?: number;
  session_id?: string;
}

// --- Terminal panel -------------------------------------------------------------

/** UI state of the docked terminal panel (persistent host shell, piped stdio). */
export interface TerminalState {
  open: boolean;
  running: boolean;
  /** Host terminal instance id (increments on each start; 0 = never started). */
  id: number;
  shell: 'powershell' | 'cmd' | string;
  cwd: string;
  output: string;
  seq: number;
  exitCode: number | null;
  starting: boolean;
  error: string;
  input: string;
  history: string[];
  histIndex: number | null;
}

export interface SkillResult {
  name: string;
  description: string;
  source: 'builtin' | 'installed' | 'project' | string;
  installed: boolean;
  origin?: string;
  content?: string;
  path?: string;
}

export interface SkillInstalledInfo {
  name: string;
  description: string;
  path?: string;
  source?: string;
  origin?: string;
}

export interface PluginResult {
  name: string;
  version: string;
  description: string;
  author?: string;
  source: 'builtin' | 'installed' | string;
  installed: boolean;
  enabled?: boolean;
  skills?: number;
  hooks?: number;
  mcp?: number;
  content?: string;
  path?: string;
}

export interface CatalogState<T> {
  status: 'idle' | 'loading' | 'ready' | 'error';
  results: T[];
  query: string;
  filter: 'all' | 'installed';
  error: string;
}
export type ActivityTab = 'problems' | 'events' | 'output';
export type ComposerMode = 'chat' | 'task';

export interface ItemModalState {
  open: boolean;
  editing: Item | null;
}

/** Settings hub pages (hub → one page at a time; see Settings.tsx). */
export type SettingsPage = 'home' | 'appearance' | 'providers' | 'session-defaults' | 'trust' | 'about';

/** Saved provider profile as exposed to the UI (public view; the raw API key never crosses IPC). */
export interface ProviderProfile {
  id: string;
  name: string;
  note: string;
  website: string;
  /** Wire format: 'anthropic' (Messages API) or 'openai' (OpenAI-compatible /chat/completions). */
  kind: 'anthropic' | 'openai' | string;
  base_url: string;
  /** Anthropic-style auth header: 'x-api-key' (default) or 'bearer'. OpenAI-compatible always uses Bearer. */
  auth: string;
  model: string;
  has_key: boolean;
  key_hint: string;
}

/** Draft of a provider profile sent to the host when saving (api_key may be empty to keep the saved key). */
export interface ProviderDraft {
  id?: string;
  name: string;
  note?: string;
  website?: string;
  kind: string;
  base_url: string;
  api_key?: string;
  auth?: string;
  model?: string;
}

export interface UIState {
  panel: SidebarPanel;
  /** Left contextual sidebar visible (persisted in the collapse map as `sidebar`). */
  sidebarOpen: boolean;
  rightOpen: boolean;
  rightTab: 'items' | 'activity';
  activityTab: ActivityTab;
  settingsOpen: boolean;
  /** Active Settings hub page (reset to 'home' whenever Settings opens). */
  settingsPage: SettingsPage;
  /** Saved provider profiles (public views loaded from the host; never include raw keys). */
  profiles: ProviderProfile[];
  /** Profile id used by the running session (for the model button label / diffing); null for built-ins. */
  activeProfileId: string | null;
  taskPopoverOpen: boolean;
  composerMode: ComposerMode;
  /** Selected item for Task-mode dispatch; null = default Inbox (backend auto-files). */
  taskItemId: string | null;
  /** Task shown in the right-panel detail view; null = list view. */
  taskDetailId: string | null;
  itemModal: ItemModalState;
  itemSearch: string;
  /** Per-item expansion in the Items list; missing = expanded. */
  itemExpanded: Record<string, boolean>;
  skills: CatalogState<SkillResult>;
  plugins: CatalogState<PluginResult>;
  /** Quick Open palette visibility (Ctrl+P); query/results are local to the palette. */
  quickOpenOpen: boolean;
  /** Quick Open mode: files (Ctrl+P) or symbols (Ctrl+Shift+O / @ prefix). */
  quickOpenMode: 'files' | 'symbols';
  /** When set, the Changes view shows the diff for a task worktree instead of the workspace. */
  changesBanner: { root: string; branch: string; taskId: string } | null;
  /** Bumped to ask the Changes view to reload even if scope/banner did not change. */
  changesNonce: number;
  /** Bumped when Ctrl+Shift+F asks the Search view to focus its input. */
  searchFocusNonce: number;
  /** Number of workspace files in the search index (null = unknown/indexing). */
  searchIndexed: number | null;
  tabs: Tab[];
  activeTab: string;
  files: Record<string, FileState>;
  /** rel path -> entries, or null while loading. `''` is the workspace root. */
  treeChildren: Record<string, TreeEntry[] | null>;
  treeExpanded: string[];
  options: StartOptions;
  connecting: boolean;
  startError: string;
  approvalBusy: boolean;
  branchDraft: Record<string, { seq: number }>;
  sessions: any[];
  sessionsError: string;
  trust: any | null;
  trustError: string;
  balance: BalanceState;
  hostInfo: any | null;
  mock: boolean;
  pendingJump: PendingJump | null;
  /** Debug panel state (DAP session, breakpoints, call stack, variables, eval). */
  debug: DebugState;
  /** Terminal panel state (dock in the right panel or an editor tab). */
  terminal: TerminalState;
  /** Recently opened workspace paths (most recent first, persisted). */
  recentWorkspaces: string[];
  /** Bumped when the user sends a prompt or starts a session → chat scrolls to bottom. */
  scrollNonce: number;
}

export interface RootState {
  app: AppState;
  ui: UIState;
}

export type Action = any;

export interface HostBridge {
  kind: string;
  appInfo(): Promise<any>;
  setRoot(path: string): Promise<{ root: string }>;
  getRoot(): Promise<string | null>;
  list(path: string | null): Promise<TreeEntry[]>;
  read(path: string): Promise<{ content: string; size?: number; truncated?: boolean }>;
  write(path: string, content: string): Promise<any>;
  officePreview(path: string): Promise<any>;
  sessionsList(): Promise<any[]>;
  sessionBranch(session: string, upto: number, mode: string): Promise<any>;
  trustStatus(): Promise<any>;
  trustSet(trusted: boolean): Promise<any>;
  providerBalance(): Promise<any>;
  /** Provider profiles (Settings → 模型与 API): list/save/delete + model-list lookup. */
  providersList(): Promise<{ profiles: ProviderProfile[]; path?: string }>;
  providersSave(profile: ProviderDraft): Promise<{ profiles: ProviderProfile[]; saved_id: string }>;
  providersDelete(id: string): Promise<{ profiles: ProviderProfile[] }>;
  providersFetchModels(args: { id?: string; kind: string; base_url: string; auth?: string; api_key?: string }): Promise<{ models: Array<{ id: string; display_name?: string }> }>;
  /** Tint the native window title bar for the active UI theme (no-op in the browser mock). */
  setWindowTheme(theme: string): Promise<any>;
  // Fast search + Skills/Plugins catalogs (workspace-scoped host APIs).
  search_files(args: { query: string; limit?: number }): Promise<any>;
  search_content(args: { query: string; case_sensitive?: boolean; regex?: boolean; max_results?: number }): Promise<any>;
  skills_list(): Promise<any>;
  skills_search(args: { query: string }): Promise<any>;
  skills_install(args: { name?: string; path?: string; url?: string }): Promise<any>;
  skills_remove(args: { name: string }): Promise<any>;
  plugins_list(): Promise<any>;
  plugins_search(args: { query: string }): Promise<any>;
  plugins_install(args: { name?: string; path?: string; url?: string }): Promise<any>;
  plugins_remove(args: { name: string }): Promise<any>;
  plugins_set_enabled(args: { name: string; enabled: boolean }): Promise<any>;
  // Orca-inspired additions (workspace symbols, git diff, session history search).
  search_symbols(args: { query: string; limit?: number }): Promise<any>;
  git_diff(args: { scope?: 'working' | 'staged' | 'branch'; root?: string }): Promise<any>;
  sessions_search(args: { query: string; limit?: number }): Promise<any>;
  // Debug panel (DAP): host commands wrapping tessera-dap (mock in host-browser.js).
  debug_launch(args: DebugLaunchArgs): Promise<any>;
  debug_action(args: DebugActionArgs): Promise<any>;
  debug_state(): Promise<any>;
  /** Push the current breakpoint list (with conditions) to the active session. */
  debug_set_breakpoints(args: { breakpoints: { path: string; line: number; condition?: string }[]; session_id?: string }): Promise<any>;
  // Terminal panel: persistent shell process hosted by the Tauri host (mock in host-browser.js).
  terminal_start(args: { shell?: string; cwd?: string }): Promise<any>;
  terminal_write(args: { data: string }): Promise<any>;
  terminal_state(): Promise<any>;
  terminal_stop(): Promise<any>;
  terminal_clear(): Promise<any>;
}

export interface DiffLine {
  kind: 'add' | 'del' | 'ctx' | string;
  old_line?: number | null;
  new_line?: number | null;
  text: string;
}

export interface DiffHunk {
  header: string;
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  lines: DiffLine[];
}

export interface DiffFile {
  path: string;
  old_path?: string | null;
  status: 'modified' | 'added' | 'deleted' | 'renamed' | string;
  additions: number;
  deletions: number;
  hunks: DiffHunk[];
}

export interface GitDiff {
  scope: string;
  files: DiffFile[];
  truncated?: boolean;
}

export interface SymbolHit {
  name: string;
  kind: string;
  path: string;
  line: number;
  col: number;
}

export interface ReviewNote {
  id: string;
  path: string;
  side: 'new' | 'old';
  line: number;
  quote: string;
  body: string;
}

export interface SessionHit {
  session_id: string;
  seq: number;
  kind: 'user' | 'assistant' | 'tool' | 'other' | string;
  snippet: string;
}

export interface RpcClientLike {
  start(opts: any): Promise<any>;
  stop(): Promise<any>;
  shutdown(): Promise<any>;
  send(command: any, opts?: { timeoutMs?: number }): Promise<any>;
  getState(): Promise<any>;
  getEvents(afterSeq?: number, limit?: number): Promise<any>;
  prompt(text: string): Promise<any>;
  cancel(): Promise<any>;
  approvalResponse(requestId: string, decision: string, feedback?: string): Promise<any>;
  itemList?(): Promise<any>;
  itemCreate?(item: any): Promise<any>;
  itemUpdate?(id: string, patch: any): Promise<any>;
  itemDelete?(id: string): Promise<any>;
  taskList?(itemId?: string): Promise<any>;
  taskGet?(id: string): Promise<any>;
  taskDispatch?(payload: any): Promise<any>;
  taskCancel?(id: string): Promise<any>;
  taskPause?(id: string): Promise<any>;
  taskSteer?(id: string, text: string): Promise<any>;
  taskCleanup?(id: string, opts?: { force?: boolean; delete_branch?: boolean }): Promise<any>;
  taskDiff?(id: string): Promise<any>;
}
