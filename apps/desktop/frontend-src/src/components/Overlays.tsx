import { memo, useEffect, useState } from 'react';
import { useStore, store } from '../store';
import { controller } from '../controller';
import { toolLabel } from '../logic';
import { ShieldIcon, WarnIcon, CloseIcon, TrashIcon, PlusIcon } from '../icons';

export function ApprovalModal() {
  const req = useStore((s) => s.app.pendingApprovals[0]);
  const count = useStore((s) => s.app.pendingApprovals.length);
  const busy = useStore((s) => s.ui.approvalBusy);
  const taskTitle = useStore((s) => {
    const id = s.app.pendingApprovals[0]?.task_id;
    if (!id) return null;
    const t = s.app.orch.tasks.find((x) => x.id === id);
    return t ? t.title : id;
  });
  const [feedback, setFeedback] = useState('');
  const reqId = req ? req.id : null;

  useEffect(() => {
    setFeedback('');
  }, [reqId]);

  useEffect(() => {
    if (req) {
      document.title = `Approval required: ${req.tool} ${req.action} ${req.resource}`.slice(0, 120) + ' — Tessera';
    } else {
      document.title = 'Tessera';
    }
    return () => {
      document.title = 'Tessera';
    };
  }, [req]);

  if (!req) return null;
  const rememberable = req.rememberable !== false;
  const respond = (decision: string) => void controller.respondApproval(req.id, decision, feedback);
  const hasFeedback = feedback.trim().length > 0;
  return (
    <div className="modal-backdrop approval-backdrop" id="approval-backdrop">
      <div className="modal approval-modal" role="dialog" aria-modal="true" aria-label="Approval required">
        <div className="modal-head">
          <span className="warn-ico">
            <WarnIcon size={18} />
          </span>
          <div className="modal-head-text">
            <div className="modal-title">Approval required</div>
            <div className="modal-sub">
              Tessera wants to use a tool that needs your permission{count > 1 ? ` · 1 of ${count} pending` : ''}
            </div>
          </div>
        </div>
        {req.task_id ? (
          <div className="apr-context" data-approval-task={req.task_id}>
            <span className="apr-context-label">Task</span>
            <span className="apr-context-title">{taskTitle || req.task_id}</span>
          </div>
        ) : null}
        <div className="apr-fields">
          <div>
            <span className="k">Tool</span>
            <span className="v">
              <b>{toolLabel(req.tool)}</b> <span className="muted">({req.tool})</span>
            </span>
          </div>
          <div>
            <span className="k">Action</span>
            <span className="v mono">{req.action}</span>
          </div>
          <div>
            <span className="k">Resource</span>
            <span className="v mono">{req.resource}</span>
          </div>
          <div>
            <span className="k">Why</span>
            <span className="v">{req.reason || 'policy requires confirmation'}</span>
          </div>
        </div>
        <pre className="apr-preview">{req.preview || '(no preview)'}</pre>
        {!rememberable ? (
          <div className="apr-once-note">
            This request is dynamic, unparseable or sensitive — it can only be <b>allowed once</b>; a session/always grant will not be
            remembered.
          </div>
        ) : null}
        <label className="apr-feedback-label" htmlFor="apr-feedback">
          Feedback (optional)
        </label>
        <textarea
          id="apr-feedback"
          rows={2}
          placeholder="Tell Tessera what to do instead…"
          disabled={busy}
          value={feedback}
          onChange={(e) => setFeedback(e.target.value)}
        />
        <div className="apr-actions">
          <button className="btn danger-ghost" data-apr="deny" data-apr-id={req.id} disabled={busy} onClick={() => respond('deny')}>
            Deny
          </button>
          <button
            className={`btn danger-ghost${hasFeedback ? ' strong' : ''}`}
            data-apr="deny_with_feedback"
            data-apr-id={req.id}
            disabled={busy}
            title={hasFeedback ? 'Deny and send the feedback to Tessera' : 'Deny and send the (optional) feedback'}
            onClick={() => respond('deny_with_feedback')}
          >
            {hasFeedback ? 'Deny with feedback' : 'Deny with feedback'}
          </button>
          <span className="spacer" />
          <button className="btn ghost" data-apr="allow_once" data-apr-id={req.id} disabled={busy} onClick={() => respond('allow_once')}>
            Allow once
          </button>
          <button
            className="btn soft-blue"
            data-apr="allow_session"
            data-apr-id={req.id}
            disabled={busy || !rememberable}
            title={rememberable ? undefined : 'Not available for dynamic/sensitive requests'}
            onClick={() => respond('allow_session')}
          >
            Allow for session
          </button>
          <button
            className="btn primary"
            data-apr="allow_always"
            data-apr-id={req.id}
            disabled={busy || !rememberable}
            title={rememberable ? undefined : 'Not available for dynamic/sensitive requests'}
            onClick={() => respond('allow_always')}
          >
            Always allow
          </button>
        </div>
        <div className="apr-note">
          <span>
            <ShieldIcon size={13} />
          </span>{' '}
          Nothing runs until you decide. Unanswered requests are denied after 300 s (fail-closed).
        </div>
      </div>
    </div>
  );
}

/** Create / edit an Item (goal, brief, optional project path). */
export function ItemModal() {
  const modal = useStore((s) => s.ui.itemModal);
  const [title, setTitle] = useState('');
  const [goal, setGoal] = useState('');
  const [brief, setBrief] = useState('');
  const [project, setProject] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (modal.open) {
      setTitle(modal.editing?.title || '');
      setGoal(modal.editing?.goal || '');
      setBrief(modal.editing?.brief || '');
      setProject((modal.editing?.projects && modal.editing.projects[0]) || '');
      setBusy(false);
    }
  }, [modal.open, modal.editing]);

  if (!modal.open) return null;
  const editing = modal.editing;
  const save = async () => {
    if (busy) return;
    setBusy(true);
    const projects = project
      .split('\n')
      .map((p) => p.trim())
      .filter(Boolean);
    const ok = await controller.saveItem({ title, goal, brief, projects }, editing ? editing.id : null);
    setBusy(false);
    if (!ok) return;
  };
  return (
    <div className="modal-backdrop item-backdrop" onClick={() => controller.closeItemModal()}>
      <div className="modal item-modal" role="dialog" aria-modal="true" aria-label={editing ? 'Edit item' : 'New item'} onClick={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <span className="catalog-ico skill">
            <PlusIcon size={17} />
          </span>
          <div className="modal-head-text">
            <div className="modal-title">{editing ? 'Edit item' : 'New item'}</div>
            <div className="modal-sub">An item groups related tasks, their progress and delivered files.</div>
          </div>
          <button className="icon-btn" data-action="close-item-modal" title="Close" onClick={() => controller.closeItemModal()}>
            <CloseIcon size={14} />
          </button>
        </div>
        <div className="item-form">
          <label>
            Title
            <input
              id="item-title"
              data-item-title
              value={title}
              placeholder="e.g. Release notes brief"
              spellCheck={false}
              autoFocus
              onChange={(e) => setTitle(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && title.trim() && !busy) void save();
              }}
            />
          </label>
          <label>
            Goal
            <input
              id="item-goal"
              data-item-goal
              value={goal}
              placeholder="What should be true when this work is done?"
              spellCheck={false}
              onChange={(e) => setGoal(e.target.value)}
            />
          </label>
          <label>
            Brief <span className="muted">(optional context, terminology, output format, constraints)</span>
            <textarea
              id="item-brief"
              data-item-brief
              rows={3}
              value={brief}
              placeholder="Deliverables, constraints, links…"
              onChange={(e) => setBrief(e.target.value)}
            />
          </label>
          <label>
            Project path <span className="muted">(optional · local folder bound to this item)</span>
            <input
              id="item-project"
              data-item-project
              value={project}
              placeholder="/path/to/project"
              spellCheck={false}
              onChange={(e) => setProject(e.target.value)}
            />
          </label>
        </div>
        <div className="apr-actions">
          {editing ? (
            <button
              className="btn danger-ghost"
              data-action="delete-item"
              disabled={busy}
              onClick={() => {
                if (busy) return;
                setBusy(true);
                void controller.deleteItem(editing.id).finally(() => setBusy(false));
              }}
            >
              <TrashIcon size={13} /> Delete
            </button>
          ) : null}
          <span className="spacer" />
          <button className="btn ghost" data-action="close-item-modal" disabled={busy} onClick={() => controller.closeItemModal()}>
            Cancel
          </button>
          <button
            className="btn primary"
            data-action="save-item"
            disabled={busy || !title.trim()}
            onClick={() => {
              void save();
            }}
          >
            {editing ? 'Save changes' : 'Create item'}
          </button>
        </div>
      </div>
    </div>
  );
}

const ToastItem = memo(function ToastItem({ id, level, text }: { id: string; level: string; text: string }) {
  useEffect(() => {
    const timer = setTimeout(() => store.dispatch({ type: 'toast/dismiss', id }), 4500);
    return () => clearTimeout(timer);
  }, [id]);
  const glyph = level === 'success' ? '✓' : level === 'error' ? '✕' : level === 'warn' ? '!' : 'i';
  return (
    <div className={`toast level-${level || 'info'}`} data-toast={id}>
      <span className="toast-glyph">{glyph}</span>
      <span className="toast-text">{text}</span>
      <button className="toast-x" data-toast-dismiss={id} onClick={() => store.dispatch({ type: 'toast/dismiss', id })}>
        ×
      </button>
    </div>
  );
});

export function Toasts() {
  const toasts = useStore((s) => s.app.toasts);
  return (
    <>
      {toasts.map((t) => (
        <ToastItem key={t.id} id={t.id} level={t.level} text={t.text} />
      ))}
    </>
  );
}
