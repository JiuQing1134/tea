import { useSyncExternalStore } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import { controller } from './controller';
import { getLang, subscribeLang, t } from './i18n';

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

const rootEl = document.getElementById('root');
if (rootEl) {
  createRoot(rootEl).render(<Root />);
  void controller.init();
}
