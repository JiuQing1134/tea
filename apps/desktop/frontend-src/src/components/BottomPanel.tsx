import { memo, useLayoutEffect, useMemo, useRef } from 'react';
import type { ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { CollapsibleSection } from './Collapsible';
import { eventSummary, fmtTime, prettyJson } from '../logic';
import type { LogEntry } from '../types';

function problemIcon(sev: string): string {
  return sev === 'error' ? '✕' : sev === 'warning' ? '▲' : sev === 'info' ? 'ℹ' : '·';
}

export const ProblemsPanel = memo(function ProblemsPanel() {
  const problems = useStore((s) => s.app.problems);
  const info = useStore((s) => s.app.problemInfo);
  const unavailable = useStore((s) => s.app.problemUnavailable);
  let head: ReactNode = null;
  if (info) {
    const bits: string[] = [`${info.source} · round ${info.round ?? '?'} · ${(info.files || []).length} file(s)`];
    if (info.note) bits.push(info.note);
    head = <div className="problems-info">{bits.join(' · ')}</div>;
  }
  if (!problems.length) {
    const msg = unavailable
      ? `Language server unavailable: ${unavailable}`
      : info
        ? 'No problems detected in the last diagnostics pass.'
        : 'No problems yet. Language-server diagnostics appear after the agent edits source files.';
    return (
      <div className="problems-panel" id="problems-panel">
        {head}
        <div className="empty-note">{msg}</div>
      </div>
    );
  }
  return (
    <div className="problems-panel" id="problems-panel">
      {head}
      <div className="problem-list">
        {problems.map((p) => {
          const loc = `${p.file}:${p.line}:${p.character + 1}`;
          return (
            <button
              key={`${p.seq}-${p.idx}`}
              className={`problem-row sev-${p.severity}`}
              data-problem-file={p.file}
              data-problem-line={p.line}
              data-problem-col={p.character}
              title={`Open ${p.file} at line ${p.line}`}
              onClick={() => void controller.openProblem(p.file, p.line, p.character)}
            >
              <span className="prob-ico">{problemIcon(p.severity)}</span>
              <span className="prob-body">
                <span className="prob-msg">{p.message}</span>
                <span className="prob-meta">
                  <span className="prob-loc">{loc}</span>
                  {p.code ? <span className="prob-code">{p.code}</span> : null}
                  {p.source ? <span className="prob-src">{p.source}</span> : null}
                </span>
              </span>
            </button>
          );
        })}
      </div>
    </div>
  );
});

const EventRow = memo(function EventRow({ ev }: { ev: any }) {
  const json = useMemo(() => prettyJson(ev.data, 4000), [ev.data]);
  const sum = useMemo(() => eventSummary(ev), [ev]);
  const ts = useMemo(() => fmtTime(ev.ts), [ev.ts]);
  return (
    <details className="ev-row">
      <summary>
        <span className="seq">#{ev.seq}</span>
        <span className="ev-type">{ev.type}</span>
        <span className="ev-sum">{sum}</span>
        <span className="ev-ts">{ts}</span>
      </summary>
      <pre className="ev-json">{json}</pre>
    </details>
  );
});

const EventsList = memo(function EventsList({ events }: { events: any[] }) {
  const bodyRef = useRef<HTMLDivElement>(null);
  const nearBottom = useRef(true);
  const evs = useMemo(() => events.slice(-300), [events]);
  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (el && nearBottom.current) el.scrollTop = el.scrollHeight;
  }, [evs]);
  return (
    <div
      className="bottom-body"
      id="bottom-body"
      ref={bodyRef}
      onScroll={(e) => {
        const el = e.currentTarget;
        nearBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
      }}
    >
      {evs.length ? (
        evs.map((ev) => <EventRow key={ev.seq} ev={ev} />)
      ) : (
        <div className="empty-note">No events yet. Start a session and send a prompt.</div>
      )}
    </div>
  );
});

const OutputList = memo(function OutputList({ log }: { log: LogEntry[] }) {
  return (
    <div className="bottom-body" id="bottom-body">
      {log.length ? (
        log.map((l, i) => (
          <div className="log-line" key={i}>
            <span className={`log-stream ${l.stream}`}>{l.stream}</span>
            <span>{l.line}</span>
          </div>
        ))
      ) : (
        <div className="empty-note">No sidecar output yet.</div>
      )}
    </div>
  );
});

/** Right-panel "Activity" tab: Problems / Events / Output (was the old bottom panel). */
export function ActivityPanel() {
  const tab = useStore((s) => s.ui.activityTab);
  const eventCount = useStore((s) => s.app.events.length);
  const events = useStore((s) => s.app.events);
  const logCount = useStore((s) => s.app.log.length);
  const log = useStore((s) => s.app.log);
  const problems = useStore((s) => s.app.problems);
  const problemCount = problems.length;
  const errCount = useMemo(() => problems.filter((p) => p.severity === 'error').length, [problems]);
  const sessionId = useStore((s) => s.app.sessionId);
  const lastSeq = useStore((s) => s.app.lastSeq);

  return (
    <div className="activity-panel" id="activity-panel">
      <div className="activity-tabs">
        <button className={`atab${tab === 'problems' ? ' active' : ''}`} data-bottom-tab="problems" onClick={() => controller.setActivityTab('problems')}>
          Problems <span className={`count${errCount ? ' bad' : ''}`}>{problemCount}</span>
        </button>
        <button className={`atab${tab === 'events' ? ' active' : ''}`} data-bottom-tab="events" onClick={() => controller.setActivityTab('events')}>
          Events <span className="count">{eventCount}</span>
        </button>
        <button className={`atab${tab === 'output' ? ' active' : ''}`} data-bottom-tab="output" onClick={() => controller.setActivityTab('output')}>
          Output <span className="count">{logCount}</span>
        </button>
      </div>
      <div className="activity-meta">
        session {sessionId || '—'} · last seq {lastSeq}
      </div>
      {tab === 'events' ? (
        <CollapsibleSection id="activity-events" title="Events" badge={eventCount} className="activity-collapsible" headClassName="activity-collapse-head">
          <EventsList events={events} />
        </CollapsibleSection>
      ) : null}
      {tab === 'problems' ? (
        <CollapsibleSection id="activity-problems" title="Problems" badge={problemCount} className="activity-collapsible" headClassName="activity-collapse-head">
          <div className="bottom-body" id="bottom-body">
            <ProblemsPanel />
          </div>
        </CollapsibleSection>
      ) : null}
      {tab === 'output' ? (
        <CollapsibleSection id="activity-output" title="Output" badge={logCount} className="activity-collapsible" headClassName="activity-collapse-head">
          <OutputList log={log} />
        </CollapsibleSection>
      ) : null}
    </div>
  );
}
