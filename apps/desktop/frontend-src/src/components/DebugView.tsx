import { memo, useEffect, useState } from 'react';
import { useStore } from '../store';
import { controller } from '../controller';
import { formatBreakpoint } from '../logic';
import { localizeDebugStatus } from '../util';
import { CollapsibleSection } from './Collapsible';
import {
  PlayIcon,
  StopIcon,
  CloseIcon,
  TrashIcon,
  PauseIcon,
  StepOverIcon,
  StepIntoIcon,
  StepOutIcon,
  RefreshIcon,
  CheckIcon,
  EditIcon,
} from '../icons';
import { t } from '../i18n';

function clock(at: number): string {
  const d = new Date(at);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/**
 * Sidebar "Debug" view: launch a DAP session through the Tauri host
 * (`debug_launch` / `debug_action` / `debug_state`, mocked in host-browser.js),
 * manage breakpoints (verified ✓ / ✗ after launch), step through the program,
 * inspect the call stack + locals, evaluate expressions and read the output log.
 */
export const DebugView = memo(function DebugView() {
  const dbg = useStore((s) => s.ui.debug);
  const tabs = useStore((s) => s.ui.tabs);
  const activeTab = useStore((s) => s.ui.activeTab);
  const [bpInput, setBpInput] = useState('');
  const [editingBp, setEditingBp] = useState<string | null>(null);
  const [condDraft, setCondDraft] = useState('');

  useEffect(() => {
    void controller.debugRefreshState();
    controller.debugPrefillProgram();
  }, []);

  const activeFile = tabs.find((t) => t.id === activeTab && t.kind === 'file');
  const hasFileTab = !!(activeFile && activeFile.path);
  const pill = localizeDebugStatus(dbg);
  const statusKey = dbg.session ? dbg.status : 'idle';
  const verifiedCount = dbg.breakpoints.filter((b) => b.verified === true).length;
  const stopped = dbg.status === 'stopped';
  const live = dbg.session && dbg.running;
  const canStep = stopped && !dbg.busy;
  const canPause = dbg.session && dbg.status === 'running' && !dbg.busy;
  const canEval = stopped && !dbg.busy;
  const exitCode = dbg.exited ? dbg.exited.code : null;

  const submitBreakpoint = () => {
    const text = bpInput.trim();
    if (!text) return;
    if (controller.debugAddBreakpoint(text)) setBpInput('');
  };

  return (
    <div className="debug-view" id="debug-view" data-debug-status={statusKey}>
      <div className="dbg-status-row">
        <span
          className={`dbg-pill ${statusKey}`}
          data-debug-pill
          data-debug-state={statusKey}
          title={pill}
        >
          <span className="dbg-pill-dot" aria-hidden="true" />
          <span className="dbg-pill-text">{pill}</span>
        </span>
        {dbg.session && dbg.adapter ? (
          <span className="dbg-adapter" data-debug-adapter-label title={t('Debug adapter: {adapter}', { adapter: dbg.adapter })}>
            {dbg.adapter}
          </span>
        ) : null}
        {dbg.busy ? <span className="spinner small" data-debug-busy aria-label={t("debug adapter busy")} /> : null}
      </div>

      {dbg.sessions.length > 0 ? (
        <div className="dbg-sessions" id="debug-sessions" role="tablist" aria-label={t("Debug sessions")}>
          {dbg.sessions.map((s) => {
            const active = s.session_id === dbg.activeSessionId;
            const name = (s.program || s.session_id).split(/[\\/]/).pop() || s.session_id;
            return (
              <div
                key={s.session_id}
                className={`dbg-session${active ? ' active' : ''} state-${s.state}`}
                data-debug-session={s.session_id}
                data-debug-session-active={active ? 'true' : 'false'}
                title={`${s.session_id} · ${s.program} · ${t(s.state)}${s.adapter ? ` · ${s.adapter}` : ''}`}
              >
                <button
                  type="button"
                  className="dbg-session-main"
                  role="tab"
                  aria-selected={active}
                  data-action="debug-select-session"
                  onClick={() => void controller.debugSelectSession(s.session_id)}
                >
                  <span className={`dbg-session-dot ${s.state}`} aria-hidden="true" />
                  <span className="dbg-session-name">{name}</span>
                  <span className="dbg-session-state">{t(s.state)}</span>
                </button>
                <button
                  type="button"
                  className="icon-btn dbg-session-close"
                  data-action="debug-close-session"
                  title={t('Terminate session {id} ({program})', { id: s.session_id, program: s.program })}
                  onClick={(e) => {
                    e.stopPropagation();
                    void controller.debugStop(s.session_id);
                  }}
                >
                  <CloseIcon size={10} />
                </button>
              </div>
            );
          })}
        </div>
      ) : null}

      <div className="debug-scroll">
        <CollapsibleSection id="debug-launch" title={t("Launch")} className="debug-section" headClassName="debug-head">
          <div className="dbg-form">
            <div className="dbg-inline-row dbg-two">
              <label className="dbg-field dbg-grow">
                <span>{t("Program")}</span>
                <input
                  id="debug-program"
                  data-debug-program
                  value={dbg.form.program}
                  placeholder={t("examples/demo.py")}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => controller.debugSetForm({ program: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      void controller.debugLaunch();
                    }
                  }}
                />
              </label>
              <label className="dbg-field dbg-args-field">
                <span>{t("Arguments")}</span>
                <input
                  id="debug-args"
                  data-debug-args
                  value={dbg.form.args}
                  placeholder={t("--flag value")}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => controller.debugSetForm({ args: e.target.value })}
                />
              </label>
            </div>
            <div className="dbg-inline-row">
              <label className="dbg-field dbg-grow">
                <span>{t("Adapter (optional)")}</span>
                <input
                  id="debug-adapter"
                  data-debug-adapter
                  value={dbg.form.adapter}
                  placeholder={t("auto: debugpy · lldb-dap")}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(e) => controller.debugSetForm({ adapter: e.target.value })}
                />
              </label>
              <label className="dbg-check dbg-check-inline" title={t("Stop at the first line before running")}>
                <input
                  type="checkbox"
                  data-debug-stop-entry
                  checked={dbg.form.stop_on_entry}
                  onChange={(e) => controller.debugSetForm({ stop_on_entry: e.target.checked })}
                />
                <span>{t("Stop on entry")}</span>
              </label>
            </div>
            <div className="dbg-btn-row">
              <button
                type="button"
                className="btn small primary"
                data-action="debug-launch"
                disabled={dbg.busy || !dbg.form.program.trim()}
                title={t("Launch a new debug session (F5) — existing sessions stay open")}
                onClick={() => void controller.debugLaunch()}
              >
                <PlayIcon size={12} /> {t("Launch")}</button>
              <button
                type="button"
                className="btn small"
                data-action="debug-stop"
                disabled={dbg.busy || !dbg.session}
                title={t("Terminate the active debug session (Shift+F5)")}
                onClick={() => void controller.debugStop()}
              >
                <StopIcon size={11} /> {t("Stop")}</button>
            </div>
            {dbg.error ? (
              <div className="error-note dbg-error" data-debug-error>
                {dbg.error}
              </div>
            ) : null}
          </div>
        </CollapsibleSection>

        <CollapsibleSection
          id="debug-breakpoints"
          title={t("Breakpoints")}
          badge={dbg.breakpoints.length ? `${verifiedCount}/${dbg.breakpoints.length}` : 0}
          className="debug-section"
          headClassName="debug-head"
          actions={
            dbg.breakpoints.length ? (
              <button
                type="button"
                className="icon-btn"
                data-action="debug-clear-bps"
                title={t("Clear all breakpoints")}
                onClick={() => controller.debugClearBreakpoints()}
              >
                <TrashIcon size={13} />
              </button>
            ) : null
          }
        >
          <div className="dbg-bp-form">
            <input
              id="debug-bp-input"
              data-debug-bp-input
              value={bpInput}
              placeholder={t("path:line  e.g. examples/demo.py:3")}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => setBpInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  submitBreakpoint();
                }
              }}
            />
            <button
              type="button"
              className="btn small"
              data-action="debug-add-bp"
              disabled={!bpInput.trim()}
              title={t("Add the breakpoint typed above")}
              onClick={submitBreakpoint}
            >
              {t("Add")}</button>
          </div>
          <button
            type="button"
            className="btn small dbg-cursor-btn"
            data-action="debug-add-bp-cursor"
            disabled={!hasFileTab}
            title={
              hasFileTab && activeFile && activeFile.path
                ? t('Add a breakpoint at the editor cursor in {path}', { path: activeFile.path })
                : t('Open a source file tab to add a breakpoint at the cursor')
            }
            onClick={() => controller.debugAddBreakpointAtCursor()}
          >
            <CheckIcon size={12} /> {t("Add at cursor")}{hasFileTab && activeFile && activeFile.path ? <span className="dbg-cursor-file">{activeFile.title}</span> : null}
          </button>
          <div className="dbg-bp-list" id="debug-bp-list">
            {dbg.breakpoints.length === 0 ? (
              <div className="empty-note small">
                {t("No breakpoints. Click the gutter dot column in the editor, use")}<b>{t("Add at cursor")}</b>{t(", or type")} <code>{t("path:line")}</code>.
              </div>
            ) : (
              dbg.breakpoints.map((b) => {
                const state = b.verified === true ? 'verified' : b.verified === false ? 'rejected' : 'pending';
                const spec = formatBreakpoint(b);
                const base = `${b.path}:${b.line}`;
                const editing = editingBp === base;
                return (
                  <div className="dbg-bp-item" key={base}>
                    <div className={`dbg-bp ${state}`} data-debug-bp={base} data-verified={state}>
                      <span className="dbg-bp-mark" title={state === 'verified' ? t('Verified by adapter') : state === 'rejected' ? t('Rejected by adapter') : t('Not verified yet')}>
                        {state === 'verified' ? '●' : state === 'rejected' ? '✕' : '○'}
                      </span>
                      <span className="dbg-bp-path" title={spec}>
                        <span className="dbg-bp-file">{b.path.split('/').pop()}</span>
                        <span className="dbg-bp-loc">:{b.line}</span>
                      </span>
                      {b.condition ? (
                        <span className="dbg-bp-cond" data-debug-bp-cond title={t('Condition: {condition}', { condition: b.condition })}>
                          {t("if")}{b.condition}
                        </span>
                      ) : null}
                      <button
                        type="button"
                        className={`icon-btn dbg-bp-cond-btn${b.condition ? ' active' : ''}`}
                        data-action="debug-edit-bp-cond"
                        title={b.condition ? t('Edit condition ({condition})', { condition: b.condition }) : t('Add a condition to this breakpoint')}
                        onClick={() => {
                          setEditingBp(editing ? null : base);
                          setCondDraft(b.condition || '');
                        }}
                      >
                        <EditIcon size={12} />
                      </button>
                      <button
                        type="button"
                        className="icon-btn dbg-bp-remove"
                        data-action="debug-remove-bp"
                        title={t('Remove breakpoint {spec}', { spec })}
                        onClick={() => controller.debugRemoveBreakpoint(b.path, b.line)}
                      >
                        <CloseIcon size={11} />
                      </button>
                    </div>
                    {editing ? (
                      <form
                        className="dbg-bp-cond-form"
                        onSubmit={(e) => {
                          e.preventDefault();
                          controller.debugSetBreakpointCondition(b.path, b.line, condDraft);
                          setEditingBp(null);
                        }}
                      >
                        <input
                          data-debug-bp-cond-input
                          value={condDraft}
                          autoFocus
                          spellCheck={false}
                          autoComplete="off"
                          placeholder={t("condition, e.g. a > 2 (empty = unconditional)")}
                          aria-label={t('Condition for breakpoint {bp}', { bp: base })}
                          onChange={(e) => setCondDraft(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === 'Escape') {
                              e.preventDefault();
                              setEditingBp(null);
                            }
                          }}
                        />
                        <button type="submit" className="btn small primary" data-action="debug-save-bp-cond" title={t("Save condition")}>
                          {t("Save")}</button>
                        <button
                          type="button"
                          className="btn small"
                          data-action="debug-cancel-bp-cond"
                          title={t("Cancel")}
                          onClick={() => setEditingBp(null)}
                        >
                          {t("Cancel")}</button>
                      </form>
                    ) : null}
                  </div>
                );
              })
            )}
          </div>
        </CollapsibleSection>

        <CollapsibleSection
          id="debug-controls"
          title={t("Debugger")}
          badge={
            stopped && dbg.stopped ? (
              <span title={dbg.stopped.description || dbg.stopped.reason}>{dbg.stopped.reason}</span>
            ) : undefined
          }
          className="debug-section"
          headClassName="debug-head"
        >
          <div className="dbg-controls" role="toolbar" aria-label={t("Debugger controls")}>
            <button
              type="button"
              className="btn small dbg-ctl soft-blue"
              data-action="debug-continue"
              disabled={!canStep}
              title={t("Continue (F5) — run to next breakpoint or exit")}
              onClick={() => void controller.debugContinue()}
            >
              <PlayIcon size={12} /> {t("Continue")}</button>
            <button
              type="button"
              className="btn small dbg-ctl"
              data-action="debug-next"
              disabled={!canStep}
              title={t("Step over the next line (F10)")}
              onClick={() => void controller.debugNext()}
            >
              <StepOverIcon size={12} /> {t("Next")}</button>
            <button
              type="button"
              className="btn small dbg-ctl"
              data-action="debug-step-in"
              disabled={!canStep}
              title={t("Step into a call (F11)")}
              onClick={() => void controller.debugStepIn()}
            >
              <StepIntoIcon size={12} /> {t("Step In")}</button>
            <button
              type="button"
              className="btn small dbg-ctl"
              data-action="debug-step-out"
              disabled={!canStep}
              title={t("Step out of the current function (Shift+F11)")}
              onClick={() => void controller.debugStepOut()}
            >
              <StepOutIcon size={12} /> {t("Step Out")}</button>
            <button
              type="button"
              className="btn small dbg-ctl"
              data-action="debug-pause"
              disabled={!canPause}
              title={t("Pause a running program")}
              onClick={() => void controller.debugPause()}
            >
              <PauseIcon size={12} /> {t("Pause")}</button>
          </div>
          {dbg.status === 'exited' ? (
            <div className="dbg-exited" data-debug-exited>
              {t("Program exited")}{exitCode !== null && exitCode !== undefined ? t(' (code {code})', { code: exitCode }) : ''}
              {dbg.exited && dbg.exited.detail ? ` — ${dbg.exited.detail}` : ''}
            </div>
          ) : null}
          {live && dbg.status === 'running' ? (
            <div className="dbg-running-note" data-debug-running>
              {t("Running… press Pause to interrupt.")}</div>
          ) : null}
          {!dbg.session ? (
            <div className="empty-note small">{t("No active session. Launch a program to start debugging.")}</div>
          ) : null}
        </CollapsibleSection>

        <CollapsibleSection
          id="debug-stack"
          title={t("Call Stack")}
          badge={dbg.frames.length}
          className="debug-section"
          headClassName="debug-head"
          actions={
            dbg.session ? (
              <button
                type="button"
                className="icon-btn"
                data-action="debug-refresh-stack"
                title={t("Refresh frames + locals from the adapter")}
                onClick={() => void controller.debugRefreshState()}
              >
                <RefreshIcon size={13} />
              </button>
            ) : null
          }
        >
          <div className="dbg-frames" id="debug-frames">
            {dbg.frames.length === 0 ? (
              <div className="empty-note small">
                {stopped ? t('No frames reported.') : dbg.session ? t('Frames appear here when the program is paused.') : t('Paused frames will appear here.')}
              </div>
            ) : (
              dbg.frames.map((f, i) => {
                const sel = dbg.selectedFrameId === f.id;
                return (
                  <button
                    type="button"
                    key={`${f.id}:${f.line}:${i}`}
                    className={`dbg-frame${sel ? ' active' : ''}`}
                    data-debug-frame={f.id}
                    data-frame-line={f.line}
                    data-frame-path={f.path}
                    data-frame-name={f.name}
                    title={t('{path}:{line}:{column} — click to open and load its locals', { path: f.path, line: f.line, column: f.column })}
                    onClick={() => void controller.debugSelectFrame(f)}
                  >
                    <span className="dbg-frame-ix">{i + 1}</span>
                    <span className="dbg-frame-body">
                      <span className="dbg-frame-name">{f.name}</span>
                      <span className="dbg-frame-loc">
                        {f.path}:{f.line}
                      </span>
                    </span>
                  </button>
                );
              })
            )}
          </div>
        </CollapsibleSection>

        <CollapsibleSection id="debug-vars" title={t("Variables")} badge={dbg.locals.length} className="debug-section" headClassName="debug-head">
          <div className="dbg-locals" id="debug-locals">
            {dbg.locals.length === 0 ? (
              <div className="empty-note small">{stopped ? t('No locals in the selected scope.') : t('Locals appear here when the program is paused.')}</div>
            ) : (
              dbg.locals.map((l, i) => (
                <div className="dbg-local" key={`${l.name}:${i}`} data-debug-local={l.name}>
                  <span className="dbg-local-name">{l.name}</span>
                  <span className="dbg-local-eq">=</span>
                  <span className="dbg-local-val">{l.value}</span>
                  {l.type ? <span className="dbg-local-type">{l.type}</span> : null}
                </div>
              ))
            )}
          </div>
        </CollapsibleSection>

        <CollapsibleSection id="debug-eval" title={t("Evaluate / Watch")} badge={dbg.watches.length} className="debug-section" headClassName="debug-head">
          <form
            className="dbg-eval-form"
            onSubmit={(e) => {
              e.preventDefault();
              void controller.debugEvaluate();
            }}
          >
            <input
              id="debug-eval-input"
              data-debug-eval-input
              value={dbg.evalInput}
              placeholder={stopped ? t('Expression, e.g. a*b') : t('Pause the program to evaluate')}
              spellCheck={false}
              autoComplete="off"
              onChange={(e) => controller.debugSetEvalInput(e.target.value)}
            />
            <button
              type="submit"
              className="btn small primary"
              data-action="debug-evaluate"
              disabled={!canEval || !dbg.evalInput.trim()}
              title={t("Evaluate in the selected stack frame")}
            >
              {t("Evaluate")}</button>
          </form>
          <div className="dbg-watches" id="debug-watches">
            {dbg.watches.length === 0 ? (
              <div className="empty-note small">{t("No evaluated expressions yet.")}</div>
            ) : (
              dbg.watches.map((w, i) => (
                <div
                  className={`dbg-watch${w.error !== undefined ? ' err' : ''}`}
                  key={`${w.expression}:${i}`}
                  data-debug-watch={w.expression}
                >
                  <code className="dbg-watch-expr">{w.expression}</code>
                  <span className="dbg-watch-arrow">→</span>
                  {w.error !== undefined ? (
                    <span className="dbg-watch-err" data-debug-watch-error>
                      {w.error}
                    </span>
                  ) : (
                    <span className="dbg-watch-val" data-debug-watch-result>
                      {w.result}
                    </span>
                  )}
                </div>
              ))
            )}
          </div>
        </CollapsibleSection>

        <CollapsibleSection
          id="debug-output"
          title={t("Output")}
          badge={dbg.log.length}
          defaultOpen={false}
          className="debug-section"
          headClassName="debug-head"
        >
          <div className="dbg-log" id="debug-log">
            {dbg.log.length === 0 ? (
              <div className="empty-note small">{t("Launch and step events are logged here.")}</div>
            ) : (
              dbg.log.map((e) => (
                <div className={`dbg-log-row ${e.kind}`} key={e.id} data-debug-log-row={e.kind}>
                  <span className="dbg-log-time">{clock(e.at)}</span>
                  <span className="dbg-log-text">{e.text}</span>
                </div>
              ))
            )}
          </div>
        </CollapsibleSection>
      </div>
    </div>
  );
});
