// Small presentation helpers shared by the redesigned components.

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
  if (min < 1) return 'just now';
  if (min < 60) return `${min}m ago`;
  const h = Math.floor(min / 60);
  if (h < 24) return `${h}h ago`;
  const d = new Date(ms);
  return `${d.getMonth() + 1}/${d.getDate()}`;
}

export function policyLabel(mode: string | null | undefined): string {
  switch (mode || '') {
    case 'workspace-write':
      return 'Smart authorization';
    case 'read-only':
      return 'Read only';
    case 'full-access':
      return 'Full access';
    case 'mock':
      return 'Mock';
    default:
      return mode || 'Workspace write';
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
  return TASK_STATUS_META[status || ''] || { label: status || 'Unknown', tone: 'gray' };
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
      return 'claude';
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
      return provider || 'Provider';
  }
}
