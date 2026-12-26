import { memo, useSyncExternalStore } from 'react';
import type { ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { CloseIcon, RefreshIcon, ShieldIcon } from '../icons';
import { CollapsibleSection } from './Collapsible';
import { LANGS, getLang, setLang, t } from '../i18n';
import { THEMES, getTheme, setTheme, subscribeTheme } from '../theme';

const POLICIES = ['workspace-write', 'read-only', 'full-access'];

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
  const options = useStore((s) => s.ui.options);
  const theme = useSyncExternalStore(subscribeTheme, getTheme);

  if (!open) return null;

  const infoBlock = info ? (
    <>
      <div className="kv">
        <span>{t("App")}</span>
        <b>
          {info.name} {info.version}
        </b>
      </div>
      <div className="kv">
        <span>{t("Host")}</span>
        <b>
          {info.host} · {info.platform}/{info.arch || ''}
        </b>
      </div>
      <div className="kv">
        <span>{t("tessera binary")}</span>
        <b className="mono small">{info.tessera_bin || info.tessera_bin_error || '?'}</b>
      </div>
      <div className="kv">
        <span>{t("LibreOffice")}</span>
        <b>{info.soffice ? info.soffice : t('not found (visual render unavailable)')}</b>
      </div>
    </>
  ) : (
    <div className="empty-note">{t("Loading host info…")}</div>
  );

  let trustBlock: ReactNode;
  if (trustError) {
    trustBlock = <div className="error-note">{trustError}</div>;
  } else if (!trust) {
    trustBlock = <div className="empty-note">{t("Open a workspace to inspect trust.")}</div>;
  } else {
    const eff = trust.effective || {};
    const warns =
      Array.isArray(trust.warnings) && trust.warnings.length ? (
        <div className="warn-box">
          <b>{t("Config warnings")}</b>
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
          <span>{t("Workspace trust")}</span>
          {trust.trusted ? <span className="tag tone-green">{t("trusted")}</span> : <span className="tag tone-amber">{t("not trusted")}</span>}
        </div>
        <div className="kv">
          <span>{t("Root")}</span>
          <b className="mono small">{trust.root || ''}</b>
        </div>
        <div className="kv">
          <span>{t("Config dir")}</span>
          <b className="mono small">{trust.config_dir || ''}</b>
        </div>
        <div className="kv">
          <span>{t("User config")}</span>
          <b className="mono small">{trust.user_config_path || ''}</b>
        </div>
        <div className="kv">
          <span>{t("Project config loaded")}</span>
          <b>{trust.project_config_loaded ? t('yes') : t('no (ignored until trusted)')}</b>
        </div>
        {warns}
        <div className="trust-actions">
          <button className="btn small primary" data-action="trust-allow" disabled={!!trust.trusted} onClick={() => void controller.setTrust(true)}>
            {t("Trust workspace")}</button>
          <button className="btn small" data-action="trust-revoke" disabled={!trust.trusted} onClick={() => void controller.setTrust(false)}>
            {t("Revoke trust")}</button>
        </div>
        <div className="sub-head">{t("Effective config")}</div>
        <div className="kv">
          <span>{t("Provider / model")}</span>
          <b>
            {eff.provider || t('(unset → mock)')} / {eff.model || t('(default)')}
          </b>
        </div>
        <div className="kv">
          <span>{t("Policy mode")}</span>
          <b>{eff.policy_mode || t('(default)')}</b>
        </div>
        <div className="kv">
          <span>{t("Planner / verify gate")}</span>
          <b>
            {eff.plan_first === false ? t('off') : t('on')} / {eff.no_verify ? t('off') : t('on')}
          </b>
        </div>
        <div className="kv">
          <span>{t("Verify commands")}</span>
          <b className="mono small">{(eff.verify_commands || []).join(' && ') || t('(auto-detect)')}</b>
        </div>
        <div className="kv">
          <span>{t("Scope allow")}</span>
          <b className="mono small">{(eff.scope_allow || []).join(', ') || t('(unrestricted)')}</b>
        </div>
      </>
    );
  }

  let balanceHtml: ReactNode;
  if (bal.status === 'loading') {
    balanceHtml = <div className="empty-note">{t("Querying balance…")}</div>;
  } else if (bal.status === 'error') {
    balanceHtml = <div className="error-note">{bal.error || t('balance query failed')}</div>;
  } else if (bal.status === 'ready' && bal.report) {
    const rep = bal.report;
    if (rep.supported && !rep.error) {
      const rows = (rep.balances || []).map((b: any, i: number) => {
        const extras: string[] = [];
        if (b.topped_up !== undefined && b.topped_up !== null) extras.push(t('topped up {amount}', { amount: b.topped_up }));
        if (b.granted !== undefined && b.granted !== null) extras.push(t('granted {amount}', { amount: b.granted }));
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
          {rows.length ? rows : <div className="empty-note">{t("No wallet information returned.")}</div>}
          {rep.available === false ? (
            <div className="warn-box">{t("The provider reports the account is not currently available (insufficient balance?).")}</div>
          ) : null}
        </>
      );
    } else {
      balanceHtml = <div className="panel-note subtle">{rep.error || t('Balance query is not supported for this provider.')}</div>;
    }
  } else {
    balanceHtml = (
      <div className="empty-note">
        {t("Not queried yet. DeepSeek only; uses TESSERA_API_KEY / DEEPSEEK_API_KEY from the CLI environment (the key never crosses IPC).")}</div>
    );
  }

  return (
    <div className="modal-backdrop settings-backdrop" onClick={() => controller.closeSettings()}>
      <div className="modal settings-sheet" role="dialog" aria-modal="true" aria-label={t("Settings")} onClick={(e) => e.stopPropagation()}>
        <div className="settings-head">
          <div className="modal-head">
            <span className="catalog-ico skill big">
              <ShieldIcon size={20} />
            </span>
            <div className="modal-head-text">
              <div className="modal-title">{t("Settings")}</div>
              <div className="modal-sub">{t("Host, workspace trust, configuration, provider balance and session")}</div>
            </div>
          </div>
          <div className="settings-head-actions">
            <button className="icon-btn" data-action="refresh-settings" title={t("Refresh")} onClick={() => void controller.refreshSettings()}>
              <RefreshIcon size={15} />
            </button>
            <button className="icon-btn" data-action="close-settings" title={t("Close")} onClick={() => controller.closeSettings()}>
              <CloseIcon size={15} />
            </button>
          </div>
        </div>
        <div className="settings-grid">
          <CollapsibleSection id="settings:language" title="Language / 语言" className="settings-card" headClassName="sub-head">
            <div className="panel-note subtle">界面语言 / UI language · 中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch · 切换后界面重新加载</div>
            <div className="trust-actions lang-actions">
              {LANGS.map((l) => (
                <button
                  key={l.code}
                  type="button"
                  className={`btn small${getLang() === l.code ? ' primary' : ''}`}
                  data-action={`set-lang-${l.code}`}
                  aria-pressed={getLang() === l.code}
                  onClick={() => setLang(l.code)}
                >
                  {l.label}
                </button>
              ))}
            </div>
          </CollapsibleSection>
          <CollapsibleSection
            id="settings:session-defaults"
            title={
              <>
                {t("New session settings")}<span className="sub-note">{t("(applies to new sessions)")}</span>
              </>
            }
            className="settings-card"
            headClassName="sub-head"
          >
            <div className="start-grid settings-session-grid">
              <label>
                {t("Policy")}
                <select id="opt-policy" data-opt="policy_mode" value={options.policy_mode} onChange={(e) => controller.setOption('policy_mode', e.target.value)}>
                  {POLICIES.map((v) => (
                    <option key={v} value={v}>
                      {v}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                {t("Context window")}
                <input
                  id="opt-context"
                  data-opt="context_window"
                  value={options.context_window}
                  placeholder={t("auto")}
                  inputMode="numeric"
                  spellCheck={false}
                  onChange={(e) => controller.setOption('context_window', e.target.value.replace(/[^0-9]/g, ''))}
                />
              </label>
            </div>
            <div className="start-checks">
              <label className="check">
                <input type="checkbox" id="opt-plan" data-opt="plan_first" checked={options.plan_first} onChange={(e) => controller.setOption('plan_first', e.target.checked)} />{' '}
                {t("Planner pre-pass")}
              </label>
              <label className="check">
                <input type="checkbox" id="opt-verify" data-opt="verify_gate" checked={options.verify_gate} onChange={(e) => controller.setOption('verify_gate', e.target.checked)} />{' '}
                {t("Verify-on-stop gate")}
              </label>
            </div>
            <div className="panel-note subtle">{t("Provider, model and Base URL are set from the model button at the bottom-right of the composer.")}</div>
          </CollapsibleSection>
          <CollapsibleSection id="settings:theme" title={t("Theme")} className="settings-card" headClassName="sub-head">
            <div className="trust-actions theme-actions" role="group" aria-label={t("Theme")}>
              {THEMES.map((th) => (
                <button
                  key={th.id}
                  type="button"
                  className={`btn small theme-btn${theme === th.id ? ' primary' : ''}`}
                  data-action={`set-theme-${th.id}`}
                  aria-pressed={theme === th.id}
                  onClick={() => setTheme(th.id)}
                >
                  <span className="theme-dot" style={{ background: th.swatch, borderColor: th.accent }} aria-hidden="true" />
                  {t(th.label)}
                </button>
              ))}
            </div>
            <div className="panel-note subtle">{t("Eye-care color themes apply instantly and are remembered on this device.")}</div>
          </CollapsibleSection>
          <CollapsibleSection id="settings:host" title={t("Host")} className="settings-card" headClassName="sub-head">
            {infoBlock}
          </CollapsibleSection>
          <CollapsibleSection
            id="settings:trust"
            title={
              <>
                {t("Trust & configuration")}<span className="sub-note">{t("(applies to new sessions)")}</span>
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
                {t("Provider balance")}<span className="sub-note">{t("(remaining quota · DeepSeek)")}</span>
              </>
            }
            className="settings-card"
            headClassName="sub-head"
          >
            {balanceHtml}
            <div className="trust-actions">
              <button className="btn small" data-action="refresh-balance" disabled={bal.status === 'loading'} onClick={() => void controller.refreshBalance()}>
                {bal.status === 'ready' ? t('Refresh balance') : t('Query balance')}
              </button>
            </div>
          </CollapsibleSection>
          <CollapsibleSection id="settings:session" title={t("Session")} className="settings-card" headClassName="sub-head">
            {connection === 'connected' ? (
              <>
                <div className="kv">
                  <span>{t("Session")}</span>
                  <b className="mono small">{sessionId || ''}</b>
                </div>
                <div className="kv">
                  <span>{t("Active")}</span>
                  <b>
                    {providerName} / {modelName} · {policyMode}
                  </b>
                </div>
                <button className="btn small danger" data-action="stop-session" onClick={() => void controller.stopSession()}>
                  {t("Stop session")}</button>
              </>
            ) : (
              <div className="empty-note">{t("No session running.")}</div>
            )}
          </CollapsibleSection>
        </div>
      </div>
    </div>
  );
});
