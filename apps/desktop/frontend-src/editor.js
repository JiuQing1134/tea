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
//   TesseraEditor.focus() / isMounted()

import { EditorState } from "@codemirror/state";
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

const tesseraTheme = EditorView.theme(
  {
    "&": { height: "100%", backgroundColor: "#ffffff", color: "#26313d", fontSize: "13px" },
    ".cm-scroller": { fontFamily: "var(--mono, 'Cascadia Code', Consolas, monospace)", lineHeight: "1.65", overflow: "auto" },
    ".cm-content": { caretColor: "#2f8bff", padding: "12px 0" },
    ".cm-gutters": { backgroundColor: "#f7f9fb", color: "#94a3b8", border: "none", borderRight: "1px solid #eef1f6" },
    ".cm-lineNumbers .cm-gutterElement": { padding: "0 8px 0 12px", minWidth: "34px" },
    ".cm-activeLine": { backgroundColor: "#f5f9ff" },
    ".cm-activeLineGutter": { backgroundColor: "#eaf4ff", color: "#2f8bff" },
    "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
      backgroundColor: "#d9ecff !important",
    },
    ".cm-cursor": { borderLeftColor: "#2f8bff" },
    ".cm-selectionMatch": { backgroundColor: "#fff3d1" },
    ".cm-matchingBracket": { backgroundColor: "#e6f8f5", outline: "1px solid #1fb6a6" },
    ".cm-panels": { backgroundColor: "#f7f9fb", color: "#26313d", borderColor: "#e7ecf3" },
    ".cm-textfield": { backgroundColor: "#ffffff", color: "#26313d", border: "1px solid #d9e2ec" },
    ".cm-button": { backgroundImage: "none", backgroundColor: "#ffffff", color: "#26313d", border: "1px solid #d9e2ec" },
    ".cm-foldPlaceholder": { backgroundColor: "#eef3f9", border: "none", color: "#526174" },
    ".cm-tooltip": { backgroundColor: "#ffffff", color: "#26313d", border: "1px solid #d9e2ec", boxShadow: "0 8px 24px rgba(16,24,40,.10)" },
    ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "#eaf4ff", color: "#1f2a37" },
  },
  { dark: false },
);

const tesseraHighlight = HighlightStyle.define([
  { tag: [t.keyword, t.controlKeyword, t.operatorKeyword, t.modifier], color: "#2f6feb" },
  { tag: [t.string, t.regexp], color: "#1a8f5b" },
  { tag: [t.number, t.bool, t.null], color: "#c25e00" },
  { tag: [t.comment, t.lineComment, t.blockComment, t.docComment], color: "#94a3b8", fontStyle: "italic" },
  { tag: [t.function(t.variableName), t.function(t.propertyName), t.macroName], color: "#7c4ddb" },
  { tag: [t.definition(t.variableName), t.definition(t.propertyName)], color: "#1f2a37" },
  { tag: [t.typeName, t.className, t.namespace], color: "#0e8fa8" },
  { tag: [t.propertyName, t.attributeName], color: "#0e8fa8" },
  { tag: [t.operator, t.punctuation], color: "#526174" },
  { tag: [t.meta, t.annotation], color: "#8a96a8" },
  { tag: t.heading, color: "#1f2a37", fontWeight: "bold" },
  { tag: t.strong, fontWeight: "bold" },
  { tag: t.emphasis, fontStyle: "italic" },
  { tag: t.link, color: "#2f6feb", textDecoration: "underline" },
  { tag: t.invalid, color: "#e5484d" },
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

function focus() {
  if (view) view.focus();
}

function isMounted() {
  return !!view;
}

window.TesseraEditor = { mount, destroy, getValue, setValue, jumpTo, getCursor, focus, isMounted, langFor };
