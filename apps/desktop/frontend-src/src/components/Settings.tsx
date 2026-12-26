import { memo } from 'react';
import type { ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { CloseIcon, RefreshIcon, ShieldIcon } from '../icons';
import { CollapsibleSection } from './Collapsible';

/** Centered light Settings sheet (opened from the activity rail). */
export const SettingsOverlay = memo(function SettingsOverlay() {
  const open = useStore((s) => s.ui.settingsOpen);
  const info = useStore((s) => s.ui.hostInfo);
  const trust = useStore((s) => s.ui.trust);
  const trustError = useStore((s) => s.ui.trustError);
  const bal = useStore((s) => s.ui.balance);
  const connection = useStore((s) => s.app.connection);
  const sessionId = useStore((s) => s.app.sessionId);
  const providerName = useStore((s) => s.app.providerName);
  const modelName = useStore((s) => s.app.modelName);
  const policyMode = useStore((s) => s.app.policyMode);

  if (!open) return null;

  const infoBlock = info ? (
    <>
      <div className="kv">
        <span>App</span>
        <b>
          {info.name} {info.version}
        </b>
      </div>
      <div className="kv">
        <span>Host</span>
        <b>
          {info.host} · {info.platform}/{info.arch || ''}
        </b>
      </div>
      <div className="kv">
        <span>tessera binary</span>
        <b className="mono small">{info.tessera_bin || info.tessera_bin_error || '?'}</b>
      </div>
      <div className="kv">
        <span>LibreOffice</span>
        <b>{info.soffice ? info.soffice : 'not found (visual render unavailable)'}</b>
      </div>
    </>
  ) : (
    <div className="empty-note">Loading host info…</div>
  );

  let trustBlock: ReactNode;
  if (trustError) {
    trustBlock = <div className="error-note">{trustError}</div>;
  } else if (!trust) {
    trustBlock = <div className="empty-note">Open a workspace to inspect trust.</div>;
  } else {
    const eff = trust.effective || {};
    const warns =
      Array.isArray(trust.warnings) && trust.warnings.length ? (
        <div className="warn-box">
          <b>Config warnings</b>
          <ul>
            {trust.warnings.map((w: string, i: number) => (
              <li key={i}>{w}</li>
            ))}
          </ul>
        </div>
      ) : null;
    trustBlock = (
      <>
        <div className="trust-head">
          <span>Workspace trust</span>
          {trust.trusted ? <span className="tag tone-green">trusted</span> : <span className="tag tone-amber">not trusted</span>}
        </div>
        <div className="kv">
          <span>Root</span>
          <b className="mono small">{trust.root || ''}</b>
        </div>
        <div className="kv">
          <span>Config dir</span>
          <b className="mono small">{trust.config_dir || ''}</b>
        </div>
        <div className="kv">
          <span>User config</span>
          <b className="mono small">{trust.user_config_path || ''}</b>
        </div>
        <div className="kv">
          <span>Project config loaded</span>
          <b>{trust.project_config_loaded ? 'yes' : 'no (ignored until trusted)'}</b>
        </div>
        {warns}
        <div className="trust-actions">
          <button className="btn small primary" data-action="trust-allow" disabled={!!trust.trusted} onClick={() => void controller.setTrust(true)}>
            Trust workspace
          </button>
          <button className="btn small" data-action="trust-revoke" disabled={!trust.trusted} onClick={() => void controller.setTrust(false)}>
            Revoke trust
          </button>
        </div>
        <div className="sub-head">Effective config</div>
        <div className="kv">
          <span>Provider / model</span>
          <b>
            {eff.provider || '(unset → mock)'} / {eff.model || '(default)'}
          </b>
        </div>
        <div className="kv">
          <span>Policy mode</span>
          <b>{eff.policy_mode || '(default)'}</b>
        </div>
        <div className="kv">
          <span>Planner / verify gate</span>
          <b>
            {eff.plan_first === false ? 'off' : 'on'} / {eff.no_verify ? 'off' : 'on'}
          </b>
        </div>
        <div className="kv">
          <span>Verify commands</span>
          <b className="mono small">{(eff.verify_commands || []).join(' && ') || '(auto-detect)'}</b>
        </div>
        <div className="kv">
          <span>Scope allow</span>
          <b className="mono small">{(eff.scope_allow || []).join(', ') || '(unrestricted)'}</b>
        </div>
      </>
    );
  }

  let balanceHtml: ReactNode;
  if (bal.status === 'loading') {
    balanceHtml = <div className="empty-note">Querying balance…</div>;
  } else if (bal.status === 'error') {
    balanceHtml = <div className="error-note">{bal.error || 'balance query failed'}</div>;
  } else if (bal.status === 'ready' && bal.report) {
    const rep = bal.report;
    if (rep.supported && !rep.error) {
      const rows = (rep.balances || []).map((b: any, i: number) => {
        const extras: string[] = [];
        if (b.topped_up !== undefined && b.topped_up !== null) extras.push(`topped up ${b.topped_up}`);
        if (b.granted !== undefined && b.granted !== null) extras.push(`granted ${b.granted}`);
        return (
          <div className="kv" key={i}>
            <span>{b.currency || '?'}</span>
            <b>
              {String(b.total ?? '?')}
              {extras.length ? <span className="muted"> ({extras.join(', ')})</span> : null}
            </b>
          </div>
        );
      });
      balanceHtml = (
        <>
          {rows.length ? rows : <div className="empty-note">No wallet information returned.</div>}
          {rep.available === false ? (
            <div className="warn-box">The provider reports the account is not currently available (insufficient balance?).</div>
          ) : null}
        </>
      );
    } else {
      balanceHtml = <div className="panel-note subtle">{rep.error || 'Balance query is not supported for this provider.'}</div>;
    }
  } else {
    balanceHtml = (
      <div className="empty-note">
        Not queried yet. DeepSeek only; uses TESSERA_API_KEY / DEEPSEEK_API_KEY from the CLI environment (the key never crosses IPC).
      </div>
    );
  }

  return (
    <div className="modal-backdrop settings-backdrop" onClick={() => controller.closeSettings()}>
      <div className="modal settings-sheet" role="dialog" aria-modal="true" aria-label="Settings" onClick={(e) => e.stopPropagation()}>
        <div className="settings-head">
          <div className="modal-head">
            <span className="catalog-ico skill big">
              <ShieldIcon size={20} />
            </span>
            <div className="modal-head-text">
              <div className="modal-title">Settings</div>
              <div className="modal-sub">Host, workspace trust, configuration, provider balance and session</div>
            </div>
          </div>
          <div className="settings-head-actions">
            <button className="icon-btn" data-action="refresh-settings" title="Refresh" onClick={() => void controller.refreshSettings()}>
              <RefreshIcon size={15} />
            </button>
            <button className="icon-btn" data-action="close-settings" title="Close" onClick={() => controller.closeSettings()}>
              <CloseIcon size={15} />
            </button>
          </div>
        </div>
        <div className="settings-grid">
          <CollapsibleSection id="settings:host" title="Host" className="settings-card" headClassName="sub-head">
            {infoBlock}
          </CollapsibleSection>
          <CollapsibleSection
            id="settings:trust"
            title={
              <>
                Trust &amp; configuration <span className="sub-note">(applies to new sessions)</span>
              </>
            }
            className="settings-card"
            headClassName="sub-head"
          >
            {trustBlock}
          </CollapsibleSection>
          <CollapsibleSection
            id="settings:balance"
            title={
              <>
                Provider balance <span className="sub-note">(remaining quota · DeepSeek)</span>
              </>
            }
            className="settings-card"
            headClassName="sub-head"
          >
            {balanceHtml}
            <div className="trust-actions">
              <button className="btn small" data-action="refresh-balance" disabled={bal.status === 'loading'} onClick={() => void controller.refreshBalance()}>
                {bal.status === 'ready' ? 'Refresh balance' : 'Query balance'}
              </button>
            </div>
          </CollapsibleSection>
          <CollapsibleSection id="settings:session" title="Session" className="settings-card" headClassName="sub-head">
            {connection === 'connected' ? (
              <>
                <div className="kv">
                  <span>Session</span>
                  <b className="mono small">{sessionId || ''}</b>
                </div>
                <div className="kv">
                  <span>Active</span>
                  <b>
                    {providerName} / {modelName} · {policyMode}
                  </b>
                </div>
                <button className="btn small danger" data-action="stop-session" onClick={() => void controller.stopSession()}>
                  Stop session
                </button>
              </>
            ) : (
              <div className="empty-note">No session running.</div>
            )}
          </CollapsibleSection>
        </div>
      </div>
    </div>
  );
});
