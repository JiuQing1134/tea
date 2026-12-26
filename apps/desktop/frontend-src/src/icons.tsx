// Inline SVG icons for the light MiniMax-Code-inspired UI. Fixed markup only —
// no user input flows into these strings. The brand mark is a simple light
// rounded tile with the letters "Tea".

import type { ReactNode } from 'react';

/** Simple letter-mark tile ("Tea") — light sky gradient, blue letters. */
export function BrandMark({ size = 28 }: { size?: number }) {
  return (
    <svg viewBox="0 0 64 64" width={size} height={size} aria-hidden="true" className="brand-svg">
      <defs>
        <linearGradient id="teaGrad" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="var(--brand-1, #F2F8FF)" />
          <stop offset="1" stopColor="var(--brand-2, #D6EAFF)" />
        </linearGradient>
      </defs>
      <rect x="2" y="2" width="60" height="60" rx="16" fill="url(#teaGrad)" stroke="var(--brand-border, #C9E1FB)" strokeWidth="1.6" />
      <text
        x="32"
        y="42"
        textAnchor="middle"
        fontFamily="'Segoe UI', 'Inter', system-ui, -apple-system, sans-serif"
        fontSize="27"
        fontWeight="800"
        letterSpacing="-0.6"
        fill="var(--brand-ink, #2F8BFF)"
      >
        Tea
      </text>
    </svg>
  );
}

interface IconProps {
  size?: number;
  className?: string;
}

function strokeIcon(children: ReactNode, defaultSize = 18) {
  return function Icon({ size = defaultSize, className }: IconProps) {
    return (
      <svg
        viewBox="0 0 24 24"
        width={size}
        height={size}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.7"
        strokeLinecap="round"
        strokeLinejoin="round"
        className={className}
        aria-hidden="true"
      >
        {children}
      </svg>
    );
  };
}

export const PlusIcon = strokeIcon(<path d="M12 5v14M5 12h14" />, 16);
export const ChatIcon = strokeIcon(
  <>
    <path d="M4 5.5h16v11H9.5L4 20z" />
    <path d="M8 9.5h8M8 13h5" />
  </>,
  18,
);
export const ItemsIcon = strokeIcon(
  <>
    <path d="M12 3l8 4.5-8 4.5-8-4.5z" />
    <path d="M4 12l8 4.5 8-4.5" />
    <path d="M4 16.5L12 21l8-4.5" />
  </>,
  18,
);
export const FolderIcon = strokeIcon(<path d="M3.5 6.5h6l2 2h9v10.5h-17z" />, 16);
export const FilesIcon = FolderIcon;
export const FileIcon = strokeIcon(
  <>
    <path d="M6.5 3.5h7.5l4 4v13h-11.5z" />
    <path d="M14 3.5v4h4" />
  </>,
  16,
);
export const DocIcon = strokeIcon(
  <>
    <rect x="5" y="3" width="14" height="18" rx="2.5" />
    <path d="M8.5 8.5h7M8.5 12h7M8.5 15.5h4.5" />
  </>,
  17,
);
export const SettingsIcon = strokeIcon(
  <>
    <circle cx="12" cy="12" r="3" />
    <path d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M18.7 5.3l-2.1 2.1M7.4 16.6l-2.1 2.1" />
  </>,
  18,
);
export const SlidersIcon = strokeIcon(
  <>
    <path d="M4 7h10M18 7h2M4 17h2M10 17h10" />
    <circle cx="16" cy="7" r="2" />
    <circle cx="8" cy="17" r="2" />
  </>,
  17,
);
export const SearchIcon = strokeIcon(
  <>
    <circle cx="11" cy="11" r="6.5" />
    <path d="M16 16l4.5 4.5" />
  </>,
  17,
);
export const ChevronDownIcon = strokeIcon(<path d="M6 9l6 6 6-6" />, 15);
export const ChevronRightIcon = strokeIcon(<path d="M9 6l6 6-6 6" />, 15);
export const BackIcon = strokeIcon(<path d="M14 6l-6 6 6 6" />, 16);
export const CloseIcon = strokeIcon(<path d="M6 6l12 12M18 6L6 18" />, 14);
export const RefreshIcon = strokeIcon(
  <>
    <path d="M20 11a8 8 0 1 0-2.3 5.7" />
    <path d="M20 4v7h-7" />
  </>,
  15,
);
export const PanelLeftIcon = strokeIcon(
  <>
    <rect x="3" y="4" width="18" height="16" rx="3" />
    <path d="M9 4v16" />
  </>,
  17,
);
export const PanelRightIcon = strokeIcon(
  <>
    <rect x="3" y="4" width="18" height="16" rx="3" />
    <path d="M15 4v16" />
  </>,
  17,
);
export const SendIcon = strokeIcon(<path d="M12 19V5M6 11l6-6 6 6" />, 17);
export const StopIcon = ({ size = 14, className }: IconProps) => (
  <svg viewBox="0 0 24 24" width={size} height={size} className={className} aria-hidden="true">
    <rect x="5" y="5" width="14" height="14" rx="3.5" fill="currentColor" />
  </svg>
);
export const ShieldIcon = strokeIcon(
  <>
    <path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z" />
    <path d="M8.8 12.2l2.3 2.3 4.2-4.4" />
  </>,
  15,
);
export const WarnIcon = strokeIcon(
  <>
    <path d="M12 3.5L2.5 20.5h19z" />
    <path d="M12 9.5v5M12 17.2v.5" />
  </>,
  17,
);
export const InfoIcon = strokeIcon(
  <>
    <circle cx="12" cy="12" r="8.5" />
    <path d="M12 11v5M12 7.8v.5" />
  </>,
  16,
);
export const CheckIcon = strokeIcon(<path d="M5 12.5l4.5 4.5L19 7" />, 15);
export const CheckCircleIcon = strokeIcon(
  <>
    <circle cx="12" cy="12" r="8.5" />
    <path d="M8 12.3l2.8 2.8L16.2 9.6" />
  </>,
  16,
);
export const XCircleIcon = strokeIcon(
  <>
    <circle cx="12" cy="12" r="8.5" />
    <path d="M9 9l6 6M15 9l-6 6" />
  </>,
  16,
);
export const ClockIcon = strokeIcon(
  <>
    <circle cx="12" cy="12" r="8.5" />
    <path d="M12 7.5V12l3 1.8" />
  </>,
  14,
);
export const SparkleIcon = strokeIcon(
  <>
    <path d="M12 3.5l1.7 4.8 4.8 1.7-4.8 1.7L12 16.5l-1.7-4.8L5.5 10l4.8-1.7z" />
    <path d="M18.5 15.5l.7 2 2 .7-2 .7-.7 2-.7-2-2-.7 2-.7z" />
  </>,
  17,
);
export const CodeIcon = strokeIcon(
  <>
    <path d="M8.5 8l-4 4 4 4M15.5 8l4 4-4 4M13.5 6l-3 12" />
  </>,
  16,
);
export const TerminalIcon = strokeIcon(
  <>
    <rect x="3" y="4.5" width="18" height="15" rx="3" />
    <path d="M7 10l3 2.5L7 15M12.5 15H17" />
  </>,
  16,
);
export const BellIcon = strokeIcon(
  <>
    <path d="M6 16.5V11a6 6 0 1 1 12 0v5.5l1.5 2h-15z" />
    <path d="M10 20.5h4" />
  </>,
  16,
);
export const TrashIcon = strokeIcon(
  <>
    <path d="M4.5 7h15M9.5 7V4.8h5V7M7 7l.8 12.5h8.4L17 7" />
    <path d="M10.3 10.5v5.5M13.7 10.5v5.5" />
  </>,
  16,
);
export const EditIcon = strokeIcon(
  <>
    <path d="M4 20l1-4.5L16.5 4 20 7.5 8.5 19z" />
    <path d="M14.5 6l3.5 3.5" />
  </>,
  15,
);
export const PlayIcon = strokeIcon(<path d="M8 5.5l10 6.5-10 6.5z" />, 15);
export const ForkIcon = strokeIcon(
  <>
    <circle cx="6.5" cy="5.5" r="2.2" />
    <circle cx="6.5" cy="18.5" r="2.2" />
    <circle cx="17.5" cy="8.5" r="2.2" />
    <path d="M6.5 7.7v8.6M6.5 12h4a7 7 0 0 0 7-3.5" />
  </>,
  14,
);
export const RewindIcon = strokeIcon(
  <>
    <path d="M4.5 9.5A8 8 0 1 1 4 14" />
    <path d="M4.5 4.5v5h5" />
  </>,
  14,
);
export const OpenIcon = strokeIcon(
  <>
    <path d="M3.5 6.5h6l2 2h9v10.5h-17z" />
  </>,
  15,
);
export const LayersIcon = ItemsIcon;
export const GripIcon = strokeIcon(
  <>
    <circle cx="9" cy="6" r="1.2" />
    <circle cx="15" cy="6" r="1.2" />
    <circle cx="9" cy="12" r="1.2" />
    <circle cx="15" cy="12" r="1.2" />
    <circle cx="9" cy="18" r="1.2" />
    <circle cx="15" cy="18" r="1.2" />
  </>,
  16,
);

export const SkillsIcon = strokeIcon(
  <>
    <path d="M2.5 9.2 12 4.5l9.5 4.7L12 13.9 2.5 9.2z" />
    <path d="M6.5 11.4v4c0 1.5 2.5 2.7 5.5 2.7s5.5-1.2 5.5-2.7v-4" />
    <path d="M21.5 9.2v5.4" />
    <circle cx="21.5" cy="16" r="0.9" fill="currentColor" stroke="none" />
  </>,
  18,
);
export const PuzzleIcon = strokeIcon(
  <>
    <path d="M9.5 4.5h3.2a1.8 1.8 0 0 1 0 3.6h-.7v2.7h3.6v-.6a1.8 1.8 0 1 1 3.6 0v4.4a1.8 1.8 0 1 1-3.6 0v-.6H12v3.2h.6a1.8 1.8 0 1 1 0 3.6H8.4a1.8 1.8 0 1 1 0-3.6h.6V6.3h.5a1.8 1.8 0 0 1 0-3.6z" />
  </>,
  18,
);
export const PlugIcon = strokeIcon(
  <>
    <rect x="3.5" y="3.5" width="7" height="7" rx="2" />
    <rect x="13.5" y="3.5" width="7" height="7" rx="2" />
    <rect x="3.5" y="13.5" width="7" height="7" rx="2" />
    <path d="M17 13.5v7M13.5 17h7" />
  </>,
  18,
);
export const ToggleOffIcon = strokeIcon(
  <>
    <rect x="2.5" y="7" width="19" height="10" rx="5" />
    <circle cx="7.5" cy="12" r="2.4" fill="currentColor" stroke="none" />
  </>,
  18,
);
export const ChevronUpIcon = strokeIcon(<path d="M6 15l6-6 6 6" />, 15);
export const ArrowUpRightIcon = strokeIcon(<path d="M7 17L17 7M9 7h8v8" />, 14);
export const HistoryIcon = strokeIcon(
  <>
    <path d="M4 9a8 8 0 1 1 1 8" />
    <path d="M4 4v5h5M12 8v4l2.5 1.5" />
  </>,
  15,
);
export const ChangesIcon = strokeIcon(
  <>
    <circle cx="6" cy="6" r="2" />
    <circle cx="18" cy="18" r="2" />
    <path d="M6 8v5a4 4 0 0 0 4 4h6M18 16v-5a4 4 0 0 0-4-4H8" />
  </>,
  19,
);
export const SymbolIcon = strokeIcon(
  <>
    <path d="M12 3.5l6.5 4.7v7.6L12 20.5l-6.5-4.7V8.2z" />
    <circle cx="12" cy="12" r="2" />
  </>,
  16,
);
export const BranchIcon = strokeIcon(
  <>
    <circle cx="6.5" cy="5.5" r="2" />
    <circle cx="6.5" cy="18.5" r="2" />
    <circle cx="17.5" cy="8" r="2" />
    <path d="M6.5 7.5v9M17.5 10c0 4-4 5-8 6" />
  </>,
  15,
);
export const CommentIcon = strokeIcon(
  <>
    <path d="M4.5 5.5h15v10.5h-9.5l-4.5 3.5v-3.5H4.5z" />
    <path d="M8 9h8M8 12h5" />
  </>,
  15,
);
/** Debug panel: a small bug with antennae + legs (activity rail + Debug view). */
export const DebugIcon = strokeIcon(
  <>
    <path d="M9 8.5a3 3 0 0 1 6 0v4.5a3 3 0 0 1-6 0z" />
    <path d="M9.5 6.5L8 4.5M14.5 6.5L16 4.5" />
    <path d="M9 10.5H5.5M9 14H6M15 10.5h3.5M15 14l3 .5" />
    <path d="M9.5 18.5L8 20.5M14.5 18.5l1.5 2" />
  </>,
  19,
);
export const PauseIcon = strokeIcon(
  <>
    <path d="M9 5.5v13M15 5.5v13" />
  </>,
  14,
);
export const StepOverIcon = strokeIcon(
  <>
    <path d="M5 12a7 7 0 0 1 12-4.5M19 4.5v3.5h-3.5" />
    <circle cx="12" cy="12" r="1.6" fill="currentColor" stroke="none" />
  </>,
  15,
);
export const StepIntoIcon = strokeIcon(
  <>
    <path d="M12 4.5v9M8.5 10.5L12 14l3.5-3.5" />
    <circle cx="12" cy="18" r="1.6" fill="currentColor" stroke="none" />
  </>,
  15,
);
export const StepOutIcon = strokeIcon(
  <>
    <path d="M12 14V5M8.5 8.5L12 5l3.5 3.5" />
    <circle cx="12" cy="18" r="1.6" fill="currentColor" stroke="none" />
  </>,
  15,
);

/** Saved prompt templates (Sparkle + text lines). */
export const PromptIcon = strokeIcon(
  <>
    <path d="M4.5 7h15" />
    <path d="M4.5 12h9.5" />
    <path d="M4.5 17h6.5" />
    <path d="M17.4 12.2l1.05 2.25 2.45.3-1.8 1.7.5 2.45-2.2-1.2-2.2 1.2.5-2.45-1.8-1.7 2.45-.3z" />
  </>,
  18,
);

/** Two stacked windows: dock / resize terminal placement. */
export const DockIcon = strokeIcon(
  <>
    <rect x="3.5" y="4.5" width="17" height="15" rx="2.5" />
    <path d="M3.5 14.5h17" />
  </>,
  16,
);
