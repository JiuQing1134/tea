// Rough per-model cost estimation for the per-answer stats footer.
// Token counts come from the provider's exact `usage` fields; only the money
// conversion is an estimate: prices below are configurable reference prices in
// CNY per 1,000,000 tokens. Edit this table if your provider's prices differ.
// Unknown models return null → the UI shows no cost (and says "estimate" nowhere).

export interface ModelPricing {
  /** Uncached input (cache miss) price per 1M tokens. */
  input: number;
  /** Cache-hit input price per 1M tokens. */
  cacheRead: number;
  /** Cache write price per 1M tokens. */
  cacheWrite: number;
  /** Output price per 1M tokens. */
  output: number;
  /** Context window in tokens (shown in the model picker). */
  contextWindow?: number;
}

export const PRICING: Record<string, ModelPricing> = {
  // DeepSeek reference prices (CNY / 1M tokens); update when prices change.
  'deepseek-flash': { input: 2, cacheRead: 0.5, cacheWrite: 2, output: 8, contextWindow: 128000 },
  'deepseek-v4-pro': { input: 4, cacheRead: 1, cacheWrite: 4, output: 16, contextWindow: 128000 },
  // Demo prices for the browser mock model only (so the mock UI can show the cost estimate).
  'mock-agent': { input: 1, cacheRead: 0.25, cacheWrite: 1, output: 4, contextWindow: 32000 },
};

export function pricingFor(model: string): ModelPricing | null {
  const m = String(model || '')
    .trim()
    .toLowerCase();
  if (!m) return null;
  if (PRICING[m]) return PRICING[m];
  // Tolerate provider prefixes like "deepseek/deepseek-flash".
  for (const k of Object.keys(PRICING)) {
    if (m === k || m.endsWith('/' + k) || m.includes(k)) return PRICING[k];
  }
  return null;
}

/** Estimated cost in CNY for one usage record `{input_tokens, cache_read_tokens, cache_creation_tokens, output_tokens}`. */
export function estimateCostCny(usage: any, model: string): number | null {
  const p = pricingFor(model);
  if (!p || !usage) return null;
  const inp = Number(usage.input_tokens) || 0;
  const cr = Number(usage.cache_read_tokens) || 0;
  const cw = Number(usage.cache_creation_tokens) || 0;
  const out = Number(usage.output_tokens) || 0;
  if (inp + cr + cw + out <= 0) return null;
  return (inp * p.input + cr * p.cacheRead + cw * p.cacheWrite + out * p.output) / 1_000_000;
}

/** Compact CNY formatting: ¥0.0123 / ¥0.12 / ¥1.23. */
export function fmtCny(v: number): string {
  if (!Number.isFinite(v) || v <= 0) return '¥0';
  if (v >= 1) return '¥' + v.toFixed(2);
  if (v >= 0.01) return '¥' + v.toFixed(3);
  return '¥' + v.toFixed(4);
}

/** Tokens/sec from output token count and elapsed milliseconds (0 when unknown). */
export function tokensPerSecond(outputTokens: number, elapsedMs: number): number {
  if (!(outputTokens > 0) || !(elapsedMs > 0)) return 0;
  return outputTokens / (elapsedMs / 1000);
}

/** Context window (tokens) for a known model, or null when unknown. */
export function contextWindowFor(model: string): number | null {
  const p = pricingFor(model);
  return p && p.contextWindow && p.contextWindow > 0 ? p.contextWindow : null;
}

/** Compact token counts: 32000 → 32k, 128000 → 128k, 1000000 → 1M. */
export function fmtTokensShort(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0';
  if (n >= 1_000_000) return `${Number((n / 1_000_000).toFixed(1))}M`;
  if (n >= 1000) return `${Number((n / 1000).toFixed(1))}k`;
  return String(Math.round(n));
}
