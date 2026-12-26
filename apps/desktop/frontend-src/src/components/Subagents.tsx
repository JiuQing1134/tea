import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useStore } from '../store';
import { fmtDuration, fmtTokens } from '../logic';
import { t, tp } from '../i18n';
import { BranchIcon, ChevronRightIcon, CloseIcon } from '../icons';
import type { SubagentInfo } from '../types';

function statusTone(status: string): 'run' | 'ok' | 'bad' | 'idle' {
  if (status === 'running') return 'run';
  if (status === 'finished' || status === 'max_steps') return 'ok';
  if (status === 'idle' || status === '') return 'idle';
  return 'bad';
}

function subStatusText(s: SubagentInfo): string {
  return t(s.status || 'running');
}

function subTokens(s: SubagentInfo): string {
  const inp = (Number(s.input_tokens) || 0) + (Number(s.cache_read_tokens) || 0) + (Number(s.cache_creation_tokens) || 0);
  const out = Number(s.output_tokens) || 0;
  if (inp + out <= 0) return '';
  return t('in {n}', { n: fmtTokens(inp) }) + ' · ' + t('out {n}', { n: fmtTokens(out) });
}

const SubagentDetail = memo(function SubagentDetail({ sub, onBack }: { sub: SubagentInfo; onBack: () => void }) {
  const running = sub.status === 'running';
  const shown = (sub.events || []).slice(-80);
  return (
    <div className="sub-detail" data-subagent-detail={sub.call_id}>
      <div className="sub-detail-head">
        <button type="button" className="link sub-back" data-action="subagent-back" onClick={onBack}>
          {t('Back')}
        </button>
        <span className={`sub-status tone-${statusTone(sub.status)}`}>
          {running ? <span className="spinner small" /> : null}
          {subStatusText(sub)}
        </span>
      </div>
      <div className="sub-detail-task">{sub.task || t('(no prompt recorded)')}</div>
      <div className="sub-detail-meta">
        {sub.model ? <span className="sub-meta-chip">{sub.model}</span> : null}
        {sub.steps !== undefined ? <span>{t('Steps')}: {sub.steps}</span> : null}
        {sub.duration_ms ? <span>{fmtDuration(sub.duration_ms)}</span> : null}
        {sub.read_only ? <span>{t('read-only')}</span> : null}
        {subTokens(sub) ? <span>{subTokens(sub)}</span> : null}
      </div>
      <div className="sub-detail-section">{t('Live events')}</div>
      {shown.length ? (
        <div className="sub-events">
          {shown.map((ev, i) => (
            <div className="sub-event" key={i} data-event-type={ev.kind}>
              <span className="sub-event-seq">#{ev.seq}</span>
              <span className="sub-event-type">{ev.kind}</span>
              <span className="sub-event-sum">{ev.summary}</span>
            </div>
          ))}
        </div>
      ) : (
        <div className="empty-note small">{running ? t('Waiting for events…') : t('No events recorded.')}</div>
      )}
      {sub.events_file ? (
        <div className="sub-detail-file" title={sub.events_file}>
          {sub.events_file}
        </div>
      ) : null}
    </div>
  );
});

const SubagentsPopover = memo(function SubagentsPopover({ onClose }: { onClose: () => void }) {
  const subs = useStore((s) => s.app.subagents);
  const [sel, setSel] = useState<string | null>(null);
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

  const ordered = useMemo(() => [...subs].reverse(), [subs]);
  const current = sel ? subs.find((s) => s.call_id === sel) || null : null;

  return (
    <div className="sub-pop" id="subagents-pop" data-popover="subagents" ref={ref}>
      {current ? (
        <SubagentDetail sub={current} onBack={() => setSel(null)} />
      ) : (
        <>
          <div className="ctx-pop-head">
            <span className="ctx-pop-title">{t('Subagents')}</span>
            <button type="button" className="icon-btn" data-action="subagents-pop-close" onClick={onClose} aria-label={t('Close')}>
              <CloseIcon size={13} />
            </button>
          </div>
          <div className="sub-list">
            {ordered.map((s) => (
              <button
                type="button"
                className="sub-row"
                key={s.call_id}
                data-subagent-id={s.call_id}
                data-subagent-status={s.status}
                onClick={() => setSel(s.call_id)}
              >
                <span className={`sub-ico tone-${statusTone(s.status)}`}>
                  {s.status === 'running' ? <span className="spinner small" /> : statusTone(s.status) === 'ok' ? '✓' : statusTone(s.status) === 'bad' ? '✕' : '·'}
                </span>
                <span className="sub-row-main">
                  <span className="sub-row-task">{s.task || t('(no prompt recorded)')}</span>
                  <span className="sub-row-meta">
                    {subStatusText(s)}
                    {s.steps !== undefined ? ` · ${t('Steps')}: ${s.steps}` : ''}
                    {s.duration_ms ? ` · ${fmtDuration(s.duration_ms)}` : ''}
                    {subTokens(s) ? ` · ${subTokens(s)}` : ''}
                  </span>
                </span>
                <ChevronRightIcon size={13} />
              </button>
            ))}
          </div>
        </>
      )}
    </div>
  );
});

/** Composer toolbar chip: appears only when the session has run at least one subagent. */
export function SubagentsChip() {
  const subs = useStore((s) => s.app.subagents);
  const [open, setOpen] = useState(false);
  if (!subs || subs.length === 0) return null;
  const running = subs.filter((s) => s.status === 'running').length;
  const label = tp(subs.length, '{n} subagent', '{n} subagents');
  return (
    <span className="composer-toolbar-item">
      <button
        type="button"
        className={`tb-chip sub-chip${open ? ' active' : ''}${running ? ' running' : ''}`}
        data-action="subagents-chip"
        data-subagents-running={running}
        data-subagents-total={subs.length}
        title={t('Subagents')}
        onClick={() => setOpen((v) => !v)}
      >
        {running ? <span className="spinner small" /> : <BranchIcon size={13} />}
        <span>{label}</span>
      </button>
      {open ? <SubagentsPopover onClose={() => setOpen(false)} /> : null}
    </span>
  );
}
