// Small presentation helpers shared by the redesigned components.
import { t } from './i18n';
import { debugStatusLabel, statusLabel, terminalStatusLabel } from './logic';

export function toMs(ts: unknown): number {
  const n = Number(ts) || 0;
  return n > 1e12 ? n : n * 1000;
}

export function fmtClock(ts: unknown): string {
  if (!ts) return '';
  const d = new Date(toMs(ts));
  if (Number.isNaN(d.getTime())) return '';
  return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false });
}

export function fmtRelative(ts: unknown): string {
  if (!ts) return '';
  const ms = toMs(ts);
  const diff = Math.max(0, Date.now() - ms);
  const min = Math.floor(diff / 60000);
  if (min < 1) return t('just now');
  if (min < 60) return t('{n}m ago', { n: min });
  const h = Math.floor(min / 60);
  if (h < 24) return t('{n}h ago', { n: h });
  const d = new Date(ms);
  return `${d.getMonth() + 1}/${d.getDate()}`;
}

export function policyLabel(mode: string | null | undefined): string {
  switch (mode || '') {
    case 'workspace-write':
      return t('Smart authorization');
    case 'read-only':
      return t('Read only');
    case 'full-access':
      return t('Full access');
    case 'mock':
      return t('Mock');
    default:
      return mode || t('Workspace write');
  }
}

export interface StatusMeta {
  label: string;
  tone: 'gray' | 'blue' | 'amber' | 'green' | 'red' | 'violet';
}

export const TASK_STATUS_META: Record<string, StatusMeta> = {
  queued: { label: 'Queued', tone: 'gray' },
  running: { label: 'Running', tone: 'blue' },
  waiting_approval: { label: 'Awaiting approval', tone: 'amber' },
  paused: { label: 'Paused', tone: 'gray' },
  done: { label: 'Done', tone: 'green' },
  failed: { label: 'Failed', tone: 'red' },
  cancelled: { label: 'Cancelled', tone: 'gray' },
};

export function taskStatusMeta(status: string | null | undefined): StatusMeta {
  const m = TASK_STATUS_META[status || ''];
  if (m) return { label: t(m.label), tone: m.tone };
  return { label: status || t('Unknown'), tone: 'gray' };
}

export function isActiveTaskStatus(status: string | null | undefined): boolean {
  return status === 'queued' || status === 'running' || status === 'waiting_approval';
}

export function defaultModelForProvider(provider: string): string {
  switch (provider) {
    case 'deepseek':
      return 'deepseek-flash';
    case 'mock':
      return 'mock-agent';
    case 'anthropic':
      return 'claude-sonnet-4-5';
    default:
      return provider || 'model';
  }
}

export function providerDisplay(provider: string): string {
  switch (provider) {
    case 'openai-compatible':
      return 'OpenAI-compatible';
    case 'deepseek':
      return 'DeepSeek';
    case 'anthropic':
      return 'Anthropic';
    case 'mock':
      return 'Mock';
    default:
      return provider || t('Provider');
  }
}

// ---- localized wrappers around the pure JS label helpers (the JS modules stay English for node --test)

/** Localize the tool-status label from format.js statusLabel(). */
export function localizeStatus(status: string): string {
  const raw = statusLabel(status);
  switch (raw) {
    case 'OK':
      return t('OK');
    case 'Error':
      return t('Error');
    case 'Timeout':
      return t('Timeout');
    case 'Denied':
      return t('Denied');
    case 'Truncated':
      return t('Truncated');
    case 'Unknown':
      return t('Unknown');
    case 'Running':
      return t('Running');
    default:
      return raw;
  }
}

/** Localize the debug session pill label from debug-util.js debugStatusLabel(). */
export function localizeDebugStatus(dbg: any): string {
  const raw = debugStatusLabel(dbg);
  if (raw === 'Idle') return t('Idle');
  if (raw === 'Paused') return t('Paused');
  if (raw === 'Running…') return t('Running…');
  if (raw === 'Exited') return t('Exited');
  if (raw === 'Terminated') return t('Terminated');
  let m = /^Exited \((-?\d+)\)$/.exec(raw);
  if (m) return t('Exited ({code})', { code: m[1] });
  m = /^Paused at (.+?) · (.+):(\d+)$/.exec(raw);
  if (m) return t('Paused at {name} · {path}:{line}', { name: m[1], path: m[2], line: m[3] });
  m = /^Paused at (.+)$/.exec(raw);
  if (m) return t('Paused at {name}', { name: m[1] });
  return raw;
}

/** Localize the terminal status label from terminal-util.js terminalStatusLabel(). */
export function localizeTerminalStatus(term: any): string {
  const raw = terminalStatusLabel(term);
  if (raw === 'Idle') return t('Idle');
  if (raw === 'Starting…') return t('Starting…');
  if (raw === 'Running') return t('Running');
  if (raw === 'Stopped') return t('Stopped');
  const m = /^Exited \((-?\d+)\)$/.exec(raw);
  if (m) return t('Exited ({code})', { code: m[1] });
  return raw;
}
