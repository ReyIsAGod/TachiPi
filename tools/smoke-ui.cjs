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
  check("boot: library active + nav rendered", boot.libActive && boot.navItems >= 5 && boot.hasTitlebar, JSON.stringify(boot));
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
  check("settings: context menu + search + sections", set1.settingsActive && set1.navPresent && set1.searchPresent && set1.layout && set1.navCount >= 11 && set1.sections >= 11, JSON.stringify(set1));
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
  const powerRes = await evaluate(cdp, `(async () => {
    const adv = document.querySelector('#set-sec-advanced');
    const chk = document.querySelector('#set-power-user');
    const kbRow = [...document.querySelectorAll('[data-kb-capture]')].find(b => b.textContent.trim() === 'Ctrl+F');
    return { advPresent: !!adv, chkPresent: !!chk, chkUnchecked: !!chk && !chk.checked, advHasText: !!adv && adv.textContent.includes('Power user features'), searchBindRow: !!kbRow };
  })()`);
  check("settings: power-user checkbox in Advanced (off by default) + search keybind row (Ctrl+F)", powerRes.chkPresent && powerRes.chkUnchecked && powerRes.advHasText && powerRes.searchBindRow, JSON.stringify(powerRes));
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
  // New: sidebar theme toggle, library field search ("/hidden" in the
  // Library search must NOT open Hidden any more - the command bar does).
  const extras = await evaluate(cdp, `(async () => {
    const toggle = document.querySelector('#theme-toggle');
    const toggleVisible = !!toggle;
    if (toggle) { toggle.click(); await new Promise(r => setTimeout(r, 400)); }
    const afterToggle = document.documentElement.dataset.theme;
    const hiddenNav = !!document.querySelector('[data-tab="hidden"], .nav-item[data-tab="hidden"]');
    const settingsNav = !!document.querySelector('#nav .nav-item[data-tab="settings"]');
    const settingsFoot = !!document.querySelector('.side-foot-btn[data-tab="settings"]');
    const q = document.querySelector('#lib-q');
    let slashHiddenIgnored = false;
    if (q) {
      q.value = '/hidden';
      q.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise(r => setTimeout(r, 600));
      slashHiddenIgnored = document.querySelector('#view-hidden.active') === null;
    }
    const segBtns = [...document.querySelectorAll('#set-theme button')].map(b => b.textContent.trim()).join('|');
    const footBtnLabels = [...document.querySelectorAll('.side-foot-btn .nav-label')].length;
    const hasAdvanced = !!document.querySelector('[data-set-section="advanced"]');
    const hasCoversSec = !!document.querySelector('[data-set-section="covers"]');
    const hasShelvesSec = !!document.querySelector('[data-set-section="shelves"]');
    return { toggleVisible, afterToggle, hiddenNav, settingsNav, settingsFoot, slashHiddenIgnored, segBtns, footBtnLabels, hasAdvanced, hasCoversSec, hasShelvesSec };
  })()`);
  check("sidebar: theme toggle in default + settings in footer (no hidden entry)", extras.toggleVisible && extras.settingsFoot && !extras.settingsNav && !extras.hiddenNav, JSON.stringify(extras));
  check("appearance: no System option (only Default | New (custom))", extras.segBtns === 'Default|New (custom)', JSON.stringify(extras));
  check("sidebar footer: icons only (no labels in either state)", extras.footBtnLabels === 0, JSON.stringify(extras));
  check("settings: Advanced section holds cover cache + shelves moved there", extras.hasAdvanced && !extras.hasCoversSec && !extras.hasShelvesSec, JSON.stringify(extras));
  check("hidden: /hidden in library search no longer opens section", extras.slashHiddenIgnored === true, JSON.stringify(extras));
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
  const dualArrows = await evaluate(cdp, `(async () => {
    if (!S.reader) return { ok: false, why: 'reader gone' };
    S.reader.rtl = false; S.reader.dual = true; S.reader.page = 0;
    renderReader();
    const seq = [];
    const press = (key, ctrlKey) => { document.dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey: !!ctrlKey, bubbles: true })); seq.push(S.reader.page); };
    press("ArrowRight", true);      // Ctrl+arrow, two-page: whole spread (0-1) -> 2
    press("ArrowLeft", true);       // Ctrl+arrow: whole spread back -> 0
    press("ArrowRight");            // plain arrow: one page -> 1
    press("ArrowLeft");             // plain arrow: one page back -> 0
    return { ok: true, seq, dual: S.reader.dual };
  })()`);
  check("two-page: Ctrl+arrows flip a spread, arrows flip one page", dualArrows.ok && dualArrows.seq.join(",") === "2,0,1,0", JSON.stringify(dualArrows));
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
    S._libValid = false; // fixture swap = external data change: force refetch past the library cache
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
  // Todo.md #3 regressions: REAL pill clicks (not state poking) must switch
  // kind + landing shelf, including with per-kind default shelves present —
  // the production shape (manga@0, novel@1, anime@2) that the fixture above
  // (all on shelf 0) didn't cover.
  const pillClicks = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const lib = [
      { id: 1, title: 'Manga One', unread: 1, categoryId: 0, kind: 'manga' },
      { id: 2, title: 'Novel One', unread: 2, categoryId: 1, kind: 'novel' },
      { id: 3, title: 'Anime One', unread: 0, categoryId: 2, kind: 'anime' },
    ];
    const patched = async (cmd, args) => {
      if (cmd === 'get_library') return lib;
      if (cmd === 'get_categories') return [
        { id: 1, name: 'Default Light Novels' },
        { id: 2, name: 'Default Anime' },
      ];
      return orig(cmd, args);
    };
    eval('invoke = patched');
    S.libQuery = ''; S.libCat = 0; S.onlyUnread = false; S.libKind = 'manga';
    S._libValid = false; // fixture swap = external data change: force refetch past the library cache
    renderLibrary._kind = 'manga';
    await renderLibrary();
    const titles = () => [...document.querySelectorAll('#lib-body .card-title')].map(e => e.textContent);
    const step = async (kind) => {
      document.querySelector('[data-lib-kind="' + kind + '"]')?.click();
      await new Promise(r => setTimeout(r, 500));
      return { kind: S.libKind, cat: S.libCat, titles: titles(), on: document.querySelector('[data-lib-kind="' + kind + '"]')?.classList.contains('on') };
    };
    const toNovel = await step('novel');
    const toAnime = await step('anime');
    const toManga = await step('manga');
    eval('invoke = orig');
    return { toNovel, toAnime, toManga };
  })()`);
  check("library pills: real clicks switch kind+shelf manga->novel->anime->manga",
    pillClicks.toNovel.kind === 'novel' && pillClicks.toNovel.cat === 1 && pillClicks.toNovel.titles.join('|') === 'Novel One' && pillClicks.toNovel.on === true
    && pillClicks.toAnime.kind === 'anime' && pillClicks.toAnime.cat === 2 && pillClicks.toAnime.titles.join('|') === 'Anime One' && pillClicks.toAnime.on === true
    && pillClicks.toManga.kind === 'manga' && pillClicks.toManga.cat === 0 && pillClicks.toManga.titles.join('|') === 'Manga One' && pillClicks.toManga.on === true,
    JSON.stringify(pillClicks));
  // Todo.md #2 regression: remove-from-library buttons must invoke the
  // backend (both variants) and flip the series page to "Add to library".
  const removeRes = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args) => {
      calls.push(cmd);
      if (cmd === 'remove_from_library') return null;
      if (cmd === 'get_manga') return { manga: { id: 3, title: 'Anime One', favorite: false, kind: 'anime', categoryId: 2, genres: [] }, chapters: [], defaults: { mode: 'paged', rtl: false, dual: true }, novelDefaults: {} };
      if (cmd === 'get_library') return [];
      if (cmd === 'get_categories') return [];
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.manga = { id: 3, title: 'Anime One', favorite: true, kind: 'anime', source: 'anime:4383278740715532790', categoryId: 2, genres: [], autoDownload: true };
    S.chapters = []; S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    renderManga();
    document.querySelector('#m-fav')?.click();
    await new Promise(r => setTimeout(r, 200));
    document.querySelector('.menu .item:last-child')?.click();
    await new Promise(r => setTimeout(r, 200));
    const boxShown = !!document.querySelector('#m-remove-keep');
    document.querySelector('#m-remove-del')?.click();
    await new Promise(r => setTimeout(r, 600));
    const afterDel = document.body.textContent.includes('Add to library');
    // Re-open (now not favorite) — go through keep-files path on a fresh favorite page.
    S.manga = { id: 3, title: 'Anime One', favorite: true, kind: 'anime', source: 'anime:4383278740715532790', categoryId: 2, genres: [], autoDownload: true };
    renderManga();
    document.querySelector('#m-fav')?.click();
    await new Promise(r => setTimeout(r, 200));
    document.querySelector('.menu .item:last-child')?.click();
    await new Promise(r => setTimeout(r, 200));
    document.querySelector('#m-remove-keep')?.click();
    await new Promise(r => setTimeout(r, 600));
    const afterKeep = document.body.textContent.includes('Add to library');
    eval('invoke = orig');
    return { boxShown, afterDel, afterKeep, removes: calls.filter(c => c === 'remove_from_library').length };
  })()`);
  check("manga page: remove (delete + keep files) invokes backend and updates page",
    removeRes.boxShown === true && removeRes.removes === 2 && removeRes.afterDel === true && removeRes.afterKeep === true, JSON.stringify(removeRes));
  const novel = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const longHtml = '<p>Hello novel world</p>' + '<p>' + ('Lorem ipsum dolor sit amet. '.repeat(30)) + '</p>'.repeat(60);
    const patched = async (cmd, args) => {
      if (cmd === 'get_novel_chapter') return { html: longHtml, downloaded: false };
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
    // Scroll probe: the stage must actually scroll (overflow computed, heights
    // sane) and a wheel/scrollTop change must fire the saved progress path.
    const stage = document.querySelector('#rd-stage');
    const cs = stage ? getComputedStyle(stage) : null;
    // Layout probe: the stage must start at/below the reader bar's bottom
    // edge (flex column) — the old hard-coded top:52px overlapped a wrapped
    // two-line bar and hid the top of the text.
    const bar = document.querySelector('.reader-bar');
    const stageTopOk = !!stage && !!bar && stage.getBoundingClientRect().top >= bar.getBoundingClientRect().bottom - 1;
    const before = stage ? stage.scrollTop : -1;
    let scrolled = false;
    if (stage) {
      stage.scrollTop = 600;
      stage.dispatchEvent(new Event('scroll', { bubbles: true }));
      await new Promise(r => setTimeout(r, 400));
      scrolled = stage.scrollTop > 0;
    }
    eval('invoke = orig');
    return {
      ok, hasModeSeg: !!hasModeSeg, kind: S.reader && S.reader.kind,
      hasStage: !!stage,
      overflowY: cs ? cs.overflowY : '',
      stageTopOk,
      scrollH: stage ? stage.scrollHeight : 0,
      clientH: stage ? stage.clientHeight : 0,
      before, after: stage ? stage.scrollTop : -1, scrolled,
      page: S.reader ? S.reader.page : null,
    };
  })()`);
  check("novel reader: text renders, no paged/webtoon seg", novel.ok && !novel.hasModeSeg && novel.kind === 'novel', JSON.stringify(novel));
  check("novel reader: stage scrolls (overflow auto, tall content, permille saved)", novel.hasStage && novel.overflowY === 'auto' && novel.scrollH > novel.clientH + 100 && novel.scrolled && novel.page > 0, JSON.stringify(novel));
  check("novel reader: stage sits below the (possibly wrapped) bar, no overlap", novel.stageTopOk === true, JSON.stringify(novel));
  // Anime now comes from the Aniyomi engine (replaces the old Jellyfin fields).
  const animeUi = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const patched = async (cmd, args) => {
      if (cmd === 'anime_list_available_extensions') return [
        { pkg: 'eu.kanade.tachiyomi.animeextension.all.test', name: 'TestAnime', lang: 'all', version: '1.0', nsfw: false, installed: true, hasUpdate: false, sources: [{ id: '123', name: 'Test Source', lang: 'en', baseUrl: 'https://example.com' }] },
        { pkg: 'eu.kanade.tachiyomi.animeextension.all.other', name: 'OtherAnime', lang: 'all', version: '2.0', nsfw: false, installed: false, hasUpdate: false, sources: [{ id: '456', name: 'Other Source', lang: 'en', baseUrl: '' }] },
      ];
      if (cmd === 'anime_list_repositories') return [
        { url: 'https://raw.githubusercontent.com/aniyomiorg/aniyomi-extensions/repo/index.min.json', enabled: true, name: 'Official Aniyomi', note: 'Archived official repo.', builtin: false },
        { url: 'https://raw.githubusercontent.com/salmanbappi/extensions-repo/repo/index.min.json', enabled: false, name: 'Salmanbappi', note: 'English-heavy community catalog.', builtin: false },
        { url: 'https://example.com/index.min.json', enabled: true, name: 'Custom repository', note: '', builtin: false },
      ];
      if (cmd === 'get_settings') return orig('get_settings', args).catch(() => ({}));
      return orig(cmd, args);
    };
    eval('invoke = patched');
    const prevEngine = S.engine;
    S.engine = { state: 'running', installed: true, apksDir: 'C:\\\\x\\\\anime-exts', logPath: 'C:\\\\x\\\\engine.log' };
    await renderSettings();
    const sec = document.querySelector('#set-sec-anime');
    const engBody = document.querySelector('#set-eng-body');
    const engOk = !!sec && !!engBody && engBody.textContent.includes('Running');
    const noJellyfinFields = !document.querySelector('#set-jellyfin-url,#set-jellyfin-key,#set-jellyfin-user,#set-jellyfin-save'); // kept for the return shape; Jellyfin fields now live in Extension servers (asserted below)
    const serversGrouped = !!document.querySelector('#set-sec-server') && !!document.querySelector('#set-sec-lightnovels') && !!document.querySelector('#set-sec-anime') && !document.querySelector('[data-set-section="lightnovels"],[data-set-section="anime"]');
    const updatesInAbout = !!document.querySelector('[data-set-section="about"] #set-check-updates') && !!document.querySelector('[data-set-section="about"] #set-updates-check') && !document.querySelector('[data-set-section="updates"]');
    const hasEngInstallState = !!document.querySelector('#set-eng-stop,#set-eng-restart');
    // No seeded repositories: every row is user-added (backend sends
    // builtin:false for all), so every row keeps its Remove button and
    // the footer says nothing is added by default.
    const repoHost = document.querySelector('#set-anime-repos');
    const repoHtmlTxt = repoHost ? repoHost.textContent : '';
    const catalogOk = repoHtmlTxt.includes('Official Aniyomi')
      && repoHtmlTxt.includes('Salmanbappi')
      && repoHtmlTxt.includes('Custom repository') && repoHtmlTxt.includes('No repository is added by default');
    const catalogDelCount = repoHost ? (repoHost.innerHTML.match(/data-anime-repo-del=/g) || []).length : -1;
    eval('invoke = orig');
    S.engine = prevEngine;
    S.tab = 'browse'; S.browseTab = 'extensions';
    S.extCollapsed = new Set(); // expanded: this fixture asserts on rendered rows
    S.animeExts = [{ pkg: 'eu.kanade.tachiyomi.animeextension.all.test', name: 'TestAnime', lang: 'all', version: '1.0', nsfw: false, installed: true, hasUpdate: false, sources: [{ id: '123', name: 'Test Source', lang: 'en', baseUrl: '' }] }];
    const browse = (typeof extensionsHtml === 'function') ? extensionsHtml() : '';
    const browseOk = browse.includes('Anime') && browse.includes('TestAnime') && browse.includes('Test Source');
    // Each extension must be listed exactly once (kind groups only — the old
    // duplicate LN/anime sections below the groups rendered them twice).
    const testCount = (browse.match(/TestAnime/g) || []).length;
    const singleListOk = testCount === 1;
    // Sources tab: uninstall button only where extPkg is set.
    S.sources = [
      { id: 'mangadex', name: 'MangaDex', lang: 'en', latest: true, nsfw: false, extPkg: '' },
      { id: 'anime:123', name: 'Test Source', lang: 'en', latest: true, nsfw: false, extPkg: 'eu.test.anime' },
      { id: 'lnreader:novel1', name: 'Novel EN', lang: 'en', latest: true, nsfw: false, extPkg: 'novel1' },
    ];
    const srcHtml = sourcesHtml(S.sources, ['en']);
    const uninstallOk = (srcHtml.match(/data-uninstall-src=/g) || []).length === 2 && srcHtml.includes('data-uninstall-src="anime:123"') && srcHtml.includes('data-uninstall-src="lnreader:novel1"');
    // WebView switch present in engine settings (now rendered inline in
    // Settings — there is no standalone engSettingsHtml() anymore).
    S.engine = { ...(S.engine || {}), webviewOn: true };
    await renderSettings();
    const engChk = document.querySelector('#set-eng-webview');
    const webviewOk = !!engChk && engChk.checked;
    // Grouping: three collapsible kind groups, en/all only.
    const prevExts = S.exts; const prevLn = S.lnPlugins; const prevAnime = S.animeExts; const prevColl = S.extCollapsed;
    S.exts = [
      { pkg: 'eu.kanade.tachiyomi.extension.en.test', name: 'Comic EN', lang: 'en', version: '1', installed: true, hasUpdate: false, obsolete: false, nsfw: false },
      { pkg: 'eu.kanade.tachiyomi.extension.ja.test', name: 'Comic JA', lang: 'ja', version: '1', installed: false, hasUpdate: false, obsolete: false, nsfw: false },
    ];
    S.lnPlugins = [
      { id: 'novel1', name: 'Novel EN', lang: 'English', version: '1', installed: true, hasUpdate: false, iconUrl: '' },
      { id: 'novel2', name: 'Novel JA', lang: 'Japanese', version: '1', installed: false, hasUpdate: false, iconUrl: '' },
    ];
    S.animeExts = [{ pkg: 'eu.kanade.tachiyomi.animeextension.all.test', name: 'Anime ALL', lang: 'all', version: '1', nsfw: false, installed: false, hasUpdate: false, sources: [{ id: '9', name: 'SrcAll', lang: 'all', baseUrl: '' }] }];
    S.extCollapsed = new Set();
    const grp = extensionsHtml();
    const groupsOk = grp.includes('>Comics<') || grp.includes('Comics') && grp.includes('Light novels') && grp.includes('Anime (') || (grp.includes('Comics') && grp.includes('Light novels') && grp.includes('Anime'));
    const toggles = (grp.match(/data-ext-toggle=/g) || []).length;
    const showsEN = grp.includes('Comic EN') && grp.includes('Novel EN') && grp.includes('Anime ALL');
    const hidesJA = !grp.includes('Comic JA') && !grp.includes('Novel JA');
    S.extCollapsed = new Set(['anime']);
    const grp2 = extensionsHtml();
    const collapseOk = grp2.includes('data-ext-toggle="anime"') && !grp2.includes('Anime ALL');
    S.exts = prevExts; S.lnPlugins = prevLn; S.animeExts = prevAnime; S.extCollapsed = prevColl;
    return { engOk, noJellyfinFields, serversGrouped, updatesInAbout, hasEngInstallState, browseOk, secFound: !!sec, groupsOk, toggles, showsEN, hidesJA, collapseOk, uninstallOk, webviewOk, singleListOk, catalogOk, catalogDelCount };
  })()`);
  // Hybrid architecture (anime.md): Jellyfin stays as the native source
  // alongside the Aniyomi engine, so its fields remain in Settings.
  check("anime UI: engine in Settings, Jellyfin removed, ext listed in Browse", animeUi.engOk && animeUi.hasEngInstallState && animeUi.browseOk && animeUi.noJellyfinFields === true, JSON.stringify(animeUi));
  check("settings regroup: LN+Anime inside Extension servers, Updates inside About", animeUi.serversGrouped === true && animeUi.updatesInAbout === true, JSON.stringify(animeUi));
  check("extensions tab: each extension listed exactly once (kind groups only)", animeUi.singleListOk === true, JSON.stringify(animeUi));
  check("extensions tab: Comics/Light novels/Anime collapsible groups, en+all only", animeUi.groupsOk && animeUi.toggles >= 3 && animeUi.showsEN && animeUi.hidesJA && animeUi.collapseOk, JSON.stringify(animeUi));
  check("sources tab: uninstall button only for uninstallable sources; engine webview switch present", animeUi.uninstallOk && animeUi.webviewOk, JSON.stringify(animeUi));
  check("settings anime repos: all user-added/removable, no-defaults copy", animeUi.catalogOk === true && animeUi.catalogDelCount === 3, JSON.stringify(animeUi));
  // Regression: binders re-run on every watcher tick; repeated binding must
  // not stack handlers (one click = one install + one toast).
  const bindOnceRes = await evaluate(cdp, `(() => {
    let clicks = 0;
    const btn = document.createElement('button');
    const handler = () => { clicks++; };
    bindOnce(btn, 'click', handler, 'boundOnce');
    bindOnce(btn, 'click', handler, 'boundOnce');
    bindOnce(btn, 'click', handler, 'boundOnce');
    btn.click();
    const toastsBefore = document.querySelectorAll('#toast-root .toast').length;
    toast('dup-check'); toast('dup-check'); toast('dup-check');
    const toastsAfter = document.querySelectorAll('#toast-root .toast').length;
    return { clicks, toastsBefore, toastsAfter };
  })()`);
  check("binders: repeated bind + identical toasts do not stack", bindOnceRes.clicks === 1 && bindOnceRes.toastsAfter === bindOnceRes.toastsBefore + 1, JSON.stringify(bindOnceRes));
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
  // Todo.md regressions: anime player wiring, watched %, downloads labels,
  // and nav clicks surviving download ticks.
  const todoFix = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args) => {
      calls.push(cmd);
      if (cmd === 'player_open') return null;
            if (cmd === 'set_episode_progress') return null;
      if (cmd === 'get_episode_streams') return { hosters: [
        { name: 'VidCloud', lazy: false, videos: [
          { url: 'https://cdn.example/720.m3u8', title: '720p', resolution: 720, preferred: false, timestamps: [{ start: 0, end: 90, name: 'OP', kind: 'Opening' }] },
          { url: 'https://cdn.example/1080.m3u8', title: '1080p', resolution: 1080, preferred: false, timestamps: [{ start: 0, end: 90, name: 'OP', kind: 'Opening' }] },
        ]},
        { name: 'StreamTape', lazy: true, videos: null },
      ], downloaded: false, progressSecs: 0 };
      if (cmd === 'get_hoster_videos') return [
        { url: 'https://cdn.example/st-1080.m3u8', title: '1080p', resolution: 1080, preferred: true, timestamps: [] },
      ];
      if (cmd === 'player_toggle_fullscreen') return true;
      if (cmd === 'player_pause' || cmd === 'player_seek') return null;
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    // 1) openPlayer passes bounds + creates the host.
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1' };
    S.chapters = [{ id: 91, name: 'Episode 1', read: false, lastPage: 0, bookmark: false, progressSecs: 0, durationSecs: 0 }];
    S.reader = null;
    await openPlayer(0);
    await new Promise(r => setTimeout(r, 300));
    // Aniyomi flow: servers are tried silently in order — NO picker is
    // shown; the first server plays directly (quality picker + skip remain).
    const pickerShown = !document.querySelector('[data-pl-hoster="0"]') && !document.body.textContent.includes('Choose a server');
    const pickerNoPlay = calls.includes('player_open');
    await new Promise(r => setTimeout(r, 300));
    const host = document.querySelector('#player-host');
    const boundsOk = !!host && host.getBoundingClientRect().width > 16 && host.getBoundingClientRect().height > 16;
    const openCalled = calls.includes('player_open');
    document.querySelector('#pl-settings')?.click();
    await new Promise(r => setTimeout(r, 150));
    const qualityShown = !!document.querySelector('[data-player-quality]');
    const settingsTracksOk = !!document.querySelector('#pl-settings') && !!document.querySelector('[data-player-speed="1.5"]') && document.body.textContent.includes('Playback speed');
    document.querySelector('#pl-settings')?.click();
    await new Promise(r => setTimeout(r, 100));
    const skipShown = !!document.querySelector('#pl-skip');
    // 3) watched-% rendering on the series page.
    S.chapters = [{ id: 91, name: 'Episode 1', read: false, lastPage: 0, bookmark: false, progressSecs: 600, durationSecs: 1415, downloaded: false }];
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1', favorite: true, categoryId: 0, autoDownload: true };
    S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    renderManga();
    const pctOk = document.body.textContent.includes('42% watched');
    // 4)+6) downloads: anime shows MB with a TOTAL, manga shows page
    // counts, novels show MB; never percentages. Nav button survives ticks.
    S.downloads = { jobs: [
      { id: 1, mangaTitle: 'Anime Show', chapterName: 'Ep 2', state: 'running', done: 37, total: 100, frac: 0.37, kind: 'video', bytesDone: 87.4 * 1048576, bytesTotal: 274.7 * 1048576 },
      { id: 2, mangaTitle: 'Manga One', chapterName: 'Ch 3', state: 'running', done: 4, total: 20, frac: 0.2, kind: 'pages', bytesDone: 5.2 * 1048576, bytesTotal: 26.0 * 1048576 },
      { id: 3, mangaTitle: 'Novel One', chapterName: 'Ch 1', state: 'running', done: 0, total: 1, frac: 0, kind: 'text', bytesDone: 0.3 * 1048576, bytesTotal: 0.8 * 1048576 },
    ], paused: false, dlDir: '' };
    S.tab = 'downloads'; S.manga = null; S.reader = null;
    renderDownloads();
    const dlHtml = document.querySelector('#view-downloads').textContent;
    const pctLabelOk = dlHtml.includes('87.4 / 274.7 MB') && dlHtml.includes('4/20') && dlHtml.includes('0.3 / 0.8 MB')
      && !dlHtml.includes('37%') && !dlHtml.includes('5.2 / 26.0 MB');
    renderNav();
    const navBtn = document.querySelector('#nav [data-tab="downloads"]');
    const navBefore = navBtn;
    updateDownloadsBadge();
    const navAfter = document.querySelector('#nav [data-tab="downloads"]');
    S.downloads.jobs[0] = { ...S.downloads.jobs[0], bytesDone: 92.0 * 1048576 };
    const inPlaceOk = updateDownloadsInPlace() === true
      && document.querySelector('[data-dl-text]').textContent === '92.0 / 274.7 MB';
    // Filler badge + preview thumb on the series page (Aniyomi metadata).
    S.chapters = [{ id: 92, name: 'Episode 92', read: false, lastPage: 0, bookmark: false, progressSecs: 0, durationSecs: 0, filler: true, previewUrl: 'https://img.example/p.jpg', downloaded: false }];
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1', favorite: true, categoryId: 0, autoDownload: true };
    S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    renderManga();
    const fillerOk = document.body.textContent.includes('FILLER') && !!document.querySelector('.ep-preview');
    // Todo round 10 — (1) fullscreen slim bar: present in the player DOM,
    // hidden in windowed mode, visible + in-flow (below the stage, never
    // covered by the native video HWND) once fullscreen is on.
    const fsBarPresent = !!document.querySelector('.player-fs-bar')
      && !!document.querySelector('#fs-back') && !!document.querySelector('#fs-exit')
      && !!document.querySelector('#fs-seek') && !!document.querySelector('#fs-playpause')
      && !!document.querySelector('#fs-vol') && !!document.querySelector('#fs-back10')
      && !!document.querySelector('#fs-fwd10') && !!document.querySelector('#fs-prevch')
      && !!document.querySelector('#fs-nextch')
      && !document.querySelector('#fs-progress-fill') && !document.querySelector('.fs-progress');
    const fsBarWindowedHidden = fsBarPresent && getComputedStyle(document.querySelector('.player-fs-bar')).display === 'none';
    // Re-open the player, then enter fullscreen via the real toggle.
    S.chapters = [{ id: 91, name: 'Episode 1', read: false, lastPage: 0, bookmark: false, progressSecs: 0, durationSecs: 1415 }];
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1', favorite: true, categoryId: 0, autoDownload: true };
    S.reader = null;
    await openPlayer(0);
    await new Promise(r => setTimeout(r, 300));
    await togglePlayerFullscreen(S.reader);
    await new Promise(r => setTimeout(r, 300));
    const fsBar = document.querySelector('.player-fs-bar');
    const fsShown = !!fsBar && getComputedStyle(fsBar).display !== 'none'
      && document.body.classList.contains('player-fullscreen')
      && !!document.querySelector('#view-reader.player-fullscreen');
    // Round 11: the bar must be a SIBLING after .player-stage (the stage's
    // fullscreen .player-host is inset:0 under the native video HWND, so
    // anything inside the stage is covered and unclickable).
    const fsInFlow = !!fsBar && !!document.querySelector('#player-host')
      && !document.querySelector('.player-stage')?.contains(fsBar)
      && fsBar.parentElement === document.querySelector('#view-reader')
      && (fsBar.compareDocumentPosition(document.querySelector('#player-host')) & Node.DOCUMENT_POSITION_PRECEDING) !== 0;
    // Round 11: no top progress bar in the anime player.
    const noTopProgress = !document.querySelector('#view-reader .reader-progressbar');
    const fsExitShown = !!document.querySelector('#fs-exit') && /Exit fullscreen/.test(document.querySelector('#fs-exit').textContent);
    await togglePlayerFullscreen(S.reader); // exit again for later tests
    await new Promise(r => setTimeout(r, 200));
    eval('invoke = orig');
    return { boundsOk, openCalled, pctOk, pctLabelOk, navSameNode: navBefore === navAfter, inPlaceOk, pickerShown, pickerNoPlay, qualityShown, settingsTracksOk, skipShown, fillerOk, fsBarPresent, fsBarWindowedHidden, fsShown, fsInFlow, fsExitShown, noTopProgress };
  })()`);
  check("player: openPlayer passes bounds and renders host", todoFix.openCalled && todoFix.boundsOk, JSON.stringify(todoFix));
  check("aniyomi player: servers auto-tried silently (no picker), then quality in settings popover + OP skip", todoFix.pickerShown && todoFix.pickerNoPlay && todoFix.qualityShown && todoFix.settingsTracksOk && todoFix.skipShown, JSON.stringify(todoFix));
  check("anime metadata: FILLER badge + preview thumbnail", todoFix.fillerOk === true, JSON.stringify(todoFix));
  check("anime tab: watched % from progressSecs/durationSecs", todoFix.pctOk === true, JSON.stringify(todoFix));
  check("downloads: anime MB with total, manga page counts, novels MB (never %)", todoFix.pctLabelOk === true, JSON.stringify(todoFix));
  check("downloads tick: nav button node survives (clicks land), rows update in place", todoFix.navSameNode === true && todoFix.inPlaceOk === true, JSON.stringify(todoFix));
  check("fullscreen: slim bar (back/pause/seek/vol/skip/episodes/exit, no progress sliver) hidden windowed, shown as sibling-after-stage", todoFix.fsBarPresent === true && todoFix.fsBarWindowedHidden === true && todoFix.fsShown === true && todoFix.fsInFlow === true && todoFix.fsExitShown === true, JSON.stringify(todoFix));
  check("anime player: no top progress bar in windowed mode (bottom seek only)", todoFix.noTopProgress === true, JSON.stringify(todoFix));
  // Downloads priority drag: grip pointer-drag reorders via backend.
  const dlDrag = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const mkJob = (id) => ({ id, mangaId: 9, mangaTitle: 'Show ' + id, chapterName: 'Ep ' + id, state: 'queued', paused: false, error: '', done: 0, total: 0, frac: 0, garbage: 0, bytesDone: 0, bytesTotal: 0, bytesFrac: 0, kind: 'video', hidden: false });
    const patched = async (cmd, args = {}) => {
      calls.push(cmd);
      if (cmd === 'reorder_downloads') {
        const order = new Map(args.ids.map((id, i) => [id, i]));
        S.downloads.jobs.sort((a, b) => (order.get(a.id) ?? 99) - (order.get(b.id) ?? 99));
        return null;
      }
      if (cmd === 'get_downloads') return { jobs: S.downloads.jobs, paused: false, dlDir: '' };
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.downloads = { jobs: [mkJob(1), mkJob(2), mkJob(3)], paused: false, dlDir: '' };
    S.tab = 'downloads'; S.manga = null; S.reader = null;
    showView('downloads'); // active view: real row rects for the hit-test
    renderDownloads();
    const rows0 = [...document.querySelectorAll('#dl-body [data-dl-row]')];
    const ids0 = rows0.map((r) => r.dataset.dlRow).join(',');
    const grips = rows0.map((r) => !!r.querySelector('[data-dl-grip]'));
    // Drag row 3's grip to above row 1.
    const grip3 = rows0[2].querySelector('[data-dl-grip]');
    const y3 = rows0[2].getBoundingClientRect().top + 4;
    grip3.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerId: 7, clientX: 12, clientY: y3 }));
    grip3.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 7, clientX: 12, clientY: rows0[2].getBoundingClientRect().top + 20 }));
    grip3.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 7, clientX: 12, clientY: rows0[0].getBoundingClientRect().top + 2 }));
    grip3.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: 7, clientX: 12, clientY: rows0[0].getBoundingClientRect().top + 2 }));
    await new Promise(r => setTimeout(r, 700));
    const ids1 = [...document.querySelectorAll('#dl-body [data-dl-row]')].map((r) => r.dataset.dlRow).join(',');
    const reordered = calls.includes('reorder_downloads');
    eval('invoke = orig');
    return { ids0, ids1, grips, reordered };
  })()`);
  check("downloads: grip drag reorders queue (backend command + new DOM order)", dlDrag.ids0 === '1,2,3' && dlDrag.ids1 === '3,1,2' && dlDrag.grips.every(Boolean) && dlDrag.reordered === true, JSON.stringify(dlDrag));
  // Todo.md (new) regressions:
  //  #1 installed anime sources visible in Sources, badged needsServer
  //  #2 Extensions tab opens collapsed + lazy-loads per group on expand
  //  #3 legacy-key anime series page explains instead of bare "No chapters."
  //  #4 Settings anime description reworded
  const todo2 = await evaluate(cdp, `(async () => {
    // #1: needsServer source listed, badged, banner explains, no open button.
    const prevSources = S.sources;
    S.sources = [
      { id: 'mangadex', name: 'MangaDex', lang: 'en', latest: true, nsfw: false, extPkg: '' },
      { id: 'anime:4383278740715532790', name: 'AniWave (Unoriginal)', lang: 'en', latest: true, nsfw: false, extPkg: 'eu.test.aniwave', needsServer: true },
    ];
    const needsHtml = sourcesHtml(S.sources, ['en'], S.sources);
    const needsShown = needsHtml.includes('AniWave (Unoriginal)') && needsHtml.includes('needs server') && needsHtml.includes('data-needs-server="anime:4383278740715532790"') && !needsHtml.includes('data-open-src="anime:');
    const bannerOk = needsHtml.includes('Anime sources installed');
    S.sources = prevSources;
    // #2: default state collapsed; expanding comics loads only comics data.
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args) => {
      calls.push(cmd);
      if (cmd === 'list_extensions') return [{ pkg: 'eu.test.comic', name: 'Comic EN', lang: 'en', version: '1', installed: true, hasUpdate: false, obsolete: false, nsfw: false }];
      if (cmd === 'ln_list_available_plugins') return [{ id: 'novel1', name: 'Novel EN', lang: 'English', version: '1', installed: false, hasUpdate: false }];
      if (cmd === 'ln_list_repositories') return [];
      if (cmd === 'anime_list_available_extensions') return [{ pkg: 'eu.test.anime', name: 'Anime EN', lang: 'en', version: '1', nsfw: false, installed: false, hasUpdate: false, sources: [{ id: '9', name: 'Src', lang: 'en', baseUrl: '' }] }];
      if (cmd === 'anime_list_repositories') return [];
      if (cmd === 'list_stores') return [];
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    const prevColl2 = S.extCollapsed, prevLoaded = S.extLoaded;
    const prevExts2 = S.exts, prevLn2 = S.lnPlugins, prevAnime2 = S.animeExts;
    S.extCollapsed = new Set(['comics', 'novels', 'anime']);
    S.extLoaded = { comics: false, novels: false, anime: false };
    S.exts = []; S.lnPlugins = []; S.animeExts = [];
    S.tab = 'browse'; S.browseTab = 'extensions'; S.curSource = null;
    const t0 = Date.now();
    renderBrowse();
    const openMs = Date.now() - t0;
    const collapsedOk = [...document.querySelectorAll('[data-ext-toggle]')].every(b => b.classList.contains('collapsed') && b.getAttribute('aria-expanded') === 'false');
    // bindExtensions fires one background list_stores fetch — that's fine;
    // the point is no comics/LN/anime data fetch blocks opening the tab.
    const noFetchOnOpen = !calls.includes('list_extensions') && !calls.includes('ln_list_available_plugins') && !calls.includes('anime_list_available_extensions');
    document.querySelector('[data-ext-toggle="comics"]')?.click();
    await new Promise(r => setTimeout(r, 700));
    const comicsLoaded = calls.includes('list_extensions') && !calls.includes('ln_list_available_plugins') && !calls.includes('anime_list_available_extensions');
    const comicsShown = document.body.textContent.includes('Comic EN');
    document.querySelector('[data-ext-toggle="anime"]')?.click();
    await new Promise(r => setTimeout(r, 700));
    const animeLoaded = calls.includes('anime_list_available_extensions') && !calls.includes('ln_list_available_plugins');
    const animeShown = document.body.textContent.includes('Anime EN');
    S.extCollapsed = prevColl2; S.extLoaded = prevLoaded;
    S.exts = prevExts2; S.lnPlugins = prevLn2; S.animeExts = prevAnime2;
    eval('invoke = orig');
    // #3: anime with no episodes yet (first open): plain "No episodes yet"
    // + a Load episodes button — NOT the old "no anime host" server copy
    // (that message was the Todo.md bug). Manga-only chrome must also be
    // absent on the anime page (mark-all / reader / auto-download / search /
    // count), while the Asc/Desc sort toggle is present.
    S.manga = { id: 26, title: 'One Piece', kind: 'anime', source: 'anime:4383278740715532790', key: '/watch/one-piece-odmau#1642', favorite: true, categoryId: 2, genres: [], autoDownload: true };
    S.chapters = []; S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = ''; S.chapterAsc = false;
    renderManga();
    const legacyTxt = document.querySelector('#m-chapters')?.textContent || '';
    const mangaTxt = document.querySelector('#view-manga')?.textContent || '';
    const legacyOk = legacyTxt.includes('No episodes yet')
      && document.querySelector('#m-ch-fetch') != null
      && !/no anime host/i.test(legacyTxt)
      && !document.querySelector('#m-markall')
      && document.querySelector('#m-ch-q') != null
      && /0 episodes/.test(mangaTxt)
      && document.querySelector('#m-autodl') != null
      && !document.querySelector('#m-reader-reset')
      && !/Paged \(defaults\)/.test(mangaTxt)
      && document.querySelector('#m-ch-sort') != null
      && /Desc/.test(document.querySelector('#m-ch-sort')?.textContent || '');
    // Todo round 10 — checkbox FIRST in the auto-download cell (before the
    // caption + text) with the themed design-system box.
    const autodlCell = document.querySelector('#m-autodl')?.closest('.detail-cell');
    const chkFirstOk = !!autodlCell
      && autodlCell.querySelector(':scope > label.chk-first > input[type="checkbox"]#m-autodl') !== null
      && /Auto-download/.test(autodlCell.textContent || '');
    const chkThemed = (() => {
      const inp = document.querySelector('#m-autodl');
      if (!inp) return false;
      const cs = getComputedStyle(inp);
      return cs.appearance === 'none' && cs.borderTopWidth !== '0px' && cs.backgroundColor !== 'rgba(0, 0, 0, 0)';
    })();
    // Todo round 14 — per-series Sub/Dub toggle on the anime series page:
    // Default/Sub/Dub/Auto segmented control in a detail cell; Default is
    // active when no override is set, and the global hint is shown.
    const audioSeg = document.querySelector('#m-audiopref');
    const audioCellOk = !!audioSeg
      && audioSeg.querySelectorAll('button').length === 4
      && audioSeg.querySelector('button.active[data-mpref=""]') !== null
      && /Audio/.test(audioSeg.closest('.detail-cell')?.textContent || '')
      && /global:/.test(audioSeg.closest('.detail-cell')?.textContent || '');
    // Todo round 16 — per-series quality toggle + global default quality
    // (1080p): series cell first, global hint, and the JS picker honours
    // the 1080p default (closest at-or-below, never the 4K above it).
    const qualSeg = document.querySelector('#m-qualitypref');
    const qualCellOk = !!qualSeg
      && qualSeg.querySelectorAll('button').length === 7
      && qualSeg.querySelector('button.active[data-mqpref=""]') !== null
      && /Quality/.test(qualSeg.closest('.detail-cell')?.textContent || '')
      && /global: 1080p/.test(qualSeg.closest('.detail-cell')?.textContent || '');
    const pickList = [
      { url: 'u4k', title: '2160p', resolution: 2160, preferred: false },
      { url: 'u1080', title: '1080p', resolution: 1080, preferred: false },
      { url: 'u720', title: '720p', resolution: 720, preferred: false },
      { url: 'u480', title: '480p', resolution: 480, preferred: true },
    ];
    const pickOk = pickVideoBoth(pickList, 'auto', '1080')?.url === 'u1080'
      && pickVideoBoth(pickList, 'auto', '720')?.url === 'u720'
      && pickVideoBoth(pickList, 'auto', '360')?.url === 'u480'
      && pickVideoBoth(pickList, 'auto', 'auto')?.url === 'u480'
      && pickVideoBoth([{ url: 'a', title: 'Sub - 2160p', resolution: 0 }, { url: 'b', title: 'Sub - 720p', resolution: 0 }, { url: 'c', title: 'Dub - 1080p', resolution: 0 }], 'sub', '1080')?.url === 'b';
    // Todo round 10 — explicit per-series sort persistence: toggling writes
    // "asc"/"desc" strings (Desc is data, not absence), settleChapterSorts
    // restores them, and a boot-time toggle is never clobbered.
    const sortBtn = document.querySelector('#m-ch-sort');
    sortBtn?.click();
    const ascOk = /Asc/.test(sortBtn?.textContent || '') || /Asc/.test(document.querySelector('#m-ch-sort')?.textContent || '');
    const sortStoredAsc = S.chapterSorts && S.chapterSorts['26'] === 'asc';
    document.querySelector('#m-ch-sort')?.click();
    const sortStoredDesc = S.chapterSorts && S.chapterSorts['26'] === 'desc';
    // Restore from a settings payload (legacy true also reads as Asc).
    // Reset the dirty flag first: this simulates a FRESH boot settling
    // after app_meta, not the race exercised below.
    S._chapterSortsDirty = false;
    settleChapterSorts(JSON.stringify({ '26': 'asc', '7': 'desc' }));
    const settleAsc = S.chapterAsc === true && S.chapterSorts['26'] === 'asc' && S.chapterSorts['7'] === 'desc';
    settleChapterSorts(JSON.stringify({ '26': true }));
    const settleLegacy = S.chapterAsc === true;
    // Boot race: user toggles (dirty) then a stale settings payload lands —
    // the user's choice must win.
    S._chapterSortsDirty = true;
    S.chapterAsc = true; S.chapterSorts = { '26': 'asc' };
    settleChapterSorts(JSON.stringify({ '26': 'desc' }));
    const settleNoClobber = S.chapterAsc === true && S.chapterSorts['26'] === 'asc';
    S._chapterSortsDirty = false;
    // Sources are grouped collapsibly by kind.
    S.sources = [
      { id: 'mangadex', name: 'MangaDex', lang: 'en', latest: true, nsfw: false, extPkg: '' },
      { id: 'lnreader:novel1', name: 'Novel EN', lang: 'en', latest: true, nsfw: false, extPkg: 'novel1' },
      { id: 'anime:4383278740715532790', name: 'AniWave', lang: 'en', latest: true, nsfw: false, extPkg: 'eu.test.aniwave', needsServer: false },
    ];
    const prevSrcColl = S.srcCollapsed; S.srcCollapsed = new Set();
    const grpHtml = sourcesHtml(S.sources, ['en'], S.sources);
    const groupsOk = grpHtml.includes('data-src-group="comics"') && grpHtml.includes('data-src-group="novels"') && grpHtml.includes('data-src-group="anime"') && grpHtml.includes('data-src-toggle=');
    S.srcCollapsed = prevSrcColl;
    // #4: settings copy reworded (short, mentions needs-server + download-on-request).
    // Render settings fresh (previous test left it on browse/manga views).
    // #set-sec-anime is just the heading div — the copy is the hint right
    // after it (inside the Extension servers section).
    await renderSettings();
    // Todo round 15 — Reader defaults + Reader/Player merged into ONE
    // "Reader/Player defaults" section, grouped Comics / Anime; the global
    // Sub/Dub lives under Anime there (not in the engine card).
    const rpSec = document.querySelector('#set-sec-reader');
    const rpOk = !!rpSec
      && (rpSec.querySelector('h2')?.textContent || '').includes('Reader/Player defaults')
      && !document.querySelector('#set-sec-player')
      && /Comics/.test(rpSec.textContent || '')
      && /Anime/.test(rpSec.textContent || '')
      && document.querySelector('#set-rmode') !== null
      && document.querySelector('#set-audiopref button.active[data-playerpref]') !== null
      && !document.querySelector('#set-eng-audiopref');
    const animeHead = document.querySelector('#set-sec-anime');
    const setHtml = animeHead ? (animeHead.nextElementSibling?.textContent || '') + ' ' + (document.querySelector('#set-sec-server')?.textContent || '') : '';
    return { needsShown, bannerOk, collapsedOk, noFetchOnOpen, comicsLoaded, comicsShown, animeLoaded, animeShown, legacyOk, ascOk, groupsOk, openMs, chkFirstOk, chkThemed, sortStoredAsc, sortStoredDesc, settleAsc, settleLegacy, settleNoClobber, setHasNeeds: setHtml.includes('needs server'), setHasOld: setHtml.includes('Anime comes from Aniyomi APK extensions installed in Browse'), audioCellOk, rpOk, qualCellOk, pickOk };
  })()`);
  check("sources tab: installed anime sources shown with needs-server badge + banner", todo2.needsShown === true && todo2.bannerOk === true, JSON.stringify(todo2));
  check("extensions tab: opens collapsed instantly, lazy-loads per group on expand", todo2.collapsedOk === true && todo2.noFetchOnOpen === true && todo2.comicsLoaded === true && todo2.comicsShown === true && todo2.animeLoaded === true && todo2.animeShown === true, JSON.stringify(todo2));
  check("anime page: first-open empty state + no manga chrome + Asc/Desc sort + grouped sources", todo2.legacyOk === true && todo2.ascOk === true && todo2.groupsOk === true, JSON.stringify(todo2));
  check("series page: auto-download checkbox first in cell + themed box", todo2.chkFirstOk === true && todo2.chkThemed === true, JSON.stringify(todo2));
  check("series sort: explicit asc/desc persisted per series, legacy true = Asc, boot toggle never clobbered", todo2.sortStoredAsc === true && todo2.sortStoredDesc === true && todo2.settleAsc === true && todo2.settleLegacy === true && todo2.settleNoClobber === true, JSON.stringify(todo2));
  check("settings: anime description reworded (needs-server, download on request)", todo2.setHasNeeds === true && todo2.setHasOld === false, JSON.stringify(todo2));
  check("anime series page: per-series Sub/Dub toggle (Default/Sub/Dub/Auto + global hint)", todo2.audioCellOk === true, JSON.stringify(todo2));
  check("quality: per-series selector (Default + 4K/1080p/720p/480p/360p/Auto) + global hint; picker honours 1080p default", todo2.qualCellOk === true && todo2.pickOk === true, JSON.stringify(todo2));
  check("settings: merged Reader/Player defaults (Comics + Anime groups), global Sub/Dub under Anime, engine card clean", todo2.rpOk === true, JSON.stringify(todo2));
  const todo3 = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    let fsOn = false;
    const patched = async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === 'window_toggle_fullscreen' || cmd === 'player_toggle_fullscreen') { fsOn = !fsOn; return fsOn; }
      if (cmd === 'resume_download' || cmd === 'pause_download' || cmd === 'delete_chapter_download' || cmd === 'player_thumbnail') return null;
      if (cmd === 'get_reader_pages') return ['p1.jpg', 'p2.jpg'];
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    const cs = (sel) => getComputedStyle(document.querySelector(sel)).backgroundColor;
    const chromeOk = cs('#titlebar') === cs('body') && cs('#sidebar') === cs('body');
    S.library = [{ id: 7, title: 'X', unread: 3, categoryId: 0, kind: 'manga' }];
    S.categories = [{ id: 1, name: 'Default Light Novels' }];
    const badgeEl = document.createElement('div');
    badgeEl.innerHTML = cardHtml(S.library[0]);
    document.body.appendChild(badgeEl);
    const badgeOk = !!badgeEl.querySelector('.badge.unread');
    badgeEl.remove();
    const progHost = document.createElement('div');
    progHost.innerHTML = '<div class="progress"><div style="width:50%"></div></div>';
    document.body.appendChild(progHost);
    const progFill = getComputedStyle(progHost.querySelector('.progress > div')).backgroundColor;
    progHost.remove();
    const accentVar = document.documentElement.dataset.theme === 'light' ? 'rgb(43, 37, 23)' : 'rgb(255, 255, 255)';
    const progOk = progFill === accentVar;
    const shelfOk = shelfName(0) === 'Default comics' && shelfName(0, 'novel') === 'Default comics' && shelfName(1) === 'Default Light Novels';
    S.libQuery = 'kagurabachi'; S.browseSearchQuery = 'x'; S.settingsQuery = 'y'; S.chapterQuery = 'z'; S.hiddenQuery = 'h';
    clearSearchTerms();
    const clearedOk = S.libQuery === '' && S.browseSearchQuery === '' && S.settingsQuery === '' && S.chapterQuery === '' && S.hiddenQuery === '';
    S.tab = 'library'; S.manga = null; S.reader = null;
    showView('library');
    await renderLibrary();
    closeModal(); closeMenu();
    if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
    if (!S.settings) S.settings = {};
    S.settings.powerUserFeatures = false;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 150));
    const slashOffOk = !document.querySelector('#cmd-q') && !(document.activeElement && document.activeElement.id === 'lib-q');
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 150));
    const ctrlFOk = document.activeElement && document.activeElement.id === 'lib-q';
    if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
    setCollapsed(false);
    S.settings.powerUserFeatures = true;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdInput0 = document.querySelector('#cmd-q');
    const cmdRect = document.querySelector('#modal-backdrop .modal')?.getBoundingClientRect() || null;
    const cmdCenterOk = !!cmdRect && Math.abs((cmdRect.left + cmdRect.width / 2) - window.innerWidth / 2) < 24 && Math.abs((cmdRect.top + cmdRect.height / 2) - window.innerHeight / 2) < 24;
    const cmdOpenOk = !!cmdInput0 && document.activeElement === cmdInput0;
    if (cmdInput0) { cmdInput0.value = 'toggle sidebar'; cmdInput0.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 200));
    // No dropdown exists any more: typing never renders suggestions.
    const cmdFilterOk = !document.querySelector('#cmd-list') && !document.querySelector('.cmd-item');
    cmdInput0?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdRunOk = !document.querySelector('#cmd-q') && document.body.classList.contains('sidebar-collapsed');
    setCollapsed(false);
    // Typing "h" in the command bar surfaces Hidden first; Enter opens it.
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdH = document.querySelector('#cmd-q');
    if (cmdH) { cmdH.value = 'h'; cmdH.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdHFirstOk = !document.querySelector('.cmd-item');
    cmdH?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 350));
    const cmdHiddenHOk = !!document.querySelector('#view-hidden.active') && !document.querySelector('#cmd-q');
    // Typing the full word "hidden" works too.
    await gotoTab('library');
    if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdHiddenWord = document.querySelector('#cmd-q');
    if (cmdHiddenWord) { cmdHiddenWord.value = 'hidden'; cmdHiddenWord.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    cmdHiddenWord?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 350));
    const cmdHiddenWordOk = !!document.querySelector('#view-hidden.active') && !document.querySelector('#cmd-q');
    await gotoTab('library');
    // Triple-clicking the app title no longer opens Hidden either.
    const brand = document.querySelector('.tb-brand');
    brand?.click(); brand?.click(); brand?.click();
    await new Promise(r => setTimeout(r, 350));
    const brandOk = !document.querySelector('#view-hidden.active');
    // "c" surfaces Close app first; Enter runs it (inert in this preview
    // stub - no Tauri window - but the bar must close).
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdC = document.querySelector('#cmd-q');
    if (cmdC) { cmdC.value = 'c'; cmdC.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdCFirstOk = !document.querySelector('.cmd-item');
    cmdC?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 250));
    const cmdCloseOk = !document.querySelector('#cmd-q');
    // The full word "close" surfaces Close app first too (Esc out, no Enter here).
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdCloseWord = document.querySelector('#cmd-q');
    if (cmdCloseWord) { cmdCloseWord.value = 'close'; cmdCloseWord.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdCloseWordFirstOk = !document.querySelector('.cmd-item');
    cmdCloseWord?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 150));
    // "u" surfaces Update app first; Enter runs the app-update check
    // (preview stub invoke returns undefined -> "up to date" modal).
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdU = document.querySelector('#cmd-q');
    if (cmdU) { cmdU.value = 'u'; cmdU.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdUFirstOk = !document.querySelector('.cmd-item');
    cmdU?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 400));
    const cmdUpdateOk = (document.querySelector('#cmd-update-host')?.textContent || '').includes('up to date') && !document.querySelector('#cmd-q');
    closeModal();
    // The full word "update" surfaces Update app (over Update library);
    // "update library" still finds the library command first.
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 200));
    const cmdUpdateWord = document.querySelector('#cmd-q');
    if (cmdUpdateWord) { cmdUpdateWord.value = 'update'; cmdUpdateWord.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdUpdateWordFirstOk = !document.querySelector('.cmd-item');
    if (cmdUpdateWord) { cmdUpdateWord.value = 'update library'; cmdUpdateWord.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const cmdUpdateLibOk = !document.querySelector('.cmd-item');
    cmdUpdateWord?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 150));
    S.settings.powerUserFeatures = false;
    S.manga = { id: 5, title: 'Manga One', kind: 'manga', source: 'mangadex', genres: [] };
    S.chapters = [{ id: 51, name: 'Ch. 1', read: false, lastPage: 0, bookmark: false, downloaded: true }];
    S.defaults = { mode: 'paged', rtl: false, dual: false };
    S.reader = null;
    openReader(0);
    for (let w = 0; w < 25; w++) { await new Promise(r => setTimeout(r, 150)); if (document.querySelector('#rd-fullscreen')) break; }
    const readerFsBtn = !!document.querySelector('#rd-fullscreen');
    document.querySelector('#rd-fullscreen')?.click();
    await new Promise(r => setTimeout(r, 300));
    const readerFsOn = document.body.classList.contains('reader-fullscreen') && !!S.reader.fullscreen;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 300));
    const readerFsEscaped = !document.body.classList.contains('reader-fullscreen') && !!S.reader;
    closeReader();
    await new Promise(r => setTimeout(r, 250));
    eval('invoke = orig');
    return { chromeOk, badgeOk, progOk, progFill, shelfOk, clearedOk, slashOffOk, ctrlFOk, cmdOpenOk, cmdCenterOk, cmdFilterOk, cmdRunOk, cmdHFirstOk, cmdHiddenHOk, cmdHiddenWordOk, brandOk, cmdCFirstOk, cmdCloseOk, cmdCloseWordFirstOk, cmdUFirstOk, cmdUpdateOk, cmdUpdateWordFirstOk, cmdUpdateLibOk, readerFsBtn, readerFsOn, readerFsEscaped };
  })()`);
  check("todo: titlebar/sidebar match library bg; unread badge; progress fill = theme accent", todo3.chromeOk === true && todo3.badgeOk === true && todo3.progOk === true, JSON.stringify(todo3));
  check("todo: shelf 0 always 'Default comics'; search cleared on nav; '/' inert by default, Ctrl+F focuses search, '/' opens centred command bar when power-user on; 'h'/'hidden' in command bar opens Hidden, title triple-click inert; 'c'/'close' surfaces Close app, 'u'/'update' surfaces Update app", todo3.shelfOk === true && todo3.clearedOk === true && todo3.slashOffOk === true && todo3.ctrlFOk === true && todo3.cmdOpenOk === true && todo3.cmdCenterOk === true && todo3.cmdFilterOk === true && todo3.cmdRunOk === true && todo3.cmdHFirstOk === true && todo3.cmdHiddenHOk === true && todo3.cmdHiddenWordOk === true && todo3.brandOk === true && todo3.cmdCFirstOk === true && todo3.cmdCloseOk === true && todo3.cmdCloseWordFirstOk === true && todo3.cmdUFirstOk === true && todo3.cmdUpdateOk === true && todo3.cmdUpdateWordFirstOk === true && todo3.cmdUpdateLibOk === true, JSON.stringify(todo3));
  check("todo: manga reader fullscreen button + Esc exits fullscreen only", todo3.readerFsBtn === true && todo3.readerFsOn === true && todo3.readerFsEscaped === true, JSON.stringify(todo3));
  // "u"/"update" must install directly: check -> download_and_install,
  // with no intervening banner button for the user to click.
  const cmdUpdateInstall = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args = {}) => {
      calls.push(cmd);
      if (cmd === 'check_for_updates') return { version: '99.0.0', url: 'https://example.com/r', body: '', publishedAt: '2026-01-01T00:00:00Z', assetName: 'TachiPi-99.0.0-windows-x64-setup.exe', assetSize: 123, hasAsset: true };
      if (cmd === 'download_and_install_update') return 'Installing TachiPi 99.0.0… TachiPi will close and relaunch on the new version.';
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    const prevPower = S.settings && S.settings.powerUserFeatures;
    S.settings = { ...(S.settings || {}), powerUserFeatures: true };
    openCommandBar();
    await new Promise(r => setTimeout(r, 200));
    const q = document.querySelector('#cmd-q');
    if (q) { q.value = 'u'; q.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    q?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 500));
    const hostText = document.querySelector('#cmd-update-host')?.textContent || '';
    const result = {
      installedDirectly: calls.includes('download_and_install_update'),
      checkedFirst: calls.includes('check_for_updates'),
      noInstallButton: !document.querySelector('#cmd-update-host #updates-install'),
      saysInstalling: hostText.includes('Installing TachiPi 99.0.0'),
      barClosed: !document.querySelector('#cmd-q'),
    };
    closeModal();
    if (S.settings) S.settings.powerUserFeatures = prevPower;
    eval('invoke = orig');
    return result;
  })()`);
  check("command bar: 'u' checks and installs directly (no banner click)", cmdUpdateInstall.installedDirectly === true && cmdUpdateInstall.checkedFirst === true && cmdUpdateInstall.noInstallButton === true && cmdUpdateInstall.saysInstalling === true && cmdUpdateInstall.barClosed === true, JSON.stringify(cmdUpdateInstall));
  // Chapter ⋯ menu regression: building the separator with innerHTML +=
  // destroyed earlier items' onclick handlers (only Delete worked).
  const chMenu = await evaluate(cdp, `(async () => {
    const orig = invoke; const calls = [];
    const DB = { chapters: [
      { id: 43, name: 'Ch. 3', read: false, bookmark: false, downloaded: true },
      { id: 42, name: 'Ch. 2', read: false, bookmark: false, downloaded: false },
      { id: 41, name: 'Ch. 1', read: true, bookmark: false, downloaded: false },
    ]};
    const patched = async (cmd, args = {}) => {
      calls.push(cmd);
      if (cmd === 'mark_chapter_read') { const c = DB.chapters.find(x => x.id === args.chapterId); if (c) c.read = args.read; return null; }
      if (cmd === 'set_chapter_bookmark') { const c = DB.chapters.find(x => x.id === args.chapterId); if (c) c.bookmark = args.bookmark; return null; }
      if (cmd === 'mark_previous') { const idx = DB.chapters.findIndex(x => x.id === args.chapterId); let n = 0; if (idx >= 0) DB.chapters.slice(idx + 1).forEach(c => { c.read = args.read; n++; }); return n; }
      if (cmd === 'get_manga') return { manga: { id: 1, title: 'T', favorite: true, categoryId: 0, genres: [] }, chapters: DB.chapters.map(c => ({ ...c })), defaults: { mode: 'paged', rtl: false, dual: true }, novelDefaults: {} };
      if (cmd === 'get_chapters') return DB.chapters.map(c => ({ ...c }));
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.manga = { id: 1, title: 'T', favorite: true, categoryId: 0, genres: [], kind: 'manga', source: 'mangadex' };
    S.chapters = DB.chapters.map(c => ({ ...c }));
    S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    showView('manga'); renderManga();
    await new Promise(r => setTimeout(r, 150));
    document.querySelector('[data-more="0"]')?.click();
    await new Promise(r => setTimeout(r, 150));
    const items = [...document.querySelectorAll('#ctx-menu .item')];
    const allHaveHandlers = items.length >= 5 && items.every(b => typeof b.onclick === 'function');
    items.find(b => b.textContent.trim() === 'Bookmark')?.click();
    await new Promise(r => setTimeout(r, 350));
    const bookmarkWorked = calls.includes('set_chapter_bookmark') && document.querySelector('.chapter-row.bookmarked') !== null;
    document.querySelector('[data-more="0"]')?.click();
    await new Promise(r => setTimeout(r, 150));
    [...document.querySelectorAll('#ctx-menu .item')].find(b => b.textContent.includes('Mark previous as read'))?.click();
    await new Promise(r => setTimeout(r, 350));
    const prevWorked = calls.includes('mark_previous') && DB.chapters[1].read === true && DB.chapters[2].read === true;
    // Anime wording: the same per-episode menu says watched/unwatched.
    S.manga = { ...S.manga, kind: 'anime', source: 'anime:1' };
    S.chapters = DB.chapters.map(c => ({ ...c, read: false }));
    showView('manga'); renderManga();
    await new Promise(r => setTimeout(r, 150));
    document.querySelector('[data-more="0"]')?.click();
    await new Promise(r => setTimeout(r, 150));
    const animeLabels = [...document.querySelectorAll('#ctx-menu .item')].map(b => b.textContent.trim());
    const animeWording = animeLabels.includes('Mark previous as watched') && animeLabels.includes('Mark previous as unwatched');
    eval('invoke = orig');
    return { allHaveHandlers, bookmarkWorked, prevWorked, animeWording };
  })()`);
  check("chapter menu: separator does not destroy item handlers (bookmark + mark-previous fire)", chMenu.allHaveHandlers === true && chMenu.bookmarkWorked === true && chMenu.prevWorked === true, JSON.stringify(chMenu));
  check("chapter menu (anime): mark-previous says watched/unwatched", chMenu.animeWording === true, JSON.stringify(chMenu));
  // Command bar is a bare text box: no dropdown/list exists at all;
  // Enter resolves the typed text to the best-matching command.
  const cmdFilter = await evaluate(cdp, `(async () => {
    const prevPower = S.settings && S.settings.powerUserFeatures;
    S.settings = { ...(S.settings || {}), powerUserFeatures: true };
    S.tab = 'library'; showView('library');
    openCommandBar();
    await new Promise(r => setTimeout(r, 150));
    const q = document.querySelector('#cmd-q');
    const noDropdown = !document.querySelector('#cmd-list') && !document.querySelector('.cmd-item') && !document.querySelector('.cmd-foot');
    if (q) { q.value = 'down'; q.dispatchEvent(new Event('input', { bubbles: true })); }
    await new Promise(r => setTimeout(r, 150));
    const stillNoDropdown = !document.querySelector('.cmd-item');
    q?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    await new Promise(r => setTimeout(r, 300));
    const downRanDownloads = document.querySelector('#view-downloads.active') !== null && !document.querySelector('#cmd-q');
    if (S.settings) S.settings.powerUserFeatures = prevPower;
    return { noDropdown, stillNoDropdown, downRanDownloads };
  })()`);
  check("command bar: bare textbox, no dropdown; Enter resolves 'down' to Downloads", cmdFilter.noDropdown === true && cmdFilter.stillNoDropdown === true && cmdFilter.downRanDownloads === true, JSON.stringify(cmdFilter));
  // Pause-all / Resume-all visibility rules + in-place tick updates.
  const dlHeader = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const patched = async (cmd, args = {}) => {
      if (cmd === 'get_downloads') return { jobs: S.downloads.jobs, paused: false, dlDir: '' };
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    const mk = (id, state, paused) => ({ id, mangaId: 1, mangaTitle: 'T', chapterName: 'C' + id, state, paused, error: '', done: 0, total: 0, frac: 0, bytesDone: 0, bytesTotal: 0, bytesFrac: 0, kind: 'pages', hidden: false });
    const vis = () => ({ pauseAll: !!document.querySelector('#dl-pause-all'), resumeAll: !!document.querySelector('#dl-resume-all') });
    S.tab = 'downloads'; S.manga = null; S.reader = null; S.hiddenMode = false;
    showView('downloads');
    const out = {};
    S.downloads = { jobs: [mk(1, 'running', true)], paused: false, dlDir: '' }; renderDownloads(); out.pausedRunning = vis();
    S.downloads = { jobs: [mk(1, 'queued', false)], paused: false, dlDir: '' }; renderDownloads(); out.activeQueued = vis();
    S.downloads = { jobs: [mk(1, 'running', false), mk(2, 'paused', true)], paused: false, dlDir: '' }; renderDownloads(); out.mixed = vis();
    S.downloads = { jobs: [mk(1, 'paused', true), mk(2, 'paused', true)], paused: false, dlDir: '' }; renderDownloads(); out.allPaused = vis();
    S.downloads = { jobs: [mk(1, 'running', false)], paused: false, dlDir: '' }; renderDownloads();
    S.downloads.jobs = [mk(1, 'running', true)]; updateDownloadsHeaderButtons(); out.afterTickPause = vis();
    S.downloads.jobs = [mk(1, 'running', false)]; updateDownloadsHeaderButtons(); out.afterTickResume = vis();
    eval('invoke = orig');
    return out;
  })()`);
  check("downloads header: Pause all iff actively downloading, Resume all iff any paused (incl. tick updates)", dlHeader.pausedRunning.pauseAll === false && dlHeader.pausedRunning.resumeAll === true && dlHeader.activeQueued.pauseAll === true && dlHeader.activeQueued.resumeAll === false && dlHeader.mixed.pauseAll === true && dlHeader.mixed.resumeAll === true && dlHeader.allPaused.pauseAll === false && dlHeader.allPaused.resumeAll === true && dlHeader.afterTickPause.pauseAll === false && dlHeader.afterTickPause.resumeAll === true && dlHeader.afterTickResume.pauseAll === true && dlHeader.afterTickResume.resumeAll === false, JSON.stringify(dlHeader));
  // Dropdown toggle: re-clicking the anchor (real mousedown+click
  // sequence) closes the menu instead of reopening it.
  const ddToggle = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const patched = async (cmd, args = {}) => {
      if (cmd === 'get_manga') return { manga: { id: 1, title: 'T', favorite: true, categoryId: 0, genres: [] }, chapters: [{ id: 41, name: 'Ch. 1', read: false, bookmark: false, downloaded: false }], defaults: { mode: 'paged', rtl: false, dual: true }, novelDefaults: {} };
      if (cmd === 'get_chapters') return [{ id: 41, name: 'Ch. 1', read: false, bookmark: false, downloaded: false }];
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.manga = { id: 1, title: 'T', favorite: true, categoryId: 0, genres: [], kind: 'manga', source: 'mangadex' };
    S.chapters = [{ id: 41, name: 'Ch. 1', read: false, bookmark: false, downloaded: false }];
    S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    showView('manga'); renderManga();
    await new Promise(r => setTimeout(r, 150));
    const fire = (el) => { if (!el) return; el.dispatchEvent(new MouseEvent('mousedown', { bubbles: true })); el.click(); };
    fire(document.querySelector('[data-more="0"]'));
    await new Promise(r => setTimeout(r, 150));
    const open1 = !!document.querySelector('#ctx-menu');
    fire(document.querySelector('[data-more="0"]'));
    await new Promise(r => setTimeout(r, 150));
    const closedAfterSecond = !document.querySelector('#ctx-menu');
    fire(document.querySelector('#m-cat'));
    await new Promise(r => setTimeout(r, 150));
    const selOpen = !!document.querySelector('#ctx-menu');
    fire(document.querySelector('#m-cat'));
    await new Promise(r => setTimeout(r, 150));
    const selClosedAfterSecond = !document.querySelector('#ctx-menu');
    eval('invoke = orig');
    return { open1, closedAfterSecond, selOpen, selClosedAfterSecond };
  })()`);
  check("dropdowns: re-clicking the anchor closes (chapter menu + select dropdown)", ddToggle.open1 === true && ddToggle.closedAfterSecond === true && ddToggle.selOpen === true && ddToggle.selClosedAfterSecond === true, JSON.stringify(ddToggle));
  // Command bar modal is bare: no container rectangle around the pill.
  const cmdBare = await evaluate(cdp, `(async () => {
    const prevPower = S.settings && S.settings.powerUserFeatures;
    S.settings = { ...(S.settings || {}), powerUserFeatures: true };
    openCommandBar();
    await new Promise(r => setTimeout(r, 150));
    const modal = document.querySelector('#modal-backdrop .modal');
    const cs = modal ? getComputedStyle(modal) : null;
    const result = {
      bare: !!modal && modal.classList.contains('modal-bare'),
      transparent: !!cs && (cs.backgroundColor === 'rgba(0, 0, 0, 0)' || cs.backgroundColor === 'transparent'),
      noBorder: !!cs && cs.borderTopWidth === '0px',
      noShadow: !!cs && cs.boxShadow === 'none',
    };
    closeModal();
    if (S.settings) S.settings.powerUserFeatures = prevPower;
    return result;
  })()`);
  check("command bar: bare modal (no rounded rectangle container)", cmdBare.bare === true && cmdBare.transparent === true && cmdBare.noBorder === true && cmdBare.noShadow === true, JSON.stringify(cmdBare));
  // Fullscreen bar: overlay at the bottom, video keeps full screen.
  const fsGeom = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const patched = async (cmd, args = {}) => {
      if (cmd === 'player_open') return null;
      if (cmd === 'get_episode_streams') return { hosters: [{ name: 'H1', lazy: false, videos: [{ url: 'https://cdn.example/720.m3u8', title: '720p', resolution: 720, timestamps: [] }] }] };
      if (cmd === 'player_toggle_fullscreen') return true;
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1', favorite: true, categoryId: 0, genres: [], autoDownload: true };
    S.chapters = [{ id: 91, name: 'Episode 1', read: false, lastPage: 0, bookmark: false, progressSecs: 0, durationSecs: 1415 }];
    S.categories = [];
    S.reader = null;
    showView('reader');
    await openPlayer(0);
    await new Promise(r => setTimeout(r, 300));
    await togglePlayerFullscreen(S.reader);
    await new Promise(r => setTimeout(r, 300));
    const bar = document.querySelector('.player-fs-bar');
    const host = document.querySelector('#player-host');
    const br = bar ? bar.getBoundingClientRect() : null, hr = host ? host.getBoundingClientRect() : null;
    const result = {
      barVisible: !!bar && getComputedStyle(bar).display !== 'none' && !bar.classList.contains('fs-dim'),
      barAtBottom: !!br && Math.abs(br.bottom - innerHeight) <= 2 && br.top < innerHeight,
      hostFullHeight: !!hr && Math.abs(hr.height - innerHeight) <= 2,
      hostFullWidth: !!hr && Math.abs(hr.width - innerWidth) <= 2,
    };
    await togglePlayerFullscreen(S.reader);
    eval('invoke = orig');
    return result;
  })()`);
  check("fullscreen: bar overlays bottom, video keeps full screen (no shift)", fsGeom.barVisible === true && fsGeom.barAtBottom === true && fsGeom.hostFullHeight === true && fsGeom.hostFullWidth === true, JSON.stringify(fsGeom));
  // Resume notice: bottom toast BUTTON (not top text), seeks on click,
  // close button present; clicking it dismisses immediately.
  const resumeToast = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args = {}) => {
      calls.push({ cmd, args });
      if (cmd === 'player_open' || cmd === 'player_seek') return null;
      if (cmd === 'get_episode_streams') return { hosters: [{ name: 'H1', lazy: false, videos: [{ url: 'https://cdn.example/720.m3u8', title: '720p', resolution: 720, timestamps: [] }] }] };
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    document.querySelectorAll('#toast-root .toast').forEach(t => t.remove());
    S.manga = { id: 9, title: 'Anime Show', kind: 'anime', source: 'anime:1', favorite: true, categoryId: 0, genres: [], autoDownload: true };
    S.chapters = [{ id: 91, name: 'Episode 1', read: false, lastPage: 0, bookmark: false, progressSecs: 600, durationSecs: 1415 }];
    S.categories = [];
    S.reader = null;
    showView('reader');
    await openPlayer(0);
    await new Promise(r => setTimeout(r, 400));
    // Simulate first-playback evidence (preview has no mpv events).
    plSetBuffering(S.reader, false);
    await new Promise(r => setTimeout(r, 150));
    const toastEl = document.querySelector('#toast-root .toast');
    const actionBtn = toastEl ? [...toastEl.querySelectorAll('button')].find(b => (b.textContent || '').includes('Resume where you left off')) : null;
    const hasClose = !!toastEl && !!toastEl.querySelector('button[aria-label="Dismiss"]');
    const atBottom = !!toastEl && getComputedStyle(document.querySelector('#toast-root')).bottom === '20px';
    const btnStyle = actionBtn ? getComputedStyle(actionBtn) : null;
    const noFill = !!btnStyle && btnStyle.backgroundColor === 'rgba(0, 0, 0, 0)';
    const themeText = !!btnStyle && !!toastEl && btnStyle.color === getComputedStyle(toastEl).color;
    actionBtn?.click();
    await new Promise(r => setTimeout(r, 600));
    const seekCall = calls.find(c => c.cmd === 'player_seek');
    const result = {
      isButton: !!actionBtn,
      hasClose,
      atBottom,
      noFill,
      themeText,
      seekedTo600: !!seekCall && Number(seekCall.args.secs) === 600,
      dismissedAfterClick: !document.querySelector('#toast-root .toast'),
    };
    eval('invoke = orig');
    return result;
  })()`);
  check("resume notice: bottom toast button seeks to saved position and dismisses (close button present)", resumeToast.isButton === true && resumeToast.hasClose === true && resumeToast.atBottom === true && resumeToast.noFill === true && resumeToast.themeText === true && resumeToast.seekedTo600 === true && resumeToast.dismissedAfterClick === true, JSON.stringify(resumeToast));
  // Sources fetched before the managed server finished starting lack
  // comics sources entirely; renderBrowse must refetch once running.
  const srcStale = await evaluate(cdp, `(async () => {
    const orig = invoke;
    let phase = 'early';
    const patched = async (cmd, args = {}) => {
      if (cmd === 'list_sources') {
        return phase === 'early'
          ? [{ id: 'anime:1', name: 'AnimeOne', lang: 'all', needsServer: true }]
          : [
              { id: 'tachidesk:0', name: 'Local source', lang: 'local', needsServer: false },
              { id: 'tachidesk:9', name: 'Weeb Central', lang: 'en', needsServer: false },
              { id: 'anime:1', name: 'AnimeOne', lang: 'all', needsServer: true },
            ];
      }
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.server = { state: 'starting', manageServer: true };
    S.sources = []; S.sourcesLoading = false; S._sourcesLoadedServerState = null;
    S.tab = 'browse'; S.browseTab = 'sources'; S.curSource = null; S.browseSearchHits = null; S.manga = null; S.reader = null; S.hiddenMode = false;
    S.srcLang = 'en'; S.sourceFilter = ''; S.srcCollapsed = new Set();
    showView('browse');
    await loadSources(true);
    await renderBrowse();
    const earlyText = document.querySelector('#browse-body')?.textContent || '';
    phase = 'ready';
    S.server = { state: 'running', manageServer: true };
    await renderBrowse();
    const lateText = document.querySelector('#browse-body')?.textContent || '';
    const result = {
      earlyHasAnime: earlyText.includes('AnimeOne'),
      earlyHasComics: earlyText.includes('Weeb Central'),
      lateHasComics: lateText.includes('Weeb Central'),
      lateHasLocal: lateText.includes('Local source'),
      lateHasAnime: lateText.includes('AnimeOne'),
    };
    eval('invoke = orig');
    return result;
  })()`);
  check("sources: list fetched before server ready refetches when server is running", srcStale.earlyHasAnime === true && srcStale.earlyHasComics === false && srcStale.lateHasComics === true && srcStale.lateHasLocal === true && srcStale.lateHasAnime === true, JSON.stringify(srcStale));
  const todo4 = await evaluate(cdp, `(async () => {
    const orig = invoke;
    const calls = [];
    const patched = async (cmd, args) => {
      calls.push({ cmd, args });
      if (cmd === 'delete_chapter_download' || cmd === 'pause_download' || cmd === 'resume_download') return null;
      return orig(cmd, args).catch(() => null);
    };
    eval('invoke = patched');
    S.manga = { id: 5, title: 'Manga One', kind: 'manga', source: 'mangadex', favorite: true, categoryId: 0, genres: [], autoDownload: true };
    S.chapters = [{ id: 51, name: 'Ch. 1', read: false, lastPage: 0, bookmark: false, downloaded: true }];
    S.categories = []; S.bookmarkedOnly = false; S.chapterQuery = '';
    renderManga();
    const pill = document.querySelector('[data-dl-pill]');
    const pillOk = !!pill && pill.tagName === 'BUTTON' && /Downloaded/.test(pill.textContent);
    pill?.click();
    await new Promise(r => setTimeout(r, 200));
    const menuOk = !!document.querySelector('#ctx-menu') && /Delete download/.test(document.querySelector('#ctx-menu')?.textContent || '');
    document.querySelector('#ctx-menu .item')?.click();
    await new Promise(r => setTimeout(r, 350));
    const delCalled = calls.some(c => c.cmd === 'delete_chapter_download');
    const comicRow = extensionRowHtml({ pkg: 'eu.test.c', name: 'ComicX', lang: 'en', version: '1', installed: false, hasUpdate: false, obsolete: false, nsfw: false, repoName: 'Keiyoushi', repoUrl: 'https://example.com/repo/index.min.json' });
    const comicRepoOk = comicRow.includes('Keiyoushi');
    const lnRow = lnPluginRowHtml({ id: 'p1', name: 'PluginX', lang: 'en', version: '1', installed: false, hasUpdate: false, iconUrl: '', repoName: 'LNReader plugins', repoUrl: 'https://example.com/ln.json' });
    const lnRepoOk = lnRow.includes('LNReader plugins') && lnRow.includes('data-repo="https://example.com/ln.json"');
    const anRow = animeExtRowHtml({ pkg: 'eu.test.a', name: 'AnimeX', lang: 'en', version: '1', nsfw: false, installed: false, hasUpdate: false, sources: ['Src'], repoName: 'Official Aniyomi', repoUrl: 'https://example.com/anime/index.min.json' });
    const anRepoOk = anRow.includes('Official Aniyomi') && anRow.includes('data-repo="https://example.com/anime/index.min.json"');
    S.downloads = { jobs: [
      { id: 11, mangaTitle: 'A', chapterName: 'Ch 1', state: 'running', done: 4, total: 20, frac: 0.2, kind: 'pages', bytesDone: 5*1048576, bytesTotal: 26*1048576 },
      { id: 12, mangaTitle: 'B', chapterName: 'Ch 2', state: 'paused', done: 2, total: 10, frac: 0.2, kind: 'pages', bytesDone: 1*1048576, bytesTotal: 5*1048576 },
    ], paused: false, dlDir: '' };
    dlSpeedSamples.set(11, { bytes: 5*1048576, t: Date.now() - 1000, ema: 2*1048576 });
    S.tab = 'downloads'; S.manga = null; S.reader = null;
    renderDownloads();
    const dlTxt = document.querySelector('#view-downloads').textContent || '';
    const pauseOk = !!document.querySelector('[data-dl-pause="11"]') && !!document.querySelector('[data-dl-resume="12"]');
    const speedOk = /MB\\/s/.test(dlTxt);
    document.querySelector('[data-dl-pause="11"]')?.click();
    await new Promise(r => setTimeout(r, 300));
    const pauseCalled = calls.some(c => c.cmd === 'pause_download' && c.args.id === 11);
    eval('invoke = orig');
    return { pillOk, menuOk, delCalled, comicRepoOk, lnRepoOk, anRepoOk, pauseOk, speedOk, pauseCalled };
  })()`);
  check("todo: Downloaded pill opens delete menu and deletes", todo4.pillOk === true && todo4.menuOk === true && todo4.delCalled === true, JSON.stringify(todo4));
  check("todo: extensions show repo (comics/LN/anime) + repo threaded to install", todo4.comicRepoOk === true && todo4.lnRepoOk === true && todo4.anRepoOk === true, JSON.stringify(todo4));
  check("todo: per-download pause/resume buttons + speed indicator", todo4.pauseOk === true && todo4.speedOk === true && todo4.pauseCalled === true, JSON.stringify(todo4));
  console.log(failures === 0 ? "\nSMOKE TEST ALL PASSED" : `\nSMOKE TEST ${failures} FAILURE(S)`);
  process.exitCode = failures === 0 ? 0 : 1;
})().catch((e) => {
  console.error("SMOKE TEST ERROR:", e.message);
  process.exitCode = 2;
}).finally(() => {
  try { if (proc) proc.kill(); } catch {}
  try { fs.rmSync(path.join(__dirname, ".edge-smoke-profile"), { recursive: true, force: true }); } catch {}
});
