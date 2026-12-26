import { memo, useLayoutEffect, useMemo, useRef } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import {
  isBusy,
  renderMarkdown,
  fmtTokens,
  fmtDuration,
  truncate,
  shortJson,
  toolLabel,
  argsSummary,
} from '../logic';
import { localizeStatus } from '../util';
import { BrandMark, SparkleIcon, CodeIcon, DocIcon, CheckCircleIcon, ShieldIcon, InfoIcon } from '../icons';
import type { Outcome, Plan, StreamPart, TimelineItem, VerifyState } from '../types';
import { t } from '../i18n';
import { estimateCostCny, fmtCny, tokensPerSecond } from '../pricing';

/** Per-answer stats line shown under an assistant bubble: tokens, cache hit, speed, cost estimate. */
const AnswerStats = memo(function AnswerStats({ usage, model, elapsedMs }: { usage: any; model: string; elapsedMs: number }) {
  if (!usage) return null;
  const inp = Number(usage.input_tokens) || 0;
  const cr = Number(usage.cache_read_tokens) || 0;
  const cw = Number(usage.cache_creation_tokens) || 0;
  const out = Number(usage.output_tokens) || 0;
  const promptTokens = inp + cr + cw;
  if (promptTokens + out <= 0) return null;
  const cachePct = promptTokens > 0 ? Math.round((cr / promptTokens) * 100) : 0;
  const speed = tokensPerSecond(out, elapsedMs);
  const cost = estimateCostCny(usage, model);
  const bits: string[] = [];
  bits.push(t('in {n}', { n: fmtTokens(promptTokens) }));
  bits.push(t('out {n}', { n: fmtTokens(out) }));
  bits.push(t('cache {n}%', { n: cachePct }));
  if (speed > 0) bits.push(t('{n} tok/s', { n: speed >= 10 ? Math.round(speed) : speed.toFixed(1) }));
  if (elapsedMs > 0) bits.push(fmtDuration(elapsedMs));
  if (cost !== null) bits.push('≈' + fmtCny(cost));
  return (
    <div className="msg-stats" data-answer-stats data-prompt-tokens={promptTokens} data-output-tokens={out} data-cache-pct={cachePct}>
      {bits.map((b, i) => (
        <span key={i} className="msg-stat">{b}</span>
      ))}
    </div>
  );
});

const Markdown = memo(function Markdown({ text }: { text: string }) {
  const html = useMemo(() => renderMarkdown(text || ''), [text]);
  return <div className="msg-body md" dangerouslySetInnerHTML={{ __html: html }} />;
});

const ToolCard = memo(function ToolCard({ it }: { it: TimelineItem }) {
  const status = it.status || 'unknown';
  const metaBits: string[] = [];
  if (it.exit_code !== null && it.exit_code !== undefined) metaBits.push(t('exit {code}', { code: it.exit_code }));
  if (it.duration_ms) metaBits.push(fmtDuration(it.duration_ms));
  if (it.truncated) metaBits.push(t('output truncated'));
  if (it.artifact) metaBits.push(t('pre-image {path}', { path: it.artifact }));
  const running = status === 'running';
  const tone = running ? 'blue' : status === 'ok' ? 'green' : status === 'denied' ? 'amber' : 'red';
  return (
    <div className={`tool-card status-${status}`} data-tool-status={status}>
      <div className="tool-head">
        <span className={`tool-ico tone-${tone}`}>{running ? <span className="spinner small" /> : <CodeIcon size={14} />}</span>
        <span className="tool-badge">{toolLabel(it.name)}</span>
        <span className="tool-args" title={shortJson(it.args, 400)}>
          {argsSummary(it.name, it.args)}
        </span>
        <span className={`tag tone-${tone}`}>
          {running ? t('running') : localizeStatus(status)}
        </span>
      </div>
      {metaBits.length ? <div className="tool-meta">{metaBits.join(' · ')}</div> : null}
      {it.preview ? <pre className="tool-preview">{truncate(it.preview, 6000)}</pre> : null}
      {it.stderr_head ? <pre className="tool-preview stderr">{truncate(it.stderr_head, 2000)}</pre> : null}
    </div>
  );
});

const TimelineRow = memo(function TimelineRow({ it, model, elapsedMs }: { it: TimelineItem; model?: string; elapsedMs?: number }) {
  switch (it.kind) {
    case 'user':
      return (
        <div className="msg-row user">
          <div className="bubble user-bubble">{it.text}</div>
        </div>
      );
    case 'assistant': {
      return (
        <div className="msg-row assistant">
          <div className="msg-avatar">
            <BrandMark size={26} />
          </div>
          <div className="bubble assistant-bubble">
            {it.reasoning ? (
              <details className="reasoning-card">
                <summary>
                  <SparkleIcon size={13} /> {t("Reasoning")}</summary>
                <div className="reasoning-body">{it.reasoning}</div>
              </details>
            ) : null}
            <Markdown text={it.text || ''} />
            <AnswerStats usage={it.usage} model={model || ''} elapsedMs={elapsedMs || 0} />
          </div>
        </div>
      );
    }
    case 'tool':
      return (
        <div className="msg-row tool-row">
          <div className="tool-indent">
            <ToolCard it={it} />
          </div>
        </div>
      );
    case 'notice':
      return (
        <div className="msg-row notice-row">
          <div className={`notice-card level-${it.level || 'info'}`}>
            <span className="notice-ico">
              <InfoIcon size={14} />
            </span>
            <span className="notice-title">{it.title}</span>
            {it.detail ? <span className="notice-detail">{truncate(it.detail, 1200)}</span> : null}
          </div>
        </div>
      );
    default:
      return null;
  }
});

const PlanCard = memo(function PlanCard({ plan }: { plan: Plan }) {
  return (
    <div className="msg-row">
      <div className="tint-card plan-card">
        <div className="card-title">
          <span className="card-ico violet">
            <SparkleIcon size={14} />
          </span>
          {t("Plan")}</div>
        <div className="plan-goal">{plan.goal || ''}</div>
        <div className="plan-cols">
          <div>
            <div className="sub">{t("Done criteria")}</div>
            <ul>
              {(plan.done_criteria || []).length ? (
                (plan.done_criteria || []).map((c, i) => <li key={i}>{c}</li>)
              ) : (
                <li className="muted">{t("(none)")}</li>
              )}
            </ul>
          </div>
          <div>
            <div className="sub">{t("Steps")}</div>
            <ol>
              {(plan.steps || []).length ? (plan.steps || []).map((c, i) => <li key={i}>{c}</li>) : <li className="muted">{t("(none)")}</li>}
            </ol>
          </div>
        </div>
      </div>
    </div>
  );
});

const VerifyCard = memo(function VerifyCard({ verify }: { verify: VerifyState | null }) {
  if (!verify || !verify.status || verify.status === 'required') return null;
  const passed = verify.status === 'passed';
  const v = verify.verifier;
  return (
    <div className="msg-row">
      <div className={`tint-card verify-card ${passed ? 'passed' : 'failed'}`}>
        <div className="verify-head">
          <span className="verify-ico">{passed ? '✓' : '✕'}</span>
          <span>{t("Verification")} {passed ? t('passed') : t('failed')}</span>
          <span className={`tag tone-${passed ? 'green' : 'red'}`}>{verify.kind || 'verify'}</span>
        </div>
        {verify.summary ? <pre className="verify-summary">{truncate(verify.summary, 1200)}</pre> : null}
        {v ? (
          <div className="verify-verifier">
            {t("Independent verifier:")}{v.pass ? t('pass') : t('rejected — {failures}', { failures: (v.failures || []).join('; ') })}
          </div>
        ) : null}
      </div>
    </div>
  );
});

const OUTCOME_LABELS: Record<string, string> = {
  finished: 'Turn finished',
  cancelled: 'Turn cancelled',
  max_steps: 'Stopped: budget reached',
  error: 'Turn error',
};
const VERIFIED_MAP: Record<string, [string, string]> = {
  passed: ['verified', 'green'],
  failed: ['verification failed', 'red'],
  missing: ['verification missing', 'amber'],
  not_required: ['no verification needed', 'gray'],
  gate_disabled: ['verify gate disabled', 'amber'],
};

const OutcomeCard = memo(function OutcomeCard({ outcome }: { outcome: Outcome }) {
  const o = outcome.outcome;
  const tone = o === 'finished' ? 'green' : o === 'cancelled' ? 'gray' : 'amber';
  const v = outcome.verified ? VERIFIED_MAP[outcome.verified] || [outcome.verified, 'gray'] : null;
  return (
    <div className="msg-row">
      <div className={`tint-card outcome-card tone-${tone}`}>
        <span className="outcome-label">
          <CheckCircleIcon size={15} /> {t(OUTCOME_LABELS[o] || o)}
        </span>
        {v ? <span className={`tag tone-${v[1]}`}>{t(v[0])}</span> : null}
        {outcome.verifier === 'pass' ? <span className="tag tone-green">{t("verifier pass")}</span> : null}
        {o === 'finished' && outcome.verified === 'failed' ? (
          <span className="outcome-note">{t("files changed but verification did not pass — treat as unverified")}</span>
        ) : null}
        {o !== 'finished' ? <div className="outcome-text">{outcome.message || outcome.text || ''}</div> : null}
      </div>
    </div>
  );
});

/** Live streaming bubble: the ONLY chat component that re-renders on each text_delta. */
const StreamBubble = memo(function StreamBubble({ stream }: { stream: Record<string, StreamPart> }) {
  const ids = Object.keys(stream || {});
  let text = '';
  let reasoning = '';
  for (const id of ids) {
    text += stream[id].text || '';
    reasoning += stream[id].reasoning || '';
  }
  if (!text && !reasoning) return null;
  return (
    <div className="msg-row assistant streaming">
      <div className="msg-avatar">
        <BrandMark size={26} />
      </div>
      <div className="bubble assistant-bubble">
        {reasoning ? (
          <details className="reasoning-card" open>
            <summary>
              <SparkleIcon size={13} /> {t("Reasoning (thinking…)")}</summary>
            <div className="reasoning-body">{reasoning}</div>
          </details>
        ) : null}
        {text ? (
          <div className="msg-body md">
            <div dangerouslySetInnerHTML={{ __html: renderMarkdown(text) }} />
            <span className="caret" />
          </div>
        ) : null}
      </div>
    </div>
  );
});

const SUGGESTIONS: Array<{ icon: 'sparkle' | 'code' | 'doc' | 'check'; text: string }> = [
  { icon: 'check', text: 'Run the tests and verify the result' },
  { icon: 'code', text: 'Explain this project structure and how to build it' },
  { icon: 'doc', text: 'Create a summary docx from the release notes' },
  { icon: 'sparkle', text: 'Review the failing test in tests/demo.rs and fix it' },
];

function SuggestionIcon({ kind }: { kind: string }) {
  if (kind === 'code') return <CodeIcon size={14} />;
  if (kind === 'doc') return <DocIcon size={14} />;
  if (kind === 'check') return <CheckCircleIcon size={14} />;
  return <SparkleIcon size={14} />;
}

const Welcome = memo(function Welcome({ connected, workspace, mock }: { connected: boolean; workspace: string; mock: boolean }) {
  return (
    <div className="welcome">
      <div className="welcome-mark">
        <BrandMark size={64} />
      </div>
      <h1>{t("Tessera makes work reliable.")}</h1>
      <p>
        {t("A local coding-agent harness with explicit gates — planner, read-before-edit ledger, approval modal, verify-on-stop and an independent verifier.")}</p>
      <div className="suggestions" id="suggestions">
        {SUGGESTIONS.map((s) => (
          <button key={s.text} className="suggestion-chip" data-suggestion={s.text} onClick={() => controller.fillComposer(t(s.text))}>
            <SuggestionIcon kind={s.icon} />
            <span>{t(s.text)}</span>
          </button>
        ))}
      </div>
      {mock ? (
        <div className="mock-note">
          <ShieldIcon size={13} /> {t("Browser mock mode — the sidecar is simulated in-page. Use a task in the right panel to try the Items / Tasks flow.")}</div>
      ) : null}
      {!connected ? (
        <div className="welcome-hint">
          {workspace ? t('Send a message below to start a session — or switch the composer to Task to dispatch background work.') : t('Open a workspace folder from the workspace button in the composer to begin.')}
        </div>
      ) : null}
    </div>
  );
});

export function ChatView() {
  const plan = useStore((s) => s.app.plan);
  const items = useStore((s) => s.app.items);
  const stream = useStore((s) => s.app.stream);
  const verify = useStore((s) => s.app.verify);
  const outcome = useStore((s) => s.app.outcome);
  const busy = useStore((s) => isBusy(s.app));
  const step = useStore((s) => s.app.step);
  const connection = useStore((s) => s.app.connection);
  const workspace = useStore((s) => s.app.workspace);
  const mock = useStore((s) => s.ui.mock);
  const scrollNonce = useStore((s) => s.ui.scrollNonce);
  const modelName = useStore((s) => s.app.modelName || s.ui.options.model);
  const opModel = useStore((s) => s.ui.options.model);
  const model = modelName || opModel || '';

  // Per-answer elapsed: ts of the previous timeline item → ts of this assistant message.
  const elapsedById = useMemo(() => {
    const m: Record<string, number> = {};
    let prev = 0;
    for (const it of items) {
      const ts = it.ts ? Date.parse(String(it.ts)) : 0;
      if (it.kind === 'assistant') m[it.id] = ts && prev ? Math.max(0, ts - prev) : 0;
      if (ts) prev = ts;
    }
    return m;
  }, [items]);

  const scrollRef = useRef<HTMLDivElement>(null);
  const lastNonce = useRef(scrollNonce);

  const hasStream = Object.keys(stream || {}).length > 0;
  const hasContent = items.length > 0 || hasStream;

  // Auto-scroll on new content when the user is near the bottom (or after sending).
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 160;
    if (nearBottom || scrollNonce !== lastNonce.current) {
      el.scrollTop = el.scrollHeight;
      lastNonce.current = scrollNonce;
    }
  });

  return (
    <div className="chat-scroll" id="chat-scroll" ref={scrollRef}>
      <div className="chat-col">
        {!hasContent ? <Welcome connected={connection === 'connected'} workspace={workspace} mock={mock} /> : null}
        {plan ? <PlanCard plan={plan} /> : null}
        {items.map((it) => (
          <TimelineRow key={it.id} it={it} model={model} elapsedMs={elapsedById[it.id] || 0} />
        ))}
        <StreamBubble stream={stream} />
        <VerifyCard verify={verify} />
        {outcome ? <OutcomeCard outcome={outcome} /> : null}
        {busy ? (
          <div className="working-row">
            <span className="spinner" />
            <span>{t("Tessera is working")}{step ? ' · ' + t('step {n}', { n: step }) : ''}…</span>
          </div>
        ) : null}
      </div>
    </div>
  );
}

export { BrandMark };
