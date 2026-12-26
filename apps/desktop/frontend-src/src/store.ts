// Minimal external store + selector-based React subscriptions.
//
// One root state object `{ app, ui }`:
//   app — folded by the tested pure reducer (dist/js/store.js)
//   ui  — local UI state (tabs, tree, options, panels…) updated immutably
// Subscribers are notified synchronously on every change; each component reads
// only its selected slice via `useStore`, so a streaming text_delta re-renders
// the chat stream bubble but NOT the Explorer, Settings, Problems, Status bar
// or the already-rendered timeline items (memoized).

import { useCallback, useRef, useSyncExternalStore } from 'react';
import { initialState, reduce } from './logic';
import type { Action, RootState, UIState } from './types';
import { readInitialChrome } from './collapse';

export const DEFAULT_OPTIONS = {
  provider: 'mock',
  model: '',
  policy_mode: 'workspace-write',
  plan_first: true,
  verify_gate: true,
  base_url: '',
  context_window: '',
  resume: null,
};

function makeInitialDebug(): UIState['debug'] {
  return {
    session: false,
    running: false,
    status: 'idle',
    adapter: '',
    program: '',
    breakpoints: [],
    stopped: null,
    exited: null,
    frames: [],
    locals: [],
    threads: [],
    selectedFrameId: null,
    busy: false,
    error: '',
    form: { program: '', args: '', adapter: '', stop_on_entry: false },
    watches: [],
    evalInput: '',
    log: [],
    lastProgram: '',
    sessions: [],
    activeSessionId: null,
  };
}

function makeInitialTerminal(): UIState['terminal'] {
  return {
    open: false,
    running: false,
    id: 0,
    shell: 'powershell',
    cwd: '',
    output: '',
    seq: 0,
    exitCode: null,
    starting: false,
    error: '',
    input: '',
    history: [],
    histIndex: null,
  };
}

function makeInitialUi(mock: boolean): UIState {
  const chrome = readInitialChrome();
  return {
    panel: 'chats',
    sidebarOpen: chrome.sidebarOpen,
    rightOpen: chrome.rightOpen,
    rightTab: 'items',
    activityTab: 'problems',
    settingsOpen: false,
    settingsPage: 'home',
    profiles: [],
    activeProfileId: null,
    taskPopoverOpen: false,
    composerMode: 'chat',
    taskItemId: null,
    taskDetailId: null,
    itemModal: { open: false, editing: null },
    itemSearch: '',
    itemExpanded: {},
    skills: { status: 'idle', results: [], query: '', filter: 'all', error: '' },
    plugins: { status: 'idle', results: [], query: '', filter: 'all', error: '' },
    quickOpenOpen: false,
    quickOpenMode: 'files',
    changesBanner: null,
    changesNonce: 0,
    searchFocusNonce: 0,
    searchIndexed: null,
    tabs: [{ id: 'agent', kind: 'agent', title: 'Chat' }],
    activeTab: 'agent',
    files: {},
    treeChildren: {},
    treeExpanded: [],
    options: { ...DEFAULT_OPTIONS },
    connecting: false,
    startError: '',
    approvalBusy: false,
    branchDraft: {},
    sessions: [],
    sessionsError: '',
    trust: null,
    trustError: '',
    balance: { status: 'idle', report: null, error: null },
    hostInfo: null,
    mock,
    pendingJump: null,
    debug: makeInitialDebug(),
    terminal: makeInitialTerminal(),
    recentWorkspaces: [],
    scrollNonce: 0,
  };
}

class AppStore {
  private state: RootState;
  private listeners = new Set<() => void>();

  constructor(mock: boolean) {
    this.state = { app: initialState(), ui: makeInitialUi(mock) };
  }

  getState = (): RootState => this.state;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private emit() {
    for (const l of this.listeners) l();
  }

  /** Feed an action to the pure app reducer. No-op (no emit) if the state is unchanged. */
  dispatch = (action: Action): void => {
    const prev = this.state.app;
    const next = reduce(prev, action);
    if (next === prev) return;
    this.state = { ...this.state, app: next };
    this.emit();
  };

  /** Replace the UI slice immutably (updater must return the same object to skip emit). */
  setUi = (updater: (ui: UIState) => UIState): void => {
    const prev = this.state.ui;
    const next = updater(prev);
    if (next === prev) return;
    this.state = { ...this.state, ui: next };
    this.emit();
  };

  /** Shallow-merge a patch (or partial-returning function) into the UI slice. */
  patchUi = (patch: Partial<UIState> | ((ui: UIState) => Partial<UIState>)): void => {
    this.setUi((ui) => {
      const p = typeof patch === 'function' ? patch(ui) : patch;
      let changed = false;
      for (const k of Object.keys(p) as (keyof UIState)[]) {
        if (!Object.is(ui[k], p[k])) {
          changed = true;
          break;
        }
      }
      return changed ? { ...ui, ...p } : ui;
    });
  };
}

export const isMock = !(typeof window !== 'undefined' && (window as any).__TAURI__ && (window as any).__TAURI__.core);
export const store = new AppStore(isMock);

/**
 * Subscribe a component to a slice of the root state.
 * The selector result is cached and compared with `isEqual` (Object.is by
 * default); returning an equal value makes React bail out of re-rendering.
 * Selectors should return references from state (or primitives) to stay cheap.
 */
export function useStore<T>(selector: (s: RootState) => T, isEqual: (a: T, b: T) => boolean = Object.is): T {
  const selectorRef = useRef(selector);
  selectorRef.current = selector;
  const isEqualRef = useRef(isEqual);
  isEqualRef.current = isEqual;
  const cache = useRef<{ has: boolean; value: T }>({ has: false, value: undefined as unknown as T });

  const getSnapshot = useCallback(() => {
    const next = selectorRef.current(store.getState());
    if (cache.current.has && isEqualRef.current(cache.current.value, next)) return cache.current.value;
    cache.current = { has: true, value: next };
    return next;
  }, []);

  return useSyncExternalStore(store.subscribe, getSnapshot, getSnapshot);
}

/** Shallow equality for short arrays / flat records (custom selector equality). */
export function shallowEqual<T>(a: T, b: T): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!Object.is(a[i], b[i])) return false;
    return true;
  }
  const ka = Object.keys(a as object);
  const kb = Object.keys(b as object);
  if (ka.length !== kb.length) return false;
  for (const k of ka) {
    if (!Object.is((a as any)[k], (b as any)[k])) return false;
  }
  return true;
}
