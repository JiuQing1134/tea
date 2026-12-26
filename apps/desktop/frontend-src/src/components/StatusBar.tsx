import { memo } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { isBusy, fmtTokens, truncate } from '../logic';
import { t, getLang, cycleLang, LANGS } from '../i18n';

const CONN_LABELS: Record<string, string> = {
  disconnected: 'Disconnected',
  starting: 'Starting…',
  connected: 'Connected',
  exited: 'Sidecar exited',
};

/** Slim bottom bar: connection · workspace · session usage · balance · language · terminal · panel. */
export const StatusBar = memo(function StatusBar() {
  const connection = useStore((s) => s.app.connection);
  const sessionId = useStore((s) => s.app.sessionId);
  const workspace = useStore((s) => s.app.workspace);
  const busy = useStore((s) => isBusy(s.app));
  const step = useStore((s) => s.app.step);
  const usage = useStore((s) => s.app.usage);
  const rightOpen = useStore((s) => s.ui.rightOpen);
  const terminalOpen = useStore((s) => s.ui.terminal.open);
  const terminalRunning = useStore((s) => s.ui.terminal.running);
  const hasTermTab = useStore((s) => s.ui.tabs.some((x) => x.kind === 'terminal'));
  const activeTab = useStore((s) => s.ui.activeTab);
  const balance = useStore((s) => s.ui.balance);
  const terminalActive = terminalOpen && (hasTermTab ? activeTab === 'terminal' : rightOpen);

  const totalIn = usage.input + usage.cacheRead + usage.cacheWrite;
  const cachePct = totalIn > 0 ? Math.round((usage.cacheRead / totalIn) * 100) : 0;
  const usageText = usage.requests ? t('in {in} · out {out} · cache {cache}%', { in: fmtTokens(totalIn), out: fmtTokens(usage.output), cache: cachePct }) : '';

  let balanceText = '';
  let balanceTitle = t('Provider balance');
  if (balance.status === 'ready' && balance.report && balance.report.supported && !balance.report.error) {
    const b = (balance.report.balances || [])[0];
    if (b && b.total !== undefined && b.total !== null) {
      const cur = String(b.currency || '').toUpperCase();
      balanceText = cur === 'CNY' ? '¥' + b.total : cur === 'USD' ? '$' + b.total : `${b.total} ${cur}`.trim();
      if (balance.report.available === false) balanceTitle += ' · ' + t('unavailable');
    }
  } else if (balance.status === 'loading') {
    balanceText = '…';
  }

  return (
    <>
      <div className="sb-left">
        <span className={`conn ${connection}`} data-connection-status={connection}>
          <span className="dot" />
          {t(CONN_LABELS[connection] || connection)}
        </span>
        {sessionId ? (
          <button className="link sb-mono" data-action="copy" data-copy={sessionId} title={t('Copy session id')} onClick={() => controller.copyText(sessionId)}>
            {sessionId}
          </button>
        ) : null}
        <span className="sb-ws" title={workspace}>
          {truncate(workspace || t('no workspace'), 44)}
        </span>
      </div>
      <div className="sb-right">
        {busy ? (
          <span className="sb-busy">
            <span className="spinner small" /> {t('working')}
            {step ? ' ' + t('step {n}', { n: step }) : ''}
          </span>
        ) : null}
        {usageText ? (
          <span className="sb-chip" data-session-usage title={t('accumulated token usage for this session')}>
            {usageText}
          </span>
        ) : null}
        {balanceText ? (
          <button className="link sb-chip sb-balance" data-balance={balanceText} title={balanceTitle} onClick={() => void controller.refreshBalance()}>
            {balanceText}
          </button>
        ) : null}
        <button
          className="link sb-lang"
          data-action="toggle-lang"
          data-lang={getLang()}
          title="Language / 语言 (click to cycle · all 7 languages in Settings)"
          onClick={() => cycleLang()}
        >
          {LANGS.find((l) => l.code === getLang())?.short || 'EN'}
        </button>
        <button
          className={`link sb-term${terminalActive ? ' active' : ''}`}
          data-action="toggle-terminal"
          data-terminal-running={terminalRunning ? 'true' : 'false'}
          title={t('Toggle terminal panel (Ctrl+`)')}
          onClick={() => controller.terminalToggle()}
        >
          {terminalRunning ? <span className="sb-term-dot" aria-hidden="true" /> : null}
          {t('terminal')} {terminalActive ? '▾' : '▴'}
        </button>
        <button className="link" data-action="toggle-bottom" title={rightOpen ? t('Collapse right panel') : t('Expand right panel')} onClick={() => controller.toggleBottom()}>
          {rightOpen ? t('panel ▾') : t('panel ▴')}
        </button>
      </div>
    </>
  );
});
