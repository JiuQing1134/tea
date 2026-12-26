// Changes view (Orca-inspired diff review): parsed git diff with line-anchored
// review notes that can be sent back to the agent as Markdown.
// Light theme; reads host.git_diff({scope, root}) (Tauri command / browser mock).

import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { useCollapsed } from '../collapse';
import {
  BranchIcon,
  ChangesIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CloseIcon,
  CommentIcon,
  FileIcon,
  RefreshIcon,
  SendIcon,
} from '../icons';
import type { DiffFile, DiffHunk, DiffLine, GitDiff, ReviewNote } from '../types';
import { t, tp } from '../i18n';

type Scope = 'working' | 'staged' | 'branch';
const SCOPES: Array<{ id: Scope; label: string }> = [
  { id: 'working', label: 'Working' },
  { id: 'staged', label: 'Staged' },
  { id: 'branch', label: 'Branch' },
];

interface Selection {
  path: string;
  side: 'new' | 'old';
  line: number;
  text: string;
}

function statusLetter(status: string): string {
  switch (status) {
    case 'added':
      return 'A';
    case 'deleted':
      return 'D';
    case 'renamed':
      return 'R';
    case 'modified':
    default:
      return 'M';
  }
}

const DiffLineRow = memo(function DiffLineRow({
  path,
  line,
  selected,
  onSelect,
}: {
  path: string;
  line: DiffLine;
  selected: boolean;
  onSelect: (path: string, side: 'new' | 'old', lineNo: number, text: string) => void;
}) {
  const kind = line.kind === 'add' || line.kind === 'del' ? line.kind : 'ctx';
  const side: 'new' | 'old' = kind === 'del' || (line.new_line == null && line.old_line != null) ? 'old' : 'new';
  const lineNo = side === 'old' ? Number(line.old_line ?? 0) : Number(line.new_line ?? 0);
  const clickable = lineNo > 0;
  return (
    <button
      type="button"
      className={`diff-line ${kind}${selected ? ' selected' : ''}`}
      data-diff-line={kind}
      data-diff-path={path}
      data-diff-side={side}
      data-diff-line-no={lineNo}
      disabled={!clickable}
      title={clickable ? t('Click to add a review note on {path}:{line} ({side})', { path, line: lineNo, side }) : undefined}
      onClick={() => clickable && onSelect(path, side, lineNo, line.text)}
    >
      <span className="diff-ln old">{line.old_line ?? ''}</span>
      <span className="diff-ln new">{line.new_line ?? ''}</span>
      <span className="diff-sign">{kind === 'add' ? '+' : kind === 'del' ? '−' : ' '}</span>
      <span className="diff-text">{line.text || ' '}</span>
    </button>
  );
});

const HunkBlock = memo(function HunkBlock({
  path,
  hunk,
  selected,
  onSelect,
}: {
  path: string;
  hunk: DiffHunk;
  selected: Selection | null;
  onSelect: (path: string, side: 'new' | 'old', lineNo: number, text: string) => void;
}) {
  const hunkId = `hunk:${path}:${hunk.header}`;
  const [open, toggle] = useCollapsed(hunkId);
  return (
    <div className={`diff-hunk${open ? '' : ' collapsed'}`} data-collapsible={hunkId}>
      <button
        type="button"
        className="diff-hunk-head td-collapse-head"
        data-collapse-toggle={hunkId}
        aria-expanded={open}
        title={open ? t('Collapse hunk') : t('Expand hunk')}
        onClick={toggle}
      >
        <span className="collapse-chev" aria-hidden="true">
          {open ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
        </span>
        <span>{hunk.header}</span>
      </button>
      {open ? hunk.lines.map((line, i) => {
        const kind = line.kind === 'add' || line.kind === 'del' ? line.kind : 'ctx';
        const side: 'new' | 'old' = kind === 'del' || (line.new_line == null && line.old_line != null) ? 'old' : 'new';
        const lineNo = Number((side === 'old' ? line.old_line : line.new_line) ?? 0);
        const isSel = !!selected && selected.path === path && selected.side === side && selected.line === lineNo;
        return (
          <DiffLineRow
            key={`${path}:${side}:${lineNo}:${i}`}
            path={path}
            line={line}
            selected={isSel}
            onSelect={onSelect}
          />
        );
      }) : null}
    </div>
  );
});

const DiffFileCard = memo(function DiffFileCard({
  file,
  collapsed,
  selected,
  noteCounts,
  onToggle,
  onSelect,
}: {
  file: DiffFile;
  collapsed: boolean;
  selected: Selection | null;
  noteCounts: Record<string, number>;
  onToggle: (path: string) => void;
  onSelect: (path: string, side: 'new' | 'old', lineNo: number, text: string) => void;
}) {
  const hunks = Array.isArray(file.hunks) ? file.hunks : [];
  const fileNotes = hunks.reduce((n, h) => n + h.lines.filter((l) => noteCounts[`${file.path}:${l.new_line ?? l.old_line}`]).length, 0);
  return (
    <div className={`diff-file${collapsed ? ' collapsed' : ''}`} data-diff-file={file.path}>
      <button type="button" className="diff-file-head" data-diff-file-toggle={file.path} onClick={() => onToggle(file.path)} aria-expanded={!collapsed}>
        <span className="diff-chev">{collapsed ? <ChevronRightIcon size={13} /> : <ChevronDownIcon size={13} />}</span>
        <span className={`diff-status st-${file.status}`} title={file.status}>
          {statusLetter(file.status)}
        </span>
        <FileIcon size={14} />
        <span className="diff-file-path" title={file.old_path ? `${file.old_path} → ${file.path}` : file.path}>
          {file.old_path ? (
            <>
              <span className="diff-old-path">{file.old_path}</span>
              <span className="muted"> → </span>
            </>
          ) : null}
          {file.path}
        </span>
        {fileNotes > 0 ? (
          <span className="diff-note-count" title={t('{n} review note(s) on this file', { n: fileNotes })}>
            <CommentIcon size={12} />
            {fileNotes}
          </span>
        ) : null}
        <span className="diff-file-stats">
          <span className="diff-stat-add">+{file.additions ?? 0}</span>
          <span className="diff-stat-del">−{file.deletions ?? 0}</span>
        </span>
      </button>
      {collapsed ? null : (
        <div className="diff-file-body">
          {hunks.length === 0 ? <div className="empty-note small">{t("No textual hunks.")}</div> : null}
          {hunks.map((h, hi) => (
            <HunkBlock key={`${file.path}:${hi}`} path={file.path} hunk={h} selected={selected} onSelect={onSelect} />
          ))}
        </div>
      )}
    </div>
  );
});

export const ChangesView = memo(function ChangesView() {
  const banner = useStore((s) => s.ui.changesBanner);
  const nonce = useStore((s) => s.ui.changesNonce);
  const workspace = useStore((s) => s.app.workspace);
  const [scope, setScope] = useState<Scope>('working');
  const [diff, setDiff] = useState<GitDiff | null>(null);
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const [error, setError] = useState('');
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [selected, setSelected] = useState<Selection | null>(null);
  const [draft, setDraft] = useState('');
  const [notesOpen, toggleNotes] = useCollapsed('changes:notes');
  const [notes, setNotes] = useState<ReviewNote[]>([]);
  const seqRef = useRef(0);
  const noteSeq = useRef(0);
  const noteInputRef = useRef<HTMLTextAreaElement>(null);

  const bannerRoot = banner ? banner.root : null;
  const bannerBranch = banner ? banner.branch : null;

  useEffect(() => {
    const seq = ++seqRef.current;
    setStatus('loading');
    setError('');
    setSelected(null);
    setDraft('');
    (async () => {
      try {
        const args: { scope: Scope; root?: string } = { scope };
        if (bannerRoot) args.root = bannerRoot;
        const r = await controller.getGitDiff(args);
        if (seq !== seqRef.current) return;
        const files: DiffFile[] = Array.isArray(r && r.files) ? r.files : [];
        setDiff({ scope: String((r && r.scope) || scope), files, truncated: !!(r && r.truncated) });
        setStatus('ready');
      } catch (e: any) {
        if (seq !== seqRef.current) return;
        setStatus('error');
        setError(String((e && e.message) || e));
        setDiff(null);
      }
    })();
  }, [scope, bannerRoot, bannerBranch, nonce]);

  useEffect(() => {
    if (selected) noteInputRef.current?.focus();
  }, [selected]);

  const files = diff?.files || [];
  const totals = useMemo(() => {
    let add = 0;
    let del = 0;
    for (const f of files) {
      add += Number(f.additions) || 0;
      del += Number(f.deletions) || 0;
    }
    return { add, del };
  }, [files]);

  const noteCounts = useMemo(() => {
    const m: Record<string, number> = {};
    for (const n of notes) {
      const k = `${n.path}:${n.line}`;
      m[k] = (m[k] || 0) + 1;
    }
    return m;
  }, [notes]);

  const onSelect = useCallback((path: string, side: 'new' | 'old', lineNo: number, text: string) => {
    setSelected((prev) => {
      if (prev && prev.path === path && prev.side === side && prev.line === lineNo) return prev;
      setDraft('');
      return { path, side, line: lineNo, text };
    });
  }, []);

  const onToggle = useCallback((path: string) => {
    setCollapsed((prev) => ({ ...prev, [path]: !prev[path] }));
  }, []);

  const saveNote = () => {
    const body = draft.trim();
    if (!body || !selected) return;
    const note: ReviewNote = {
      id: `note_${Date.now().toString(36)}_${++noteSeq.current}`,
      path: selected.path,
      side: selected.side,
      line: selected.line,
      quote: selected.text,
      body,
    };
    setNotes((prev) => [...prev, note]);
    setSelected(null);
    setDraft('');
  };

  const removeNote = (id: string) => setNotes((prev) => prev.filter((n) => n.id !== id));

  const rootLabel = bannerRoot || workspace || 'workspace';
  const emptyText =
    scope === 'working'
      ? 'No git changes · the working tree is clean (or this folder is not a git repository).'
      : scope === 'staged'
        ? 'No staged changes.'
        : 'No branch changes (no upstream/base to compare).';

  return (
    <div className="diff-view" id="changes-view" data-diff-root={rootLabel}>
      {banner ? (
        <div className="diff-banner" data-diff-banner title={banner.root}>
          <BranchIcon size={13} />
          <span className="diff-banner-label">
            {t("worktree ·")}<b>{banner.branch}</b>
          </span>
          <span className="diff-banner-path">{banner.root}</span>
          <button
            type="button"
            className="icon-btn"
            data-action="close-diff-banner"
            title={t("Back to workspace diff")}
            onClick={() => controller.closeChangesBanner()}
          >
            <CloseIcon size={12} />
          </button>
        </div>
      ) : null}
      <div className="diff-toolbar">
        <div className="search-tabs diff-scope" role="tablist" aria-label={t("Diff scope")}>
          {SCOPES.map((s) => (
            <button
              key={s.id}
              type="button"
              role="tab"
              aria-selected={scope === s.id}
              className={`stab${scope === s.id ? ' active' : ''}`}
              data-diff-scope={s.id}
              onClick={() => setScope(s.id)}
            >
              {t(s.label)}
            </button>
          ))}
        </div>
        <span className="spacer" />
        <button
          type="button"
          className="icon-btn"
          data-action="refresh-diff"
          title={t("Refresh diff")}
          onClick={() => {
            seqRef.current += 1;
            setStatus('loading');
            setSelected(null);
            void controller
              .getGitDiff(bannerRoot ? { scope, root: bannerRoot } : { scope })
              .then((r) => {
                setDiff({ scope: String((r && r.scope) || scope), files: Array.isArray(r && r.files) ? r.files : [], truncated: !!(r && r.truncated) });
                setStatus('ready');
                setError('');
              })
              .catch((e: any) => {
                setStatus('error');
                setError(String((e && e.message) || e));
              });
          }}
        >
          <RefreshIcon size={14} />
        </button>
      </div>
      <div className="diff-summary" data-diff-summary>
        {status === 'loading' ? (
          <>
            <span className="spinner small" /> {t("loading diff…")}</>
        ) : status === 'error' ? (
          <span className="error-text">{t("Diff failed:")} {error}</span>
        ) : (
          <>
            <ChangesIcon size={13} />
            <span>
              {files.length}  {tp(files.length, 'file', 'files')} · <span className="diff-stat-add">+{totals.add}</span>{' '}
              <span className="diff-stat-del">−{totals.del}</span>
            </span>
            {diff?.truncated ? <span className="muted">{t("· truncated")}</span> : null}
          </>
        )}
      </div>

      {notes.length > 0 ? (
        <div className="review-notes-panel" id="review-notes">
          <div className="review-notes-head">
            <button
              type="button"
              className="review-notes-title td-collapse-head"
              data-collapse-toggle="changes:notes"
              aria-expanded={notesOpen}
              title={notesOpen ? t('Collapse review notes') : t('Expand review notes')}
              onClick={toggleNotes}
            >
              <span className="collapse-chev" aria-hidden="true">
                {notesOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
              </span>
              <CommentIcon size={14} />  {t('Review notes ({n})', { n: notes.length })}
            </button>
            <div className="review-notes-actions">
              <button type="button" className="btn small" data-action="clear-notes" onClick={() => setNotes([])}>
                {t("Clear notes")}</button>
              <button
                type="button"
                className="btn small primary"
                data-action="send-review-notes"
                title={t("Format the notes as Markdown and put them in the composer")}
                onClick={() => controller.sendReviewNotes(notes)}
              >
                <SendIcon size={12} /> {t("Send review notes to agent")}</button>
            </div>
          </div>
          {notesOpen ? (
          <div className="review-note-list">
            {notes.map((n) => (
              <div className="review-note-card" key={n.id} data-review-note={n.id}>
                <div className="review-note-top">
                  <code>
                    {n.path}:{n.line}
                  </code>
                  <span className={`side-tag ${n.side}`}>({n.side})</span>
                  <span className="spacer" />
                  <button type="button" className="icon-btn" data-note-remove={n.id} title={t("Remove note")} onClick={() => removeNote(n.id)}>
                    <CloseIcon size={11} />
                  </button>
                </div>
                {n.quote ? <div className="review-note-quote">{n.quote}</div> : null}
                <div className="review-note-body">{n.body}</div>
              </div>
            ))}
          </div>
          ) : null}
        </div>
      ) : null}

      <div className="diff-files" id="diff-files">
        {status === 'ready' && files.length === 0 ? <div className="empty-note">{t(emptyText)}</div> : null}
        {files.map((file) => (
          <DiffFileCard
            key={file.path}
            file={file}
            collapsed={!!collapsed[file.path]}
            selected={selected}
            noteCounts={noteCounts}
            onToggle={onToggle}
            onSelect={onSelect}
          />
        ))}
        {selected ? (
          <div className="diff-note-editor" data-note-editor>
            <div className="diff-note-target">
              <CommentIcon size={13} />
              <span>
                {t("Note on")}<code>{selected.path}:{selected.line}</code>{' '}
                <span className="muted">({selected.side}  {t('side')})</span>
              </span>
            </div>
            {selected.text ? <div className="review-note-quote">{selected.text}</div> : null}
            <textarea
              ref={noteInputRef}
              data-note-input
              rows={2}
              value={draft}
              placeholder={t("What should the agent change here?  (Enter to add · Shift+Enter newline)")}
              spellCheck={false}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  saveNote();
                } else if (e.key === 'Escape') {
                  e.preventDefault();
                  setSelected(null);
                  setDraft('');
                }
              }}
            />
            <div className="diff-note-actions">
              <button type="button" className="btn small primary" data-note-save disabled={!draft.trim()} onClick={saveNote}>
                {t("Add note")}</button>
              <button
                type="button"
                className="btn small"
                data-note-cancel
                onClick={() => {
                  setSelected(null);
                  setDraft('');
                }}
              >
                {t("Cancel")}</button>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
});
