import { memo, useEffect, useRef } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { sanitizeTerminalText, tailTerminalOutput, shortCwd } from '../logic';
import { localizeTerminalStatus } from '../util';
import { CloseIcon, TrashIcon, StopIcon, PlayIcon } from '../icons';
import { t } from '../i18n';

/**
 * Docked terminal panel (VS Code-style bottom dock under the editor / chat).
 * The Tauri host owns a persistent shell process (PowerShell by default, or
 * Command Prompt) with piped stdin/stdout/stderr; the panel polls
 * `terminal_state` every 250 ms while open and renders the host's bounded
 * output buffer. Toggle with the status-bar button or Ctrl+`.
 */
export const TerminalPanel = memo(function TerminalPanel() {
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
