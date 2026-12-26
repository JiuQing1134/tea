// Typed facade over the tested pure-logic ES modules that remain in dist/js.
// Keeping them as plain ESM (untouched) means `node --test` keeps importing
// the exact same files, while the new UI code is fully TypeScript.

import { RpcClient as RpcClientJs } from '../../dist/js/rpc-client.js';
import { MockTransport as MockTransportJs } from '../../dist/js/mock-transport.js';
import { createTauriHost as createTauriHostJs, createTauriTransport as createTauriTransportJs } from '../../dist/js/host-tauri.js';
import { createBrowserHost as createBrowserHostJs } from '../../dist/js/host-browser.js';
import * as storeJs from '../../dist/js/store.js';
import * as formatJs from '../../dist/js/format.js';
import * as debugUtilJs from '../../dist/js/debug-util.js';
import type { Action, AppState, RpcClientLike } from './types';

export const initialState = (): AppState => storeJs.initialState() as unknown as AppState;
export const reduce = (state: AppState, action: Action): AppState => storeJs.reduce(state, action) as unknown as AppState;
export const isBusy = (state: AppState): boolean => storeJs.isBusy(state) as boolean;

export function createRpcClient(transport: any, handlers: any): RpcClientLike {
  return new RpcClientJs(transport, handlers) as unknown as RpcClientLike;
}
export function createMockTransport(opts: any): any {
  return new MockTransportJs(opts);
}
export function createTauriHost(tauri: any): any {
  return createTauriHostJs(tauri);
}
export function createTauriTransport(tauri: any): any {
  return createTauriTransportJs(tauri);
}
export function createBrowserHost(): any {
  return createBrowserHostJs();
}

export const basename = (p: string): string => formatJs.basename(p) as string;
export const isOfficePath = (p: string): boolean => formatJs.isOfficePath(p) as boolean;
export const fmtBytes = (n: number): string => formatJs.fmtBytes(n) as string;
export const fmtDuration = (ms: number): string => formatJs.fmtDuration(ms) as string;
export const fmtTokens = (n: number): string => formatJs.fmtTokens(n) as string;
export const truncate = (s: string, n = 160): string => formatJs.truncate(s, n) as string;
export const shortJson = (v: unknown, max = 140): string => formatJs.shortJson(v, max) as string;
export const prettyJson = (v: unknown, max = 4000): string => formatJs.prettyJson(v, max) as string;
export const fmtTime = (iso: string): string => formatJs.fmtTime(iso) as string;
export const toolLabel = (name: string): string => formatJs.toolLabel(name) as string;
export const statusLabel = (status: string): string => formatJs.statusLabel(status) as string;
export const argsSummary = (name: string, args: unknown): string => formatJs.argsSummary(name, args) as string;
export const eventSummary = (ev: any): string => formatJs.eventSummary(ev) as string;
export const renderMarkdown = (text: string): string => formatJs.renderMarkdown(text) as string;
export const formatReviewNotes = (notes: any): string => formatJs.formatReviewNotes(notes) as string;

// Debug panel helpers (pure, tested by tests/debug.test.mjs).
export const parseBreakpoint = (s: string): { path: string; line: number } | null =>
  debugUtilJs.parseBreakpoint(s) as { path: string; line: number } | null;
export const formatBreakpoint = (bp: { path: string; line: number }): string => debugUtilJs.formatBreakpoint(bp) as string;
export const splitArgs = (s: string): string[] => debugUtilJs.splitArgs(s) as string[];
export const debugStatusLabel = (dbg: any): string => debugUtilJs.debugStatusLabel(dbg) as string;
