import { memo } from 'react';
import type { ReactNode } from 'react';
import { ChevronDownIcon, ChevronRightIcon } from '../icons';
import { useCollapsed } from '../collapse';

/**
 * Reusable clickable-collapsible section: a header button with a chevron,
 * `aria-expanded`, Enter/Space support (native button) and persisted state
 * via `useCollapsed(id)`. Optional `actions` render as sibling buttons so the
 * header toggle never nests interactive elements.
 */
export const CollapsibleSection = memo(function CollapsibleSection({
  id,
  title,
  badge,
  actions,
  defaultOpen = true,
  className = '',
  headClassName = '',
  bodyClassName = '',
  children,
}: {
  id: string;
  title: ReactNode;
  badge?: ReactNode;
  actions?: ReactNode;
  defaultOpen?: boolean;
  className?: string;
  headClassName?: string;
  bodyClassName?: string;
  children: ReactNode;
}) {
  const [open, toggle] = useCollapsed(id, defaultOpen);
  return (
    <section className={`collapsible${open ? '' : ' collapsed'}${className ? ` ${className}` : ''}`} data-collapsible={id} data-open={open ? 'true' : 'false'}>
      <div className={`collapse-head${actions ? ' has-actions' : ''}${headClassName ? ` ${headClassName}` : ''}`}>
        <button
          type="button"
          className="collapse-toggle"
          data-collapse-toggle={id}
          aria-expanded={open}
          title={open ? 'Click to collapse' : 'Click to expand'}
          onClick={toggle}
        >
          <span className="collapse-chev" aria-hidden="true">
            {open ? <ChevronDownIcon size={13} /> : <ChevronRightIcon size={13} />}
          </span>
          <span className="collapse-title">{title}</span>
          {badge !== undefined && badge !== null ? <span className="collapse-badge">{badge}</span> : null}
        </button>
        {actions ? <div className="collapse-actions">{actions}</div> : null}
      </div>
      {open ? <div className={`collapse-body${bodyClassName ? ` ${bodyClassName}` : ''}`}>{children}</div> : null}
    </section>
  );
});
