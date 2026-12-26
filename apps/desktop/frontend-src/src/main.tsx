import { useSyncExternalStore } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { controller } from './controller';
import { getLang, subscribeLang, t } from './i18n';
import { initTheme } from './theme';

window.addEventListener('unhandledrejection', (e) => {
  const reason: any = e.reason;
  const msg = reason && reason.message ? reason.message : typeof reason === 'string' ? reason : String(reason);
  controller.addToast('error', t('Unexpected error: {error}', { error: msg }));
});

/** Re-mounts <App> when the UI language changes so every t('...') string re-renders. */
function Root() {
  const lang = useSyncExternalStore(subscribeLang, getLang);
  return <App key={lang} />;
}

// Apply the persisted eye-care color theme to <html> before the first render (no flash).
initTheme();

const rootEl = document.getElementById('root');
if (rootEl) {
  // Commit the first render synchronously, then tell the Tauri host to reveal the main
  // window (it starts hidden so the user never sees a blank/black WebView2 surface while
  // the bundles load and React mounts). No-op in browser mock mode.
  flushSync(() => createRoot(rootEl).render(<Root />));
  void controller.init();
  try {
    const tauri = (window as any).__TAURI__;
    if (tauri && tauri.core && typeof tauri.core.invoke === 'function') void tauri.core.invoke('ui_ready');
  } catch {
    /* ignore */
  }
}
