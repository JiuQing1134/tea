import { memo, useEffect, useRef, useState } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { sanitizeTerminalText, tailTerminalOutput, shortCwd } from '../logic';
import { localizeTerminalStatus } from '../util';
import { CloseIcon, TrashIcon, StopIcon, PlayIcon, ArrowUpRightIcon, DockIcon, PlusIcon } from '../icons';
import { t } from '../i18n';
import type { MouseEvent as ReactMouseEvent } from 'react';

/**
 * Terminal panel with two placements that share the same host shell process:
 * - `dock`: a small collapsible dock at the bottom of the right panel (default);
 * - `editor`: a full-width editor tab in the main area.
 * The Tauri host owns a persistent shell process (PowerShell by default, or
 * Command Prompt) with piped stdin/stdout/stderr; the panel polls
 * `terminal_state` every 250 ms while open and renders the host's bounded
 * output buffer. Toggle with the status-bar button or Ctrl+`.
 */
export const TerminalPanel = memo(function TerminalPanel({ variant = 'dock' }: { variant?: 'dock' | 'editor' } = {}) {
  const term = useStore((s) => s.ui.terminal);
  const bodyRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const nearBottom = useRef(true);
  const open = term.open;
  const running = term.running;
  const starting = term.starting;
  const status = localizeTerminalStatus(term);
  const view = tailTerminalOutput(sanitizeTerminalText(term.output), 60000);

  // Poll the host buffer while the panel is visible.
  useEffect(() => {
    if (!open) return;
    void controller.terminalPoll();
    const timer = setInterval(() => {
      void controller.terminalPoll();
    }, 250);
    return () => clearInterval(timer);
  }, [open]);

  // Keep the output scrolled to the bottom while the user is near it.
  useEffect(() => {
    const el = bodyRef.current;
    if (el && nearBottom.current) el.scrollTop = el.scrollHeight;
  }, [view.text, open]);

  if (!open) return null;

  const statusKey = starting ? 'starting' : running ? 'running' : term.id ? 'exited' : 'idle';
  return (
    <section className="terminal-panel" id="terminal-panel" data-terminal-status={statusKey} aria-label={t("Terminal")}>
      <div className="term-head">
        <select
          className="term-shell"
          data-terminal-shell
          value={term.shell}
          aria-label={t("Terminal shell")}
          title={t("Shell (switching restarts a running terminal)")}
          onChange={(e) => void controller.terminalSetShell(e.target.value)}
        >
          <option value="powershell">{t("PowerShell")}</option>
          <option value="cmd">{t("Command Prompt")}</option>
        </select>
        <span className="term-cwd" title={term.cwd || t('no workspace')}>
          {shortCwd(term.cwd || t('no workspace'), 36)}
        </span>
        <span className={`term-status ${statusKey}`} data-terminal-status-label={statusKey}>
          <span className="term-dot" aria-hidden="true" />
          {status}
        </span>
        <span className="spacer" />
        {variant === 'dock' ? (
          <button
            type="button"
            className="icon-btn"
            data-action="terminal-to-editor"
            title={t('Open in editor tab')}
            onClick={() => void controller.terminalOpenInEditor()}
          >
            <ArrowUpRightIcon size={13} />
          </button>
        ) : (
          <button
            type="button"
            className="icon-btn"
            data-action="terminal-to-dock"
            title={t('Dock to sidebar')}
            onClick={() => controller.terminalDockToSidebar()}
          >
            <DockIcon size={13} />
          </button>
        )}
        <button
          type="button"
          className="icon-btn"
          data-action="terminal-clear"
          title={t("Clear output")}
          disabled={!term.id}
          onClick={() => void controller.terminalClear()}
        >
          <TrashIcon size={13} />
        </button>
        {running || starting ? (
          <button
            type="button"
            className="icon-btn"
            data-action="terminal-stop"
            title={t("Stop the shell process")}
            onClick={() => void controller.terminalStop()}
          >
            <StopIcon size={12} />
          </button>
        ) : (
          <button
            type="button"
            className="icon-btn"
            data-action="terminal-restart"
            title={t("Start / restart the shell")}
            onClick={() => void controller.terminalStart()}
          >
            <PlayIcon size={13} />
          </button>
        )}
        <button
          type="button"
          className="icon-btn"
          data-action="terminal-close"
          title={t("Close terminal panel (Ctrl+`)")}
          onClick={() => controller.terminalClose()}
        >
          <CloseIcon size={12} />
        </button>
      </div>
      <div
        className="term-output"
        id="terminal-output"
        data-terminal-output
        ref={bodyRef}
        onClick={() => inputRef.current?.focus()}
        onScroll={(e) => {
          const el = e.currentTarget;
          nearBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 36;
        }}
      >
        {view.truncated ? (
          <div className="term-truncated">{t("… earlier output hidden (showing the last 60,000 characters)")}</div>
        ) : null}
        {view.text ? (
          <pre className="term-pre">{view.text}</pre>
        ) : (
          <div className="empty-note small">
            {starting
              ? t('Starting shell…')
              : running
                ? t('Type a command below and press Enter.')
                : term.id
                  ? t('Shell exited. Press ▶ to restart.')
                  : t('Terminal is not running — press ▶ to start.')}
          </div>
        )}
      </div>
      {term.error ? (
        <div className="term-error" data-terminal-error>
          {term.error}
        </div>
      ) : null}
      <form
        className="term-input-row"
        onSubmit={(e) => {
          e.preventDefault();
          void controller.terminalSubmit();
        }}
      >
        <span className={`term-prompt${running ? '' : ' off'}`} aria-hidden="true">
          ❯
        </span>
        <input
          ref={inputRef}
          id="terminal-input"
          data-terminal-input
          className="term-input"
          value={term.input}
          placeholder={running ? t('Type a command and press Enter (↑/↓ history)') : t('Shell is not running')}
          spellCheck={false}
          autoComplete="off"
          disabled={starting}
          onChange={(e) => controller.terminalSetInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'ArrowUp') {
              e.preventDefault();
              controller.terminalHistory(-1);
            } else if (e.key === 'ArrowDown') {
              e.preventDefault();
              controller.terminalHistory(1);
            }
          }}
        />
      </form>
    </section>
  );
});

const DOCK_HEIGHT_KEY = 'tessera.ui.termDockHeight.v1';

/**
 * Bottom-right mini terminal: docked at the bottom of the right panel, default
 * 200px tall (drag the top edge to resize 120–480px; persisted).
 */
export const TerminalDock = memo(function TerminalDock() {
  const open = useStore((s) => s.ui.terminal.open);
  const [height, setHeight] = useState<number>(() => {
    try {
      const v = Number(typeof window !== 'undefined' && window.localStorage ? window.localStorage.getItem(DOCK_HEIGHT_KEY) : 0);
      if (v >= 120 && v <= 480) return v;
    } catch {
      /* ignore */
    }
    return 200;
  });
  const heightRef = useRef(height);
  heightRef.current = height;

  if (!open) return null;

  const startDrag = (e: ReactMouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = heightRef.current;
    const onMove = (ev: MouseEvent) => {
      setHeight(Math.max(120, Math.min(480, startH + (startY - ev.clientY))));
    };
    const onUp = () => {
      document.removeEventListener('mousemove', onMove);
      document.removeEventListener('mouseup', onUp);
      try {
        if (typeof window !== 'undefined' && window.localStorage) window.localStorage.setItem(DOCK_HEIGHT_KEY, String(heightRef.current));
      } catch {
        /* ignore */
      }
    };
    document.addEventListener('mousemove', onMove);
    document.addEventListener('mouseup', onUp);
  };

  return (
    <div className="term-dock" id="terminal-dock" data-terminal-dock data-terminal-dock-height={height} style={{ height }}>
      <div className="term-resize" data-terminal-resize title={t('Drag to resize')} onMouseDown={startDrag}>
        <span className="term-resize-grip" aria-hidden="true" />
      </div>
      <TerminalPanel variant="dock" />
    </div>
  );
});
