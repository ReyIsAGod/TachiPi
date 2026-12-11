/* Headless smoke test for the TachiPi UI (preview mode, file://).
   Uses system Edge via CDP - no puppeteer/playwright needed.
   Run: node tools/smoke-ui.cjs [edgeExe]   Exits non-zero on failure. */
if (typeof WebSocket === "undefined") { try { global.WebSocket = require("ws"); } catch {} }
const { spawn } = require("child_process");
const fs = require("fs");
const path = require("path");
const http = require("http");
const EDGE = process.argv[2] || "C:\\Program Files (x86)\\Microsoft\\EdgeCore\\159.0.4402.55\\msedge.exe";
const PORT = 9337;
const ROOT = path.resolve(__dirname, "..", "ui");
const URL = "file:///" + ROOT.split(path.sep).join("/") + "/index.html";
let failures = 0;
const check = (name, ok, extra) => {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${extra ? " - " + extra : ""}`);
  if (!ok) failures++;
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function getJson(p) {
  return new Promise((res, rej) => {
    http.get(`http://127.0.0.1:${PORT}${p}`, (r) => {
      let d = ""; r.on("data", (c) => (d += c)); r.on("end", () => res(JSON.parse(d)));
    }).on("error", rej);
  });
}
async function connect(wsUrl) {
  const sock = new WebSocket(wsUrl);
  await new Promise((res, rej) => { sock.onopen = res; sock.onerror = rej; });
  let id = 0; const pending = new Map();
  sock.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); }
  };
  const send = (method, params = {}) => new Promise((res) => {
    const mid = ++id; pending.set(mid, res);
    sock.send(JSON.stringify({ id: mid, method, params }));
  });
  return { send, sock };
}
async function evaluate(cdp, expr) {
  const r = await cdp.send("Runtime.evaluate", { expression: expr, returnByValue: true, awaitPromise: true });
  if (r.result && r.result.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails).slice(0, 500));
  return r.result && r.result.result ? r.result.result.value : undefined;
}
let proc = null;
(async () => {
  proc = spawn(EDGE, [
    "--headless=new", "--disable-gpu", "--no-sandbox", `--remote-debugging-port=${PORT}`,
    "--user-data-dir=" + path.join(__dirname, ".edge-smoke-profile"), URL,
  ], { stdio: "ignore" });
  let targets = null;
  for (let i = 0; i < 40; i++) {
    try { targets = await getJson("/json/list"); if (targets && targets.length) break; } catch {}
    await sleep(300);
  }
  if (!targets) throw new Error("devtools endpoint did not come up");
  const page = targets.find((t) => t.type === "page") || targets[0];
  const cdp = await connect(page.webSocketDebuggerUrl);
  await cdp.send("Runtime.enable");
  await sleep(2500);
  const boot = await evaluate(cdp, `(() => ({
    libActive: document.querySelector('#view-library.active') !== null,
    navItems: document.querySelectorAll('#nav .nav-item').length,
    hasTitlebar: !!document.querySelector('#titlebar'),
  }))()`);
  check("boot: library active + nav rendered", boot.libActive && boot.navItems >= 6 && boot.hasTitlebar, JSON.stringify(boot));
  await evaluate(cdp, `document.querySelector('[data-tab="settings"]')?.click()`);
  await sleep(1200);
  const set1 = await evaluate(cdp, `(() => {
    const nav = document.querySelector('#settings-nav');
    const items = [...document.querySelectorAll('.settings-nav-item')].map(b => b.textContent.trim());
    return {
      settingsActive: document.querySelector('#view-settings.active') !== null,
      navPresent: !!nav,
      searchPresent: !!document.querySelector('#set-search'),
      navCount: items.length,
      layout: !!document.querySelector('.settings-layout'),
      sections: document.querySelectorAll('.set-section[data-set-section]').length,
    };
  })()`);
  check("settings: context menu + search + sections", set1.settingsActive && set1.navPresent && set1.searchPresent && set1.layout && set1.navCount >= 11 && set1.sections >= 12, JSON.stringify(set1));
  const scrollRes = await evaluate(cdp, `(async () => {
    const btn = document.querySelector('[data-set-nav="keybinds"]');
    if (!btn) return { ok: false, why: 'no keybinds nav item' };
    btn.click();
    await new Promise(r => setTimeout(r, 900));
    const el = document.querySelector('#set-sec-keybinds');
    const view = document.querySelector('#view-settings');
    const er = el.getBoundingClientRect(), vr = view.getBoundingClientRect();
    return { ok: er.top >= vr.top - 60 && er.top < vr.bottom, top: Math.round(er.top - vr.top) };
  })()`);
  check("settings: nav click scrolls to section", scrollRes.ok === true, JSON.stringify(scrollRes));
  const searchRes = await evaluate(cdp, `(async () => {
    const inp = document.querySelector('#set-search');
    inp.value = 'cover cache';
    inp.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise(r => setTimeout(r, 700));
    const visible = [...document.querySelectorAll('.set-section[data-set-section]')]
      .filter(el => !el.classList.contains('set-hidden')).map(el => el.dataset.setSection);
    const navVisible = [...document.querySelectorAll('.settings-nav-item')]
      .filter(b => b.style.display !== 'none').map(b => b.dataset.setNav);
    return { visible, navVisible };
  })()`);
  check("settings: search filters to Advanced (cover cache lives there)", searchRes.visible.includes('advanced') && !searchRes.visible.includes('keybinds') && searchRes.navVisible.includes('advanced'), JSON.stringify(searchRes));
  await evaluate(cdp, `(() => { const i = document.querySelector('#set-search'); if (i) { i.value=''; i.dispatchEvent(new Event('input',{bubbles:true})); } })()`);
  await sleep(600);
  const cleared = await evaluate(cdp, `document.querySelectorAll('.set-section.set-hidden').length`);
  check("settings: clearing search restores all sections", cleared === 0, "hidden=" + cleared);
  const custom1 = await evaluate(cdp, `(async () => {
    document.querySelector('[data-set-nav="appearance"]')?.click();
    await new Promise(r => setTimeout(r, 500));
    const segBtns = [...document.querySelectorAll('#set-theme button')].map(b => b.textContent.trim());
    document.querySelector('#set-theme button[data-theme="custom"]')?.click();
    await new Promise(r => setTimeout(r, 700));
    const panel = document.querySelector('#custom-scheme');
    return {
      segBtns,
      panelVisible: !!panel && panel.style.display !== 'none',
      wheels: document.querySelectorAll('.color-swatch-btn').length,
      hexes: document.querySelectorAll('.color-hex').length,
      rgbInputs: document.querySelectorAll('[data-color-r], [data-color-g], [data-color-b]').length,
      hslInputs: document.querySelectorAll('[data-color-h], [data-color-s], [data-color-l]').length,
      iconToggle: !!document.querySelector('#set-icon-variant'),
      theme: document.documentElement.dataset.theme,
      goldFlat: getComputedStyle(document.documentElement).getPropertyValue('--gold').trim().startsWith('#'),
      goodVar: getComputedStyle(document.documentElement).getPropertyValue('--good').trim(),
    };
  })()`);
  check("custom scheme: New after defaults + pickers + icon toggle + flat gold", custom1.segBtns.join('|') === 'Default|New (custom)'
    && custom1.panelVisible && custom1.wheels === 3 && custom1.hexes === 3 && custom1.rgbInputs === 9 && custom1.hslInputs === 9
    && custom1.iconToggle && custom1.theme === 'dark' && custom1.goldFlat, JSON.stringify(custom1));
  check("custom scheme: status colours unchanged", custom1.goodVar.trim() === '#4ade80', "good=" + custom1.goodVar);
  const custom2 = await evaluate(cdp, `(async () => {
    const hex = document.querySelector('[data-color-hex="tertiary"]');
    hex.value = '#3366cc'; hex.dispatchEvent(new Event('change', { bubbles: true }));
    await new Promise(r => setTimeout(r, 600));
    const sw = document.querySelector('[data-color-swatch="tertiary"]');
    const popBtn = document.querySelector('[data-color-swatch="tertiary"]');
    if (popBtn) popBtn.click();
    await new Promise(r => setTimeout(r, 300));
    const pop = document.querySelector('#color-pop');
    const popNative = document.querySelectorAll('input[type="color"]').length;
    const popW = pop ? pop.getBoundingClientRect().width : 0;
    const popHex = pop ? pop.querySelector('[data-cp-hex]')?.textContent : '';
    const before = document.documentElement.style.getPropertyValue('--gold');
    if (pop) {
      pop.querySelector('[data-cp-done]')?.click();
      await new Promise(r => setTimeout(r, 200));
    }
    return { gold: document.documentElement.style.getPropertyValue('--gold'), swBg: sw && sw.style.background, popW, popHex, popNative, before };
  })()`);
  check("custom scheme: tertiary hex change applies + syncs swatch", custom2.gold.toLowerCase() === '#3366cc' && custom2.swBg.includes('51, 102, 204'), JSON.stringify(custom2));
  check("colour popover: compact in-app picker, no native colour dialog", custom2.popW > 0 && custom2.popW <= 280 && custom2.popNative === 0 && custom2.popHex.toLowerCase() === '#3366cc', JSON.stringify(custom2));
  const custom3 = await evaluate(cdp, `(async () => {
    document.querySelector('#set-icon-variant button[data-icon-variant="dark"]')?.click();
    await new Promise(r => setTimeout(r, 500));
    return { variant: document.documentElement.dataset.iconVariant };
  })()`);
  check("custom scheme: dark icons toggle", custom3.variant === 'dark', JSON.stringify(custom3));
  const back = await evaluate(cdp, `(async () => {
    document.querySelector('#set-theme button[data-theme="default"]')?.click();
    await new Promise(r => setTimeout(r, 500));
    return {
      theme: document.documentElement.dataset.theme,
      goldInline: document.documentElement.style.getPropertyValue('--gold'),
      variant: document.documentElement.dataset.iconVariant,
      goldComputed: getComputedStyle(document.documentElement).getPropertyValue('--gold').trim().slice(0, 30),
    };
  })()`);
  check("default dark: custom tokens cleared, gradient restored", back.theme === 'dark' && back.goldInline === '' && back.goldComputed.includes('gradient'), JSON.stringify(back));
  // New: sidebar theme toggle, "/hidden" shortcut, library field search.
  const extras = await evaluate(cdp, `(async () => {
    const toggle = document.querySelector('#theme-toggle');
    const toggleVisible = !!toggle;
    if (toggle) { toggle.click(); await new Promise(r => setTimeout(r, 400)); }
    const afterToggle = document.documentElement.dataset.theme;
    const hiddenNav = !!document.querySelector('[data-tab="hidden"], .nav-item[data-tab="hidden"]');
    const settingsNav = !!document.querySelector('#nav .nav-item[data-tab="settings"]');
    const settingsFoot = !!document.querySelector('.side-foot-btn[data-tab="settings"]');
    const q = document.querySelector('#lib-q');
    let hiddenOpened = false;
    if (q) {
      q.value = '/hidden';
      q.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise(r => setTimeout(r, 600));
      hiddenOpened = document.querySelector('#view-hidden.active') !== null;
    }
    const segBtns = [...document.querySelectorAll('#set-theme button')].map(b => b.textContent.trim()).join('|');
    const footBtnLabels = [...document.querySelectorAll('.side-foot-btn .nav-label')].length;
    const hasAdvanced = !!document.querySelector('[data-set-section="advanced"]');
    const hasCoversSec = !!document.querySelector('[data-set-section="covers"]');
    const hasShelvesSec = !!document.querySelector('[data-set-section="shelves"]');
    return { toggleVisible, afterToggle, hiddenNav, settingsNav, settingsFoot, hiddenOpened, segBtns, footBtnLabels, hasAdvanced, hasCoversSec, hasShelvesSec };
  })()`);
  check("sidebar: theme toggle in default + settings in footer (no hidden entry)", extras.toggleVisible && extras.settingsFoot && !extras.settingsNav && !extras.hiddenNav, JSON.stringify(extras));
  check("appearance: no System option (only Default | New (custom))", extras.segBtns === 'Default|New (custom)', JSON.stringify(extras));
  check("sidebar footer: icons only (no labels in either state)", extras.footBtnLabels === 0, JSON.stringify(extras));
  check("settings: Advanced section holds cover cache + shelves moved there", extras.hasAdvanced && !extras.hasCoversSec && !extras.hasShelvesSec, JSON.stringify(extras));
  check("hidden: /hidden in library search opens section", extras.hiddenOpened === true, JSON.stringify(extras));
  const round2 = await evaluate(cdp, `(async () => {
    const noSelects = document.querySelectorAll('select').length === 0;
    const swatches = document.querySelectorAll('.color-swatch-btn').length;
    const pillBelow = (() => {
      const foot = document.querySelector('#side-foot');
      if (!foot) return false;
      const actions = foot.querySelector('.side-foot-actions');
      const pill = foot.querySelector('#server-pill');
      if (!actions || !pill) return false;
      return actions.compareDocumentPosition(pill) & Node.DOCUMENT_POSITION_FOLLOWING ? true : pill.compareDocumentPosition(actions) & Node.DOCUMENT_POSITION_PRECEDING ? false : foot.lastElementChild === pill;
    })();
    const footOrder = [...document.querySelectorAll('#side-foot > *')].map(el => el.id || el.className).join('|');
    const libFieldBtn = !!document.querySelector('#lib-q-field.select-btn');
    const shelfBtn = !!document.querySelector('#lib-shelf.select-btn');
    return { noSelects, swatches, pillBelow, footOrder, libFieldBtn, shelfBtn };
  })()`);
  check("dropdowns: no native <select> left (all rounded pill buttons)", round2.noSelects && round2.libFieldBtn && round2.shelfBtn, JSON.stringify(round2));
  check("sidebar footer: server pill below theme/settings icons", round2.pillBelow === true, JSON.stringify(round2));
  check("custom scheme: design-system swatch buttons for the colour wheel", round2.swatches === 3, JSON.stringify(round2));

  const rtl = await evaluate(cdp, `(async () => {
    // Preview-mode stub: get_reader_pages returns undefined outside Tauri,
    // so intercept invoke to feed the reader a few (broken) page URLs.
    const origInvoke = invoke;
    const patched = async (cmd, args) => {
      if (cmd === "get_reader_pages") return ["p1.jpg", "p2.jpg", "p3.jpg"];
      if (cmd === "get_library") return [
        { id: 7, title: "Unread Series", unread: 3, categoryId: 0 },
        { id: 8, title: "Finished Series", unread: 0, categoryId: 0 },
      ];
      if (cmd === "get_categories") return [];
      return origInvoke(cmd, args);
    };
    if (typeof window.invoke === "undefined") { /* app.js declares invoke as a function in page scope */ }
    // app.js functions call the page-global invoke binding; reassign via eval:
    try { eval('invoke = patched'); } catch (e) { /* fall through */ }
    S.manga = { id: 1, title: "Smoke" };
    S.chapters = [42, 41, 40].map(id => ({ id, name: "Ch " + id, read: false, lastPage: 0 }));
    S.defaults = { mode: "paged", rtl: true, dual: false };
    S.reader = null;
    openReader(0);
    for (let w = 0; w < 30; w++) {
      await new Promise(r => setTimeout(r, 200));
      if (document.querySelector("#rd-zone-l") && document.querySelector("#rd-zone-r")) break;
    }
    const zL = document.querySelector("#rd-zone-l"), zR = document.querySelector("#rd-zone-r");
    if (!zL || !zR) return { ok: false, why: "no paged zones", mode: S.reader && S.reader.mode, rtl: S.reader && S.reader.rtl, readerHtml: (document.querySelector("#view-reader")||{}).innerHTML ? document.querySelector("#view-reader").innerHTML.slice(0,200) : "" };
    let lClicks = 0, rClicks = 0;
    // Delegate on the reader root: stepping re-renders (replaces) the zone
    // elements, so listeners on the zones themselves would be lost.
    const rootEl = document.querySelector("#view-reader");
    rootEl.addEventListener("click", (ev) => {
      if (ev.target.id === "rd-zone-l") lClicks++;
      if (ev.target.id === "rd-zone-r") rClicks++;
    });
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    return { ok: true, rtl: S.reader.rtl, lClicks, rClicks };
  })()`);
  check("RTL: ArrowLeft = next page (left zone), ArrowRight = back", rtl.ok && rtl.rtl === true && rtl.lClicks === 1 && rtl.rClicks === 1, JSON.stringify(rtl));
  const ltr = await evaluate(cdp, `(async () => {
    if (!S.reader) return { ok: false, why: 'reader gone' };
    S.reader.rtl = false;
    const zL = document.querySelector('#rd-zone-l'), zR = document.querySelector('#rd-zone-r');
    if (!zL || !zR) return { ok: false, why: 'zones missing after rtl toggle' };
    let lClicks = 0, rClicks = 0;
    const rootEl = document.querySelector('#view-reader');
    rootEl.addEventListener('click', (ev) => {
      if (ev.target.id === 'rd-zone-l') lClicks++;
      if (ev.target.id === 'rd-zone-r') rClicks++;
    });
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
    return { ok: true, lClicks, rClicks };
  })()`);
  check("LTR: ArrowRight = next (right zone), ArrowLeft = back", ltr.ok && ltr.rClicks === 1 && ltr.lClicks === 1, JSON.stringify(ltr));
  const kinds = await evaluate(cdp, `(async () => {
    // libFiltered() is the unit under test; renderLibrary() re-fetches and
    // would replace these fixtures with the real (empty) library.
    const orig = invoke;
    const patched = async (cmd, args) => {
      if (cmd === 'get_library') return [
        { id: 1, title: 'Manga One', unread: 1, categoryId: 0, kind: 'manga' },
        { id: 2, title: 'Novel One', unread: 2, categoryId: 0, kind: 'novel' },
        { id: 3, title: 'Anime One', unread: 0, categoryId: 0, kind: 'anime' },
      ];
      if (cmd === 'get_categories') return [];
      return orig(cmd, args);
    };
    eval('invoke = patched');
    S.categories = [];
    S.libQuery = ''; S.libCat = 0; S.onlyUnread = false; S.libKind = 'manga';
    await renderLibrary();
    eval('invoke = orig');
    const pills = [...document.querySelectorAll('[data-lib-kind]')].map(b => b.dataset.libKind + ':' + (b.classList.contains('on') ? 'on' : 'off'));
    const mangaCards = document.querySelectorAll('#lib-body .card').length;
    // Drive via the state setter + body re-render (click handlers re-render and
    // first re-fetch the real library, which would clobber the fixtures).
    S.libKind = 'novel'; renderLibraryBodyOnly();
    const novelCards = document.querySelectorAll('#lib-body .card').length;
    const novelOn = !!document.querySelector('[data-lib-kind="novel"]');
    S.libKind = 'anime'; renderLibraryBodyOnly();
    const animeCards = document.querySelectorAll('#lib-body .card').length;
    S.libKind = 'manga'; renderLibraryBodyOnly();
    return { pills, mangaCards, novelCards, novelOn, animeCards, kind: S.libKind };
  })()`);
  check("library: kind pills default to Manga and filter the shared grid", kinds.pills.join('|') === 'manga:on|novel:off|anime:off' && kinds.mangaCards === 1 && kinds.novelCards === 1 && kinds.animeCards === 1, JSON.stringify(kinds));
  const novel = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const patched = async (cmd, args) => {
      if (cmd === 'get_novel_chapter') return { html: '<p>Hello novel world</p>', downloaded: false };
      if (cmd === 'set_chapter_progress') return null;
      return orig(cmd, args);
    };
    eval('invoke = patched');
    S.manga = { id: 2, title: 'Novel One', kind: 'novel', source: 'lnreader:test' };
    S.chapters = [{ id: 21, name: 'Ch 1', read: false, lastPage: 0, bookmark: false }];
    S.defaults = { mode: 'paged', rtl: false, dual: false };
    S.novelDefaults = { fontSize: 19, lineHeight: 1.75, width: 720 };
    S.reader = null;
    openReader(0);
    for (let w = 0; w < 30; w++) {
      await new Promise(r => setTimeout(r, 200));
      if (document.querySelector('.novel-text')) break;
    }
    const art = document.querySelector('.novel-text');
    const ok = !!art && art.textContent.includes('Hello novel world');
    const hasModeSeg = !!document.querySelector('#rd-mode');
    eval('invoke = orig');
    return { ok, hasModeSeg: !!hasModeSeg, kind: S.reader && S.reader.kind };
  })()`);
  check("novel reader: text renders, no paged/webtoon seg", novel.ok && !novel.hasModeSeg && novel.kind === 'novel', JSON.stringify(novel));
  const cont = await evaluate(cdp, `(async () => {
    S.library = [
      { id: 7, title: 'Unread Series', unread: 3, categoryId: 0 },
      { id: 8, title: 'Finished Series', unread: 0, categoryId: 0 },
    ];
    S.categories = [];
    S.libQuery = ''; S.libCat = 0; S.onlyUnread = false; S.libKind = 'manga';
    await renderLibrary();
    const btns = document.querySelectorAll('.continue-btn');
    const finished = document.querySelector('.card[data-id="8"] .continue-btn');
    const btn = document.querySelector('.continue-btn[data-continue="7"]');
    return {
      count: btns.length,
      finishedHasBtn: !!finished,
      iconOk: btn ? !!btn.querySelector('svg') : false,
      round: btn ? getComputedStyle(btn).borderRadius : '',
    };
  })()`);
  check("library: open-book continue button only on unread covers", cont.count === 1 && !cont.finishedHasBtn && cont.iconOk, JSON.stringify(cont));
  const bm = await evaluate(cdp, `(() => {
    S.manga = { id: 1, title: "Smoke" };
    S.chapters = [{ id: 42, name: "Ch 42", read: false, lastPage: 0, bookmark: 1780000000, number: 42 }, { id: 41, name: "Ch 41", read: true, lastPage: 0, bookmark: 0, number: 41 }];
    S.bookmarkedOnly = false; S.chapterQuery = "";
    renderManga();
    const dup = document.querySelectorAll('.bm-mark').length;
    const toggle = document.querySelector('#m-bm-only');
    const isPill = !!toggle && toggle.classList.contains('pill-toggle') && toggle.tagName === 'BUTTON';
    if (toggle) toggle.click();
    const onlyMarked = document.querySelectorAll('.chapter-row.bookmarked').length;
    const onlyTotal = document.querySelectorAll('.chapter-row').length;
    return { dup, isPill, onlyMarked, onlyTotal, bmState: S.bookmarkedOnly };
  })()`);
  check("manga page: no duplicate bookmark glyph beside chapter title", bm.dup === 0, JSON.stringify(bm));
  check("manga page: Bookmarked only is a pill toggle (filters to bookmarked)", bm.isPill && bm.bmState === true && bm.onlyMarked === 1 && bm.onlyTotal === 1, JSON.stringify(bm));
  console.log(failures === 0 ? "\nSMOKE TEST ALL PASSED" : `\nSMOKE TEST ${failures} FAILURE(S)`);
  process.exitCode = failures === 0 ? 0 : 1;
})().catch((e) => {
  console.error("SMOKE TEST ERROR:", e.message);
  process.exitCode = 2;
}).finally(() => {
  try { if (proc) proc.kill(); } catch {}
  try { fs.rmSync(path.join(__dirname, ".edge-smoke-profile"), { recursive: true, force: true }); } catch {}
});
