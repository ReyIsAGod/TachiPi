'use strict';
/* Node's test runner picks up every .js file under test/ — keep the fixture
 * plugin copy in a temp dir (already done) and name this file explicitly
 * when running: node --test ln-host/test/ln-host.test.js */
const { test, before, after } = require('node:test');
const assert = require('node:assert');
const { spawn } = require('node:child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const PORT = 45699;
const TOKEN = 'test-token-123';
let proc;
let base;
const pluginsDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ln-host-test-'));

function copyFixture() {
  const src = path.join(__dirname, 'fixture', 'testplugin');
  const dst = path.join(pluginsDir, 'testplugin');
  fs.mkdirSync(dst, { recursive: true });
  fs.copyFileSync(path.join(src, 'index.js'), path.join(dst, 'index.js'));
}

async function waitHealth() {
  for (let i = 0; i < 100; i++) {
    try {
      const r = await fetch(`${base}/health`);
      if (r.ok) return;
    } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error('ln-host did not come up');
}

async function invoke(method, args) {
  const r = await fetch(`${base}/invoke`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${TOKEN}` },
    body: JSON.stringify({ pluginId: 'testplugin', method, args }),
  });
  return r.json();
}

before(async () => {
  copyFixture();
  base = `http://127.0.0.1:${PORT}`;
  proc = spawn(process.execPath, [path.join(__dirname, '..', 'server.js')], {
    env: {
      ...process.env,
      LN_HOST_PORT: String(PORT),
      LN_HOST_TOKEN: TOKEN,
      LN_PLUGINS_DIR: pluginsDir,
      NODE_PATH: path.join(__dirname, '..', 'node_modules'),
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let out = '';
  proc.stdout.on('data', (d) => { out += d; });
  proc.stderr.on('data', (d) => { out += d; });
  try {
    await waitHealth();
  } catch (e) {
    console.error('ln-host output:\n' + out);
    throw e;
  }
});

after(() => {
  if (proc) proc.kill();
  try { fs.rmSync(pluginsDir, { recursive: true, force: true }); } catch {}
});

test('health + unauthenticated blocked', async () => {
  const h = await (await fetch(`${base}/health`)).json();
  assert.equal(h.ok, true);
  const no = await fetch(`${base}/plugins`);
  assert.equal(no.status, 401);
});

test('popular / parseNovel / parseChapter through the shim', async () => {
  const pop = await invoke('popularNovels', [1, {}]);
  assert.equal(pop.ok[0].name, 'Fixture Novel');
  const novel = await invoke('parseNovel', ['/novel/fixture']);
  assert.equal(novel.ok.chapters.length, 2);
  assert.equal(novel.ok.chapters[1].chapterNumber, 2);
  const ch = await invoke('parseChapter', ['/novel/fixture/ch1']);
  assert.match(ch.ok, /Hello/);
});

test('fs is blocked by the allowlist', async () => {
  const r = await invoke('tryFs', []);
  assert.ok(r.error, 'expected an error');
  assert.match(r.error.message, /not available to plugins/);
});

test('storage persists per plugin', async () => {
  await invoke('searchNovels', ['fixture term']);
  await new Promise((r) => setTimeout(r, 600));
  const file = path.join(pluginsDir, 'testplugin', 'storage.json');
  const data = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.equal(data.lastQuery, 'fixture term');
});
