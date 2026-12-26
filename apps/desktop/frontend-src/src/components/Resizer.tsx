import { memo, useEffect, useRef } from 'react';
import type { MouseEvent as ReactMouseEvent } from 'react';
import { useStore } from '../store';
import { t } from '../i18n';
import { applyPanelWidths, clampPanelWidth, loadPanelWidths, savePanelWidths } from '../layout';

function shellEl(): HTMLElement | null {
  return document.getElementById('shell');
}

/**
 * Drag handles on the right edge of the left sidebar and the left edge of the
 * right panel. Drag to resize (persisted in localStorage), double-click to reset
 * to the CSS default width. Handles only render while the panel is open.
 */
export const PanelResizers = memo(function PanelResizers() {
  const sidebarOpen = useStore((s) => s.ui.sidebarOpen);
  const rightOpen = useStore((s) => s.ui.rightOpen);
  const widths = useRef(loadPanelWidths());

  // Apply persisted widths on mount (App remounts on language switch, so this re-runs).
  useEffect(() => {
    const el = shellEl();
    if (el) applyPanelWidths(el, widths.current);
  }, []);

  const startDrag = (which: 'side' | 'right') => (e: ReactMouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const el = shellEl();
    if (!el) return;
    const sb = document.getElementById('sidebar');
    const rp = document.getElementById('right-panel');
    const startX = e.clientX;
    const startW = which === 'side' ? (sb ? sb.getBoundingClientRect().width : 212) : rp ? rp.getBoundingClientRect().width : 280;
    const otherW = which === 'side' ? (rightOpen && rp ? rp.getBoundingClientRect().width : 0) : sidebarOpen && sb ? sb.getBoundingClientRect().width : 0;
    const handle = e.currentTarget;
    handle.classList.add('dragging');
    document.body.classList.add('panel-resizing');
    const onMove = (ev: MouseEvent) => {
      const dx = ev.clientX - startX;
      const want = which === 'side' ? startW + dx : startW - dx;
      const w = clampPanelWidth(which, want, window.innerWidth, otherW);
      if (which === 'side') {
        el.style.setProperty('--side-w-user', w + 'px');
        el.classList.add('has-side-w');
        widths.current = { ...widths.current, side: w };
      } else {
        el.style.setProperty('--right-w-user', w + 'px');
        el.classList.add('has-right-w');
        widths.current = { ...widths.current, right: w };
      }
    };
    const onUp = () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
      handle.classList.remove('dragging');
      document.body.classList.remove('panel-resizing');
      savePanelWidths(widths.current);
    };
    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
  };

  const reset = (which: 'side' | 'right') => () => {
    const el = shellEl();
    if (!el) return;
    if (which === 'side') {
      el.style.removeProperty('--side-w-user');
      el.classList.remove('has-side-w');
      widths.current = { ...widths.current, side: undefined };
    } else {
      el.style.removeProperty('--right-w-user');
      el.classList.remove('has-right-w');
      widths.current = { ...widths.current, right: undefined };
    }
    savePanelWidths(widths.current);
  };

  return (
    <>
      {sidebarOpen ? (
        <div
          className="panel-resizer resizer-side"
          id="resizer-side"
          data-resizer="side"
          role="separator"
          aria-orientation="vertical"
          aria-label={t('Resize sidebar')}
          title={t('Drag to resize · double-click to reset')}
          onMouseDown={startDrag('side')}
          onDoubleClick={reset('side')}
        />
      ) : null}
      {rightOpen ? (
        <div
          className="panel-resizer resizer-right"
          id="resizer-right"
          data-resizer="right"
          role="separator"
          aria-orientation="vertical"
          aria-label={t('Resize right panel')}
          title={t('Drag to resize · double-click to reset')}
          onMouseDown={startDrag('right')}
          onDoubleClick={reset('right')}
        />
      ) : null}
    </>
  );
});
