import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { fmtTokens } from '../logic';
import { t } from '../i18n';
import { CloseIcon } from '../icons';
import type { ContextUsage } from '../types';

/** Ring + percentage + Claude-Code-style "Context usage" popover (exact total, estimated split). */

interface Cat {
  key: string;
  label: string;
  raw: number;
}

function computeCats(ctx: ContextUsage | null): { cats: Cat[]; total: number; rawSum: number } {
  const total = Math.max(0, Number(ctx?.reported_input_tokens) || 0);
  const e = (ctx && ctx.estimated) || {};
  const raw: Cat[] = [
    { key: 'system', label: 'System prompt', raw: (Number(e.system) || 0) + (Number(e.volatile) || 0) },
    { key: 'rules', label: 'Project rules', raw: Number(e.rules) || 0 },
    { key: 'memory', label: 'Memory files', raw: Number(e.memory) || 0 },
    { key: 'skills', label: 'Skills index', raw: Number(e.skills) || 0 },
    { key: 'tools', label: 'Built-in tools', raw: Number(e.tools_builtin) || 0 },
    { key: 'mcp', label: 'MCP tools', raw: Number(e.tools_mcp) || 0 },
    { key: 'messages', label: 'Messages', raw: Number(e.messages) || 0 },
  ];
  const rawSum = raw.reduce((a, c) => a + c.raw, 0);
  // Scale the raw estimator split so the categories sum to the exact provider-reported total.
  let cats = raw;
  if (total > 0 && rawSum > 0) {
    cats = raw.map((c) => ({ ...c, raw: Math.round((c.raw * total) / rawSum) }));
    const diff = total - cats.reduce((a, c) => a + c.raw, 0);
    if (diff !== 0) {
      let idx = 0;
      for (let i = 1; i < cats.length; i++) if (cats[i].raw > cats[idx].raw) idx = i;
      cats = cats.map((c, i) => (i === idx ? { ...c, raw: Math.max(0, c.raw + diff) } : c));
    }
  } else if (total > 0) {
    cats = [{ key: 'messages', label: 'Messages', raw: total }];
  }
  return { cats, total, rawSum };
}

const ContextPopover = memo(function ContextPopover({ onClose }: { onClose: () => void }) {
  const ctx = useStore((s) => s.app.context);
  const model = useStore((s) => s.app.modelName || s.ui.options.model || '');
  const [compacting, setCompacting] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      const el = ref.current;
      if (el && e.target instanceof Node && !el.closest('.composer-toolbar-item')?.contains(e.target)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [onClose]);

  const { cats, total } = useMemo(() => computeCats(ctx), [ctx]);
  const windowTokens = Number(ctx?.context_window) || 0;
  const pct = windowTokens > 0 ? Math.min(100, Math.round((total / windowTokens) * 100)) : 0;
  const buffer = windowTokens > 0 ? Math.max(0, (Number(ctx?.reserve_tokens) || 0) + (Number(ctx?.safety_tokens) || 0)) : 0;
  const free = windowTokens > 0 ? Math.max(0, windowTokens - total - buffer) : 0;
  const pctOf = (n: number) => (windowTokens > 0 ? Math.round((n / windowTokens) * 1000) / 10 : 0);

  return (
    <div className="ctx-pop" id="context-pop" data-popover="context-usage" ref={ref}>
      <div className="ctx-pop-head">
        <span className="ctx-pop-title">{t('Context usage')}</span>
        <span className="ctx-pop-head-actions">
          <button
            type="button"
            className="btn small ctx-compact-btn"
            data-action="context-compact"
            disabled={compacting}
            onClick={async () => {
              setCompacting(true);
              try {
                await controller.compactContext();
              } finally {
                setCompacting(false);
              }
            }}
          >
            {compacting ? t('Compacting…') : t('Compact now')}
          </button>
          <button type="button" className="icon-btn" data-action="context-pop-close" onClick={onClose} aria-label={t('Close')}>
            <CloseIcon size={13} />
          </button>
        </span>
      </div>
      {!ctx || total <= 0 ? (
        <div className="empty-note small">{t('No context usage yet — it appears after the first model call.')}</div>
      ) : (
        <>
          <div className="ctx-pop-sub">{model || '—'}</div>
          <div className="ctx-pop-total" data-context-total>
            {windowTokens > 0 ? t('{total} / {window} tokens ({pct}%)', { total: fmtTokens(total), window: fmtTokens(windowTokens), pct }) : t('{total} tokens · context window not set', { total: fmtTokens(total) })}
          </div>
          <div className="ctx-bar" aria-hidden="true">
            <span className="ctx-bar-used" style={{ width: `${pct}%` }} />
            {windowTokens > 0 ? <span className="ctx-bar-buffer" style={{ width: `${Math.min(100 - pct, (buffer / windowTokens) * 100)}%` }} /> : null}
          </div>
          <div className="ctx-table">
            <div className="ctx-row ctx-row-head">
              <span>{t('Category')}</span>
              <span>{t('Tokens')}</span>
              <span>%</span>
            </div>
            {cats.filter((c) => c.raw > 0).map((c) => (
              <div className="ctx-row" key={c.key} data-context-cat={c.key}>
                <span>{t(c.label)}</span>
                <span>{fmtTokens(c.raw)}</span>
                <span>{windowTokens > 0 ? pctOf(c.raw) + '%' : '—'}</span>
              </div>
            ))}
            {windowTokens > 0 ? (
              <>
                <div className="ctx-row ctx-row-free" data-context-cat="free">
                  <span>{t('Free space')}</span>
                  <span>{fmtTokens(free)}</span>
                  <span>{pctOf(free)}%</span>
                </div>
                <div className="ctx-row ctx-row-free" data-context-cat="buffer">
                  <span>{t('Autocompact buffer')}</span>
                  <span>{fmtTokens(buffer)}</span>
                  <span>{pctOf(buffer)}%</span>
                </div>
              </>
            ) : null}
          </div>
          <div className="ctx-pop-note">{t('Total prompt tokens come from the provider usage (exact); the category split is estimated.')}</div>
        </>
      )}
    </div>
  );
});

export function ContextChip() {
  const ctx = useStore((s) => s.app.context);
  const [open, setOpen] = useState(false);
  const total = Math.max(0, Number(ctx?.reported_input_tokens) || 0);
  const windowTokens = Number(ctx?.context_window) || 0;
  const pct = windowTokens > 0 ? Math.min(100, Math.round((total / windowTokens) * 100)) : null;
  const R = 7;
  const C = 2 * Math.PI * R;
  const dash = pct !== null ? (C * pct) / 100 : 0;
  const title = total > 0 ? t('{total} / {window} tokens ({pct}%)', { total: fmtTokens(total), window: windowTokens > 0 ? fmtTokens(windowTokens) : '—', pct: pct === null ? '—' : pct }) : t('Context usage');
  return (
    <span className="composer-toolbar-item">
      <button
        type="button"
        className={`tb-chip ctx-chip${open ? ' active' : ''}`}
        data-action="context-chip"
        data-context-pct={pct === null ? '' : pct}
        title={title}
        onClick={() => setOpen((v) => !v)}
      >
        <svg className="ctx-ring" viewBox="0 0 18 18" width="16" height="16" aria-hidden="true">
          <circle cx="9" cy="9" r={R} fill="none" stroke="currentColor" strokeOpacity="0.18" strokeWidth="2.4" />
          {pct !== null && pct > 0 ? (
            <circle
              cx="9"
              cy="9"
              r={R}
              fill="none"
              stroke="currentColor"
              strokeWidth="2.4"
              strokeLinecap="round"
              strokeDasharray={`${dash} ${C}`}
              transform="rotate(-90 9 9)"
            />
          ) : null}
        </svg>
        <span className="ctx-chip-label">{pct === null ? t('Context') : `${pct}%`}</span>
      </button>
      {open ? <ContextPopover onClose={() => setOpen(false)} /> : null}
    </span>
  );
}
