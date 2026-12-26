import { memo, useMemo, useState } from 'react';
import { useStore } from '../store';
import { useCollapsed } from '../collapse';
import { controller } from '../controller';
import { fmtTokens, fmtDuration } from '../logic';
import {
  BrandMark,
  PlusIcon,
  PanelRightIcon,
  RefreshIcon,
  SearchIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ClockIcon,
  CheckCircleIcon,
  XCircleIcon,
  WarnIcon,
  FolderIcon,
  FileIcon,
  BackIcon,
  PlayIcon,
  SendIcon,
  StopIcon,
  CloseIcon,
  EditIcon,
  BranchIcon,
  ChangesIcon,
} from '../icons';
import { fmtClock, fmtRelative, isActiveTaskStatus, taskStatusMeta } from '../util';
import { ActivityPanel } from './BottomPanel';
import { TerminalPanel } from './TerminalPanel';
import type { Item, Task } from '../types';
import { t, tp } from '../i18n';

function StatusGlyph({ status }: { status: string }) {
  if (status === 'waiting_approval') return <span className="status-dot amber pulse" />;
  if (status === 'running') return <span className="spinner small" />;
  if (status === 'queued') return <span className="status-dot hollow" />;
  if (status === 'done') return <CheckCircleIcon size={15} className="ico-green" />;
  if (status === 'failed') return <XCircleIcon size={15} className="ico-red" />;
  if (status === 'paused') return <span className="status-pause" aria-hidden="true">❚❚</span>;
  return <CloseIcon size={13} className="ico-muted" />;
}

const TaskRow = memo(function TaskRow({ task }: { task: Task }) {
  const meta = taskStatusMeta(task.status);
  return (
    <button className="task-row" data-task-row={task.id} title={task.title} onClick={() => controller.openTask(task.id)}>
      <span className={`task-row-ico tone-${meta.tone}`}>
        <StatusGlyph status={task.status} />
      </span>
      <span className="task-row-main">
        <span className="task-row-title">{task.title}</span>
        <span className={`task-row-status tone-${meta.tone}`}>{meta.label}</span>
      </span>
      <span className="task-row-time">{fmtClock(task.created_at)}</span>
    </button>
  );
});

const MaterialsBlock = memo(function MaterialsBlock({ itemId, files }: { itemId: string; files: string[] }) {
  const [open, toggle] = useCollapsed(`materials:${itemId}`);
  return (
    <div className={`materials collapsible-inline${open ? '' : ' collapsed'}`} data-collapsible={`materials:${itemId}`}>
      <button
        type="button"
        className="materials-label collapse-inline-head"
        data-collapse-toggle={`materials:${itemId}`}
        aria-expanded={open}
        title={open ? t('Collapse materials') : t('Expand materials')}
        onClick={toggle}
      >
        <span className="collapse-chev" aria-hidden="true">
          {open ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
        </span>
        {t("Materials")}<span className="collapse-badge">{files.length}</span>
      </button>
      {open ? (
        <div className="material-chips">
          {files.map((f) => (
            <button key={f} className="material-chip" data-material-file={f} title={t('Open {file}', { file: f })} onClick={() => void controller.openFile(f)}>
              <FileIcon size={12} />
              <span>{f}</span>
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
});

const ItemCard = memo(function ItemCard({ item, tasks }: { item: Item; tasks: Task[] }) {
  const expanded = useStore((s) => s.ui.itemExpanded[item.id] !== false);
  const activeCount = tasks.filter((t) => isActiveTaskStatus(t.status)).length;
  const files = useMemo(() => {
    const set = new Set<string>();
    for (const t of tasks) {
      for (const f of t.report?.files || []) set.add(f);
    }
    return [...set];
  }, [tasks]);
  const waiting = tasks.some((t) => t.status === 'waiting_approval');
  return (
    <div className={`item-card${activeCount ? ' active' : ''}`} data-item={item.id}>
      <div className="item-head">
        <button
          type="button"
          className="item-head-toggle"
          data-item-toggle={item.id}
          aria-expanded={expanded}
          title={expanded ? t('Collapse item') : t('Expand item')}
          onClick={() => controller.toggleItemExpanded(item.id)}
        >
          <span className="item-chevron">{expanded ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}</span>
          <span className="item-head-main">
            <span className="item-title-row">
              <span className="item-title" title={item.title}>
                {item.title}
              </span>
              <span className="item-count">· {tp(tasks.length, '{n} task', '{n} tasks')}</span>
            </span>
            {item.goal ? <span className="item-goal">{item.goal}</span> : null}
          </span>
        </button>
        {activeCount > 0 ? (
          <span className={`item-state ${waiting ? 'amber' : 'blue'}`}>
            {waiting ? <span className="status-dot amber pulse" /> : <span className="spinner small" />}
            {waiting ? t('{n} to handle', { n: activeCount }) : t('{n} running', { n: activeCount })}
          </span>
        ) : (
          <span className="item-state muted">{fmtRelative(item.updated_at)}</span>
        )}
        <button className="icon-btn item-edit-btn" data-item-edit={item.id} title={t("Edit item")} onClick={() => controller.openItemModal(item)}>
          <EditIcon size={13} />
        </button>
      </div>
      {expanded ? (
        <div className="item-body">
          {tasks.length === 0 ? <div className="item-empty">{t("No tasks yet — switch the composer to Task and send one.")}</div> : null}
          {tasks.map((t) => (
            <TaskRow key={t.id} task={t} />
          ))}
          {files.length > 0 ? <MaterialsBlock itemId={item.id} files={files} /> : null}
        </div>
      ) : null}
    </div>
  );
});

const ItemsTab = memo(function ItemsTab() {
  const items = useStore((s) => s.app.orch.items);
  const tasks = useStore((s) => s.app.orch.tasks);
  const search = useStore((s) => s.ui.itemSearch);
  const selectedItem = useStore((s) => s.ui.taskItemId);

  const byItem = useMemo(() => {
    const m: Record<string, Task[]> = {};
    for (const t of tasks) {
      (m[t.item_id] || (m[t.item_id] = [])).push(t);
    }
    return m;
  }, [tasks]);

  const q = search.trim().toLowerCase();
  const filtered = useMemo(() => {
    if (!q) return items;
    return items.filter((it) => {
      if (it.title.toLowerCase().includes(q) || (it.goal || '').toLowerCase().includes(q)) return true;
      return (byItem[it.id] || []).some((t) => t.title.toLowerCase().includes(q));
    });
  }, [items, byItem, q]);

  const groups = useMemo(() => {
    const inProgress: Item[] = [];
    const idle: Item[] = [];
    for (const it of filtered) {
      const ts = byItem[it.id] || [];
      if (ts.some((t) => isActiveTaskStatus(t.status))) inProgress.push(it);
      else idle.push(it);
    }
    return { inProgress, idle };
  }, [filtered, byItem]);

  const totalActive = tasks.filter((t) => isActiveTaskStatus(t.status)).length;
  const [progressOpen, toggleProgress] = useCollapsed('rp-group:inprogress');
  const [idleOpen, toggleIdle] = useCollapsed('rp-group:idle');

  return (
    <div className="items-tab" id="items-tab">
      <div className="rp-search">
        <SearchIcon size={14} />
        <input
          id="item-search-input"
          data-item-search
          value={search}
          placeholder={t("Search items and tasks…")}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => controller.setItemSearch(e.target.value)}
        />
        {search ? (
          <button className="icon-btn" title={t("Clear search")} onClick={() => controller.setItemSearch('')}>
            <CloseIcon size={12} />
          </button>
        ) : null}
      </div>
      {items.length === 0 ? (
        <div className="rp-empty">
          <div className="rp-empty-ico">
            <FolderIcon size={20} />
          </div>
          <div className="rp-empty-title">{t("No items yet")}</div>
          <div className="rp-empty-text">{t("Items group related tasks and their delivered files. Create one, or dispatch a task — it is filed under Inbox.")}</div>
          <button className="btn small primary" data-action="new-item-empty" onClick={() => controller.openItemModal(null)}>
            <PlusIcon size={13} /> {t("New item")}</button>
        </div>
      ) : null}
      {filtered.length === 0 && items.length > 0 ? <div className="empty-note">{t("No items match “")}{search.trim()}”.</div> : null}
      {groups.inProgress.length > 0 ? (
        <div className={`item-group${progressOpen ? '' : ' group-collapsed'}`}>
          <button
            type="button"
            className="item-group-head item-group-toggle"
            data-collapse-toggle="rp-group:inprogress"
            aria-expanded={progressOpen}
            title={progressOpen ? t('Collapse group') : t('Expand group')}
            onClick={toggleProgress}
          >
            <span className="collapse-chev" aria-hidden="true">
              {progressOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
            </span>
            <span>{t("In progress")}</span>
            <span className="group-badge">{totalActive}</span>
          </button>
          {progressOpen
            ? groups.inProgress.map((it) => <ItemCard key={it.id} item={it} tasks={byItem[it.id] || []} />)
            : null}
        </div>
      ) : null}
      {groups.idle.length > 0 ? (
        <div className={`item-group${idleOpen ? '' : ' group-collapsed'}`}>
          <button
            type="button"
            className="item-group-head item-group-toggle"
            data-collapse-toggle="rp-group:idle"
            aria-expanded={idleOpen}
            title={idleOpen ? t('Collapse group') : t('Expand group')}
            onClick={toggleIdle}
          >
            <span className="collapse-chev" aria-hidden="true">
              {idleOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
            </span>
            <span>{groups.inProgress.length ? t('Ended') : t('Items')}</span>
            <span className="group-count">{groups.idle.length}</span>
          </button>
          {idleOpen
            ? groups.idle.map((it) => <ItemCard key={it.id} item={it} tasks={byItem[it.id] || []} />)
            : null}
        </div>
      ) : null}
      {selectedItem ? null : null}
    </div>
  );
});

const ReportBlock = memo(function ReportBlock({ task }: { task: Task }) {
  const r = task.report;
  const [open, toggle] = useCollapsed('td:report');
  const [filesOpen, toggleFiles] = useCollapsed('td:report:files');
  const [verifyOpen, toggleVerify] = useCollapsed('td:report:verify');
  const [risksOpen, toggleRisks] = useCollapsed('td:report:risks');
  if (!r) return null;
  return (
    <div className={`report-block collapsible-inline${open ? '' : ' collapsed'}`} data-collapsible="td:report">
      <button
        type="button"
        className="sub-head td-collapse-head report-toggle"
        data-collapse-toggle="td:report"
        aria-expanded={open}
        title={open ? t('Collapse report') : t('Expand report')}
        onClick={toggle}
      >
        <span className="collapse-chev" aria-hidden="true">
          {open ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
        </span>
        {t("Report")}</button>
      {open ? (
        <div className="collapse-body">
          {r.summary ? <p className="report-summary">{r.summary}</p> : null}
          {r.files && r.files.length ? (
            <div className="report-sub">
              <button
                type="button"
                className="report-label td-collapse-head"
                data-collapse-toggle="td:report:files"
                aria-expanded={filesOpen}
                onClick={toggleFiles}
              >
                <span className="collapse-chev" aria-hidden="true">
                  {filesOpen ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
                </span>
                {t("Files")}<span className="collapse-badge">{r.files.length}</span>
              </button>
              {filesOpen ? (
                <div className="material-chips">
                  {r.files.map((f) => (
                    <button key={f} className="material-chip" data-material-file={f} title={t('Open {file}', { file: f })} onClick={() => void controller.openFile(f)}>
                      <FileIcon size={12} />
                      <span>{f}</span>
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
          ) : null}
          {r.verification && r.verification.length ? (
            <div className="report-sub">
              <button
                type="button"
                className="report-label td-collapse-head"
                data-collapse-toggle="td:report:verify"
                aria-expanded={verifyOpen}
                onClick={toggleVerify}
              >
                <span className="collapse-chev" aria-hidden="true">
                  {verifyOpen ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
                </span>
                {t("Verification")}<span className="collapse-badge">{r.verification.length}</span>
              </button>
              {verifyOpen ? (
                <ul className="report-list verify-list">
                  {r.verification.map((v, i) => (
                    <li key={i}>
                      <CheckCircleIcon size={13} className="ico-green" /> <span>{v}</span>
                    </li>
                  ))}
                </ul>
              ) : null}
            </div>
          ) : null}
          {r.risks && r.risks.length ? (
            <div className="report-sub">
              <button
                type="button"
                className="report-label td-collapse-head"
                data-collapse-toggle="td:report:risks"
                aria-expanded={risksOpen}
                onClick={toggleRisks}
              >
                <span className="collapse-chev" aria-hidden="true">
                  {risksOpen ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
                </span>
                {t("Risks")}<span className="collapse-badge">{r.risks.length}</span>
              </button>
              {risksOpen ? (
                <ul className="report-list risk-list">
                  {r.risks.map((v, i) => (
                    <li key={i}>
                      <WarnIcon size={13} className="ico-amber" /> <span>{v}</span>
                    </li>
                  ))}
                </ul>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
});

const TaskDetail = memo(function TaskDetail({ taskId }: { taskId: string }) {
  const task = useStore((s) => s.app.orch.tasks.find((t) => t.id === taskId) || null);
  const items = useStore((s) => s.app.orch.items);
  const stream = useStore((s) => s.app.orch.streams[taskId] || '');
  const [steer, setSteer] = useState('');
  const [cleaning, setCleaning] = useState(false);
  const [promptOpen, togglePrompt] = useCollapsed('td:prompt');
  const [liveOpen, toggleLive] = useCollapsed('td:live');
  const [errorOpen, toggleError] = useCollapsed('td:error');
  const [summaryOpen, toggleSummary] = useCollapsed('td:summary');
  const [steerOpen, toggleSteer] = useCollapsed('td:steer');

  const cleanup = async () => {
    if (!task || !task.worktree || cleaning) return;
    setCleaning(true);
    try {
      await controller.cleanupWorktree(task.id);
    } finally {
      setCleaning(false);
    }
  };

  const back = (
    <div className="td-head">
      <button className="icon-btn td-back" data-action="task-back" title={t("Back to items")} onClick={() => controller.closeTask()}>
        <BackIcon size={16} />
      </button>
      <span className="td-head-title">{t("Task details")}</span>
    </div>
  );
  if (!task) {
    return (
      <div className="task-detail" id="task-detail">
        {back}
        <div className="empty-note">{t("Task not found.")}</div>
      </div>
    );
  }
  const item = items.find((i) => i.id === task.item_id);
  const meta = taskStatusMeta(task.status);
  const active = isActiveTaskStatus(task.status);
  const cachePct = task.input_tokens + task.cache_read_tokens > 0 ? Math.round((task.cache_read_tokens / (task.input_tokens + task.cache_read_tokens)) * 100) : 0;
  const canSteer = task.status !== 'cancelled';

  return (
    <div className="task-detail" id="task-detail" data-task-detail={task.id}>
      {back}
      <div className="rp-body td-body">
        <div className="td-title-row">
          <h2 className="td-title">{task.title}</h2>
          <span className={`tag tone-${meta.tone}`} data-task-status>
            {task.status === 'running' ? <span className="spinner small" /> : null}
            {meta.label}
          </span>
        </div>
        <div className="td-item-line">
          <FolderIcon size={13} />
          <span>{item ? item.title : task.item_id}</span>
          <span className="muted">· {task.id}</span>
        </div>
        {task.worktree ? (
          <div className="td-worktree" data-task-worktree={task.worktree.branch} title={task.worktree.path}>
            <span className="wt-chip">
              <BranchIcon size={13} />  {t("worktree:")} <b>{task.worktree.branch}</b>
            </span>
            <span className="wt-path mono">{task.worktree.path}</span>
            <div className="wt-actions">
              <button
                type="button"
                className="btn small"
                data-task-action="view-diff"
                title={t("Review this task worktree's diff in the Changes view")}
                onClick={() => controller.openTaskWorktreeDiff(task)}
              >
                <ChangesIcon size={12} /> {t("View diff")}</button>
              {!active ? (
                <button
                  type="button"
                  className="btn small"
                  data-task-action="cleanup-worktree"
                  disabled={cleaning}
                  title={t("Remove the task's git worktree (the branch is kept)")}
                  onClick={() => void cleanup()}
                >
                  {cleaning ? t('Cleaning…') : t('Cleanup worktree')}
                </button>
              ) : null}
            </div>
          </div>
        ) : null}
        <button
          type="button"
          className="td-prompt-label td-collapse-head"
          data-collapse-toggle="td:prompt"
          aria-expanded={promptOpen}
          title={promptOpen ? t('Collapse prompt') : t('Expand prompt')}
          onClick={togglePrompt}
        >
          <span className="collapse-chev" aria-hidden="true">
            {promptOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
          </span>
          {t("Prompt")}</button>
        {promptOpen ? <pre className="td-prompt">{task.prompt}</pre> : null}
        <div className="td-meta-grid">
          <div>
            <span>{t("Model")}</span>
            <b>{task.model || '—'}</b>
          </div>
          <div>
            <span>{t("Steps · tools")}</span>
            <b>
              {task.steps} · {task.tool_calls}
            </b>
          </div>
          <div>
            <span>{t("Tokens")}</span>
            <b>
              {t("in")}{fmtTokens(task.input_tokens + task.cache_read_tokens)}  {t("· out")} {fmtTokens(task.output_tokens)}  {t("· cache")} {cachePct}%
            </b>
          </div>
          <div>
            <span>{t("Duration")}</span>
            <b>{task.duration_ms ? fmtDuration(task.duration_ms) : active ? t('running…') : '—'}</b>
          </div>
          <div>
            <span>{t("Session")}</span>
            <b className="mono small">{task.session_id || '—'}</b>
          </div>
          <div>
            <span>{t("Created")}</span>
            <b>{fmtClock(task.created_at)}</b>
          </div>
        </div>

        {active || stream ? (
          <div className={`td-live${liveOpen ? '' : ' collapsed'}`} data-collapsible="td:live">
            <button
              type="button"
              className="td-live-head td-collapse-head"
              data-collapse-toggle="td:live"
              aria-expanded={liveOpen}
              title={liveOpen ? t('Collapse output') : t('Expand output')}
              onClick={toggleLive}
            >
              <span className="collapse-chev" aria-hidden="true">
                {liveOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
              </span>
              {active ? <span className="spinner small" /> : null}
              <span>{active ? (task.status === 'waiting_approval' ? t('Waiting for approval') : t('Live output')) : t('Last output')}</span>
            </button>
            {liveOpen ? (
              stream ? (
                <pre className="td-stream">
                  {stream}
                  {active ? <span className="caret" /> : null}
                </pre>
              ) : (
                <div className="td-stream empty">{task.status === 'waiting_approval' ? t('A tool call is waiting for your approval — use the approval modal or the task bar above the composer.') : t('Waiting for the first output…')}</div>
              )
            ) : null}
          </div>
        ) : null}

        {task.error ? (
          <div className={`td-error td-error-collapsible${errorOpen ? '' : ' collapsed'}`} data-collapsible="td:error">
            <button
              type="button"
              className="td-error-head td-collapse-head"
              data-collapse-toggle="td:error"
              aria-expanded={errorOpen}
              title={errorOpen ? t('Collapse error') : t('Expand error')}
              onClick={toggleError}
            >
              <span className="collapse-chev" aria-hidden="true">
                {errorOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
              </span>
              <WarnIcon size={14} />
              <span>{t("Error")}</span>
            </button>
            {errorOpen ? <span className="td-error-text">{task.error}</span> : null}
          </div>
        ) : null}

        {task.summary ? (
          <>
            <button
              type="button"
              className="sub-head td-collapse-head"
              data-collapse-toggle="td:summary"
              aria-expanded={summaryOpen}
              title={summaryOpen ? t('Collapse summary') : t('Expand summary')}
              onClick={toggleSummary}
            >
              <span className="collapse-chev" aria-hidden="true">
                {summaryOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
              </span>
              {t("Summary")}</button>
            {summaryOpen ? <p className="td-summary">{task.summary}</p> : null}
          </>
        ) : null}

        <ReportBlock task={task} />

        <div className="td-actions">
          {active ? (
            <>
              <button className="btn small" data-task-action="pause" title={t("Pause this task (resume with a follow-up)")} onClick={() => void controller.pauseTask(task.id)}>
                <ClockIcon size={13} /> {t("Pause")}</button>
              <button className="btn small danger-ghost" data-task-action="cancel" title={t("Cancel this task permanently")} onClick={() => void controller.cancelTask(task.id)}>
                <StopIcon size={11} /> {t("Cancel")}</button>
            </>
          ) : (
            <span className={`tag tone-${meta.tone}`}>
              {task.finished_at ? t('finished {time}', { time: fmtClock(task.finished_at) }) : meta.label}
            </span>
          )}
        </div>
        <div className={`td-steer${steerOpen ? '' : ' collapsed'}`} data-collapsible="td:steer">
          <button
            type="button"
            className="sub-head td-collapse-head"
            data-collapse-toggle="td:steer"
            aria-expanded={steerOpen}
            title={steerOpen ? t('Collapse follow-up') : t('Expand follow-up')}
            onClick={toggleSteer}
          >
            <span className="collapse-chev" aria-hidden="true">
              {steerOpen ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
            </span>
            {task.status === 'paused' ? t('Resume with a follow-up') : task.status === 'done' || task.status === 'failed' ? t('Continue with a follow-up') : t('Steer this task')}
          </button>
          {canSteer ? (
            steerOpen ? (
            <div className="td-steer-row">
              <input
                id="task-steer-input"
                data-task-steer-input
                value={steer}
                placeholder={task.status === 'running' ? t('Queue a follow-up for this task…') : t('Send another turn to this task…')}
                spellCheck={false}
                onChange={(e) => setSteer(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && steer.trim()) {
                    const text = steer.trim();
                    void controller.steerTask(task.id, text).then((ok) => {
                      if (ok) setSteer('');
                    });
                  }
                }}
              />
              <button
                className="btn small primary"
                data-task-action="steer"
                title={t("Send follow-up")}
                disabled={!steer.trim()}
                onClick={() => {
                  const text = steer.trim();
                  if (!text) return;
                  void controller.steerTask(task.id, text).then((ok) => {
                    if (ok) setSteer('');
                  });
                }}
              >
                <SendIcon size={13} /> {t("Steer")}</button>
            </div>
            ) : null
          ) : (
            <div className="panel-note subtle">{t("Cancelled tasks cannot be resumed.")}</div>
          )}
        </div>
      </div>
    </div>
  );
});

export const RightPanel = memo(function RightPanel() {
  const tab = useStore((s) => s.ui.rightTab);
  const detailId = useStore((s) => s.ui.taskDetailId);
  const itemsCount = useStore((s) => s.app.orch.items.length);
  const activeCount = useStore((s) => s.app.orch.tasks.filter((t) => isActiveTaskStatus(t.status)).length);
  const problemCount = useStore((s) => s.app.problems.length);
  const terminalRunning = useStore((s) => s.ui.terminal.running);

  return (
    <div className="right-panel-inner" id="right-panel-inner">
      {detailId ? (
        <TaskDetail taskId={detailId} />
      ) : (
        <>
          <div className="rp-head">
            <button
              type="button"
              className="rp-title rp-title-toggle"
              data-action="collapse-right-title"
              title={t("Click to collapse the panel")}
              aria-label={t("Collapse My items panel")}
              aria-expanded={true}
              onClick={() => controller.toggleRight()}
            >
              <BrandMark size={22} />
              <span>{tab === 'terminal' ? t('Terminal') : t('My items')}</span>
              <span className="rp-title-chev" aria-hidden="true">
                <ChevronRightIcon size={13} />
              </span>
            </button>
            <div className="rp-head-actions">
              {tab !== 'terminal' ? (
                <>
                  <button className="icon-btn" data-action="refresh-orch" title={t("Refresh items and tasks")} onClick={() => void controller.refreshOrch()}>
                    <RefreshIcon size={15} />
                  </button>
                  <button className="icon-btn" data-action="new-item" title={t("New item")} onClick={() => controller.openItemModal(null)}>
                    <PlusIcon size={16} />
                  </button>
                </>
              ) : null}
              <button className="icon-btn" data-action="collapse-right" title={t("Collapse panel")} onClick={() => controller.toggleRight()}>
                <PanelRightIcon size={16} />
              </button>
            </div>
          </div>
          <div className="rp-tabs">
            <button className={`rp-tab${tab === 'items' ? ' active' : ''}`} data-rp-tab="items" onClick={() => controller.setRightTab('items')}>
              {t("Items")}{itemsCount > 0 ? <span className={`rp-count${activeCount ? ' active' : ''}`}>{itemsCount}</span> : null}
            </button>
            <button className={`rp-tab${tab === 'activity' ? ' active' : ''}`} data-rp-tab="activity" onClick={() => controller.setRightTab('activity')}>
              {t("Activity")}{problemCount > 0 ? <span className="rp-count">{problemCount}</span> : null}
            </button>
            <button
              className={`rp-tab${tab === 'terminal' ? ' active' : ''}`}
              data-rp-tab="terminal"
              title={t("Terminal (Ctrl+`)")}
              onClick={() => controller.setRightTab('terminal')}
            >
              {terminalRunning ? <span className="rp-term-dot" aria-hidden="true" /> : null}
              {t("Terminal")}</button>
          </div>
          {tab === 'items' ? <ItemsTab /> : tab === 'terminal' ? <TerminalPanel /> : <ActivityPanel />}
        </>
      )}
    </div>
  );
});

export { PlayIcon };
