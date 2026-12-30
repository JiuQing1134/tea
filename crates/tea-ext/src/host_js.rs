//! Embedded JavaScript extension host (shim source). It lives in a Rust string on purpose:
//! the repository has a pure-Rust-source policy, and the host is materialised into the
//! user's config dir at runtime. The host speaks newline-delimited JSON with the Rust side.

pub const HOST_JS: &str = r##"'use strict';
const fs = require('fs');
const path = require('path');
const os = require('os');
const Module = require('module');

const writeSync = fs.writeSync;
const HOST_STATE_DIR = process.env.TEA_EXT_STATE_DIR || path.join(os.tmpdir(), 'tea-ext-state');

function writeFd(fd, text) {
  try { writeSync(fd, text); } catch (_) { /* closed pipe */ }
}
function send(msg) { writeFd(1, JSON.stringify(msg) + '\n'); }
function logLine(level, message) {
  writeFd(2, JSON.stringify({ event: 'log', level: level, message: String(message) }) + '\n');
}
function fmtArg(a) {
  if (typeof a === 'string') return a;
  if (a instanceof Error) return a.stack || a.message;
  try { return JSON.stringify(a); } catch (_) { return String(a); }
}
// Route console and stdout writes from extensions to the log channel; protocol uses raw fd 1.
console.log = (...a) => logLine('info', a.map(fmtArg).join(' '));
console.info = console.log;
console.debug = (...a) => logLine('debug', a.map(fmtArg).join(' '));
console.trace = console.debug;
console.warn = (...a) => logLine('warn', a.map(fmtArg).join(' '));
console.error = (...a) => logLine('error', a.map(fmtArg).join(' '));
process.stdout.write = function (chunk, encoding, cb) {
  const text = typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8');
  logLine('stdout', text);
  if (typeof encoding === 'function') encoding();
  else if (typeof cb === 'function') cb();
  return true;
};

// ---------------------------------------------------------------------------
// Core value types
// ---------------------------------------------------------------------------
class Disposable {
  constructor(callOnDispose) {
    this._callOnDispose = typeof callOnDispose === 'function' ? callOnDispose : function () {};
    this._disposed = false;
  }
  dispose() {
    if (this._disposed) return;
    this._disposed = true;
    try { this._callOnDispose(); } catch (e) { logLine('warn', 'dispose failed: ' + (e && e.message || e)); }
  }
  static from(...items) {
    return new Disposable(() => { for (const it of items) if (it && typeof it.dispose === 'function') it.dispose(); });
  }
}

class EventEmitter {
  constructor() {
    this._listeners = new Set();
    const self = this;
    this.event = function (listener, thisArgs, disposables) {
      const fn = thisArgs ? listener.bind(thisArgs) : listener;
      self._listeners.add(fn);
      const d = new Disposable(() => self._listeners.delete(fn));
      if (Array.isArray(disposables)) disposables.push(d);
      return d;
    };
  }
  fire(data) {
    for (const fn of Array.from(this._listeners)) {
      try { fn(data); } catch (e) { logLine('error', 'event listener failed: ' + (e && e.stack || e)); }
    }
  }
  dispose() { this._listeners.clear(); }
}

function makeEventEmitter() { return new EventEmitter(); }

class Uri {
  constructor(scheme, authority, p, query, fragment) {
    this.scheme = scheme || 'file';
    this.authority = authority || '';
    this.path = p || '';
    this.query = query || '';
    this.fragment = fragment || '';
  }
  get fsPath() {
    if (this.scheme !== 'file') return this.path;
    if (process.platform === 'win32') {
      let p = this.path;
      if (/^\/[A-Za-z]:/.test(p)) p = p.slice(1);
      return p.replace(/\//g, '\\');
    }
    return this.path;
  }
  with(change) {
    return new Uri(
      change.scheme !== undefined ? change.scheme : this.scheme,
      change.authority !== undefined ? change.authority : this.authority,
      change.path !== undefined ? change.path : this.path,
      change.query !== undefined ? change.query : this.query,
      change.fragment !== undefined ? change.fragment : this.fragment
    );
  }
  toString() {
    let s = this.scheme + ':';
    if (this.authority) s += '//' + this.authority;
    s += this.path;
    if (this.query) s += '?' + this.query;
    if (this.fragment) s += '#' + this.fragment;
    return s;
  }
  toJSON() { return this.toString(); }
  static file(p) {
    let abs = path.resolve(p);
    if (process.platform === 'win32') abs = abs.replace(/\\/g, '/');
    if (!abs.startsWith('/')) abs = '/' + abs;
    return new Uri('file', '', abs, '', '');
  }
  static parse(value) {
    const m = /^([A-Za-z][A-Za-z0-9+.-]*):(?:\/\/([^/?#]*))?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/.exec(value);
    if (!m) return Uri.file(value);
    const scheme = m[1];
    let p = decodeURIComponent(m[3] || '');
    if (scheme === 'file' && /^\/[A-Za-z]:/.test(p)) p = p.slice(1);
    return new Uri(scheme, m[2] || '', p, m[4] || '', m[5] || '');
  }
  static joinPath(base, ...segments) {
    let p = base.path || '';
    for (const seg of segments) {
      p = p.replace(/\/+$/, '') + '/' + String(seg).replace(/^\/+/, '');
    }
    return base.with({ path: p });
  }
}

class Position {
  constructor(line, character) { this.line = line; this.character = character; }
  with(line, character) {
    return new Position(line === undefined ? this.line : line, character === undefined ? this.character : character);
  }
  translate(lineDelta, characterDelta) {
    if (typeof lineDelta === 'object' && lineDelta !== null) {
      return new Position(this.line + (lineDelta.lineDelta || 0), this.character + (lineDelta.characterDelta || 0));
    }
    return new Position(this.line + (lineDelta || 0), this.character + (characterDelta || 0));
  }
  compareTo(other) {
    if (this.line !== other.line) return this.line < other.line ? -1 : 1;
    if (this.character !== other.character) return this.character < other.character ? -1 : 1;
    return 0;
  }
  isBefore(other) { return this.compareTo(other) < 0; }
  isBeforeOrEqual(other) { return this.compareTo(other) <= 0; }
  isAfter(other) { return this.compareTo(other) > 0; }
  isAfterOrEqual(other) { return this.compareTo(other) >= 0; }
  isEqual(other) { return this.compareTo(other) === 0; }
  toJSON() { return { line: this.line, character: this.character }; }
}

class Range {
  constructor(a, b, c, d) {
    let start, end;
    if (a instanceof Position) { start = a; end = b; }
    else if (typeof a === 'number') { start = new Position(a, b); end = new Position(c, d); }
    else { start = a.start; end = a.end; }
    if (start.isAfter(end)) { const t = start; start = end; end = t; }
    this.start = start;
    this.end = end;
  }
  get isEmpty() { return this.start.isEqual(this.end); }
  get isSingleLine() { return this.start.line === this.end.line; }
  contains(positionOrRange) {
    if (positionOrRange instanceof Position) {
      return positionOrRange.isAfterOrEqual(this.start) && positionOrRange.isBeforeOrEqual(this.end);
    }
    return this.contains(positionOrRange.start) && this.contains(positionOrRange.end);
  }
  intersection(other) {
    const start = this.start.isAfter(other.start) ? this.start : other.start;
    const end = this.end.isBefore(other.end) ? this.end : other.end;
    return start.isAfter(end) ? undefined : new Range(start, end);
  }
  union(other) {
    const start = this.start.isBefore(other.start) ? this.start : other.start;
    const end = this.end.isAfter(other.end) ? this.end : other.end;
    const r = new Range(start, end);
    r.start = this.start.isBefore(other.start) ? this.start : other.start;
    r.end = this.end.isAfter(other.end) ? this.end : other.end;
    return r;
  }
  with(start, end) {
    return new Range(start || this.start, end || this.end);
  }
  toJSON() { return { start: this.start, end: this.end }; }
}

class Selection extends Range {
  constructor(anchor, active) {
    let a, b;
    if (typeof anchor === 'number') { a = new Position(anchor, active); b = new Position(arguments[2] || 0, arguments[3] || 0); }
    else { a = anchor; b = active; }
    super(a, b);
    this.anchor = a;
    this.active = b;
    this.start = a.isBefore(b) ? a : b;
    this.end = a.isBefore(b) ? b : a;
  }
  get isReversed() { return this.anchor.isAfter(this.active); }
}

class Location {
  constructor(uri, rangeOrPosition) {
    this.uri = uri;
    this.range = rangeOrPosition instanceof Position ? new Range(rangeOrPosition, rangeOrPosition) : rangeOrPosition;
  }
}

class CancellationTokenSource {
  constructor() {
    this._emitter = new EventEmitter();
    const self = this;
    this.token = {
      get isCancellationRequested() { return self._cancelled; },
      onCancellationRequested: this._emitter.event,
    };
    this._cancelled = false;
  }
  cancel() { if (!this._cancelled) { this._cancelled = true; this._emitter.fire(); } }
  dispose() { this._emitter.dispose(); }
}

function makeCancellationToken() {
  return { isCancellationRequested: false, onCancellationRequested: makeEventEmitter().event };
}

// ---------------------------------------------------------------------------
// Documents and editors
// ---------------------------------------------------------------------------
const EOL_LF = 1;
const EOL_CRLF = 2;

function languageIdForPath(p) {
  const ext = path.extname(p || '').toLowerCase();
  const map = {
    '.js': 'javascript', '.mjs': 'javascript', '.cjs': 'javascript', '.jsx': 'javascriptreact',
    '.ts': 'typescript', '.mts': 'typescript', '.cts': 'typescript', '.tsx': 'typescriptreact',
    '.json': 'json', '.jsonc': 'jsonc', '.md': 'markdown', '.markdown': 'markdown',
    '.rs': 'rust', '.py': 'python', '.go': 'go', '.java': 'java', '.c': 'c', '.h': 'c',
    '.cpp': 'cpp', '.cc': 'cpp', '.hpp': 'cpp', '.cs': 'csharp', '.rb': 'ruby', '.php': 'php',
    '.sh': 'shellscript', '.bash': 'shellscript', '.ps1': 'powershell', '.html': 'html',
    '.htm': 'html', '.css': 'css', '.scss': 'scss', '.less': 'less', '.xml': 'xml',
    '.yml': 'yaml', '.yaml': 'yaml', '.toml': 'toml', '.ini': 'ini', '.sql': 'sql',
    '.swift': 'swift', '.kt': 'kotlin', '.lua': 'lua', '.vue': 'vue', '.svelte': 'svelte', '.txt': 'plaintext',
  };
  return map[ext] || 'plaintext';
}

class TextDocument {
  constructor(uri, text, languageId) {
    this.uri = uri;
    this.fileName = uri.scheme === 'file' ? uri.fsPath : uri.toString();
    this.languageId = languageId || languageIdForPath(uri.fsPath);
    this.version = 1;
    this.isDirty = false;
    this.isUntitled = uri.scheme === 'untitled';
    this.isClosed = false;
    this.eol = /\r\n/.test(text) ? EOL_CRLF : EOL_LF;
    this._text = String(text);
    this._original = this._text;
    this._lineStartsCache = null;
  }
  _lineStarts() {
    if (this._lineStartsCache === null) {
      const starts = [0];
      const re = /\r\n|\r|\n/g;
      let m;
      while ((m = re.exec(this._text)) !== null) starts.push(m.index + m[0].length);
      this._lineStartsCache = starts;
    }
    return this._lineStartsCache;
  }
  _setText(text) {
    this._text = text;
    this._lineStartsCache = null;
    this.version += 1;
    this.isDirty = this.isUntitled ? false : this._text !== this._original;
  }
  get lineCount() { return this._lineStarts().length; }
  lineAt(lineOrPosition) {
    const line = typeof lineOrPosition === 'number' ? lineOrPosition : lineOrPosition.line;
    const starts = this._lineStarts();
    if (line < 0 || line >= starts.length) throw new Error('Illegal line number: ' + line);
    const start = starts[line];
    let end = line + 1 < starts.length ? starts[line + 1] : this._text.length;
    let breakLen = 0;
    if (line + 1 < starts.length) {
      breakLen = starts[line + 1] - end + 0;
      // walk back over the line break characters
      let e = end;
      while (e > start && (this._text[e - 1] === '\n' || this._text[e - 1] === '\r')) { e -= 1; breakLen++; }
      end = e;
    } else {
      end = this._text.length;
    }
    const text = this._text.slice(start, end);
    const lineBreak = line + 1 < starts.length ? starts[line + 1] - end : 0;
    let firstNonWs = 0;
    while (firstNonWs < text.length && /\s/.test(text[firstNonWs])) firstNonWs += 1;
    return {
      lineNumber: line,
      text: text,
      range: new Range(line, 0, line, text.length),
      rangeIncludingLineBreak: new Range(line, 0, line + (lineBreak > 0 ? 1 : 0), lineBreak > 0 ? 0 : text.length),
      firstNonWhitespaceCharacterIndex: firstNonWs,
      isEmptyOrWhitespace: text.trim().length === 0,
    };
  }
  getText(range) {
    if (!range) return this._text;
    const start = this.offsetAt(range.start);
    const end = this.offsetAt(range.end);
    return this._text.slice(start, Math.max(start, end));
  }
  offsetAt(position) {
    const starts = this._lineStarts();
    const line = Math.max(0, Math.min(position.line, starts.length - 1));
    const start = starts[line];
    let end = line + 1 < starts.length ? starts[line + 1] : this._text.length;
    while (end > start && (this._text[end - 1] === '\n' || this._text[end - 1] === '\r')) end -= 1;
    const character = Math.max(0, Math.min(position.character, end - start));
    return start + character;
  }
  positionAt(offset) {
    const starts = this._lineStarts();
    let lo = 0, hi = starts.length - 1;
    const clamped = Math.max(0, Math.min(offset, this._text.length));
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (starts[mid] <= clamped) lo = mid; else hi = mid - 1;
    }
    let lineEnd = lo + 1 < starts.length ? starts[lo + 1] : this._text.length;
    while (lineEnd > starts[lo] && (this._text[lineEnd - 1] === '\n' || this._text[lineEnd - 1] === '\r')) lineEnd -= 1;
    return new Position(lo, Math.min(clamped, lineEnd) - starts[lo]);
  }
  validatePosition(position) {
    const line = Math.max(0, Math.min(position.line, this.lineCount - 1));
    const lineText = this.lineAt(line).text;
    return new Position(line, Math.max(0, Math.min(position.character, lineText.length)));
  }
  validateRange(range) {
    const start = this.validatePosition(range.start);
    const end = this.validatePosition(range.end);
    return start.isBefore(end) ? new Range(start, end) : new Range(end, start);
  }
  getWordRangeAtPosition(position, regex) {
    const line = this.lineAt(position.line).text;
    const re = regex || /[A-Za-z0-9_$]+/g;
    let m;
    while ((m = re.exec(line)) !== null) {
      if (m[0].length === 0) { re.lastIndex += 1; continue; }
      if (m.index <= position.character && position.character <= m.index + m[0].length) {
        return new Range(position.line, m.index, position.line, m.index + m[0].length);
      }
    }
    return undefined;
  }
  save() {
    if (this.uri.scheme === 'file') {
      try { fs.writeFileSync(this.uri.fsPath, this._text); this._original = this._text; this.isDirty = false; } catch (e) { return Promise.reject(e); }
    }
    return Promise.resolve(true);
  }
  _applyOps(ops) {
    // ops: [{start: Position, end: Position, text: string}]
    const resolved = ops.map((op) => {
      const start = this.offsetAt(op.start);
      const end = Math.max(start, this.offsetAt(op.end));
      const s = Math.min(start, end), e = Math.max(start, end);
      return { s: s, e: e, text: op.text };
    }).sort((a, b) => b.s - a.s || b.e - a.e);
    let text = this._text;
    for (const op of resolved) text = text.slice(0, op.s) + op.text + text.slice(op.e);
    this._setText(text);
  }
}

const openDocuments = new Map();

function docKey(uri) { return uri.toString(); }

function getDocument(uri) {
  const key = docKey(uri);
  const existing = openDocuments.get(key);
  if (existing) return existing;
  let text = '';
  if (uri.scheme === 'file') {
    text = fs.readFileSync(uri.fsPath, 'utf8');
  }
  const doc = new TextDocument(uri, text);
  openDocuments.set(key, doc);
  return doc;
}

function asRange(value) {
  if (value instanceof Range) return value;
  if (value && value.range instanceof Range) return value.range;
  if (value && value.selection instanceof Range) return value.selection;
  if (value && value.start && value.end) return new Range(value.start, value.end);
  if (value instanceof Position) return new Range(value, value);
  return value;
}
function asPosition(value) {
  if (value instanceof Position) return value;
  if (value && value.start instanceof Position) return value.start;
  return value;
}

class TextEditorEdit {
  constructor() { this._ops = []; this._ended = false; }
  replace(location, value) {
    const r = asRange(location);
    this._ops.push({ start: r.start, end: r.end, text: String(value) });
  }
  insert(location, value) {
    const p = asPosition(location);
    this._ops.push({ start: p, end: p, text: String(value) });
  }
  delete(location) {
    const r = asRange(location);
    this._ops.push({ start: r.start, end: r.end, text: '' });
  }
  setEndOfLine() {}
}

class TextEditor {
  constructor(document, viewColumn) {
    this.document = document;
    this.selection = new Selection(new Position(0, 0), new Position(0, 0));
    this.selections = [this.selection];
    this.options = { tabSize: 4, insertSpaces: true };
    this.viewColumn = viewColumn || 1;
    this.visibleRanges = [new Range(0, 0, 0, 0)];
  }
  edit(callback) {
    const builder = new TextEditorEdit();
    const result = callback(builder);
    if (result === false) return Promise.resolve(false);
    this.document._applyOps(builder._ops);
    return Promise.resolve(true);
  }
  setDecorations() {}
  revealRange() {}
  show() {}
  hide() {}
}

class WorkspaceEdit {
  constructor() { this._entries = new Map(); }
  _entry(uri) {
    const key = docKey(uri);
    let e = this._entries.get(key);
    if (!e) { e = { uri: uri, ops: [] }; this._entries.set(key, e); }
    return e;
  }
  replace(uri, range, newText) {
    const r = asRange(range);
    this._entry(uri).ops.push({ start: r.start, end: r.end, text: String(newText) });
  }
  insert(uri, position, newText) {
    const p = asPosition(position);
    this._entry(uri).ops.push({ start: p, end: p, text: String(newText) });
  }
  delete(uri, range) {
    const r = asRange(range);
    this._entry(uri).ops.push({ start: r.start, end: r.end, text: '' });
  }
  set(uri, edits) {
    for (const e of edits || []) {
      const r = asRange(e.range);
      this._entry(uri).ops.push({ start: r.start, end: r.end, text: String(e.newText) });
    }
  }
  entries() { return Array.from(this._entries.values()).map((e) => [e.uri, e.ops.map((o) => ({ range: new Range(o.start, o.end), newText: o.text }))]); }
  get size() { return this._entries.size; }
  has(uri) { return this._entries.has(docKey(uri)); }
}

function applyWorkspaceEdit(edit) {
  try {
    for (const e of edit._entries.values()) {
      const doc = getDocument(e.uri);
      doc._applyOps(e.ops);
    }
    return Promise.resolve(true);
  } catch (err) {
    logLine('error', 'applyEdit failed: ' + (err && err.message || err));
    return Promise.resolve(false);
  }
}

// ---------------------------------------------------------------------------
// Configuration / state
// ---------------------------------------------------------------------------
function loadJson(file, fallback) {
  try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch (_) { return fallback; }
}
const settingsFile = path.join(HOST_STATE_DIR, 'settings.json');
let configData = loadJson(settingsFile, {});

function findConfig(section, key) {
  const dotted = section ? section + '.' + key : key;
  const has = (obj, k) => Object.prototype.hasOwnProperty.call(obj, k);
  if (has(configData, dotted)) return configData[dotted];
  if (section) {
    if (key === undefined) return has(configData, section) ? configData[section] : undefined;
    const sec = configData[section];
    if (sec && typeof sec === 'object' && has(sec, key)) return sec[key];
  }
  let cur = configData;
  for (const part of String(dotted).split('.')) {
    if (cur && typeof cur === 'object' && part in cur) cur = cur[part];
    else return undefined;
  }
  return cur;
}
function writeConfig(section, key, value) {
  const dotted = section ? section + '.' + key : key;
  configData[dotted] = value;
  try { fs.mkdirSync(HOST_STATE_DIR, { recursive: true }); fs.writeFileSync(settingsFile, JSON.stringify(configData, null, 2)); } catch (e) { logLine('warn', 'settings save failed: ' + e.message); }
}
function getConfiguration(section) {
  return {
    get(key, defaultValue) { const v = findConfig(section, key); return v === undefined ? defaultValue : v; },
    has(key) { return findConfig(section, key) !== undefined; },
    inspect(key) { return { key: section ? section + '.' + key : key, defaultValue: undefined, globalValue: findConfig(section, key) }; },
    update(key, value) { writeConfig(section, key, value); return Promise.resolve(); },
  };
}

class Memento {
  constructor(file) {
    this._file = file;
    this._data = loadJson(file, {});
    if (!this._data || typeof this._data !== 'object') this._data = {};
  }
  keys() { return Object.keys(this._data); }
  get(key, defaultValue) { return Object.prototype.hasOwnProperty.call(this._data, key) ? this._data[key] : defaultValue; }
  update(key, value) {
    if (value === undefined) delete this._data[key]; else this._data[key] = value;
    try {
      fs.mkdirSync(path.dirname(this._file), { recursive: true });
      fs.writeFileSync(this._file, JSON.stringify(this._data));
    } catch (e) { logLine('warn', 'state save failed: ' + e.message); }
    return Promise.resolve();
  }
  setKeysForSync() {}
}

class SecretStorage {
  constructor() { this._data = new Map(); this._emitter = new EventEmitter(); this.onDidChange = this._emitter.event; }
  get(key) { return Promise.resolve(this._data.get(key)); }
  store(key, value) { this._data.set(key, value); this._emitter.fire({ key: key }); return Promise.resolve(); }
  delete(key) { this._data.delete(key); this._emitter.fire({ key: key }); return Promise.resolve(); }
  dispose() { this._data.clear(); this._emitter.dispose(); }
}

// ---------------------------------------------------------------------------
// Workspace scanning helpers
// ---------------------------------------------------------------------------
const workspacePath = process.env.TEA_EXT_WORKSPACE || '';
const workspaceUri = workspacePath ? Uri.file(workspacePath) : undefined;
const workspaceFolders = workspacePath
  ? [{ uri: workspaceUri, name: path.basename(workspacePath) || workspacePath, index: 0 }]
  : undefined;

function globToRegExp(glob) {
  let s = String(glob).replace(/\\/g, '/');
  if (s.startsWith('./')) s = s.slice(2);
  let out = '';
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (c === '*') {
      if (s[i + 1] === '*') {
        if (s[i + 2] === '/') { out += '(?:.*/)?'; i += 2; } else { out += '.*'; i += 1; }
      } else out += '[^/]*';
    } else if (c === '?') out += '[^/]';
    else if ('\\^$.|+()[]{}'.includes(c)) out += '\\' + c;
    else out += c;
  }
  return new RegExp('^' + out + '$');
}

function walkFiles(root, out, limit) {
  if (out.length >= limit) return;
  let entries;
  try { entries = fs.readdirSync(root, { withFileTypes: true }); } catch (_) { return; }
  for (const ent of entries) {
    if (out.length >= limit) return;
    if (ent.name === '.git' || ent.name === 'node_modules') continue;
    const full = path.join(root, ent.name);
    if (ent.isDirectory()) walkFiles(full, out, limit);
    else if (ent.isFile()) out.push(full);
  }
}

function selectWorkspaceFolder(scope) {
  if (!workspaceFolders) return undefined;
  if (scope && scope.uri) return workspaceFolders.find((f) => f.uri.toString() === scope.uri.toString()) || workspaceFolders[0];
  return workspaceFolders[0];
}

// ---------------------------------------------------------------------------
// Extension host API surface
// ---------------------------------------------------------------------------
const commandHandlers = new Map();
const treeProviders = new Map();
const loadedExtensions = new Map();
const extensionEmitters = {
  onDidChange: new EventEmitter(),
};
let lastExtensionActivationError = null;

function makeExtensionHandle(ext) {
  return {
    id: ext.id,
    extensionUri: Uri.file(ext.dir),
    extensionPath: ext.dir,
    get isActive() { return !!ext.active; },
    get exports() { return ext.exports; },
    activate() { return activateExtension(ext.id); },
    packageJSON: ext.pkg || loadJson(path.join(ext.dir, 'package.json'), {}),
    extensionKind: 1,
  };
}

function makeEnvVarCollection() {
  const map = new Map();
  const persist = () => {};
  return {
    persistent: false,
    prepend(variable, value) { map.set(variable, { value: String(value), type: 'prepend' }); },
    append(variable, value) { map.set(variable, { value: String(value), type: 'append' }); },
    replace(variable, value) { map.set(variable, { value: String(value), type: 'replace' }); },
    delete(variable) { map.delete(variable); },
    clear() { map.clear(); },
    forEach(cb) { map.forEach((v, k) => cb(k, v)); },
    get(variable) { return map.get(variable); },
    description: undefined,
    [Symbol.iterator]() { return map.entries(); },
  };
}

function makeContext(ext, pkg) {
  const stateDir = path.join(HOST_STATE_DIR, 'ext-state', ext.id);
  fs.mkdirSync(stateDir, { recursive: true });
  const globalStoragePath = path.join(stateDir, 'globalStorage');
  const storagePath = path.join(stateDir, 'workspaceStorage');
  const logPath = path.join(stateDir, 'logs');
  for (const d of [globalStoragePath, storagePath, logPath]) { try { fs.mkdirSync(d, { recursive: true }); } catch (_) {} }
  const globalState = new Memento(path.join(stateDir, 'globalState.json'));
  const workspaceState = new Memento(path.join(stateDir, 'workspaceState.json'));
  const secrets = new SecretStorage();
  const context = {
    subscriptions: [],
    workspaceState: workspaceState,
    globalState: globalState,
    secrets: secrets,
    extensionUri: Uri.file(ext.dir),
    extensionPath: ext.dir,
    environmentVariableCollection: makeEnvVarCollection(),
    asAbsolutePath: (rel) => path.join(ext.dir, rel),
    storageUri: Uri.file(storagePath),
    storagePath: storagePath,
    globalStorageUri: Uri.file(globalStoragePath),
    globalStoragePath: globalStoragePath,
    logUri: Uri.file(logPath),
    logPath: logPath,
    extensionMode: 1,
    extension: makeExtensionHandle(ext),
    languageModelAccessInformation: { onDidChange: makeEventEmitter().event, canSendRequest: () => undefined },
  };
  return context;
}

function createOutputChannel(name, options) {
  const append = (text) => logLine('info', '[' + name + '] ' + text);
  return {
    name: name,
    append: append,
    appendLine: (text) => append(String(text)),
    replace: (text) => append(String(text)),
    clear() {},
    show() {},
    hide() {},
    dispose() {},
    trace: (m) => logLine('debug', '[' + name + '] ' + m),
    debug: (m) => logLine('debug', '[' + name + '] ' + m),
    info: (m) => logLine('info', '[' + name + '] ' + m),
    warn: (m) => logLine('warn', '[' + name + '] ' + m),
    error: (m) => logLine('error', '[' + name + '] ' + m),
  };
}

function createStatusBarItem(alignmentOrId, alignmentOrPriority, priority) {
  const item = {
    alignment: 2,
    priority: priority === undefined ? 0 : priority,
    text: '',
    tooltip: undefined,
    command: undefined,
    color: undefined,
    backgroundColor: undefined,
    name: undefined,
    accessibilityInformation: undefined,
    show() {},
    hide() {},
    dispose() {},
  };
  return item;
}

function createTreeView(viewId, options) {
  const selEmitter = new EventEmitter();
  const visEmitter = new EventEmitter();
  const expandEmitter = new EventEmitter();
  const collapseEmitter = new EventEmitter();
  return {
    visible: true,
    selection: [],
    onDidChangeSelection: selEmitter.event,
    onDidChangeVisibility: visEmitter.event,
    onDidExpandElement: expandEmitter.event,
    onDidCollapseElement: collapseEmitter.event,
    onDidChangeCheckboxState: makeEventEmitter().event,
    reveal: () => Promise.resolve(),
    dispose() { selEmitter.dispose(); visEmitter.dispose(); expandEmitter.dispose(); collapseEmitter.dispose(); },
    title: options && options.title ? String(options.title) : undefined,
    description: undefined,
    message: undefined,
    badge: undefined,
  };
}

function stubProviderRegistration() {
  return function () { return new Disposable(() => {}); };
}

function createWebviewPanelStub(viewType, title) {
  const msgEmitter = new EventEmitter();
  const disposeEmitter = new EventEmitter();
  const viewStateEmitter = new EventEmitter();
  const webview = {
    html: '',
    options: {},
    cspSource: '',
    onDidReceiveMessage: msgEmitter.event,
    postMessage: () => Promise.resolve(true),
    asWebviewUri: (uri) => uri,
  };
  return {
    viewType: viewType,
    title: title,
    webview: webview,
    visible: true,
    active: true,
    viewColumn: 1,
    onDidDispose: disposeEmitter.event,
    onDidChangeViewState: viewStateEmitter.event,
    reveal() {},
    dispose() { disposeEmitter.fire(); },
  };
}

const Uri2 = Uri;
const windowEmitter = {
  activeTextEditor: new EventEmitter(),
  visibleTextEditors: new EventEmitter(),
  textEditorSelection: new EventEmitter(),
  textEditorVisibleRanges: new EventEmitter(),
  windowState: new EventEmitter(),
  activeColorTheme: new EventEmitter(),
  terminalState: new EventEmitter(),
  terminalOpen: new EventEmitter(),
  terminalClose: new EventEmitter(),
  terminalShellExecution: new EventEmitter(),
  terminalShellExecutionEnd: new EventEmitter(),
};

const statusBarItems = [];
const outputChannels = [];

class TreeItem {
  constructor(label, collapsibleState) {
    this.label = label;
    this.collapsibleState = collapsibleState === undefined ? 0 : collapsibleState;
  }
}

class ThemeIcon {
  constructor(id, color) { this.id = id; this.color = color; }
}
class ThemeColor {
  constructor(id) { this.id = id; }
}
class MarkdownString {
  constructor(value, supportThemeIcons) { this.value = value || ''; this.supportThemeIcons = !!supportThemeIcons; this.isTrusted = false; }
  appendText(v) { this.value += v; return this; }
  appendMarkdown(v) { this.value += v; return this; }
  appendCodeblock(v, lang) { this.value += '\n```' + (lang || '') + '\n' + v + '\n```\n'; return this; }
}
class SnippetString {
  constructor(value) { this.value = value || ''; }
}
class CompletionItem {
  constructor(label, kind) { this.label = label; this.kind = kind; this.detail = undefined; this.documentation = undefined; this.insertText = undefined; this.sortText = undefined; this.filterText = undefined; this.range = undefined; this.command = undefined; this.textEdit = undefined; this.additionalTextEdits = undefined; }
}
class CompletionList {
  constructor(items, isIncomplete) { this.items = items || []; this.isIncomplete = !!isIncomplete; }
}
class Hover {
  constructor(contents, range) { this.contents = Array.isArray(contents) ? contents : [contents]; this.range = range; }
}
class Diagnostic {
  constructor(range, message, severity) {
    this.range = range;
    this.message = message;
    this.severity = severity === undefined ? 0 : severity;
    this.source = undefined; this.code = undefined; this.relatedInformation = undefined; this.tags = undefined;
  }
}
class DiagnosticRelatedInformation {
  constructor(location, message) { this.location = location; this.message = message; }
}
class CodeAction {
  constructor(title, kind) { this.title = title; this.kind = kind; this.diagnostics = undefined; this.edit = undefined; this.command = undefined; this.isPreferred = undefined; }
}
class CodeActionKind {
  constructor(value) { this.value = value; }
  append(parts) { return new CodeActionKind(this.value ? this.value + '.' + parts : parts); }
}
CodeActionKind.Empty = new CodeActionKind('');
CodeActionKind.QuickFix = new CodeActionKind('quickfix');
CodeActionKind.Refactor = new CodeActionKind('refactor');
CodeActionKind.RefactorExtract = new CodeActionKind('refactor.extract');
CodeActionKind.RefactorInline = new CodeActionKind('refactor.inline');
CodeActionKind.RefactorRewrite = new CodeActionKind('refactor.rewrite');
CodeActionKind.Source = new CodeActionKind('source');
CodeActionKind.SourceOrganizeImports = new CodeActionKind('source.organizeImports');
CodeActionKind.SourceFixAll = new CodeActionKind('source.fixAll');

class CompletionItemKind {
  constructor(value) { this.value = value; }
  append(parts) { return new CompletionItemKind(this.value ? this.value + '.' + parts : parts); }
}
CompletionItemKind.Text = 0; CompletionItemKind.Method = 1; CompletionItemKind.Function = 2;
CompletionItemKind.Constructor = 3; CompletionItemKind.Field = 4; CompletionItemKind.Variable = 5;
CompletionItemKind.Class = 6; CompletionItemKind.Interface = 7; CompletionItemKind.Module = 8;
CompletionItemKind.Property = 9; CompletionItemKind.Unit = 10; CompletionItemKind.Value = 11;
CompletionItemKind.Enum = 12; CompletionItemKind.Keyword = 13; CompletionItemKind.Snippet = 14;
CompletionItemKind.Color = 15; CompletionItemKind.File = 16; CompletionItemKind.Reference = 17;
CompletionItemKind.Folder = 18; CompletionItemKind.EnumMember = 19; CompletionItemKind.Constant = 20;
CompletionItemKind.Struct = 21; CompletionItemKind.Event = 22; CompletionItemKind.Operator = 23;
CompletionItemKind.TypeParameter = 24;

class SymbolKind {
  constructor(value) { this.value = value; }
  append(parts) { return new SymbolKind(this.value ? this.value + '.' + parts : parts); }
}
SymbolKind.File = 0; SymbolKind.Module = 1; SymbolKind.Namespace = 2; SymbolKind.Package = 3;
SymbolKind.Class = 4; SymbolKind.Method = 5; SymbolKind.Property = 6; SymbolKind.Field = 7;
SymbolKind.Constructor = 8; SymbolKind.Enum = 9; SymbolKind.Interface = 10; SymbolKind.Function = 11;
SymbolKind.Variable = 12; SymbolKind.Constant = 13; SymbolKind.String = 14; SymbolKind.Number = 15;
SymbolKind.Boolean = 16; SymbolKind.Array = 17; SymbolKind.Object = 18; SymbolKind.Key = 19;
SymbolKind.Null = 20; SymbolKind.EnumMember = 21; SymbolKind.Struct = 22; SymbolKind.Event = 23;
SymbolKind.Operator = 24; SymbolKind.TypeParameter = 25;

class DocumentSymbol {
  constructor(name, detail, kind, range, selectionRange) {
    this.name = name; this.detail = detail; this.kind = kind; this.range = range; this.selectionRange = selectionRange || range; this.children = []; this.tags = undefined;
  }
}
class WorkspaceSymbol {
  constructor(name, kind, containerNameOrLocation) {
    this.name = name; this.kind = kind; this.location = typeof containerNameOrLocation === 'string' ? undefined : containerNameOrLocation; this.containerName = typeof containerNameOrLocation === 'string' ? containerNameOrLocation : undefined;
  }
}
class CodeLens {
  constructor(range, command) { this.range = range; this.command = command; this.isResolved = false; }
}
class DocumentLink {
  constructor(range, target) { this.range = range; this.target = target; }
}
class FoldingRange {
  constructor(start, end) { this.start = start; this.end = end; this.kind = undefined; }
}
class SelectionRange {
  constructor(range, parent) { this.range = range; this.parent = parent; }
}
class Location2 extends Location {}
class TextEdit {
  constructor(range, newText) { this.range = range; this.newText = newText; }
  static replace(range, newText) { return new TextEdit(range, newText); }
  static insert(position, newText) { return new TextEdit(new Range(position, position), newText); }
  static delete(range) { return new TextEdit(range, ''); }
}
class InlayHint {
  constructor(position, label, kind) { this.position = position; this.label = label; this.kind = kind; this.paddingLeft = undefined; this.paddingRight = undefined; this.tooltip = undefined; this.textEdits = undefined; }
}

const diagnosticCollections = [];

function createDiagnosticCollection(name) {
  const map = new Map();
  const emitter = new EventEmitter();
  const col = {
    name: name || 'default',
    set(uri, diagnostics) {
      if (Array.isArray(uri)) {
        for (const [u, d] of uri) { if (d) map.set(docKey(u), { uri: u, diagnostics: d }); else map.delete(docKey(u)); }
        emitter.fire({ uris: Array.from(map.values()).map((x) => x.uri) });
      } else {
        if (diagnostics) map.set(docKey(uri), { uri: uri, diagnostics: diagnostics }); else map.delete(docKey(uri));
        emitter.fire({ uris: [uri] });
      }
    },
    delete(uri) { if (uri) map.delete(docKey(uri)); else map.clear(); },
    clear() { map.clear(); },
    forEach(cb, thisArg) { for (const v of map.values()) cb.call(thisArg, v.uri, v.diagnostics, col); },
    get(uri) { const e = map.get(docKey(uri)); return e ? e.diagnostics : undefined; },
    has(uri) { return map.has(docKey(uri)); },
    dispose() { map.clear(); emitter.dispose(); const i = diagnosticCollections.indexOf(col); if (i >= 0) diagnosticCollections.splice(i, 1); },
    onDidChangeDiagnostics: emitter.event,
  };
  diagnosticCollections.push(col);
  return col;
}

// ---------------------------------------------------------------------------
// vscode module facade
// ---------------------------------------------------------------------------
const vscode = {
  version: '1.96.0-tea-shim',
  Uri: Uri,
  Position: Position,
  Range: Range,
  Selection: Selection,
  Location: Location,
  Disposable: Disposable,
  EventEmitter: EventEmitter,
  CancellationTokenSource: CancellationTokenSource,
  TextEdit: TextEdit,
  WorkspaceEdit: WorkspaceEdit,
  CompletionItem: CompletionItem,
  CompletionList: CompletionList,
  CompletionItemKind: CompletionItemKind,
  Hover: Hover,
  MarkdownString: MarkdownString,
  SnippetString: SnippetString,
  Diagnostic: Diagnostic,
  DiagnosticRelatedInformation: DiagnosticRelatedInformation,
  CodeAction: CodeAction,
  CodeActionKind: CodeActionKind,
  SymbolKind: SymbolKind,
  DocumentSymbol: DocumentSymbol,
  WorkspaceSymbol: WorkspaceSymbol,
  CodeLens: CodeLens,
  DocumentLink: DocumentLink,
  FoldingRange: FoldingRange,
  SelectionRange: SelectionRange,
  InlayHint: InlayHint,
  TreeItem: TreeItem,
  ThemeIcon: ThemeIcon,
  ThemeColor: ThemeColor,
  DiagnosticSeverity: { Error: 0, Warning: 1, Information: 2, Hint: 3 },
  EndOfLine: { LF: 1, CRLF: 2 },
  FileType: { Unknown: 0, File: 1, Directory: 2, SymbolicLink: 64 },
  FileChangeType: { Changed: 1, Created: 2, Deleted: 3 },
  TreeItemCollapsibleState: { None: 0, Collapsed: 1, Expanded: 2 },
  StatusBarAlignment: { Left: 1, Right: 2 },
  ViewColumn: { Active: -1, Beside: -2, One: 1, Two: 2, Three: 3, Four: 4, Five: 5, Six: 6, Seven: 7, Eight: 8, Nine: 9 },
  ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
  ExtensionMode: { Production: 1, Development: 2, Test: 3 },
  ProgressLocation: { SourceControl: 1, Window: 10, Notification: 15 },
  TextEditorRevealType: { Default: 0, InCenter: 1, InCenterIfOutsideViewport: 2, AtTop: 3 },
  TextDocumentSaveReason: { Manual: 1, AfterDelay: 2, FocusOut: 3 },
  ExtensionKind: { UI: 1, Workspace: 2 },
  QuickPickItemKind: { Separator: -1, Default: 0 },

  commands: {
    registerCommand(id, callback, thisArg) {
      commandHandlers.set(id, { callback: callback, thisArg: thisArg });
      return new Disposable(() => { const cur = commandHandlers.get(id); if (cur && cur.callback === callback) commandHandlers.delete(id); });
    },
    executeCommand(command) {
      const args = Array.prototype.slice.call(arguments, 1);
      return executeCommandInternal(command, args);
    },
    getCommands() { return Promise.resolve(Array.from(commandHandlers.keys())); },
    registerTextEditorCommand(id, callback, thisArg) {
      return vscode.commands.registerCommand(id, function (editorOrUri, ...rest) {
        const editor = vscode.window.activeTextEditor || createFallbackEditor();
        return callback.apply(thisArg, [editor, new TextEditorEdit(), ...rest]);
      });
    },
  },

  window: {
    get activeTextEditor() { return undefined; },
    get visibleTextEditors() { return []; },
    get state() { return { focused: true }; },
    showInformationMessage() {
      const args = Array.prototype.slice.call(arguments);
      logLine('info', 'showInformationMessage: ' + args.map(fmtArg).join(' '));
      return Promise.resolve(undefined);
    },
    showWarningMessage() {
      const args = Array.prototype.slice.call(arguments);
      logLine('warn', 'showWarningMessage: ' + args.map(fmtArg).join(' '));
      return Promise.resolve(undefined);
    },
    showErrorMessage() {
      const args = Array.prototype.slice.call(arguments);
      logLine('error', 'showErrorMessage: ' + args.map(fmtArg).join(' '));
      return Promise.resolve(undefined);
    },
    showQuickPick(items) {
      // Headless: never block. If a default/active item exists we still resolve undefined
      // so non-interactive runs cannot silently pick the wrong action.
      logLine('info', 'showQuickPick: ' + (items && items.length !== undefined ? items.length + ' items' : 'items'));
      return Promise.resolve(undefined);
    },
    showInputBox(options) {
      logLine('info', 'showInputBox: ' + (options && options.prompt || ''));
      return Promise.resolve(options && options.value !== undefined ? options.value : undefined);
    },
    showOpenDialog() { return Promise.resolve(undefined); },
    showSaveDialog() { return Promise.resolve(undefined); },
    showTextDocument(docOrUri) {
      try {
        const uri = docOrUri instanceof Uri ? docOrUri : (docOrUri && docOrUri.uri) ? docOrUri.uri : Uri.file(String(docOrUri));
        const doc = docOrUri instanceof TextDocument ? docOrUri : getDocument(uri);
        return Promise.resolve(new TextEditor(doc));
      } catch (e) { return Promise.reject(e); }
    },
    createOutputChannel(name, options) {
      const ch = createOutputChannel(name, options);
      outputChannels.push(ch);
      return ch;
    },
    createStatusBarItem(alignment, priority) {
      const item = createStatusBarItem(alignment, priority);
      statusBarItems.push(item);
      return item;
    },
    createTreeView(viewId, options) {
      const tv = createTreeView(viewId, options);
      treeProviders.set(viewId, options && options.treeDataProvider);
      return tv;
    },
    registerTreeDataProvider(viewId, provider) {
      treeProviders.set(viewId, provider);
      return new Disposable(() => { if (treeProviders.get(viewId) === provider) treeProviders.delete(viewId); });
    },
    registerWebviewViewProvider() { return new Disposable(() => {}); },
    registerWebviewPanelSerializer() { return new Disposable(() => {}); },
    registerCustomEditorProvider() { return new Disposable(() => {}); },
    createWebviewPanel(viewType, title) { return createWebviewPanelStub(viewType, title); },
    createTerminal(options) {
      const closeEmitter = new EventEmitter();
      const name = typeof options === 'string' ? options : (options && options.name) || 'terminal';
      const term = {
        name: name,
        processId: undefined,
        creationOptions: options,
        exitStatus: undefined,
        shellIntegration: undefined,
        state: { isInteractedWith: false },
        sendText(text) { logLine('info', 'terminal[' + name + '].sendText: ' + text); },
        show() {},
        hide() {},
        dispose() { closeEmitter.fire({ exitCode: 0 }); },
        onDidClose: closeEmitter.event,
        onDidChangeTerminalState: makeEventEmitter().event,
        onDidWriteData: makeEventEmitter().event,
      };
      return term;
    },
    withProgress(options, task) {
      const token = new CancellationTokenSource().token;
      try { return Promise.resolve(task({ report() {} }, token)); }
      catch (e) { return Promise.reject(e); }
    },
    setStatusBarMessage() { return new Disposable(() => {}); },
    createTextEditorDecorationType(options) { return { key: 'tea-decoration', dispose() {}, options: options }; },
    registerUriHandler() { return new Disposable(() => {}); },
    createInputBox() {
      const emitter = new EventEmitter();
      return { value: '', placeholder: '', title: undefined, prompt: undefined, validationMessage: undefined, busy: false, enabled: true, ignoreFocusOut: false, show() {}, hide() {}, dispose() {}, onDidChangeValue: emitter.event, onDidAccept: emitter.event, onDidHide: emitter.event, onDidTriggerButton: emitter.event };
    },
    createQuickPick() {
      const emitter = new EventEmitter();
      return { items: [], selectedItems: [], activeItems: [], value: '', placeholder: '', title: undefined, busy: false, enabled: true, canSelectMany: false, ignoreFocusOut: false, show() {}, hide() {}, dispose() {}, onDidChangeValue: emitter.event, onDidChangeActive: emitter.event, onDidChangeSelection: emitter.event, onDidAccept: emitter.event, onDidHide: emitter.event, onDidTriggerButton: emitter.event, onDidTriggerItemButton: emitter.event };
    },
    get activeColorTheme() { return { kind: 2 }; },
    get visibleTextEditors2() { return []; },
    onDidChangeActiveTextEditor: windowEmitter.activeTextEditor.event,
    onDidChangeVisibleTextEditors: windowEmitter.visibleTextEditors.event,
    onDidChangeTextEditorSelection: windowEmitter.textEditorSelection.event,
    onDidChangeTextEditorVisibleRanges: windowEmitter.textEditorVisibleRanges.event,
    onDidChangeWindowState: windowEmitter.windowState.event,
    onDidChangeActiveColorTheme: windowEmitter.activeColorTheme.event,
    onDidChangeTerminalState: windowEmitter.terminalState.event,
    onDidOpenTerminal: windowEmitter.terminalOpen.event,
    onDidCloseTerminal: windowEmitter.terminalClose.event,
    onDidStartTerminalShellExecution: windowEmitter.terminalShellExecution.event,
    onDidEndTerminalShellExecution: windowEmitter.terminalShellExecutionEnd.event,
    showNotebookDocument() { return Promise.resolve(undefined); },
    createOutputChannel2: undefined,
  },

  workspace: {
    get workspaceFolders() { return workspaceFolders; },
    get rootPath() { return workspacePath || undefined; },
    get name() { return workspacePath ? path.basename(workspacePath) : undefined; },
    get textDocuments() { return Array.from(openDocuments.values()); },
    get isTrusted() { return false; },
    get trusted() { return false; },
    getConfiguration(section) { return getConfiguration(section); },
    openTextDocument(arg) {
      try {
        if (arg instanceof Uri) return Promise.resolve(getDocument(arg));
        if (typeof arg === 'string') {
          if (!arg.includes('\n') && (fs.existsSync(arg))) return Promise.resolve(getDocument(Uri.file(arg)));
          const doc = new TextDocument(new Uri('untitled', '', 'Untitled-' + Math.random().toString(36).slice(2, 10), '', ''), arg, 'plaintext');
          openDocuments.set(docKey(doc.uri), doc);
          return Promise.resolve(doc);
        }
        if (arg && typeof arg === 'object') {
          const lang = arg.language || 'plaintext';
          const content = typeof arg.content === 'string' ? arg.content : '';
          const doc = new TextDocument(new Uri('untitled', '', 'Untitled-' + Math.random().toString(36).slice(2, 10), '', ''), content, lang);
          openDocuments.set(docKey(doc.uri), doc);
          return Promise.resolve(doc);
        }
        return Promise.reject(new Error('unsupported openTextDocument argument'));
      } catch (e) { return Promise.reject(e); }
    },
    applyEdit(edit) { return applyWorkspaceEdit(edit); },
    saveAll() { return Promise.resolve(true); },
    save() { return Promise.resolve(true); },
    asRelativePath(pathOrUri) {
      const p = pathOrUri instanceof Uri ? pathOrUri.fsPath : String(pathOrUri);
      if (!workspacePath) return p;
      const rel = path.relative(workspacePath, p);
      return process.platform === 'win32' ? rel.replace(/\\/g, '/') : rel;
    },
    getWorkspaceFolder(uri) {
      if (!workspaceFolders) return undefined;
      return workspaceFolders.find((f) => uri.fsPath === f.uri.fsPath || uri.fsPath.startsWith(f.uri.fsPath + path.sep));
    },
    createFileSystemWatcher(pattern) {
      const create = new EventEmitter(), change = new EventEmitter(), del = new EventEmitter();
      return {
        onDidCreate: create.event,
        onDidChange: change.event,
        onDidDelete: del.event,
        dispose() { create.dispose(); change.dispose(); del.dispose(); },
      };
    },
    findFiles(include, exclude, maxResults, token) {
      const limit = Math.max(1, Math.min(maxResults || 1000, 5000));
      if (!workspacePath) return Promise.resolve([]);
      const inc = globToRegExp(include);
      const exc = exclude ? globToRegExp(exclude) : null;
      const all = [];
      walkFiles(workspacePath, all, 20000);
      const out = [];
      for (const f of all) {
        const rel = path.relative(workspacePath, f).replace(/\\/g, '/');
        if (inc.test(rel) && !(exc && exc.test(rel))) {
          out.push(Uri.file(f));
          if (out.length >= limit) break;
        }
      }
      return Promise.resolve(out);
    },
    fs: {
      async readFile(uri) { return new Uint8Array(await fs.promises.readFile(uri.fsPath)); },
      async writeFile(uri, content) {
        await fs.promises.mkdir(path.dirname(uri.fsPath), { recursive: true });
        await fs.promises.writeFile(uri.fsPath, Buffer.from(content));
      },
      async stat(uri) {
        const s = await fs.promises.stat(uri.fsPath);
        return { type: s.isDirectory() ? 2 : (s.isSymbolicLink() ? 64 : 1), ctime: s.ctimeMs, mtime: s.mtimeMs, size: s.size };
      },
      async readDirectory(uri) {
        const entries = await fs.promises.readdir(uri.fsPath, { withFileTypes: true });
        return entries.map((e) => [e.name, e.isDirectory() ? 2 : (e.isSymbolicLink() ? 64 : 1)]);
      },
      async createDirectory(uri) { await fs.promises.mkdir(uri.fsPath, { recursive: true }); },
      async delete(uri, options) {
        await fs.promises.rm(uri.fsPath, { recursive: !!(options && options.recursive), force: true });
      },
      async rename(source, target, options) {
        if (options && options.overwrite) { try { await fs.promises.rm(target.fsPath, { recursive: true, force: true }); } catch (_) {} }
        await fs.promises.mkdir(path.dirname(target.fsPath), { recursive: true });
        await fs.promises.rename(source.fsPath, target.fsPath);
      },
      async copy(source, target, options) {
        await fs.promises.mkdir(path.dirname(target.fsPath), { recursive: true });
        await fs.promises.cp(source.fsPath, target.fsPath, { recursive: true, force: !!(options && options.overwrite) });
      },
      isWritableFileSystem() { return true; },
    },
    registerTextDocumentContentProvider() { return new Disposable(() => {}); },
    registerFileSystemProvider() { return new Disposable(() => {}); },
    registerTaskProvider() { return new Disposable(() => {}); },
    registerNotebookSerializer() { return new Disposable(() => {}); },
    registerNotebookCellStatusBarItemProvider() { return new Disposable(() => {}); },
    registerDebugConfigurationProvider() { return new Disposable(() => {}); },
    registerDebugAdapterDescriptorFactory() { return new Disposable(() => {}); },
    registerDebugAdapterTrackerFactory() { return new Disposable(() => {}); },
    registerTerminalProfileProvider() { return new Disposable(() => {}); },
    registerMcpServerDefinitionProvider() { return new Disposable(() => {}); },
    onDidChangeConfiguration: makeEventEmitter().event,
    onDidChangeWorkspaceFolders: makeEventEmitter().event,
    onDidChangeTextDocument: makeEventEmitter().event,
    onDidOpenTextDocument: makeEventEmitter().event,
    onDidCloseTextDocument: makeEventEmitter().event,
    onDidSaveTextDocument: makeEventEmitter().event,
    onWillSaveTextDocument: makeEventEmitter().event,
    onDidCreateFiles: makeEventEmitter().event,
    onDidDeleteFiles: makeEventEmitter().event,
    onDidRenameFiles: makeEventEmitter().event,
    onWillCreateFiles: makeEventEmitter().event,
    onWillDeleteFiles: makeEventEmitter().event,
    onWillRenameFiles: makeEventEmitter().event,
  },

  languages: {
    createDiagnosticCollection(name) { return createDiagnosticCollection(name); },
    getDiagnostics(resource) {
      if (resource) return diagnosticCollections.flatMap((c) => { const d = c.get(resource); return d ? [[resource, d]] : []; });
      return diagnosticCollections.flatMap((c) => { const arr = []; c.forEach((uri, diags) => arr.push([uri, diags])); return arr; });
    },
    match() { return 0; },
    getLanguages() { return Promise.resolve([]); },
    setLanguageConfiguration() { return new Disposable(() => {}); },
    onDidChangeDiagnostics: makeEventEmitter().event,
    registerCompletionItemProvider: stubProviderRegistration(),
    registerHoverProvider: stubProviderRegistration(),
    registerDefinitionProvider: stubProviderRegistration(),
    registerDeclarationProvider: stubProviderRegistration(),
    registerImplementationProvider: stubProviderRegistration(),
    registerTypeDefinitionProvider: stubProviderRegistration(),
    registerReferenceProvider: stubProviderRegistration(),
    registerDocumentHighlightProvider: stubProviderRegistration(),
    registerDocumentFormattingEditProvider: stubProviderRegistration(),
    registerDocumentRangeFormattingEditProvider: stubProviderRegistration(),
    registerOnTypeFormattingEditProvider: stubProviderRegistration(),
    registerCodeActionsProvider: stubProviderRegistration(),
    registerCodeLensProvider: stubProviderRegistration(),
    registerDocumentSymbolProvider: stubProviderRegistration(),
    registerWorkspaceSymbolProvider: stubProviderRegistration(),
    registerRenameProvider: stubProviderRegistration(),
    registerSignatureHelpProvider: stubProviderRegistration(),
    registerDocumentLinkProvider: stubProviderRegistration(),
    registerDocumentColorProvider: stubProviderRegistration(),
    registerColorProvider: stubProviderRegistration(),
    registerFoldingRangeProvider: stubProviderRegistration(),
    registerSelectionRangeProvider: stubProviderRegistration(),
    registerCallHierarchyProvider: stubProviderRegistration(),
    registerTypeHierarchyProvider: stubProviderRegistration(),
    registerLinkedEditingRangeProvider: stubProviderRegistration(),
    registerInlayHintsProvider: stubProviderRegistration(),
    registerDocumentSemanticTokensProvider: stubProviderRegistration(),
    registerDocumentRangeSemanticTokensProvider: stubProviderRegistration(),
    registerEvaluatableExpressionProvider: stubProviderRegistration(),
    registerInlineValuesProvider: stubProviderRegistration(),
    registerDocumentDropEditProvider: stubProviderRegistration(),
    registerDocumentPasteEditProvider: stubProviderRegistration(),
  },

  extensions: {
    getExtension(id) {
      const ext = findLoaded(id);
      return ext ? makeExtensionHandle(ext) : undefined;
    },
    get all() { return Array.from(loadedExtensions.values()).map(makeExtensionHandle); },
    onDidChange: extensionEmitters.onDidChange.event,
  },

  env: {
    appName: 'Tea',
    appRoot: path.dirname(process.execPath || 'tea'),
    language: 'en',
    machineId: 'tea-machine',
    sessionId: 'tea-session',
    uriScheme: 'tea',
    version: process.versions.node || '0',
    isTelemetryEnabled: false,
    get remoteName() { return undefined; },
    get shell() { return undefined; },
    get appHost() { return process.platform; },
    clipboard: {
      readText() { return Promise.resolve(''); },
      writeText(text) { logLine('info', 'clipboard.writeText: ' + String(text)); return Promise.resolve(); },
    },
    openExternal(uri) { logLine('info', 'openExternal: ' + String(uri)); return Promise.resolve(true); },
    asExternalUri(uri) { return Promise.resolve(uri); },
    onDidChangeTelemetryEnabled: makeEventEmitter().event,
    onDidChangeShell: makeEventEmitter().event,
    withAppUri(uri) { return uri; },
  },

  tasks: {
    registerTaskProvider() { return new Disposable(() => {}); },
    executeTask() { return Promise.resolve({ exitCode: undefined }); },
    get taskExecutions() { return []; },
    onDidStartTask: makeEventEmitter().event,
    onDidEndTask: makeEventEmitter().event,
    onDidStartTaskProcess: makeEventEmitter().event,
    onDidEndTaskProcess: makeEventEmitter().event,
    onDidExecuteTask: makeEventEmitter().event,
  },

  debug: {
    registerDebugConfigurationProvider() { return new Disposable(() => {}); },
    registerDebugAdapterDescriptorFactory() { return new Disposable(() => {}); },
    registerDebugAdapterTrackerFactory() { return new Disposable(() => {}); },
    startDebugging() { return Promise.resolve(false); },
    stopDebugging() { return Promise.resolve(); },
    get activeDebugSession() { return undefined; },
    get activeDebugConsole() { return { append() {}, appendLine() {} }; },
    onDidStartDebugSession: makeEventEmitter().event,
    onDidTerminateDebugSession: makeEventEmitter().event,
    onDidChangeActiveDebugSession: makeEventEmitter().event,
    onDidReceiveDebugSessionCustomEvent: makeEventEmitter().event,
  },

  authentication: {
    getSession() { return Promise.resolve(undefined); },
    onDidChangeSessions: makeEventEmitter().event,
    registerAuthenticationProvider() { return new Disposable(() => {}); },
  },

  notebooks: {
    createNotebookController() {
      return { id: 'tea-controller', notebookType: 'tea', supportedLanguages: [], supportsExecutionOrder: false, executeHandler: undefined, createNotebookCellExecution: () => ({ start() {}, end() {}, clearOutput() {}, replaceOutput() {}, appendOutput() {}, execution: { startTime: 0, endTime: 0, executionOrder: 0 } }), dispose() {}, onDidChangeSelectedNotebooks: makeEventEmitter().event, updateNotebookAffinity() {}, label: '', description: '' };
    },
  },

  scm: {
    createSourceControl(id, label) {
      const e = new EventEmitter();
      return { id: id, label: label, rootUri: undefined, inputBox: undefined, count: 0, quickDiffProvider: undefined, commitTemplate: undefined, acceptInputCommand: undefined, statusBarCommands: undefined, createResourceGroup() { return { id: 'g', label: 'g', hideWhenEmpty: false, resourceStates: [], onDidChange: e.event, dispose() {} }; }, dispose() {}, onDidChange: e.event };
    },
  },

  comments: {
    createCommentController() {
      const e = new EventEmitter();
      return { id: 'tea-comments', label: 'Tea', options: undefined, commentingRangeProvider: undefined, commentingToggleState: undefined, createCommentThread(uri, range, comments) { return { uri: uri, range: range, comments: comments, collapsibleState: 1, canReply: true, contextValue: undefined, label: undefined, collapsibleState2: 1, onDidChangeCommentThread: e.event, dispose() {} }; }, dispose() {}, onDidChangeCommentingRanges: e.event };
    },
  },

  tests: {
    createTestController(id, label) {
      const e = new EventEmitter();
      return { id: id, label: label, items: { add() {}, replace() {}, delete() {}, forEach() {} }, createTestItem(id, label) { return { id: id, label: label, children: { add() {}, replace() {}, delete() {}, forEach() {} }, parent: undefined, tags: [], canResolveChildren: false, busy: false, description: undefined, error: undefined, range: undefined, uri: undefined, onDidChange: e.event }; }, createRunProfile(label, kind, runHandler) { return { label: label, kind: kind, isDefault: false, supportsContinuousRun: false, tag: undefined, configureHandler: undefined, dispose() {} }; }, createTestRun(request) { return { name: request.name, token: makeCancellationToken(), enqueued(test) { return { completed() {}, failed() {}, errored() {}, skipped() {}, appendMessage() {}, started: undefined, test: test, onDidChange: e.event, dispose() {}, completed2: undefined }; }, passed() {}, failed() {}, errored() {}, skipped() {}, appendOutput() {}, end() {} }; }, invalidateTestResults() {}, refreshHandler: undefined, resolveHandler: undefined, onDidChangeTest: e.event, dispose() {} };
    },
  },

  chat: {
    createChatParticipant() { return { dispose() {}, onDidReceiveFeedback: makeEventEmitter().event }; },
  },

  l10n: {
    bundle: undefined,
    t(message, args) {
      if (!args) return message;
      if (Array.isArray(args)) return message.replace(/\{(\d+)\}/g, (m, i) => (args[Number(i)] !== undefined ? String(args[Number(i)]) : m));
      return message.replace(/\{(\w+)\}/g, (m, k) => (args[k] !== undefined ? String(args[k]) : m));
    },
    uri: undefined,
  },
};
vscode.window.createStatusBarItem = function (alignment, priority) { return createStatusBarItem(alignment, priority); };

function createFallbackEditor() {
  const doc = new TextDocument(Uri.file(path.join(workspacePath || HOST_STATE_DIR, 'untitled.txt')), '');
  return new TextEditor(doc);
}

function findLoaded(id) {
  if (!id) return undefined;
  const key = String(id).toLowerCase();
  if (loadedExtensions.has(key)) return loadedExtensions.get(key);
  for (const ext of loadedExtensions.values()) if (ext.id.toLowerCase() === key) return ext;
  return undefined;
}

function safeSerialize(value) {
  if (value === undefined) return null;
  try { return JSON.parse(JSON.stringify(value)); } catch (_) { return String(value); }
}

function activateExtension(id) {
  const ext = findLoaded(id);
  if (!ext) return Promise.reject(new Error('extension not installed or not enabled: ' + id));
  if (ext.activating) return ext.activating;
  if (ext.active) return Promise.resolve(ext.exports);
  ext.activating = (async () => {
    try {
      const pkg = loadJson(path.join(ext.dir, 'package.json'), null);
      if (!pkg) throw new Error('missing package.json in ' + ext.dir);
      ext.pkg = pkg;
      const mainRel = pkg.main || pkg.browser;
      if (!mainRel) { ext.active = true; return undefined; }
      let entry = path.resolve(ext.dir, mainRel);
      if (!fs.existsSync(entry)) {
        const candidates = [entry + '.js', entry + '.cjs', entry + '.mjs', path.join(entry, 'index.js'), entry.replace(/\.js$/, '.ts'), entry + '.ts'];
        for (const c of candidates) { if (fs.existsSync(c)) { entry = c; break; } }
      }
      if (!fs.existsSync(entry)) throw new Error('extension entry not found: ' + mainRel);
      if (/\.(ts|mts|cts)$/.test(entry) && !process.features?.typescript && !process.versions?.bun) {
        throw new Error('TypeScript entry requires Bun (or Node with type stripping): ' + mainRel);
      }
      const context = makeContext(ext, pkg);
      ext.context = context;
      const mod = require(entry);
      ext._mod = mod;
      const activate = typeof mod === 'function' ? mod : (mod && mod.activate);
      if (typeof activate === 'function') {
        ext.exports = await activate(context);
      }
      ext.active = true;
      ext.activationError = undefined;
      extensionEmitters.onDidChange.fire(makeExtensionHandle(ext));
      logLine('info', 'activated ' + ext.id);
      return ext.exports;
    } catch (e) {
      ext.active = false;
      ext.activationError = String(e && e.stack || e);
      logLine('error', 'activate ' + ext.id + ' failed: ' + ext.activationError);
      throw e;
    } finally {
      ext.activating = null;
    }
  })();
  return ext.activating;
}

async function deactivateExtension(id) {
  const ext = findLoaded(id);
  if (!ext) return false;
  if (!ext.active && !ext.activating) return true;
  try {
    if (ext._mod && typeof ext._mod.deactivate === 'function') await ext._mod.deactivate();
    if (ext.context && Array.isArray(ext.context.subscriptions)) {
      for (const d of ext.context.subscriptions) { try { if (d && typeof d.dispose === 'function') d.dispose(); } catch (_) {} }
      ext.context.subscriptions.length = 0;
    }
  } catch (e) {
    logLine('warn', 'deactivate ' + ext.id + ' failed: ' + (e && e.message || e));
  }
  ext.active = false;
  ext.exports = undefined;
  ext._mod = undefined;
  extensionEmitters.onDidChange.fire(makeExtensionHandle(ext));
  return true;
}

function candidateMatchesCommand(ext, command, includeStartup) {
  let pkg = ext.pkg;
  if (!pkg) pkg = loadJson(path.join(ext.dir, 'package.json'), {});
  const commands = (pkg.contributes && Array.isArray(pkg.contributes.commands)) ? pkg.contributes.commands : [];
  if (commands.some((c) => c && c.command === command)) return true;
  const events = Array.isArray(pkg.activationEvents) ? pkg.activationEvents : [];
  if (events.includes('onCommand:' + command)) return true;
  if (includeStartup && (events.includes('*') || events.includes('onStartupFinished'))) return true;
  return false;
}

async function executeCommandInternal(command, args) {
  let handler = commandHandlers.get(command);
  if (!handler) {
    for (const pass of [false, true]) {
      for (const ext of loadedExtensions.values()) {
        if (ext.active || ext.activating) continue;
        if (!candidateMatchesCommand(ext, command, pass)) continue;
        try { await activateExtension(ext.id); } catch (_) { /* logged in activate */ }
        handler = commandHandlers.get(command);
        if (handler) break;
      }
      if (handler) break;
    }
  }
  if (!handler) throw new Error('command not found: ' + command + ' (no enabled extension registered it)');
  const result = await handler.callback.apply(handler.thisArg, args || []);
  return safeSerialize(result);
}

// ---------------------------------------------------------------------------
// Extension loading + protocol loop
// ---------------------------------------------------------------------------
function loadConfiguredExtensions() {
  const cfgPath = process.env.TEA_EXT_CONFIG;
  if (!cfgPath) return;
  let cfg;
  try { cfg = JSON.parse(fs.readFileSync(cfgPath, 'utf8')); } catch (e) { logLine('error', 'cannot read extension config: ' + e.message); return; }
  for (const entry of (cfg.extensions || [])) {
    if (!entry || !entry.id || !entry.path) continue;
    const id = String(entry.id);
    loadedExtensions.set(id.toLowerCase(), { id: id, dir: String(entry.path), active: false, activating: null, exports: undefined, pkg: undefined, context: undefined, _mod: undefined });
  }
}

// Make require('vscode') resolve to the shim facade.
const originalLoad = Module._load;
Module._load = function (request, parent, isMain) {
  if (request === 'vscode') return vscode;
  return originalLoad.apply(this, arguments);
};

async function dispatch(method, params) {
  switch (method) {
    case 'ping':
      return { pong: true, runtime: process.versions.bun ? ('bun ' + process.versions.bun) : ('node ' + process.versions.node), extensions: loadedExtensions.size };
    case 'activate': {
      const id = params.id;
      await activateExtension(id);
      const ext = findLoaded(id);
      return { id: ext ? ext.id : id, active: true, exports: safeSerialize(ext ? ext.exports : undefined) };
    }
    case 'deactivate':
      return { id: params.id, deactivated: await deactivateExtension(params.id) };
    case 'executeCommand':
      return await executeCommandInternal(params.command, params.args || []);
    case 'listCommands':
      return { commands: Array.from(commandHandlers.keys()).sort() };
    case 'listExtensions':
      return { extensions: Array.from(loadedExtensions.values()).map((e) => ({ id: e.id, active: !!e.active })) };
    case 'getExtensionState':
      return { id: params.id, active: !!(findLoaded(params.id) && findLoaded(params.id).active) };
    case 'shutdown': {
      for (const ext of loadedExtensions.values()) { if (ext.active) { try { await deactivateExtension(ext.id); } catch (_) {} } }
      setTimeout(() => process.exit(0), 20);
      return { ok: true };
    }
    default:
      throw new Error('unknown method: ' + method);
  }
}

function handleMessage(msg) {
  if (!msg || typeof msg !== 'object') return;
  const id = msg.id;
  const reply = (payload) => { if (id !== undefined) send(payload); };
  Promise.resolve()
    .then(() => dispatch(msg.method, msg.params || {}))
    .then((result) => reply({ id: id, result: result === undefined ? null : result }),
      (err) => reply({ id: id, error: { message: err && err.message ? err.message : String(err) } }));
}

let stdinBuffer = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  stdinBuffer += chunk;
  let idx;
  while ((idx = stdinBuffer.indexOf('\n')) >= 0) {
    const line = stdinBuffer.slice(0, idx).trim();
    stdinBuffer = stdinBuffer.slice(idx + 1);
    if (!line) continue;
    let msg;
    try { msg = JSON.parse(line); } catch (e) { logLine('warn', 'bad request line: ' + e.message); continue; }
    handleMessage(msg);
  }
});
process.stdin.on('end', () => { process.exit(0); });
process.on('uncaughtException', (e) => { logLine('error', 'uncaughtException: ' + (e && e.stack || e)); });
process.on('unhandledRejection', (e) => { logLine('error', 'unhandledRejection: ' + (e && e.stack || e)); });

loadConfiguredExtensions();
logLine('info', 'tea extension host ready (' + (process.versions.bun ? 'bun ' + process.versions.bun : 'node ' + process.versions.node) + ')');
"##;
