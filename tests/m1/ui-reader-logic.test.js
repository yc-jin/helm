'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const esbuild = require('esbuild');

const ROOT = path.resolve(__dirname, '../..');

function loadTsModule(relPath, { define = {}, mocks = {}, globals = {} } = {}) {
  const fullPath = path.join(ROOT, relPath);
  const source = fs.readFileSync(fullPath, 'utf8');
  const { code } = esbuild.transformSync(source, {
    loader: 'ts',
    format: 'cjs',
    target: 'node22',
    define,
  });
  const mod = { exports: {} };
  const sandbox = {
    module: mod,
    exports: mod.exports,
    require: id => {
      if (Object.prototype.hasOwnProperty.call(mocks, id)) return mocks[id];
      throw new Error(`Unexpected runtime import in ${relPath}: ${id}`);
    },
    URL,
    URLSearchParams,
    Blob,
    Uint8Array,
    atob,
    Map,
    Set,
    WeakMap,
    ...globals,
  };
  vm.runInNewContext(code, sandbox, { filename: fullPath });
  return mod.exports;
}

test('ui/pages/sessions/turns memoizes heavy 4,000-item session projections via WeakMap', () => {
  const turnsMod = loadTsModule('ui/src/pages/sessions/turns.ts');
  const items = [];
  for (let t = 0; t < 75; t++) {
    items.push({ kind: 'user', text: `Turn ${t + 1} prompt`, at: `2026-12-20T10:${String(t % 60).padStart(2, '0')}:00Z` });
    for (let j = 0; j < 52; j++) {
      const idx = t * 52 + j;
      if (j % 10 === 0) {
        items.push({
          kind: 'tool',
          tool: {
            name: 'Edit',
            summary: `src/mod-${idx % 400}.ts`,
            error: idx < 60,
            change: { files: [{ path: `src/mod-${idx % 400}.ts`, added: 3, removed: 1 }] },
          },
        });
      } else if (j % 10 === 1) {
        items.push({
          kind: 'tool',
          tool: { name: 'Bash', summary: `npm test -- case-${idx}`, error: false },
        });
      } else {
        items.push({
          kind: 'tool',
          tool: { name: 'Read', summary: `docs/ref-${idx % 120}.md`, error: false },
        });
      }
    }
    if (t < 65) {
      items.push({ kind: 'image', image: { mime: 'image/png', size: 1024 } });
    }
    items.push({ kind: 'assistant', text: `Turn ${t + 1} done.` });
  }

  assert.ok(items.length > 4000);
  const turns = turnsMod.buildTurns(items);
  assert.equal(turns.length, 75);
  const turnOf = new Int32Array(items.length);
  for (const t of turns) {
    for (let i = t.from; i <= t.to; i++) turnOf[i] = t.index;
  }

  const segA = turnsMod.turnSegments(items, turns[0]);
  const segB = turnsMod.turnSegments(items, turns[0]);
  assert.strictEqual(segA, segB, 'turnSegments must return cached reference for same items+turn');

  const cmdsA = turnsMod.ranCommands(items);
  const cmdsB = turnsMod.ranCommands(items);
  assert.strictEqual(cmdsA, cmdsB, 'ranCommands must be WeakMap-memoized');
  assert.equal(cmdsA.length, 75 * 6);

  const filesA = turnsMod.changedFiles(items);
  const filesB = turnsMod.changedFiles(items);
  assert.strictEqual(filesA, filesB, 'changedFiles must be WeakMap-memoized');
  assert.equal(filesA.length, 200);

  const emptySet = new Set();
  const refsRawA = turnsMod.referencedFiles(items, turnOf, emptySet);
  const refsRawB = turnsMod.referencedFiles(items, turnOf, emptySet);
  assert.strictEqual(refsRawA, refsRawB, 'referencedFiles unfiltered result must be WeakMap-memoized');
  const changedSet = new Set(filesA.map(f => f.path.toLowerCase()));
  const refsFiltered = turnsMod.referencedFiles(items, turnOf, changedSet);
  assert.equal(refsFiltered.length, refsRawA.length);
  assert.ok(refsFiltered.length > 0);

  const imgsA = turnsMod.sessionImages(items, turnOf);
  const imgsB = turnsMod.sessionImages(items, turnOf);
  assert.strictEqual(imgsA, imgsB, 'sessionImages must be WeakMap-memoized');
  assert.equal(imgsA.length, 65);
});

test('ui/pages/sessions/reader-store isolates per-index notifications and enforces 64-image Blob LRU', () => {
  const created = [];
  const revoked = [];
  let seq = 0;
  const fakeUrl = {
    createObjectURL(blob) {
      const id = `blob:unit/${++seq}:${blob.size}`;
      created.push(id);
      return id;
    },
    revokeObjectURL(url) {
      revoked.push(url);
    },
  };
  const storeMod = loadTsModule('ui/src/pages/sessions/reader-store.ts', {
    mocks: { react: { useSyncExternalStore: () => undefined } },
    globals: { URL: fakeUrl },
  });

  const store = storeMod.createReaderDetailStore();
  let img0Hits = 0;
  let img5Hits = 0;
  let open2Hits = 0;
  let open9Hits = 0;
  store.subscribeImage(0, () => { img0Hits++; });
  store.subscribeImage(5, () => { img5Hits++; });
  store.subscribeOpened(2, () => { open2Hits++; });
  store.subscribeOpened(9, () => { open9Hits++; });

  const pngDataUrl = 'data:image/png;base64,iVBORw0KGgo=';
  store.setImageDataUrl(5, pngDataUrl);
  assert.equal(img5Hits, 1, 'target image subscriber must fire once');
  assert.equal(img0Hits, 0, 'unrelated image subscriber must not fire');
  assert.ok(store.getImage(5).startsWith('blob:unit/'), 'base64 data URL should convert to Blob URL');

  store.setOpened(2, true);
  assert.equal(open2Hits, 1);
  assert.equal(open9Hits, 0);
  assert.equal(store.isOpened(2), true);
  assert.equal(store.isOpened(9), false);

  // Pin image #5 (simulating active Lightbox preview) and fill beyond 64-image LRU cap (load 70 distinct indices).
  store.setPinnedImage(5);
  for (let i = 10; i < 80; i++) {
    store.setImageDataUrl(i, pngDataUrl);
  }
  assert.equal(store.hasImage(5), true, 'pinned Lightbox image #5 must not be evicted');
  assert.equal(store.hasImage(10), false, 'oldest unpinned image #10 must be evicted once LRU exceeds 64');
  assert.equal(store.hasImage(79), true, 'newest image #79 must remain cached');
  assert.equal(revoked.length, 7, 'all 7 evicted Blob URLs must be revoked');

  // Failed image state toggles cleanly.
  store.setImageFailed(99, true);
  assert.equal(store.isImageFailed(99), true);
  store.setImageDataUrl(99, pngDataUrl);
  assert.equal(store.isImageFailed(99), false);

  store.dispose();
  assert.equal(revoked.length, created.length, 'dispose must revoke all remaining Blob URLs');
});

test('ui/data/demo-mode never activates in Tauri reader builds or when __TAURI_INTERNALS__ exists', () => {
  const prodMod = loadTsModule('ui/src/data/demo-mode.ts', {
    define: { 'import.meta.env.VITE_QUOTADOCK_TAURI_READER': '"1"' },
    globals: { window: { location: { search: '?demo=1' } } },
  });
  assert.equal(prodMod.isInteractiveDemoMode(), false, 'packaged Tauri build must never enter demo mode');

  const tauriInternalsMod = loadTsModule('ui/src/data/demo-mode.ts', {
    define: { 'import.meta.env.VITE_QUOTADOCK_TAURI_READER': '""' },
    globals: { window: { location: { search: '' }, __TAURI_INTERNALS__: { invoke: () => {} } } },
  });
  assert.equal(
    tauriInternalsMod.isInteractiveDemoMode(),
    false,
    '__TAURI_INTERNALS__ (withGlobalTauri: false) must be recognized as non-demo'
  );

  const browserDemoMod = loadTsModule('ui/src/data/demo-mode.ts', {
    define: { 'import.meta.env.VITE_QUOTADOCK_TAURI_READER': '""' },
    globals: { window: { location: { search: '?demo=1' } } },
  });
  assert.equal(browserDemoMod.isInteractiveDemoMode(), true, 'plain browser preview with ?demo=1 still works');
});

test('desktop security hardening invariants: withGlobalTauri disabled and prod Vite strips demo bridges', () => {
  const conf = JSON.parse(fs.readFileSync(path.join(ROOT, 'src-tauri/tauri.conf.json'), 'utf8'));
  assert.equal(conf.app?.withGlobalTauri, false, 'tauri.conf.json must disable withGlobalTauri');

  const viteCfg = fs.readFileSync(path.join(ROOT, 'ui/vite.config.ts'), 'utf8');
  assert.match(viteCfg, /demo-project-bridge\.prod\.ts/, 'vite.config.ts must alias demo-project-bridge in Tauri prod');
  assert.match(viteCfg, /demo-agent-bridge\.prod\.ts/, 'vite.config.ts must alias demo-agent-bridge in Tauri prod');
  assert.match(viteCfg, /demo-pricing\.prod\.ts/, 'vite.config.ts must alias demo-pricing in Tauri prod');
  assert.match(viteCfg, /demo-sheet\.prod\.tsx/, 'vite.config.ts must alias demo-sheet in Tauri prod');

  // Ensure no bare `if (window.__TAURI__)` check exists without `__TAURI_INTERNALS__` fallback.
  const quotaHost = fs.readFileSync(path.join(ROOT, 'design/desktop-reference/quota-host.js'), 'utf8');
  assert.doesNotMatch(quotaHost, /if\s*\(\s*window\.__TAURI__\s*\)/, 'quota-host.js must check __TAURI_INTERNALS__ alongside __TAURI__');
});
