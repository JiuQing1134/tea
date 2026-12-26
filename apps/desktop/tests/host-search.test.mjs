import test from 'node:test';
import assert from 'node:assert/strict';
import { createBrowserHost } from '../dist/js/host-browser.js';
import { createTauriHost } from '../dist/js/host-tauri.js';

test('browser host: search_files fuzzy ranks names and reports the index size', async () => {
  const h = createBrowserHost();
  const r = await h.search_files({ query: 'lib', limit: 10 });
  assert.ok(r.indexed >= 5, `indexed ${r.indexed}`);
  assert.ok(r.files.length >= 1);
  assert.equal(r.files[0].path, 'src/lib.rs');
  assert.ok(typeof r.files[0].score === 'number');
  assert.ok(r.files.every((f) => !f.path.startsWith('/') && !f.path.includes('\\')), 'paths are workspace-relative forward slashes');

  const all = await h.search_files({ query: '', limit: 100 });
  assert.equal(all.files.length, all.indexed);
  const limited = await h.search_files({ query: '', limit: 2 });
  assert.equal(limited.files.length, 2);

  const none = await h.search_files({ query: 'zzzz-nothing' });
  assert.deepEqual(none.files, []);
});

test('browser host: search_content groups matches with 1-based line/col, case and regex options', async () => {
  const h = createBrowserHost();
  const r = await h.search_content({ query: 'sample' });
  assert.equal(r.truncated, false);
  assert.ok(r.files_scanned >= 4);
  assert.ok(r.matches.length >= 2);
  const first = r.matches[0];
  assert.ok(typeof first.path === 'string' && first.line >= 1 && first.col >= 1);
  assert.ok(!first.path.includes('\\'));
  assert.ok(r.matches.some((m) => m.path === 'README.md'));
  assert.ok(r.matches.some((m) => m.path === 'src/lib.rs'));
  const readmeHit = r.matches.find((m) => m.path === 'README.md');
  assert.equal(readmeHit.line, 3);
  assert.equal(readmeHit.col, 8, '1-based column of "sample" in "A tiny sample project…"');

  const ci = await h.search_content({ query: 'tessera' });
  const cs = await h.search_content({ query: 'tessera', case_sensitive: true });
  assert.ok(ci.matches.length >= cs.matches.length, 'case-insensitive finds at least as many matches');

  const re = await h.search_content({ query: 'fn\\s+add', regex: true });
  assert.ok(re.matches.some((m) => m.path === 'src/lib.rs' && m.line === 3 && m.preview.includes('fn add')));

  const lit = await h.search_content({ query: 'fn\\s+add', regex: false });
  assert.equal(lit.matches.length, 0, 'regex syntax is literal when regex=false');

  await assert.rejects(() => h.search_content({ query: '(', regex: true }), /invalid regex/);
  const empty = await h.search_content({ query: '   ' });
  assert.deepEqual(empty.matches, []);
});

test('browser host: skills catalog search, install, remove and skills_list', async () => {
  const h = createBrowserHost();
  const all = await h.skills_search({ query: '' });
  const names = all.results.map((s) => s.name);
  assert.deepEqual(names, ['commit-message', 'code-review-checklist', 'docx-report', 'release-notes']);
  const byName = Object.fromEntries(all.results.map((s) => [s.name, s]));
  assert.equal(byName['commit-message'].installed, true);
  assert.equal(byName['commit-message'].source, 'installed');
  assert.equal(byName['commit-message'].content.startsWith('# commit-message'), true);
  assert.equal(byName['code-review-checklist'].installed, false);
  assert.equal(byName['code-review-checklist'].source, 'builtin');
  assert.equal(byName['release-notes'].installed, true);
  assert.equal(byName['release-notes'].source, 'project');

  const listed = await h.skills_list();
  assert.ok(listed.skills.some((s) => s.name === 'commit-message' && s.source === 'global'));
  assert.ok(listed.skills.some((s) => s.name === 'release-notes' && s.source === 'project'));
  assert.ok(!listed.skills.some((s) => s.name === 'docx-report'));

  const filtered = await h.skills_search({ query: 'word' });
  assert.deepEqual(filtered.results.map((s) => s.name), ['docx-report']);

  const inst = await h.skills_install({ name: 'docx-report' });
  assert.equal(inst.installed.name, 'docx-report');
  const after = await h.skills_search({ query: '' });
  assert.equal(after.results.find((s) => s.name === 'docx-report').installed, true);
  assert.ok((await h.skills_list()).skills.some((s) => s.name === 'docx-report'));

  const rem = await h.skills_remove({ name: 'docx-report' });
  assert.deepEqual(rem, { removed: true });
  assert.equal((await h.skills_search({ query: '' })).results.find((s) => s.name === 'docx-report').installed, false);
  await assert.rejects(() => h.skills_remove({ name: 'docx-report' }), /not installed/);
  await assert.rejects(() => h.skills_install({}), /needs a name/);

  // Project skills can also be removed in mock mode.
  await h.skills_remove({ name: 'release-notes' });
  assert.ok(!(await h.skills_list()).skills.some((s) => s.name === 'release-notes'));
});

test('browser host: plugins catalog search, install, enable toggle, remove and plugins_list', async () => {
  const h = createBrowserHost();
  const all = await h.plugins_search({ query: '' });
  assert.deepEqual(all.results.map((p) => p.name), ['office-kit', 'git-guard', 'mcp-bridge']);
  const office = all.results.find((p) => p.name === 'office-kit');
  assert.equal(office.installed, true);
  assert.equal(office.enabled, true);
  assert.equal(office.skills, 2);
  assert.equal(office.hooks, 1);
  assert.ok(office.content.includes('office-kit'));
  const bridge = all.results.find((p) => p.name === 'mcp-bridge');
  assert.equal(bridge.installed, false);
  assert.equal(bridge.mcp, 2);

  const listed = await h.plugins_list();
  assert.equal(listed.plugins.length, 1);
  assert.equal(listed.plugins[0].name, 'office-kit');
  assert.equal(listed.plugins[0].enabled, true);

  const inst = await h.plugins_install({ name: 'git-guard' });
  assert.equal(inst.installed.name, 'git-guard');
  assert.equal(inst.installed.enabled, true);

  const off = await h.plugins_set_enabled({ name: 'git-guard', enabled: false });
  assert.equal(off.plugin.enabled, false);
  assert.equal((await h.plugins_search({ query: '' })).results.find((p) => p.name === 'git-guard').enabled, false);

  const rem = await h.plugins_remove({ name: 'git-guard' });
  assert.deepEqual(rem, { removed: true });
  assert.equal((await h.plugins_search({ query: '' })).results.find((p) => p.name === 'git-guard').installed, false);
  await assert.rejects(() => h.plugins_set_enabled({ name: 'git-guard', enabled: true }), /not installed/);
  await assert.rejects(() => h.plugins_remove({ name: 'git-guard' }), /not installed/);
});

test('tauri host bridge invokes the exact search / skills / plugins command names', async () => {
  const calls = [];
  const tauri = {
    core: {
      invoke: (cmd, args) => {
        calls.push([cmd, args]);
        return Promise.resolve({ ok: true });
      },
    },
  };
  const h = createTauriHost(tauri);
  await h.search_files({ query: 'lib', limit: 20 });
  await h.search_content({ query: 'verify', case_sensitive: true, regex: false, max_results: 50 });
  await h.skills_list();
  await h.skills_search({ query: 'doc' });
  await h.skills_install({ name: 'docx-report' });
  await h.skills_remove({ name: 'docx-report' });
  await h.plugins_list();
  await h.plugins_search({ query: 'git' });
  await h.plugins_install({ name: 'git-guard' });
  await h.plugins_remove({ name: 'git-guard' });
  await h.plugins_set_enabled({ name: 'office-kit', enabled: false });
  assert.deepEqual(
    calls.map(([cmd]) => cmd),
    [
      'search_files',
      'search_content',
      'skills_list',
      'skills_search',
      'skills_install',
      'skills_remove',
      'plugins_list',
      'plugins_search',
      'plugins_install',
      'plugins_remove',
      'plugins_set_enabled',
    ],
  );
  assert.deepEqual(calls[0][1], { query: 'lib', limit: 20 });
  assert.deepEqual(calls[1][1], { query: 'verify', case_sensitive: true, regex: false, max_results: 50 });
  assert.deepEqual(calls[10][1], { name: 'office-kit', enabled: false });
  // undefined optional fields are never sent to invoke
  await h.search_files({ query: 'x', limit: undefined });
  assert.deepEqual(calls.at(-1)[1], { query: 'x' });
});
