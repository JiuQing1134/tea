import test from 'node:test';
import assert from 'node:assert/strict';
import {
  argsSummary,
  basename,
  escapeHtml,
  eventSummary,
  ext,
  isOfficePath,
  renderMarkdown,
  statusLabel,
  truncate,
} from '../dist/js/format.js';

test('escapeHtml neutralises markup', () => {
  assert.equal(escapeHtml('<img src=x onerror="alert(1)">'), '&lt;img src=x onerror=&quot;alert(1)&quot;&gt;');
  assert.equal(escapeHtml(null), '');
  assert.equal(escapeHtml("it's & done"), 'it&#39;s &amp; done');
});

test('renderMarkdown renders headings, lists, bold, inline code and fences', () => {
  const md = '# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n';
  const html = renderMarkdown(md);
  assert.match(html, /<h2>Title<\/h2>/);
  assert.match(html, /<strong>bold<\/strong>/);
  assert.match(html, /<code>code<\/code>/);
  assert.match(html, /<ul><li>one<\/li><li>two<\/li><\/ul>/);
  assert.match(html, /<pre class="md-code"><code class="lang-rust">fn main\(\) \{\}<\/code><\/pre>/);
});

test('renderMarkdown escapes raw HTML in every path', () => {
  const md = '<script>alert(1)</script>\n\n```\n<img src=x onerror=alert(2)>\n```\n\n`<b>`';
  const html = renderMarkdown(md);
  assert.ok(!html.includes('<script>'), html);
  assert.ok(!html.includes('<img'), html);
  assert.ok(!html.includes('<b>'), html);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.match(html, /&lt;img src=x onerror=alert\(2\)&gt;/);
});

test('renderMarkdown tolerates an unterminated fence while streaming', () => {
  const html = renderMarkdown('Here is code:\n```js\nconst x = 1;');
  assert.match(html, /<pre class="md-code"><code class="lang-js">const x = 1;<\/code><\/pre>/);
});

test('path and arg helpers', () => {
  assert.equal(basename('src/lib.rs'), 'lib.rs');
  assert.equal(basename('C:\\work\\a\\b.txt'), 'b.txt');
  assert.equal(ext('docs/demo.DOCX'), 'docx');
  assert.equal(isOfficePath('decks/roadmap.pptx'), true);
  assert.equal(isOfficePath('src/main.rs'), false);
  assert.equal(truncate('abcdefghij', 6), 'abcde…');
  assert.equal(argsSummary('shell', { command: 'cargo test' }), 'cargo test');
  assert.equal(argsSummary('read', { path: 'README.md' }), 'README.md');
  assert.equal(statusLabel('denied'), 'Denied');
});

test('eventSummary covers lifecycle events', () => {
  assert.equal(eventSummary({ type: 'turn/started', data: { input: 'hi' } }), 'input: hi');
  assert.match(eventSummary({ type: 'tool/result', data: { status: 'ok', exit_code: 0, preview: 'all good' } }), /^ok exit=0 all good/);
  assert.match(eventSummary({ type: 'turn/ended', data: { outcome: 'finished', verified: 'passed', text: 'done' } }), /finished verified=passed done/);
  assert.match(eventSummary({ type: 'approval/decided', data: { decision: 'allow_once', tool: 'shell', resource: 'cargo test' } }), /allow_once shell cargo test/);
  assert.match(eventSummary({ type: 'diagnostics/published', data: { errors: 2, warnings: 1 } }), /^2 error\(s\), 1 warning\(s\)/);
  assert.match(eventSummary({ type: 'diagnostics/unavailable', data: { reason: 'failed to start rust-analyzer' } }), /failed to start rust-analyzer/);
  assert.match(eventSummary({ type: 'diagnostics/required', data: { errors: 1, attempt: 1 } }), /1 error\(s\) remain — intercept #1/);
});
