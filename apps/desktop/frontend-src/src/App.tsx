import { useEffect } from 'react';
import { useStore, store } from './store';
import { controller } from './controller';
import { ActivityBar, TopBar } from './components/Shell';
import { Sidebar } from './components/Sidebar';
import { ChatView } from './components/Chat';
import { Composer } from './components/Composer';
import { TerminalPanel } from './components/TerminalPanel';
import { PanelResizers } from './components/Resizer';
import { FileTab } from './components/FileTab';
import { RightPanel } from './components/RightPanel';
import { ApprovalModal, ItemModal, Toasts } from './components/Overlays';
import { SettingsOverlay } from './components/Settings';
import { QuickOpen } from './components/QuickOpen';
import { debugShortcutAction } from './logic';

function useGlobalShortcuts() {
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return; // already handled (e.g. CodeMirror keymap, inputs)
      const key = String(e.key).toLowerCase();
      const mod = e.ctrlKey || e.metaKey;
      const target = e.target as HTMLElement | null;
      const inField = !!target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable);
      // Debug shortcuts (F5 / Shift+F5 / F10 / F11 / Shift+F11) + Ctrl+` terminal
      // toggle work even while the editor or input has focus.
      const dbgAction = debugShortcutAction(e, store.getState().ui.debug);
      if (dbgAction === 'toggle_terminal') {
        e.preventDefault();
        controller.terminalToggle();
        return;
      }
      if (dbgAction) {
        if (store.getState().ui.settingsOpen) return;
        e.preventDefault();
        if (dbgAction === 'launch') void controller.debugLaunch();
        else if (dbgAction === 'continue') void controller.debugContinue();
        else if (dbgAction === 'stop') void controller.debugStop();
        else if (dbgAction === 'next') void controller.debugNext();
        else if (dbgAction === 'step_in') void controller.debugStepIn();
        else if (dbgAction === 'step_out') void controller.debugStepOut();
        return;
      }
      if ((e.key === 'F5' || e.key === 'F10' || e.key === 'F11') && !mod && !e.altKey) {
        // Never let the webview reload/behave on debug function keys (e.g. F5 while running).
        e.preventDefault();
        return;
      }
      if (mod && !e.shiftKey && !e.altKey && key === 's') {
        const ui = store.getState().ui;
        const active = ui.tabs.find((t) => t.id === ui.activeTab);
        if (active && active.kind === 'file') {
          e.preventDefault();
          void controller.saveActiveFile();
        }
        return;
      }
      if (mod && !e.shiftKey && !e.altKey && key === 'p') {
        // Quick Open (VS Code convention). Works from anywhere, including webview body.
        e.preventDefault();
        const ui = store.getState().ui;
        controller.openQuickOpen(!ui.quickOpenOpen || ui.quickOpenMode !== 'files', 'files');
        return;
      }
      if (mod && e.shiftKey && !e.altKey && key === 'o') {
        // Go to Symbol in Workspace (VS Code convention): Quick Open in symbol-only mode.
        e.preventDefault();
        controller.openQuickOpen(true, 'symbols');
        return;
      }
      if (mod && e.shiftKey && !e.altKey && key === 'f') {
        // Find in Files (VS Code convention) — opens the Search view.
        e.preventDefault();
        controller.openQuickOpen(false);
        controller.openSearchPanel();
        return;
      }
      if (mod && e.shiftKey && !e.altKey && key === 'm') {
        // Ctrl+Shift+M toggles the Problems panel (VS Code convention).
        e.preventDefault();
        controller.toggleProblems();
        return;
      }
      if (inField) return;
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);
}

export function App() {
  const tabs = useStore((s) => s.ui.tabs);
  const activeTab = useStore((s) => s.ui.activeTab);
  const rightOpen = useStore((s) => s.ui.rightOpen);
  const sidebarOpen = useStore((s) => s.ui.sidebarOpen);
  const panel = useStore((s) => s.ui.panel);
  const active = tabs.find((t) => t.id === activeTab);
  const isFileView = !!(active && active.kind === 'file');
  const isTerminalView = !!(active && active.kind === 'terminal');
  const isAgentView = !isFileView && !isTerminalView;
  useGlobalShortcuts();

  // On narrow windows (< 860px; phones / snapped browser windows) both drawers
  // become overlays: close any open drawer when shrinking so the chat and
  // composer stay visible (without overwriting the persisted desktop choice).
  useEffect(() => {
    const onResize = () => {
      if (window.innerWidth >= 860) return;
      const ui = store.getState().ui;
      if (ui.sidebarOpen || ui.rightOpen) store.patchUi({ sidebarOpen: false, rightOpen: false });
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  return (
    <div className={`shell panel-${panel}${rightOpen ? '' : ' right-closed'}${sidebarOpen ? '' : ' sidebar-closed'}`} id="shell">
      <ActivityBar />
      <aside className="sidebar" id="sidebar" hidden={!sidebarOpen}>
        <Sidebar />
      </aside>
      <main className="main" id="main">
        <TopBar />
        <section className="content">
          <div id="view-agent" className="view agent-view" hidden={!isAgentView}>
            <ChatView />
            <div className="composer-dock">
              <Composer />
            </div>
          </div>
          <div id="view-file" className="view file-view" hidden={!isFileView}>
            {isFileView ? <FileTab /> : null}
          </div>
          <div id="view-terminal" className="view terminal-view" hidden={!isTerminalView}>
            {isTerminalView ? <TerminalPanel variant="editor" /> : null}
          </div>
        </section>
      </main>
      <aside className="rightpanel" id="right-panel" hidden={!rightOpen}>
        <RightPanel />
      </aside>
      <PanelResizers />
      <SettingsOverlay />
      <ItemModal />
      <div id="modal-root">
        <ApprovalModal />
      </div>
      <QuickOpen />
      <div id="toasts" aria-live="polite">
        <Toasts />
      </div>
    </div>
  );
}
