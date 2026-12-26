// Tauri host + RPC transport adapters (used when running inside the Tauri webview).

function definedArgs(args) {
  const out = {};
  for (const [k, v] of Object.entries(args || {})) {
    if (v !== undefined) out[k] = v;
  }
  return out;
}

export function createTauriHost(tauri) {
  const invoke = (cmd, args) => tauri.core.invoke(cmd, args);
  const call = (cmd, args) => invoke(cmd, definedArgs(args));
  return {
    kind: 'tauri',
    appInfo: () => invoke('app_info'),
    setRoot: (path) => invoke('ws_set_root', { path }),
    getRoot: () => invoke('ws_get_root'),
    list: (path) => invoke('fs_list', { path: path ?? null }),
    read: (path) => invoke('fs_read', { path }),
    write: (path, content) => invoke('fs_write', { path, content }),
    officePreview: (path) => invoke('office_preview', { path }),
    sessionsList: () => invoke('sessions_list'),
    sessionBranch: (session, upto, mode) => invoke('session_branch', { session, upto, mode }),
    trustStatus: () => invoke('trust_status'),
    trustSet: (trusted) => invoke('trust_set', { trusted }),
    providerBalance: () => invoke('provider_balance'),
    // Provider profiles (Settings → 模型与 API): saved OpenAI-compatible / Anthropic endpoints.
    // The host returns public views only (has_key / key_hint); the raw key never crosses IPC.
    providersList: () => invoke('providers_list'),
    providersSave: (profile) => invoke('providers_save', { profile }),
    providersDelete: (id) => invoke('providers_delete', { id }),
    providersFetchModels: (args) => invoke('providers_fetch_models', { args }),
    // Native window title bar tint (Windows DWM) for the active theme.
    setWindowTheme: (theme) => invoke('set_window_theme', { theme }),
    // Fast search + Skills/Plugins catalog (Rust host commands; see host-browser.js for mock equivalents).
    search_files: (args) => call('search_files', args),
    search_content: (args) => call('search_content', args),
    skills_list: () => invoke('skills_list', {}),
    skills_search: (args) => call('skills_search', args),
    skills_install: (args) => call('skills_install', args),
    skills_remove: (args) => call('skills_remove', args),
    plugins_list: () => invoke('plugins_list', {}),
    plugins_search: (args) => call('plugins_search', args),
    plugins_install: (args) => call('plugins_install', args),
    plugins_remove: (args) => call('plugins_remove', args),
    plugins_set_enabled: (args) => call('plugins_set_enabled', args),
    // Orca-inspired additions: workspace symbols, parsed git diff, session history search.
    search_symbols: (args) => call('search_symbols', args),
    git_diff: (args) => call('git_diff', args),
    sessions_search: (args) => call('sessions_search', args),
    // Debug panel (DAP): Rust host commands backed by tessera-dap.
    debug_launch: (args) => call('debug_launch', args),
    debug_action: (args) => call('debug_action', args),
    debug_state: () => invoke('debug_state', {}),
    debug_set_breakpoints: (args) => call('debug_set_breakpoints', args),
    // Terminal panel: persistent shell process hosted by the Rust host.
    terminal_start: (args) => call('terminal_start', args),
    terminal_write: (args) => call('terminal_write', args),
    terminal_state: () => invoke('terminal_state', {}),
    terminal_stop: () => invoke('terminal_stop', {}),
    terminal_clear: () => invoke('terminal_clear', {}),
  };
}

export function createTauriTransport(tauri) {
  const invoke = (cmd, args) => tauri.core.invoke(cmd, args);
  const listen = (event, cb) => tauri.event.listen(event, (e) => cb(e.payload));
  let lineCb = null;
  let logCb = null;
  let exitCb = null;
  let wired = false;

  async function wire() {
    if (wired) return;
    wired = true;
    await listen('rpc-record', (payload) => {
      if (lineCb) lineCb(JSON.stringify(payload));
    });
    await listen('rpc-log', (payload) => {
      if (logCb && payload) logCb(payload);
    });
    await listen('rpc-exit', (payload) => {
      if (exitCb) exitCb(payload || {});
    });
  }

  return {
    onLine(cb) {
      lineCb = cb;
    },
    onLog(cb) {
      logCb = cb;
    },
    onExit(cb) {
      exitCb = cb;
    },
    async start(opts) {
      await wire();
      return invoke('rpc_start', { opts });
    },
    async sendLine(line) {
      return invoke('rpc_send', { line });
    },
    async stop() {
      return invoke('rpc_stop');
    },
  };
}
