import { memo, useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { controller } from '../controller';
import { PlusIcon, EditIcon, TrashIcon, SendIcon, CloseIcon } from '../icons';
import { t } from '../i18n';

interface SavedPrompt {
  id: string;
  title: string;
  text: string;
}

const PROMPTS_KEY = 'tessera.ui.prompts.v1';

const DEFAULT_PROMPTS: SavedPrompt[] = [
  { id: 'p-explain', title: 'Explain this file', text: 'Explain this file and its key functions, step by step.' },
  { id: 'p-review', title: 'Review for bugs', text: 'Review the current changes for bugs, edge cases and risky assumptions; list concrete fixes.' },
  { id: 'p-tests', title: 'Write tests', text: 'Write unit tests for this module covering edge cases, then run them and fix any failures.' },
];

function loadPrompts(): SavedPrompt[] {
  try {
    const raw = typeof window !== 'undefined' && window.localStorage ? window.localStorage.getItem(PROMPTS_KEY) : null;
    if (raw === null) return DEFAULT_PROMPTS;
    const v = JSON.parse(raw);
    if (!Array.isArray(v)) return DEFAULT_PROMPTS;
    const out: SavedPrompt[] = [];
    for (const it of v) {
      if (it && typeof it.id === 'string' && typeof it.title === 'string' && typeof it.text === 'string') {
        out.push({ id: it.id, title: it.title, text: it.text });
      }
    }
    return out;
  } catch {
    return DEFAULT_PROMPTS;
  }
}

function savePrompts(list: SavedPrompt[]): void {
  try {
    if (typeof window !== 'undefined' && window.localStorage) window.localStorage.setItem(PROMPTS_KEY, JSON.stringify(list));
  } catch {
    /* ignore quota / privacy mode */
  }
}

function newId(): string {
  return 'p-' + Date.now().toString(36) + '-' + Math.floor(Math.random() * 1e6).toString(36);
}

/** Saved prompt templates: click a card to insert it into the composer (localStorage-backed). */
export const PromptsPanel = memo(function PromptsPanel() {
  const [prompts, setPrompts] = useState<SavedPrompt[]>(() => loadPrompts());
  const [editing, setEditing] = useState<{ id: string | null; title: string; text: string } | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    savePrompts(prompts);
  }, [prompts]);

  const startNew = () => {
    setError('');
    setEditing({ id: null, title: '', text: '' });
  };
  const startEdit = (p: SavedPrompt) => {
    setError('');
    setEditing({ id: p.id, title: p.title, text: p.text });
  };
  const remove = (id: string) => {
    controller.addToast('info', t('Prompt deleted'));
    setPrompts((list) => list.filter((p) => p.id !== id));
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!editing) return;
    const title = editing.title.trim();
    const text = editing.text.trim();
    if (!title) {
      setError(t('Prompt title must not be empty'));
      return;
    }
    if (!text) {
      setError(t('Prompt text must not be empty'));
      return;
    }
    const entry: SavedPrompt = { id: editing.id || newId(), title, text };
    setPrompts((list) => (editing.id ? list.map((p) => (p.id === editing.id ? entry : p)) : [...list, entry]));
    setEditing(null);
    setError('');
    controller.addToast('success', t('Prompt saved'));
  };

  return (
    <div className="prompts-view" id="prompts-view">
      <div className="prompts-bar">
        <span className="muted prompts-count">{t('{n} saved', { n: prompts.length })}</span>
        <button className="btn small primary" data-action="new-prompt" onClick={startNew}>
          <PlusIcon size={13} /> {t('New prompt')}
        </button>
      </div>
      {editing ? (
        <form className="prompt-editor" data-form="prompt-editor" onSubmit={submit}>
          <input
            className="prompt-input"
            data-prompt-title
            value={editing.title}
            placeholder={t('Prompt title')}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setEditing({ ...editing, title: e.target.value })}
          />
          <textarea
            className="prompt-textarea"
            data-prompt-text
            rows={5}
            value={editing.text}
            placeholder={t('Write a reusable prompt…')}
            spellCheck={false}
            onChange={(e) => setEditing({ ...editing, text: e.target.value })}
          />
          {error ? <div className="error-note">{error}</div> : null}
          <div className="prompt-editor-actions">
            <button type="submit" className="btn small primary" data-action="prompt-save">
              {t('Save')}
            </button>
            <button type="button" className="btn small" data-action="prompt-cancel" onClick={() => { setEditing(null); setError(''); }}>
              {t('Cancel')}
            </button>
          </div>
        </form>
      ) : null}
      <div className="panel-scroll prompts-list">
        {!editing && prompts.length === 0 ? (
          <div className="empty-note">{t('No prompts yet. Save reusable prompts and click one to insert it into the composer.')}</div>
        ) : null}
        {prompts.map((p) => (
          <div className="prompt-card" key={p.id} data-prompt-id={p.id}>
            <button
              type="button"
              className="prompt-main"
              data-action="prompt-use"
              data-prompt-id={p.id}
              title={t('Insert into composer')}
              onClick={() => {
                controller.usePrompt(p.text);
                controller.addToast('info', t('Prompt inserted'));
              }}
            >
              <span className="prompt-title">{p.title}</span>
              <span className="prompt-text">{p.text}</span>
            </button>
            <div className="prompt-actions">
              <button type="button" className="icon-btn" data-action="prompt-use-btn" data-prompt-id={p.id} title={t('Insert into composer')} onClick={() => { controller.usePrompt(p.text); controller.addToast('info', t('Prompt inserted')); }}>
                <SendIcon size={13} />
              </button>
              <button type="button" className="icon-btn" data-action="prompt-edit" data-prompt-id={p.id} title={t('Edit prompt')} onClick={() => startEdit(p)}>
                <EditIcon size={13} />
              </button>
              <button type="button" className="icon-btn" data-action="prompt-delete" data-prompt-id={p.id} title={t('Delete prompt')} onClick={() => remove(p.id)}>
                <TrashIcon size={13} />
              </button>
            </div>
          </div>
        ))}
      </div>
      {editing ? (
        <button type="button" className="sr-only" data-action="prompt-editor-close" onClick={() => setEditing(null)} aria-label={t('Close')}>
          <CloseIcon size={12} />
        </button>
      ) : null}
    </div>
  );
});
