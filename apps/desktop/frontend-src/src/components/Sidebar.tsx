import { memo, useEffect, useMemo, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { fmtTime } from '../logic';
import {
  RefreshIcon,
  FolderIcon,
  FileIcon,
  PlayIcon,
  ForkIcon,
  RewindIcon,
  BackIcon,
  CloseIcon,
  PlusIcon,
} from '../icons';
import { CollapsibleSection } from './Collapsible';
import { PromptsPanel } from './Prompts';
import { SearchView } from './SearchView';
import { ChangesView } from './ChangesView';
import { DebugView } from './DebugView';
import { SkillsView, PluginsView } from './Catalog';
import type { TreeEntry } from '../types';
import { t } from '../i18n';

// --- explorer -----------------------------------------------------------------

const OFFICE_RE = /\.(docx|pptx|xlsx)$/i;

export const ExplorerPanel = memo(function ExplorerPanel() {
  const workspace = useStore((s) => s.app.workspace);
  const treeChildren = useStore((s) => s.ui.treeChildren);
  const treeExpanded = useStore((s) => s.ui.treeExpanded);
  const expandedSet = useMemo(() => new Set(treeExpanded), [treeExpanded]);

  const renderNode = (entry: TreeEntry, depth: number): ReactNode => {
    const expanded = entry.is_dir && expandedSet.has(entry.path);
    const pad = { '--depth': depth } as CSSProperties;
    if (!entry.is_dir) {
      return (
        <div className="tree-node file" style={pad} key={entry.path}>
          <button className="tree-row" data-tree-file={entry.path} title={entry.path} onClick={() => controller.openFile(entry.path)}>
            <span className="tw" />
            <FileIcon size={15} />
            <span className="name">{entry.name}</span>
            {OFFICE_RE.test(entry.name) ? <span className="tag office">{t("office")}</span> : null}
          </button>
        </div>
      );
    }
    let children: ReactNode = null;
    if (expanded) {
      const kids = treeChildren[entry.path];
      children = kids ? (
        kids.map((k) => renderNode(k, depth + 1))
      ) : (
        <div className="tree-child empty-note" style={{ '--depth': depth + 1 } as CSSProperties}>
          {t("loading…")}</div>
      );
    }
    return (
      <div className="tree-node dir" key={entry.path}>
        <button
          className="tree-row"
          style={pad}
          data-tree-dir={entry.path}
          title={entry.path}
          onClick={() => controller.toggleDir(entry.path)}
        >
          <span className="tw">{expanded ? '▾' : '▸'}</span>
          <FolderIcon size={15} />
          <span className="name">{entry.name}</span>
        </button>
        {children}
      </div>
    );
  };

  const entries = treeChildren[''] ?? [];
  let body: ReactNode;
  if (!workspace) {
    body = <div className="empty-note">{t("Open a workspace folder to browse files.")}</div>;
  } else if (entries.length) {
    body = entries.map((e) => renderNode(e, 0));
  } else {
    body = <div className="empty-note">{t("Empty folder (or still loading…)")}</div>;
  }

  return (
    <div className="files-view" id="files-view">
      <CollapsibleSection
        id="sidebar-files"
        title={t("Files")}
        className="sidebar-collapsible"
        headClassName="section-head"
        actions={
          <button className="icon-btn" data-action="refresh-explorer" title={t("Refresh files")} onClick={() => controller.refreshExplorer()}>
            <RefreshIcon size={14} />
          </button>
        }
      >
        <div className="tree" id="tree">
          {body}
        </div>
      </CollapsibleSection>
    </div>
  );
});

// --- sessions -----------------------------------------------------------------
// Goose-style left column: the whole column is a compact single-line chat list.
// Click a row to resume/focus that session; Fork / Rewind / Copy id live in a
// right-click context menu (or the hover `⋯` button) so the list stays calm.

type SessionMenuState = { id: string; x: number; y: number } | null;
type SessionDialogState = { id: string; mode: 'fork' | 'rewind'; seq: number } | null;

export const SessionsPanel = memo(function SessionsPanel() {
  const connection = useStore((s) => s.app.connection);
  const sessionId = useStore((s) => s.app.sessionId);
  const sessions = useStore((s) => s.ui.sessions);
  const sessionsError = useStore((s) => s.ui.sessionsError);
  const connecting = useStore((s) => s.ui.connecting);
  const [menu, setMenu] = useState<SessionMenuState>(null);
  const [dialog, setDialog] = useState<SessionDialogState>(null);
  const [dialogSeq, setDialogSeq] = useState('');

  useEffect(() => {
    if (!menu) return;
    const onDown = (e: MouseEvent) => {
      const t = e.target as HTMLElement | null;
      if (t && t.closest && t.closest('.session-menu')) return;
      setMenu(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenu(null);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [menu]);

  const canAct = !connecting;

  const resume = (id: string) => {
    setMenu(null);
    if (!canAct) return;
    if (sessionId === id && connection === 'connected') return;
    void controller.startSession({ resume: id });
  };

  const openMenuAt = (id: string, x: number, y: number) => {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
    setMenu({ id, x: Math.max(8, Math.min(x, vw - 190)), y: Math.max(8, Math.min(y, vh - 150)) });
  };

  const openDialog = (id: string, mode: 'fork' | 'rewind', lastSeq: number) => {
    setMenu(null);
    setDialog({ id, mode, seq: lastSeq });
    setDialogSeq(String(lastSeq || 1));
  };

  const confirmDialog = () => {
    if (!dialog) return;
    const seq = Math.max(1, Number(dialogSeq) || 1);
    const { id, mode } = dialog;
    setDialog(null);
    void controller.branchSession(id, seq, mode);
  };

  let list: ReactNode;
  if (sessionsError) {
    list = <div className="error-note">{sessionsError}</div>;
  } else if (!sessions || sessions.length === 0) {
    list = <div className="empty-note">{t("No sessions yet in this workspace. Send a message or start a session to create one.")}</div>;
  } else {
    list = sessions.map((s) => {
      const id = s.session || '';
      const outcome = s.last_outcome || '-';
      const ok = outcome === 'finished';
      const active = sessionId === id && connection === 'connected';
      const more = (x: number, y: number) => openMenuAt(id, x, y);
      return (
        <div
          className={`session-row${active ? ' active' : ''}`}
          key={id}
          data-session={id}
          data-session-outcome={outcome}
          title={`${s.first_prompt || t('(no prompt recorded)')}\n${t(outcome)} · ${s.events ?? 0} ${t('events ·')} ${s.created_at ? fmtTime(s.created_at) : ''}`}
          onClick={() => resume(id)}
          onContextMenu={(e) => {
            e.preventDefault();
            more(e.clientX, e.clientY);
          }}
        >
          <span className={`session-dot ${ok ? 'ok' : active ? 'live' : ''}`} aria-hidden="true" />
          <span className="session-row-main">
            <span className="session-row-title">{s.first_prompt || t('(no prompt recorded)')}</span>
            <span className="session-row-time">{s.created_at ? fmtTime(s.created_at).slice(0, 5) : ''}</span>
          </span>
          <button
            type="button"
            className="icon-btn session-more"
            data-session-more={id}
            title={t('Session actions')}
            aria-label={t('Session actions')}
            onClick={(e) => {
              e.stopPropagation();
              const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
              more(r.left - 140, r.bottom + 4);
            }}
          >
            ⋯
          </button>
        </div>
      );
    });
  }

  const menuSession = menu ? (sessions || []).find((x) => x.session === menu.id) : null;
  const menuLastSeq = Number((menuSession && menuSession.last_seq) || 1);

  return (
    <div className="sessions-view" id="sessions-view">
      <div className="panel-scroll sessions-list" id="sessions-list">
        {connection === 'starting' || connecting ? (
          <div className="panel-note subtle">{t("Starting/stopping a session replaces the current RPC process.")}</div>
        ) : null}
        {list}
      </div>
      {menu ? (
        <div className="session-menu" id="session-menu" role="menu" data-session-menu={menu.id} style={{ left: menu.x, top: menu.y }}>
          <button type="button" role="menuitem" className="session-menu-item" data-session-action="resume" data-session={menu.id} disabled={!canAct} onClick={() => resume(menu.id)}>
            <PlayIcon size={12} /> {t('Resume')}
          </button>
          <button type="button" role="menuitem" className="session-menu-item" data-session-action="fork" data-session={menu.id} disabled={connecting} onClick={() => openDialog(menu.id, 'fork', menuLastSeq)}>
            <ForkIcon size={12} /> {t('Fork…')}
          </button>
          <button type="button" role="menuitem" className="session-menu-item" data-session-action="rewind" data-session={menu.id} disabled={connecting} onClick={() => openDialog(menu.id, 'rewind', menuLastSeq)}>
            <RewindIcon size={12} /> {t('Rewind…')}
          </button>
          <button type="button" role="menuitem" className="session-menu-item" data-session-action="copy-id" data-session={menu.id} onClick={() => { controller.copyText(menu.id); setMenu(null); }}>
            {t('Copy session id')}
          </button>
        </div>
      ) : null}
      {dialog ? (
        <div className="branch-backdrop" id="branch-dialog" role="dialog" aria-modal="true" onClick={() => setDialog(null)}>
          <form
            className="branch-dialog"
            onClick={(e) => e.stopPropagation()}
            onSubmit={(e) => {
              e.preventDefault();
              confirmDialog();
            }}
          >
            <div className="branch-dialog-head">
              <span>{dialog.mode === 'fork' ? t('Fork session') : t('Rewind session')}</span>
              <button type="button" className="icon-btn" data-action="branch-cancel-x" onClick={() => setDialog(null)} aria-label={t('Close')}>
                <CloseIcon size={12} />
              </button>
            </div>
            <div className="branch-dialog-sub" title={dialog.id}>
              {dialog.id}
            </div>
            <label className="branch-dialog-label">
              {t('Sequence number to fork/rewind at')}
              <input
                type="number"
                min={1}
                data-branch-seq={dialog.id}
                value={dialogSeq}
                autoFocus
                onChange={(e) => setDialogSeq(e.target.value)}
              />
            </label>
            <div className="branch-dialog-hint">
              {dialog.mode === 'fork' ? t('Create a new branch keeping events up to the given seq') : t('Create a new branch rewinding to the given seq')}
            </div>
            <div className="branch-dialog-actions">
              <button type="button" className="btn small" data-action="branch-cancel" onClick={() => setDialog(null)}>
                {t('Cancel')}
              </button>
              <button type="submit" className="btn small primary" data-action="branch-confirm">
                {dialog.mode === 'fork' ? t('Fork') : t('Rewind')}
              </button>
            </div>
          </form>
        </div>
      ) : null}
    </div>
  );
});

// --- sidebar shell (contextual view next to the activity rail) ----------------

const VIEW_TITLES: Record<string, string> = {
  chats: 'Chats',
  search: 'Search',
  changes: 'Changes',
  files: 'Files',
  debug: 'Debug',
  skills: 'Skills',
  prompts: 'Prompts',
  plugins: 'Plugins',
};

/**
 * Goose-style left column: the session list stays pinned at the bottom, and the
 * selected tool view (Search / Changes / Files / Debug / Skills / Prompts /
 * Plugins) opens above it. Clicking the Chat rail icon (or the active tool icon
 * again) returns to the session list only. Workspace switching lives in the
 * composer's workspace button — not here.
 */
export const Sidebar = memo(function Sidebar() {
  const panel = useStore((s) => s.ui.panel);

  let tool: ReactNode = null;
  if (panel === 'search') tool = <SearchView />;
  else if (panel === 'changes') tool = <ChangesView />;
  else if (panel === 'files') tool = <ExplorerPanel />;
  else if (panel === 'debug') tool = <DebugView />;
  else if (panel === 'skills') tool = <SkillsView />;
  else if (panel === 'plugins') tool = <PluginsView />;
  else if (panel === 'prompts') tool = <PromptsPanel />;
  const hasTool = tool !== null;
  const title = hasTool ? t(VIEW_TITLES[panel] || 'Chats') : t('Chats');

  const collapseBtn = (
    <button
      type="button"
      className="icon-btn side-collapse-btn"
      data-action="collapse-sidebar"
      title={t("Collapse sidebar (click the active rail icon again to bring it back)")}
      aria-label={t("Collapse sidebar")}
      onClick={() => controller.toggleSidebar()}
    >
      <BackIcon size={15} />
    </button>
  );

  return (
    <div className={`sidebar-inner${hasTool ? ' has-tool' : ' chats-only'}`} id="sidebar-inner" data-side-stack={hasTool ? 'tool-sessions' : 'sessions'}>
      {hasTool ? (
        <section className="side-tool" data-side-tool={panel} id="side-tool">
          <div className="side-head">
            <span className="side-title">{title}</span>
            <span className="side-head-right">{collapseBtn}</span>
          </div>
          <div className="sidebar-content">{tool}</div>
        </section>
      ) : null}
      <section className="side-sessions" data-side-sessions id="side-sessions">
        <div className="side-head side-sessions-head">
          <span className="side-title">{hasTool ? t('Chats') : title}</span>
          <span className="side-head-right">
            <button className="icon-btn" data-action="new-chat" title={t('New chat')} aria-label={t('New chat')} onClick={() => void controller.newChat()}>
              <PlusIcon size={15} />
            </button>
            <button className="icon-btn" data-action="refresh-sessions" title={t('Refresh sessions')} aria-label={t('Refresh sessions')} onClick={() => void controller.refreshSessions()}>
              <RefreshIcon size={14} />
            </button>
            {hasTool ? null : collapseBtn}
          </span>
        </div>
        <div className="sidebar-content">
          <SessionsPanel />
        </div>
      </section>
    </div>
  );
});
