'use strict';
/* ln-host: hosts LNReader JS plugins behind a tiny loopback HTTP API.
 * Installed to <app data>/TachiPi/ln-host/host/ by the app together with a
 * pinned Node runtime; plugins live in <app data>/TachiPi/lnplugins/.
 * Env: LN_HOST_PORT (4568), LN_HOST_TOKEN, LN_PLUGINS_DIR, LN_USER_AGENT.
 * Plugins are UNTRUSTED code: they only get the @libs/* allowlist shim —
 * never fs/child_process/process or arbitrary require. */
const http = require('http');
const fs = require('fs');
const path = require('path');

const PORT = parseInt(process.env.LN_HOST_PORT || '4568', 10);
const TOKEN = process.env.LN_HOST_TOKEN || '';
const PLUGINS_DIR = process.env.LN_PLUGINS_DIR || path.join(__dirname, '..', 'lnplugins');
const UA = process.env.LN_USER_AGENT || 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36';
// WebView support (TachiyomiJ2K-style): the app can open a source site
// in a real browser window where the user logs in / passes Cloudflare;
// the cookies captured there are shared via this JSON file (host ->
// "a=b; c=d") and fetchViaWebview is bridged back into that window.
const WEBVIEW_BRIDGE_URL = (process.env.LN_WEBVIEW_BRIDGE_URL || '').replace(/\/+$/, '');
const WEBVIEW_COOKIES_FILE = process.env.LN_WEBVIEW_COOKIES || '';
const MAX_BODY = 32 * 1024 * 1024;

let cheerio, dayjs, htmlparser2, urlencode, protobufjs, nobleCiphers;
try {
  cheerio = require('cheerio');
  dayjs = require('dayjs');
  htmlparser2 = require('htmlparser2');
  urlencode = require('urlencode');
  protobufjs = require('protobufjs');
  // @noble/ciphers root entry throws under CJS in newer versions; use ./aes.
  nobleCiphers = require('@noble/ciphers/aes.js');
} catch (e) {
  console.error('ln-host: missing dependency:', e.message);
  process.exit(2);
}

// ---------- @libs shim (LNReader's pluginManager allowlist) ----------
function httpError(status, msg) {
  const e = new Error(msg || ('HTTP ' + status));
  e.code = 'HTTP_' + status;
  e.status = status;
  return e;
}
class PluginError extends Error {}
function isChallengeHtml(html) {
  return typeof html === 'string' && /just a moment|cloudflare|attention required|checking your browser/i.test(html.slice(0, 8192));
}
function assertNoChallenge(html) {
  if (isChallengeHtml(html)) {
    const e = new PluginError('Site blocked by a Cloudflare/captcha challenge — open the source with its WebView button (Browse → Sources), solve the check there, then retry.');
    e.code = 'WebViewUnavailable';
    throw e;
  }
}
function checkResponse(res) {
  if (!res || !res.ok) throw httpError(res ? res.status : 0);
  return res;
}
const NovelStatus = { UNKNOWN: 'Unknown', ONGOING: 'Ongoing', COMPLETED: 'Completed', LICENSED: 'Licensed', PUBLISHING_FINISHED: 'Publishing finished', CANCELLED: 'Cancelled', ON_HIATUS: 'On hiatus' };
const FilterTypes = { TextInput: 'TextInput', Picker: 'Picker', Switch: 'Switch', Checkbox: 'Checkbox', CheckboxGroup: 'CheckboxGroup', RadioGroup: 'RadioGroup', Dropdown: 'Dropdown', Part: 'Part', Label: 'Label' };
const defaultCover = '';

function makeStorage(pluginId) {
  const key = String(pluginId).replace(/[^A-Za-z0-9._-]/g, '_');
  const file = path.join(PLUGINS_DIR, key, 'storage.json');
  let data = {};
  try { data = JSON.parse(fs.readFileSync(file, 'utf8')) || {}; } catch {}
  let timer = null;
  const flush = () => {
    try {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      const tmp = file + '.part';
      fs.writeFileSync(tmp, JSON.stringify(data));
      fs.renameSync(tmp, file);
    } catch {}
  };
  const touch = () => { clearTimeout(timer); timer = setTimeout(flush, 300); };
  const storage = {
    get: (k) => (k in data ? data[k] : undefined),
    set: (k, v) => { data[k] = v; touch(); },
    delete: (k) => { delete data[k]; touch(); },
    clear: () => { data = {}; touch(); },
  };
  return { storage, localStorage: storage, sessionStorage: storage };
}

// Captured WebView cookies, re-read when the file changes (the app
// rewrites it whenever a WebView window captures fresh cookies).
let webviewCookies = {};
let webviewCookiesMtime = 0;
function loadWebviewCookies() {
  if (!WEBVIEW_COOKIES_FILE) return webviewCookies;
  try {
    const st = fs.statSync(WEBVIEW_COOKIES_FILE);
    if (st.mtimeMs !== webviewCookiesMtime) {
      webviewCookiesMtime = st.mtimeMs;
      webviewCookies = JSON.parse(fs.readFileSync(WEBVIEW_COOKIES_FILE, 'utf8')) || {};
    }
  } catch {}
  return webviewCookies;
}
function cookieHeaderFor(url) {
  let host = '';
  try { host = new URL(String(url)).hostname.toLowerCase(); } catch { return ''; }
  if (!host) return '';
  const jar = loadWebviewCookies();
  const hits = Object.keys(jar)
    .filter((h) => jar[h] && (h === host || host.endsWith('.' + h)))
    .sort((a, b) => b.length - a.length)
    .map((h) => jar[h]);
  return hits.join('; ');
}
async function fetchApi(url, init = {}) {
  const headers = Object.assign({ 'User-Agent': UA, 'Accept': '*/*', 'Accept-Language': '*' }, (init && init.headers) || {});
  const callerHasCookie = Object.keys(headers).some((k) => k.toLowerCase() === 'cookie');
  if (!callerHasCookie) {
    const cookie = cookieHeaderFor(url);
    if (cookie) headers['Cookie'] = cookie;
  }
  return await fetch(url, Object.assign({}, init, { headers }));
}
async function fetchText(url, init = {}) {
  try {
    const res = await fetchApi(url, init);
    if (!res.ok) return '';
    return await res.text();
  } catch { return ''; }
}
// Loads the URL in the app's real WebView window (the user can click
// through a Cloudflare checkbox there), waits for the real page, and
// returns its HTML — the LNReader Android behaviour. Extra headers
// can't be applied to a rendered page load, so they're ignored.
async function fetchViaWebview(url) {
  if (!WEBVIEW_BRIDGE_URL) {
    const e = new PluginError('This plugin needs a real browser (fetchViaWebview) for Cloudflare/captcha pages, but the app WebView bridge is unavailable. Try another plugin, or open the source with its WebView button (Browse → Sources).');
    e.code = 'WebViewUnavailable';
    throw e;
  }
  let resp;
  try {
    resp = await fetch(WEBVIEW_BRIDGE_URL + '/webview-fetch', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + TOKEN },
      body: JSON.stringify({ url: String(url) }),
      signal: AbortSignal.timeout(110000),
    });
  } catch (e2) {
    const err = new PluginError('The WebView fetch failed: ' + String((e2 && e2.message) || e2));
    err.code = 'WebViewUnavailable';
    throw err;
  }
  const body = await resp.json().catch(() => ({}));
  if (body.error) {
    const err = new PluginError(String(body.error.message || 'WebView fetch failed'));
    err.code = (body.error && body.error.code) || 'WebViewUnavailable';
    throw err;
  }
  if (typeof body.html !== 'string' || !body.html) {
    const err = new PluginError('The WebView returned no page content for this URL.');
    err.code = 'WebViewUnavailable';
    throw err;
  }
  return body.html;
}

function makeRequire(pluginId) {
  const st = makeStorage(pluginId);
  const libs = {
    'cheerio': cheerio,
    'dayjs': dayjs,
    'htmlparser2': htmlparser2,
    'urlencode': urlencode,
    '@libs/fetch': { fetchApi, fetchText, fetchProto: fetchText, fetchViaWebview },
    '@libs/storage': st,
    '@libs/novelStatus': { NovelStatus },
    '@libs/pluginError': {
      PluginError, checkResponse,
      createPluginError: (m) => { const e = new PluginError(m); e.code = 'PluginError'; return e; },
      httpError, isChallengeHtml, assertNoChallenge,
      isPluginError: (e) => e instanceof PluginError,
      // AllNovelFull imports { PluginError, sleep, defaultUseWebView } from
      // this module and awaits sleep(...) between paginated chapter fetches;
      // missing exports crashed popularNovels with "sleep is not a function".
      sleep: (ms) => new Promise((r) => setTimeout(r, Math.min(Number(ms) || 0, 60000))),
      // fetchViaWebview is bridged to the app's real WebView window, so
      // plugins that gate their WebView path on this flag take it.
      defaultUseWebView: true,
    },
    '@libs/filterInputs': { FilterTypes },
    '@libs/isAbsoluteUrl': { isUrlAbsolute: (u) => typeof u === 'string' && /^[a-z][a-z0-9+.-]*:/i.test(u) },
    '@libs/defaultCover': { defaultCover },
    '@libs/aes': { gcm: (nobleCiphers && nobleCiphers.gcm) || {} },
    '@libs/utils': { utf8ToBytes: (s) => new TextEncoder().encode(s), bytesToUtf8: (b) => new TextDecoder().decode(b) },
    'protobufjs': protobufjs,
  };
  return function pluginRequire(name) {
    if (Object.prototype.hasOwnProperty.call(libs, name)) return libs[name];
    const e = new Error("Module '" + name + "' is not available to plugins (allowlist only)");
    e.code = 'ModuleNotAllowed';
    throw e;
  };
}

// ---------- loader ----------
const plugins = new Map();
const novelCache = new Map();
const NOVEL_TTL = 5 * 60 * 1000;

function loadPlugins() {
  plugins.clear();
  const loaded = [];
  const failed = [];
  let ids = [];
  try { ids = fs.readdirSync(PLUGINS_DIR, { withFileTypes: true }).filter((d) => d.isDirectory()).map((d) => d.name); } catch {}
  for (const id of ids) {
    const file = path.join(PLUGINS_DIR, id, 'index.js');
    if (!fs.existsSync(file)) continue;
    try {
      const code = fs.readFileSync(file, 'utf8');
      const mod = { exports: {} };
      new Function('require', 'module', 'exports', code)(makeRequire(id), mod, mod.exports);
      const inst = mod.exports && mod.exports.default ? mod.exports.default : mod.exports;
      if (!inst || typeof inst !== 'object') throw new Error('bundle did not export a plugin instance');
      plugins.set(id, inst);
      loaded.push(id);
    } catch (e) {
      failed.push({ id, error: String((e && e.message) || e) });
    }
  }
  return { loaded, failed };
}

function withTimeout(promise, ms) {
  return Promise.race([
    promise,
    new Promise((_, rej) => setTimeout(() => { const e = new Error('plugin timed out after ' + Math.round(ms / 1000) + 's'); e.code = 'Timeout'; rej(e); }, ms)),
  ]);
}

async function invoke(pluginId, method, args) {
  const inst = plugins.get(pluginId);
  if (!inst) throw Object.assign(new Error("Plugin '" + pluginId + "' is not loaded"), { code: 'NoSuchPlugin' });
  const fn = inst[method];
  if (typeof fn !== 'function') throw Object.assign(new Error("Plugin '" + pluginId + "' has no method '" + method + "'"), { code: 'NoSuchMethod' });
  const list = Array.isArray(args) ? args : [];
  if (method === 'parseNovel') {
    const ck = pluginId + '\0' + String(list[0] || '');
    const hit = novelCache.get(ck);
    if (hit && Date.now() - hit.at < NOVEL_TTL) return hit.value;
    const result = await withTimeout(Promise.resolve(fn.apply(inst, list)), 120000);
    novelCache.set(ck, { at: Date.now(), value: result });
    if (novelCache.size > 200) novelCache.delete(novelCache.keys().next().value);
    return result === undefined ? null : result;
  }
  const result = await withTimeout(Promise.resolve(fn.apply(inst, list)), 90000);
  return result === undefined ? null : result;
}

// ---------- HTTP ----------
function sendJson(res, code, obj) {
  const body = JSON.stringify(obj);
  res.writeHead(code, { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body), 'Connection': 'close' });
  res.end(body);
}
function readBody(req) {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks = [];
    req.on('data', (c) => {
      size += c.length;
      if (size > MAX_BODY) { reject(new Error('request too large')); req.destroy(); return; }
      chunks.push(c);
    });
    req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    req.on('error', reject);
  });
}
function authorized(req) {
  if (!TOKEN) return true;
  return (req.headers['authorization'] || '') === 'Bearer ' + TOKEN;
}

const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://127.0.0.1');
    if (url.pathname === '/health') return sendJson(res, 200, { ok: true, version: '1', plugins: plugins.size });
    if (!authorized(req)) return sendJson(res, 401, { error: { code: 'Unauthorized', message: 'bad token' } });
    if (req.method === 'POST' && url.pathname === '/plugins/reload') {
      novelCache.clear();
      const r = loadPlugins();
      return sendJson(res, 200, { loaded: r.loaded, failed: r.failed });
    }
    if (req.method === 'POST' && url.pathname === '/invoke') {
      const body = JSON.parse(await readBody(req) || '{}');
      const result = await invoke(String(body.pluginId || ''), String(body.method || ''), body.args || []);
      return sendJson(res, 200, { ok: result });
    }
    return sendJson(res, 404, { error: { code: 'NotFound', message: 'unknown route' } });
  } catch (e) {
    return sendJson(res, 200, { error: { code: (e && e.code) || 'PluginError', message: String((e && e.message) || e) } });
  }
});

const initial = loadPlugins();
console.log('ln-host listening on 127.0.0.1:' + PORT + ' plugins=' + initial.loaded.length + ' failed=' + initial.failed.length);
server.listen(PORT, '127.0.0.1');
