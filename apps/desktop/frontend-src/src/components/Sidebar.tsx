import { memo, useEffect, useMemo, useState } from 'react';
import type { CSSProperties, FormEvent, ReactNode } from 'react';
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
  OpenIcon,
  BackIcon,
} from '../icons';
import { CollapsibleSection } from './Collapsible';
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

export const SessionsPanel = memo(function SessionsPanel() {
  const connection = useStore((s) => s.app.connection);
  const sessions = useStore((s) => s.ui.sessions);
  const sessionsError = useStore((s) => s.ui.sessionsError);
  const connecting = useStore((s) => s.ui.connecting);
  const branchDraft = useStore((s) => s.ui.branchDraft);
  const busy = connection === 'connected' || connection === 'starting' || connecting;
  const canResume = !connecting;

  let list: ReactNode;
  if (sessionsError) {
    list = <div className="error-note">{sessionsError}</div>;
  } else if (!sessions || sessions.length === 0) {
    list = <div className="empty-note">{t("No sessions yet in this workspace. Send a message or start a session to create one.")}</div>;
  } else {
    list = sessions.map((s) => {
      const id = s.session || '';
      const draft = branchDraft[id] || { seq: s.last_seq ?? 0 };
      const outcome = s.last_outcome || '-';
      const ok = outcome === 'finished';
      return (
        <div className="session-card" key={id}>
          <div className="session-top">
            <span className="session-id" title={id}>
              {id}
            </span>
            <span className={`tag ${ok ? 'tone-green' : 'tone-gray'}`}>{t(outcome)}</span>
          </div>
          <div className="session-prompt">{s.first_prompt || t('(no prompt recorded)')}</div>
          <div className="session-meta">
            {s.events ?? 0}  {t("events ·")} {s.provider || ''}/{s.model || ''}
            {s.created_at ? ` · ${fmtTime(s.created_at)}` : ''}
          </div>
          <div className="session-actions">
            <button
              className="btn small primary"
              data-session-action="resume"
              data-session={id}
              disabled={!canResume}
              title={t("Start a new RPC process on this session (events append to the same file)")}
              onClick={() => void controller.startSession({ resume: id })}
            >
              <PlayIcon size={12} /> {t("Resume")}</button>
            <span className="branch-box">
              <input
                type="number"
                min={1}
                max={s.last_seq ?? 1}
                value={draft.seq}
                data-branch-seq={id}
                title={t("Sequence number to fork/rewind at")}
                onChange={(e) => controller.setBranchSeq(id, Number(e.target.value) || 1)}
              />
              <button
                className="btn small"
                data-session-action="fork"
                data-session={id}
                disabled={connecting}
                title={t("Create a new branch keeping events up to the given seq")}
                onClick={() => void controller.branchSession(id, draft.seq, 'fork')}
              >
                <ForkIcon size={12} /> {t("Fork")}</button>
              <button
                className="btn small"
                data-session-action="rewind"
                data-session={id}
                disabled={connecting}
                title={t("Create a new branch rewinding to the given seq")}
                onClick={() => void controller.branchSession(id, draft.seq, 'rewind')}
              >
                <RewindIcon size={12} /> {t("Rewind")}</button>
            </span>
          </div>
        </div>
      );
    });
  }

  return (
    <div className="sessions-view" id="sessions-view">
      <CollapsibleSection
        id="sidebar-chats"
        title={t("Chats")}
        badge={sessions ? sessions.length : 0}
        className="sidebar-collapsible"
        headClassName="section-head"
        actions={
          <button className="icon-btn" data-action="refresh-sessions" title={t("Refresh sessions")} onClick={() => void controller.refreshSessions()}>
            <RefreshIcon size={14} />
          </button>
        }
      >
        <div className="panel-scroll">
          {busy && (connection === 'starting' || connecting) ? (
            <div className="panel-note subtle">{t("Starting/stopping a session replaces the current RPC process.")}</div>
          ) : null}
          {list}
        </div>
      </CollapsibleSection>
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
  plugins: 'Plugins',
};

export const Sidebar = memo(function Sidebar() {
  const panel = useStore((s) => s.ui.panel);
  const workspace = useStore((s) => s.app.workspace);
  const [pathInput, setPathInput] = useState(workspace);
  useEffect(() => setPathInput(workspace), [workspace]);

  const onSubmit = (e: FormEvent) => {
    e.preventDefault();
    controller.openWorkspace(pathInput);
  };

  let content: ReactNode;
  if (panel === 'search') content = <SearchView />;
  else if (panel === 'changes') content = <ChangesView />;
  else if (panel === 'files') content = <ExplorerPanel />;
  else if (panel === 'debug') content = <DebugView />;
  else if (panel === 'skills') content = <SkillsView />;
  else if (panel === 'plugins') content = <PluginsView />;
  else content = <SessionsPanel />;

  return (
    <div className="sidebar-inner" id="sidebar-inner">
      <div className="side-head">
        <span className="side-title">{t(VIEW_TITLES[panel] || 'Chats')}</span>
        <span className="side-head-right">
          <span className="side-brand" title={t("Tessera")}>
            {t("Tessera")}</span>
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
        </span>
      </div>
      <CollapsibleSection id="sidebar-workspace" title={t("Workspace")} className="sidebar-ws-collapsible" headClassName="ws-collapse-head">
        <form className="ws-form" data-form="open-workspace" onSubmit={onSubmit}>
          <div className="ws-line">
            <FolderIcon size={15} />
            <input
              id="ws-input"
              name="path"
              value={pathInput}
              onChange={(e) => setPathInput(e.target.value)}
              placeholder={t("Workspace folder path")}
              spellCheck={false}
              autoComplete="off"
            />
            <button className="ws-open icon-btn" type="submit" title={t("Open workspace")} data-action="open-workspace">
              <OpenIcon size={14} />
              <span className="sr-only">{t("Open")}</span>
            </button>
          </div>
        </form>
      </CollapsibleSection>
      <div className="sidebar-content">{content}</div>
    </div>
  );
});
