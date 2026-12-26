import { memo, useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { fmtBytes, breakpointLinesForFile, sourcePathMatches } from '../logic';
import type { FileState } from '../types';
import { t } from '../i18n';

function jumpTextarea(ta: HTMLTextAreaElement, line: number, col: number): void {
  const text = ta.value;
  const lines = text.split('\n');
  const target = Math.max(1, Math.min(lines.length, Number(line) || 1));
  let offset = 0;
  for (let i = 0; i < target - 1; i++) offset += lines[i].length + 1;
  const lineLen = lines[target - 1].length;
  const colOff = Math.max(0, Math.min(lineLen, Number(col) || 0));
  const start = offset + colOff;
  const lineHeight = parseFloat(getComputedStyle(ta).lineHeight) || 20;
  ta.scrollTop = Math.max(0, (target - 5) * lineHeight);
  ta.focus();
  ta.setSelectionRange(start, Math.min(text.length, start + 1));
}

const FileEditor = memo(function FileEditor({ path, f }: { path: string; f: FileState }) {
  const cmRef = useRef<HTMLDivElement>(null);
  const taRef = useRef<HTMLTextAreaElement>(null);
  const [cmReady, setCmReady] = useState(false);
  const [cmTick, setCmTick] = useState(0);
  const [taValue, setTaValue] = useState(() => controller.getDraft(path) ?? f.content ?? '');
  const pendingJump = useStore((s) => s.ui.pendingJump);
  const dbgBreakpoints = useStore((s) => s.ui.debug.breakpoints);
  const dbgStopped = useStore((s) => s.ui.debug.stopped);
  const dbgStatus = useStore((s) => s.ui.debug.status);

  // Reset the textarea fallback when a file is saved/reloaded (nonce changes).
  useEffect(() => {
    setTaValue(controller.getDraft(path) ?? f.content ?? '');
  }, [path, f.nonce, f.content]);

  // Mount CodeMirror 6 ONLY while this file tab is mounted (destroyed on unmount / tab switch).
  useEffect(() => {
    const ext = (window as any).TesseraEditor;
    const el = cmRef.current;
    if (!ext || !el) return;
    ext.destroy();
    ext.mount(el, {
      path,
      doc: controller.getDraft(path) ?? f.content ?? '',
      readOnly: !!f.truncated,
      onChange(text: string) {
        controller.editorChange(path, text);
      },
      onSave() {
        const cur = store.getState().ui.files[path];
        if (cur && cur.dirty && !cur.truncated) void controller.saveActiveFile();
      },
      onToggleBreakpoint(line: number) {
        controller.debugToggleBreakpointAtLine(path, line);
      },
    });
    setCmReady(true);
    setCmTick((n) => n + 1);
    return () => {
      ext.destroy();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path, f.nonce, f.truncated]);

  // Gutter breakpoint dots + highlighted stopped line follow the Debug panel state.
  useEffect(() => {
    if (!cmReady) return;
    const ext = (window as any).TesseraEditor;
    if (!ext || typeof ext.setDebugMarks !== 'function') return;
    const lines = breakpointLinesForFile(dbgBreakpoints, path);
    const frame = dbgStopped && dbgStopped.frame;
    const stoppedLine =
      dbgStatus === 'stopped' && frame && frame.path && sourcePathMatches(path, frame.path) ? frame.line : null;
    try {
      ext.setDebugMarks({ breakpoints: lines, stoppedLine });
    } catch {
      /* best-effort decoration update */
    }
  }, [dbgBreakpoints, dbgStopped, dbgStatus, path, cmReady, cmTick]);

  // Jump to a problem location once the editor for this path is ready.
  useEffect(() => {
    const p = pendingJump;
    if (!p || p.path !== path) return;
    const ext = (window as any).TesseraEditor;
    if (ext) {
      if (!cmReady) return; // wait for the CodeMirror mount effect above
      let ok = false;
      try {
        ok = !!ext.jumpTo(p.line, p.col);
      } catch {
        ok = false;
      }
      controller.clearPendingJump(p.id);
      return;
    }
    if (taRef.current) {
      jumpTextarea(taRef.current, p.line, p.col);
      controller.clearPendingJump(p.id);
    }
  }, [pendingJump, path, cmReady, cmTick]);

  const dirty = !!f.dirty && !f.truncated;
  return (
    <div className="editor-shell">
      <div className="editor-head">
        <span className="path">{path}</span>
        <span className={`pill ${f.dirty ? 'warn' : ''}`}>{f.dirty ? t('modified') : t('saved')}</span>
        <span className="hint">
          {fmtBytes((f.content || '').length)}
          {f.truncated ? ' · ' + t('truncated read, editing disabled') : ''}
        </span>
        <span className="spacer" />
        <button className="btn small primary" data-action="save-file" disabled={!dirty} onClick={() => void controller.saveActiveFile()}>
          {t("Save")}<kbd>{t("Ctrl+S")}</kbd>
        </button>
      </div>
      <textarea
        id="editor-textarea"
        ref={taRef}
        className="editor-area"
        spellCheck={false}
        wrap="off"
        readOnly={!!f.truncated}
        hidden={cmReady}
        value={taValue}
        onChange={(e) => {
          const v = e.target.value;
          setTaValue(v);
          controller.editorChange(path, v);
        }}
      />
      <div id="editor-cm" ref={cmRef} className="editor-cm" hidden={!cmReady} />
    </div>
  );
});

function Table({ rows }: { rows: any[][] }) {
  return (
    <table className="office-table">
      <tbody>
        {(rows || []).map((row, ri) => (
          <tr key={ri}>
            {(row || []).map((c, ci) =>
              ri === 0 ? <th key={ci}>{String(c ?? '')}</th> : <td key={ci}>{String(c ?? '')}</td>,
            )}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

export const OfficePreview = memo(function OfficePreview({ view }: { view: any }) {
  const check = view.check || {};
  const problems: string[] = check.problems || [];
  const placeholders: string[] = check.unresolved_placeholders || [];
  const checkBanner =
    placeholders.length || problems.length ? (
      <div className="office-check bad">
        <b>{t("Office check: issues found")}</b>
        {placeholders.length ? (
          <div>
            {t("Unresolved placeholders:")}{' '}
            {placeholders.map((p, i) => (
              <code key={i}>{p}</code>
            ))}
          </div>
        ) : null}
        {problems.length ? (
          <ul>
            {problems.map((p, i) => (
              <li key={i}>{p}</li>
            ))}
          </ul>
        ) : null}
      </div>
    ) : (
      <div className="office-check ok">
        <b>{t("Structure check passed")}</b> {t("— ZIP safety, XML well-formedness and placeholder scan. (Structural preview; not a pixel-faithful Office render.)")}</div>
    );
  let body: ReactNode = null;
  if (view.kind === 'docx') {
    body = (
      <div className="office-page docx-page">
        {(view.paragraphs || []).map((p: string, i: number) => (
          <p key={i} className={i === 0 ? 'doc-title' : ''}>
            {p}
          </p>
        ))}
        {(view.tables || []).map((t: any[][], i: number) => (
          <Table key={i} rows={t} />
        ))}
      </div>
    );
  } else if (view.kind === 'pptx') {
    body = (
      <div className="slides">
        {(view.slides || []).map((slide: string[], i: number) => {
          const [title, ...rest] = slide || [];
          return (
            <div className="slide-card" key={i}>
              <div className="slide-no">{i + 1}</div>
              <div className="slide-canvas">
                <div className="slide-title">{title || t('Slide {n}', { n: i + 1 })}</div>
                {rest.length ? (
                  <ul>
                    {rest.map((b, j) => (
                      <li key={j}>{b}</li>
                    ))}
                  </ul>
                ) : null}
              </div>
            </div>
          );
        })}
      </div>
    );
  } else if (view.kind === 'xlsx') {
    body = (view.sheets || []).map((sh: any, i: number) => (
      <div className="sheet-card" key={i}>
        <div className="sheet-name">{sh.name || t('Sheet')}</div>
        <Table rows={sh.cells || []} />
      </div>
    ));
  }
  return (
    <>
      {checkBanner}
      {body}
    </>
  );
});

export function FileTab() {
  const tabs = useStore((s) => s.ui.tabs);
  const activeTab = useStore((s) => s.ui.activeTab);
  const files = useStore((s) => s.ui.files);
  const tab = tabs.find((t) => t.id === activeTab && t.kind === 'file');
  if (!tab || !tab.path) return null;
  const path = tab.path;
  const f = files[path];
  if (!f || f.status === 'loading') {
    return (
      <div className="editor-shell">
        <div className="editor-loading">
          <span className="spinner" />  {t("Loading")} {path}…
        </div>
      </div>
    );
  }
  if (f.status === 'error') {
    return (
      <div className="editor-shell">
        <div className="editor-error">
          <b>{t("Cannot open")} {path}</b>
          <pre>{f.error || t('unknown error')}</pre>
        </div>
      </div>
    );
  }
  if (f.office) {
    return (
      <div className="editor-shell">
        <div className="editor-head">
          <span className="path">{path}</span>
          <span className="pill">{f.office.kind}</span>
          <span className="spacer" />
          <span className="hint">{t("structural preview from tessera-office")}</span>
        </div>
        <div className="office-scroll">
          <OfficePreview view={f.office} />
        </div>
      </div>
    );
  }
  return <FileEditor key={path} path={path} f={f} />;
}
