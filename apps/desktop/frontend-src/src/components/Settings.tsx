import { memo, useSyncExternalStore, useState } from 'react';
import type { ReactNode } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import {
  BackIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CloseIcon,
  InfoIcon,
  RefreshIcon,
  SettingsIcon,
  ShieldIcon,
  SlidersIcon,
  SparkleIcon,
  TrashIcon,
  EditIcon,
  PlusIcon,
} from '../icons';
import { LANGS, getLang, setLang, t } from '../i18n';
import { THEMES, getTheme, setTheme, subscribeTheme } from '../theme';
import type { ProviderDraft, ProviderProfile, SettingsPage } from '../types';

const POLICIES = ['workspace-write', 'read-only', 'full-access'];

/** Card shell used by every settings sub-page (replaces the old stacked collapsibles). */
function Card({ id, title, sub, children }: { id: string; title: ReactNode; sub?: ReactNode; children: ReactNode }) {
  return (
    <section className="settings-card settings-page-card" id={id} data-collapsible={id} data-open="true">
      <div className="sub-head">
        {title}
        {sub ? <span className="sub-note">{sub}</span> : null}
      </div>
      <div className="settings-card-body">{children}</div>
    </section>
  );
}

// ---------------------------------------------------------------------------
// Settings → 模型与 API (provider profiles: OpenAI-compatible / Anthropic endpoints + API keys)
// ---------------------------------------------------------------------------

type Editing = ProviderDraft & { has_key?: boolean; key_hint?: string };

const EMPTY_DRAFT: Editing = {
  name: '',
  note: '',
  website: '',
  kind: 'openai',
  base_url: '',
  api_key: '',
  auth: 'bearer',
  model: '',
};

const PRESETS: Array<{ id: string; label: string; kind: string; base_url: string; model: string; website: string; auth: string; name: string }> = [
  { id: 'anthropic', label: 'Anthropic', kind: 'anthropic', base_url: 'https://api.anthropic.com', model: 'claude-sonnet-4-5', website: 'https://www.anthropic.com', auth: 'x-api-key', name: 'Anthropic' },
  { id: 'openai', label: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com/v1', model: '', website: 'https://platform.openai.com', auth: 'bearer', name: 'OpenAI' },
  { id: 'deepseek', label: 'DeepSeek', kind: 'openai', base_url: 'https://api.deepseek.com', model: 'deepseek-flash', website: 'https://platform.deepseek.com', auth: 'bearer', name: 'DeepSeek' },
];

function isHttpUrl(v: string): boolean {
  return /^https?:\/\/\S+$/i.test(String(v || '').trim());
}

function kindLabel(kind: string): string {
  return kind === 'anthropic' ? t('Anthropic Messages') : t('OpenAI-compatible');
}

function ProvidersPage() {
  const profiles = useStore((s) => s.ui.profiles);
  const options = useStore((s) => s.ui.options);
  const [editing, setEditing] = useState<Editing | null>(null);
  const [msg, setMsg] = useState<{ kind: 'error' | 'info'; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [models, setModels] = useState<Array<{ id: string; display_name?: string }>>([]);
  const [showKey, setShowKey] = useState(false);
  const [confirmId, setConfirmId] = useState<string | null>(null);

  const patch = (p: Partial<Editing>) => setEditing((cur) => (cur ? { ...cur, ...p } : cur));

  const startNew = () => {
    setEditing({ ...EMPTY_DRAFT });
    setMsg(null);
    setModels([]);
    setShowKey(false);
    setConfirmId(null);
  };

  const startEdit = (p: ProviderProfile) => {
    setEditing({
      id: p.id,
      name: p.name,
      note: p.note || '',
      website: p.website || '',
      kind: p.kind || 'openai',
      base_url: p.base_url || '',
      api_key: '',
      auth: p.auth || (p.kind === 'anthropic' ? 'x-api-key' : 'bearer'),
      model: p.model || '',
      has_key: p.has_key,
      key_hint: p.key_hint,
    });
    setMsg(null);
    setModels([]);
    setShowKey(false);
    setConfirmId(null);
  };

  const applyPreset = (id: string) => {
    const p = PRESETS.find((x) => x.id === id);
    if (!p) return;
    setEditing((cur) => {
      if (!cur) return cur;
      return {
        ...cur,
        name: String(cur.name || '').trim() ? cur.name : p.name,
        website: String(cur.website || '').trim() ? cur.website : p.website,
        kind: p.kind,
        base_url: p.base_url,
        model: String(cur.model || '').trim() ? cur.model : p.model,
        auth: p.auth,
      };
    });
  };

  const save = async () => {
    if (!editing || busy) return;
    const name = String(editing.name || '').trim();
    if (!name) {
      setMsg({ kind: 'error', text: t('Name is required') });
      return;
    }
    const base = String(editing.base_url || '').trim();
    if (!isHttpUrl(base)) {
      setMsg({ kind: 'error', text: t('Request URL must start with http:// or https://') });
      return;
    }
    setBusy(true);
    const draft: ProviderDraft = {
      id: editing.id || undefined,
      name,
      note: String(editing.note || '').trim(),
      website: String(editing.website || '').trim(),
      kind: editing.kind || 'openai',
      base_url: base,
      api_key: String(editing.api_key || '').trim(),
      auth: editing.kind === 'anthropic' ? editing.auth || 'x-api-key' : 'bearer',
      model: String(editing.model || '').trim(),
    };
    const r = await controller.saveProvider(draft);
    setBusy(false);
    if (r.ok) {
      setEditing(null);
      setMsg(null);
      setModels([]);
    } else {
      setMsg({ kind: 'error', text: r.error || t('Save failed') });
    }
  };

  const fetchModels = async () => {
    if (!editing || busy) return;
    const base = String(editing.base_url || '').trim();
    if (!isHttpUrl(base)) {
      setMsg({ kind: 'error', text: t('Enter the request URL first') });
      return;
    }
    const typedKey = String(editing.api_key || '').trim();
    if (!typedKey && !editing.id) {
      setMsg({ kind: 'error', text: t('Enter the API key first') });
      return;
    }
    setBusy(true);
    setMsg({ kind: 'info', text: t('Fetching models…') });
    const r = await controller.fetchProviderModels({
      id: editing.id,
      kind: editing.kind || 'openai',
      base_url: base,
      auth: editing.kind === 'anthropic' ? editing.auth || 'x-api-key' : 'bearer',
      api_key: typedKey,
    });
    setBusy(false);
    if (r.ok) {
      const list = r.models || [];
      setModels(list);
      setMsg({ kind: 'info', text: t('{n} model(s) fetched', { n: list.length }) });
    } else {
      setModels([]);
      setMsg({ kind: 'error', text: r.error || t('Fetch failed') });
    }
  };

  const remove = async (id: string) => {
    setConfirmId(null);
    const r = await controller.deleteProvider(id);
    if (r.ok) {
      // If the deleted profile was the provider selected in the composer, fall back to Mock.
      if (options.provider === `profile:${id}`) controller.setProvider('mock');
      if (editing && editing.id === id) setEditing(null);
    } else {
      setMsg({ kind: 'error', text: r.error || t('Delete failed') });
    }
  };

  if (editing) {
    const isAnthropic = editing.kind === 'anthropic';
    const keyPlaceholder = editing.has_key
      ? t('Saved ({hint}) — leave blank to keep', { hint: editing.key_hint || '••••' })
      : 'sk-…';
    return (
      <div className="prov-page" data-prov-page="form">
        <div className="prov-form">
          <div className="prov-row">
            <label className="prov-field prov-grow">
              <span className="prov-label">
                {t('Name')}<i className="prov-req">*</i>
              </span>
              <input
                id="prov-name"
                data-prov="name"
                value={editing.name || ''}
                placeholder="Command Code"
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => patch({ name: e.target.value })}
              />
            </label>
            <label className="prov-field prov-grow">
              <span className="prov-label">{t('Note')}</span>
              <input
                id="prov-note"
                data-prov="note"
                value={editing.note || ''}
                placeholder={t('e.g. company account')}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => patch({ note: e.target.value })}
              />
            </label>
          </div>

          <label className="prov-field">
            <span className="prov-label">{t('Website')}</span>
            <input
              id="prov-website"
              data-prov="website"
              value={editing.website || ''}
              placeholder="https://…"
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => patch({ website: e.target.value })}
            />
          </label>

          <div className="prov-field">
            <span className="prov-label prov-label-row">
              <span>
                {t('API Key')}<i className="prov-req">*</i>
              </span>
              <button
                type="button"
                className="link prov-copy"
                data-action="prov-copy-key"
                disabled={!String(editing.api_key || '').trim()}
                title={t('Copy the typed key')}
                onClick={() => controller.copyText(String(editing.api_key || '').trim())}
              >
                {t('Copy')}
              </button>
            </span>
            <span className="prov-key-row">
              <input
                id="prov-key"
                data-prov="api_key"
                type={showKey ? 'text' : 'password'}
                value={editing.api_key || ''}
                placeholder={keyPlaceholder}
                spellCheck={false}
                autoComplete="off"
                onChange={(e) => patch({ api_key: e.target.value })}
              />
              <button
                type="button"
                className="btn small prov-eye"
                data-action="prov-toggle-key"
                aria-pressed={showKey}
                title={showKey ? t('Hide key') : t('Show key')}
                onClick={() => setShowKey((v) => !v)}
              >
                {showKey ? t('Hide') : t('Show')}
              </button>
            </span>
            {editing.has_key ? (
              <span className="prov-hint" data-prov-hint>
                {t('A key is already saved ({hint}). Leave the field blank to keep it, or type a new key to replace it.', {
                  hint: editing.key_hint || '••••',
                })}
              </span>
            ) : null}
          </div>

          <label className="prov-field">
            <span className="prov-label">
              {t('Request URL')}<i className="prov-req">*</i>
            </span>
            <input
              id="prov-base-url"
              data-prov="base_url"
              className="prov-mono"
              value={editing.base_url || ''}
              placeholder={isAnthropic ? 'https://api.anthropic.com' : 'https://api.openai.com/v1'}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => patch({ base_url: e.target.value })}
            />
            <span className="prov-hint">
              {isAnthropic
                ? t('Anthropic Messages: requests go to {url}', { url: `${String(editing.base_url || '…').replace(/\/+$/, '')}${/\/v1$/.test(String(editing.base_url || '').replace(/\/+$/, '')) ? '' : '/v1'}/messages` })
                : t('OpenAI-compatible: requests go to {url}', { url: `${String(editing.base_url || '…').replace(/\/+$/, '')}/chat/completions` })}
            </span>
          </label>

          <details className="prov-adv" open>
            <summary className="prov-adv-summary">
              <ChevronDownIcon size={14} /> {t('Advanced options')}
            </summary>
            <div className="prov-adv-body">
              <div className="prov-row">
                <label className="prov-field prov-grow">
                  <span className="prov-label">{t('Upstream format')}</span>
                  <select
                    id="prov-kind"
                    data-prov="kind"
                    value={editing.kind || 'openai'}
                    onChange={(e) => {
                      const kind = e.target.value;
                      patch({ kind, auth: kind === 'anthropic' ? editing.auth || 'x-api-key' : 'bearer' });
                    }}
                  >
                    <option value="anthropic">{t('Anthropic Messages (native)')}</option>
                    <option value="openai">{t('OpenAI-compatible (/chat/completions)')}</option>
                  </select>
                </label>
                <label className="prov-field prov-grow">
                  <span className="prov-label">{t('Auth header')}</span>
                  {isAnthropic ? (
                    <select id="prov-auth" data-prov="auth" value={editing.auth || 'x-api-key'} onChange={(e) => patch({ auth: e.target.value })}>
                      <option value="x-api-key">{t('x-api-key (default)')}</option>
                      <option value="bearer">{t('Authorization: Bearer (relay / ANTHROPIC_AUTH_TOKEN style)')}</option>
                    </select>
                  ) : (
                    <input value="Authorization: Bearer" readOnly aria-label={t('Auth header')} />
                  )}
                </label>
              </div>
              <div className="prov-field">
                <span className="prov-label">{t('Default model')}</span>
                <span className="prov-key-row">
                  <input
                    id="prov-model"
                    data-prov="model"
                    className="prov-mono"
                    value={editing.model || ''}
                    placeholder={isAnthropic ? 'claude-sonnet-4-5' : 'deepseek-flash'}
                    spellCheck={false}
                    autoComplete="off"
                    onChange={(e) => patch({ model: e.target.value })}
                  />
                  <button type="button" className="btn small" data-action="prov-fetch-models" disabled={busy} onClick={() => void fetchModels()}>
                    {t('Fetch model list')}
                  </button>
                </span>
                <span className="prov-hint">{t('Optional — used when the composer model field is left empty.')}</span>
              </div>
              {models.length ? (
                <div className="prov-models" data-prov-models>
                  {models.slice(0, 60).map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      className={`prov-model-chip${editing.model === m.id ? ' active' : ''}`}
                      data-model-id={m.id}
                      title={m.display_name || m.id}
                      onClick={() => patch({ model: m.id })}
                    >
                      {m.id}
                    </button>
                  ))}
                </div>
              ) : null}
              <div className="prov-presets">
                <span className="prov-label">{t('Quick fill')}</span>
                {PRESETS.map((p) => (
                  <button key={p.id} type="button" className="btn small" data-action="prov-preset" data-preset={p.id} onClick={() => applyPreset(p.id)}>
                    {p.label}
                  </button>
                ))}
              </div>
            </div>
          </details>

          {msg ? (
            <div className={msg.kind === 'error' ? 'error-note' : 'panel-note subtle'} data-prov-msg={msg.kind}>
              {msg.text}
            </div>
          ) : null}

          <div className="trust-actions prov-actions">
            <button type="button" className="btn small primary" data-action="prov-save" disabled={busy} onClick={() => void save()}>
              {t('Save provider')}
            </button>
            <button
              type="button"
              className="btn small"
              data-action="prov-cancel"
              onClick={() => {
                setEditing(null);
                setMsg(null);
                setModels([]);
              }}
            >
              {t('Cancel')}
            </button>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="prov-page" data-prov-page="list">
      <div className="panel-note subtle">
        {t('Add OpenAI-compatible or Anthropic Messages endpoints with their API keys. Keys are stored on this computer and are not shown again after saving.')}
      </div>
      <div className="trust-actions">
        <button type="button" className="btn small primary" data-action="prov-new" onClick={startNew}>
          <PlusIcon size={13} /> {t('Add provider')}
        </button>
      </div>
      {msg && msg.kind === 'error' ? <div className="error-note">{msg.text}</div> : null}
      {profiles.length === 0 ? (
        <div className="empty-note">{t('No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.')}</div>
      ) : (
        <div className="prov-list">
          {profiles.map((p) => (
            <div key={p.id} className="prov-card" data-provider-id={p.id} data-provider-kind={p.kind}>
              <div className="prov-card-head">
                <span className="prov-card-name">{p.name}</span>
                <span className="tag tone-blue">{kindLabel(p.kind)}</span>
                {p.kind === 'anthropic' && p.auth === 'bearer' ? <span className="tag">Bearer</span> : null}
                <span className="prov-card-actions">
                  <button type="button" className="icon-btn" data-action="prov-edit" data-provider-id={p.id} title={t('Edit')} onClick={() => startEdit(p)}>
                    <EditIcon size={14} />
                  </button>
                  {confirmId === p.id ? (
                    <>
                      <button type="button" className="btn small danger" data-action="prov-delete-confirm" data-provider-id={p.id} onClick={() => void remove(p.id)}>
                        {t('Confirm delete')}
                      </button>
                      <button type="button" className="btn small" data-action="prov-delete-cancel" onClick={() => setConfirmId(null)}>
                        {t('Cancel')}
                      </button>
                    </>
                  ) : (
                    <button type="button" className="icon-btn" data-action="prov-delete" data-provider-id={p.id} title={t('Delete')} onClick={() => setConfirmId(p.id)}>
                      <TrashIcon size={14} />
                    </button>
                  )}
                </span>
              </div>
              {p.note ? <div className="prov-card-note">{p.note}</div> : null}
              <div className="prov-card-line">
                <span className="prov-card-label">{t('Request URL')}</span>
                <code>{p.base_url}</code>
              </div>
              <div className="prov-card-line">
                <span className="prov-card-label">{t('Default model')}</span>
                <code>{p.model || t('(not set)')}</code>
                <span className="prov-card-label prov-card-key">{t('API Key')}</span>
                <code data-prov-key={p.has_key ? 'saved' : 'none'}>{p.has_key ? p.key_hint : t('(not set)')}</code>
              </div>
              {p.id === options.provider.replace(/^profile:/, '') ? <div className="prov-card-active">{t('Selected in the composer model button')}</div> : null}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Settings overlay: hub (category buttons) → one sub-page at a time
// ---------------------------------------------------------------------------

const PAGE_TITLE: Record<Exclude<SettingsPage, 'home'>, string> = {
  appearance: 'Appearance & language',
  providers: 'Models & API',
  'session-defaults': 'New session settings',
  trust: 'Workspace trust & configuration',
  about: 'Host, balance & session',
};

const PAGE_SUB: Record<Exclude<SettingsPage, 'home'>, string> = {
  appearance: 'Theme palette and interface language',
  providers: 'OpenAI-compatible and Anthropic endpoints with their API keys',
  'session-defaults': 'Defaults applied when a new session starts',
  trust: 'Workspace trust, project configuration and effective settings',
  about: 'Desktop host info, provider balance and the running session',
};

/** Centered Settings sheet: a hub of category buttons; each opens its own page. */
export const SettingsOverlay = memo(function SettingsOverlay() {
  const open = useStore((s) => s.ui.settingsOpen);
  const page = useStore((s) => s.ui.settingsPage);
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
  const profiles = useStore((s) => s.ui.profiles);
  const theme = useSyncExternalStore(subscribeTheme, getTheme);

  if (!open) return null;

  const themeLabel = t(THEMES.find((x) => x.id === theme)?.label || 'Default');
  const langLabel = LANGS.find((l) => l.code === getLang())?.label || getLang();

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

  const sessionCard = (
    <Card id="settings:session" title={t("Session")}>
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
    </Card>
  );

  // Hub entries (the only thing shown on the home page; clicking a button opens that page).
  const hub: Array<{ page: Exclude<SettingsPage, 'home'>; icon: ReactNode; summary: string }> = [
    {
      page: 'appearance',
      icon: <SparkleIcon size={17} />,
      summary: `${themeLabel} · ${langLabel}`,
    },
    {
      page: 'providers',
      icon: <SettingsIcon size={17} />,
      summary: profiles.length
        ? t('{n} provider(s) saved: {names}', { n: profiles.length, names: profiles.map((p) => p.name).slice(0, 3).join(', ') + (profiles.length > 3 ? '…' : '') })
        : t('OpenAI / Anthropic endpoints and API keys'),
    },
    {
      page: 'session-defaults',
      icon: <SlidersIcon size={17} />,
      summary: `${options.policy_mode} · ${t('Context window')}: ${options.context_window || t('auto')}`,
    },
    {
      page: 'trust',
      icon: <ShieldIcon size={17} />,
      summary: trust ? `${trust.trusted ? t('trusted') : t('not trusted')} · ${trust.root || ''}` : t('Open a workspace to inspect trust.'),
    },
    {
      page: 'about',
      icon: <InfoIcon size={17} />,
      summary: info ? `Tessera ${info.version} · ${info.host}` : t('Host, balance & session'),
    },
  ];

  let body: ReactNode;
  if (page === 'home') {
    body = (
      <div className="settings-hub" data-settings-page="home">
        {hub.map((h) => (
          <button
            key={h.page}
            type="button"
            className="settings-hub-btn"
            data-action={`settings-open-${h.page}`}
            onClick={() => controller.setSettingsPage(h.page)}
          >
            <span className="settings-hub-ico">{h.icon}</span>
            <span className="settings-hub-text">
              <span className="settings-hub-title">{t(PAGE_TITLE[h.page])}</span>
              <span className="settings-hub-desc">{h.summary}</span>
            </span>
            <ChevronRightIcon size={16} />
          </button>
        ))}
      </div>
    );
  } else {
    let content: ReactNode = null;
    if (page === 'appearance') {
      content = (
        <>
          <Card id="settings:theme" title={t("Theme")}>
            <div className="trust-actions theme-actions" role="group" aria-label={t("Theme")}>
              {THEMES.map((th) => (
                <button
                  key={th.id}
                  type="button"
                  className={`btn small theme-btn${theme === th.id ? ' primary' : ''}`}
                  data-action={`set-theme-${th.id}`}
                  aria-pressed={theme === th.id}
                  onClick={() => {
                    setTheme(th.id);
                    void controller.setWindowTheme(th.id);
                  }}
                >
                  <span className="theme-dot" style={{ background: th.swatch, borderColor: th.accent }} aria-hidden="true" />
                  {t(th.label)}
                </button>
              ))}
            </div>
            <div className="panel-note subtle">{t("Color themes apply instantly and are remembered on this device.")}</div>
          </Card>
          <Card id="settings:language" title="Language / 语言">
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
          </Card>
        </>
      );
    } else if (page === 'providers') {
      content = (
        <Card id="settings:providers" title={t("Models & API")} sub={t('(applies to new sessions)')}>
          <ProvidersPage />
        </Card>
      );
    } else if (page === 'session-defaults') {
      content = (
        <Card id="settings:session-defaults" title={t("New session settings")} sub={t("(applies to new sessions)")}>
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
          <div className="panel-note subtle">{t("Provider, model and Base URL are set from the model button at the bottom-right of the composer. OpenAI / Anthropic endpoints and API keys live in Models & API.")}</div>
        </Card>
      );
    } else if (page === 'trust') {
      content = (
        <Card id="settings:trust" title={t("Workspace trust & configuration")} sub={t("(applies to new sessions)")}>
          {trustBlock}
        </Card>
      );
    } else {
      content = (
        <>
          <Card id="settings:host" title={t("Host")}>
            {infoBlock}
          </Card>
          <Card id="settings:balance" title={t("Provider balance")} sub={t("(remaining quota · DeepSeek)")}>
            {balanceHtml}
            <div className="trust-actions">
              <button className="btn small" data-action="refresh-balance" disabled={bal.status === 'loading'} onClick={() => void controller.refreshBalance()}>
                {bal.status === 'ready' ? t('Refresh balance') : t('Query balance')}
              </button>
            </div>
          </Card>
          {sessionCard}
        </>
      );
    }
    body = (
      <div className="settings-page" data-settings-page={page}>
        {content}
      </div>
    );
  }

  return (
    <div className="modal-backdrop settings-backdrop" onClick={() => controller.closeSettings()}>
      <div className="modal settings-sheet" role="dialog" aria-modal="true" aria-label={t("Settings")} onClick={(e) => e.stopPropagation()}>
        <div className="settings-head">
          <div className="modal-head">
            {page !== 'home' ? (
              <button className="icon-btn settings-back" data-action="settings-back" title={t('Back')} aria-label={t('Back')} onClick={() => controller.setSettingsPage('home')}>
                <BackIcon size={16} />
              </button>
            ) : (
              <span className="catalog-ico skill big">
                <ShieldIcon size={20} />
              </span>
            )}
            <div className="modal-head-text">
              <div className="modal-title">{page === 'home' ? t("Settings") : t(PAGE_TITLE[page])}</div>
              <div className="modal-sub">{page === 'home' ? t("Choose a category to configure") : t(PAGE_SUB[page])}</div>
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
        {body}
      </div>
    </div>
  );
});
