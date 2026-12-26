import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { SearchIcon, FileIcon, CloseIcon, SymbolIcon } from '../icons';
import type { SymbolHit } from '../types';
import { t, tp } from '../i18n';

interface FileHit {
  path: string;
  score?: number;
}

type Row = { kind: 'file'; file: FileHit } | { kind: 'symbol'; sym: SymbolHit };

export function matchedIndices(path: string, query: string): Set<number> {
  const out = new Set<number>();
  const q = query.toLowerCase();
  if (!q) return out;
  const t = path.toLowerCase();
  let qi = 0;
  for (let ti = 0; ti < t.length && qi < q.length; ti++) {
    if (t[ti] === q[qi]) {
      out.add(ti);
      qi++;
    }
  }
  return qi === q.length ? out : new Set<number>();
}

const FuzzyPath = memo(function FuzzyPath({ path, query }: { path: string; query: string }) {
  const idx = useMemo(() => matchedIndices(path, query), [path, query]);
  if (idx.size === 0) return <span className="qo-path">{path}</span>;
  const chars = path.split('');
  return (
    <span className="qo-path">
      {chars.map((c, i) => (idx.has(i) ? <mark key={i} className="qo-match">{c}</mark> : <span key={i}>{c}</span>))}
    </span>
  );
});

export function symbolKindLabel(kind: string): string {
  switch (kind) {
    case 'function':
    case 'method':
      return 'fn';
    case 'class':
      return 'cls';
    case 'struct':
      return 'str';
    case 'enum':
      return 'enm';
    case 'trait':
      return 'trt';
    case 'interface':
      return 'int';
    case 'type':
      return 'typ';
    case 'const':
    case 'static':
      return 'cst';
    case 'macro':
      return 'mac';
    case 'module':
    case 'namespace':
      return 'mod';
    case 'heading':
      return 'h';
    default:
      return (kind || 'sym').slice(0, 3);
  }
}

/** Shared palette state: files + workspace symbols (Orca-inspired). */
export function useQuickOpenSearch(mode: 'files' | 'symbols', q: string) {
  const trimmed = q.trim();
  const atPrefix = trimmed.startsWith('@');
  const symbolsOnly = mode === 'symbols' || atPrefix;
  const stripped = atPrefix ? trimmed.slice(1).trim() : trimmed;
  const wantsFiles = !symbolsOnly;
  const minSymbolChars = symbolsOnly ? 1 : 2;
  const wantsSymbols = stripped.length >= minSymbolChars;

  const [files, setFiles] = useState<FileHit[]>([]);
  const [symbols, setSymbols] = useState<SymbolHit[]>([]);
  const [filesLoading, setFilesLoading] = useState(false);
  const [symbolsLoading, setSymbolsLoading] = useState(false);
  const [indexed, setIndexed] = useState<number | null>(store.getState().ui.searchIndexed);
  const [fileError, setFileError] = useState('');
  const [symbolError, setSymbolError] = useState('');
  const fileSeq = useRef(0);
  const symbolSeq = useRef(0);

  useEffect(() => {
    const seq = ++fileSeq.current;
    if (!wantsFiles) {
      setFiles([]);
      setFileError('');
      setFilesLoading(false);
      return;
    }
    setFilesLoading(true);
    const timer = setTimeout(async () => {
      try {
        const r = await controller.searchFiles({ query: trimmed, limit: 80 });
        if (seq !== fileSeq.current) return;
        const raw: any[] = r && Array.isArray(r.files) ? r.files : [];
        setFiles(
          raw
            .map((f) => (typeof f === 'string' ? { path: f } : { path: String(f.path || ''), score: f.score }))
            .filter((f) => f.path),
        );
        if (r && typeof r.indexed === 'number') setIndexed(r.indexed);
        setFileError('');
      } catch (e: any) {
        if (seq !== fileSeq.current) return;
        setFileError(String((e && e.message) || e));
        setFiles([]);
      } finally {
        if (seq === fileSeq.current) setFilesLoading(false);
      }
    }, 45);
    return () => clearTimeout(timer);
  }, [trimmed, wantsFiles]);

  useEffect(() => {
    const seq = ++symbolSeq.current;
    if (!wantsSymbols) {
      setSymbols([]);
      setSymbolError('');
      setSymbolsLoading(false);
      return;
    }
    setSymbolsLoading(true);
    const timer = setTimeout(async () => {
      try {
        const r = await controller.searchSymbols({ query: stripped, limit: 40 });
        if (seq !== symbolSeq.current) return;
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
        setSymbolError('');
      } catch (e: any) {
        if (seq !== symbolSeq.current) return;
        setSymbolError(String((e && e.message) || e));
        setSymbols([]);
      } finally {
        if (seq === symbolSeq.current) setSymbolsLoading(false);
      }
    }, 120);
    return () => clearTimeout(timer);
  }, [stripped, wantsSymbols]);

  return {
    symbolsOnly,
    stripped,
    wantsFiles,
    wantsSymbols,
    minSymbolChars,
    files,
    symbols,
    indexed,
    loading: filesLoading || symbolsLoading,
    error: fileError || symbolError,
  };
}

const QuickOpenInner = memo(function QuickOpenInner() {
  const mode = store.getState().ui.quickOpenMode;
  const [q, setQ] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  const { symbolsOnly, stripped, wantsFiles, wantsSymbols, minSymbolChars, files, symbols, indexed, loading, error } =
    useQuickOpenSearch(mode, q);

  useEffect(() => {
    inputRef.current?.focus();
    const prev = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    return () => {
      document.body.style.overflow = prev;
    };
  }, []);

  const rows: Row[] = useMemo(() => {
    const out: Row[] = [];
    if (wantsFiles) for (const f of files) out.push({ kind: 'file', file: f });
    if (wantsSymbols) for (const s of symbols) out.push({ kind: 'symbol', sym: s });
    return out;
  }, [wantsFiles, files, wantsSymbols, symbols]);

  useEffect(() => {
    setActive(0);
  }, [rows.length, q, mode]);

  useEffect(() => {
    const el = listRef.current?.querySelector<HTMLElement>('.qo-row.active');
    if (el && typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'nearest' });
  }, [active, rows.length]);

  const close = () => controller.openQuickOpen(false);
  const pickFile = (path: string | undefined) => {
    if (!path) return;
    close();
    void controller.openFile(path);
  };
  const pickSymbol = (sym: SymbolHit | undefined) => {
    if (!sym) return;
    close();
    void controller.openProblem(sym.path, sym.line, Math.max(0, sym.col - 1));
  };
  const pickRow = (row: Row | undefined) => {
    if (!row) return;
    if (row.kind === 'file') pickFile(row.file.path);
    else pickSymbol(row.sym);
  };

  const showSectionHeads = wantsFiles && wantsSymbols && files.length > 0 && symbols.length > 0;
  const nothing = !loading && rows.length === 0;
  const placeholder =
    symbolsOnly
      ? t('Search workspace symbols… (e.g. add, Login, parse)')
      : mode === 'symbols'
        ? t('Search workspace symbols…')
        : t('Search files by name…  (type @ to search symbols)');

  const renderRow = (row: Row, i: number) => {
    if (row.kind === 'file') {
      return (
        <button
          key={`f:${row.file.path}`}
          className={`qo-row${i === active ? ' active' : ''}`}
          data-quick-file={row.file.path}
          onMouseEnter={() => setActive(i)}
          onClick={() => pickFile(row.file.path)}
        >
          <span className="qo-ico">
            <FileIcon size={15} />
          </span>
          <FuzzyPath path={row.file.path} query={stripped} />
        </button>
      );
    }
    const s = row.sym;
    const label = symbolKindLabel(s.kind);
    return (
      <button
        key={`s:${s.path}:${s.line}:${s.name}`}
        className={`qo-row qo-symbol${i === active ? ' active' : ''}`}
        data-quick-symbol={s.name}
        data-symbol-kind={s.kind}
        title={`${s.kind} ${s.name} — ${s.path}:${s.line}:${s.col}`}
        onMouseEnter={() => setActive(i)}
        onClick={() => pickSymbol(s)}
      >
        <span className={`qo-kind kind-${s.kind}`}>{label}</span>
        <span className="qo-sym-name">
          <FuzzyPath path={s.name} query={stripped} />
        </span>
        <span className="qo-sym-loc">
          {s.path}:{s.line}
        </span>
      </button>
    );
  };

  let cursor = -1;
  const filesRows = wantsFiles ? files.map((f) => ({ kind: 'file', file: f } as Row)) : [];
  const symRows = wantsSymbols ? symbols.map((s) => ({ kind: 'symbol', sym: s } as Row)) : [];

  return (
    <div className="modal-backdrop qo-backdrop" onClick={close}>
      <div
        className="qo-palette"
        id="quick-open"
        data-qo-mode={symbolsOnly ? 'symbols' : 'files'}
        role="dialog"
        aria-modal="true"
        aria-label={t("Quick Open")}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="qo-input-row">
          <SearchIcon size={17} />
          <input
            id="quick-open-input"
            data-quick-open-input
            ref={inputRef}
            value={q}
            placeholder={placeholder}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'ArrowDown') {
                e.preventDefault();
                setActive((a) => Math.min(rows.length - 1, a + 1));
              } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                setActive((a) => Math.max(0, a - 1));
              } else if (e.key === 'Enter') {
                e.preventDefault();
                pickRow(rows[active]);
              } else if (e.key === 'Escape') {
                e.preventDefault();
                close();
              }
            }}
          />
          <button className="icon-btn" title={t("Close")} onClick={close}>
            <CloseIcon size={14} />
          </button>
        </div>
        <div className="qo-results" ref={listRef} id="quick-open-results">
          {error ? <div className="error-note">{error}</div> : null}
          {symbolsOnly && !wantsSymbols ? (
            <div className="qo-empty">{tp(minSymbolChars, 'Type at least {n} character to search workspace symbols.', 'Type at least {n} characters to search workspace symbols.')}</div>
          ) : null}
          {symbolsOnly && wantsSymbols && nothing ? (
            <div className="qo-empty">{t('No symbols match “{q}”.', { q: stripped })}</div>
          ) : null}
          {!symbolsOnly && nothing ? <div className="qo-empty">{t('No files or symbols match “{q}”.', { q: q.trim() })}</div> : null}
          {showSectionHeads ? (
            <div className="qo-section-head">
              {t("Files")}<span className="qo-count">{filesRows.length}</span>
            </div>
          ) : null}
          {filesRows.map((r) => {
            cursor += 1;
            return renderRow(r, cursor);
          })}
          {showSectionHeads ? (
            <div className="qo-section-head">
              <SymbolIcon size={12} />  {t("Symbols")} <span className="qo-count">{symRows.length}</span>
            </div>
          ) : null}
          {symRows.map((r) => {
            cursor += 1;
            return renderRow(r, cursor);
          })}
        </div>
        <div className="qo-foot">
          <span data-qo-indexed>
            {loading && rows.length === 0
              ? t('searching…')
              : indexed == null
                ? t('indexing…')
                : symbolsOnly
                  ? tp(symRows.length, '{n} symbol', '{n} symbols')
                  : symRows.length
                    ? t('indexed {files} files · {symbols} symbols', { files: indexed, symbols: symRows.length })
                    : t('indexed {files} files', { files: indexed })}
          </span>
          <span className="qo-hints">
            <kbd>↑</kbd>
            <kbd>↓</kbd>  {t("navigate ·")} <kbd>{t("Enter")}</kbd>  {t("open ·")} <kbd>{t("Esc")}</kbd>  {t("close ·")} <kbd>@</kbd> {t("symbols")}</span>
        </div>
      </div>
    </div>
  );
});

export function QuickOpen() {
  const open = useStore((s) => s.ui.quickOpenOpen);
  if (!open) return null;
  return <QuickOpenInner />;
}
