// CodeMirror 6 editor bundle for the Tessera desktop UI.
// Built with esbuild into dist/js/editor-bundle.js (IIFE exposing
// window.TesseraEditor; light theme matching the redesigned MiniMax-Code-inspired
// light UI — tokens live in dist/styles.css). The React + TypeScript UI is bundled separately into
// dist/js/app-bundle.js by scripts/build-ui.mjs; this file bundles CodeMirror 6
// + language grammars and is mounted lazily only while a file tab is active.
//
// API:
//   TesseraEditor.mount(container, { path, doc, readOnly, onChange(text), onSave() })
//   TesseraEditor.destroy()
//   TesseraEditor.getValue() / setValue(text)
//   TesseraEditor.jumpTo(line, col)  // 1-based line, 0-based column (LSP)
//   TesseraEditor.getCursor()        // { line, col } 1-based (for breakpoints)
//   TesseraEditor.setDebugMarks({ breakpoints: [{line,verified,condition}], stoppedLine })
//                                    // gutter breakpoint dots + highlighted stopped line
//   TesseraEditor.focus() / isMounted()

import { EditorState, StateEffect, StateField } from "@codemirror/state";
import {
  EditorView,
  keymap,
  lineNumbers,
  highlightActiveLine,
  highlightActiveLineGutter,
  drawSelection,
  dropCursor,
  rectangularSelection,
  crosshairCursor,
  highlightSpecialChars,
  gutter,
  GutterMarker,
  Decoration,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { searchKeymap, highlightSelectionMatches, search } from "@codemirror/search";
import {
  syntaxHighlighting,
  HighlightStyle,
  indentOnInput,
  bracketMatching,
  foldGutter,
  foldKeymap,
} from "@codemirror/language";
import { closeBrackets, closeBracketsKeymap, autocompletion, completionKeymap } from "@codemirror/autocomplete";
import { tags as t } from "@lezer/highlight";
import { javascript } from "@codemirror/lang-javascript";
import { python } from "@codemirror/lang-python";
import { rust } from "@codemirror/lang-rust";
import { cpp } from "@codemirror/lang-cpp";
import { json } from "@codemirror/lang-json";
import { markdown } from "@codemirror/lang-markdown";

// Editor chrome follows the active UI theme through the CSS variables defined in
// dist/styles.css (default light + the eye-care palettes) so the editor matches the app.
const tesseraTheme = EditorView.theme(
  {
    "&": { height: "100%", backgroundColor: "var(--surface, #ffffff)", color: "var(--text, #26313d)", fontSize: "13px" },
    ".cm-scroller": { fontFamily: "var(--mono, 'Cascadia Code', Consolas, monospace)", lineHeight: "1.65", overflow: "auto" },
    ".cm-content": { caretColor: "var(--primary, #2f8bff)", padding: "12px 0" },
    ".cm-gutters": { backgroundColor: "var(--surface-2, #f7f9fb)", color: "var(--muted, #94a3b8)", border: "none", borderRight: "1px solid var(--border, #eef1f6)" },
    ".cm-lineNumbers .cm-gutterElement": { padding: "0 8px 0 12px", minWidth: "34px" },
    ".cm-bp-gutter": { backgroundColor: "var(--surface-2, #f7f9fb)", borderRight: "none", width: "20px", cursor: "pointer" },
    ".cm-bp-gutter .cm-gutterElement": {
      display: "flex",
      alignItems: "center",
      justifyContent: "center",
      width: "20px",
      padding: "0",
      fontSize: "11px",
      lineHeight: "1",
      userSelect: "none",
    },
    ".cm-bp-dot": { color: "#e5484d", fontWeight: "700" },
    ".cm-bp-dot.unverified": { color: "#e39a00" },
    ".cm-bp-dot.stopped": { color: "var(--primary, #2f8bff)" },
    ".cm-stopped-line": { backgroundColor: "var(--stopped-line-bg, #fff6d8) !important", boxShadow: "inset 3px 0 0 var(--stopped-line-bar, #f0b400)" },
    ".cm-activeLine": { backgroundColor: "var(--editor-active, #f5f9ff)" },
    ".cm-activeLineGutter": { backgroundColor: "var(--primary-soft, #eaf4ff)", color: "var(--primary-ink, #2f8bff)" },
    "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
      backgroundColor: "var(--primary-soft-2, #d9ecff) !important",
    },
    ".cm-cursor": { borderLeftColor: "var(--primary, #2f8bff)" },
    ".cm-selectionMatch": { backgroundColor: "var(--warning-soft, #fff3d1)" },
    ".cm-matchingBracket": { backgroundColor: "var(--mint-soft, #e6f8f5)", outline: "1px solid var(--mint, #1fb6a6)" },
    ".cm-panels": { backgroundColor: "var(--surface-2, #f7f9fb)", color: "var(--text, #26313d)", borderColor: "var(--border, #e7ecf3)" },
    ".cm-textfield": { backgroundColor: "var(--surface, #ffffff)", color: "var(--text, #26313d)", border: "1px solid var(--border-strong, #d9e2ec)" },
    ".cm-button": { backgroundImage: "none", backgroundColor: "var(--surface, #ffffff)", color: "var(--text, #26313d)", border: "1px solid var(--border-strong, #d9e2ec)" },
    ".cm-foldPlaceholder": { backgroundColor: "var(--surface-3, #eef3f9)", border: "none", color: "var(--text-2, #526174)" },
    ".cm-tooltip": { backgroundColor: "var(--surface, #ffffff)", color: "var(--text, #26313d)", border: "1px solid var(--border-strong, #d9e2ec)", boxShadow: "0 8px 24px rgba(16,24,40,.10)" },
    ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "var(--primary-soft, #eaf4ff)", color: "var(--text, #1f2a37)" },
  },
  { dark: false },
);

const tesseraHighlight = HighlightStyle.define([
  { tag: [t.keyword, t.controlKeyword, t.operatorKeyword, t.modifier], color: "var(--syn-keyword, #2f6feb)" },
  { tag: [t.string, t.regexp], color: "var(--syn-string, #1a8f5b)" },
  { tag: [t.number, t.bool, t.null], color: "var(--syn-number, #c25e00)" },
  { tag: [t.comment, t.lineComment, t.blockComment, t.docComment], color: "var(--syn-comment, #94a3b8)", fontStyle: "italic" },
  { tag: [t.function(t.variableName), t.function(t.propertyName), t.macroName], color: "var(--syn-function, #7c4ddb)" },
  { tag: [t.definition(t.variableName), t.definition(t.propertyName)], color: "var(--syn-def, #1f2a37)" },
  { tag: [t.typeName, t.className, t.namespace], color: "var(--syn-type, #0e8fa8)" },
  { tag: [t.propertyName, t.attributeName], color: "var(--syn-property, #0e8fa8)" },
  { tag: [t.operator, t.punctuation], color: "var(--syn-operator, #526174)" },
  { tag: [t.meta, t.annotation], color: "var(--syn-meta, #8a96a8)" },
  { tag: t.heading, color: "var(--syn-heading, #1f2a37)", fontWeight: "bold" },
  { tag: t.strong, fontWeight: "bold" },
  { tag: t.emphasis, fontStyle: "italic" },
  { tag: t.link, color: "var(--syn-link, #2f6feb)", textDecoration: "underline" },
  { tag: t.invalid, color: "var(--syn-invalid, #e5484d)" },
]);

function langFor(path) {
  const base = String(path || "").split(/[\\/]/).pop() || "";
  const ext = base.includes(".") ? base.split(".").pop().toLowerCase() : "";
  switch (ext) {
    case "rs":
      return rust();
    case "py":
    case "pyi":
      return python();
    case "js":
    case "mjs":
    case "cjs":
    case "jsx":
      return javascript({ jsx: ext === "jsx" });
    case "ts":
    case "tsx":
      return javascript({ jsx: ext === "tsx", typescript: true });
    case "c":
    case "h":
    case "cc":
    case "cpp":
    case "cxx":
    case "hh":
    case "hpp":
    case "hxx":
      return cpp();
    case "json":
      return json();
    case "md":
    case "markdown":
      return markdown();
    default:
      return [];
  }
}

let view = null;
let suppress = false;
let toggleBreakpointCb = null;
/** Persistent debug marks (breakpoint lines + stopped line) across editor mounts. */
let marks = { bps: [], stopped: null };

const setDebugMarksEffect = StateEffect.define();
const debugMarksField = StateField.define({
  create: () => ({ bps: marks.bps.map((b) => ({ ...b })), stopped: marks.stopped }),
  update(value, tr) {
    for (const e of tr.effects) {
      if (e.is(setDebugMarksEffect)) return e.value;
    }
    return value;
  },
});

const stoppedLineDeco = EditorView.decorations.compute([debugMarksField], (state) => {
  const { stopped } = state.field(debugMarksField);
  if (!stopped || stopped < 1 || stopped > state.doc.lines) return Decoration.none;
  const line = state.doc.line(stopped);
  return Decoration.set([Decoration.line({ class: "cm-stopped-line" }).range(line.from)]);
});

class DotMarker extends GutterMarker {
  constructor(cls, text, title) {
    super();
    this.cls = cls;
    this.text = text;
    this.title = title || "";
  }
  eq(other) {
    return other instanceof DotMarker && other.cls === this.cls && other.text === this.text;
  }
  toDOM() {
    const el = document.createElement("span");
    el.className = this.cls;
    el.textContent = this.text;
    if (this.title) el.title = this.title;
    return el;
  }
}

const breakpointGutter = gutter({
  class: "cm-bp-gutter",
  // CodeMirror only redraws line markers when this returns true; our marks live
  // in a StateField updated by an effect-only transaction.
  lineMarkerChange: (update) => update.startState.field(debugMarksField) !== update.state.field(debugMarksField),
  lineMarker(view, line) {
    const { bps, stopped } = view.state.field(debugMarksField);
    const no = view.state.doc.lineAt(line.from).number;
    const bp = bps.find((b) => b.line === no);
    if (stopped === no) {
      return new DotMarker(`cm-bp-dot stopped${bp ? " has-bp" : ""}`, "▶", "Paused here");
    }
    if (bp) {
      const cls = `cm-bp-dot${bp.verified === false ? " unverified" : ""}`;
      const tip = bp.condition ? `Breakpoint (if ${bp.condition}) — click to remove` : "Breakpoint — click to remove";
      return new DotMarker(cls, "●", tip);
    }
    return null;
  },
  initialSpacer: () => new DotMarker("cm-bp-dot", ""),
  domEventHandlers: {
    mousedown(_view, line) {
      const no = _view.state.doc.lineAt(line.from).number;
      if (typeof toggleBreakpointCb === "function") toggleBreakpointCb(no);
      return true;
    },
  },
});

function destroy() {
  if (view) {
    const v = view;
    view = null;
    try {
      v.destroy();
    } catch {
      /* ignore */
    }
  }
}

function mount(container, opts = {}) {
  destroy();
  if (!container) return false;
  const onChange = typeof opts.onChange === "function" ? opts.onChange : () => {};
  const onSave = typeof opts.onSave === "function" ? opts.onSave : () => {};
  toggleBreakpointCb = typeof opts.onToggleBreakpoint === "function" ? opts.onToggleBreakpoint : null;
  const saveKey = {
    key: "Mod-s",
    preventDefault: true,
    run: () => {
      onSave();
      return true;
    },
  };
  const state = EditorState.create({
    doc: opts.doc || "",
    extensions: [
      breakpointGutter,
      debugMarksField,
      stoppedLineDeco,
      lineNumbers(),
      highlightActiveLineGutter(),
      highlightSpecialChars(),
      history(),
      foldGutter(),
      drawSelection(),
      dropCursor(),
      EditorState.allowMultipleSelections.of(true),
      indentOnInput(),
      bracketMatching(),
      closeBrackets(),
      autocompletion(),
      rectangularSelection(),
      crosshairCursor(),
      highlightActiveLine(),
      highlightSelectionMatches(),
      search({ top: true }),
      EditorState.readOnly.of(!!opts.readOnly),
      EditorView.editable.of(!opts.readOnly),
      tesseraTheme,
      syntaxHighlighting(tesseraHighlight),
      keymap.of([
        saveKey,
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...searchKeymap,
        ...historyKeymap,
        ...foldKeymap,
        ...completionKeymap,
        indentWithTab,
      ]),
      EditorView.updateListener.of((u) => {
        if (u.docChanged && !suppress) onChange(u.state.doc.toString());
      }),
      langFor(opts.path),
    ],
  });
  view = new EditorView({ state, parent: container });
  return true;
}

function getValue() {
  return view ? view.state.doc.toString() : null;
}

function setValue(text) {
  if (!view) return;
  suppress = true;
  try {
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: String(text ?? "") } });
  } finally {
    suppress = false;
  }
}

function jumpTo(line, col) {
  if (!view) return false;
  const doc = view.state.doc;
  const l = Math.max(1, Math.min(doc.lines, Number(line) || 1));
  const info = doc.line(l);
  const c = Math.max(0, Math.min(info.length, Number(col) || 0));
  const pos = info.from + c;
  view.dispatch({
    selection: { anchor: pos, head: Math.min(info.to, pos + 1) },
    effects: EditorView.scrollIntoView(pos, { y: "center" }),
  });
  view.focus();
  return true;
}

function getCursor() {
  if (!view) return null;
  const pos = view.state.selection.main.head;
  const line = view.state.doc.lineAt(pos);
  return { line: line.number, col: pos - line.from + 1 };
}

/**
 * Update the debug decorations shown in the editor:
 * `{ breakpoints: [{ line, verified, condition }] | number[], stoppedLine }`.
 * Breakpoints render as gutter dots (click to toggle); `stoppedLine` gets an
 * arrow marker in the gutter plus a highlighted background line.
 */
function setDebugMarks(input) {
  const raw = input && Array.isArray(input.breakpoints) ? input.breakpoints : [];
  const bps = raw
    .map((b) => {
      if (typeof b === "number") return { line: b, verified: null, condition: "" };
      return {
        line: Number(b && b.line) || 0,
        verified: b && b.verified === true ? true : b && b.verified === false ? false : null,
        condition: String((b && b.condition) || "").trim(),
      };
    })
    .filter((b) => b.line > 0)
    .sort((a, b) => a.line - b.line);
  const stoppedNum = input && Number(input.stoppedLine);
  const stopped = Number.isFinite(stoppedNum) && stoppedNum > 0 ? Math.floor(stoppedNum) : null;
  marks = { bps, stopped };
  if (view) {
    try {
      view.dispatch({ effects: setDebugMarksEffect.of({ bps: bps.map((b) => ({ ...b })), stopped }) });
    } catch {
      /* ignore dispatch errors */
    }
  }
  return true;
}

function focus() {
  if (view) view.focus();
}

function isMounted() {
  return !!view;
}

window.TesseraEditor = {
  mount,
  destroy,
  getValue,
  setValue,
  jumpTo,
  getCursor,
  setDebugMarks,
  focus,
  isMounted,
  langFor,
};
