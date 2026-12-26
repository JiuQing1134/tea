import { createRoot } from 'react-dom/client';
import { App } from './App';
import { controller } from './controller';

window.addEventListener('unhandledrejection', (e) => {
  const reason: any = e.reason;
  const msg = reason && reason.message ? reason.message : typeof reason === 'string' ? reason : String(reason);
  controller.addToast('error', `Unexpected error: ${msg}`);
});

const rootEl = document.getElementById('root');
if (rootEl) {
  createRoot(rootEl).render(<App />);
  void controller.init();
}
