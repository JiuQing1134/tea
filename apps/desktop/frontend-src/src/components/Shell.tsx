import { memo, useCallback, useMemo } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import {
  BrandMark,
  CloseIcon,
  SearchIcon,
  FilesIcon,
  ChangesIcon,
  DebugIcon,
  SkillsIcon,
  PlugIcon,
  PromptIcon,
  SettingsIcon,
  PanelLeftIcon,
  PanelRightIcon,
  BellIcon,
  TerminalIcon,
} from '../icons';
import type { Tab } from '../types';
import { t } from '../i18n';

/** Narrow VS Code-style activity rail with the "Tea" brand tile at the bottom. */
export const ActivityBar = memo(function ActivityBar() {
  const panel = useStore((s) => s.ui.panel);
  const sidebarOpen = useStore((s) => s.ui.sidebarOpen);
  const settingsOpen = useStore((s) => s.ui.settingsOpen);
  const mock = useStore((s) => s.ui.mock);
  const host = useStore((s) => s.ui.hostInfo?.host || '');

  const item = (id: 'search' | 'changes' | 'files' | 'debug' | 'skills' | 'prompts' | 'plugins', label: string, title: string, icon: ReactNode) => {
    const active = panel === id && !settingsOpen;
    const tip = active && sidebarOpen ? t('{title} — click again to close') : title;
    return (
      <button
        className={`rail-btn${active ? ' active' : ''}${active && !sidebarOpen ? ' rail-collapsed' : ''}`}
        data-rail={id}
        data-panel={id}
        data-sidebar-open={sidebarOpen ? 'true' : 'false'}
        aria-expanded={active ? sidebarOpen : undefined}
        title={tip}
        aria-label={label}
        onClick={() => controller.setPanel(id)}
      >
        {icon}
      </button>
    );
  };

  const connLabel = mock ? 'Mock' : t('Local');
  const connTitle = mock ? t('browser mock — the sidecar is simulated in-page') : t('Tauri host{host} — local', { host: host ? ` (${host})` : '' });

  return (
    <nav className="rail" id="activity" aria-label={t("Activity bar")}>
      {item('search', t('Search'), t('Search (Ctrl+Shift+F) · Quick Open (Ctrl+P)'), <SearchIcon size={19} />)}
      {item('changes', t('Changes'), t('Changes · diff review & notes'), <ChangesIcon size={19} />)}
      {item('files', t('Files'), t('Files / Explorer'), <FilesIcon size={19} />)}
      {item('debug', t('Debug'), t('Debug · DAP session, breakpoints, call stack & variables'), <DebugIcon size={19} />)}
      {item('skills', t('Skills'), t('Skills · reusable instructions & prompts'), <SkillsIcon size={19} />)}
      {item('prompts', t('Prompts'), t('Prompts · saved prompt templates'), <PromptIcon size={19} />)}
      {item('plugins', t('Plugins'), t('Plugins'), <PlugIcon size={19} />)}
      <button
        className={`rail-btn${settingsOpen ? ' active' : ''}`}
        data-rail="settings"
        data-panel="settings"
        title={t("Settings & trust")}
        aria-label={t("Settings")}
        onClick={() => (settingsOpen ? controller.closeSettings() : controller.openSettings())}
      >
        <SettingsIcon size={19} />
      </button>
      <div className="rail-spacer" />
      <span className={`rail-conn${mock ? ' mock' : ''}`} data-connection={mock ? 'mock' : 'local'} title={connTitle}>
        <span className="rail-conn-dot" />
        {connLabel}
      </span>
      <div className="rail-brand" title={t("Tessera — Tea")}>
        <BrandMark size={30} />
      </div>
    </nav>
  );
});

const ConnPill = memo(function ConnPill() {
  const mock = useStore((s) => s.ui.mock);
  const host = useStore((s) => (s.ui.hostInfo && s.ui.hostInfo.host) || '');
  if (mock) {
    return (
      <span className="conn-pill mock" title={t("No Tauri host detected — the sidecar is simulated in-page")}>
        {t("browser mock")}</span>
    );
  }
  return (
    <span className="conn-pill local" title={t("Running inside the Tauri desktop host")}>
      {host && host !== 'tauri' ? host : t('Local')}
    </span>
  );
});

const TabItem = memo(function TabItem({ tab, active, dirty }: { tab: Tab; active: boolean; dirty: boolean }) {
  const onClose = useCallback(
    (e: MouseEvent) => {
      e.stopPropagation();
      controller.closeTab(tab.id);
    },
    [tab.id],
  );
  return (
    <div
      className={`tab${active ? ' active' : ''}${tab.kind === 'agent' ? ' tab-agent' : ''}`}
      data-tab={tab.id}
      title={tab.path || tab.title}
      onClick={() => controller.setActiveTab(tab.id)}
    >
      {tab.kind === 'agent' ? (
        <span className="tab-chat-dot" />
      ) : (
        <span className="tab-ext">{((tab.path || tab.title).split('.').pop() || '').slice(0, 4)}</span>
      )}
      <span className="tab-title">{tab.title}</span>
      {tab.kind === 'file' && dirty ? (
        <span className="dirty" title={t("Unsaved changes")}>
          ●
        </span>
      ) : null}
      {tab.kind === 'file' ? (
        <button className="tab-close" data-tab-close={tab.id} title={t("Close tab")} onClick={onClose}>
          <CloseIcon size={12} />
        </button>
      ) : null}
    </div>
  );
});

const Tabs = memo(function Tabs() {
  const tabs = useStore((s) => s.ui.tabs);
  const activeTab = useStore((s) => s.ui.activeTab);
  const files = useStore((s) => s.ui.files);
  return (
    <>
      {tabs.map((tab) => (
        <TabItem
          key={tab.id}
          tab={tab}
          active={tab.id === activeTab}
          dirty={!!(tab.kind === 'file' && tab.path && files[tab.path] && files[tab.path].dirty)}
        />
      ))}
    </>
  );
});

const ProblemChip = memo(function ProblemChip() {
  const problems = useStore((s) => s.app.problems);
  const problemInfo = useStore((s) => s.app.problemInfo);
  const unavailable = useStore((s) => s.app.problemUnavailable);
  const { errN, warnN } = useMemo(() => {
    let e = 0;
    let w = 0;
    for (const p of problems) {
      if (p.severity === 'error') e++;
      else if (p.severity === 'warning') w++;
    }
    return { errN: e, warnN: w };
  }, [problems]);
  if (!problemInfo && !unavailable) return null;
  return (
    <button
      className={`chip${errN ? ' chip-danger' : warnN ? ' chip-warn' : ' chip-ok'}`}
      data-action="open-problems"
      title={t("Open Problems")}
      onClick={() => controller.toggleProblems()}
    >
      {errN ? <span className="chip-x">✕ {errN}</span> : null}
      {warnN ? <span className="chip-w">▲ {warnN}</span> : null}
      {!errN && !warnN ? <span>✓ 0</span> : null}
    </button>
  );
});

const ApprovalBell = memo(function ApprovalBell() {
  const count = useStore((s) => s.app.pendingApprovals.length);
  if (!count) return null;
  return (
    <span className="chip chip-warn chip-bell" data-approval-bell title={t('{count} pending approval(s)', { count })}>
      <BellIcon size={14} />
      {count}
    </span>
  );
});

/** Top bar: current context title + open tabs on the left, compact icon actions on the right. */
export const TopBar = memo(function TopBar() {
  const tabs = useStore((s) => s.ui.tabs);
  const activeTab = useStore((s) => s.ui.activeTab);
  const sessionId = useStore((s) => s.app.sessionId);
  const connection = useStore((s) => s.app.connection);
  const sidebarOpen = useStore((s) => s.ui.sidebarOpen);
  const rightOpen = useStore((s) => s.ui.rightOpen);
  const terminalOpen = useStore((s) => s.ui.terminal.open);
  const terminalRunning = useStore((s) => s.ui.terminal.running);
  const hasTermTab = useStore((s) => s.ui.tabs.some((x) => x.kind === 'terminal'));

  const active = tabs.find((t) => t.id === activeTab);
  const isFile = !!(active && active.kind === 'file');
  const title = active && active.kind !== 'agent' ? active.title : connection === 'connected' ? t('Chat') : t('New chat');
  const shortSid = sessionId ? sessionId.slice(0, 16) : '';
  const terminalActive = terminalOpen && (hasTermTab ? activeTab === 'terminal' : rightOpen);

  return (
    <header className="topbar" id="topbar">
      <div className="top-left">
        <button
          className={`icon-btn top-icon${sidebarOpen ? ' active' : ''}`}
          data-action="toggle-sidebar"
          title={sidebarOpen ? t('Collapse sidebar') : t('Expand sidebar')}
          aria-label={sidebarOpen ? t('Collapse sidebar') : t('Expand sidebar')}
          onClick={() => controller.toggleSidebar()}
        >
          <PanelLeftIcon size={16} />
        </button>
        <span className="top-title" title={isFile && active ? active.path : title}>
          {title}
        </span>
        {!isFile && connection === 'connected' && shortSid ? (
          <button className="sid-chip" data-action="copy" data-copy={sessionId || ''} title={t("Copy session id")} onClick={() => controller.copyText(sessionId || '')}>
            {shortSid}
          </button>
        ) : null}
        <div className="tabs" id="tabs">
          <Tabs />
        </div>
      </div>
      <div className="top-right">
        <button className="icon-btn top-icon" data-action="quick-open" title={t("Quick Open (Ctrl+P)")} onClick={() => controller.openQuickOpen(true)}>
          <SearchIcon size={16} />
        </button>
        <ApprovalBell />
        <ProblemChip />
        <button
          className={`icon-btn top-icon${terminalActive ? ' active' : ''}`}
          data-action="toggle-terminal"
          data-terminal-running={terminalRunning ? 'true' : 'false'}
          title={t('Toggle terminal panel (Ctrl+`)')}
          onClick={() => controller.terminalToggle()}
        >
          <TerminalIcon size={16} />
        </button>
        <button
          className={`icon-btn top-icon${rightOpen ? ' active' : ''}`}
          data-action="toggle-right-panel"
          title={rightOpen ? t('Hide items panel') : t('Show items panel')}
          onClick={() => controller.toggleRight()}
        >
          <PanelRightIcon size={17} />
        </button>
      </div>
    </header>
  );
});

export { ConnPill, Tabs };
