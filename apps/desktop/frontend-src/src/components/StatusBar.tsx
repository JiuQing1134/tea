import { memo } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { isBusy, fmtTokens, truncate } from '../logic';

const CONN_LABELS: Record<string, string> = {
  disconnected: 'Disconnected',
  starting: 'Starting…',
  connected: 'Connected',
  exited: 'Sidecar exited',
};

export const StatusBar = memo(function StatusBar() {
  const connection = useStore((s) => s.app.connection);
  const sessionId = useStore((s) => s.app.sessionId);
  const workspace = useStore((s) => s.app.workspace);
  const providerName = useStore((s) => s.app.providerName);
  const modelName = useStore((s) => s.app.modelName);
  const policyMode = useStore((s) => s.app.policyMode);
  const busy = useStore((s) => isBusy(s.app));
  const step = useStore((s) => s.app.step);
  const outcome = useStore((s) => s.app.outcome);
  const usage = useStore((s) => s.app.usage);
  const rightOpen = useStore((s) => s.ui.rightOpen);
  const terminalOpen = useStore((s) => s.ui.terminal.open);
  const terminalRunning = useStore((s) => s.ui.terminal.running);
  const rightTab = useStore((s) => s.ui.rightTab);
  const terminalActive = rightOpen && rightTab === 'terminal' && terminalOpen;

  const totalIn = usage.input + usage.cacheRead + usage.cacheWrite;
  const cachePct = totalIn > 0 ? Math.round((usage.cacheRead / totalIn) * 100) : 0;
  const usageText = usage.requests ? `in ${fmtTokens(totalIn)} · out ${fmtTokens(usage.output)} · cache ${cachePct}%` : '';
  const outcomeName = outcome ? outcome.outcome : '';
  const verified = outcome && outcome.verified ? ` · verified ${outcome.verified}` : '';

  return (
    <>
      <div className="sb-left">
        <span className={`conn ${connection}`} data-connection-status={connection}>
          <span className="dot" />
          {CONN_LABELS[connection] || connection}
        </span>
        {sessionId ? (
          <button className="link sb-mono" data-action="copy" data-copy={sessionId} title="Copy session id" onClick={() => controller.copyText(sessionId)}>
            {sessionId}
          </button>
        ) : null}
        <span className="sb-ws" title={workspace}>
          {truncate(workspace || 'no workspace', 44)}
        </span>
      </div>
      <div className="sb-right">
        {providerName || modelName ? (
          <span className="sb-chip">
            {providerName || '?'} / {modelName || '?'}
          </span>
        ) : null}
        {policyMode ? <span className="sb-chip">{policyMode}</span> : null}
        {busy ? (
          <span className="sb-busy">
            <span className="spinner small" /> working{step ? ` step ${step}` : ''}
          </span>
        ) : null}
        {outcomeName ? (
          <span className="sb-chip">
            {outcomeName}
            {verified}
          </span>
        ) : null}
        {usageText ? (
          <span className="sb-chip" title="accumulated token usage for this session">
            {usageText}
          </span>
        ) : null}
        <button
          className={`link sb-term${terminalActive ? ' active' : ''}`}
          data-action="toggle-terminal"
          data-terminal-running={terminalRunning ? 'true' : 'false'}
          title="Toggle terminal panel (Ctrl+`)"
          onClick={() => controller.terminalToggle()}
        >
          {terminalRunning ? <span className="sb-term-dot" aria-hidden="true" /> : null}
          terminal {terminalActive ? '▾' : '▴'}
        </button>
        <button className="link" data-action="toggle-bottom" title={rightOpen ? 'Collapse right panel' : 'Expand right panel'} onClick={() => controller.toggleBottom()}>
          {rightOpen ? 'panel ▾' : 'panel ▴'}
        </button>
      </div>
    </>
  );
});
