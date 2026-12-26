// Bundle the React + TypeScript desktop UI with esbuild (single minified IIFE).
// Production build: NODE_ENV is inlined as "production" (strips React dev
// branches); React/jsx-runtime and the legacy pure-logic modules in dist/js are
// tree-shaken and bundled into dist/js/app-bundle.js.
import { build } from 'esbuild';
import { statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const outfile = join(root, 'dist', 'js', 'app-bundle.js');

const started = Date.now();
await build({
  entryPoints: [join(root, 'frontend-src', 'src', 'main.tsx')],
  bundle: true,
  format: 'iife',
  minify: true,
  target: 'es2020',
  jsx: 'automatic',
  define: { 'process.env.NODE_ENV': '"production"' },
  outfile,
  logLevel: 'warning',
  metafile: true,
});
const size = statSync(outfile).size;
console.log(`app-bundle.js  ${(size / 1024).toFixed(1)} KiB  (${(size / 1048576).toFixed(2)} MiB)  in ${Date.now() - started} ms`);
