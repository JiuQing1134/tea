import { memo, useEffect, useMemo, useRef, useState } from 'react';
import type { MouseEvent } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import {
  SkillsIcon,
  PlugIcon,
  SearchIcon,
  CloseIcon,
  CheckIcon,
  RefreshIcon,
  InfoIcon,
  LayersIcon,
} from '../icons';
import type { PluginResult, SkillResult } from '../types';
import { t } from '../i18n';

function stop(e: MouseEvent) {
  e.stopPropagation();
}

function sourceLabel(source: string): string {
  switch (source) {
    case 'builtin':
      return t('Bundled');
    case 'installed':
      return t('Installed');
    case 'project':
      return t('Project');
    default:
      return source || t('Built-in');
  }
}

function CatalogSearch({
  value,
  onChange,
  placeholder,
}: {
  value: string;
  onChange: (v: string) => void;
  placeholder: string;
}) {
  return (
    <div className="search-box catalog-search">
      <SearchIcon size={15} />
      <input
        data-catalog-search
        value={value}
        placeholder={placeholder}
        spellCheck={false}
        autoComplete="off"
        onChange={(e) => onChange(e.target.value)}
      />
    </div>
  );
}

function FilterChips({
  filter,
  onChange,
}: {
  filter: 'all' | 'installed';
  onChange: (f: 'all' | 'installed') => void;
}) {
  return (
    <div className="filter-chips" role="tablist">
      <button className={`filter-chip${filter === 'all' ? ' active' : ''}`} data-filter="all" onClick={() => onChange('all')}>
        {t("All")}</button>
      <button
        className={`filter-chip${filter === 'installed' ? ' active' : ''}`}
        data-filter="installed"
        onClick={() => onChange('installed')}
      >
        {t("Installed")}</button>
    </div>
  );
}

// --- skills -------------------------------------------------------------------

export const SkillsView = memo(function SkillsView() {
  const state = useStore((s) => s.ui.skills);
  const [q, setQ] = useState(state.query);
  const [detailName, setDetailName] = useState<string | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    if (!mounted.current) {
      mounted.current = true;
      if (state.status === 'idle') void controller.searchSkills(state.query);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const timer = setTimeout(() => void controller.searchSkills(q), 160);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [q]);

  const visible = useMemo(
    () => state.results.filter((r) => state.filter === 'all' || r.installed),
    [state.results, state.filter],
  );
  const detail: SkillResult | null = detailName ? state.results.find((r) => r.name === detailName) || null : null;

  return (
    <div className="catalog-view" id="skills-view">
      <div className="catalog-tools">
        <CatalogSearch value={q} onChange={setQ} placeholder={t("Search skills…")} />
        <div className="catalog-tools-row">
          <FilterChips filter={state.filter} onChange={(f) => controller.setSkillsFilter(f)} />
          <span className="spacer" />
          <button className="icon-btn" data-action="refresh-skills" title={t("Refresh skills")} onClick={() => void controller.searchSkills(state.query)}>
            <RefreshIcon size={14} />
          </button>
        </div>
      </div>
      <div className="catalog-list">
        {state.status === 'loading' && visible.length === 0 ? (
          <div className="empty-note">
            <span className="spinner small" /> {t("Loading skills…")}</div>
        ) : null}
        {state.status === 'error' ? <div className="error-note">{state.error}</div> : null}
        {state.status === 'ready' && visible.length === 0 ? (
          <div className="empty-note">
            {state.filter === 'installed' ? t('No installed skills match this filter.') : t('No skills match “{query}”.', { query: q.trim() })}
          </div>
        ) : null}
        {visible.map((r) => {
          const busy = state.status === 'loading';
          return (
            <div
              key={r.name}
              className={`catalog-card skill-card${detailName === r.name ? ' active' : ''}`}
              data-skill={r.name}
              data-skill-installed={r.installed ? 'true' : 'false'}
              title={t('Open {name}', { name: r.name })}
              onClick={() => setDetailName(r.name)}
            >
              <div className="catalog-ico skill">
                <SkillsIcon size={17} />
              </div>
              <div className="catalog-body">
                <div className="catalog-title-row">
                  <span className="catalog-name">{r.name}</span>
                  <span className={`src-badge src-${r.source}`}>{sourceLabel(r.source)}</span>
                </div>
                <div className="catalog-desc">{r.description}</div>
                <div className="catalog-actions">
                  {r.installed ? (
                    <>
                      <span className="installed-badge" data-skill-status={r.name}>
                        <CheckIcon size={12} /> {t("Installed")}</span>
                      <button
                        className="btn small ghost"
                        data-skill-remove={r.name}
                        disabled={busy}
                        onClick={(e) => {
                          stop(e);
                          void controller.removeSkill(r.name);
                        }}
                      >
                        {t("Remove")}</button>
                    </>
                  ) : (
                    <button
                      className="btn small primary"
                      data-skill-install={r.name}
                      disabled={busy}
                      onClick={(e) => {
                        stop(e);
                        void controller.installSkill(r.name);
                      }}
                    >
                      {t("Install")}</button>
                  )}
                </div>
              </div>
            </div>
          );
        })}
      </div>
      {detail ? (
        <div className="modal-backdrop" onClick={() => setDetailName(null)}>
          <div className="modal catalog-modal" role="dialog" aria-modal="true" aria-label={t('Skill {name}', { name: detail.name })} onClick={stop}>
            <div className="modal-head">
              <span className="catalog-ico skill big">
                <SkillsIcon size={20} />
              </span>
              <div className="modal-head-text">
                <div className="modal-title">{detail.name}</div>
                <div className="modal-sub">
                  <span className={`src-badge src-${detail.source}`}>{sourceLabel(detail.source)}</span>
                  {detail.origin ? <span className="muted"> · {detail.origin}</span> : null}
                </div>
              </div>
              <button className="icon-btn" data-action="close-skill-detail" title={t("Close")} onClick={() => setDetailName(null)}>
                <CloseIcon size={14} />
              </button>
            </div>
            <p className="catalog-detail-desc">{detail.description}</p>
            <div className="sub-head">{t("SKILL.md")}</div>
            <pre className="catalog-content" data-skill-content>{detail.content || t('(no SKILL.md content provided)')}</pre>
            <div className="apr-actions">
              {detail.installed ? (
                <>
                  <span className="installed-badge">
                    <CheckIcon size={12} /> {t("Installed")}</span>
                  <span className="spacer" />
                  <button
                    className="btn ghost"
                    data-skill-remove={detail.name}
                    onClick={() => void controller.removeSkill(detail.name)}
                  >
                    {t("Remove")}</button>
                </>
              ) : (
                <>
                  <span className="spacer" />
                  <button className="btn primary" data-skill-install={detail.name} onClick={() => void controller.installSkill(detail.name)}>
                    {t("Install")}</button>
                </>
              )}
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
});

// --- plugins ------------------------------------------------------------------

export const PluginsView = memo(function PluginsView() {
  const state = useStore((s) => s.ui.plugins);
  const [q, setQ] = useState(state.query);
  const [detailName, setDetailName] = useState<string | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    if (!mounted.current) {
      mounted.current = true;
      if (state.status === 'idle') void controller.searchPlugins(state.query);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const timer = setTimeout(() => void controller.searchPlugins(q), 160);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [q]);

  const visible = useMemo(
    () => state.results.filter((r) => state.filter === 'all' || r.installed),
    [state.results, state.filter],
  );
  const detail: PluginResult | null = detailName ? state.results.find((r) => r.name === detailName) || null : null;

  const toggle = (p: PluginResult, enabled: boolean) => {
    void controller.setPluginEnabled(p.name, enabled);
  };

  return (
    <div className="catalog-view" id="plugins-view">
      <div className="catalog-tools">
        <CatalogSearch value={q} onChange={setQ} placeholder={t("Search plugins…")} />
        <div className="catalog-tools-row">
          <FilterChips filter={state.filter} onChange={(f) => controller.setPluginsFilter(f)} />
          <span className="spacer" />
          <button className="icon-btn" data-action="refresh-plugins" title={t("Refresh plugins")} onClick={() => void controller.searchPlugins(state.query)}>
            <RefreshIcon size={14} />
          </button>
        </div>
      </div>
      <div className="catalog-list">
        {state.status === 'loading' && visible.length === 0 ? (
          <div className="empty-note">
            <span className="spinner small" /> {t("Loading plugins…")}</div>
        ) : null}
        {state.status === 'error' ? <div className="error-note">{state.error}</div> : null}
        {state.status === 'ready' && visible.length === 0 ? (
          <div className="empty-note">
            {state.filter === 'installed' ? t('No installed plugins match this filter.') : t('No plugins match “{query}”.', { query: q.trim() })}
          </div>
        ) : null}
        {visible.map((p) => {
          const busy = state.status === 'loading';
          return (
            <div
              key={p.name}
              className={`catalog-card plugin-card${detailName === p.name ? ' active' : ''}`}
              data-plugin={p.name}
              data-plugin-installed={p.installed ? 'true' : 'false'}
              data-plugin-enabled={p.enabled ? 'true' : 'false'}
              title={t('Open {name}', { name: p.name })}
              onClick={() => setDetailName(p.name)}
            >
              <div className="catalog-ico plugin">
                <PlugIcon size={17} />
              </div>
              <div className="catalog-body">
                <div className="catalog-title-row">
                  <span className="catalog-name">{p.name}</span>
                  <span className="version-badge">v{p.version}</span>
                  <span className={`src-badge src-${p.source}`}>{sourceLabel(p.source)}</span>
                </div>
                <div className="catalog-desc">{p.description}</div>
                <div className="contributes">
                  <span title={t("Contributed skills")}>
                    <SkillsIcon size={12} /> {p.skills ?? 0}
                  </span>
                  <span title={t("Contributed hooks")}>
                    <LayersIcon size={12} /> {p.hooks ?? 0}
                  </span>
                  <span title={t("Contributed MCP servers")}>
                    <PlugIcon size={12} /> {p.mcp ?? 0}
                  </span>
                  {p.author ? <span className="muted">{t("by")} {p.author}</span> : null}
                </div>
                <div className="catalog-actions">
                  {p.installed ? (
                    <>
                      <label className="switch" title={p.enabled ? t('Enabled — click to disable') : t('Disabled — click to enable')} onClick={stop}>
                        <input
                          type="checkbox"
                          data-plugin-toggle={p.name}
                          checked={!!p.enabled}
                          disabled={busy}
                          onChange={(e) => toggle(p, e.target.checked)}
                        />
                        <span className="switch-slider" />
                      </label>
                      <span className="installed-badge" data-plugin-status={p.name}>
                        <CheckIcon size={12} /> {p.enabled ? t('Enabled') : t('Disabled')}
                      </span>
                      <button
                        className="btn small ghost"
                        data-plugin-remove={p.name}
                        disabled={busy}
                        onClick={(e) => {
                          stop(e);
                          void controller.removePlugin(p.name);
                        }}
                      >
                        {t("Remove")}</button>
                    </>
                  ) : (
                    <button
                      className="btn small primary"
                      data-plugin-install={p.name}
                      disabled={busy}
                      onClick={(e) => {
                        stop(e);
                        void controller.installPlugin(p.name);
                      }}
                    >
                      {t("Install")}</button>
                  )}
                </div>
              </div>
            </div>
          );
        })}
      </div>
      {detail ? (
        <div className="modal-backdrop" onClick={() => setDetailName(null)}>
          <div className="modal catalog-modal" role="dialog" aria-modal="true" aria-label={t('Plugin {name}', { name: detail.name })} onClick={stop}>
            <div className="modal-head">
              <span className="catalog-ico plugin big">
                <PlugIcon size={20} />
              </span>
              <div className="modal-head-text">
                <div className="modal-title">
                  {detail.name} <span className="version-badge">v{detail.version}</span>
                </div>
                <div className="modal-sub">
                  <span className={`src-badge src-${detail.source}`}>{sourceLabel(detail.source)}</span>
                  {detail.author ? <span className="muted">  {t("· by")} {detail.author}</span> : null}
                </div>
              </div>
              <button className="icon-btn" data-action="close-plugin-detail" title={t("Close")} onClick={() => setDetailName(null)}>
                <CloseIcon size={14} />
              </button>
            </div>
            <p className="catalog-detail-desc">{detail.description}</p>
            <div className="contributes big">
              <span>
                <SkillsIcon size={13} /> {detail.skills ?? 0} {t("skills")}</span>
              <span>
                <LayersIcon size={13} /> {detail.hooks ?? 0} {t("hooks")}</span>
              <span>
                <PlugIcon size={13} /> {detail.mcp ?? 0} {t("MCP servers")}</span>
            </div>
            <div className="sub-head">{t("Manifest")}</div>
            <pre className="catalog-content" data-plugin-content>{detail.content || t('(no manifest content provided)')}</pre>
            <div className="apr-actions">
              {detail.installed ? (
                <>
                  <label className="switch inline" onClick={stop}>
                    <input
                      type="checkbox"
                      data-plugin-toggle={detail.name}
                      checked={!!detail.enabled}
                      onChange={(e) => toggle(detail, e.target.checked)}
                    />
                    <span className="switch-slider" />
                    <span className="switch-label">{detail.enabled ? t('Enabled') : t('Disabled')}</span>
                  </label>
                  <span className="spacer" />
                  <button className="btn ghost" data-plugin-remove={detail.name} onClick={() => void controller.removePlugin(detail.name)}>
                    {t("Remove")}</button>
                </>
              ) : (
                <>
                  <span className="spacer" />
                  <button className="btn primary" data-plugin-install={detail.name} onClick={() => void controller.installPlugin(detail.name)}>
                    {t("Install")}</button>
                </>
              )}
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
});

export { InfoIcon };
