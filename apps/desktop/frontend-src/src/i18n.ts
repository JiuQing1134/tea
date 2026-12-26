// Tiny UI i18n layer: English source strings are the keys; translations live in i18n-<lang>.ts.
// Supported: 简体中文 (zh, default source of truth), English (en), 日本語 (ja), 한국어 (ko), Русский (ru),
// Français (fr), Deutsch (de). Language preference persists in localStorage; the default follows
// navigator.language. Components call `t('English text')` directly; switching language re-mounts
// <App key={lang}> in main.tsx, so no per-component subscriptions are needed.
import { ZH } from './i18n-zh';
import { JA } from './i18n-ja';
import { KO } from './i18n-ko';
import { RU } from './i18n-ru';
import { FR } from './i18n-fr';
import { DE } from './i18n-de';

export type Lang = 'en' | 'zh' | 'ja' | 'ko' | 'ru' | 'fr' | 'de';

export interface LangInfo {
  code: Lang;
  /** Native display name shown in the language picker. */
  label: string;
  /** Short badge for the status bar (native script or 2-letter code). */
  short: string;
  htmlLang: string;
}

/** All selectable UI languages, in picker order. */
export const LANGS: LangInfo[] = [
  { code: 'zh', label: '简体中文', short: '中文', htmlLang: 'zh-CN' },
  { code: 'en', label: 'English', short: 'EN', htmlLang: 'en' },
  { code: 'ja', label: '日本語', short: '日本語', htmlLang: 'ja' },
  { code: 'ko', label: '한국어', short: '한국어', htmlLang: 'ko' },
  { code: 'ru', label: 'Русский', short: 'RU', htmlLang: 'ru' },
  { code: 'fr', label: 'Français', short: 'FR', htmlLang: 'fr' },
  { code: 'de', label: 'Deutsch', short: 'DE', htmlLang: 'de' },
];

const STORAGE_KEY = 'tessera.ui.lang.v1';

const DICTS: Record<Lang, Record<string, string>> = { en: {}, zh: ZH, ja: JA, ko: KO, ru: RU, fr: FR, de: DE };

function storage(): Storage | null {
  try {
    return typeof window !== 'undefined' && window.localStorage ? window.localStorage : null;
  } catch {
    return null;
  }
}

function isLang(v: unknown): v is Lang {
  return v === 'en' || v === 'zh' || v === 'ja' || v === 'ko' || v === 'ru' || v === 'fr' || v === 'de';
}

function detectLang(): Lang {
  const saved = storage()?.getItem(STORAGE_KEY);
  if (isLang(saved)) return saved;
  const nav = (typeof navigator !== 'undefined' ? navigator.language || (navigator.languages && navigator.languages[0]) || '' : '').toLowerCase();
  const prefix = nav.split('-')[0];
  if (isLang(prefix)) return prefix;
  return 'en';
}

let current: Lang = detectLang();
const listeners = new Set<() => void>();

function htmlLangOf(lang: Lang): string {
  const info = LANGS.find((l) => l.code === lang);
  return info ? info.htmlLang : 'en';
}

function applyDocumentLang(lang: Lang): void {
  if (typeof document === 'undefined') return;
  try {
    document.documentElement.lang = htmlLangOf(lang);
  } catch {
    /* ignore */
  }
}
applyDocumentLang(current);

export function getLang(): Lang {
  return current;
}

export function setLang(lang: Lang): void {
  if (!isLang(lang)) return;
  if (lang === current) return;
  current = lang;
  try {
    storage()?.setItem(STORAGE_KEY, lang);
  } catch {
    /* ignore */
  }
  applyDocumentLang(lang);
  listeners.forEach((l) => {
    try {
      l();
    } catch {
      /* ignore */
    }
  });
}

/** Next language in LANGS order (status-bar quick switch). */
export function cycleLang(): void {
  const idx = LANGS.findIndex((l) => l.code === current);
  const next = LANGS[(idx + 1) % LANGS.length];
  setLang(next.code);
}

/** Previous/next helpers for tests and hotkeys. */
export function toggleLang(): void {
  setLang(current === 'zh' ? 'en' : 'zh');
}

export function subscribeLang(fn: () => void): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

/** Translate an English source string. Unknown keys fall back to the English key. */
export function t(key: string, vars?: Record<string, string | number>): string {
  const table = DICTS[current] || {};
  const raw = table[key];
  let s = raw === undefined || raw === null || raw === '' ? key : raw;
  if (vars) {
    for (const k of Object.keys(vars)) {
      s = s.split('{' + k + '}').join(String(vars[k]));
    }
  }
  return s;
}

/** Plural-aware translate: picks `one` when n === 1, otherwise `many`; exposes {n}/{count}. */
export function tp(n: number, one: string, many: string, vars?: Record<string, string | number>): string {
  return t(n === 1 ? one : many, { n, count: n, ...(vars || {}) });
}
