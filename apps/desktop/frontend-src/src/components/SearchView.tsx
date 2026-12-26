import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { useCollapsed } from '../collapse';
import { CollapsibleSection } from './Collapsible';
import { SearchIcon, FileIcon, CloseIcon, RefreshIcon, SparkleIcon, SymbolIcon, HistoryIcon, ChevronDownIcon, ChevronRightIcon } from '../icons';
import { symbolKindLabel } from './QuickOpen';
import type { SessionHit, SymbolHit } from '../types';
import { t, tp } from '../i18n';

interface MatchRow {
  path: string;
  line: number;
  col: number;
  preview: string;
}

type HitPart = { t: string; m: boolean };

function highlightParts(text: string, query: string, regex: boolean, caseSensitive: boolean): HitPart[] {
  const q = query.trim();
  if (!q) return [{ t: text, m: false }];
  try {
    const pattern = regex ? q : q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(pattern, caseSensitive ? 'g' : 'gi');
    const out: HitPart[] = [];
    let last = 0;
    let guard = 0;
    let m: RegExpExecArray | null;
    while ((m = re.exec(text)) && guard < 60) {
      guard++;
      if (m[0].length === 0) {
        re.lastIndex += 1;
        continue;
      }
      if (m.index > last) out.push({ t: text.slice(last, m.index), m: false });
      out.push({ t: m[0], m: true });
      last = m.index + m[0].length;
    }
    if (last < text.length) out.push({ t: text.slice(last), m: false });
    return out.length ? out : [{ t: text, m: false }];
  } catch {
    return [{ t: text, m: false }];
  }
}

const Highlight = memo(function Highlight({
  text,
  query,
  regex,
  caseSensitive,
}: {
  text: string;
  query: string;
  regex: boolean;
  caseSensitive: boolean;
}) {
  const parts = useMemo(() => highlightParts(text, query, regex, caseSensitive), [text, query, regex, caseSensitive]);
  if (parts.length === 1 && !parts[0].m) return <>{text}</>;
  return (
    <>
      {parts.map((p, i) => (p.m ? <mark key={i}>{p.t}</mark> : <span key={i}>{p.t}</span>))}
    </>
  );
});

// --- Symbols tab: workspace symbol search (Orca-style quick workspace symbols) ---

const SymbolsPanel = memo(function SymbolsPanel({ active }: { active: boolean }) {
  const [query, setQuery] = useState('');
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const [symbols, setSymbols] = useState<SymbolHit[]>([]);
  const [error, setError] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const seqRef = useRef(0);

  useEffect(() => {
    if (active) inputRef.current?.focus();
  }, [active]);

  useEffect(() => {
    const q = query.trim();
    const seq = ++seqRef.current;
    if (q.length < 2) {
      setStatus('idle');
      setSymbols([]);
      setError('');
      return;
    }
    setStatus('loading');
    const timer = setTimeout(async () => {
      try {
        const r = await controller.searchSymbols({ query: q, limit: 80 });
        if (seq !== seqRef.current) return;
        const raw: any[] = r && Array.isArray(r.symbols) ? r.symbols : [];
        setSymbols(
          raw
            .map((s) => ({
              name: String(s.name || ''),
              kind: String(s.kind || 'symbol'),
              path: String(s.path || ''),
              line: Number(s.line) || 0,
              col: Number(s.col) || 0,
            }))
            .filter((s) => s.name && s.path),
        );
        setError('');
        setStatus('ready');
      } catch (e: any) {
        if (seq !== seqRef.current) return;
        setStatus('error');
        setError(String((e && e.message) || e));
        setSymbols([]);
      }
    }, 150);
    return () => clearTimeout(timer);
  }, [query]);

  return (
    <div className="search-tab-body" data-search-panel="symbols">
      <div className="search-box">
        <SymbolIcon size={15} />
        <input
          id="symbol-search-input"
          ref={inputRef}
          data-symbol-search-input
          value={query}
          placeholder={t("Search workspace symbols…")}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              e.preventDefault();
              controller.openQuickOpen(true, 'symbols');
            }
          }}
        />
        {query ? (
          <button className="icon-btn" data-action="clear-symbol-search" title={t("Clear")} onClick={() => { setQuery(''); inputRef.current?.focus(); }}>
            <CloseIcon size={12} />
          </button>
        ) : null}
      </div>
      <div className="search-status" data-symbol-status>
        {status === 'loading' ? (
          <>
            <span className="spinner small" /> {t("searching symbols…")}</>
        ) : status === 'error' ? (
          <span className="error-text">{error}</span>
        ) : status === 'ready' ? (
          <>{tp(symbols.length, '{n} symbol', '{n} symbols')}</>
        ) : (
          <span className="muted">{t("Type at least 2 characters · functions, classes, structs, consts…")}</span>
        )}
      </div>
      <CollapsibleSection id="search-symbols-section" title={t("Symbols")} badge={symbols.length} className="search-collapsible" headClassName="search-collapse-head">
      <div className="search-results" id="symbol-results">
        {status === 'ready' && symbols.length === 0 && !error ? <div className="empty-note">{t('No symbols match “{query}”.', { query: query.trim() })}</div> : null}
        {symbols.map((s) => (
          <button
            key={`${s.path}:${s.line}:${s.name}`}
            className="symbol-row"
            data-symbol-row={s.name}
            data-symbol-kind={s.kind}
            title={t('Go to {kind} {name} — {path}:{line}:{col}', { kind: s.kind, name: s.name, path: s.path, line: s.line, col: s.col })}
            onClick={() => void controller.openProblem(s.path, s.line, Math.max(0, s.col - 1))}
          >
            <span className={`sym-kind kind-${s.kind}`}>{symbolKindLabel(s.kind)}</span>
            <span className="symbol-name">{s.name}</span>
            <span className="symbol-loc">
              {s.path}:{s.line}
            </span>
          </button>
        ))}
      </div>
      </CollapsibleSection>
    </div>
  );
});

// --- Sessions tab: search across past session transcripts ---------------------

const SessionsSearchPanel = memo(function SessionsSearchPanel({ active }: { active: boolean }) {
  const connecting = useStore((s) => s.ui.connecting);
  const [query, setQuery] = useState('');
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const [hits, setHits] = useState<SessionHit[]>([]);
  const [error, setError] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const seqRef = useRef(0);

  useEffect(() => {
    if (active) inputRef.current?.focus();
  }, [active]);

  useEffect(() => {
    const q = query.trim();
    const seq = ++seqRef.current;
    if (!q) {
      setStatus('idle');
      setHits([]);
      setError('');
      return;
    }
    setStatus('loading');
    const timer = setTimeout(async () => {
      try {
        const r = await controller.sessionsSearch({ query: q, limit: 60 });
        if (seq !== seqRef.current) return;
        const raw: any[] = r && Array.isArray(r.hits) ? r.hits : [];
        setHits(
          raw.map((h) => ({
            session_id: String(h.session_id || ''),
            seq: Number(h.seq) || 0,
            kind: String(h.kind || 'other'),
            snippet: String(h.snippet || ''),
          })),
        );
        setError('');
        setStatus('ready');
      } catch (e: any) {
        if (seq !== seqRef.current) return;
        setStatus('error');
        setError(String((e && e.message) || e));
        setHits([]);
      }
    }, 180);
    return () => clearTimeout(timer);
  }, [query]);

  const kindLabel = (k: string) => (k === 'user' ? t('user') : k === 'assistant' ? t('reply') : k === 'tool' ? t('tool') : t('other'));

  return (
    <div className="search-tab-body" data-search-panel="sessions">
      <div className="search-box">
        <HistoryIcon size={15} />
        <input
          id="session-search-input"
          ref={inputRef}
          data-session-search-input
          value={query}
          placeholder={t("Search past sessions…")}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setQuery(e.target.value)}
        />
        {query ? (
          <button className="icon-btn" data-action="clear-session-search" title={t("Clear")} onClick={() => { setQuery(''); inputRef.current?.focus(); }}>
            <CloseIcon size={12} />
          </button>
        ) : null}
      </div>
      <div className="search-status" data-session-status>
        {status === 'loading' ? (
          <>
            <span className="spinner small" /> {t("searching sessions…")}</>
        ) : status === 'error' ? (
          <span className="error-text">{error}</span>
        ) : status === 'ready' ? (
          <>
            {tp(hits.length, '{n} hit', '{n} hits')} {t("· click to resume that session")}</>
        ) : (
          <span className="muted">{t("Search prompts, replies and tool output in past sessions")}</span>
        )}
      </div>
      <CollapsibleSection id="search-sessions-section" title={t("Sessions")} badge={hits.length} className="search-collapsible" headClassName="search-collapse-head">
      <div className="search-results" id="session-search-results">
        {status === 'ready' && hits.length === 0 && !error ? <div className="empty-note">{t('No session hits for “{query}”.', { query: query.trim() })}</div> : null}
        {hits.map((h, i) => (
          <button
            key={`${h.session_id}:${h.seq}:${i}`}
            className="session-hit"
            data-session-hit={h.session_id}
            data-session-seq={h.seq}
            data-session-kind={h.kind}
            disabled={connecting}
            title={t('Resume session {session} (event seq {seq})', { session: h.session_id, seq: h.seq })}
            onClick={() => void controller.resumeSessionHit(h.session_id)}
          >
            <span className={`hit-kind kind-${h.kind}`}>{kindLabel(h.kind)}</span>
            <span className="hit-body">
              <span className="hit-meta">
                <span className="mono">{h.session_id.slice(0, 16)}</span>  {t("· seq")} {h.seq}
              </span>
              <span className="hit-snippet">
                <Highlight text={h.snippet} query={query} regex={false} caseSensitive={false} />
              </span>
            </span>
          </button>
        ))}
      </div>
      </CollapsibleSection>
    </div>
  );
});

const SearchFileGroup = memo(function SearchFileGroup({
  path,
  rows,
  query,
  regex,
  caseSensitive,
}: {
  path: string;
  rows: MatchRow[];
  query: string;
  regex: boolean;
  caseSensitive: boolean;
}) {
  const [open, toggle] = useCollapsed(`search-file:${path}`);
  return (
    <div className={`search-group${open ? '' : ' collapsed'}`} data-collapsible={`search-file:${path}`}>
      <button
        type="button"
        className="search-file-head collapse-toggle-like"
        data-collapse-toggle={`search-file:${path}`}
        aria-expanded={open}
        title={open ? t('Collapse {path}', { path }) : t('Expand {path}', { path })}
        onClick={toggle}
      >
        <span className="collapse-chev" aria-hidden="true">
          {open ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
        </span>
        <FileIcon size={14} />
        <span className="search-file-name">{path.split('/').pop()}</span>
        <span className="search-file-path">{path}</span>
        <span className="search-count">{rows.length}</span>
      </button>
      {open
        ? rows.map((m, i) => (
            <button
              key={`${m.line}:${m.col}:${i}`}
              className="search-row"
              data-search-row={path}
              data-search-line={m.line}
              data-search-col={m.col}
              title={t('Open {path} at line {line}, column {col}', { path, line: m.line, col: m.col })}
              onClick={() => void controller.openProblem(m.path, m.line, Math.max(0, m.col - 1))}
            >
              <span className="search-loc">
                {m.line}:{m.col}
              </span>
              <span className="search-preview">
                <Highlight text={m.preview} query={query} regex={regex} caseSensitive={caseSensitive} />
              </span>
            </button>
          ))
        : null}
    </div>
  );
});

/** Sidebar "Search" view: Find in Files (Ctrl+Shift+F) + Symbols + Sessions tabs. */
export const SearchView = memo(function SearchView() {
  const focusNonce = useStore((s) => s.ui.searchFocusNonce);
  const indexed = useStore((s) => s.ui.searchIndexed);
  const [tab, setTab] = useState<'content' | 'symbols' | 'sessions'>('content');
  const [query, setQuery] = useState('');
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [regex, setRegex] = useState(false);
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const [matches, setMatches] = useState<MatchRow[]>([]);
  const [truncated, setTruncated] = useState(false);
  const [filesScanned, setFilesScanned] = useState(0);
  const [error, setError] = useState('');
  const inputRef = useRef<HTMLInputElement>(null);
  const seqRef = useRef(0);

  useEffect(() => {
    setTab('content');
    inputRef.current?.focus();
  }, [focusNonce]);

  useEffect(() => {
    if (indexed == null) void controller.refreshSearchIndex();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const run = async (q: string, cs: boolean, rx: boolean) => {
    const seq = ++seqRef.current;
    if (!q.trim()) {
      setStatus('ready');
      setMatches([]);
      setTruncated(false);
      setError('');
      return;
    }
    setStatus('loading');
    setError('');
    try {
      const r = await controller.searchContent({ query: q, case_sensitive: cs, regex: rx, max_results: 200 });
      if (seq !== seqRef.current) return;
      setMatches(r.matches || []);
      setTruncated(!!r.truncated);
      setFilesScanned(Number(r.files_scanned) || 0);
      setStatus('ready');
    } catch (e: any) {
      if (seq !== seqRef.current) return;
      setStatus('error');
      setError(String((e && e.message) || e));
      setMatches([]);
    }
  };

  useEffect(() => {
    if (tab !== 'content') return;
    const timer = setTimeout(() => {
      void run(query, caseSensitive, regex);
    }, query ? 160 : 0);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, caseSensitive, regex, tab]);

  const groups = useMemo(() => {
    const map = new Map<string, MatchRow[]>();
    for (const m of matches) {
      const arr = map.get(m.path);
      if (arr) arr.push(m);
      else map.set(m.path, [m]);
    }
    return [...map.entries()];
  }, [matches]);

  return (
    <div className="search-view" id="search-view">
      <div className="search-tabs" role="tablist" aria-label={t("Search mode")}>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'content'}
          className={`stab${tab === 'content' ? ' active' : ''}`}
          data-search-tab="content"
          onClick={() => setTab('content')}
        >
          {t("Files")}</button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'symbols'}
          className={`stab${tab === 'symbols' ? ' active' : ''}`}
          data-search-tab="symbols"
          onClick={() => setTab('symbols')}
        >
          {t("Symbols")}</button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'sessions'}
          className={`stab${tab === 'sessions' ? ' active' : ''}`}
          data-search-tab="sessions"
          onClick={() => setTab('sessions')}
        >
          {t("Sessions")}</button>
      </div>

      {tab === 'symbols' ? <SymbolsPanel active={tab === 'symbols'} /> : null}
      {tab === 'sessions' ? <SessionsSearchPanel active={tab === 'sessions'} /> : null}

      {tab === 'content' ? (
        <>
          <div className="search-box">
            <SearchIcon size={15} />
            <input
              id="search-input"
              ref={inputRef}
              data-search-input
              value={query}
              placeholder={t("Find in files…")}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') void run(query, caseSensitive, regex);
                if (e.key === 'Escape') {
                  e.preventDefault();
                  controller.openQuickOpen(true);
                }
              }}
            />
            {query ? (
              <button className="icon-btn" data-action="clear-search" title={t("Clear")} onClick={() => { setQuery(''); inputRef.current?.focus(); }}>
                <CloseIcon size={12} />
              </button>
            ) : null}
          </div>
          <div className="search-opts">
            <button
              className={`opt-toggle${caseSensitive ? ' on' : ''}`}
              data-toggle="case"
              aria-pressed={caseSensitive}
              title={t("Match case")}
              onClick={() => setCaseSensitive((v) => !v)}
            >
              {t("Aa")}</button>
            <button
              className={`opt-toggle${regex ? ' on' : ''}`}
              data-toggle="regex"
              aria-pressed={regex}
              title={t("Use regular expression")}
              onClick={() => setRegex((v) => !v)}
            >
              .*
            </button>
            <span className="spacer" />
            <span className="index-status" data-index-status title={t("Workspace files in the fast search index")}>
              {indexed == null ? t('indexing…') : tp(indexed, 'indexed {n} file', 'indexed {n} files')}
            </span>
          </div>
          <button className="quickopen-entry" data-action="quick-open" onClick={() => controller.openQuickOpen(true)}>
            <SparkleIcon size={14} />
            <span>{t("Quick Open files by name")}</span>
            <kbd>{t("Ctrl+P")}</kbd>
          </button>
          <div className="search-status" data-search-status>
            {status === 'loading' ? (
              <>
                <span className="spinner small" /> {t("searching…")}</>
            ) : status === 'error' ? (
              <span className="error-text">{error}</span>
            ) : status === 'ready' && query.trim() ? (
              <>
                {tp(matches.length, '{n} match', '{n} matches')} {t("in")} {tp(groups.length, '{n} file', '{n} files')}
                {filesScanned ? t(' · scanned {count}', { count: filesScanned }) : ''}
                {truncated ? t(' · truncated (showing first 200)') : ''}
              </>
            ) : (
              <span className="muted">{t("Search across workspace text files")}</span>
            )}
          </div>
          <div className="search-results" id="search-results">
            {status === 'ready' && query.trim() && matches.length === 0 && !error ? (
              <div className="empty-note">{t('No matches for “{query}”.', { query: query.trim() })}</div>
            ) : null}
            {groups.map(([path, rows]) => (
              <SearchFileGroup key={path} path={path} rows={rows} query={query} regex={regex} caseSensitive={caseSensitive} />
            ))}
          </div>
        </>
      ) : null}
    </div>
  );
});
