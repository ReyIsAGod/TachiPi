"use strict";
/* TachiPi frontend — vanilla JS over Tauri commands. No framework, no bundler. */

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];
const ESC_MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ESC_MAP[c]);
/* No native autofill/history dropdowns anywhere in the app: WebView2
   remembers every typed value per input name and pops its suggestions
   back up when the field is clicked ("previous searches showing up" in
   source/library search boxes). Suppress it on every input present now
   and on every input rendered later (all views are innerHTML). */
function suppressInputHistory(root = document) {
  root.querySelectorAll("input, textarea").forEach((el) => {
    el.setAttribute("autocomplete", "off");
    el.setAttribute("autocorrect", "off");
    el.setAttribute("autocapitalize", "off");
    el.setAttribute("spellcheck", "false");
  });
}
document.addEventListener("DOMContentLoaded", () => {
  suppressInputHistory();
  new MutationObserver((muts) => {
    for (const m of muts) for (const n of m.addedNodes) {
      if (n.nodeType !== 1) continue;
      if (n.tagName === "INPUT" || n.tagName === "TEXTAREA") {
        n.setAttribute("autocomplete", "off"); n.setAttribute("autocorrect", "off");
        n.setAttribute("autocapitalize", "off"); n.setAttribute("spellcheck", "false");
      } else if (!(n.closest && n.closest("#lib-body, #m-chapters, #dl-body"))) suppressInputHistory(n);
    }
  }).observe(document.documentElement, { childList: true, subtree: true });
});
/* Sources report English inconsistently ("en", "En", "english", "English"):
   fold every spelling into one canonical "english" so the Sources language
   filter has a single English entry matching all of them. */
const canonicalLang = (lang) => {
  const l = String(lang || "").trim().toLowerCase();
  if (l === "en" || l === "english" || l === "eng") return "english";
  return l;
};
const langLabel = (lang) => (canonicalLang(lang) === "english" ? "English" : (lang || "").toUpperCase());
const fmtDate = (ts) => {
  if (!ts || ts <= 0) return "";
  const d = new Date(ts * 1000);
  const p = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
};

/* ---- keybinds ----
   One persisted JSON object (`keybinds` setting). A binding is
   { key, ctrl, alt, meta } with the event's `key` lowercased (Shift is
   implied by an uppercase char, so it is not stored). Empty key = unbound.
   `null` chapter binds mean "advance automatically at the chapter edge". */
const KEYBIND_ACTIONS = [
  { id: "focusSearch", label: "Focus search", hint: "Focus the search box on the current screen (pressing again while it's focused clears it)." },
  { id: "toggleSidebar", label: "Toggle sidebar", hint: "Collapse / expand the sidebar (or the icon rail)." },
  { id: "tabLibrary", label: "Go to Library", hint: "Switch to the Library tab." },
  { id: "tabRecents", label: "Go to Recents", hint: "Switch to the Recents tab." },
  { id: "tabBrowse", label: "Go to Browse", hint: "Switch to the Browse tab." },
  { id: "tabDownloads", label: "Go to Downloads", hint: "Switch to the Downloads tab." },
  { id: "tabStats", label: "Go to Stats", hint: "Switch to the Stats tab." },
  { id: "nextPage", label: "Next page", hint: "Reader: turn to the next page (respects right-to-left). Space / PageDown / ArrowDown also advance. In two-page mode, Ctrl+←/→ flip a whole spread and ←/→ flip one page." },
  { id: "prevPage", label: "Previous page", hint: "Reader: turn to the previous page. PageUp / ArrowUp also go back. In two-page mode, Ctrl+←/→ flip a whole spread and ←/→ flip one page." },
  { id: "nextChapter", label: "Next chapter", hint: "Reader: jump to the next chapter. Leave unbound to advance automatically at the end of a chapter." },
  { id: "prevChapter", label: "Previous chapter", hint: "Reader: jump to the previous chapter. Leave unbound to go back automatically at the start of a chapter." },
  { id: "bookmarkChapter", label: "Bookmark chapter", hint: "Toggle the bookmark on the chapter being read." },
  { id: "addToLibrary", label: "Add to library", hint: "On a series page: add to your library (or open the library menu when already added)." },
  { id: "toggleHide", label: "Hide / unhide series", hint: "On a series page: hide it in the locked Hidden section, or unhide it." },
];
const KEYBIND_TAB_ORDER = ["library", "recents", "browse", "downloads", "stats"];
const DEFAULT_KEYBINDS = {
  // Search is a normal remappable bind (Ctrl+F default, listed in
  // Settings keybinds). "/" no longer focuses search: with power-user
  // features on it opens the command bar instead (see openCommandBar).
  focusSearch: { key: "f", ctrl: true, alt: false, meta: false },
  toggleSidebar: { key: "b", ctrl: true, alt: false, meta: false },
  tabLibrary: { key: "1", ctrl: false, alt: false, meta: false },
  tabRecents: { key: "2", ctrl: false, alt: false, meta: false },
  tabBrowse: { key: "3", ctrl: false, alt: false, meta: false },
  tabDownloads: { key: "4", ctrl: false, alt: false, meta: false },
  tabStats: { key: "5", ctrl: false, alt: false, meta: false },
  nextPage: { key: "arrowright", ctrl: false, alt: false, meta: false },
  prevPage: { key: "arrowleft", ctrl: false, alt: false, meta: false },
  nextChapter: null,
  prevChapter: null,
  bookmarkChapter: { key: "b", ctrl: false, alt: false, meta: false },
  addToLibrary: { key: "l", ctrl: true, alt: false, meta: false },
  toggleHide: { key: "h", ctrl: true, alt: false, meta: false },
};
const KEYBIND_SETTING_KEY = "keybinds";
let keybinds = JSON.parse(JSON.stringify(DEFAULT_KEYBINDS));
function normalizeKeyName(key) {
  if (key === " ") return "space";
  if (key === "Esc") return "escape";
  return String(key || "").toLowerCase();
}
const IS_MAC = /Mac/.test((typeof navigator !== "undefined" && navigator.userAgent) || "");
// macOS: Cmd is the Ctrl-equivalent chord everywhere else, so the Ctrl
// defaults (Ctrl+B/L/H) must fire on Cmd+B/L/H out of the box, and a
// Cmd-rebound bind must keep working. Normalized at capture/compare
// time only (meta -> ctrl when meta is the sole primary modifier);
// stored/serialized binds keep their shape.
function normBindMods(b) {
  if (!b) return b;
  return IS_MAC && b.meta && !b.ctrl ? { ...b, ctrl: true, meta: false } : b;
}
function bindingFromEvent(e) {
  const key = normalizeKeyName(e.key);
  if (!key || ["control", "shift", "alt", "meta", "capslock", "numlock", "scrolllock"].includes(key)) return null;
  return normBindMods({ key, ctrl: !!e.ctrlKey, alt: !!e.altKey, meta: !!e.metaKey });
}
function bindingEqual(a, b) {
  if (!a || !b) return false;
  a = normBindMods(a); b = normBindMods(b);
  return a.key === b.key && !!a.ctrl === !!b.ctrl && !!a.alt === !!b.alt && !!a.meta === !!b.meta;
}
function formatBinding(b) {
  if (!b || !b.key) return "(none)";
  const names = { arrowleft: "←", arrowright: "→", arrowup: "↑", arrowdown: "↓", escape: "Esc", space: "Space", pageup: "PgUp", pagedown: "PgDn", home: "Home", end: "End", delete: "Del", backspace: "Backspace", tab: "Tab", enter: "Enter" };
  const parts = [];
  if (b.ctrl) parts.push(IS_MAC ? "⌘" : "Ctrl");
  if (b.alt) parts.push("Alt");
  if (b.meta) parts.push("⌘");
  parts.push(names[b.key] || (b.key.length === 1 ? b.key.toUpperCase() : b.key));
  return parts.join("+");
}
const KEYBIND_RESERVED_LABELS = {
  "ctrl+w": "Close window/tab", "ctrl+q": "Quit", "ctrl+n": "New window",
  "ctrl+t": "New tab", "alt+f4": "Close window", "alt+tab": "Switch windows",
  "ctrl+alt+delete": "Task Manager / security screen", "meta+l": "Lock screen",
  "ctrl+alt+t": "Terminal", "alt+space": "Window menu",
};
// macOS-reserved chords (Cmd+Q/W/H/Tab/Space are taken by the OS there;
// without these a mac user could bind them thinking they are free).
if (IS_MAC) Object.assign(KEYBIND_RESERVED_LABELS, {
  "meta+q": "Quit app", "meta+w": "Close window", "meta+h": "Hide app",
  "meta+tab": "Switch apps", "meta+space": "Spotlight",
});
function bindingComboId(b) {
  b = normBindMods(b);
  return `${b.ctrl ? "ctrl+" : ""}${b.alt ? "alt+" : ""}${b.meta ? "meta+" : ""}${b.key}`;
}
function keybindConflict(candidate, actionId) {
  if (!candidate) return null;
  for (const a of KEYBIND_ACTIONS) {
    if (a.id === actionId) continue;
    if (bindingEqual(candidate, keybinds[a.id])) return a.label;
  }
  // Check both the normalized combo (Cmd→Ctrl on macOS, so Cmd+W hits
  // the ctrl+w entry) and the raw one (so Cmd+Tab/Space hit the
  // macOS-specific entries that normalization would otherwise mask).
  const rawId = `${candidate.ctrl ? "ctrl+" : ""}${candidate.alt ? "alt+" : ""}${candidate.meta ? "meta+" : ""}${candidate.key}`;
  const label = KEYBIND_RESERVED_LABELS[bindingComboId(candidate)] || KEYBIND_RESERVED_LABELS[rawId];
  return label ? `reserved (${label})` : null;
}
function sanitizeKeybinds(raw) {
  const out = JSON.parse(JSON.stringify(DEFAULT_KEYBINDS));
  if (!raw || typeof raw !== "object") return out;
  for (const a of KEYBIND_ACTIONS) {
    const v = raw[a.id];
    if (v === null) { out[a.id] = null; continue; }
    if (v && typeof v.key === "string" && v.key) {
      const b = normBindMods({ key: normalizeKeyName(v.key), ctrl: !!v.ctrl, alt: !!v.alt, meta: !!v.meta });
      out[a.id] = KEYBIND_ACTIONS.some((x) => x.id !== a.id && bindingEqual(b, x.id in out ? out[x.id] : DEFAULT_KEYBINDS[x.id])) ? DEFAULT_KEYBINDS[a.id] : b;
    } else if (v && typeof v.key === "string") {
      out[a.id] = { key: "", ctrl: false, alt: false, meta: false };
    }
  }
  const seen = new Set();
  for (const a of KEYBIND_ACTIONS) {
    const b = out[a.id];
    if (!b || !b.key) continue;
    const id = bindingComboId(b);
    if (seen.has(id)) out[a.id] = JSON.parse(JSON.stringify(DEFAULT_KEYBINDS[a.id]));
    else seen.add(id);
  }
  return out;
}
async function persistKeybinds() {
  await invoke("set_setting", { key: KEYBIND_SETTING_KEY, value: JSON.stringify(keybinds) }).catch(() => {});
  if (S.settings) S.settings.keybinds = keybinds;
}
function keybindMatches(e, actionId) {
  const b = keybinds[actionId];
  if (!b || !b.key) return false;
  return bindingEqual(bindingFromEvent(e), b);
}
function isTypingTarget(e) {
  const t = e.target;
  return !!t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT" || t.isContentEditable);
}
function searchFieldsInDom() {
  return ["#lib-q", "#browse-global-q", "#src-filter", "#ext-filter", "#listing-q", "#m-ch-q", "#global-q", "#set-search", "#hd-q"]
    .map((sel) => $(sel)).filter(Boolean);
}
function isVisibleField(el) {
  return !!el && el.getClientRects().length > 0;
}
/* The search box belonging to the screen the user is actually looking at.
   Every view stays in the DOM (inactive ones are display:none), so picking
   the first match anywhere used to focus an invisible field from another
   tab — "/" looked dead in Sources/Extensions (Todo.md). Prefer the
   current pane's own field; fall back to any visible field. */
function searchFieldForCurrentScreen() {
  const visible = searchFieldsInDom().filter(isVisibleField);
  if (!visible.length) return null;
  if (document.querySelector("#modal-backdrop")) {
    return visible.find((el) => el.id === "global-q") || null;
  }
  const activeView = $(".view.active");
  const viewId = activeView ? activeView.id : "";
  const byId = (id) => visible.find((el) => el.id === id) || null;
  if (viewId === "view-browse") {
    if (S.curSource) return byId("listing-q");
    return (S.browseTab === "extensions" ? byId("ext-filter") : byId("src-filter"))
      || byId("browse-global-q") || visible[0];
  }
  const paneField = {
    "view-library": "lib-q",
    "view-manga": "m-ch-q",
    "view-settings": "set-search",
    "view-hidden": "hd-q",
  }[viewId];
  return (paneField ? byId(paneField) : null) || visible[0];
}
function focusSearch() {
  const active = searchFieldsInDom().find((el) => document.activeElement === el);
  if (active) {
    if (active.value) {
      active.value = "";
      active.dispatchEvent(new Event("input", { bubbles: true }));
      if (active.id === "lib-q") S.libQuery = "";
    }
    return;
  }
  const el = searchFieldForCurrentScreen();
  if (el) { el.focus(); el.select?.(); return; }
  if (S.tab === "browse" && !S.reader) openGlobalSearch("");
}

/* ---- command bar (power-user only, off by default) ----
   "/" opens a centred, search-like bar (Settings -> Advanced -> Power
   user features). Commands are plain in-app actions; typing filters by
   label/hint/keywords, Up/Down + Enter (or a click) runs one. */
function powerUserFeaturesEnabled() {
  return !!(S.settings || S.meta)?.powerUserFeatures;
}
/* App-update command: check, then install immediately (no extra click).
   Shows progress while downloading; the backend relaunches/exits the app
   after install where the platform supports it. */
async function checkForAppUpdate() {
  if (S._installingUpdate) { toast("Update is already installing\u2026"); return; }
  const back = openModal("App update", `<div id="cmd-update-host"><span class="spin-row"><span class="spinner"></span> Checking GitHub\u2026</span></div>`, [], icon("update"));
  const host = $("#cmd-update-host", back);
  try {
    const rel = await invoke("check_for_updates");
    if (!rel) {
      S.updateAvailable = null;
      host.innerHTML = `<p class="muted">You're up to date (TachiPi ${esc(S.meta?.version || "")}).</p>`;
      return;
    }
    S.updateAvailable = rel;
    const hasAsset = rel.hasAsset !== false && !!rel.assetName;
    if (!hasAsset) {
      // No auto-installable asset for this platform: show release notes.
      renderUpdateBanner(host, rel);
      return;
    }
    S._installingUpdate = true;
    host.innerHTML = `<div class="banner" style="margin-top:4px"><div class="banner-ic">${icon("update")}</div>
      <div class="grow"><strong>Installing TachiPi ${esc(rel.version)}\u2026</strong>
      <div class="subtitle" id="updates-prog-text">Downloading the installer from GitHub\u2026</div></div></div>
      <div id="updates-prog-wrap" style="margin-top:10px"><div class="progress" style="max-width:420px"><div id="updates-prog" style="width:0%"></div></div></div>`;
    const msg = await invoke("download_and_install_update");
    const txt = $("#updates-prog-text", host);
    if (txt) txt.textContent = msg || "Installing\u2026 TachiPi will restart when the installer finishes.";
    toast(msg || "Installing update\u2026");
    // The backend exits/relaunches on success when it can; on fallback
    // paths (e.g. opened DMG/.deb manually) it returns without exiting,
    // so allow a retry.
    S._installingUpdate = false;
  } catch (e) {
    S._installingUpdate = false;
    host.innerHTML = `<p style="color:var(--bad)">Update failed: ${esc(e)}</p>`;
    toast(String(e), { err: true });
  }
}
function commandBarCommands() {
  const cmds = [
    ...Object.entries(TABS).filter(([tab]) => tab !== "hidden" || powerUserFeaturesEnabled()).map(([tab, t]) => ({
      id: `go-${tab}`, label: `Go to ${t.label}`, hint: "Navigation",
      keywords: "open switch tab screen", iconHtml: navIcon(tab, false),
      run: () => gotoTab(tab),
    })),
    { id: "focus-search", label: "Focus search", hint: formatBinding(keybinds.focusSearch), keywords: "find search box", iconHtml: icon("search"), run: () => focusSearch() },
    { id: "global-search", label: "Global search", hint: "Search all sources", keywords: "find series everywhere", iconHtml: icon("public"), run: () => openGlobalSearch("") },
    { id: "toggle-sidebar", label: S.collapsed ? "Expand sidebar" : "Collapse sidebar", hint: formatBinding(keybinds.toggleSidebar), keywords: "toggle collapse expand rail icon sidebar", iconHtml: icon("dragHandle"), run: () => setCollapsed(!S.collapsed) },
    {
      id: "update-app", label: "Update app", hint: "Check for and install a new TachiPi release", keywords: "upgrade download install version release restart", aliases: ["u", "update"], iconHtml: icon("update"),
      run: () => checkForAppUpdate(),
    },
    {
      id: "update-library", label: "Update library", hint: "Fetch new chapters/episodes", keywords: "refresh check updates", iconHtml: icon("refresh"),
      run: async () => {
        if (S.updating) return;
        S.updating = true;
        const kind = S.tab === "library" && !S.manga ? S.libKind : null;
        try { toast(await invoke("update_library", { hiddenScope: !!S.hiddenMode, kind })); } catch (e) { toast(String(e), { err: true }); }
        S.updating = false;
        if (S.tab === "library" && !S.manga) renderLibrary();
      },
    },
    {
      id: "refresh-meta", label: "Refresh metadata & covers", hint: "Advanced maintenance", keywords: "refetch covers prune cache", iconHtml: icon("refresh"),
      run: async () => {
        S.importing = true; updateImportProgressUi();
        try { toast(await invoke("refresh_library_meta", { hiddenScope: !!S.hiddenMode })); } catch (e) { toast(String(e), { err: true }); }
        S.importing = false; updateImportProgressUi();
      },
    },
    { id: "close-app", label: "Close app", hint: "Quit TachiPi", keywords: "quit exit window", aliases: ["close"], iconHtml: icon("close"), run: () => $("#win-close")?.click() },
    { id: "show-commands", label: "Show commands", hint: "List every command", keywords: "help list all", aliases: ["c", "commands"], iconHtml: icon("search"), keepOpen: true },
  ];
  // The sidebar foot only carries the theme toggle in the built-in
  // Default scheme, so the command follows the same rule.
  const themeBtn = $("#theme-toggle");
  if (themeBtn) {
    const toDark = resolvedTheme(S.settings?.theme || S.meta?.theme || "default") === "light";
    cmds.push({ id: "toggle-theme", label: toDark ? "Switch to dark mode" : "Switch to light mode", hint: "Appearance", keywords: "dark light colour color theme", iconHtml: icon("brightness6"), run: () => themeBtn.click() });
  }
  // Hidden has no sidebar entry and no search/titlebar shortcut any more:
  // typing "h" or "hidden" in the command bar is the way in, so those
  // exact queries must surface it first (see applyQuery).
  const hiddenCmd = cmds.find((c) => c.id === "go-hidden");
  if (hiddenCmd) {
    hiddenCmd.aliases = ["h", "hidden"];
    // Already inside Hidden: "h"/"hidden" locks the section and returns
    // to the regular view instead of re-entering it.
    if (S.hiddenMode) {
      hiddenCmd.label = "Lock Hidden & exit";
      hiddenCmd.run = () => exitHiddenMode();
    }
  }
  return cmds;
}
function openCommandBar() {
  if (!powerUserFeaturesEnabled()) return;
  const cmds = commandBarCommands();
  // A text box: Enter runs the best match for what was typed. "c" or
  // "commands" drops a small list of every command under it.
  const back = openModal(null, `
    <div class="cmd-bar">
      <label class="search-box cmd-search">${icon("search")}<input type="search" id="cmd-q" placeholder="Type a command." aria-label="Command"></label>
      <div class="menu cmd-list" id="cmd-list" hidden></div>
    </div>`, []);
  const input = $("#cmd-q", back);
  function runCommand(cmd) {
    if (!cmd) return;
    if (cmd.keepOpen) { showCommands(); return; }
    closeModal();
    Promise.resolve().then(() => cmd.run()).catch(() => {});
  }
  const list = $("#cmd-list", back);
  function showCommands() {
    const shown = cmds.filter((c) => !c.keepOpen);
    list.innerHTML = shown.map((c, i) => `<button type="button" class="item" data-i="${i}">${c.iconHtml || ""}<span>${esc(c.label)}</span>${c.aliases?.length ? `<span class="cmd-alias">${esc(c.aliases.map((a) => `/${a}`).join(" "))}</span>` : ""}</button>`).join("");
    list.hidden = false;
    list.onclick = (e) => {
      const row = e.target.closest("[data-i]");
      if (row) runCommand(shown[+row.dataset.i]);
    };
    input.value = "";
  }
  input.addEventListener("input", () => { if (input.value) list.hidden = true; });
  // Resolve the typed text to the single best command: an exact alias
  // ("u", "h", "c", "update", ...) wins outright; otherwise every token
  // must word-prefix-match the command, scored by label hits first.
  function resolveCommand() {
    const raw = input.value.trim().toLowerCase().replace(/^\/+/, "");
    if (!raw) return null;
    const exact = cmds.find((c) => (c.aliases || []).includes(raw));
    if (exact) return exact;
    const toks = raw.split(/\s+/).filter(Boolean);
    let best = null, bestScore = 0;
    for (const c of cmds) {
      const labelWords = c.label.toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
      const otherWords = `${c.hint} ${c.keywords || ""} ${(c.aliases || []).join(" ")}`.toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
      let score = 0, ok = true;
      for (const t of toks) {
        if (labelWords.some((w) => w.startsWith(t))) score += 3;
        else if (otherWords.some((w) => w.startsWith(t))) score += 1;
        else { ok = false; break; }
      }
      if (ok && score > bestScore) { best = c; bestScore = score; }
    }
    return best;
  }
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      runCommand(resolveCommand());
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeModal();
    }
  });
  input.focus();
  input.select?.();
}
let capturingKeybind = null;
const debounce = (fn, ms = 220) => { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; };
/* Bind a handler at most once per (element, event, key): watcher ticks re-run
   binders on persistent roots, and stacked handlers would fire N times. */
function bindOnce(el, event, handler, key) {
  if (!el || !key) return;
  const seen = (el.dataset.bindOnceKeys || "").split(",").filter(Boolean);
  const tag = `${event}:${key}`;
  if (seen.includes(tag)) return;
  el.addEventListener(event, handler);
  el.dataset.bindOnceKeys = [...seen, tag].join(",");
}

/* ---- Tauri bridge (falls back to a stub for plain-browser previews) ---- */
const inTauri = () => !!window.__TAURI__;
async function invoke(cmd, args = {}) {
  if (inTauri()) {
    const r = await window.__TAURI__.core.invoke(cmd, args);
    // Any library-affecting mutation invalidates the frontend library
    // cache (see refreshLibraryData) so the next render refetches —
    // plain navigation/rendering then reuses the cache and is instant.
    if (typeof LIB_INVALIDATING_CMDS !== "undefined" && LIB_INVALIDATING_CMDS.has(cmd)) S._libValid = false;
    return r;
  }
  if (location.protocol.startsWith("http")) console.warn("[preview] invoke", cmd, args);
  return undefined;
}
async function listen(event, fn) {
  if (!inTauri()) return () => {};
  return window.__TAURI__.event.listen(event, (e) => fn(e.payload));
}
const _imgUrlCache = new Map();
// Webtoon page aspect ratios (page URL -> "w / h"), learned on first load
// so re-rendered chapters reserve each image's height up front instead
// of the column jumping around as lazy images arrive.
const _pageAspect = new Map();
const imgUrl = (url) => {
  if (!url) return "";
  const base = S.meta?.imageBase;
  const key = `${base || ""}\u0001${url}`;
  let out = _imgUrlCache.get(key);
  if (!out) {
    out = base ? `${base}/img/${encodeURIComponent(url)}` : `tachipi://img/${encodeURIComponent(url)}`;
    if (_imgUrlCache.size > 4096) _imgUrlCache.clear();
    _imgUrlCache.set(key, out);
  }
  return out;
};
const coverImg = (url, title) =>
  url
    ? `<img class="cover" loading="lazy" src="${esc(imgUrl(url))}" alt="${esc(title)}">`
    : `<div class="cover-fallback">${bookPlaceholder("ic ic-faint")}</div>`;

/* ---- global state ---- */
const S = {
  tab: "library",
  meta: null,
  collapsed: false,
  navOrder: [],
  navHidden: new Set(),
  library: [],
  categories: [],
  libQuery: "",
  libCat: 0,
  libKind: "manga",
  libSearchField: "title",
  sort: "title",
  sortAsc: true,
  onlyUnread: false,
  updating: false,
  importing: false,
  importProgress: null,
  updateAvailable: null,
  history: [],
  recents: [],
  sources: [],
  sourcesLoading: false,
  sourceFilter: "",
  pinnedSources: new Set(),
  onlyPinnedSearch: false,
  sourcesHideInLibrary: false,
  browseSearchQuery: "",
  browseSearchHits: null,
  browseSearching: false,
  srcLang: "en",
  browseTab: "sources",
  browseScroll: { sources: 0, extensions: 0 },
  curSource: null,
  browseMode: "popular",
  browseQuery: "",
  browsePage: 1,
  browseResults: [],
  browseHasNext: false,
  browseLoading: false,
  browseErr: null,
  exts: [],
  extsLoading: false,
  extFilter: "",
  // Extensions tab opens with every kind group collapsed and loads each
  // group's data lazily on first expand (see loadExtGroup) — opening the
  // tab no longer awaits comics+LN+anime fetches before rendering.
  extCollapsed: new Set(["comics", "novels", "anime"]),
  extLoaded: { comics: false, novels: false, anime: false },
  extBusy: new Set(),
  stores: [],
  server: null,
  lnServer: null,
  lnRepos: [],
  lnPlugins: [],
  lnPluginsLoading: false,
  lnBusy: new Set(),
  animeRepos: [],
  animeExts: [],
  animeExtsLoading: false,
  animeBusy: new Set(),
  engine: null,
  player: null,
  downloads: { jobs: [], paused: false, dlDir: "" },
  settings: null,
  hiddenUnlocked: false,
  hiddenHasPin: null,
  hiddenItems: [],
  // True while the user is INSIDE the Hidden section: the same tabs
  // (Library / Recents / Browse / Downloads) then render the Hidden
  // partition — its own library, shelves, sources, extensions and
  // downloads folder. Settings/theme stay shared with the main app.
  hiddenMode: false,
  manga: null,
  chapters: [],
  mangaLoading: false,
  genresExpanded: false,
  bookmarkedOnly: false,
  chapterQuery: "",
  chapterAsc: false, // series-page chapter/episode order (stored newest-first = desc)
  // Per-series persisted Asc/Desc: { [mangaId]: "asc" | "desc" } (Todo.md).
  // Explicit strings — Desc must be distinguishable from "never toggled",
  // and the legacy { id: true } form still reads as Asc.
  chapterSorts: {},
  _chapterSortsLoaded: false, // true once app_meta/get_settings restored them
  _chapterSortsDirty: false, // user toggled during boot, before settings settled
  srcCollapsed: new Set(), // Sources tab kind groups (comics/novels/anime)
  _sortRestored: false,
  reader: null,
  undoRemove: null,
  customColors: { primary: "#141414", secondary: "#a3a3a3", tertiary: "#d4af37", iconVariant: "light" },
  defaultThemeMode: "dark",
  settingsQuery: "",
  settingsSection: "",
  _settingsScrollBound: false,
};

/* Minimal monochrome nav icons (hand-drawn 24x24 SVGs, no icon library):
   each glyph is drawn twice — a thin white outline for the unselected state
   and a solid white fill for the selected state (.nav-item.active). */
const NAV_ICON_PATHS = {
  // Library: stacked books (Material "library_books").
  library: {
    outline: '<path d="M4 6H2v14c0 1.1.9 2 2 2h14v-2H4V6zm16-4H8c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm0 14H8V4h12v12zM10 9h8v2h-8zm0 3h4v2h-4zm0-6h8v2h-8z"/>',
    fill: '<path d="M4 6H2v14c0 1.1.9 2 2 2h14v-2H4V6zm16-4H8c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-1 9H9V9h10v2zm-4 4H9v-2h6v2zm4-8H9V5h10v2z"/>',
  },
  // Recents: clock (Material "schedule").
  recents: {
    outline: '<path d="M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8zm.5-13H11v6l5.25 3.15.75-1.23-4.5-2.67z"/>',
    fill: '<path d="M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8z"/><path d="M12.5 7H11v6l5.25 3.15.75-1.23-4.5-2.67z"/>',
  },
  // History: counter-clockwise arrow around a clock (Material "history").
  history: {
    outline: '<path d="M13 3a9 9 0 0 0-9 9H1l3.89 3.89.07.14L9 12H6c0-3.87 3.13-7 7-7s7 3.13 7 7-3.13 7-7 7c-1.93 0-3.68-.79-4.94-2.06l-1.42 1.42A8.954 8.954 0 0 0 13 21a9 9 0 0 0 0-18zm-1 5v5l4.25 2.52.77-1.28-3.52-2.09V8z"/>',
    fill: '<path d="M13 3a9 9 0 0 0-9 9H1l3.89 3.89.07.14L9 12H6c0-3.87 3.13-7 7-7s7 3.13 7 7-3.13 7-7 7c-1.93 0-3.68-.79-4.94-2.06l-1.42 1.42A8.954 8.954 0 0 0 13 21a9 9 0 0 0 0-18zm-1 5v5l4.28 2.54.72-1.21-3.5-2.08V8H12z"/>',
  },
  // Browse: compass (Material "explore").
  browse: {
    outline: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm0 18c-4.41 0-8-3.59-8-8s3.59-8 8-8 8 3.59 8 8-3.59 8-8 8zm-5.5-2.5 7.51-3.49L17.5 6.5 9.99 9.99 6.5 17.5zm5.5-6.6c.61 0 1.1.49 1.1 1.1s.49 1.1 1.1 1.1c.61 0 1.1-.49 1.1-1.1s-.49-1.1-1.1-1.1z"/>',
    fill: '<path d="M12 10.9c-.61 0-1.1.49-1.1 1.1s.49 1.1 1.1 1.1c.61 0 1.1-.49 1.1-1.1s-.49-1.1-1.1-1.1zM12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm2.19 12.19L6 18l3.81-8.19L18 6l-3.81 8.19z"/>',
  },
  // Downloads: down arrow over a base line (Material "download").
  downloads: {
    outline: '<path d="M19 9h-4V3H9v6H5l7 7 7-7zm-8 2V5h2v6h1.17L12 13.17 9.83 11H11zm-6 7h14v2H5z"/>',
    fill: '<path d="M5 20h14v-2H5v2zM19 9h-4V3H9v6H5l7 7 7-7z"/>',
  },
  // Stats: bar chart (Material "bar_chart"; single-weight glyph, used for both states).
  stats: {
    outline: '<path d="M4 9h4v11H4zm12 4h4v7h-4zm-6-9h4v16h-4z"/>',
    fill: '<path d="M4 9h4v11H4zm12 4h4v7h-4zm-6-9h4v16h-4z"/>',
  },
  // Hidden: padlock (Material "lock").
  hidden: {
    outline: '<path d="M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zM9 6c0-1.66 1.34-3 3-3s3 1.34 3 3v2H9V6zm9 14H6V10h12v10zm-6-3c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2-2 2z"/>',
    fill: '<path d="M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z"/>',
  },
  // Settings: cog (Material "settings").
  settings: {
    outline: '<path d="M19.43 12.98c.04-.32.07-.64.07-.98 0-.34-.03-.66-.07-.98l2.11-1.65c.19-.15.24-.42.12-.64l-2-3.46a.5.5 0 0 0-.61-.22l-2.49 1c-.52-.4-1.08-.73-1.69-.98l-.38-2.65A.488.488 0 0 0 14 2h-4c-.25 0-.46.18-.49.42l-.38 2.65c-.61.25-1.17.59-1.69.98l-2.49-1a.566.566 0 0 0-.18-.03c-.17 0-.34.09-.43.25l-2 3.46c-.13.22-.07.49.12.64l2.11 1.65c-.04.32-.07.65-.07.98 0 .33.03.66.07.98l-2.11 1.65c-.19.15-.24.42-.12.64l2 3.46a.5.5 0 0 0 .61.22l2.49-1c.52.4 1.08.73 1.69.98l.38 2.65c.03.24.24.42.49.42h4c.25 0 .46-.18.49-.42l.38-2.65c.61-.25 1.17-.59 1.69-.98l2.49 1c.06.02.12.03.18.03.17 0 .34-.09.43-.25l2-3.46c.12-.22.07-.49-.12-.64l-2.11-1.65zm-1.98-1.71c.04.31.05.52.05.73 0 .21-.02.43-.05.73l-.14 1.13.89.7 1.08.84-.7 1.21-1.27-.51-1.04-.42-.9.68c-.43.32-.84.56-1.25.73l-1.06.43-.16 1.13-.2 1.35h-1.4l-.19-1.35-.16-1.13-1.06-.43c-.43-.18-.83-.41-1.23-.71l-.91-.7-1.06.43-1.27.51-.7-1.21 1.08-.84.89-.7-.14-1.13c-.03-.31-.05-.54-.05-.74s.02-.43.05-.73l.14-1.13-.89-.7-1.08-.84.7-1.21 1.27.51 1.04.42.9-.68c.43-.32.84-.56 1.25-.73l1.06-.43.16-1.13.2-1.35h1.39l.19 1.35.16 1.13 1.06.43c.43.18.83.41 1.23.71l.91.7 1.06-.43 1.27-.51.7 1.21-1.07.85-.89.7.14 1.13zM12 8c-2.21 0-4 1.79-4 4s1.79 4 4 4 4-1.79 4-4-1.79-4-4-4zm0 6c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2z"/>',
    fill: '<path d="M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.488.488 0 0 0-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54a.484.484 0 0 0-.48-.41h-3.84c-.24 0-.43.17-.47.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96c-.22-.08-.47 0-.59.22L2.74 8.87c-.12.21-.08.47.12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.47-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32c.12-.22.07-.47-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z"/>',
  },
};
function navIcon(key, filled, cls = "nav-svg") {
  const p = NAV_ICON_PATHS[key];
  if (!p) return "";
  return `<svg class="${cls}" viewBox="0 0 24 24" aria-hidden="true">${filled ? p.fill : p.outline}</svg>`;
}
const TABS = {
  library: { label: "Library" },
  recents: { label: "Recents" },
  browse: { label: "Browse" },
  downloads: { label: "Downloads" },
  stats: { label: "Stats" },
  hidden: { label: "Hidden" },
  settings: { label: "Settings" },
};
/* General UI icons: Material path data (Apache-2.0), embedded — no library
   or network at runtime. Filled = the glyph's solid form; ICON_OUTLINES holds
   the outlined variant for toggles (bookmark/star/visibility/check). Where a
   name matches a sidebar tab (library/downloads/lock...), icon() delegates to
   NAV_ICON_PATHS so the glyphs stay identical. */
const ICON_PATHS = {
  bookmark: '<path d="M17 3H7c-1.1 0-1.99.9-1.99 2L5 21l7-3 7 3V5c0-1.1-.9-2-2-2z"/>',
  star: '<path d="M12 17.27 18.18 21l-1.64-7.03L22 9.24l-7.19-.61L12 2 9.19 8.63 2 9.24l5.46 4.73L5.82 21z"/>',
  visibility: '<path d="M12 4.5C7 4.5 2.73 7.61 1 12c1.73 4.39 6 7.5 11 7.5s9.27-3.11 11-7.5c-1.73-4.39-6-7.5-11-7.5zM12 17c-2.76 0-5-2.24-5-5s2.24-5 5-5 5 2.24 5 5-2.24 5-5 5zm0-8c-1.66 0-3 1.34-3 3s1.34 3 3 3 3-1.34 3-3-1.34-3-3-3z"/>',
  visibilityOff: '<path d="M12 7c2.76 0 5 2.24 5 5 0 .65-.13 1.26-.36 1.83l2.92 2.92c1.51-1.26 2.7-2.89 3.43-4.75-1.73-4.39-6-7.5-11-7.5-1.4 0-2.74.25-3.98.7l2.16 2.16C10.74 7.13 11.35 7 12 7zM2 4.27l2.28 2.28.46.46A11.804 11.804 0 0 0 1 12c1.73 4.39 6 7.5 11 7.5 1.55 0 3.03-.3 4.38-.84l.42.42L19.73 22 21 20.73 3.27 3 2 4.27zM7.53 9.8l1.55 1.55c-.05.21-.08.43-.08.65 0 1.66 1.34 3 3 3 .22 0 .44-.03.65-.08l1.55 1.55c-.67.33-1.41.53-2.2.53-2.76 0-5-2.24-5-5 0-.79.2-1.53.53-2.2zm4.31-.78 3.15 3.15.02-.16c0-1.66-1.34-3-3-3l-.17.01z"/>',
  search: '<path d="M15.5 14h-.79l-.28-.27A6.471 6.471 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z"/>',
  public: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-1 17.93c-3.95-.49-7-3.85-7-7.93 0-.62.08-1.21.21-1.79L9 15v1c0 1.1.9 2 2 2v1.93zm6.9-2.54c-.26-.81-1-1.39-1.9-1.39h-1v-3c0-.55-.45-1-1-1H8v-2h2c.55 0 1-.45 1-1V7h2c1.1 0 2-.9 2-2v-.41c2.93 1.19 5 4.06 5 7.41 0 2.08-.8 3.97-2.1 5.39z"/>',
  extension: '<path d="M20.5 11H19V7c0-1.1-.9-2-2-2h-4V3.5a2.5 2.5 0 0 0-5 0V5H4c-1.1 0-1.99.9-1.99 2v3.8H3.5c1.49 0 2.7 1.21 2.7 2.7s-1.21 2.7-2.7 2.7H2V20c0 1.1.9 2 2 2h3.8v-1.5c0-1.49 1.21-2.7 2.7-2.7 1.49 0 2.7 1.21 2.7 2.7V22H17c1.1 0 2-.9 2-2v-4h1.5a2.5 2.5 0 0 0 0-5z"/>',
  close: '<path d="M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z"/>',
  undo: '<path d="M12.5 8c-2.65 0-5.05.99-6.9 2.6L2 7v9h9l-3.62-3.62c1.39-1.16 3.16-1.88 5.12-1.88 3.54 0 6.55 2.31 7.6 5.5l2.37-.78C21.08 11.03 17.15 8 12.5 8z"/>',
  arrowBack: '<path d="M20 11H7.83l5.59-5.59L12 4l-8 8 8 8 1.41-1.41L7.83 13H20v-2z"/>',
  arrowUp: '<path d="m4 12 1.41 1.41L11 7.83V20h2V7.83l5.58 5.59L20 12l-8-8-8 8z"/>',
  arrowDown: '<path d="m20 12-1.41-1.41L13 16.17V4h-2v12.17l-5.58-5.59L4 12l8 8 8-8z"/>',
  arrowDropDown: '<path d="m7 10 5 5 5-5z"/>',
  delete: '<path d="M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z"/>',
  moreHoriz: '<path d="M6 10c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm12 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm-6 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z"/>',
  // ≡ two horizontal lines: the universal "drag me" handle hint.
  dragHandle: '<path d="M3 8h18v2H3V8zm0 6h18v2H3v-2z"/>',
  // Material "location_on" (Apache-2.0): symmetric map pin. The previous
  // "push_pin" thumbtack read as distorted at button size, so the source-pin
  // toggle now uses this clean teardrop. Filled = pinned.
  pin: '<path d="M12 2C8.13 2 5 5.13 5 9c0 5.25 7 13 7 13s7-7.75 7-13c0-3.87-3.13-7-7-7zm0 9.5c-1.38 0-2.5-1.12-2.5-2.5S10.62 6.5 12 6.5s2.5 1.12 2.5 2.5-1.12 2.5-2.5 2.5z"/>',
  play: '<path d="M8 5v14l11-7z"/>',
  pause: '<path d="M6 19h4V5H6v14zm8-14v14h4V5h-4z"/>',
  // Material volume_up (waves) / volume_off-style (speaker + slash): the
  // mute button next to each volume slider toggles between them.
  volumeUp: '<path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.5v8.5c1.48-1.21 2.5-2.73 2.5-4.5zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-9s-2.99-8.09-7-9z"/>',
  volumeOff: '<path d="M3 9v6h4l5 5V4L7 9H3z"/><path d="M4.6 2.9 2.9 4.6 19.4 21.1l1.7-1.7z"/>',
  skipNext: '<path d="m6 18 8.5-6L6 6v12zM16 6v12h2V6h-2z"/>',
  skipPrevious: '<path d="M6 6h2v12H6zm3.5 6 8.5 6V6z"/>',
  fullscreen: '<path d="M7 14H5v5h5v-2H7v-3zm-2-4h2V7h3V5H5v5zm12 7h-3v2h5v-5h-2v3zM14 5v2h3v3h2V5h-5z"/>',
  fullscreenExit: '<path d="M5 16h3v3h2v-5H5v2zm3-8H5v2h5V5H8v3zm6 11h2v-3h3v-2h-5v5zm2-11V5h-2v5h5V8h-3z"/>',
  download: '<path d="M5 20h14v-2H5v2zM19 9h-4V3H9v6H5l7 7 7-7z"/>',
};
const ICON_OUTLINES = {
  // Outlined location_on: same teardrop with the centre knocked out → "not pinned".
  pin: '<path d="M12 2C8.13 2 5 5.13 5 9c0 5.25 7 13 7 13s7-7.75 7-13c0-3.87-3.13-7-7-7zm0 17.27c-1.83-2.24-5-6.57-5-10.27 0-2.76 2.24-5 5-5s5 2.24 5 5c0 3.7-3.17 8.03-5 10.27zM12 6.5c-1.38 0-2.5 1.12-2.5 2.5s1.12 2.5 2.5 2.5 2.5-1.12 2.5-2.5-1.12-2.5-2.5-2.5z"/>',
  bookmark: '<path d="M17 3H7c-1.1 0-2 .9-2 2v16l7-3 7 3V5c0-1.1-.9-2-2-2z"/>',
  star: '<path d="m22 9.24-7.19-.62L12 2 9.19 8.63 2 9.24l5.46 4.73L5.82 21 12 17.27 18.18 21l-1.63-7.03L22 9.24zM12 15.4l-3.76 2.27 1-4.28-3.32-2.88 4.38-.38L12 6.1l1.71 4.04 4.38.38-3.32 2.88 1 4.28L12 15.4z"/>',
  visibility: '<path d="M12 6a9.77 9.77 0 0 1 8.82 5.5C19.17 14.87 15.79 17 12 17s-7.17-2.13-8.82-5.5A9.77 9.77 0 0 1 12 6m0-2C7 4 2.73 7.11 1 11.5 2.73 15.89 7 19 12 19s9.27-3.11 11-7.5C21.27 7.11 17 4 12 4zm0 5a2.5 2.5 0 0 1 0 5 2.5 2.5 0 0 1 0-5m0-2c-2.48 0-4.5 2.02-4.5 4.5S9.52 16 12 16s4.5-2.02 4.5-4.5S14.48 7 12 7z"/>',
  visibilityOff: '<path d="M12 6a9.77 9.77 0 0 1 8.82 5.5 9.647 9.647 0 0 1-2.41 3.12l1.41 1.41c1.39-1.23 2.49-2.77 3.18-4.53C21.27 7.11 17 4 12 4c-1.27 0-2.49.2-3.64.57l1.65 1.65C10.66 6.09 11.32 6 12 6zm-1.07 1.14L13 9.21c.57.25 1.03.71 1.28 1.28l2.07 2.07c.08-.34.14-.7.14-1.07C16.5 9.01 14.48 7 12 7c-.37 0-.72.05-1.07.14zM2.01 3.87l2.68 2.68A11.738 11.738 0 0 0 1 11.5C2.73 15.89 7 19 12 19c1.52 0 2.98-.29 4.32-.82l3.42 3.42 1.41-1.41L3.42 2.45 2.01 3.87zm7.5 7.5 2.61 2.61c-.04.01-.08.02-.12.02a2.5 2.5 0 0 1-2.5-2.5c0-.05.01-.08.01-.13zm-3.4-3.4 1.75 1.75a4.6 4.6 0 0 0-.36 1.78 4.507 4.507 0 0 0 6.27 4.14l.98.98c-.88.24-1.8.38-2.75.38a9.77 9.77 0 0 1-8.82-5.5c.7-1.43 1.72-2.61 2.93-3.53z"/>',
  checkCircle: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm0 18c-4.41 0-8-3.59-8-8s3.59-8 8-8 8 3.59 8 8-3.59 8-8 8zm4.59-12.42L10 14.17l-2.59-2.58L6 13l4 4 8-8z"/>',
  radioUnchecked: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm0 18c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8z"/>',
};
const ICON_PATHS2 = {
  cast: '<path d="M1 18v2h3v-3H1zm0-4h3v-4H1v4zm0-8v3h3V6H1zm4 12v3h16v-3H5zm12-8l-7 6v3l10-8.5L10 2v3z"/>',
  refresh: '<path d="M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z"/>',
  sync: '<path d="M12 4V1L8 5l4 4V6c3.31 0 6 2.69 6 6 0 1.01-.25 1.97-.7 2.8l1.46 1.46A7.93 7.93 0 0 0 20 12c0-4.42-3.58-8-8-8zm0 14c-3.31 0-6-2.69-6-6 0-1.01.25-1.97.7-2.8L5.24 7.74A7.93 7.93 0 0 0 4 12c0 4.42 3.58 8 8 8v3l4-4-4-4v3z"/>',
  label: '<path d="M17.63 5.84C17.27 5.33 16.67 5 16 5L5 5.01C3.9 5.01 3 5.9 3 7v10c0 1.1.9 1.99 2 1.99L16 19c.67 0 1.27-.33 1.63-.84L22 12l-4.37-6.16z"/>',
  menuBook: '<path d="M21 5c-1.11-.35-2.33-.5-3.5-.5-1.95 0-4.05.4-5.5 1.5-1.45-1.1-3.55-1.5-5.5-1.5S2.45 4.9 1 6v14.65c0 .25.25.5.5.5.1 0 .15-.05.25-.05C3.1 20.45 5.05 20 6.5 20c1.95 0 4.05.4 5.5 1.5 1.35-.85 3.8-1.5 5.5-1.5 1.65 0 3.35.3 4.75 1.05.1.05.15.05.25.05.25 0 .5-.25.5-.5V6c-.6-.45-1.25-.75-2-1zm0 13.5c-1.1-.35-2.3-.5-3.5-.5-1.7 0-4.15.65-5.5 1.5V8c1.35-.85 3.8-1.5 5.5-1.5 1.2 0 2.4.15 3.5.5v11.5z"/><path d="M17.5 10.5c.88 0 1.73.09 2.5.26V9.24c-.79-.15-1.64-.24-2.5-.24-1.7 0-3.24.29-4.5.83v1.66c1.13-.64 2.7-.99 4.5-.99zM13 12.49v1.66c1.13-.64 2.7-.99 4.5-.99.88 0 1.73.09 2.5.26V11.9c-.79-.15-1.64-.24-2.5-.24-1.7 0-3.24.3-4.5.83zm4.5 1.84c-1.7 0-3.24.29-4.5.83v1.66c1.13-.64 2.7-.99 4.5-.99.88 0 1.73.09 2.5.26v-1.52c-.79-.16-1.64-.24-2.5-.24z"/>',
  keyboard: '<path d="M4 5h16a1 1 0 0 1 1 1v12a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1zm0 2v10h16V7H4zm2 2h2v2H6V9zm4 0h2v2h-2V9zm4 0h2v2h-2V9zm4 0h2v2h-2V9zM6 15h12v2H6v-2z"/>',
  book: '<path d="M18 2H6c-1.1 0-2 .9-2 2v16c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zM6 4h5v8l-2.5-1.5L6 12V4z"/>',
  errorOutline: '<path d="M11 15h2v2h-2zm0-8h2v6h-2zm.99-5C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8z"/>',
  info: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z"/>',
  checkCircle: '<path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-2 15-5-5 1.41-1.41L10 14.17l7.59-7.59L19 8l-9 9z"/>',
  newReleases: '<path d="m23 12-2.44-2.78.34-3.68-3.61-.82-1.89-3.18L12 3 8.6 1.54 6.71 4.72l-3.61.81.34 3.68L1 12l2.44 2.78-.34 3.69 3.61.82 1.89 3.18L12 21l3.4 1.46 1.89-3.18 3.61-.82-.34-3.68L23 12zm-10 5h-2v-2h2v2zm0-4h-2V7h2v6z"/>',
  palette: '<path d="M12 2C6.49 2 2 6.49 2 12s4.49 10 10 10a2.5 2.5 0 0 0 2.5-2.5c0-.61-.23-1.2-.64-1.67a.528.528 0 0 1-.13-.33c0-.28.22-.5.5-.5H16c3.31 0 6-2.69 6-6 0-4.96-4.49-9-10-9zm5.5 11c-.83 0-1.5-.67-1.5-1.5s.67-1.5 1.5-1.5 1.5.67 1.5 1.5-.67 1.5-1.5 1.5zm-3-4c-.83 0-1.5-.67-1.5-1.5S13.67 6 14.5 6s1.5.67 1.5 1.5S15.33 9 14.5 9zM5 11.5c0-.83.67-1.5 1.5-1.5s1.5.67 1.5 1.5S7.33 13 6.5 13 5 12.33 5 11.5zm6-4c0 .83-.67 1.5-1.5 1.5S8 8.33 8 7.5 8.67 6 9.5 6s1.5.67 1.5 1.5z"/>',
  brightness6: '<path d="M20 15.31 23.31 12 20 8.69V4h-4.69L12 .69 8.69 4H4v4.69L.69 12 4 15.31V20h4.69L12 23.31 15.31 20H20v-4.69zM12 18V6c3.31 0 6 2.69 6 6s-2.69 6-6 6z"/>',
  photoLibrary: '<path d="M22 16V4c0-1.1-.9-2-2-2H8c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2zm-11-4 2.03 2.71L16 11l4 5H8l3-4zM2 6v14c0 1.1.9 2 2 2h14v-2H4V6H2z"/>',
  folderOpen: '<path d="M20 6h-8l-2-2H4c-1.1 0-1.99.9-1.99 2L2 18c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V8c0-1.1-.9-2-2-2zm0 12H4V8h16v10z"/>',
  update: '<path d="M21 10.12h-6.78l2.74-2.82c-2.73-2.7-7.15-2.8-9.88-.1-2.73 2.71-2.73 7.08 0 9.79s7.15 2.71 9.88 0C18.32 15.65 19 14.08 19 12.1h2c0 1.98-.88 4.55-2.64 6.29-3.51 3.48-9.21 3.48-12.72 0-3.5-3.47-3.53-9.11-.02-12.58s9.14-3.47 12.65 0L21 3v7.12zM12.5 8v4.25l3.5 2.08-.72 1.21L11 13V8h1.5z"/>',
  celebration: '<path d="m2 22 14-5-9-9zm12.53-9.47 5.59-5.59a1.25 1.25 0 0 1 1.77 0l.59.59 1.06-1.06-.59-.59a2.758 2.758 0 0 0-3.89 0l-5.59 5.59 1.06 1.06zm-4.47-5.65-.59.59 1.06 1.06.59-.59a2.758 2.758 0 0 0 0-3.89l-.59-.59-1.06 1.07.59.59c.48.48.48 1.28 0 1.76zm7 5-1.59 1.59 1.06 1.06 1.59-1.59a1.25 1.25 0 0 1 1.77 0l1.61 1.61 1.06-1.06-1.61-1.61a2.758 2.758 0 0 0-3.89 0zm-2-6-3.59 3.59 1.06 1.06 3.59-3.59a2.758 2.758 0 0 0 0-3.89l-1.59-1.59-1.06 1.06 1.59 1.59c.48.49.48 1.29 0 1.77z"/>',
};
/* Single lookup: filled by default; {outline:true} selects the outlined twin
   where one exists. Names matching a sidebar tab reuse the sidebar glyphs. */
const NAV_ALIAS = { libraryBooks: "library", clock: "recents", compass: "browse", chart: "stats" };
function icon(name, opts = {}) {
  const navKey = NAV_ICON_PATHS[name] ? name : NAV_ALIAS[name];
  if (navKey && NAV_ICON_PATHS[navKey]) return navIcon(navKey, !opts.outline, opts.cls || "ic");
  // Fall back to the outlined twin when no filled glyph exists (e.g.
  // radioUnchecked) instead of rendering nothing.
  const paths = ICON_OUTLINES[name] && opts.outline ? ICON_OUTLINES[name] : (ICON_PATHS[name] || ICON_PATHS2[name] || ICON_OUTLINES[name]);
  if (!paths) return "";
  return `<svg class="${opts.cls || "ic"}" viewBox="0 0 24 24" preserveAspectRatio="xMidYMid meet" aria-hidden="true">${paths}</svg>`;
}
const bookPlaceholder = (cls = "ic ic-faint") => icon("book", { cls });
function loadingBlockHtml() {
  // One loading UI everywhere: the spinner only (no shimmer bars/label —
  // pages used to show the block AND an inline spinner at once).
  return `<div class="loading-block"><span class="spinner lg"></span></div>`;
}
function thumbFallbackHtml() {
  return `<div class="thumb thumb-fallback">${bookPlaceholder("ic")}</div>`;
}
const SORTS = [
  ["title", "Title"], ["last_read", "Last read"], ["latest_chapter", "Latest chapter"],
  ["unread", "Unread"], ["total_chapters", "Total chapters"], ["added", "Date added"],
  ["date_fetched", "Date fetched"], ["drag_and_drop", "Drag & drop"],
];

/* ---- toasts ---- */
function toast(msg, opts = {}) {
  const root = $("#toast-root");
  // Identical toasts don't stack: watchers re-fire the same message on ticks.
  if (!opts.undo && !opts.actionLabel) {
    const dup = [...root.querySelectorAll(".toast")].find((t) => t._msg === String(msg) && (t.classList.contains("err") === !!opts.err));
    if (dup) return;
  }
  const el = document.createElement("div");
  el.className = "toast" + (opts.err ? " err" : "");
  el.innerHTML = msg ? `<span>${esc(msg)}</span>` : "";
  if (opts.undo) {
    const b = document.createElement("button");
    b.className = "btn small primary"; b.innerHTML = `${icon("undo")} Undo`;
    b.onclick = () => { opts.undo(); dismiss(); };
    el.appendChild(b);
  }
  // Action-button toast (e.g. the player's resume notice): the button
  // runs onAction then dismisses; the close X always stays available.
  if (opts.actionLabel) {
    const b = document.createElement("button");
    b.className = "btn small ghost toast-action-btn";
    b.textContent = opts.actionLabel;
    b.onclick = () => { opts.onAction?.(); dismiss(); };
    el.appendChild(b);
  }
  el._msg = String(msg);
  const x = document.createElement("button");
  x.className = "icon-btn"; x.innerHTML = icon("close"); x.setAttribute("aria-label", "Dismiss");
  const dismiss = () => { el.classList.add("out"); setTimeout(() => { el.remove(); refreshPlayerPopupCutout(); }, 320); };
  x.onclick = dismiss;
  el.appendChild(x);
  root.appendChild(el);
  // A toast over the (native-window) player would be painted UNDER the
  // video surface — refreshPlayerPopupCutout clips the toast rect out
  // of the video windows while the player is on screen.
  refreshPlayerPopupCutout();
  setTimeout(dismiss, opts.ms || 5000);
}

/* ---- theme ---- */
const DEFAULT_CUSTOM_COLORS = { primary: "#141414", secondary: "#a3a3a3", tertiary: "#d4af37", iconVariant: "light" };
const CUSTOM_TOKEN_KEYS = ["--bg", "--bg-2", "--panel", "--panel-2", "--border", "--text", "--accent", "--muted", "--faint", "--accent-2", "--gold-1", "--gold-2", "--gold-3", "--gold-deep", "--gold", "--gold-text", "--gold-soft", "--gold-nav-border", "--gold-nav-bar", "--gold-border", "--on-tertiary", "--good", "--warn", "--bad", "--shadow"];
/* Power-user theme editor: [group, [token, label, unusedByStylesheet]]. */
const THEME_TOKEN_GROUPS = [
  ["Surfaces", [["--bg", "Background"], ["--bg-2", "Raised background"], ["--panel", "Panel"], ["--panel-2", "Panel, strong"], ["--border", "Border"], ["--shadow", "Shadow"]]],
  ["Text", [["--text", "Text"], ["--muted", "Secondary text"], ["--faint", "Faint text"], ["--accent", "Accent"], ["--accent-2", "Accent, soft"]]],
  ["Status", [["--good", "Success"], ["--warn", "Warning"], ["--bad", "Error"]]],
  ["Highlight", [["--gold", "Highlight"], ["--gold-text", "Highlight text"], ["--gold-soft", "Highlight wash"], ["--gold-nav-border", "Nav border"], ["--gold-nav-bar", "Nav bar"]]],
  ["Reserved (not used on screen yet)", [["--gold-1", "Highlight 1"], ["--gold-2", "Highlight 2"], ["--gold-3", "Highlight 3"], ["--gold-deep", "Highlight deep"], ["--gold-border", "Highlight border"], ["--on-tertiary", "Text on highlight"]]],
];
const THEME_TOKENS = THEME_TOKEN_GROUPS.flatMap(([, list]) => list.map(([k]) => k));
/* Overrides are "#rrggbb" or "#rrggbbaa"; anything else is dropped. */
function cleanOverrides(o) {
  const out = {};
  for (const k of THEME_TOKENS) {
    const v = o?.[k];
    if (typeof v === "string" && /^#[0-9a-f]{6}([0-9a-f]{2})?$/i.test(v)) out[k] = v.toLowerCase();
  }
  return out;
}
function customColors() {
  const c = S.customColors || {};
  return {
    primary: validHex(c.primary) || DEFAULT_CUSTOM_COLORS.primary,
    secondary: validHex(c.secondary) || DEFAULT_CUSTOM_COLORS.secondary,
    tertiary: validHex(c.tertiary) || DEFAULT_CUSTOM_COLORS.tertiary,
    iconVariant: c.iconVariant === "dark" ? "dark" : "light",
    overrides: cleanOverrides(c.overrides),
  };
}
function validHex(v) {
  if (typeof v !== "string") return null;
  const m = v.trim().match(/^#?([0-9a-f]{6}|[0-9a-f]{3})$/i);
  if (!m) return null;
  return rgbToHex(...hexToRgb(m[0].startsWith("#") ? m[0] : "#" + m[0]));
}
function hexToRgb(hex) {
  let h = String(hex).replace(/^#/, "");
  if (h.length === 3) h = h.split("").map((c) => c + c).join("");
  const n = parseInt(h, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}
function rgbToHex(r, g, b) {
  const p = (x) => Math.max(0, Math.min(255, Math.round(x))).toString(16).padStart(2, "0");
  return `#${p(r)}${p(g)}${p(b)}`;
}
function rgbToHsl(r, g, b) {
  r /= 255; g /= 255; b /= 255;
  const max = Math.max(r, g, b), min = Math.min(r, g, b);
  const l = (max + min) / 2;
  if (max === min) return [0, 0, Math.round(l * 100)];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h;
  if (max === r) h = (g - b) / d + (g < b ? 6 : 0);
  else if (max === g) h = (b - r) / d + 2;
  else h = (r - g) / d + 4;
  return [Math.round(h * 60), Math.round(s * 100), Math.round(l * 100)];
}
function hslToRgb(h, s, l) {
  h = ((h % 360) + 360) % 360; s /= 100; l /= 100;
  const c = (1 - Math.abs(2 * l - 1)) * s, x = c * (1 - Math.abs((h / 60) % 2 - 1)), m = l - c / 2;
  let rgb = [0, 0, 0];
  if (h < 60) rgb = [c, x, 0]; else if (h < 120) rgb = [x, c, 0];
  else if (h < 180) rgb = [0, c, x]; else if (h < 240) rgb = [0, x, c];
  else if (h < 300) rgb = [x, 0, c]; else rgb = [c, 0, x];
  return rgb.map((v) => Math.round((v + m) * 255));
}
const hslOf = (hex) => rgbToHsl(...hexToRgb(hex));
const clampLent = (n) => Math.max(0, Math.min(100, Math.round(n)));
function shiftColor(hex, { dl = 0, setL = null, setS = null, maxS = null } = {}) {
  let [h, s, l] = hslOf(hex);
  if (setS !== null) s = setS;
  if (maxS !== null) s = Math.min(s, maxS);
  l = setL !== null ? clampLent(setL) : clampLent(l + dl);
  return rgbToHex(...hslToRgb(h, s, l));
}
function rgbaOf(hex, a) { const [r, g, b] = hexToRgb(hex); return `rgba(${r},${g},${b},${a})`; }
function parseColorValue(str) {
  if (!str || typeof str !== "string") return null;
  const v = str.trim();
  const hex = validHex(v);
  if (hex) return hex;
  let m = v.match(/rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i) || v.match(/^(\d+)\s*,\s*(\d+)\s*,\s*(\d+)$/);
  if (m) return rgbToHex(+m[1], +m[2], +m[3]);
  m = v.match(/hsla?\(\s*([\d.]+)\s*,?\s*([\d.]+)%\s*,?\s*([\d.]+)%/i) || v.match(/^([\d.]+)\s*,\s*([\d.]+)%?\s*,\s*([\d.]+)%?$/);
  if (m) return rgbToHex(...hslToRgb(+m[1], +m[2], +m[3]));
  return null;
}
function luminanceOf(hex) {
  const [r, g, b] = hexToRgb(hex).map((x) => { x /= 255; return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4); });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function bestTextOn(hex) {
  const L = luminanceOf(hex);
  const onLight = (L + 0.05) / 0.05, onDark = 1.05 / (L + 0.05);
  return onLight >= onDark ? "#000000" : "#ffffff";
}
/* Derive the full semantic token set from the three custom colours, following
   colors.md: Primary = monochrome base (bg/panel/border/text/accent),
   Secondary = supporting neutrals (+ tertiary washes), Tertiary = highlight
   family. Tokens are HSL-lightness steps of the picked colours (hue kept,
   saturation capped so a loud pick stays a tinted neutral). Status colours
   (--good/--warn/--bad) are NOT touched. No gradients: every token is a flat
   colour — `--gold` and friends simply resolve to the tertiary flat colour.
   Dark custom schemes step up from the primary; light ones step down. */
function buildCustomTokens(c) {
  const P = c.primary, S2 = c.secondary, T = c.tertiary;
  const [, , pl] = hslOf(P);
  const light = pl > 50;
  const at = (base, l) => shiftColor(base, { setL: l, maxS: 45 });
  const pri = (dl) => shiftColor(P, { dl, maxS: 45 });
  const sec = (dl) => shiftColor(S2, { dl, maxS: 60 });
  // Monochrome ramp mirroring the default dark scheme's lightness steps
  // (0/4/8/12/15) — or the light scheme's (97/95/88/91/87) when the picked
  // primary is itself light.
  let ramp;
  if (light) {
    ramp = {
      "--bg": at(P, 97), "--bg-2": at(P, 99), "--panel": at(P, 92),
      "--panel-2": at(P, 87), "--border": at(P, 80),
    };
  } else {
    ramp = {
      "--bg": at(P, 0), "--bg-2": pri(4), "--panel": P,
      "--panel-2": pri(10), "--border": pri(18),
    };
  }
  const [, , tl] = hslOf(T);
  const t1 = shiftColor(T, { dl: 22 }), t2 = shiftColor(T, { dl: 10 });
  const t3 = shiftColor(T, { dl: -6 }), tDeep = shiftColor(T, { dl: -16 });
  const lightT = tl > 60;
  const textOnT = lightT ? "#1a1a1a" : bestTextOn(T);
  return {
    ...ramp,
    "--text": light ? shiftColor(P, { setL: 12, maxS: 45 }) : shiftColor(P, { setL: 96, maxS: 45 }),
    "--accent": light ? shiftColor(P, { setL: 18, maxS: 45 }) : shiftColor(P, { setL: 100, maxS: 45 }),
    "--muted": sec(light ? -38 : 22),
    "--faint": sec(light ? -55 : -6),
    "--accent-2": sec(light ? -32 : 42),
    "--gold-1": t1, "--gold-2": t2, "--gold-3": t3, "--gold-deep": tDeep,
    "--gold": T,
    "--gold-text": lightT ? shiftColor(T, { dl: -18 }) : shiftColor(T, { dl: 6 }),
    "--gold-soft": rgbaOf(T, light ? 0.28 : 0.1),
    "--gold-nav-border": rgbaOf(T, 0.35),
    "--gold-nav-bar": rgbaOf(T, 0.55),
    "--gold-border": t2,
    "--on-tertiary": textOnT,
  };
}
function clearCustomTokens() {
  const st = document.documentElement.style;
  for (const k of CUSTOM_TOKEN_KEYS) st.removeProperty(k);
  document.documentElement.dataset.iconVariant = "";
}
/* Token overrides are a power-user feature: they stay saved while the
   switch is off, but nothing applies them until it is back on. */
function activeTokens(c) {
  const over = powerUserFeaturesEnabled() ? c.overrides || {} : {};
  const tokens = { ...buildCustomTokens(c), ...over };
  if (over["--shadow"]) tokens["--shadow"] = `0 18px 50px ${over["--shadow"]}`;
  return tokens;
}
function applyCustomScheme() {
  const c = customColors();
  const tokens = activeTokens(c);
  const st = document.documentElement.style;
  // Drop every inline token first so a cleared override falls back.
  for (const k of CUSTOM_TOKEN_KEYS) st.removeProperty(k);
  for (const [k, v] of Object.entries(tokens)) st.setProperty(k, v);
  document.documentElement.dataset.iconVariant = customColors().iconVariant;
}
function normalizeThemePref(pref) {
  // Migration path: pre-"Default" installs stored dark/light/system. Dark and
  // light become the single Default scheme at that remembered mode. The old
  // "system" option is gone: it becomes Default at whatever mode the OS was
  // resolving to, so the sidebar toggle owns dark/light from here on.
  if (pref === "dark" || pref === "light") return { theme: "default", defaultThemeMode: pref };
  if (pref === "system") {
    const sys = window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
    return { theme: "default", defaultThemeMode: sys };
  }
  if (pref === "default" || pref === "custom") return { theme: pref, defaultThemeMode: null };
  return { theme: "default", defaultThemeMode: "dark" };
}
function applyTheme(pref) {
  const el = document.documentElement;
  if (pref === "custom") {
    // Custom scheme: keep the dark token base underneath the inline custom
    // tokens (so the reader's hard-coded dark chrome still matches), and
    // flag the icon variant for the CSS rules below.
    el.dataset.theme = "dark";
    applyCustomScheme();
    return;
  }
  clearCustomTokens();
  el.dataset.theme = resolvedTheme(pref);
}
window.matchMedia("(prefers-color-scheme: light)").addEventListener?.("change", () => {
  // Legacy "system" installs (not yet migrated) still follow the OS; once
  // migrated to Default, the sidebar toggle owns the mode and OS changes are
  // ignored.
  const cur = S.settings?.theme || S.meta?.theme;
  if (!cur || cur === "system") applyTheme("system");
});
let _persistColorsTimer = null;
function persistCustomColorsSoon() {
  // Immediate visual preview, debounced IPC write (drag commits fire per
  // pointermove; the trailing call persists the final colour).
  if ((S.settings?.theme || "default") === "custom") { applyCustomScheme(); updateCustomSchemePreview(); }
  if (_persistColorsTimer) clearTimeout(_persistColorsTimer);
  _persistColorsTimer = setTimeout(() => { _persistColorsTimer = null; persistCustomColors(); }, 250);
}
async function persistCustomColors() {
  const c = customColors();
  S.customColors = c;
  if (S.settings) S.settings.customColors = c;
  await invoke("set_setting", { key: "custom_colors", value: JSON.stringify(c) }).catch(() => {});
  if ((S.settings?.theme || "default") === "custom") applyCustomScheme();
  if ((S.settings?.theme || "default") === "custom") updateCustomSchemePreview();
}
function parseCustomColorsSetting(raw) {
  if (!raw) return { ...DEFAULT_CUSTOM_COLORS };
  try {
    const o = typeof raw === "string" ? JSON.parse(raw) : raw;
    if (!o || typeof o !== "object") return { ...DEFAULT_CUSTOM_COLORS };
    return {
      primary: validHex(o.primary) || DEFAULT_CUSTOM_COLORS.primary,
      secondary: validHex(o.secondary) || DEFAULT_CUSTOM_COLORS.secondary,
      tertiary: validHex(o.tertiary) || DEFAULT_CUSTOM_COLORS.tertiary,
      iconVariant: o.iconVariant === "dark" ? "dark" : "light",
      overrides: cleanOverrides(o.overrides),
    };
  } catch { return { ...DEFAULT_CUSTOM_COLORS }; }
}
/* One colour-picker row for the custom scheme: a swatch button that opens a
   compact in-app picker popover (saturation/value square + hue bar) styled
   with the design tokens — the native <input type="color"> dialog is NOT
   used (its pop-down cannot be styled and renders oversized). Editable
   hex / RGB / HSL fields sit alongside, all kept in sync. Commits through
   `commit(role, hex)` — the appearance section. */
function colorPickerHtml(role, label, hex) {
  const [r, g, b] = hexToRgb(hex);
  const [h, s, l] = hslOf(hex);
  const kind = (name, inputs) => `<span class="color-kind-wrap"><span class="color-kind">${name}</span><span class="color-kind-inputs">${inputs}</span></span>`;
  return `<div class="field color-field" data-color-role="${role}">
    <label>${esc(label)}</label>
    <button type="button" class="color-swatch-btn" data-color-swatch="${role}" style="background:${esc(hex)}" aria-label="${esc(label)} colour (opens colour picker)" aria-haspopup="dialog"></button>
    ${kind("Hex", `<input type="text" class="color-hex" data-color-hex="${role}" value="${hex}" spellcheck="false" aria-label="${esc(label)} hex">`)}
    ${kind("RGB", `<input type="number" min="0" max="255" class="color-r" data-color-r="${role}" value="${r}" aria-label="${esc(label)} red">
      <input type="number" min="0" max="255" class="color-g" data-color-g="${role}" value="${g}" aria-label="${esc(label)} green">
      <input type="number" min="0" max="255" class="color-b" data-color-b="${role}" value="${b}" aria-label="${esc(label)} blue">`)}
    ${kind("HSL", `<input type="number" min="0" max="360" class="color-h" data-color-h="${role}" value="${h}" aria-label="${esc(label)} hue">
      <input type="number" min="0" max="100" class="color-s" data-color-s="${role}" value="${s}" aria-label="${esc(label)} saturation">
      <input type="number" min="0" max="100" class="color-l" data-color-l="${role}" value="${l}" aria-label="${esc(label)} lightness">`)}
  </div>`;
}
function hsvToRgb(h, s, v) {
  s /= 100; v /= 100;
  const c = v * s, x = c * (1 - Math.abs(((h / 60) % 2) - 1)), m = v - c;
  let rgb = [0, 0, 0];
  if (h < 60) rgb = [c, x, 0]; else if (h < 120) rgb = [x, c, 0];
  else if (h < 180) rgb = [0, c, x]; else if (h < 240) rgb = [0, x, c];
  else if (h < 300) rgb = [x, 0, c]; else rgb = [c, 0, x];
  return rgb.map((t) => Math.round((t + m) * 255));
}
function rgbToHsv(r, g, b) {
  r /= 255; g /= 255; b /= 255;
  const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min;
  let h = 0;
  if (d !== 0) {
    if (max === r) h = (g - b) / d + (g < b ? 6 : 0);
    else if (max === g) h = (b - r) / d + 2;
    else h = (r - g) / d + 4;
    h *= 60;
  }
  return [Math.round(h), Math.round(max === 0 ? 0 : (d / max) * 100), Math.round(max * 100)];
}
function closeColorPop() { $("#color-pop")?.remove(); }
function openColorPop(anchor, role, label, commit, initial) {
  closeColorPop();
  const [h0, s0, v0] = rgbToHsv(...hexToRgb(initial || customColors()[role]));
  const pop = document.createElement("div");
  pop.className = "color-pop";
  pop.id = "color-pop";
  pop.dataset.role = role;
  pop.innerHTML = `
    <div class="color-pop-head"><span>${esc(label)}</span><span class="color-pop-hex code" data-cp-hex></span></div>
    <div class="color-sv" data-cp-sv><div class="color-sv-thumb" data-cp-sv-thumb></div></div>
    <div class="color-hue" data-cp-hue><div class="color-hue-thumb" data-cp-hue-thumb></div></div>
    <div class="color-pop-foot"><button type="button" class="btn small" data-cp-done>Done</button></div>`;
  document.body.appendChild(pop);
  const sv = pop.querySelector("[data-cp-sv]");
  const svThumb = pop.querySelector("[data-cp-sv-thumb]");
  const hue = pop.querySelector("[data-cp-hue]");
  const hueThumb = pop.querySelector("[data-cp-hue-thumb]");
  const hexOut = pop.querySelector("[data-cp-hex]");
  let [h, s, v] = [h0, s0, v0];
  const paint = () => {
    sv.style.background = `linear-gradient(to top, #000, transparent), linear-gradient(to right, #fff, ${rgbToHex(...hsvToRgb(h, 100, 100))})`;
    svThumb.style.left = `${s}%`; svThumb.style.top = `${100 - v}%`;
    hueThumb.style.left = `${(h / 360) * 100}%`;
    hexOut.textContent = rgbToHex(...hsvToRgb(h, s, v));
  };
  const apply = () => {
    const hex = rgbToHex(...hsvToRgb(h, s, v));
    paint(); commit(role, hex); syncColorPicker(role, hex);
  };
  const dragger = (el, onMove) => (e) => {
    e.preventDefault(); e.stopPropagation();
    let raf = 0;
    const move = (ev) => {
      if (raf) return;
      raf = requestAnimationFrame(() => {
        raf = 0;
        const r = el.getBoundingClientRect();
        onMove(Math.max(0, Math.min(1, (ev.clientX - r.left) / (r.width || 1))), Math.max(0, Math.min(1, (ev.clientY - r.top) / (r.height || 1))));
      });
    };
    move(e);
    const up = () => { document.removeEventListener("pointermove", move); document.removeEventListener("pointerup", up); if (raf) { cancelAnimationFrame(raf); raf = 0; } };
    document.addEventListener("pointermove", move);
    document.addEventListener("pointerup", up);
  };
  sv.addEventListener("pointerdown", dragger(sv, (x, y) => { s = Math.round(x * 100); v = Math.round((1 - y) * 100); apply(); }));
  hue.addEventListener("pointerdown", dragger(hue, (x) => { h = Math.round(x * 360) % 360; apply(); }));
  pop.querySelector("[data-cp-done]").addEventListener("click", (e) => { e.stopPropagation(); closeColorPop(); });
  pop.addEventListener("mousedown", (e) => e.stopPropagation());
  paint();
  const r = anchor.getBoundingClientRect();
  const pw = 232, ph = pop.offsetHeight || 210;
  pop.style.left = `${Math.max(8, Math.min(r.left, innerWidth - pw - 8))}px`;
  pop.style.top = `${Math.min(r.bottom + 6, innerHeight - ph - 8)}px`;
}
function syncColorPicker(role, hex) {
  const host = $(`[data-color-role="${role}"]`);
  if (!host) return;
  const sw = host.querySelector("[data-color-swatch]"); if (sw) sw.style.background = hex;
  const hx = host.querySelector("[data-color-hex]"); if (hx && document.activeElement !== hx) hx.value = hex;
  const [r, g, b] = hexToRgb(hex), [h, s, l] = hslOf(hex);
  const set = (sel, v) => { const el = host.querySelector(sel); if (el && document.activeElement !== el) el.value = v; };
  set("[data-color-r]", r); set("[data-color-g]", g); set("[data-color-b]", b);
  set("[data-color-h]", h); set("[data-color-s]", s); set("[data-color-l]", l);
}
function bindColorPickers(root, commit) {
  // Swatch button opens the compact in-app picker popover (design tokens,
  // 232px wide) — never the oversized native colour dialog.
  root.querySelectorAll("[data-color-swatch]").forEach((sw) => {
    sw.addEventListener("click", (e) => {
      e.stopPropagation();
      const role = sw.dataset.colorSwatch;
      if ($("#color-pop")?.dataset.role === role) { closeColorPop(); return; }
      const label = sw.closest("[data-color-role]")?.querySelector("label")?.textContent || role;
      openColorPop(sw, role, label, commit);
    });
  });
  root.querySelectorAll("[data-color-hex]").forEach((inp) => {
    inp.addEventListener("change", () => {
      const role = inp.dataset.colorHex;
      const hex = parseColorValue(inp.value);
      if (!hex) { inp.value = customColors()[role]; return; }
      commit(role, hex); syncColorPicker(role, hex);
    });
  });
  const group = (kind) => {
    root.querySelectorAll(`[data-color-${kind}]`).forEach((el) => {
      el.addEventListener("change", () => {
        const role = el.dataset[`color${kind.toUpperCase()}`];
        const host = el.closest(`[data-color-role="${role}"]`);
        if (!host) return;
        const get = (k) => parseInt(host.querySelector(`[data-color-${k}]`)?.value || "", 10);
        let hex = null;
        if (kind === "r" || kind === "g" || kind === "b") {
          const [r, g, b] = [get("r"), get("g"), get("b")].map((v) => Number.isFinite(v) ? Math.max(0, Math.min(255, v)) : 0);
          hex = rgbToHex(r, g, b);
        } else {
          const h = get("h"), s = get("s"), l = get("l");
          if (![h, s, l].every(Number.isFinite)) { syncColorPicker(role, customColors()[role]); return; }
          hex = rgbToHex(...hslToRgb(h, Math.max(0, Math.min(100, s)), Math.max(0, Math.min(100, l))));
        }
        commit(role, hex); syncColorPicker(role, hex);
      });
    });
  };
  group("r"); group("g"); group("b"); group("h"); group("s"); group("l");
}
function customSchemeSwatchesHtml(c) {
  const t = activeTokens(c);
  const sw = (label, val) => `<span class="scheme-swatch" title="${esc(label)}: ${esc(val)}"><span class="scheme-swatch-chip" style="background:${esc(val)}"></span>${esc(label)}</span>`;
  return `<div class="scheme-preview">${sw("Background", t["--bg"])}${sw("Panel", t["--panel"])}${sw("Border", t["--border"])}${sw("Text", t["--text"])}${sw("Primary action", t["--accent"])}${sw("Secondary text", t["--muted"])}${sw("Highlight", t["--gold"])}${sw("Highlight text", t["--gold-text"])}</div>`;
}
function updateCustomSchemePreview() {
  const host = $("#custom-scheme-preview");
  if (host) host.innerHTML = customSchemeSwatchesHtml(customColors());
}
/* Named custom-scheme presets, persisted as one JSON setting
   (`custom_scheme_presets`: { name: {primary, secondary, tertiary, iconVariant} }). */
function readSchemePresets() {
  const raw = S.settings?.customSchemePresets;
  try {
    const o = typeof raw === "string" ? JSON.parse(raw || "{}") : raw;
    return o && typeof o === "object" && !Array.isArray(o) ? o : {};
  } catch { return {}; }
}
function renderSchemePresets(root) {
  const host = $("#scheme-presets-host", root || document);
  if (!host) return;
  const presets = readSchemePresets();
  const names = Object.keys(presets).sort((a, b) => a.localeCompare(b));
  host.innerHTML = names.length
    ? `<div class="scheme-preset-list">${names.map((n) => {
        const c = parseCustomColorsSetting(presets[n]);
        return `<span class="scheme-preset"><span class="scheme-preset-dots"><span class="scheme-dot" style="background:${esc(c.primary)}" title="Primary"></span><span class="scheme-dot" style="background:${esc(c.secondary)}" title="Secondary"></span><span class="scheme-dot" style="background:${esc(c.tertiary)}" title="Highlight"></span></span><span class="scheme-preset-name">${esc(n)}</span><button class="btn small" data-preset-load="${esc(n)}">Apply</button><button class="btn small ghost" data-preset-del="${esc(n)}" title="Delete preset" aria-label="Delete preset ${esc(n)}">${icon("delete")}</button></span>`;
      }).join("")}</div>`
    : "";
}

/* ---- theme screen (pop-up inside the app window) ---- */
function themeScreenHtml() {
  const theme = S.settings?.theme || "default";
  return `
      <div class="field"><label>Colour scheme</label>
        <div class="seg" id="set-theme">
          ${[["default", "Default"], ["custom", "New (custom)"]].map(([t, label]) => `<button class="${theme === t ? "active" : ""}" data-theme="${t}">${label}</button>`).join("")}
        </div>
        <span class="faint small">Default follows the light/dark toggle in the sidebar.</span></div>
      <div id="custom-scheme" style="${theme === "custom" ? "" : "display:none"}">
        <p class="hint">Flat colours only — no gradients in custom schemes. The app derives a full range of shades from your three colours (slightly shifted lightness values). Status colours (success / warning / error) stay as they are.</p>
        ${colorPickerHtml("primary", "Primary", customColors().primary)}
        ${colorPickerHtml("secondary", "Secondary", customColors().secondary)}
        ${colorPickerHtml("tertiary", "Tertiary", customColors().tertiary)}
        <div class="field"><label>Icons</label>
          <div class="seg" id="set-icon-variant">
            <button class="${customColors().iconVariant === "light" ? "active" : ""}" data-icon-variant="light">Light icons</button>
            <button class="${customColors().iconVariant === "dark" ? "active" : ""}" data-icon-variant="dark">Dark icons</button>
          </div>
          <span class="faint small">Light = the icons as on the default dark scheme; Dark = as on the default light scheme.</span></div>
        <div id="custom-scheme-preview">${customSchemeSwatchesHtml(customColors())}</div>
        ${powerUserFeaturesEnabled() ? tokenEditorHtml() : ""}
        <div class="field" style="margin-top:12px"><label>Preset</label>
          <input type="text" id="scheme-preset-name" placeholder="Preset name" style="max-width:200px">
          <button class="btn small" id="scheme-preset-save">Save preset</button>
          <button class="btn small ghost" id="scheme-reset">Reset colours</button>
          <span id="scheme-preset-msg" class="faint small"></span></div>
        <div id="scheme-presets-host"></div>
      </div>
`;
}
function openThemeScreen() {
  const root = openModal("Theme", themeScreenHtml(), [{ label: "Done", primary: true, onClick: closeModal }], icon("palette"));
  root.querySelector(".modal").classList.add("modal-theme");
  bindThemeScreen(root);
}
function bindThemeScreen(root) {
  const set = (key, value) => invoke("set_setting", { key, value }).catch((e) => toast(String(e), { err: true }));
  $("#set-theme", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-theme]"); if (!b) return;
    const v = b.dataset.theme;
    await set("theme", v);
    if (S.settings) S.settings.theme = v;
    if (S.meta) S.meta.theme = v;
    applyTheme(v);
    renderSideFoot();
    $$("#set-theme button", root).forEach((x) => x.classList.toggle("active", x === b));
    const panel = $("#custom-scheme", root);
    if (panel) panel.style.display = v === "custom" ? "" : "none";
  });
  // Custom scheme: reset to defaults, and save/load named presets.
  const refreshSchemePanel = () => {
    const c = customColors();
    for (const role of ["primary", "secondary", "tertiary"]) syncColorPicker(role, c[role]);
    $$("#set-icon-variant button", root).forEach((x) => x.classList.toggle("active", x.dataset.iconVariant === c.iconVariant));
    syncTokenRows(root);
    updateCustomSchemePreview();
    renderSchemePresets(root);
  };
  $("#scheme-reset", root)?.addEventListener("click", async () => {
    S.customColors = { ...DEFAULT_CUSTOM_COLORS };
    await persistCustomColors();
    refreshSchemePanel();
    const m = $("#scheme-preset-msg", root); if (m) m.textContent = "Colours reset to defaults.";
    toast("Custom colours reset");
  });
  $("#scheme-preset-save", root)?.addEventListener("click", async () => {
    const nameEl = $("#scheme-preset-name", root);
    const name = (nameEl?.value || "").trim();
    const msg = $("#scheme-preset-msg", root);
    if (!name) { if (msg) msg.textContent = "Give the preset a name first."; return; }
    const presets = readSchemePresets();
    presets[name] = customColors();
    await set("custom_scheme_presets", JSON.stringify(presets));
    if (S.settings) S.settings.customSchemePresets = presets;
    if (nameEl) nameEl.value = "";
    renderSchemePresets(root);
    if (msg) msg.textContent = `Preset “${name}” saved.`;
    toast(`Preset “${name}” saved`);
  });
  $("#scheme-presets-host", root)?.addEventListener("click", async (e) => {
    const load = e.target.closest("[data-preset-load]");
    const del = e.target.closest("[data-preset-del]");
    const presets = readSchemePresets();
    if (load) {
      const p = presets[load.dataset.presetLoad];
      if (!p) return;
      S.customColors = parseCustomColorsSetting(p);
      await persistCustomColors();
      refreshSchemePanel();
      toast(`Preset “${load.dataset.presetLoad}” applied`);
    } else if (del) {
      const name = del.dataset.presetDel;
      delete presets[name];
      await set("custom_scheme_presets", JSON.stringify(presets));
      if (S.settings) S.settings.customSchemePresets = presets;
      renderSchemePresets(root);
      toast(`Preset “${name}” deleted`);
    }
  });
  renderSchemePresets(root);
  bindColorPickers(root, (role, hex) => {
    const c = customColors();
    c[role] = hex;
    S.customColors = c;
    persistCustomColorsSoon();
    syncTokenRows(root);
  });
  $("#set-icon-variant", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-icon-variant]"); if (!b) return;
    const v = b.dataset.iconVariant === "dark" ? "dark" : "light";
    const c = customColors(); c.iconVariant = v; S.customColors = c;
    await persistCustomColors();
    $$("#set-icon-variant button", root).forEach((x) => x.classList.toggle("active", x === b));
  });
  bindTokenEditor(root);
}
/* Current on-screen value of a token as { hex, alpha 0-100 }. */
function tokenValue(key) {
  const c = customColors();
  const raw = String(c.overrides[key] || buildCustomTokens(c)[key] || getComputedStyle(document.documentElement).getPropertyValue(key)).trim();
  const m8 = raw.match(/#([0-9a-f]{6})([0-9a-f]{2})\b/i);
  if (m8) return { hex: `#${m8[1].toLowerCase()}`, alpha: Math.round(parseInt(m8[2], 16) / 2.55) };
  const rgba = raw.match(/rgba\([^,]+,[^,]+,[^,]+,\s*([\d.]+)\s*\)/i);
  const hex6 = raw.match(/#[0-9a-f]{6}\b|#[0-9a-f]{3}\b/i);
  const hex = rgba ? parseColorValue(raw.slice(raw.indexOf("rgba"))) : validHex(hex6?.[0]);
  return { hex: hex || "#000000", alpha: rgba ? Math.round(+rgba[1] * 100) : 100 };
}
function tokenEditorHtml() {
  const row = ([key, label]) => `<div class="token-row" data-token="${key}">
    <button type="button" class="token-swatch" aria-label="${esc(label)} colour picker"><span></span></button>
    <span class="token-name">${esc(label)}<code>${key}</code></span>
    <input type="text" class="color-hex" data-token-hex spellcheck="false" aria-label="${esc(label)} colour value">
    <label class="token-alpha">Opacity <input type="range" min="0" max="100" data-token-alpha aria-label="${esc(label)} opacity"></label>
    <button type="button" class="btn small ghost" data-token-reset>Auto</button>
  </div>`;
  return `<details class="token-editor" open><summary>Power user: every colour token</summary>
    <p class="hint">A token you change stays fixed. The others keep following your three colours. “Auto” hands one back. If the app becomes unreadable, press Ctrl+Shift+Backspace to clear all token changes.</p>
    <p class="token-warning" data-token-warning hidden>Text is very hard to read against the background.</p>
    ${THEME_TOKEN_GROUPS.map(([name, list]) => `<h3>${esc(name)}</h3>${list.map(row).join("")}`).join("")}
    <button type="button" class="btn small ghost" data-token-reset-all>Reset all tokens</button>
  </details>`;
}
function syncTokenRows(root) {
  const over = customColors().overrides;
  root.querySelectorAll("[data-token]").forEach((row) => {
    const key = row.dataset.token;
    const { hex, alpha } = tokenValue(key);
    const full = alpha >= 100 ? hex : hex + Math.round(alpha * 2.55).toString(16).padStart(2, "0");
    row.querySelector(".token-swatch span").style.background = full;
    const input = row.querySelector("[data-token-hex]");
    if (document.activeElement !== input) input.value = hex;
    row.querySelector("[data-token-alpha]").value = alpha;
    row.querySelector("[data-token-reset]").disabled = !over[key];
    row.classList.toggle("changed", !!over[key]);
  });
  const warn = root.querySelector("[data-token-warning]");
  if (warn) {
    const [a, b] = [luminanceOf(tokenValue("--text").hex), luminanceOf(tokenValue("--bg").hex)];
    warn.hidden = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) >= 3;
  }
}
function setTokenOverride(root, key, hex, alpha) {
  const c = customColors();
  if (hex === null) delete c.overrides[key];
  else c.overrides[key] = alpha >= 100 ? hex : hex + Math.round(alpha * 2.55).toString(16).padStart(2, "0");
  S.customColors = c;
  persistCustomColorsSoon();
  syncTokenRows(root);
}
function clearTokenOverrides() {
  S.customColors = { ...customColors(), overrides: {} };
  persistCustomColorsSoon();
}
function bindTokenEditor(root) {
  root.querySelectorAll("[data-token]").forEach((row) => {
    const key = row.dataset.token;
    const label = row.querySelector(".token-name").firstChild.textContent;
    const input = row.querySelector("[data-token-hex]");
    row.querySelector(".token-swatch").addEventListener("click", (e) => {
      e.stopPropagation();
      if ($("#color-pop")?.dataset.role === key) { closeColorPop(); return; }
      openColorPop(e.currentTarget, key, label, (_, hex) => setTokenOverride(root, key, hex, tokenValue(key).alpha), tokenValue(key).hex);
    });
    input.addEventListener("change", () => {
      const hex = parseColorValue(input.value);
      if (!hex) { input.value = tokenValue(key).hex; return; }
      setTokenOverride(root, key, hex, tokenValue(key).alpha);
    });
    row.querySelector("[data-token-alpha]").addEventListener("input", (e) => setTokenOverride(root, key, tokenValue(key).hex, +e.target.value));
    row.querySelector("[data-token-reset]").addEventListener("click", () => { closeColorPop(); setTokenOverride(root, key, null); });
  });
  root.querySelector("[data-token-reset-all]")?.addEventListener("click", () => { closeColorPop(); clearTokenOverrides(); syncTokenRows(root); });
  syncTokenRows(root);
}
document.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey && e.shiftKey && e.key === "Backspace")) return;
  if (!powerUserFeaturesEnabled() || (S.settings?.theme || "default") !== "custom") return;
  e.preventDefault();
  clearTokenOverrides();
  const back = $("#modal-backdrop");
  if (back?.querySelector("[data-token]")) syncTokenRows(back);
  toast("Token changes cleared");
});

/* ---- sidebar ---- */
function setCollapsed(c, persist = true) {
  S.collapsed = c;
  document.body.classList.toggle("sidebar-collapsed", c);
  if (persist) invoke("set_setting", { key: "sidebar_collapsed", value: c ? "1" : "0" }).catch(() => {});
}
/* Jobs belonging to the section currently on screen (main vs Hidden). */
function dlJobsForMode() {
  return (S.downloads.jobs || []).filter((j) => !!j.hidden === !!S.hiddenMode);
}
/* Active (not finished/failed) job count for the Downloads nav badge:
   EVERYTHING in the queue — running, waiting and paused — not just the
   currently-running one (with a whole series queued the badge showed
   "1" while dozens were queued behind it). */
function dlActiveCount() {
  return dlJobsForMode().filter((j) => j.state === "running" || j.state === "queued" || j.state === "paused").length;
}
function renderNav() {
  const nav = $("#nav");
  nav.innerHTML = "";
  const dlCount = dlActiveCount();
  // Hidden mode has its OWN sidebar (Library / Recents / Browse /
  // Downloads), but visibility follows the shared sidebar settings: a tab
  // hidden in Settings → Sidebar stays hidden here too. Library always
  // remains (it's the section's landing tab).
  // Hidden tabs follow the SHARED sidebar order (Settings → Sidebar):
  // a hardcoded list here ignored the user's reorder, so Hidden showed
  // a different order than the main app.
  const hiddenTabKeys = ["library", "recents", "browse", "downloads"];
  const orderedHidden = (S.navOrder || []).filter((k) => hiddenTabKeys.includes(k));
  const tabKeys = S.hiddenMode ? (orderedHidden.length ? orderedHidden : hiddenTabKeys) : S.navOrder;
  for (const key of tabKeys) {
    // Settings lives at the bottom of the sidebar (see renderSideFoot), and
    // Hidden has no sidebar entry at all — neither appears in the main list.
    if (key === "settings" || key === "hidden") continue;
    if (S.navHidden.has(key) && !(S.hiddenMode && key === "library")) continue;
    const t = TABS[key];
    if (!t) continue;
    const b = document.createElement("button");
    const isActive = S.tab === key && !S.manga && !S.reader;
    b.className = "nav-item" + (isActive ? " active" : "");
    b.title = S.collapsed ? t.label : "";
    b.dataset.tab = key;
    b.innerHTML = `<span class="nav-icon">${navIcon(key, isActive)}</span><span class="nav-label">${esc(t.label)}${key === "downloads" && dlCount ? ` · ${dlCount}` : ""}</span>`;
    b.onclick = () => gotoTab(key);
    nav.appendChild(b);
  }
  renderSideFoot();
}
/* Sidebar footer: theme toggle + Settings, pinned to the bottom, icons only
   in both expanded and collapsed states. Expanded: theme left, Settings
   right. Collapsed rail: theme above Settings (flex column). */
function renderSideFoot() {
  const foot = $("#side-foot");
  if (!foot) return;
  const theme = S.settings?.theme || S.meta?.theme || "default";
  const resolved = resolvedTheme(theme);
  const isDefault = theme === "default";
  const pill = $("#server-pill");
  foot.innerHTML = "";
  const actions = document.createElement("div");
  actions.className = "side-foot-actions";
  // Theme toggle: only in the built-in "Default" scheme.
  if (isDefault) {
    const tb = document.createElement("button");
    tb.className = "side-foot-btn";
    tb.id = "theme-toggle";
    tb.title = resolved === "light" ? "Switch to dark mode" : "Switch to light mode";
    tb.setAttribute("aria-label", tb.title);
    tb.innerHTML = `<span class="nav-icon">${icon("brightness6")}</span>`;
    // The glyph is the same half-filled circle in both states (Material
    // brightness_6); the tooltip names the mode you'd switch TO.
    tb.onclick = async () => {
      const next = resolvedTheme(S.settings?.theme || S.meta?.theme || "default") === "light" ? "dark" : "light";
      S.defaultThemeMode = next;
      if (S.settings) S.settings.theme = "default";
      if (S.meta) S.meta.theme = "default";
      await invoke("set_setting", { key: "theme", value: "default" }).catch(() => {});
      await invoke("set_setting", { key: "default_theme_mode", value: next }).catch(() => {});
      applyTheme("default");
      renderSideFoot();
    };
    actions.appendChild(tb);
  }
  if (S.hiddenMode) {
    // Lock sits CENTERED between the theme toggle and Settings
    // (expanded: theme, spacer, lock, spacer, settings — the lock is
    // the row's midpoint; collapsed rail: theme, lock, settings). A
    // single spacer after the lock left it hugging the theme button.
    // Settings and theme stay shared/available inside Hidden.
    const preSpacer = document.createElement("span");
    preSpacer.className = "spacer";
    actions.appendChild(preSpacer);
    const lb = document.createElement("button");
    lb.className = "side-foot-btn";
    lb.title = "Lock Hidden & exit to the main app";
    lb.setAttribute("aria-label", "Lock Hidden and exit");
    lb.innerHTML = `<span class="nav-icon">${navIcon("hidden", false)}</span>`;
    lb.onclick = () => exitHiddenMode();
    actions.appendChild(lb);
  }
  const spacer = document.createElement("span");
  spacer.className = "spacer";
  actions.appendChild(spacer);
  const sb = document.createElement("button");
  const settingsActive = S.tab === "settings" && !S.manga && !S.reader;
  sb.className = "side-foot-btn" + (settingsActive ? " active" : "");
  sb.title = "Settings";
  sb.setAttribute("aria-label", "Settings");
  sb.dataset.tab = "settings";
  sb.innerHTML = `<span class="nav-icon">${navIcon("settings", settingsActive)}</span>`;
  sb.onclick = () => gotoTab("settings");
  actions.appendChild(sb);
  foot.appendChild(actions);
  // Extension-server status (“Extensions ready”, …) sits below the icons.
  if (pill) foot.appendChild(pill);
}
function resolvedTheme(pref) {
  if (pref === "custom") return "dark";
  if (pref === "dark" || pref === "light") return pref;
  if (pref === "default") return S.defaultThemeMode === "light" ? "light" : "dark";
  return window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
}
function showView(name) {
  $$(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${name}`));
  renderNav();
}
/* Search terms are never remembered across navigation (Todo.md): clearing
   here keeps every search box empty on arrival. Direct navigations that
   explicitly seed a term (meta search, listing search) set their
   state AFTER calling showView/render, so they are not clobbered. */
function clearSearchTerms() {
  S.libQuery = ""; S.hiddenQuery = "";
  S.browseSearchQuery = ""; S.browseSearchHits = null;
  S.browseQuery = ""; S.sourceFilter = ""; S.extFilter = "";
  S.settingsQuery = ""; S.chapterQuery = "";
}
/* Drops every partition-shaped cache so the next render refetches for the
   section we're entering (library/shelves/sources/extensions are fetched
   per-partition; stale main data must never render inside Hidden). */
function resetPartitionCaches() {
  S._libValid = false; S.library = []; S.categories = [];
  S.sources = []; S.curSource = null;
  S.browseResults = []; S.browseHasNext = false; S.browseSearchHits = null; S.browseSearchQuery = "";
  S.exts = []; S.lnPlugins = []; S.animeExts = [];
  S.extLoaded = { comics: false, novels: false, anime: false };
  S._hiddenLoaded = false;
  renderLibrary._kind = null;
}
async function enterHiddenMode() {
  S.hiddenMode = true;
  document.body.classList.add("hidden-mode");
  resetPartitionCaches();
  S.tab = "library";
  renderNav();
  await gotoTab("library");
  refreshDownloads();
}
async function exitHiddenMode() {
  await invoke("lock_hidden").catch(() => {});
  S.hiddenUnlocked = false;
  S.hiddenMode = false;
  document.body.classList.remove("hidden-mode");
  resetPartitionCaches();
  S.tab = "library";
  renderNav();
  toast("Hidden section locked");
  await gotoTab("library");
  refreshDownloads();
}
async function gotoTab(tab) {
  // Inside Hidden, Stats doesn't exist (it's not one of the section's
  // tabs) — send the user to the exit button. Settings DOES open: settings
  // (and theme) are shared with the main app by design.
  if (S.hiddenMode && tab === "stats") {
    toast("Stats live in the main app — use the lock button in the sidebar foot to exit Hidden", { err: true });
    return;
  }
  S.manga = null; S.reader = null;
  clearSearchTerms();
  // History merged into Recents: stale saved tab/keybinds land there.
  if (tab === "history") tab = "recents";
  if (tab === "browse") S.browseTab = "sources";
  if (tab !== S.tab) S.tab = tab;
  showView(tab);
  if (tab === "library") await renderLibrary();
  else if (tab === "recents") await renderRecents();
  else if (tab === "browse") await renderBrowse();
  else if (tab === "downloads") renderDownloads();
  else if (tab === "stats") await renderStats();
  else if (tab === "hidden") await renderHidden();
  else if (tab === "settings") await renderSettings();
}

/* ---- modal / menu helpers ---- */
function openModal(title, bodyHtml, footButtons = [], titleIcon = "") {
  closeModal();
  const back = document.createElement("div");
  back.className = "modal-backdrop"; back.id = "modal-backdrop";
  // title === null renders a headless modal (no title row, no close
  // button) — the command bar is a bare search box; Esc / backdrop
  // click still close it.
  back.innerHTML = `<div class="modal${title == null ? " modal-bare" : ""}" role="dialog" aria-modal="true">
    ${title != null ? `<div class="modal-head"><h2>${titleIcon ? `${titleIcon} ` : ""}${esc(title)}</h2><button class="icon-btn" data-close aria-label="Close">${icon("close")}</button></div>` : ""}
    <div class="modal-body">${bodyHtml}</div>
    ${footButtons.length ? `<div class="modal-foot"></div>` : ""}
  </div>`;
  $("#modal-root").appendChild(back);
  refreshPlayerPopupCutout(); // a modal over the player must cover the video, not sit behind it
  const closeBtn = back.querySelector("[data-close]");
  if (closeBtn) closeBtn.onclick = closeModal;
  back.addEventListener("mousedown", (e) => { if (e.target === back) closeModal(); });
  const foot = back.querySelector(".modal-foot");
  for (const b of footButtons) {
    const btn = document.createElement("button");
    btn.className = "btn" + (b.primary ? " primary" : "") + (b.danger ? " danger" : "");
    btn.textContent = b.label; btn.onclick = () => b.onClick?.();
    foot.appendChild(btn);
  }
  return back;
}
function closeModal() { closeColorPop(); $("#modal-backdrop")?.remove(); refreshPlayerPopupCutout(); }
let _menuAnchorEl = null;
function openMenu(anchor, items, opts = {}) {
  // Re-clicking the anchor that opened this menu closes it (toggle).
  // The document mousedown closer must also leave the anchor alone
  // (see its handler) — otherwise the mousedown closes the menu and
  // the click immediately reopens it, so it could never be closed by
  // clicking its own dropdown button again.
  if (!opts.keepOpen && _menuAnchorEl && _menuAnchorEl === anchor) { closeMenu(); return; }
  closeMenu();
  _menuAnchorEl = anchor;
  const m = document.createElement("div");
  m.className = "menu"; m.id = "ctx-menu";
  if (opts.keepOpen) m.dataset.keepOpen = "1";
  for (const it of items) {
    // NOTE: no `m.innerHTML +=` here — re-serializing the menu would
    // destroy the onclick handlers already assigned to earlier items
    // (that made every item above a separator dead: "only delete works").
    if (it.sep) { const s = document.createElement("div"); s.className = "sep"; m.appendChild(s); continue; }
    const b = document.createElement("button");
    b.className = "item" + (it.danger ? " danger" : "") + (it.selected ? " sort-selected" : "");
    if (it.keyValue) b.dataset.keyValue = it.keyValue;
    b.innerHTML = `${it.icon ? `<span class="menu-ic">${typeof it.icon === "string" && it.icon.startsWith("<svg") ? it.icon : icon(it.icon, it.outline ? { outline: true } : {})}</span>` : ""}<span>${esc(it.label)}</span>${it.trailing ? `<span class="sort-dir">${it.trailing}</span>` : ""}`;
    b.onclick = () => {
      if (!opts.keepOpen) closeMenu();
      // Menu actions must never fail silently (a rejected invoke used
      // to read as "that menu item does nothing"): surface it.
      try {
        const r = it.onClick?.();
        if (r && typeof r.catch === "function") r.catch((err) => toast(String(err), { err: true }));
      } catch (err) { toast(String(err), { err: true }); }
    };
    m.appendChild(b);
  }
  document.body.appendChild(m);
  const r = anchor.getBoundingClientRect();
  m.style.left = `${Math.min(r.left, innerWidth - 250)}px`;
  m.style.top = `${Math.min(r.bottom + 6, innerHeight - m.offsetHeight - 10)}px`;
  // Paint over the native player window when a menu opens in the
  // player (chapter ⋯ menu, dropdowns) — otherwise the video covers it.
  refreshPlayerPopupCutout();
}
function closeMenu() { $("#ctx-menu")?.remove(); _menuAnchorEl = null; refreshPlayerPopupCutout(); }
/* ---- rounded dropdown buttons (app-wide) ----
   Native <select> popups are OS-rendered and cannot be given rounded corners
   in WebView2/Chromium, so every dropdown is a pill button opening the
   app-drawn (rounded) menu. Options are [value, label] pairs; the chosen
   value is read from the button's dataset and changes fire `onChange`. */
function selectBtnHtml(id, options, value, opts = {}) {
  const cur = options.find(([v]) => String(v) === String(value)) || options[0];
  const label = cur ? cur[1] : "";
  const data = options.map(([v, l]) => `${esc(String(v))}=${esc(String(l))}`).join("\n");
  return `<button type="button" class="btn select-btn" id="${esc(id)}" data-select-value="${esc(String(value ?? (cur ? cur[0] : "")))}" data-select-options="${esc(data)}" title="${esc(opts.title || "")}" aria-label="${esc(opts.ariaLabel || id)}" ${opts.style ? `style="${esc(opts.style)}"` : ""}><span class="select-btn-label">${esc(label)}</span><span class="sel-chev-static">${icon("arrowDropDown")}</span></button>`;
}
function bindSelectBtn(btn, onChange) {
  if (!btn) return;
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    const existing = $("#ctx-menu");
    if (existing && existing.dataset.forSelect === btn.id) { closeMenu(); return; }
    const options = (btn.dataset.selectOptions || "").split("\n").filter(Boolean).map((line) => {
      const i = line.indexOf("=");
      return [line.slice(0, i), line.slice(i + 1)];
    });
    const items = options.map(([v, l]) => ({
      label: l, keyValue: v, selected: String(v) === String(btn.dataset.selectValue),
      onClick: () => {
        btn.dataset.selectValue = String(v);
        const lab = btn.querySelector(".select-btn-label");
        if (lab) lab.textContent = l;
        onChange(String(v));
      },
    }));
    openMenu(btn, items);
    const m = $("#ctx-menu");
    if (m) m.dataset.forSelect = btn.id;
  });
}
document.addEventListener("mousedown", (e) => {
  const m = $("#ctx-menu");
  // Don't close on mousedown on the menu's own anchor: its click
  // handler toggles (openMenu / select buttons), and closing here
  // would just make the click reopen it.
  if (m && !m.contains(e.target) && !(_menuAnchorEl && _menuAnchorEl.contains(e.target))) closeMenu();
  const cp = $("#color-pop");
  if (cp && !cp.contains(e.target) && !e.target.closest?.("[data-color-swatch]")) closeColorPop();
});

/* ---- server pill ---- */
function renderServerPill() {
  const pill = $("#server-pill");
  const s = S.server;
  if (!s) { pill.innerHTML = ""; return; }
  const dot = s.state === "running" ? "running" : s.state === "failed" ? "failed" : ["installing", "starting"].includes(s.state) ? "busy" : "";
  const txt = { running: "Extensions ready", notInstalled: "Set up extensions", installing: `Setting up… ${Math.round((s.frac || 0) * 100)}%`, stopped: "Server stopped", starting: "Starting server…", failed: "Server error" }[s.state] || s.state;
  pill.innerHTML = `<span class="server-dot ${dot}"></span><span class="side-foot-text">${esc(txt)}</span>`;
  pill.title = s.manageServer ? `Built-in extension server: ${txt}` : `Custom server: ${s.baseUrl}`;
  pill.onclick = () => gotoTab("settings");
}


/* ---- library ---- */
function compareLib(a, b) {
  const asc = S.sortAsc;
  const t = (x, y) => (x < y ? -1 : x > y ? 1 : 0);
  let p = 0;
  switch (S.sort) {
    case "title": p = t(a.title.toLowerCase(), b.title.toLowerCase()); break;
    case "last_read": p = t(a.lastRead, b.lastRead); break;
    case "latest_chapter": p = t(a.latestChapter, b.latestChapter); break;
    case "total_chapters": p = t(a.total, b.total); break;
    case "added": p = t(a.added, b.added); break;
    case "date_fetched": p = t(a.dateFetched, b.dateFetched); break;
    case "unread": {
      if (a.unread === b.unread) p = 0;
      else if (a.unread === 0) p = 1;
      else if (b.unread === 0) p = -1;
      else p = asc ? t(a.unread, b.unread) : t(b.unread, a.unread);
      if (p !== 0) return p;
      return t(a.title.toLowerCase(), b.title.toLowerCase()) || t(a.id, b.id);
    }
    case "drag_and_drop": {
      const ap = a.libOrder > 0, bp = b.libOrder > 0;
      if (ap && bp) p = t(a.libOrder, b.libOrder);
      else if (ap) p = -1; else if (bp) p = 1;
      else p = t(a.title.toLowerCase(), b.title.toLowerCase());
      return p || t(a.id, b.id);
    }
  }
  if (S.sort !== "drag_and_drop" && !asc) p = -p;
  return p || t(a.title.toLowerCase(), b.title.toLowerCase()) || t(a.id, b.id);
}
const LIB_SEARCH_FIELDS = [
  ["title", "Title"], ["author", "Author"], ["genres", "Tags"],
];
function libMatches(m, q, field = "title") {
  if (!q) return true;
  if (field === "author") return `${m.author || ""} ${m.artist || ""}`.toLowerCase().includes(q);
  if (field === "genres") return (m.genres || []).join(" ").toLowerCase().includes(q);
  return (m.title || "").toLowerCase().includes(q);
}
const BUILTIN_KIND_SHELVES = { novel: "Default Light Novels", anime: "Default Anime" };
/* Shelf 0 is ALWAYS "Default comics" — the kind only decides which shelf is
   *selected* by default (novel/anime → their builtin rows). Passing the
   current kind here used to relabel the comics shelf "lightnovel"/"anime"
   in the selector (Todo.md). Unknown ids fall back to the comics shelf. */
const shelfName = (id) => (id === 0 ? "Default comics" : (S.categories.find((c) => c.id === id)?.name ?? "Default comics"));
const isBuiltinKindShelf = (id) => id !== 0 && ["novel", "anime"].some((k) => shelfName(id) === BUILTIN_KIND_SHELVES[k] && S.categories.some((c) => c.id === id && c.name === BUILTIN_KIND_SHELVES[k]));
const defaultShelfIdForKind = (kind) => {
  if (kind === "novel" || kind === "anime") {
    const found = S.categories.find((c) => c.name === BUILTIN_KIND_SHELVES[kind]);
    if (found) return found.id;
  }
  return 0;
};
function cardHtml(m, opts = {}) {
  const id = m.id ?? m.mangaId;
  // draggable stays false even in manual-sort mode: the reorder is
  // pointer-driven (HTML5 drag is unreliable in WebView2, and a native
  // drag start would swallow the pointermove stream).
  return `<div class="card" data-id="${id}" draggable="false" title="${esc(m.title)}">
    ${m.unread > 0 ? `<span class="badge unread">${m.unread}</span>` : ""}
    <div class="cover-wrap">${coverImg(m.cover, m.title)}
      ${opts.inLibrary ? `<span class="badge lib">${icon("checkCircle")} In library</span>` : ""}
      ${opts.continueReading && m.unread > 0 ? `<button class="continue-btn" type="button" data-continue="${id}" title="${libKindOf(m) === "anime" ? "Continue watching - plays the oldest unwatched episode" : "Continue reading - opens the oldest unread chapter"}" aria-label="Continue ${libKindOf(m) === "anime" ? "watching" : "reading"} ${esc(m.title)}">${icon(libKindOf(m) === "anime" ? "play" : "menuBook")}</button>` : ""}
      ${opts.dismissWhen != null ? `<button type="button" class="card-dismiss" data-dismiss="${id}" data-dismiss-when="${opts.dismissWhen}" title="Remove from Recents" aria-label="Remove ${esc(m.title)} from Recents">${icon("close")}</button>` : ""}
    </div>
    <div class="card-title">${esc(m.title)}</div>
    ${opts.sub ? `<div class="card-sub">${esc(opts.sub)}</div>` : ""}
  </div>`;
}
function bindCards(root, items, onOpen, opts = {}) {
  const byId = new Map();
  for (const x of items) {
    const k = x.id ?? x.mangaId;
    if (!byId.has(k)) byId.set(k, x);
  }
  // Non-drag mode: ONE delegated handler set on the persistent root
  // instead of ~10 listeners per card (recreated on every grid render).
  // Semantics transplanted 1:1 from the per-card handlers below:
  // dismiss/continue presses never arm or trigger card open, mouseup
  // opens only when the press didn't move (<8px), click opens otherwise.
  // Draggable (manual-sort) mode keeps the per-element bindings further
  // down verbatim — HTML5 drag events don't delegate as faithfully.
  if (!opts.draggable) {
    let downAt = null;
    root.onmousedown = (e) => {
      if (e.target.closest("[data-dismiss]") || e.target.closest("[data-continue]")) { e.stopPropagation(); e.preventDefault(); return; }
      downAt = { x: e.clientX, y: e.clientY };
    };
    root.onmouseup = (e) => {
      if (e.target.closest("[data-dismiss]") || e.target.closest("[data-continue]")) { downAt = null; return; }
      const el = e.target.closest(".card");
      if (!el) { downAt = null; return; }
      if (!downAt || el.classList.contains("dragging")) return;
      const moved = Math.hypot(e.clientX - downAt.x, e.clientY - downAt.y);
      downAt = null;
      if (moved < 8) {
        const item = byId.get(+el.dataset.id);
        if (item) onOpen(item, el);
      }
    };
    root.onclick = (e) => {
      const dismissBtn = e.target.closest("[data-dismiss]");
      if (dismissBtn) {
        (async () => {
          try { await invoke("recents_dismiss", { mangaId: +dismissBtn.dataset.dismiss, when: +dismissBtn.dataset.dismissWhen }); } catch {}
          dismissBtn.closest(".card")?.remove();
        })();
        return;
      }
      const contBtn = e.target.closest("[data-continue]");
      if (contBtn) {
        const el = contBtn.closest(".card");
        if (!el || el.classList.contains("dragging")) return;
        const item = byId.get(+el.dataset.id);
        if (!item) return;
        const mid = item.id ?? item.mangaId;
        if (opts.onContinue) opts.onContinue(item, el);
        else continueReadingManga(mid);
        return;
      }
      const el = e.target.closest(".card");
      if (el && !el.classList.contains("dragging")) onOpen(byId.get(+el.dataset.id), el);
    };
    return;
  }
  // Draggable (manual-sort) mode: drop any delegated handlers a previous
  // non-drag bind left on this persistent root (they would fire alongside
  // the per-card ones below), and kill native HTML5 drag outright —
  // the reorder below is pointer-driven (HTML5 drag never starts
  // reliably in WebView2; see the settings sidebar drag).
  root.onmousedown = null; root.onmouseup = null; root.onclick = null;
  if (!root._libDragGuarded) {
    root._libDragGuarded = true;
    root.addEventListener("dragstart", (e) => e.preventDefault());
  }
  let suppressClickUntil = 0;
  root.querySelectorAll(".card").forEach((el) => {
    const id = +el.dataset.id;
    const item = byId.get(id);
    // Dismiss (Recents only): removes just this entry (backend-keyed by
    // its timestamp), never opens the card. Like Continue below, its
    // press must not arm the card's open/drag handlers.
    const dismissBtn = el.querySelector("[data-dismiss]");
    if (dismissBtn) {
      dismissBtn.addEventListener("mousedown", (e) => { e.stopPropagation(); e.preventDefault(); });
      dismissBtn.addEventListener("mouseup", (e) => { e.stopPropagation(); });
      dismissBtn.addEventListener("click", async (e) => {
        e.stopPropagation(); e.preventDefault();
        try { await invoke("recents_dismiss", { mangaId: +dismissBtn.dataset.dismiss, when: +dismissBtn.dataset.dismissWhen }); } catch {}
        el.remove();
      });
    }
    // Continue-reading button: its own action, never the card's. Stop the
    // press from arming a card open/drag (mouse handlers below + HTML5 drag
    // in manual-sort mode) and handle the click (incl. keyboard Enter) here.
    const contBtn = el.querySelector("[data-continue]");
    if (contBtn) {
      contBtn.addEventListener("mousedown", (e) => { e.stopPropagation(); e.preventDefault(); });
      contBtn.addEventListener("dragstart", (e) => { e.preventDefault(); e.stopPropagation(); });
      contBtn.addEventListener("mouseup", (e) => { e.stopPropagation(); });
      contBtn.addEventListener("click", (e) => {
        e.stopPropagation(); e.preventDefault();
        if (el.classList.contains("dragging") || !item) return;
        const mid = item.id ?? item.mangaId;
        if (opts.onContinue) opts.onContinue(item, el);
        else continueReadingManga(mid);
      });
    }
    let downAt = null;
    el.addEventListener("mousedown", (e) => { downAt = { x: e.clientX, y: e.clientY }; });
    el.addEventListener("mouseup", (e) => {
      if (e.target.closest?.("[data-continue]")) { downAt = null; return; }
      if (!downAt || el.classList.contains("dragging")) return;
      const moved = Math.hypot(e.clientX - downAt.x, e.clientY - downAt.y);
      downAt = null;
      if (moved < 8 && item) onOpen(item, el);
    });
    el.addEventListener("click", (e) => {
      if (e.target.closest?.("[data-continue]")) return;
      if (Date.now() < suppressClickUntil) return; // just finished a drag
      if (!el.classList.contains("dragging")) onOpen(item, el);
    });
    if (opts.draggable) {
      // Pointer-event drag reorder (same approach as Settings → Sidebar):
      // HTML5 drag-and-drop never starts reliably in WebView2, which is
      // why library drag reorder did nothing. Press, move past a small
      // threshold to start (the card follows the pointer), hit-test the
      // card rects to find the insertion point, release to commit.
      // Pointer capture keeps move/up flowing to this card off-element.
      let pDrag = null; // { fromIdx, startX, startY, active, rects }
      const clearDragMarks = () => root.querySelectorAll(".card").forEach((c) => c.classList.remove("drop-target"));
      const dropIndexAt = (clientX, clientY) => {
        const rects = pDrag.rects;
        let insertAt = rects.length;
        for (let idx = 0; idx < rects.length; idx++) {
          const r = rects[idx];
          const cy = r.top + r.height / 2, cx = r.left + r.width / 2;
          const afterCard = clientY > cy + r.height * 0.3 || (Math.abs(clientY - cy) <= r.height * 0.3 && clientX > cx);
          if (!afterCard) { insertAt = idx; break; }
          insertAt = idx + 1;
        }
        return insertAt;
      };
      const markDropAt = (clientX, clientY) => {
        const cards = [...root.querySelectorAll(".card")];
        const insertAt = dropIndexAt(clientX, clientY);
        clearDragMarks();
        const target = cards[Math.min(insertAt, cards.length - 1)];
        if (target && target !== el) target.classList.add("drop-target");
        return insertAt;
      };
      el.addEventListener("pointerdown", (e) => {
        if (e.button !== 0) return;
        if (e.target.closest?.("[data-continue]") || e.target.closest?.("[data-dismiss]")) return;
        try { el.setPointerCapture(e.pointerId); } catch {}
        pDrag = { fromIdx: items.findIndex((x) => (x.id ?? x.mangaId) === id), startX: e.clientX, startY: e.clientY, active: false, rects: null };
      });
      el.addEventListener("pointermove", (e) => {
        if (!pDrag) return;
        const dx = e.clientX - pDrag.startX, dy = e.clientY - pDrag.startY;
        if (!pDrag.active) {
          if (Math.hypot(dx, dy) < 6) return;
          pDrag.active = true;
          pDrag.rects = [...root.querySelectorAll(".card")].map((c) => c.getBoundingClientRect());
          el.classList.add("dragging");
          el.style.zIndex = "6";
        }
        el.style.transform = `translate(${dx}px, ${dy}px)`;
        markDropAt(e.clientX, e.clientY);
      }, { passive: true });
      const endDrag = async (e) => {
        if (!pDrag) return;
        const wasActive = pDrag.active;
        const fromIdx = pDrag.fromIdx;
        pDrag = null;
        el.classList.remove("dragging");
        el.style.transform = "";
        el.style.zIndex = "";
        clearDragMarks();
        if (!wasActive || fromIdx < 0) return;
        suppressClickUntil = Date.now() + 400;
        // Recompute with the rects snapshot from drag start.
        const rects = [...root.querySelectorAll(".card")].map((c) => c.getBoundingClientRect());
        pDrag = { rects };
        const insertAt = dropIndexAt(e.clientX, e.clientY);
        pDrag = null;
        if (insertAt === fromIdx || insertAt === fromIdx + 1) return; // dropped back home
        const ids = items.map((x) => x.id ?? x.mangaId);
        const [moved] = ids.splice(fromIdx, 1);
        ids.splice(insertAt > fromIdx ? insertAt - 1 : insertAt, 0, moved);
        await invoke("set_library_order", { ids });
        toast("Library order updated");
        await renderLibrary();
      };
      el.addEventListener("pointerup", (e) => { endDrag(e); });
      el.addEventListener("pointercancel", () => {
        pDrag = null;
        el.classList.remove("dragging");
        el.style.transform = "";
        el.style.zIndex = "";
        clearDragMarks();
      });
    }
  });
}


// Commands whose success changes library/covers/categories data the
// Library tab renders (incl. per-chapter read/download state). The
// invoke wrapper drops the cache on any of these; everything else
// (progress ticks included would thrash it, so they are listed here
// explicitly rather than invalidating on every write).
const LIB_INVALIDATING_CMDS = new Set([
  "clear_manga_reader", "create_category", "delete_category", "delete_chapter_download",
  "fetch_chapters", "import_downloaded", "mark_all_read", "mark_chapter_read",
  "mark_previous", "migrate_series", "move_category", "open_entry",
  "queue_chapter_download", "refresh_library_meta", "refresh_manga",
  "remove_from_library", "rename_category", "restore_backup",
  "set_chapter_bookmark", "set_chapter_progress", "set_episode_progress",
  "set_favorite", "set_hidden", "set_source_hidden", "set_library_order", "set_manga_audio_pref",
  "set_manga_auto_download", "set_manga_category", "set_manga_quality_pref",
  "set_manga_reader", "set_novel_reader", "update_library",
]);
async function refreshLibraryData(force = false) {
  // Cached after the first fetch: tab switches, back-navigation and
  // re-renders reuse S.library/S.categories instantly instead of two
  // IPC round-trips (the full library payload) every time.
  if (!force && S._libValid && S.library) return;
  // Independent reads - fetch concurrently instead of serially. Scoped to
  // the section on screen (Hidden has its own library + shelves).
  const [lib, cats] = await Promise.all([
    invoke("get_library", { hiddenScope: !!S.hiddenMode }),
    invoke("get_categories", { hiddenScope: !!S.hiddenMode }),
  ]);
  S.library = lib || [];
  S.categories = cats || [];
  S._libValid = true;
}
const LIB_KINDS = [["manga", "Manga"], ["novel", "Light novel"], ["anime", "Anime"]];
/* Kind of a library row. The DTO carries `kind`, but be liberal: older rows
   may only have `source` — derive from the prefix like the backend does. */
const libKindOf = (m) => {
  if (!m) return "manga";
  if (m.kind) return m.kind;
  if (m.source && m.source.startsWith("lnreader:")) return "novel";
  if (m.source && m.source.startsWith("anime:")) return "anime";
  return "manga";
};
/* The shelf a card belongs to. DTOs carry `categoryId`; tolerate a missing
   field by treating it as shelf 0 rather than filtering the card away. */
const libCategoryOf = (m) => (m && typeof m.categoryId === "number" ? m.categoryId : 0);
function libKindPillsHtml() {
  const counts = { manga: 0, novel: 0, anime: 0 };
  for (const m of S.library) counts[libKindOf(m)] = (counts[libKindOf(m)] || 0) + 1;
  return `<div class="kind-pills" id="lib-kinds">${LIB_KINDS.map(([k, label]) =>
    `<button type="button" class="pill-toggle ${S.libKind === k ? "on" : ""}" data-lib-kind="${k}" aria-pressed="${S.libKind === k ? "true" : "false"}">${esc(label)} <span class="n">(${counts[k] || 0})</span></button>`).join("")}</div>`;
}
function libFiltered() {
  const q = S.libQuery.trim().toLowerCase();
  return S.library.filter((m) =>
    libKindOf(m) === S.libKind &&
    (libCategoryOf(m) === S.libCat) &&
    libMatches(m, q, S.libSearchField) && (!S.onlyUnread || m.unread > 0));
}
async function renderLibrary() {
  const root = $("#view-library");
  await refreshLibraryData();
  // Landing on a kind: default to that kind's default shelf (Default comics /
  // Default Light Novels / Default Anime) unless a shelf with this kind's
  // series is already selected.
  if (renderLibrary._kind !== S.libKind) {
    renderLibrary._kind = S.libKind;
    const shelfIds = [0, ...S.categories.map((c) => c.id)];
    const selHasKind = S.library.some((m) => libKindOf(m) === S.libKind && libCategoryOf(m) === S.libCat);
    if (!shelfIds.includes(S.libCat) || !selHasKind) S.libCat = defaultShelfIdForKind(S.libKind);
  }
  const q = S.libQuery.trim().toLowerCase();
  let items = libFiltered();
  items = [...items].sort(compareLib);
  const manual = S.sort === "drag_and_drop";
  const counts = new Map();
  for (const m of S.library) counts.set(libCategoryOf(m), (counts.get(libCategoryOf(m)) || 0) + 1);
  root.innerHTML = `
    <div class="view-head"><h1>${S.hiddenMode ? "Hidden · Library" : "Library"}</h1><span class="subtitle">${items.length} series</span><div class="spacer"></div>
      <span class="spin-row" id="lib-progress"></span>
    </div>
    ${libKindPillsHtml()}
    ${serverBannerHtml()}
    <div class="toolbar">
      <div class="search-box has-field"><input type="search" id="lib-q" placeholder="Search ${esc((LIB_SEARCH_FIELDS.find(([k]) => k === S.libSearchField) || LIB_SEARCH_FIELDS[0])[1].toLowerCase())}…" value="${esc(S.libQuery)}">${selectBtnHtml("lib-q-field", LIB_SEARCH_FIELDS, S.libSearchField, { title: "Search by field", ariaLabel: "Search by field" })}</div>
      ${selectBtnHtml("lib-shelf", [`0`, ...S.categories.map((c) => String(c.id))].map((cid) => [cid, `${shelfName(+cid)} (${counts.get(+cid) || 0})`]), String(S.libCat), { title: "Shelf", ariaLabel: "Shelf" })}
      <button class="btn" id="lib-sort" title="Sort library — pick a field; click the selected field again to flip direction. Click away or press Esc to close.">${icon("label")} ${(SORTS.find(([k]) => k === S.sort) || SORTS[0])[1]}${manual ? "" : `<span class="sort-arrow">${icon(S.sortAsc ? "arrowUp" : "arrowDown", { cls: "ic ic-sm" })}</span>`}</button>
      <button class="pill-toggle ${S.onlyUnread ? "on" : ""}" id="lib-unread" aria-pressed="${S.onlyUnread ? "true" : "false"}"><span class="pill-dot"></span>${S.libKind === "anime" ? "Unwatched only" : "Unread only"}</button>
      <button class="btn" id="lib-update" ${S.updating ? "disabled" : ""}>${icon("refresh")} Update library</button>
    </div>
    <div id="lib-body">${libraryBodyHtml(items, manual)}</div>`;
  const qInput = $("#lib-q", root);
  qInput.oninput = debounce(() => {
    S.libQuery = qInput.value;
    renderLibraryBodyOnly();
  }, 160);
  // Sort picker: stays open while picking. Every *new* field defaults to
  // ascending; clicking the already-selected field flips to descending
  // (and back). The menu closes on click-away / Escape / re-clicking the
  // sort button — never on a selection.
  async function applySort(key) {
    if (key === S.sort && key !== "drag_and_drop") {
      S.sortAsc = !S.sortAsc;
    } else {
      S.sort = key;
      S.sortAsc = key !== "drag_and_drop"; // always ascending for a new field
    }
    await invoke("set_setting", { key: "library_sort", value: S.sort });
    await invoke("set_setting", { key: "library_sort_ascending", value: S.sortAsc ? "1" : "0" });
    await renderLibrary();
    // Re-open the menu over the freshly rendered button so picking can
    // continue without re-clicking.
    const btn = $("#lib-sort", root);
    if (btn && $("#ctx-menu")?.dataset.keepOpen === "1") openSortMenu(btn);
  }
  function openSortMenu(anchor) {
    const items = SORTS.map(([k, l]) => {
      const selected = k === S.sort;
      const arrow = selected && k !== "drag_and_drop" ? icon(S.sortAsc ? "arrowUp" : "arrowDown", { cls: "ic ic-sm" }) : "";
      return {
        label: l,
        keyValue: k,
        selected,
        trailing: arrow,
        onClick: () => applySort(k),
      };
    });
    openMenu(anchor, items, { keepOpen: true });
  }
  $("#lib-sort", root)?.addEventListener("click", (e) => {
    e.stopPropagation();
    const existing = $("#ctx-menu");
    if (existing && existing.dataset.keepOpen === "1") { closeMenu(); return; }
    openSortMenu(e.currentTarget);
  });
  $("#lib-unread", root).onclick = (e) => {
    S.onlyUnread = !S.onlyUnread;
    e.currentTarget.classList.toggle("on", S.onlyUnread);
    e.currentTarget.setAttribute("aria-pressed", S.onlyUnread ? "true" : "false");
    renderLibraryBodyOnly();
  };
  bindSelectBtn($("#lib-shelf", root), (v) => { S.libCat = +v; renderLibraryBodyOnly(); });
  bindSelectBtn($("#lib-q-field", root), (v) => { S.libSearchField = v; renderLibrary(); });
  $("#lib-update", root).onclick = async () => {
    const kind = S.libKind;
    S.updating = true; renderLibrary();
    try { toast(await invoke("update_library", { hiddenScope: !!S.hiddenMode, kind })); } catch (e) { toast(String(e), { err: true }); }
    S.updating = false; await renderLibrary();
  };
  bindLibraryBody(items, manual);
  bindServerBanner();
  updateImportProgressUi();
  // Kind pills: switch kind AND landing shelf optimistically, then render.
  // Optimistic so a slow/failed library refetch can never leave the pill
  // looking dead (the backend refetch is the real fix for the hang, but the
  // UI must still respond instantly). `renderLibrary._kind` is primed so
  // its landing-shelf logic sees the new kind as already-current.
  root.querySelectorAll("[data-lib-kind]").forEach((b) => b.addEventListener("click", () => {
    const kind = b.dataset.libKind;
    if (!kind || kind === S.libKind) return;
    S.libKind = kind;
    S.libCat = defaultShelfIdForKind(kind);
    renderLibrary._kind = kind;
    // Instant visual feedback + body swap from cached data; renderLibrary()
    // then refetches and re-renders with fresh kind/shelf.
    root.querySelectorAll("[data-lib-kind]").forEach((x) => {
      const on = x.dataset.libKind === kind;
      x.classList.toggle("on", on);
      x.setAttribute("aria-pressed", on ? "true" : "false");
    });
    const host = $("#lib-body", root);
    const optimistic = libFiltered().sort(compareLib);
    if (host) {
      host.innerHTML = libraryBodyHtml(optimistic, S.sort === "drag_and_drop");
      bindLibraryBody(optimistic, S.sort === "drag_and_drop");
    }
    renderLibrary();
  }));
}
function libraryBodyHtml(items, manual, catLabel) {
  if (S.library.length === 0)
    return S.hiddenMode
      ? `<div class="empty"><div class="big">${navIcon("library", false, "ic ic-hero")}</div><h3>Nothing hidden yet</h3><p>Hide a series from the main app, move a whole source here from Hidden Browse, or add series from this section's own Browse.</p></div>`
      : `<div class="empty"><div class="big">${navIcon("library", false, "ic ic-hero")}</div><h3>Your library is empty</h3><p>Use Browse to find a series and add it.</p></div>`;
  if (items.length === 0) {
    const label = (LIB_KINDS.find(([k]) => k === S.libKind) || [])[1] || "series";
    const anyKind = S.library.some((m) => libKindOf(m) === S.libKind);
    const shelfLabel = shelfName(S.libCat);
    const hint = !anyKind
      ? (S.libKind === "novel"
          ? `No light novels yet — install the light-novel server in Settings → Extension servers, then add novels from Browse.`
          : S.libKind === "anime"
            ? `No anime yet — install an anime extension in Browse → Extensions, then add series from Browse.`
            : `No manga yet — add some from Browse.`)
      : S.libCat !== 0 && !S.library.some((m) => libKindOf(m) === S.libKind && libCategoryOf(m) === S.libCat) && anyKind
        ? `No ${label.toLowerCase()} on “${esc(shelfLabel)}”${S.libQuery ? ` matching “${esc(S.libQuery)}”` : ""} — switch the shelf above, or pick the kind's default shelf.`
        : `No ${label.toLowerCase()} on this shelf${S.libQuery ? ` matching “${esc(S.libQuery)}”` : ""} (yet).`;
    return `<div class="empty"><div class="big">${icon("search", { cls: "ic ic-hero" })}</div><h3>Nothing here</h3><p>${hint}</p></div>`;
  }
  return `<div class="grid">${items.map((m) => cardHtml(m, { draggable: manual, continueReading: true })).join("")}</div>`;
}
function renderLibraryBodyOnly() {
  const host = $("#lib-body"); if (!host) return;
  const items = libFiltered().sort(compareLib);
  host.innerHTML = libraryBodyHtml(items, S.sort === "drag_and_drop");
  bindLibraryBody(items, S.sort === "drag_and_drop");
}
function bindLibraryBody(items, manual) {
  const host = $("#lib-body"); if (!host) return;
  bindCards(host, items, (m) => openManga(m.id), { draggable: manual });
}
function updateImportProgressUi() {
  const el = $("#lib-progress"); if (!el) return;
  if (S.importing && S.importProgress) {
    const { done, total, label } = S.importProgress;
    el.innerHTML = `<span class="spinner"></span> Importing… ${done}/${total} ${esc(label || "")}`;
  } else el.innerHTML = "";
}


function serverBannerHtml() {
  const s = S.server;
  if (!s || !s.manageServer || s.state === "running") return "";
  if (s.state === "notInstalled")
    return `<div class="banner"><div class="banner-ic">${icon("extension")}</div><div class="grow"><strong>Set up extensions.</strong><div class="subtitle">Tachiyomi extensions run through Suwayomi-Server. The app can download it once (the exact size shows while it downloads) and run it silently in the background.</div></div><button class="btn primary" id="banner-setup">${icon("download")} Download & set up</button></div>`;
  if (s.state === "installing") {
    // First launch installs Suwayomi by default (backend kicks it off):
    // say so and thank the user for their patience while it downloads.
    const thanks = S._firstLaunchInstall
      ? `<div class="subtitle">Installing Suwayomi-Server for the first time — thank you for your patience!</div>`
      : "";
    return `<div class="banner"><span class="spinner"></span><div class="grow">${esc(s.message || "Setting up…")}${thanks}<div class="progress banner-progress"><div style="width:${Math.round((s.frac || 0) * 100)}%"></div></div></div></div>`;
  }
  if (s.state === "starting")
    return `<div class="banner"><span class="spinner"></span><div class="grow">Starting the extension server… first start can take a minute.</div></div>`;
  if (s.state === "stopped")
    return `<div class="banner warn"><div class="grow">The extension server is stopped.</div><button class="btn" id="banner-start">Start</button></div>`;
  if (s.state === "failed")
    return `<div class="banner err"><div class="grow">${esc(s.message)}</div><button class="btn" id="banner-retry">Try again</button></div>`;
  return "";
}
function updateServerBannerInPlace(prev, next) {
  // Swap just the banner node; a same-state progress tick (installing)
  // updates the bar/message in place without touching anything else.
  const banners = $$(".banner", document).filter((el) => el.querySelector("#banner-setup,#banner-start,#banner-retry") || el.querySelector(".spinner") || el.textContent.includes("extension server"));
  for (const el of banners) {
    const host = document.createElement("div");
    host.innerHTML = serverBannerHtmlFor(next);
    const fresh = host.firstElementChild;
    if (!fresh) { el.remove(); continue; }
    if (prev?.state === next?.state && next?.state === "installing") {
      const bar = el.querySelector(".banner-progress > div, .progress > div");
      const freshBar = fresh.querySelector(".progress > div");
      const msg = el.querySelector(".grow");
      const freshMsg = fresh.querySelector(".grow");
      if (bar && freshBar) bar.style.width = freshBar.style.width;
      if (msg && freshMsg) msg.childNodes[0].textContent = freshMsg.childNodes[0].textContent;
      continue;
    }
    el.replaceWith(fresh);
  }
  bindServerBanner();
}
function serverBannerHtmlFor(sv) {
  const save = S.server;
  S.server = sv;
  try { return serverBannerHtml(); } finally { S.server = save; }
}
function bindServerBanner() {
  // The banner is rendered by Library/Browse; bindServerBanner must be
  // called after every render that includes it (renderLibrary does now).
  // Previously only Browse bound it, so the Library "Download & set up"
  // button looked dead while the same action worked from Settings.
  const setup = $("#banner-setup");
  if (setup && !setup.dataset.bound) {
    setup.dataset.bound = "1";
    setup.addEventListener("click", async () => {
      if (setup.disabled) return;
      setup.disabled = true;
      try {
        await invoke("server_install");
        toast("Setting up Suwayomi-Server…");
      } catch (e) {
        toast(`Could not start Suwayomi setup: ${e}`, { err: true });
        setup.disabled = false;
      }
    });
  }
  const start = $("#banner-start");
  if (start && !start.dataset.bound) {
    start.dataset.bound = "1";
    start.addEventListener("click", async () => {
      if (start.disabled) return;
      start.disabled = true;
      try { await invoke("server_start"); }
      catch (e) { toast(`Could not start the server: ${e}`, { err: true }); start.disabled = false; }
    });
  }
  const retry = $("#banner-retry");
  if (retry && !retry.dataset.bound) {
    retry.dataset.bound = "1";
    retry.addEventListener("click", async () => {
      if (retry.disabled) return;
      retry.disabled = true;
      try {
        if (S.server?.installed) await invoke("server_start"); else await invoke("server_install");
      } catch (e) { toast(`Could not retry server setup: ${e}`, { err: true }); retry.disabled = false; }
    });
  }
}

async function openCategoriesModal() {
  await refreshLibraryData();
  const counts = new Map();
  for (const m of S.library) counts.set(m.categoryId, (counts.get(m.categoryId) || 0) + 1);
  const rows = S.categories.map((c, i) => {
    const builtin = isBuiltinKindShelf(c.id);
    return `
    <div class="row" data-cat-row="${c.id}">
      <button class="icon-btn" data-move="-1" ${i === 0 ? "disabled" : ""} title="Move up">${icon("arrowUp")}</button>
      <button class="icon-btn" data-move="1" ${i === S.categories.length - 1 ? "disabled" : ""} title="Move down">${icon("arrowDown")}</button>
      <div class="row-main"><span class="row-title" style="cursor:default">${esc(c.name)}</span> <span class="faint">(${counts.get(c.id) || 0})</span>${builtin ? ` <span class="tag lang">built-in default</span>` : ""}</div>
      ${builtin ? "" : `<button class="btn small" data-rename="${c.id}">Rename</button>
      <button class="btn small danger" data-del="${c.id}">Delete</button>`}
    </div>`;
  }).join("");
  const back = openModal("Shelves (categories)", `
    <p style="margin-bottom:12px">Series keep exactly one shelf. “Default comics”, “Default Light Novels” and “Default Anime” are built in. Deleting a shelf moves its series back to its kind's default shelf.</p>
    <div class="list">${rows || `<p class="faint" style="padding:10px">No custom shelves yet.</p>`}</div>
    <div class="field" style="margin-top:16px"><label>New shelf</label>
      <input type="text" id="cat-new" placeholder="e.g. Reading" style="flex:1">
      <button class="btn primary small" id="cat-create">Create</button></div>`);
  const body = back.querySelector(".modal-body");
  body.addEventListener("click", async (e) => {
    const mv = e.target.closest("[data-move]");
    const rn = e.target.closest("[data-rename]");
    const del = e.target.closest("[data-del]");
    if (mv) {
      const row = mv.closest("[data-cat-row]");
      await invoke("move_category", { id: +row.dataset.catRow, delta: +mv.dataset.move });
      openCategoriesModal(); renderLibrary();
    } else if (rn && rn.textContent !== "Save") {
      const row = rn.closest("[data-cat-row]");
      const id = +row.dataset.catRow;
      const nameEl = row.querySelector(".row-title");
      const old = nameEl.textContent;
      nameEl.outerHTML = `<input type="text" id="cat-rename-input-${id}" value="${esc(old)}" style="width:200px">`;
      rn.textContent = "Save";
    } else if (rn && rn.textContent === "Save") {
      const row = rn.closest("[data-cat-row]");
      const id = +row.dataset.catRow;
      const v = $(`#cat-rename-input-${id}`).value;
      try { await invoke("rename_category", { id, name: v }); toast("Shelf renamed"); }
      catch (err) { toast(String(err), { err: true }); }
      openCategoriesModal(); renderLibrary();
    } else if (del) {
      const row = del.closest("[data-cat-row]");
      const id = +row.dataset.catRow;
      if (del.dataset.confirm !== "1") {
        del.dataset.confirm = "1"; del.textContent = "Delete? Series move to their default shelf";
        setTimeout(() => { del.textContent = "Delete"; delete del.dataset.confirm; }, 3500);
        return;
      }
      await invoke("delete_category", { id });
      toast("Shelf deleted — series moved to their default shelf");
      openCategoriesModal(); renderLibrary();
    }
  });
  $("#cat-create", body).onclick = async () => {
    const v = $("#cat-new", body).value.trim();
    if (!v) return;
    try { await invoke("create_category", { name: v, hiddenScope: !!S.hiddenMode }); toast("Shelf created"); }
    catch (err) { toast(String(err), { err: true }); return; }
    openCategoriesModal(); renderLibrary();
  };
}


async function renderRecents() {
  const root = $("#view-recents");
  const head = S.hiddenMode ? "Hidden · Recents" : "Recents";
  root.innerHTML = `<div class="view-head"><h1>${head}</h1><div class="spacer"></div><span class="spin-row"><span class="spinner"></span> </span></div>`;
  // History merged in: recently-read series join the same cover-grid UI
  // as a fourth section (the old History tab's list rows are gone).
  // Partition-scoped: Hidden recents only ever show Hidden activity.
  [S.recents, S.history] = await Promise.all([
    invoke("get_recents", { hiddenScope: !!S.hiddenMode }),
    invoke("get_history", { hiddenScope: !!S.hiddenMode }),
  ]);
  S.recents = S.recents || [];
  S.history = S.history || [];
  const readItems = S.history.map((h) => ({ ...h, label: h.chapter, when: h.readAt }));
  const sections = [["new", `${icon("newReleases")} New chapters`], ["continue", `${icon("play")} Continue reading/watching`], ["added", `${icon("libraryBooks")} Recently added`]];
  const readSection = readItems.length
    ? `<div class="section-title">${icon("history")} Recently read/watched</div><div class="grid">${readItems.map((r) => cardHtml(r, { sub: `${r.label} · ${fmtDate(r.when)}`, dismissWhen: r.when })).join("")}</div>`
    : "";
  root.innerHTML = `<div class="view-head"><h1>${head}</h1></div>
    ${S.recents.length === 0 && readItems.length === 0
      ? `<div class="empty"><div class="big">${navIcon("recents", false, "ic ic-hero")}</div><h3>Nothing recent yet</h3><p>Update your library or start reading something.</p></div>`
      : sections.map(([kind, label]) => {
          const items = S.recents.filter((r) => r.kind === kind);
          if (!items.length) return "";
          return `<div class="section-title">${label}</div><div class="grid">${items.map((r) => cardHtml(r, { sub: `${r.label} · ${fmtDate(r.when)}`, dismissWhen: r.when })).join("")}</div>`;
        }).join("") + readSection}`;
  bindCards(root, [...S.recents, ...readItems], (r) => openManga(r.mangaId ?? r.id));
}

async function renderStats() {
  const root = $("#view-stats");
  root.innerHTML = `<div class="view-head"><h1>Stats</h1><div class="spacer"></div><span class="spin-row"><span class="spinner"></span> </span></div>`;
  const s = (await invoke("get_stats")) || {};
  const pct = s.chaptersTotal > 0 ? Math.round((s.chaptersRead / s.chaptersTotal) * 100) : 0;
  const card = (num, lbl, gold = false) => `<div class="stat-card ${gold ? "gold" : ""}"><div class="num">${num}</div><div class="lbl">${lbl}</div></div>`;
  const C = 2 * Math.PI * 52;
  root.innerHTML = `<div class="view-head"><h1>Stats</h1><span class="subtitle">your library at a glance</span></div>
    <div class="stat-grid">
      ${card(s.series ?? 0, "Series in library")}
      ${card(s.chaptersRead ?? 0, "Chapters read")}
      ${card(s.chaptersTotal ?? 0, "Chapters total")}
      ${card(s.unread ?? 0, "Unread chapters")}
      ${card(s.bookmarks ?? 0, "Bookmarked chapters", true)}
      ${card(s.downloadedChapters ?? 0, "Downloaded on disk")}
      ${card(s.categories ?? 0, "Categories")}
      ${card(s.trackersLinked ?? 0, "Tracker links")}
    </div>
    <div class="ring-wrap">
      <svg width="130" height="130" viewBox="0 0 130 130">
        <circle cx="65" cy="65" r="52" fill="none" stroke="var(--panel-2)" stroke-width="11"/>
        <circle cx="65" cy="65" r="52" fill="none" stroke="url(#goldGrad)" stroke-width="11" stroke-linecap="round"
          stroke-dasharray="${C}" stroke-dashoffset="${C * (1 - pct / 100)}" transform="rotate(-90 65 65)"/>
        <text x="65" y="72" text-anchor="middle" font-size="24" font-weight="800" fill="var(--text)">${pct}%</text>
      </svg>
      <div><strong style="font-size:16px">${pct}% of chapters read</strong>
      <div class="muted" style="margin-top:4px">${s.chaptersRead ?? 0} of ${s.chaptersTotal ?? 0} chapters across ${s.series ?? 0} series.</div></div>
    </div>`;
}


/* ---- browse ---- */
async function loadSources(force = false) {
  if (S.sourcesLoading && !force) return;
  S.sourcesLoading = true;
  // Remember the server state this list is fetched under, captured
  // BEFORE the await: a list taken while the managed server was still
  // starting lacks every server-backed (comics) source. Recording the
  // state after the fetch would stamp that stale list as fetched under
  // "running" (if the server came up meanwhile) and it would never be
  // refetched.
  const stateAtStart = S.server?.state || null;
  try { S.sources = (await invoke("list_sources", { hiddenScope: !!S.hiddenMode })) || []; }
  catch { S.sources = []; }
  S.sourcesLoading = false;
  S._sourcesLoadedServerState = stateAtStart;
  // Server came up while we were fetching: this list is stale, refetch
  // under "running" (renderBrowse's check stays as a backstop). The
  // refetch starts under "running", so this terminates.
  if (stateAtStart !== "running" && S.server?.state === "running") await loadSources(true);
}
function persistPinnedSources() {
  invoke("set_setting", { key: "pinned_sources", value: [...S.pinnedSources].join(",") }).catch(() => {});
  invoke("set_setting", { key: "only_pinned_search", value: S.onlyPinnedSearch ? "1" : "0" }).catch(() => {});
}
function filteredGlobalHits(hits) {
  if (!S.onlyPinnedSearch) return hits;
  return hits.filter((h) => S.pinnedSources.has(h.sourceId));
}
async function runBrowseGlobalSearch() {
  const q = (S.browseSearchQuery || "").trim();
  if (!q) { S.browseSearchHits = null; renderBrowse(); return; }
  S.browseSearching = true;
  renderBrowse();
  try {
    const hits = (await invoke("global_search", { query: q, hiddenScope: !!S.hiddenMode })) || [];
    S.browseSearchHits = filteredGlobalHits(hits);
  } catch (e) {
    toast(String(e), { err: true });
    S.browseSearchHits = [];
  }
  S.browseSearching = false;
  renderBrowse();
}
async function renderBrowse() {
  const root = $("#view-browse");
  // Remember each Browse tab's scroll position (Sources and Extensions
  // separately) so returning from a listing/series (or switching tabs
  // and back) lands where the user left off instead of at the top.
  // Bound once: #view-browse persists across renders.
  if (root && !root.dataset.scrollBound) {
    root.dataset.scrollBound = "1";
    root.addEventListener("scroll", () => {
      if (S.tab === "browse" && !S.curSource && !S.browseSearchHits) S.browseScroll[S.browseTab] = root.scrollTop;
    });
  }
  if (!S.sources.length && !S.sourcesLoading) await loadSources();
  // Refetch a list cached from before the server finished starting
  // (it has the offline anime entries but no comics sources at all).
  if (S.sources.length && S._sourcesLoadedServerState && S._sourcesLoadedServerState !== "running" && S.server?.state === "running") await loadSources(true);
  if (S.curSource) return renderListing();
  const langs = S.browseTab === "sources" ? [...new Set(S.sources.map((s) => canonicalLang(s.lang)).filter((l) => l && l !== "all"))].sort() : [];
  const f = S.sourceFilter.trim().toLowerCase();
  const list = S.browseTab === "sources" ? S.sources.filter((s) =>
    (S.srcLang === "*" || canonicalLang(s.lang) === canonicalLang(S.srcLang) || s.lang === "all" || s.lang === "local") &&
    (!f || s.name.toLowerCase().includes(f)))
    .sort((a, b) => {
      const pa = S.pinnedSources.has(a.id) ? 0 : 1;
      const pb = S.pinnedSources.has(b.id) ? 0 : 1;
      return pa - pb || a.name.localeCompare(b.name);
    }) : [];
  root.innerHTML = `
    <div class="view-head browse-head-sticky"><h1>${S.hiddenMode ? "Hidden · Browse" : "Browse"}</h1>
      <div class="seg" id="browse-seg">
        <button class="${S.browseTab === "sources" ? "active" : ""}" data-btab="sources">Sources</button>
        <button class="${S.browseTab === "extensions" ? "active" : ""}" data-btab="extensions">Extensions</button>
      </div>
      <div class="spacer"></div>
      <button class="btn small" id="browse-reload" title="Reload from server">${icon("refresh")}</button>
    </div>
    ${S.browseTab === "sources" ? `<div class="toolbar">
      <div class="search-box" style="flex:1;max-width:520px"><input type="search" id="browse-global-q" placeholder="Search all sources…" value="${esc(S.browseSearchQuery)}" style="width:100%"></div>
      <button class="btn primary" id="browse-global-go">${icon("search")} Search all sources</button>
      ${S.browseSearching ? `<span class="spinner"></span>` : ""}
    </div>` : ""}
    ${serverBannerHtml()}
    <div id="browse-body">${S.browseTab === "sources" ? (S.browseSearchHits ? browseSearchHtml() : sourcesHtml(list, langs, S.sources)) : extensionsHtml()}</div>`;
  bindServerBanner();
  $("#browse-seg", root).addEventListener("click", async (e) => {
    const b = e.target.closest("[data-btab]"); if (!b) return;
    if (S.browseTab !== b.dataset.btab) {
      S.browseSearchQuery = ""; S.browseSearchHits = null;
      S.sourceFilter = ""; S.extFilter = "";
    }
    S.browseTab = b.dataset.btab;
    // Extensions tab: render immediately (all groups start collapsed); each
    // kind group's data loads lazily on first expand (loadExtGroup). Never
    // await comics+LN+anime fetches just to open the tab.
    renderBrowse();
  });
  $("#browse-reload", root).onclick = async () => {
    if (S.browseTab === "extensions") {
      const all = Promise.all([loadExts(), loadStores(), loadLnRepos(), loadLnPlugins(), loadAnimeRepos(), loadAnimeExts()]);
      renderBrowse();
      await all;
      S.extLoaded = { comics: true, novels: true, anime: true };
      renderBrowse();
      return;
    }
    await loadSources(true); renderBrowse();
  };
  const gq = $("#browse-global-q", root);
  if (gq) {
    // No clear button: typing a term + Enter/Search shows results, and
    // fully clearing the box returns straight to the source list.
    gq.oninput = debounce((e) => {
      S.browseSearchQuery = e.target.value;
      if (!e.target.value.trim() && S.browseSearchHits) {
        S.browseSearchHits = null;
        renderBrowse();
      }
    }, 180);
    gq.addEventListener("keydown", (e) => { if (e.key === "Enter") runBrowseGlobalSearch(); });
  }
  $("#browse-global-go", root)?.addEventListener("click", () => runBrowseGlobalSearch());
  root.querySelectorAll("[data-ghit-open]").forEach((b) => b.addEventListener("click", async () => {
    const h = S.browseSearchHits[+b.dataset.ghitOpen];
    if (!h) return;
    try {
      const id = await invoke("open_entry", {
        sourceId: h.sourceId,
        hiddenScope: !!S.hiddenMode,
        entry: {
          key: h.entry.key, title: h.entry.title, cover: h.entry.cover || null,
          description: h.entry.description || "", author: h.entry.author || "",
          artist: h.entry.artist || "", genres: h.entry.genres || [], status: h.entry.status || "",
        },
      });
      const info = S.sources.find((s) => s.id === h.sourceId);
      S.curSource = info || { id: h.sourceId, name: h.sourceName, lang: "en", latest: true, nsfw: false };
      S.tab = "browse";
      openManga(id);
    } catch (e) { toast(String(e), { err: true }); }
  }));
  if (S.browseTab === "sources") bindSources(root);
  else bindExtensions(root);
  const savedY = (S.browseScroll && S.browseScroll[S.browseTab]) || 0;
  if (savedY > 0 && !S.browseSearchHits) requestAnimationFrame(() => { root.scrollTop = savedY; });
}
function browseSearchHtml() {
  // No clear/back button any more: emptying the search box is what takes
  // the user back to the source list (see renderBrowse's input handler).
  const hits = (S.browseSearchHits || []).filter((h) => !S.sourcesHideInLibrary || !(h.entry && h.entry.inLibrary));
  if (!hits.length) {
    return `<div class="empty"><div class="big">${icon("search", { cls: "ic ic-hero" })}</div><h3>No results</h3><p>${S.sourcesHideInLibrary && (S.browseSearchHits || []).length ? "All matches are already in your library — turn off “Hide series already in library” in Settings to see them." : S.onlyPinnedSearch ? "No pinned source matched — pin more sources or turn off “only pinned” in Settings." : "Try a different term."} Clear the search box above to go back to sources.</p></div>`;
  }
  let last = "";
  return `<div class="toolbar"><span class="subtitle">${hits.length} result(s)${S.onlyPinnedSearch ? " · pinned sources only" : ""}${S.sourcesHideInLibrary ? " · library series hidden" : ""} — clear the search box to go back to sources</span></div>
  <div class="list">${hits.map((h, i) => `
    ${h.sourceName !== last ? ((last = h.sourceName), `<div class="section-title" style="margin-top:14px">${esc(h.sourceName)}</div>`) : ""}
    <div class="row">
      ${h.entry.cover ? `<img class="thumb" loading="lazy" src="${esc(imgUrl(h.entry.cover))}" alt="">` : thumbFallbackHtml()}
      <div class="row-main"><strong>${esc(h.entry.title)}</strong>
        <div class="row-sub">${esc((h.entry.genres || []).join(", "))}</div></div>
      <button class="btn small" data-ghit-open="${i}">Open</button>
    </div>`).join("")}</div>`;
}
const sourceKindOf = (s) =>
  s.id && s.id.startsWith("anime:") ? "anime"
  : s.id && s.id.startsWith("lnreader:") ? "novels"
  : "comics";
const SOURCE_KIND_LABELS = { comics: "Comics", novels: "Light novels", anime: "Anime" };
function sourcesHtml(list, langs, allSources) {
  const srcs = allSources || list;
  const needsAnime = srcs.some((s) => s.needsServer);
  const rowHtml = (s) => {
    const pinned = S.pinnedSources.has(s.id);
    return `
      <div class="row${s.needsServer ? "" : " src-row"}"${s.needsServer ? "" : ` data-src-row="${esc(s.id)}"`}>
        <button class="icon-btn pin-btn ${pinned ? "on" : ""}" data-pin-src="${esc(s.id)}" title="${pinned ? "Unpin source" : "Pin source (kept at the top; global search can be limited to pinned sources)"}" aria-label="${pinned ? "Unpin" : "Pin"} ${esc(s.name)}">${icon("pin", { outline: !pinned })}</button>
        <span class="tag lang">${esc(s.lang.toUpperCase())}</span>
        <div class="row-main"><span class="row-title" data-src="${esc(s.id)}">${esc(s.name)}</span>
        ${s.nsfw ? ` <span class="tag nsfw">18+</span>` : ""}${s.needsServer ? ` <span class="tag warn" title="Installed, but the running server build has no anime host yet — update it in Settings → Extension server (see the note above)">needs server</span>` : ""}${pinned ? ` <span class="tag" style="color:var(--gold-text);border:1px solid rgba(212,175,55,.5)">Pinned</span>` : ""}</div>
        <button class="btn small" data-webview-src="${esc(s.id)}" title="Open ${esc(s.name)} in the built-in WebView — log in or pass its Cloudflare check there; cookies captured there are shared with cover/page fetching and light-novel plugins">${icon("public", { outline: true })} WebView</button>
        <button class="btn small" data-move-src="${esc(s.id)}" title="${S.hiddenMode ? "Move this source back to the main app — every series from it (including downloads) moves with it" : "Move this source to the Hidden section — every series from it (including downloads) moves with it"}">${icon(S.hiddenMode ? "visibility" : "visibilityOff", { outline: true })} ${S.hiddenMode ? "Move to main" : "Move to Hidden"}</button>
        ${s.extPkg ? `<button class="btn small danger" data-uninstall-src="${esc(s.id)}" title="Uninstall this source's extension">Uninstall</button>` : ""}
        ${s.needsServer
          ? `<button class="btn small" data-needs-server="${esc(s.id)}" title="Installed anime extension — update the server in Settings → Extension server to enable anime (see above)">Popular</button>`
          : `<button class="btn small" data-open-src="${esc(s.id)}">Popular</button>`}
      </div>`;
  };
  const groups = ["comics", "novels", "anime"]
    .map((kind) => ({ kind, items: list.filter((s) => sourceKindOf(s) === kind) }))
    .filter((g) => g.items.length);
  const groupsHtml = groups.map(({ kind, items }) => {
    // Collapsed stays collapsed while filtering (Todo.md: filtering must
    // not force-open groups).
    const collapsed = S.srcCollapsed.has(kind);
    return `<div class="ext-group" data-src-group="${esc(kind)}">
      <button class="ext-group-head section-title ${collapsed ? "collapsed" : ""}" data-src-toggle="${esc(kind)}" aria-expanded="${collapsed ? "false" : "true"}" style="margin-top:16px;width:100%">
        <span class="chev">${icon("arrowDropDown")}</span><span>${esc(SOURCE_KIND_LABELS[kind])}</span> <span class="faint small">(${items.length})</span>
      </button>
      ${collapsed ? "" : `<div class="list">${items.map(rowHtml).join("")}</div>`}
    </div>`;
  }).join("");
  return `<div class="toolbar">
      <input type="search" id="src-filter" placeholder="Filter sources…" value="${esc(S.sourceFilter)}" style="width:230px">
      ${selectBtnHtml("src-lang", [["*", "All languages"], ...langs.map((l) => [l, langLabel(l)])], canonicalLang(S.srcLang) === "english" ? "english" : S.srcLang, { title: "Source language", ariaLabel: "Source language" })}
      ${S.sourcesLoading && S.sources.length ? `<span class="spinner"></span>` : ""}
    </div>
    ${needsAnime ? `<div class="banner warn"><div class="grow"><strong>Anime sources installed - the running server predates anime support.</strong><div class="subtitle">Your manga/light-novel sources below work as normal, and your installed anime extensions are listed too (tagged “needs server”). The currently running Suwayomi build can serve manga but has no AnimeSource host, so anime can't browse or play yet. Update the managed server to the pinned fork build (Settings → Extension server → Update server; your data is kept) and anime starts working automatically.</div></div></div>` : ""}
    ${S.sources.length <= 1 && !S.sourcesLoading && S.server?.state === "running"
      ? `<div class="banner warn"><div class="grow">No extensions installed yet — open the <strong>Extensions</strong> tab and install some.</div></div>` : ""}
    ${groupsHtml || (S.sourcesLoading ? loadingBlockHtml() : `<p class="faint" style="padding:14px">No sources match.</p>`)}`;
}
async function openSourceWebview(id) {
  const src = (S.sources || []).find((x) => x.id === id)
    || (S.curSource && S.curSource.id === id ? S.curSource : null);
  try {
    const r = await invoke("open_source_webview", { sourceId: id });
    if (r?.needsUrl) { promptSourceSite(src || { id, name: id }); return; }
    toast(r?.hasCookies
      ? `WebView opened for ${src?.name || "source"} — its saved login/cookies are active.`
      : `WebView opened for ${src?.name || "source"} — log in or pass any check there; closing the window saves its cookies.`);
  } catch (e) { toast(String(e), { err: true }); }
}
function promptSourceSite(src) {
  const back = openModal("Source website", `
    <p style="margin-bottom:12px">TachiPi doesn't know where <strong>${esc(src?.name || "this source")}</strong> lives, so it can't open its WebView yet. Enter the site's address once — it's remembered for this source. You'll log in / pass any Cloudflare check in the WebView window; cookies captured there are shared with cover, page and light-novel fetching.</p>
    <div class="field"><label>Site address</label><input type="url" id="wv-site-url" placeholder="https://example.com" style="flex:1"></div>`,
    [{ label: "Cancel", onClick: closeModal }, { label: "Open WebView", primary: true, onClick: async () => {
      const url = $("#wv-site-url")?.value?.trim() || "";
      if (!url) return;
      try {
        await invoke("set_source_webview_site", { sourceId: src.id, url });
        closeModal();
        const r = await invoke("open_source_webview", { sourceId: src.id });
        if (r?.needsUrl) throw new Error("could not open the WebView");
        toast(`WebView opened for ${src.name} — log in / pass any check there; closing the window saves its cookies.`);
      } catch (e) { toast(String(e), { err: true }); }
    } }], icon("public"));
  const input = back.querySelector("#wv-site-url");
  input?.focus();
  input?.addEventListener("keydown", (e) => { if (e.key === "Enter") back.querySelector(".modal-foot .btn.primary")?.click(); });
}
function bindSources(root) {
  $("#src-filter", root).oninput = debounce(async (e) => {
    S.sourceFilter = e.target.value;
    await renderBrowse();
    const el = $("#src-filter", root);
    if (el) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); }
  }, 180);
  bindSelectBtn($("#src-lang", root), async (v) => {
    S.srcLang = v;
    await invoke("set_setting", { key: "src_lang", value: S.srcLang });
    renderBrowse();
  });
  root.querySelectorAll("[data-open-src]").forEach((el) =>
    el.addEventListener("click", () => openSource(el.dataset.openSrc)));
  // Whole-row click opens the source (not just the name) — clicks on the
  // row's own buttons (pin/uninstall/Popular) stay with those buttons.
  root.querySelectorAll("[data-src-row]").forEach((el) =>
    el.addEventListener("click", (e) => {
      if (e.target.closest("button")) return;
      openSource(el.dataset.srcRow);
    }));
  // Installed anime sources with no anime host on the server: don't send the
  // user into a listing that will just error — explain in place instead.
  root.querySelectorAll("[data-needs-server]").forEach((el) =>
    el.addEventListener("click", () => toast("Installed anime extension — update the server in Settings → Extension server (data kept) to enable anime playback (see the note at the top of Sources).", { err: true })));
  // Per-source WebView (TachiyomiJ2K-style): log in / pass Cloudflare in a
  // real browser window; its cookies are captured into the shared store.
  root.querySelectorAll("[data-webview-src]").forEach((el) =>
    el.addEventListener("click", () => openSourceWebview(el.dataset.webviewSrc)));
  root.querySelectorAll("[data-pin-src]").forEach((el) =>
    el.addEventListener("click", () => {
      const id = el.dataset.pinSrc;
      if (S.pinnedSources.has(id)) S.pinnedSources.delete(id); else S.pinnedSources.add(id);
      persistPinnedSources();
      renderBrowse();
    }));
  root.querySelectorAll("[data-uninstall-src]").forEach((el) =>
    el.addEventListener("click", async () => {
      const id = el.dataset.uninstallSrc;
      el.disabled = true;
      try { await invoke("uninstall_source", { sourceId: id, hiddenScope: !!S.hiddenMode }); toast("Source uninstalled"); }
      catch (e) { toast(String(e), { err: true }); }
      await loadLnPlugins(); await loadAnimeExts(); await loadSources(true); renderBrowse();
    }));
  // Move a whole source (and every series + download from it) between the
  // main app and the Hidden section. Two-click confirm, like Delete shelf.
  root.querySelectorAll("[data-move-src]").forEach((el) =>
    el.addEventListener("click", async () => {
      if (el.dataset.confirm !== "1") {
        el.dataset.confirm = "1";
        el.dataset.label = el.textContent;
        el.textContent = "Confirm move — series + downloads?";
        setTimeout(() => { if (el.isConnected) { el.textContent = el.dataset.label || el.textContent; delete el.dataset.confirm; } }, 4000);
        return;
      }
      const id = el.dataset.moveSrc;
      el.disabled = true;
      try {
        const r = await invoke("set_source_hidden", { sourceId: id, hidden: !S.hiddenMode });
        toast(`Source moved · ${r?.movedSeries ?? 0} series moved${(r?.movedSeries ?? 0) ? " (downloads included)" : ""}`);
      } catch (e) { toast(String(e), { err: true }); }
      S.curSource = null;
      await loadSources(true);
      renderBrowse();
    }));
  root.querySelectorAll("[data-src-toggle]").forEach((el) =>
    el.addEventListener("click", () => {
      const kind = el.dataset.srcToggle;
      if (S.srcCollapsed.has(kind)) S.srcCollapsed.delete(kind); else S.srcCollapsed.add(kind);
      renderBrowse();
    }));
}
function openSource(id) {
  S.curSource = S.sources.find((s) => s.id === id) || null;
  S.browseMode = "popular"; S.browseQuery = ""; S.browsePage = 1;
  S.browseResults = []; S.browseHasNext = false; S.browseErr = null;
  renderBrowse();
  fetchListing(true);
}


async function fetchListing(reset) {
  if (!S.curSource) return;
  // A second in-flight Load more (double-click / retry re-entry) must not
  // fetch the same page twice and append it again.
  if (S.browseLoading && !reset) return;
  if (reset) { S.browsePage = 1; S.browseResults = []; S.browseHasNext = false; }
  else S.browsePage += 1;
  S.browseLoading = true; S.browseErr = null;
  renderListingBody();
  try {
    const r = await invoke("browse_listing", {
      sourceId: S.curSource.id, mode: S.browseMode, query: S.browseQuery, page: S.browsePage,
      hiddenScope: !!S.hiddenMode,
    });
    // Sources sometimes repeat the previous page (page ignored / caching
    // proxies); dedupe by key+title so Load more never shows duplicates.
    const seen = new Set(S.browseResults.map((e) => `${e.key} ${e.title}`));
    for (const e of r?.entries || []) {
      const k = `${e.key} ${e.title}`;
      if (seen.has(k)) continue;
      seen.add(k);
      S.browseResults.push(e);
    }
    S.browseHasNext = !!r?.hasNext;
  } catch (e) {
    S.browseErr = String(e);
    if (!reset) S.browsePage -= 1;
  }
  S.browseLoading = false;
  renderListingBody();
}
function renderListing() {
  const root = $("#view-browse");
  const info = S.curSource;
  root.innerHTML = `
    <div class="view-head browse-head-sticky">
      <button class="btn small ghost" id="listing-back">${icon("arrowBack")} Sources</button>
      <h1>${esc(info.name)}</h1>
      <span class="tag lang">${esc(info.lang.toUpperCase())}</span>
      ${info.nsfw ? `<span class="tag nsfw">18+</span>` : ""}
      <div class="seg" id="listing-seg">
        <button class="${S.browseMode === "popular" ? "active" : ""}" data-mode="popular">Popular</button>
        ${info.latest ? `<button class="${S.browseMode === "latest" ? "active" : ""}" data-mode="latest">Latest</button>` : ""}
      </div>
      <input type="search" id="listing-q" placeholder="Search…" value="${esc(S.browseQuery)}" style="width:220px">
      <button class="btn small" id="listing-go" aria-label="Search">${icon("search")}</button>
      ${S.browseLoading && S.browseResults.length ? `<span class="spinner"></span>` : ""}
      <span class="spacer"></span>
      <button class="btn small" id="listing-webview" title="${esc(info.name)} — open in the built-in WebView: log in or pass its Cloudflare check there; cookies captured there are shared with cover/page fetching and light-novel plugins">${icon("public", { outline: true })} WebView</button>
    </div>
    <div id="listing-body"></div>`;
  $("#listing-webview", root).onclick = () => openSourceWebview(info.id);
  $("#listing-back", root).onclick = () => {
    S.curSource = null; S.browseResults = []; S.browsePage = 1;
    S.browseQuery = ""; S.sourceFilter = ""; S.extFilter = "";
    renderBrowse();
  };
  $("#listing-seg", root).addEventListener("click", (e) => {
    const b = e.target.closest("[data-mode]"); if (!b) return;
    S.browseMode = b.dataset.mode; renderListing(); fetchListing(true);
  });
  const go = () => {
    const v = $("#listing-q", root).value.trim();
    if (!v) return;
    S.browseMode = "search"; S.browseQuery = v;
    renderListing(); fetchListing(true);
  };
  $("#listing-go", root).onclick = go;
  $("#listing-q", root).addEventListener("keydown", (e) => { if (e.key === "Enter") go(); });
  renderListingBody();
}
function renderListingBody() {
  const host = $("#listing-body"); if (!host) return;
  const results = S.sourcesHideInLibrary ? S.browseResults.filter((e) => !e.inLibrary) : S.browseResults;
  if (S.browseErr && !S.browseResults.length)
    host.innerHTML = `<div class="banner err"><div class="grow">Error: ${esc(S.browseErr)}</div><button class="btn small" id="listing-retry">Retry</button></div>`;
  else if (!S.browseResults.length && S.browseLoading)
    host.innerHTML = loadingBlockHtml("Loading from source…");
  else if (!results.length && S.browseResults.length)
    host.innerHTML = `<div class="empty"><div class="big">${navIcon("browse", false, "ic ic-hero")}</div><h3>No results</h3><p>All series on this page are already in your library — turn off “Hide series already in library” in Settings to see them.</p></div>
      ${S.browseHasNext ? `<div style="text-align:center;margin-top:22px"><button class="btn" id="listing-more" ${S.browseLoading ? "disabled" : ""}>${S.browseLoading ? "Loading…" : "Load more"}</button></div>` : ""}`;
  else if (!S.browseResults.length)
    host.innerHTML = `<div class="empty"><div class="big">${navIcon("browse", false, "ic ic-hero")}</div><h3>No results</h3><p>Try a different search or mode.</p></div>`;
  else
    host.innerHTML = `<div class="grid">${results.map((e) => `
      <div class="card" data-key="${esc(e.key)}" data-title="${esc(e.title)}" title="${esc(e.title)}">
        <div class="cover-wrap">${coverImg(e.cover, e.title)}
          ${e.inLibrary ? `<span class="badge lib">${icon("checkCircle")} In library</span>` : ""}
        </div><div class="card-title">${esc(e.title)}</div>
        ${e.status ? `<div class="card-sub">${esc(e.status)}</div>` : ""}
      </div>`).join("")}</div>
      ${S.browseHasNext ? `<div style="text-align:center;margin-top:22px"><button class="btn" id="listing-more" ${S.browseLoading ? "disabled" : ""}>${S.browseLoading ? "Loading…" : "Load more"}</button></div>` : ""}`;
  host.querySelectorAll(".card").forEach((el) => {
    el.addEventListener("click", () => {
      const entry = S.browseResults.find((x) => x.key === el.dataset.key && x.title === el.dataset.title);
      if (entry) openEntry(entry);
    });
  });
  $("#listing-more", host)?.addEventListener("click", () => fetchListing(false));
  $("#listing-retry", host)?.addEventListener("click", () => fetchListing(true));
}
async function openEntry(entry) {
  try {
    const id = await invoke("open_entry", {
      sourceId: S.curSource.id,
      hiddenScope: !!S.hiddenMode,
      entry: {
        key: entry.key, title: entry.title, cover: entry.cover || null,
        description: entry.description || "", author: entry.author || "",
        artist: entry.artist || "", genres: entry.genres || [], status: entry.status || "",
      },
    });
    openManga(id);
  } catch (e) { toast(String(e), { err: true }); }
}


async function loadExts() {
  // Share the in-flight promise: concurrent expands/refreshes await the
  // SAME fetch instead of returning early with a still-empty list.
  if (S._extsPromise) return S._extsPromise;
  S.extsLoading = true;
  S._extsPromise = (async () => {
    try { S.exts = (await invoke("list_extensions", { hiddenScope: !!S.hiddenMode })) || []; }
    catch (e) { toast(`Extension list failed: ${e}`, { err: true }); S.exts = []; }
    S.extsLoading = false;
    if (S.exts.length) S.extLoaded.comics = true;
  })();
  try { await S._extsPromise; } finally { S._extsPromise = null; }
}
/* Lazy per-group loader for the Extensions tab: expanding a kind group
   fetches only that kind's data (comics = Suwayomi fetchExtensions, novels =
   LN repos+plugins, anime = anime repos+extensions). Repos and data are
   independent reads (the backend reads repos from its own DB), so they
   run in PARALLEL instead of serially — the serial chain was most of
   the perceived slowness. Concurrent expands share in-flight promises. */
async function loadExtGroup(id) {
  if (id === "comics") { await loadExts(); }
  else if (id === "novels") { await Promise.all([loadLnRepos(), loadLnPlugins()]); S.extLoaded.novels = true; }
  else if (id === "anime") { await Promise.all([loadAnimeRepos(), loadAnimeExts()]); S.extLoaded.anime = true; }
}
async function loadStores() {
  try { S.stores = (await invoke("list_stores")) || []; } catch { S.stores = []; }
  return S.stores;
}
/* Extension install/update failures already arrive as plain, complete
   sentences from the backend ("\"pkg\": This extension …", "\"pkg\" targets
   Aniyomi format generation 14 …"). Don't bury them under a generic
   "Extension action failed:" prefix; keep that prefix only for raw errors. */
const extBusyKey = (id, repoUrl) => `${id || ""}\u0001${repoUrl || ""}`;
function plainExtensionError(err) {
  const msg = String(err ?? "");
  const plain = /targets Aniyomi format generation|This extension (is incompatible|needs|targets)|The source's site/.test(msg);
  return plain ? msg : `Extension action failed: ${msg}`;
}
function extensionRowHtml(e) {
  return `
      <div class="row">
        <span class="tag lang">${esc(e.lang.toUpperCase())}</span>
        <div class="row-main"><strong>${esc(e.name)}</strong> <span class="faint">${esc(e.version)}</span>
          ${e.nsfw ? ` <span class="tag nsfw">18+</span>` : ""}${e.obsolete ? ` <span class="tag warn">obsolete</span>` : ""}
          ${e.hasUpdate ? ` <span class="tag warn">update available</span>` : ""}
          ${(e.repoName || e.repoUrl) ? ` <span class="tag lang" title="${esc(e.repoUrl || "")}">${esc(e.repoName || e.repoUrl)}</span>` : ""}</div>
        ${S.extBusy.has(extBusyKey(e.pkg, e.repoUrl)) ? `<span class="spinner"></span>`
          : e.installed
            ? `${e.hasUpdate ? `<button class="btn small" data-ext="update" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}" data-apk="${esc(e.apkUrl || "")}">Update</button>` : ""}
              <button class="btn small danger" data-ext="uninstall" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}">Uninstall</button>`
            : `<button class="btn small primary" data-ext="install" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}">Install</button>`}
      </div>`;
}
function extensionsHtml() {
  const f = S.extFilter.trim().toLowerCase();
  const showEnAll = (lang) => { const l = (lang || "").toLowerCase(); return l === "en" || l === "all" || l === "english"; };
  const matchF = (e) => !f || (e.name || "").toLowerCase().includes(f) || (e.lang || "").toLowerCase() === f;
  // Three collapsible kind groups: Comics (Suwayomi APKs), Light novels
  // (LNReader), Anime (Aniyomi APKs). Only en/all entries show.
  const kindGroup = (id, label, items, rowsHtml) => {
    const collapsed = S.extCollapsed.has(id);
    const loaded = !!(S.extLoaded && S.extLoaded[id]) || items.length > 0;
    const loading = id === "comics" ? S.extsLoading : id === "novels" ? S.lnPluginsLoading : S.animeExtsLoading;
    const countTxt = !loaded ? "" : `(${items.length})`;
    return `<div class="ext-group" data-ext-group="${esc(id)}">
    <button class="ext-group-head section-title ${collapsed ? "collapsed" : ""}" data-ext-toggle="${esc(id)}" aria-expanded="${collapsed ? "false" : "true"}" style="margin-top:18px;width:100%">
      <span class="chev">${icon("arrowDropDown")}</span><span>${label}</span> <span class="faint small">${esc(countTxt)}</span>
    </button>
    ${collapsed ? "" : `<div class="list">${loading && !items.length ? loadingBlockHtml() : rowsHtml}</div>`}</div>`;
  };
  const comicItems = S.exts.filter((e) => showEnAll(e.lang) && matchF(e)).sort((a, b) => a.name.localeCompare(b.name));
  const novelItems = (S.lnPlugins || []).filter((e) => showEnAll(e.lang) && matchF(e)).sort((a, b) => a.name.localeCompare(b.name));
  const animeItems = (S.animeExts || []).filter((e) => showEnAll(e.lang) && matchF(e)).sort((a, b) => a.name.localeCompare(b.name));
  const groupsHtml = [
    kindGroup("comics", "Comics", comicItems, comicItems.map(extensionRowHtml).join("")),
    kindGroup("novels", "Light novels", novelItems, novelItems.map(lnPluginRowHtml).join("")),
    kindGroup("anime", "Anime", animeItems, animeItems.map(animeExtRowHtml).join("")),
  ].join("");
  const anyLoaded = (S.extLoaded && (S.extLoaded.comics || S.extLoaded.novels || S.extLoaded.anime)) || comicItems.length || novelItems.length || animeItems.length;
  const anyLoading = S.extsLoading || S.lnPluginsLoading || S.animeExtsLoading;
  // One loading UI at a time: an expanded group being lazy-loaded shows
  // its own spinner (below); the toolbar spinner only covers loads whose
  // group is collapsed (nothing else would indicate progress).
  const groupSpinnerVisible = [["comics", S.extsLoading, comicItems], ["novels", S.lnPluginsLoading, novelItems], ["anime", S.animeExtsLoading, animeItems]]
    .some(([id, loading, items]) => loading && !items.length && !S.extCollapsed.has(id));
  return `<div class="toolbar">
      <input type="search" id="ext-filter" placeholder="Filter extensions (name or language)…" value="${esc(S.extFilter)}" style="width:320px">
      ${anyLoading && !groupSpinnerVisible ? `<span class="spinner"></span>` : ""}
      <div class="spacer" style="flex:1"></div>
      <button class="btn small" id="ext-refresh">Refresh extension list</button>
    </div>
    <div id="ext-list">${groupsHtml}${!anyLoaded && !anyLoading ? `<p class="faint" style="padding:14px">Expand a group above to load its extensions, or press Refresh to load all.</p>` : ""}</div>
    <p class="hint" style="margin-top:14px">Once installed, an extension's sources appear under Browse → Sources. Extension repositories and server setup (extension server, light-novel host, anime engine and player installers) live in Settings → Extension servers.</p>`;
}
// Same repository can be registered under equivalent URL spellings
// (trailing slash, index.min.json vs repo.json, case) — show it once.
const repoKey = (url) => (url || "").trim().toLowerCase().replace(/\/+$/, "").replace(/\/index\.min\.json$/, "/repo.json");
const dedupeRepos = (list) => {
  const seen = new Set();
  return (list || []).filter((r) => {
    const k = repoKey(r.url);
    if (seen.has(k)) return false;
    seen.add(k);
    return true;
  });
};
function reposHtml() {
  const rows = dedupeRepos(S.stores).map((st) => `
    <div class="row"><div class="row-main"><strong>${esc(st.name)}</strong><div class="row-sub code">${esc(st.url)}</div></div>
    <button class="btn small danger" data-store-del="${esc(st.url)}">Remove</button></div>`).join("");
  return `<div class="list">${rows || `<p class="faint" style="padding:10px">No repositories yet — add one below.</p>`}</div>`;
}
function bindExtensions(root) {
  $("#ext-filter", root).oninput = debounce(async (e) => {
    S.extFilter = e.target.value;
    await renderBrowse();
    const el = $("#ext-filter", root);
    if (el) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); }
  }, 180);
  $("#ext-refresh", root)?.addEventListener("click", async () => {
    const all = Promise.all([loadExts(), loadStores(), loadLnRepos(), loadLnPlugins(), loadAnimeRepos(), loadAnimeExts()]);
    renderBrowse(); // loaders' *Loading flags are set synchronously -> spinners show now
    await all;
    S.extLoaded = { comics: true, novels: true, anime: true };
    renderBrowse();
  });
  bindLnButtons(root);
  // root (#view-browse) persists across renders, so attaching the delegated
  // click handler here on every bindStacks N handlers — each click then
  // toggles a group N times and looks dead. Guard it like bindServerBanner.
  if (root.dataset.extBound === "1") return;
  root.dataset.extBound = "1";
  root.addEventListener("click", async (e) => {
    const tog = e.target.closest("[data-ext-toggle]");
    if (tog) {
      const lang = tog.dataset.extToggle;
      const wasCollapsed = S.extCollapsed.has(lang);
      if (wasCollapsed) S.extCollapsed.delete(lang); else S.extCollapsed.add(lang);
      // First expand lazily loads just this kind's data (tab itself opened
      // instantly with all groups collapsed — Todo.md slow-tab fix). Start
      // the fetch BEFORE rendering: the loaders set their *Loading flag
      // synchronously, so this render shows the group's loading state
      // (spinner) instead of a blank expanded group while it fetches.
      if (wasCollapsed && !(S.extLoaded && S.extLoaded[lang])) {
        const loaded = loadExtGroup(lang);
        renderBrowse();
        await loaded;
        renderBrowse();
      } else {
        renderBrowse();
      }
      return;
    }
    const extBtn = e.target.closest("[data-ext]");
    if (extBtn) {
      const action = extBtn.dataset.ext, pkg = extBtn.dataset.pkg;
      const busyKey = extBusyKey(pkg, extBtn.dataset.repo);
      S.extBusy.add(busyKey); renderBrowse();
      try { await invoke("extension_action", { pkg, action, apkUrl: extBtn.dataset.apk || null, hiddenScope: !!S.hiddenMode }); toast(`Extension ${action}ed`); }
      catch (err) { toast(plainExtensionError(err), { err: true }); }
      S.extBusy.delete(busyKey);
      await loadExts(); await loadSources(true); renderBrowse();
      return;
    }
    // Extension repositories are managed in Settings → Extension server
    // only (Todo.md) — no store add/remove handling on this tab anymore.
  });
}


/* ---- global search ---- */
function openGlobalSearch(prefill = "") {
  const back = openModal("Global search", `
    <p>Search the same term in every installed source at once. Results are grouped by source.</p>
    <div class="field" style="margin-top:14px"><label style="min-width:auto">Term</label>
      <input type="text" id="global-q" placeholder="Title, author or tag…" value="${esc(prefill)}" style="flex:1">
      <button class="btn primary small" id="global-go">${icon("search")} Search all sources</button>
      <span id="global-spin"></span></div>
    <div id="global-results" style="margin-top:10px"><p class="faint">No results yet.</p></div>`, [], icon("public"));
  const run = async () => {
    const q = $("#global-q", back).value.trim();
    if (!q) return;
    $("#global-spin", back).innerHTML = `<span class="spinner"></span>`;
    $("#global-results", back).innerHTML = `<p class="faint">Searching every source…</p>`;
    try {
      const hits = filteredGlobalHits((await invoke("global_search", { query: q, hiddenScope: !!S.hiddenMode })) || []);
      renderGlobalHits(back, hits);
    } catch (e) {
      $("#global-results", back).innerHTML = `<p style="color:var(--bad)">${esc(e)}</p>`;
    }
    $("#global-spin", back).innerHTML = "";
  };
  $("#global-go", back).onclick = run;
  $("#global-q", back).addEventListener("keydown", (e) => { if (e.key === "Enter") run(); });
  if (prefill) run();
}
function renderGlobalHits(back, hits) {
  const host = $("#global-results", back);
  if (!hits.length) { host.innerHTML = `<p class="faint">No results.</p>`; return; }
  let last = "";
  host.innerHTML = `<div class="list">${hits.map((h, i) => `
    ${h.sourceName !== last ? ((last = h.sourceName), `<div class="section-title" style="margin-top:14px">${esc(h.sourceName)}</div>`) : ""}
    <div class="row">
      ${h.entry.cover ? `<img class="thumb" loading="lazy" src="${esc(imgUrl(h.entry.cover))}" alt="">` : thumbFallbackHtml()}
      <div class="row-main"><strong>${esc(h.entry.title)}</strong>
        <div class="row-sub">${esc((h.entry.genres || []).join(", "))}</div></div>
      <button class="btn small" data-ghit="${i}">Open</button>
    </div>`).join("")}</div>`;
  host.querySelectorAll("[data-ghit]").forEach((b) => b.addEventListener("click", async () => {
    const h = hits[+b.dataset.ghit];
    closeModal();
    try {
      const id = await invoke("open_entry", {
        sourceId: h.sourceId,
        hiddenScope: !!S.hiddenMode,
        entry: {
          key: h.entry.key, title: h.entry.title, cover: h.entry.cover || null,
          description: h.entry.description || "", author: h.entry.author || "",
          artist: h.entry.artist || "", genres: h.entry.genres || [], status: h.entry.status || "",
        },
      });
      S.curSource = { id: h.sourceId, name: h.sourceName, lang: "en", latest: true, nsfw: false };
      S.tab = "browse";
      openManga(id);
    } catch (e) { toast(String(e), { err: true }); }
  }));
}

/* ---- downloads view ---- */
/* Anime + light-novel downloads show MB ("87.4 / 312.0 MB"); manga shows
   page counts ("4/20"). Never percentages. */
function fmtMB(bytes) {
  return `${((Number(bytes) || 0) / 1048576).toFixed(1)} MB`;
}
/* Download speed (Todo.md): EMA of bytes/sec sampled from the ~300ms
   `downloads-changed` ticks, keyed by job id. Rendered next to the
   progress text in the Downloads tab. */
const dlSpeedSamples = new Map();
function dlJobSpeed(j) {
  return dlSpeedSamples.get(j.id)?.ema || 0;
}
function fmtDlSpeed(bps) {
  if (!bps || bps <= 0) return "";
  if (bps >= 1048576) return `${(bps / 1048576).toFixed(1)} MB/s`;
  if (bps >= 1024) return `${Math.round(bps / 1024)} KB/s`;
  return `${Math.round(bps)} B/s`;
}
function dlJobLabel(j) {
  if (j.kind === "video" || j.kind === "text") {
    const bd = Number(j.bytesDone) || 0;
    const bt = Number(j.bytesTotal) || 0;
    if (bd > 0 || bt > 0) return bt > 0 ? `${fmtMB(bd).replace(/ MB$/, "")} / ${fmtMB(bt)}` : fmtMB(bd);
    return "Preparing…";
  }
  // Manga (pages): the page list total is known once fetched.
  if (j.total > 0) return `${j.done}/${j.total}`;
  return "Fetching pages…";
}
/* Refresh only the running-count badge on the Downloads nav item, in place —
   the button node itself must survive download ticks so clicks always land
   (re-rendering #nav on every tick broke nav clicks: Todo.md item 6). */
function updateDownloadsBadge() {
  const btn = document.querySelector('#nav [data-tab="downloads"]');
  if (!btn) return;
  const dlCount = dlActiveCount();
  const label = btn.querySelector(".nav-label");
  if (label) label.textContent = "Downloads" + (dlCount ? ` · ${dlCount}` : "");
  btn.title = S.collapsed ? "Downloads" + (dlCount ? ` (${dlCount} active)` : "") : "";
}
/* Update the visible Downloads rows in place from S.downloads (progress bar +
   label only). Returns true when every visible row was updated in place;
   false means the caller should do a full body re-render (jobs added/removed
   or the page isn't showing). */
function updateDownloadsInPlace() {
  if (S.tab !== "downloads" || S.manga || S.reader) return false;
  const body = $("#dl-body");
  if (!body) return false;
  const rows = body.querySelectorAll("[data-dl-row]");
  const modeJobs = dlJobsForMode();
  if (rows.length !== modeJobs.length) return false;
  // A reorder (drag & drop) changes row ORDER without changing the set:
  // the in-place patch below only updates bars/text, so bail to a full
  // re-render whenever the DOM order no longer matches the queue order.
  for (let i = 0; i < rows.length; i++) {
    if (String(modeJobs[i].id) !== rows[i].dataset.dlRow) return false;
  }
  for (const rowEl of rows) {
    const job = modeJobs.find((j) => String(j.id) === rowEl.dataset.dlRow);
    if (!job) return false;
    // A state flip (running↔paused/queued) changes the row's buttons/progress
    // markup — let the caller do a full body re-render for that tick.
    if (rowEl.dataset.dlState && rowEl.dataset.dlState !== job.state) return false;
    rowEl.dataset.dlState = job.state;
    if (job.state === "running") {
      const bar = rowEl.querySelector("[data-dl-bar]");
      if (bar) bar.style.width = `${Math.round((((job.bytesTotal > 0 ? job.bytesFrac : job.frac) || 0)) * 100)}%`;
      const txt = rowEl.querySelector("[data-dl-text]");
      if (txt) txt.textContent = dlJobLabel(job);
      const spd = rowEl.querySelector("[data-dl-speed]");
      if (spd) spd.textContent = fmtDlSpeed(dlJobSpeed(job));
    }
  }
  return true;
}
function downloadsBodyHtml() {
  const d = S.downloads;
  const jobs = dlJobsForMode();
  return jobs.length === 0
    ? `<div class="empty"><div class="big">⬇</div><h3>No active downloads</h3><p>Queue chapters from a series page.</p></div>`
    : `<div class="list">${jobs.map((j) => `
        <div class="row dl-row${j.mangaId ? " dl-row-open" : ""}" data-dl-row="${j.id}"${j.mangaId ? ` data-dl-manga="${j.mangaId}"` : ""} title="${j.mangaId ? "Open series page" : ""}">
          <span class="nav-grip dl-grip" data-dl-grip title="Drag to change priority" aria-label="Drag to reorder">${icon("dragHandle")}</span>
          <div class="row-main">
            <strong>${esc(j.mangaTitle)}</strong>
            <div class="row-sub">${esc(j.chapterName)}</div>
            ${j.state === "failed"
              ? `<div class="row-sub" style="color:var(--bad)">Failed: ${esc(j.error || "")}</div>`
              : j.state === "running"
                ? `<div class="progress" style="margin-top:7px;max-width:320px"><div data-dl-bar style="width:${Math.round(((j.bytesTotal > 0 ? j.bytesFrac : j.frac) || 0) * 100)}%"></div></div>
                   <div class="row-sub"><span data-dl-text>${dlJobLabel(j)}</span> <span class="faint" data-dl-speed>${esc(fmtDlSpeed(dlJobSpeed(j)))}</span></div>`
                : j.state === "paused"
                  ? `<div class="row-sub">Paused${(j.bytesDone > 0 || j.bytesTotal > 0) ? ` · ${dlJobLabel(j)}` : ""}</div>`
                  : `<div class="row-sub">${j.paused ? "Paused" : "Waiting…"}</div>`}
          </div>
          ${j.state === "failed" ? `<button class="btn small" data-dl-retry="${j.id}">Retry</button>` : ""}
          ${!(j.paused ?? (j.state === "paused")) && (j.state === "running" || j.state === "queued") ? `<button class="btn small" data-dl-pause="${j.id}" title="Pause this download">${icon("pause")} Pause</button>` : ""}
          ${(j.paused ?? (j.state === "paused")) && j.state !== "failed" ? `<button class="btn small" data-dl-resume="${j.id}" title="Resume this download">${icon("play")} Resume</button>` : ""}
          <button class="btn small danger" data-dl-cancel="${j.id}">Cancel</button>
        </div>`).join("")}</div>`;
}
function bindDownloadsBody(scope) {
  const root = scope || $("#view-downloads");
  if (!root) return;
  // Whole-row click opens the series page (buttons keep their actions).
  root.querySelectorAll("[data-dl-manga]").forEach((row) =>
    row.addEventListener("click", (e) => {
      if (e.target.closest("button")) return;
      if (Date.now() < _dlSuppressOpenUntil) return; // just finished a priority drag
      openManga(+row.dataset.dlManga);
    }));
  root.querySelectorAll("[data-dl-cancel]").forEach((b) => b.onclick = async () => { await invoke("cancel_download", { id: +b.dataset.dlCancel }); refreshDownloads(); });
  root.querySelectorAll("[data-dl-retry]").forEach((b) => b.onclick = async () => { await invoke("retry_download", { id: +b.dataset.dlRetry }); refreshDownloads(); });
  root.querySelectorAll("[data-dl-pause]").forEach((b) => b.onclick = async () => { await invoke("pause_download", { id: +b.dataset.dlPause }); refreshDownloads(); });
  root.querySelectorAll("[data-dl-resume]").forEach((b) => b.onclick = async () => { await invoke("resume_download", { id: +b.dataset.dlResume }); refreshDownloads(); });
  bindDownloadsDrag(root);
}

/* ---- Downloads-tab priority drag & drop ----
   Drag a row by its grip handle to reorder the queue: earlier = higher
   priority (the pump starts queued jobs in queue order). Pointer events
   only (HTML5 DnD is unreliable in WebView2 — same approach as the
   library and Settings→Sidebar drags), bound ONCE on the persistent
   #dl-body host so per-tick rebinds can't stack handlers and progress
   re-renders mid-drag (which replace the rows) can't lose the gesture:
   move/up listeners live on the host, and a drag whose row was replaced
   underneath it aborts cleanly. */
let _dlDrag = null; // { id, rowEl, startY, active, rects: [{id, top, height}] }
let _dlSuppressOpenUntil = 0;
function dlDragClearMarks(host) {
  host.querySelectorAll("[data-dl-row]").forEach((r) => r.classList.remove("dl-drop-before", "dl-drop-after"));
}
function dlDropIndexAt(clientY, rects) {
  let insertAt = rects.length;
  for (let i = 0; i < rects.length; i++) {
    if (clientY < rects[i].top + rects[i].height / 2) { insertAt = i; break; }
    insertAt = i + 1;
  }
  return insertAt;
}
function bindDownloadsDrag(scope) {
  const host = scope.id === "dl-body" ? scope : $("#dl-body", scope);
  if (!host || host._dlDragBound) return;
  host._dlDragBound = true;
  host.addEventListener("dragstart", (e) => e.preventDefault());
  host.addEventListener("selectstart", (e) => { if (_dlDrag && _dlDrag.active) e.preventDefault(); });
  host.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    const grip = e.target.closest?.("[data-dl-grip]");
    if (!grip) return; // row clicks/buttons keep their normal behaviour
    const row = grip.closest("[data-dl-row]");
    if (!row) return;
    try { host.setPointerCapture(e.pointerId); } catch {}
    _dlDrag = { id: +row.dataset.dlRow, rowEl: row, startY: e.clientY, active: false, rects: null };
  });
  host.addEventListener("pointermove", (e) => {
    if (!_dlDrag) return;
    const dy = e.clientY - _dlDrag.startY;
    if (!_dlDrag.active) {
      if (Math.abs(dy) < 5) return;
      _dlDrag.active = true;
      _dlDrag.rects = [...host.querySelectorAll("[data-dl-row]")].map((r) => {
        const rc = r.getBoundingClientRect();
        return { id: +r.dataset.dlRow, top: rc.top, height: rc.height };
      });
      _dlDrag.rowEl.classList.add("dl-dragging");
    }
    _dlDrag.rowEl.style.transform = `translateY(${dy}px)`;
    const rects = _dlDrag.rects;
    const insertAt = dlDropIndexAt(e.clientY, rects);
    const rows = host.querySelectorAll("[data-dl-row]");
    dlDragClearMarks(host);
    if (insertAt < rects.length) rows[insertAt]?.classList.add("dl-drop-before");
    else rows[rows.length - 1]?.classList.add("dl-drop-after");
  }, { passive: true });
  const endDrag = async (e, commit) => {
    if (!_dlDrag) return;
    const drag = _dlDrag;
    _dlDrag = null;
    drag.rowEl.classList.remove("dl-dragging");
    drag.rowEl.style.transform = "";
    dlDragClearMarks(host);
    if (!commit || !drag.active) return;
    // The row was replaced by a progress re-render mid-drag: abort
    // rather than commit against a stale snapshot.
    if (!drag.rowEl.isConnected) return;
    const ids = dlJobsForMode().map((j) => j.id);
    const fromIdx = ids.indexOf(drag.id);
    if (fromIdx < 0) return;
    const insertAt = dlDropIndexAt(e.clientY, drag.rects || []);
    if (insertAt === fromIdx || insertAt === fromIdx + 1) return; // dropped back home
    const [moved] = ids.splice(fromIdx, 1);
    ids.splice(insertAt > fromIdx ? insertAt - 1 : insertAt, 0, moved);
    _dlSuppressOpenUntil = Date.now() + 400;
    try {
      await invoke("reorder_downloads", { ids, hiddenScope: !!S.hiddenMode });
      toast("Queue order updated — earlier downloads start first");
    } catch (err) { toast(String(err), { err: true }); }
    refreshDownloads();
  };
  host.addEventListener("pointerup", (e) => { endDrag(e, true); });
  host.addEventListener("pointercancel", (e) => { endDrag(e, false); });
}

/* Pause-all / Resume-all visibility, exactly one rule each:
   Pause all shows iff at least one job is actively downloading
   (running/queued AND not effectively paused — a job the global pause
   has cancelled but whose worker hasn't exited yet is NOT actively
   downloading, which is why Pause all used to linger after being
   clicked); Resume all shows iff at least one job is paused. The
   header buttons refresh in place on every downloads tick
   (updateDownloadsHeaderButtons) so individual pause/resume clicks
   move them too, not just full page re-renders. */
function dlPauseResumeVisibility(jobs) {
  return {
    hasDownloading: jobs.some((j) => !j.paused && (j.state === "running" || j.state === "queued")),
    hasPaused: jobs.some((j) => j.paused || j.state === "paused"),
  };
}
function dlHeaderButtonsHtml(jobs) {
  const { hasDownloading, hasPaused } = dlPauseResumeVisibility(jobs);
  return `${hasDownloading ? `<button class="btn" id="dl-pause-all">${icon("pause")} Pause all</button>` : ""}${hasPaused ? `<button class="btn" id="dl-resume-all">${icon("play")} Resume all</button>` : ""}`;
}
function bindDlHeaderButtons(scope) {
  const pauseBtn = $("#dl-pause-all", scope);
  if (pauseBtn) pauseBtn.onclick = async () => { await invoke("set_downloads_paused", { paused: true, hiddenScope: !!S.hiddenMode }); refreshDownloads(); };
  const resumeBtn = $("#dl-resume-all", scope);
  if (resumeBtn) resumeBtn.onclick = async () => { await invoke("set_downloads_paused", { paused: false, hiddenScope: !!S.hiddenMode }); refreshDownloads(); };
}
function updateDownloadsHeaderButtons() {
  const host = $("#dl-header-actions");
  if (!host) return;
  const jobs = dlJobsForMode();
  const countEl = $("#dl-queue-count");
  if (countEl) {
    const t = jobs.length ? `${jobs.length} in queue` : "";
    if (countEl.textContent !== t) countEl.textContent = t;
  }
  const { hasDownloading, hasPaused } = dlPauseResumeVisibility(jobs);
  const sig = `${hasDownloading ? 1 : 0}:${hasPaused ? 1 : 0}`;
  if (host.dataset.sig === sig) return;
  host.dataset.sig = sig;
  host.innerHTML = dlHeaderButtonsHtml(jobs);
  bindDlHeaderButtons(host);
}

function renderDownloads() {
  const root = $("#view-downloads");
  const d = S.downloads;
  const jobs = dlJobsForMode();
  const vis = dlPauseResumeVisibility(jobs);
  root.innerHTML = `
    <div class="view-head"><h1>${S.hiddenMode ? "Hidden · Downloads" : "Downloads"}</h1>
      <span class="subtitle" id="dl-queue-count">${jobs.length ? `${jobs.length} in queue` : ""}</span>
      <span id="dl-header-actions" data-sig="${vis.hasDownloading ? 1 : 0}:${vis.hasPaused ? 1 : 0}">${dlHeaderButtonsHtml(jobs)}</span>
      <button class="btn danger" id="dl-cancel-all">Cancel all</button>
      <div class="spacer"></div>
      <span class="subtitle">Saving to <span class="code">${esc(d.dlDir || "")}</span></span>
    </div>
    <div id="dl-body">${downloadsBodyHtml()}</div>`;
  bindDlHeaderButtons(root);
  $("#dl-cancel-all", root).onclick = async () => { await invoke("cancel_all_downloads", { hiddenScope: !!S.hiddenMode }); refreshDownloads(); };
  bindDownloadsBody(root);
}
async function refreshDownloads() {
  try {
    // Scoped snapshot (this section's jobs + its folder). Background
    // `downloads-changed` events still deliver the FULL queue; renders
    // filter by partition via dlJobsForMode().
    const r = await invoke("get_downloads", { hiddenScope: !!S.hiddenMode });
    S.downloads = { jobs: r?.jobs || [], paused: !!r?.paused, dlDir: r?.dlDir || "" };
  } catch {}
  if (S.tab === "downloads" && !S.manga && !S.reader) renderDownloads();
  renderNav();
}


/* Quality preference ("2160"|"1080"|"720"|"480"|"360"|"auto") → display
   label ("4K" / "1080p" / … / "Auto"). */
function qualityLabelOf(v) {
  const s = String(v || "").toLowerCase();
  if (s === "2160") return "4K";
  if (s === "auto") return "Auto";
  return /^[0-9]+$/.test(s) ? `${s}p` : "1080p";
}
/* Effective video-height of one stream: the reported resolution wins,
   otherwise a height parsed out of its title ("Sub - 1080p"). */
function videoHeightOf(v) {
  const r = Number(v && v.resolution) || 0;
  if (r > 0) return r;
  const t = String((v && v.title) || "").toLowerCase();
  for (const h of [2160, 1440, 1080, 720, 480, 360, 240]) {
    if (t.includes(`${h}p`) || t.includes(`${h} p`)) return h;
  }
  if (t.includes("4k") || t.includes("2160")) return 2160;
  if (t.includes("2k") || t.includes("1440")) return 1440;
  if (t.includes("full hd") || t.includes("fhd")) return 1080;
  if (t.includes(" hd") || t.includes("720")) return 720;
  return 0;
}
/* Mirror of the backend picker (source/mod.rs pick_video_both): the
   Sub/Dub preference filters first, then the quality preference picks the
   closest height at-or-below the target (lowest above it when nothing is
   at-or-below). "auto" quality keeps preferred → highest resolution. */
function pickVideoBoth(videos, audioPref, qualityPref) {
  const playable = (videos || []).filter((v) => v && v.url);
  const want = audioPref === "sub" || audioPref === "dub" ? audioPref : null;
  const audioHit = (v) => {
    if (!want) return true;
    const t = (v.title || "").toLowerCase();
    return t === want || t.startsWith(want + " ") || t.startsWith(want + " -") || t.startsWith(want + ":")
      || t.includes(" " + want + " ") || t.includes(" " + want + " -") || t.includes(" " + want + ":")
      || (want === "sub" && (t.startsWith("subtitle") || t.startsWith("subbed") || t.includes(" subtitle") || t.includes(" subbed")));
  };
  const hits = playable.filter(audioHit);
  const pool = hits.length ? hits : playable;
  const target = qualityPref && qualityPref !== "auto" ? Number(qualityPref) : 0;
  if (target > 0) {
    let best = null;
    for (const v of pool) {
      const h = videoHeightOf(v);
      if (!h || h > target) continue;
      if (!best || h > videoHeightOf(best) || (h === videoHeightOf(best) && v.preferred && !best.preferred)) best = v;
    }
    if (best) return best;
    const known = pool.filter((v) => videoHeightOf(v) > 0);
    if (known.length) {
      let low = known[0];
      for (const v of known.slice(1)) {
        const h = videoHeightOf(v);
        if (h < videoHeightOf(low) || (h === videoHeightOf(low) && v.preferred && !low.preferred)) low = v;
      }
      return low;
    }
    return pool.find((v) => v.preferred) || pool[0] || null;
  }
  return pool.find((v) => v.preferred) || [...pool].sort((a, b) => (b.resolution || 0) - (a.resolution || 0))[0] || null;
}

/* ---- manga page ---- */
let lastOpenAt = 0, lastOpenId = null;
function seriesSortAsc(id) {
  const v = S.chapterSorts && S.chapterSorts[String(id)];
  return v === "asc" || v === true; // legacy { id: true } = Asc
}
function applySeriesSort(id) {
  S.chapterAsc = seriesSortAsc(id);
}
function persistSeriesSort() {
  if (!S.manga) return;
  try {
    S.chapterSorts = S.chapterSorts || {};
    S.chapterSorts[String(S.manga.id)] = S.chapterAsc ? "asc" : "desc";
    S._chapterSortsDirty = true;
    invoke("set_setting", { key: "chapter_sorts", value: JSON.stringify(S.chapterSorts) }).catch(() => {});
  } catch {}
}
/* Restore per-series sorts from a settings payload (app_meta at boot or
   the later get_settings). Never clobbers a toggle the user made while
   boot was still in flight (dirty flag): the in-memory map already holds
   the user's intent and has been persisted above. */
function settleChapterSorts(raw) {
  if (S._chapterSortsDirty) {
    // Keep the user's in-memory map; just mark settled so later loads
    // (Settings re-reads) behave normally.
    S._chapterSortsLoaded = true;
    return;
  }
  try {
    const parsed = typeof raw === "string" ? JSON.parse(raw || "{}") : raw;
    S.chapterSorts = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch { S.chapterSorts = {}; }
  S._chapterSortsLoaded = true;
  if (S.manga && S.manga.id != null) applySeriesSort(S.manga.id);
}
async function openManga(id) {
  const now = Date.now();
  if (id === lastOpenId && now - lastOpenAt < 400) return; // mouseup+click double-fire
  lastOpenId = id; lastOpenAt = now;
  S.manga = { id };
  S.reader = null;
  S.genresExpanded = false;
  S.bookmarkedOnly = false;
  S.chapterQuery = "";
  applySeriesSort(id);
  S.mangaLoading = true;
  showView("manga");
  const root = $("#view-manga");
  root.innerHTML = loadingBlockHtml("Loading series…");
  try {
    const page = await invoke("get_manga", { id });
    S.manga = page.manga; S.chapters = page.chapters; S.defaults = page.defaults; S.novelDefaults = page.novelDefaults;
    applySeriesSort(id);
  } catch (e) {
    toast(String(e), { err: true });
    root.innerHTML = `<div class="empty"><div class="big">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><h3>Couldn't load this series</h3><p>${esc(e)}</p><button class="btn" id="m-err-back">${icon("arrowBack")} Back</button></div>`;
    $("#m-err-back", root).onclick = () => gotoTab(S.tab);
    S.mangaLoading = false;
    return;
  }
  S.mangaLoading = false;
  renderManga();
  // background refresh (details + chapters), like the egui app
  // (background completion re-renders only the manga view, never the reader)
  // refresh_manga fetches details AND chapters (with any healed key) in
  // one backend pass; calling fetch_chapters alongside it (as before)
  // doubled that network fetch + chapter merge on every open.
  Promise.allSettled([
    invoke("refresh_manga", { id, withCover: false }).catch(() => {}),
  ]).then(async () => {
    // Never clobber state while the reader is open (e.g. jumped straight in
    // from a Library cover's continue-reading button).
    if (!S.manga || S.manga.id !== id || S.reader) return;
    try {
      const page = await invoke("get_manga", { id });
      // Skip the full re-render when the background refresh changed
      // nothing visible (same chapter states) — rebuilding 1,100 rows
      // for an identical payload is pure flicker.
      const sig = (chs) => (chs || []).map((c) => [c.id, c.read ? 1 : 0, c.bookmark ? 1 : 0, c.lastPage || 0, c.durationSecs || 0, c.downloaded ? 1 : 0, c.progressSecs || 0].join(":")).join(",");
      const same = S.chapters.length === page.chapters.length && sig(S.chapters) === sig(page.chapters) && S.manga.title === page.manga.title && S.manga.favorite === page.manga.favorite;
      S.manga = page.manga;
      S.chapters = page.chapters;
      if (!same) renderManga();
    } catch {}
  });
}
/* Continue-reading from a Library cover: load the series, then open the
   reader at the oldest unread chapter. Chapters are stored newest-first
   (the reader's idx-1 = next/newer, and bulk "next unread" walks the list
   reversed), so the oldest unread is the LAST unread entry — the same
   index the series page's Resume button uses. When the series is already
   loaded (S.manga/S.chapters), that cache is reused directly. */
async function continueReadingManga(id) {
  try {
    let chapters = null;
    let manga = null;
    if (S.manga && S.manga.id === id && Array.isArray(S.chapters) && S.chapters.length) {
      manga = S.manga;
      chapters = S.chapters;
    } else {
      const page = await invoke("get_manga", { id });
      if (!page || !page.manga) return;
      manga = page.manga;
      chapters = page.chapters || [];
      S.manga = manga;
      S.chapters = chapters;
      S.defaults = page.defaults; S.novelDefaults = page.novelDefaults;
      S.genresExpanded = false;
      S.bookmarkedOnly = false;
      S.chapterQuery = "";
    }
    const unreadIdx = chapters.map((c, i) => (!c.read ? i : -1)).filter((i) => i >= 0).pop();
    if (unreadIdx === undefined || unreadIdx < 0) {
      // Nothing unread any more (just finished elsewhere): fall back to the
      // series page instead of opening the reader on a read chapter.
      showView("manga");
      renderManga();
      return;
    }
    openReader(unreadIdx);
  } catch (e) {
    toast(String(e), { err: true });
  }
}
function readerSummary(m, defaults) {
  // Anime plays in the player and novels read as one continuous strip —
  // neither has a paged/webtoon choice, so no summary is shown for them.
  const kind = (m && m.kind) || (m && m.source && m.source.startsWith("lnreader:") ? "novel" : m && m.source && m.source.startsWith("anime:") ? "anime" : "manga");
  if (kind === "anime") return "Video player";
  if (kind === "novel") return "Continuous text";
  if (m.reader) {
    const r = m.reader;
    return `${r.mode === "webtoon" ? "Webtoon" : "Paged"}${r.rtl && r.mode !== "webtoon" ? " · right-to-left" : ""}${r.dual && r.mode !== "webtoon" ? " · two pages" : ""} (custom)`;
  }
  const d = defaults || { mode: "paged", rtl: false, dual: true };
  return `${d.mode === "webtoon" ? "Webtoon" : "Paged"} (defaults)`;
}
async function undoRemoveSeries() {
  if (!S.undoRemove) return;
  const { id, deleted } = S.undoRemove;
  S.undoRemove = null;
  await invoke("set_favorite", { id, favorite: true });
  toast(deleted ? "Back in your library (deleted downloads stay deleted)" : "Restored to your library");
  if (S.manga?.id === id) { const p = await invoke("get_manga", { id }); S.manga = p.manga; renderManga(); }
}
async function refreshChapters(reloadManga = false) {
  if (!S.manga) return;
  if (reloadManga) {
    const page = await invoke("get_manga", { id: S.manga.id });
    S.manga = page.manga; S.chapters = page.chapters;
  } else {
    S.chapters = (await invoke("get_chapters", { mangaId: S.manga.id })) || S.chapters;
  }
  renderManga();
}


function renderManga() {
  const root = $("#view-manga");
  const m = S.manga;
  if (!m || !m.title) return;
  const people = [];
  if (m.author && m.author.trim()) people.push(m.author.trim());
  if (m.artist && m.artist.trim() && m.artist.trim() !== (m.author || "").trim()) people.push(m.artist.trim());
  const unreadIdx = S.chapters.map((c, i) => (!c.read ? i : -1)).filter((i) => i >= 0).pop();
  const anyRead = S.chapters.some((c) => c.read);
  const bookmarkedCount = S.chapters.filter((c) => c.bookmark).length;
  const catName = (id) => shelfName(id);
  // Kind-aware series page: anime/novels have no paged reader, no
  // "reading" wording, no chapter-number search and no count heading.
  const kind = seriesKind(m);
  const isAnime = kind === "anime";
  const isNovel = kind === "novel";
  const isManga = kind === "manga";
  const unit = isAnime ? "episodes" : isNovel ? "chapters" : "chapters";
  const resumeLabel = isAnime ? (anyRead ? "Resume" : "Watch") : isNovel ? (anyRead ? "Resume" : "Start reading") : (anyRead ? "Resume" : "Start reading");
  root.innerHTML = `
    <div class="manga-back-bar">
      <button class="btn small ghost" id="m-back">${icon("arrowBack")} Back</button>
      ${S.mangaLoading ? `<span class="spinner"></span>` : ""}
    </div>
    <div class="view-head">
      <div class="spacer"></div>
      <button class="btn small" id="m-refresh" title="Re-fetch details, cover and chapters">${icon("refresh")} Refresh</button>
    </div>
    <div class="manga-hero">
      ${m.cover ? `<img class="manga-cover" src="${esc(imgUrl(m.cover))}" alt="${esc(m.title)}">` : `<div class="manga-cover manga-cover-fallback">${bookPlaceholder("ic ic-hero ic-faint")}</div>`}
      <div class="manga-info">
        <h1>${esc(m.title)}</h1>
        ${people.length ? `<div class="meta-line">Author: ${people.map((p) => `<button class="linkish" data-meta="${esc(p)}" title="Search for this author…">${esc(p)}</button>`).join(", ")}</div>` : ""}
        ${m.status ? `<div class="meta-line">Status: <strong>${esc(m.status)}</strong></div>` : ""}
        ${m.sourceName ? `<div class="meta-line">Source: <strong>${esc(m.sourceName)}</strong></div>` : ""}
        ${(m.genres || []).length ? `<div class="genre-chips" id="genre-chips">${genreChipsHtml(m.genres, S.genresExpanded)}</div>` : ""}
        ${(m.related || []).length ? `<div class="meta-line" style="margin-top:2px"><span class="faint">Related series:</span> ${m.related.map((r) => `<button class="linkish" data-related="${esc(r)}" title="Search for this related series…">${esc(r)}</button>`).join(", ")}</div>` : ""}
        <div class="action-row">
          ${m.favorite
            ? `<button class="btn primary" id="m-fav" title="In your ${m.hidden ? "Hidden" : ""} library - click for shelf / remove options">${icon("star")} ${m.hidden ? "In Hidden library" : "In library"} ${icon("arrowDropDown", { cls: "ic ic-sm" })}</button>`
            : `<button class="btn primary" id="m-fav">${icon("star", { outline: true })} ${m.hidden ? "Add to Hidden library" : "Add to library"}</button>`}
          ${m.hidden ? `<button class="btn" id="m-unhide">${icon("visibility")} Unhide</button>` : ""}
          ${unreadIdx !== undefined && unreadIdx >= 0 ? `<button class="btn" id="m-resume">${icon("play")} ${esc(resumeLabel)}</button>` : ""}
          <button class="btn" id="m-download-menu">${icon("download")} Download ${icon("arrowDropDown", { cls: "ic ic-sm" })}</button>
          ${isManga ? `<button class="btn" id="m-markall">${S.chapters.length && S.chapters.every((c) => c.read) ? "Mark all unread" : "Mark all read"}</button>` : ""}
          ${!m.hidden && powerUserFeaturesEnabled() ? (S.hiddenHasPin
            ? `<button class="btn" id="m-hide" title="Move this series into the locked Hidden section — its downloads folder and recents move with it. It disappears from your library until you unlock Hidden.">${icon("visibilityOff", { outline: true })} Hide</button>`
            : `<span class="btn-wrap-disabled" title="You can't hide series yet because no PIN is set. Turn on Power user features and set a PIN in Settings, Advanced first - then this button will work."><button class="btn" id="m-hide" disabled title="You can't hide series yet because no PIN is set. Turn on Power user features and set a PIN in Settings, Advanced first - then this button will work.">${icon("visibilityOff", { outline: true })} Hide</button></span>`) : ""}
        </div>
        <div id="m-remove-box"></div>
      </div>
    </div>
    ${m.description ? `<div class="desc">${esc(m.description).replace(/\n/g, "<br>")}</div>` : ""}
        <div class="detail-grid">
          ${isManga ? `<div class="detail-cell"><span class="k">Reader</span><span class="v">${esc(readerSummary(m, S.defaults))}</span>
            ${m.reader ? `<button class="btn small ghost" id="m-reader-reset">Reset</button>` : ``}</div>` : ""}
          <div class="detail-cell"><span class="k">Shelf</span>
            ${selectBtnHtml("m-cat", [["0", "Default comics"], ...S.categories.map((c) => [String(c.id), c.name])], String(m.categoryId), { title: "Shelf", ariaLabel: "Shelf" })} <button class="btn small ghost" id="m-cat-manage">Manage…</button></div>
          <div class="detail-cell"><label class="chk chk-first"><input type="checkbox" id="m-autodl" ${m.autoDownload ? "checked" : ""}><span class="k">Auto-download</span> ${isAnime ? "New episodes (uncheck to exclude this series)" : "New chapters (uncheck to exclude this series)"}</label></div>
          ${isAnime ? `<div class="detail-cell"><span class="k">Audio</span><span class="seg" id="m-audiopref">${[["", "Default"], ["sub", "Sub"], ["dub", "Dub"], ["auto", "Auto"]].map(([v, l2]) => `<button class="btn small${(m.audioPref || "") === v ? " active" : ""}" data-mpref="${v}">${l2}</button>`).join("")}</span><span class="faint small">${m.audioPref ? "" : `(global: ${({ sub: "Sub", dub: "Dub", auto: "Auto" })[S.engine?.audioPref || S.settings?.animeAudioPref || "sub"] || "Sub"})`}</span></div>` : ""}
          ${isAnime ? `<div class="detail-cell"><span class="k">Quality</span><span class="seg" id="m-qualitypref">${[["", "Default"], ["2160", "4K"], ["1080", "1080p"], ["720", "720p"], ["480", "480p"], ["360", "360p"], ["auto", "Auto"]].map(([v, l2]) => `<button class="btn small${(m.qualityPref || "") === v ? " active" : ""}" data-mqpref="${v}">${l2}</button>`).join("")}</span><span class="faint small">${m.qualityPref ? "" : `(global: ${qualityLabelOf(S.engine?.qualityPref || S.settings?.animeQualityPref || "1080")})`}</span></div>` : ""}
          <div class="detail-cell">
            <button class="btn small" id="m-migrate">Migrate…</button></div>
        </div>
    <div class="section-title">${S.chapters.length} ${isAnime ? "episodes" : "chapters"}
      <div class="toolbar" style="margin-left:auto;gap:8px">
        <button class="btn small" id="m-ch-sort" title="Toggle ${isAnime ? "episode" : "chapter"} order">${icon(S.chapterAsc ? "arrowUp" : "arrowDown")} ${S.chapterAsc ? "Asc" : "Desc"}</button>
        <div class="search-box"><input type="search" id="m-ch-q" placeholder="Search ${isAnime ? "episodes" : "chapters"} by number or name…" value="${esc(S.chapterQuery || "")}" style="width:260px"></div>
        <button type="button" class="pill-toggle ${S.bookmarkedOnly ? "on" : ""}" id="m-bm-only" aria-pressed="${S.bookmarkedOnly ? "true" : "false"}"><span class="pill-dot"></span>${icon("bookmark", { outline: !S.bookmarkedOnly })} Bookmarked only (${bookmarkedCount})</button>
      </div>
    </div>
    <div id="m-chapters"></div>`;
  renderChapterList();
  bindMangaActions(unreadIdx);
}


function genreChipsHtml(genres, expanded) {
  const LIMIT = 8;
  const list = genres || [];
  const shown = expanded ? list : list.slice(0, LIMIT);
  const hidden = list.length - shown.length;
  const chips = shown.map((g) => `<button data-meta="${esc(g)}" title="Search for this tag…">${esc(g)}</button>`).join("");
  const toggle = list.length > LIMIT
    ? `<button class="more-toggle" data-genres-toggle title="${expanded ? "Show fewer tags" : `Show ${hidden} more tag(s)`}">${expanded ? "Show less" : `Show more (+${hidden})`}</button>`
    : "";
  return chips + toggle;
}
function bindMangaActions(unreadIdx) {
  const root = $("#view-manga");
  const m = S.manga;
  // Tag overflow toggle (re-renders just the chip row).
  const chipsHost = $("#genre-chips", root);
  if (chipsHost) {
    chipsHost.addEventListener("click", (e) => {
      if (e.target.closest("[data-genres-toggle]")) {
        S.genresExpanded = !S.genresExpanded;
        chipsHost.innerHTML = genreChipsHtml(m.genres || [], S.genresExpanded);
      }
    });
  }
  // In Hidden mode S.tab is already the partition tab (library/recents/
  // browse/downloads); the legacy "hidden" tab only ever showed the gate.
  $("#m-back", root).onclick = () => gotoTab(S.tab === "hidden" ? "library" : S.tab);
  $("#m-refresh", root).onclick = async () => {
    S.mangaLoading = true; renderManga();
    try { await invoke("refresh_manga", { id: m.id, withCover: true }); }
    catch (e) { toast(String(e), { err: true }); }
    // No fetch_chapters here: refresh_manga already fetched + saved the
    // chapters; get_manga below returns them. (Was a second network
    // fetch + chapter merge on every manual refresh.)
    const page = await invoke("get_manga", { id: m.id }).catch(() => null);
    if (page) { S.manga = page.manga; S.chapters = page.chapters; }
    S.mangaLoading = false; renderManga();
  };
  const favBtn = $("#m-fav", root);
  if (favBtn && m.favorite) {
    // In library: clicking opens a small menu instead of removing the series.
    favBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      const catName = (id) => shelfName(id);
      const cur = catName(m.categoryId);
      const items = [
        { label: `Shelf: ${cur} — change…`, icon: "label", onClick: () => {
          const sel = $("#m-cat", root);
          if (sel) { sel.focus(); sel.scrollIntoView({ block: "center", behavior: "smooth" }); }
        } },
        { sep: true },
        { label: "Remove from library", icon: "delete", onClick: () => openRemoveConfirm(root, m) },
      ];
      openMenu(favBtn, items);
    });
  } else if (favBtn && !m.favorite) {
    favBtn.addEventListener("click", async () => {
      await invoke("set_favorite", { id: m.id, favorite: true });
      const page = await invoke("get_manga", { id: m.id });
      S.manga = page.manga; S.chapters = page.chapters; renderManga();
      refreshLibraryData();
    });
  }
  function openRemoveConfirm(rootEl, manga) {
    $("#m-remove-box", rootEl).innerHTML = `
      <div class="banner warn" style="margin-top:10px">
        <div class="grow">Remove “${esc(manga.title)}” from your library?</div>
        <button class="btn small" id="m-remove-keep">Remove from library (keep files)</button>
        <button class="btn small danger" id="m-remove-del">Remove + delete downloads</button>
      </div>`;
    const doRemove = async (deleteDownloads) => {
      const keepBtn = $("#m-remove-keep", rootEl), delBtn = $("#m-remove-del", rootEl);
      if (keepBtn) keepBtn.disabled = true;
      if (delBtn) delBtn.disabled = true;
      try {
        await invoke("remove_from_library", { id: manga.id, deleteDownloads });
      } catch (e) {
        // Surface failures instead of silently doing nothing (a hung/failed
        // backend used to make both buttons look dead for anime series).
        toast(`Could not remove from library: ${e}`, { err: true });
        if (keepBtn) keepBtn.disabled = false;
        if (delBtn) delBtn.disabled = false;
        return;
      }
      S.undoRemove = { id: manga.id, deleted: deleteDownloads };
      toast(deleteDownloads
        ? "Removed and downloads deleted — Undo restores the entry only"
        : "Removed from library — use Undo to bring it back", { undo: undoRemoveSeries });
      // Optimistic: reflect the removal immediately (star menu → "Add to
      // library") even if the follow-up refetch is slow, then confirm.
      if (S.manga && S.manga.id === manga.id) S.manga.favorite = false;
      const page = await invoke("get_manga", { id: manga.id }).catch(() => null);
      if (page) { S.manga = page.manga; S.chapters = page.chapters; }
      renderManga();
      refreshLibraryData();
    };
    $("#m-remove-keep", rootEl).onclick = () => doRemove(false);
    $("#m-remove-del", rootEl).onclick = () => doRemove(true);
  }
  $("#m-unhide", root)?.addEventListener("click", async () => {
    try { await invoke("set_hidden", { id: m.id, hidden: false }); }
    catch (e) { toast(String(e), { err: true }); return; }
    S._hiddenLoaded = false;
    toast("Moved back to the main app — downloads moved too");
    if (S.hiddenMode) {
      // The series left this section: land on the Hidden library.
      refreshLibraryData(true).catch(() => {});
      gotoTab("library");
    } else {
      const page = await invoke("get_manga", { id: m.id }).catch(() => null);
      if (page) { S.manga = page.manga; S.chapters = page.chapters; renderManga(); }
      refreshLibraryData();
    }
  });
  $("#m-hide", root)?.addEventListener("click", async () => {
    try { await invoke("set_hidden", { id: m.id, hidden: true }); }
    catch (e) { toast(String(e), { err: true }); return; }
    S._hiddenLoaded = false;
    toast("Moved to Hidden — downloads moved to the hidden folder");
    if (S.hiddenUnlocked) await enterHiddenMode();
    else gotoTab("library");
  });
  if (unreadIdx !== undefined && unreadIdx >= 0)
    $("#m-resume", root).onclick = () => openReader(unreadIdx);
  $("#m-download-menu", root).onclick = (e) => {
    // Anime series download EPISODES, not chapters (the menu used to say
    // "All chapters / Next 5 unread" on anime pages too), and unwatched
    // episodes aren't "unread" — anime gets its own wording throughout.
    const isAnimeKind = seriesKind(m) === "anime";
    const unit = isAnimeKind ? "episode" : "chapter";
    const unreadWord = isAnimeKind ? "unwatched" : "unread";
    openMenu(e.currentTarget, [
      { label: `Next ${unreadWord} ${unit}`, icon: "download", onClick: () => bulkDl("next1") },
      { label: `Next 5 ${unreadWord} ${unit}s`, icon: "download", onClick: () => bulkDl("next5") },
      { label: `Next 10 ${unreadWord} ${unit}s`, icon: "download", onClick: () => bulkDl("next10") },
      { label: `All ${unreadWord} ${unit}s`, icon: "download", onClick: () => bulkDl("unread") },
      { sep: true },
      { label: `All ${unit}s`, icon: "download", onClick: () => bulkDl("all") },
    ]);
    async function bulkDl(mode) {
      try {
        const n = await invoke("bulk_download", { mangaId: m.id, mode });
        if (n > 0) toast(`Queued ${n} ${unit}${n === 1 ? "" : "s"}`);
        else toast(`Nothing new to download — already downloaded or queued`);
      }
      catch (err) { toast(String(err), { err: true }); }
      refreshChapters();
    }
  };
  const markAllBtn = $("#m-markall", root);
  if (markAllBtn) markAllBtn.onclick = async () => {
    const allRead = S.chapters.length > 0 && S.chapters.every((c) => c.read);
    await invoke("mark_all_read", { id: m.id, read: !allRead });
    refreshChapters(true);
  };
  $("#m-reader-reset", root)?.addEventListener("click", async () => {
    await invoke("clear_manga_reader", { id: m.id });
    toast("Reader settings reset to defaults for this series");
    const page = await invoke("get_manga", { id: m.id }); S.manga = page.manga; renderManga();
  });
  bindSelectBtn($("#m-cat", root), async (v) => {
    await invoke("set_manga_category", { id: m.id, categoryId: +v });
    const page = await invoke("get_manga", { id: m.id }); S.manga = page.manga; renderManga();
  });
  const catManageBtn = $("#m-cat-manage", root);
  if (catManageBtn) catManageBtn.onclick = () => openCategoriesModal();
  const autodlChk = $("#m-autodl", root);
  if (autodlChk) autodlChk.onchange = async (e) => {
    await invoke("set_manga_auto_download", { id: m.id, on: e.target.checked });
    toast(e.target.checked ? "Auto-download included for this series" : "Auto-download excluded for this series");
  };
  // Per-series Sub/Dub override (anime only): "" follows the global default.
  $("#m-audiopref", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-mpref]"); if (!b) return;
    const v = b.dataset.mpref;
    await invoke("set_manga_audio_pref", { id: m.id, pref: v }).catch(() => {});
    m.audioPref = v || null;
    renderManga();
    toast(v === "sub" ? "This series plays/downloads Subs" : v === "dub" ? "This series plays/downloads Dubs" : v === "auto" ? "This series: Auto (source default)" : "This series follows the global Sub/Dub default");
  });
  // Per-series quality override (anime only): "" follows the global default.
  $("#m-qualitypref", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-mqpref]"); if (!b) return;
    const v = b.dataset.mqpref;
    await invoke("set_manga_quality_pref", { id: m.id, pref: v }).catch(() => {});
    m.qualityPref = v || null;
    renderManga();
    toast(v === "" ? "This series follows the global quality default" : `This series plays/downloads ${qualityLabelOf(v)}`);
  });
  $("#m-migrate", root).onclick = () => openMigrateModal();
  $("#m-bm-only", root).onclick = (e) => {
    S.bookmarkedOnly = !S.bookmarkedOnly;
    e.currentTarget.classList.toggle("on", S.bookmarkedOnly);
    e.currentTarget.setAttribute("aria-pressed", S.bookmarkedOnly ? "true" : "false");
    renderChapterList();
  };
  $("#m-ch-sort", root)?.addEventListener("click", () => {
    S.chapterAsc = !S.chapterAsc;
    persistSeriesSort();
    renderManga();
  });
  const chQ = $("#m-ch-q", root);
  if (chQ) {
    chQ.oninput = debounce(() => { S.chapterQuery = chQ.value; renderChapterList(); }, 120);
  }
  root.querySelectorAll("[data-meta]").forEach((b) => b.addEventListener("click", () => openMetaSearch(b.dataset.meta, m.source)));
  root.querySelectorAll("[data-related]").forEach((b) => b.addEventListener("click", () => openMetaSearch(b.dataset.related, m.source)));
}


/* Does a chapter match the series-page chapter search? Matches by name
   (substring, case-insensitive) OR by number: "12", "12.5", "ch 12" and
   "chapter 12" all hit chapter 12 / 12.5, so whichever the user types works. */
function chapterMatches(c, rawQuery) {
  const q = (rawQuery || "").trim().toLowerCase();
  if (!q) return true;
  const name = (c.name || "").toLowerCase();
  if (name.includes(q)) return true;
  const numStr = q.replace(/^(ch\.?|chapter)\s*/i, "").trim();
  const num = Number(numStr);
  if (numStr !== "" && Number.isFinite(num) && typeof c.number === "number" && c.number >= 0) {
    if (Math.abs(c.number - num) < 1e-9) return true;
  }
  // "12" should also find "Chapter 12.5"-style names not carried in `number`.
  return false;
}
/* Patch the download-state cell of each visible chapter row from the
   `downloads-changed` payload — in place, so the percent next to the
   episode number advances smoothly (~3 ticks/s) like the Downloads tab,
   without re-rendering the whole list (scroll/focus preserved). */
function patchChapterDlStates(jobs) {
  const byChapter = new Map((jobs || []).map((j) => [j.chapterId, j]));
  $$("[data-dlstate]").forEach((cell) => {
    const cid = +cell.dataset.dlstate;
    const job = byChapter.get(cid);
    if (!job) return; // completion/cancel handled by the caller's refresh
    // Effectively paused = per-job paused, or queued while the global
    // pause is on (job.paused from the backend; older payloads may not
    // carry it, so fall back to the state string).
    const effectivelyPaused = job.paused ?? (job.state === "paused");
    const label = job.state === "failed"
      ? `<span class="tag" style="color:var(--bad);border:1px solid var(--bad)">Failed</span>`
      : effectivelyPaused
        ? `<button type="button" class="btn small" data-dl-resume="${job.id}" title="Resume this download">${icon("play")} Resume</button>`
        : job.state === "running"
          ? `<span class="faint small">${dlJobLabel(job)}</span>`
          : `<span class="faint small">Queued</span>`;
    // (Resume buttons patched in here are handled by the delegated
    // click handler on #m-chapters in renderChapterList.)
    if (cell.innerHTML !== label) cell.innerHTML = label;
  });
}
function renderChapterList() {
  const host = $("#m-chapters"); if (!host || !S.manga) return;
  const q = (S.chapterQuery || "").trim();
  const kindNow = seriesKind(S.manga);
  const unitWord = kindNow === "anime" ? "episodes" : "chapters";
  let shown = S.chapters.map((c, i) => [i, c]).filter(([, c]) => (!S.bookmarkedOnly || c.bookmark) && chapterMatches(c, q));
  // Stored order is newest-first (Desc). Asc reverses the DISPLAY only;
  // each row keeps its stored index, so reader navigation/mark-previous
  // semantics are unchanged.
  if (S.chapterAsc) shown = [...shown].reverse();
  if (!shown.length) {
    const msg = q
      ? `No ${unitWord} match “${esc(q)}”${S.bookmarkedOnly ? ` among bookmarked ${unitWord}` : ""}.`
      : S.bookmarkedOnly
        ? `No bookmarked ${unitWord} yet — click the bookmark icon next to one.`
        : S.chapters.length
          ? `No ${unitWord} match.`
          : S.mangaLoading
            ? `<span class="spin-row"><span class="spinner"></span> Loading ${unitWord}…</span>`
            : kindNow === "anime"
              ? `No episodes yet.<div style="margin-top:10px"><button class="btn small" id="m-ch-fetch">Load episodes</button></div>`
              : `No ${unitWord} yet.<div style="margin-top:10px"><button class="btn small" id="m-ch-fetch">Load ${unitWord}</button></div>`;
    host.innerHTML = `<p class="faint" style="padding:12px">${msg}</p>`;
    const fetchBtn = $("#m-ch-fetch", host);
    if (fetchBtn) fetchBtn.onclick = async () => {
      fetchBtn.disabled = true;
      fetchBtn.textContent = "Loading…";
      try {
        const chs = await invoke("fetch_chapters", { mangaId: S.manga.id });
        if (Array.isArray(chs)) S.chapters = chs;
        const page = await invoke("get_manga", { id: S.manga.id }).catch(() => null);
        if (page) { S.manga = page.manga; if (!chs?.length) S.chapters = page.chapters; }
      } catch (e) { toast(String(e), { err: true }); }
      renderManga();
    };
    return;
  }
  host.innerHTML = `<div class="list">${shown.map(([i, c]) => `
    <div class="row chapter-row ${c.read ? "read" : ""} ${c.bookmark ? "bookmarked" : ""}" data-idx="${i}" data-chid="${c.id}" data-read="${i}" title="Open ${esc(c.name)}" role="button" tabindex="0" aria-label="Open ${esc(c.name)}">
      <button class="icon-btn ${c.bookmark ? "on" : ""}" data-bm="${c.id}" title="${c.bookmark ? "Bookmarked — click to remove" : "Bookmark this chapter"}">${icon("bookmark", { outline: !c.bookmark })}</button>
      <div class="row-main">
        <span class="row-title">${esc(c.name)}</span>
        ${c.durationSecs > 0 ? `<span class="faint"> · ${fmtSecs(c.durationSecs)}</span>` : c.pageCount > 0 ? `<span class="faint"> · ${c.pageCount} ${c.pageCount === 1 ? "page" : "pages"}</span>` : ""}
        ${c.filler ? ` <span class="tag warn" title="Filler episode (Aniyomi)">FILLER</span>` : ""}
        ${c.scanlator ? `<span class="faint"> · ${esc(c.scanlator)}</span>` : ""}
        ${c.lastPage > 0 && !c.read ? `<span class="faint"> · page ${c.lastPage + 1}</span>` : ""}
        ${!c.read && c.durationSecs > 0 && c.progressSecs > 0 ? `<span class="faint"> · ${Math.min(99, Math.floor((c.progressSecs / c.durationSecs) * 100))}% watched</span>` : ""}
        ${c.previewUrl ? `<img class="ep-preview" loading="lazy" src="${esc(imgUrl(c.previewUrl))}" alt="">` : ""}
      </div>
      <span data-dlstate="${c.id}">${c.downloaded
        ? `<button type="button" class="tag ok dl-pill-btn" data-dl-pill="${c.id}" title="Downloaded — click for delete options">Downloaded</button>`
        : c.progress
          ? `<span class="faint small">${esc(c.progress)}</span>`
          : c.queued === "failed"
            ? `<span class="tag" style="color:var(--bad);border:1px solid var(--bad)">Failed</span>`
            : c.queued === "paused" && c.dlJobId
              ? `<button type="button" class="btn small" data-dl-resume="${c.dlJobId}" title="Resume this download">${icon("play")} Resume</button>`
              : c.queued
                ? `<span class="faint small">Queued</span>`
              : `<button class="btn small" data-dl="${c.id}" aria-label="Download">${icon("download")}</button>`}</span>
      <span class="faint small">${fmtDate(c.date)}</span>
      <button class="icon-btn" data-more="${i}" title="More">${icon("moreHoriz")}</button>
    </div>`).join("")}</div>`;
  // Delegated handlers on the persistent host (was 6 querySelectorAll
  // passes + 4-6 listeners per row on every render). Buttons keep their
  // own actions; anything else on the row opens the chapter/episode.
  // onclick/onkeydown *assignment* (not addEventListener) also covers
  // buttons patchChapterDlStates injects between renders, and can never
  // stack duplicates across re-renders.
  host.onclick = (e) => {
    const bm = e.target.closest("[data-bm]");
    if (bm) {
      (async () => {
        const ch = S.chapters.find((c) => c.id === +bm.dataset.bm);
        if (!ch) return;
        await invoke("set_chapter_bookmark", { chapterId: ch.id, bookmark: !ch.bookmark });
        ch.bookmark = !ch.bookmark; renderManga();
      })();
      return;
    }
    const pill = e.target.closest("[data-dl-pill]");
    if (pill) {
      const chId = +pill.dataset.dlPill;
      const ch = S.chapters.find((x) => x.id === chId);
      if (!ch) return;
      openMenu(pill, [
        { label: `Delete download of “${ch.name}”`, icon: "delete", danger: true, onClick: async () => {
          try { await invoke("delete_chapter_download", { mangaId: S.manga.id, chapterId: ch.id }); toast("Download deleted"); }
          catch (err) { toast(String(err), { err: true }); }
          refreshChapters();
        } },
      ]);
      return;
    }
    const resume = e.target.closest("[data-dl-resume]");
    if (resume) {
      (async () => {
        try { await invoke("resume_download", { id: +resume.dataset.dlResume }); toast("Resumed"); }
        catch (err) { toast(String(err), { err: true }); }
        refreshChapters();
      })();
      return;
    }
    const dl = e.target.closest("[data-dl]");
    if (dl) {
      (async () => {
        try {
          const n = await invoke("queue_chapter_download", { mangaId: S.manga.id, chapterId: +dl.dataset.dl });
          // n === 0 = the chapter is already queued/on disk. Saying
          // "Queued" anyway left users staring at an empty Downloads
          // page wondering where their download went.
          toast(n === 0 ? "Already downloaded or in the queue" : "Queued");
        }
        catch (err) { toast(String(err), { err: true }); }
        refreshChapters();
      })();
      return;
    }
    const more = e.target.closest("[data-more]");
    if (more) {
      const i = +more.dataset.more; const c = S.chapters[i];
      // Optimistic flip + revert-on-error: these used to await the IPC
      // and then a full get_manga reload with no error surface at all,
      // so any failure in that chain read as "mark read/unread/bookmark
      // do nothing" (delete — the only item that toasts — worked).
      const readWord = seriesKind(S.manga) === "anime" ? "watched" : "read";
      const items = [
        { label: c.read ? `Mark as un${readWord}` : `Mark as ${readWord}`, icon: "checkCircle", outline: c.read, onClick: async () => {
            const was = c.read; c.read = !was; renderChapterList();
            try { await invoke("mark_chapter_read", { chapterId: c.id, read: c.read }); }
            catch (err) { c.read = was; renderChapterList(); toast(String(err), { err: true }); return; }
            refreshChapters(true);
          } },
        { label: c.bookmark ? "Remove bookmark" : "Bookmark", icon: "bookmark", outline: !c.bookmark, onClick: async () => {
            const was = c.bookmark; c.bookmark = !was; renderChapterList();
            try { await invoke("set_chapter_bookmark", { chapterId: c.id, bookmark: c.bookmark }); }
            catch (err) { c.bookmark = was; renderChapterList(); toast(String(err), { err: true }); return; }
            refreshChapters(true);
          } },
        { label: `Mark previous as ${readWord}`, icon: "checkCircle", onClick: () => markPrevious(c.id, true) },
        { label: `Mark previous as un${readWord}`, icon: "radioUnchecked", onClick: () => markPrevious(c.id, false) },
      ];
      if (c.downloaded) {
        items.push({ sep: true });
        items.push({ label: "Delete download", icon: "delete", danger: true, onClick: async () => { await invoke("delete_chapter_download", { mangaId: S.manga.id, chapterId: c.id }); toast("Download deleted"); refreshChapters(); } });
      }
      openMenu(more, items);
      async function markPrevious(chapterId, read) {
        const n = await invoke("mark_previous", { mangaId: S.manga.id, chapterId, read });
        toast(`Marked ${n} previous ${unitWord} as ${read ? readWord : `un${readWord}`}`);
        refreshChapters(true);
      }
      return;
    }
    const row = e.target.closest(".chapter-row[data-read]");
    if (row) openReader(+row.dataset.read);
  };
  host.onkeydown = (e) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    const row = e.target.closest?.(".chapter-row[data-read]");
    if (!row || e.target !== row) return; // let button keys do their own thing
    e.preventDefault();
    openReader(+row.dataset.read);
  };
}


/* ---- reader ---- */
function spreadF(n, cur, dual, wide) {
  if (!dual || cur + 1 >= n || wide(cur) || wide(cur + 1)) return [cur, null];
  return [cur, cur + 1];
}
function clampCurF(n, cur, dual) {
  if (n === 0) return 0;
  if (dual && n >= 2) return Math.min(cur, n - 2);
  return Math.min(cur, n - 1);
}
function prevSpreadStartF(n, cur, wide) {
  // Start of the spread that ends just before cur: inverse of spreadF's
  // pairing, so a wide page before cur stays a spread of its own.
  const end = cur - 1;
  if (end <= 0 || wide(end) || wide(end - 1)) return Math.max(0, end);
  return end - 1;
}
const seriesKind = (m) => (m && m.kind) || (m && m.source && m.source.startsWith("lnreader:") ? "novel" : m && m.source && m.source.startsWith("anime:") ? "anime" : "manga");
function openReader(chapterIdx) {
  const m = S.manga;
  if (!m) return;
  const ch = S.chapters[chapterIdx];
  if (!ch) return;
  const kind = seriesKind(m);
  if (kind === "anime") { openPlayer(chapterIdx); return; }
  const prevFs = !!(S.reader && S.reader.fullscreen);
  const custom = m.reader;
  const nd = m.novelReader || S.novelDefaults || {};
  S.reader = {
    mangaId: m.id,
    kind,
    chapters: S.chapters,
    idx: chapterIdx,
    pages: [],
    html: null,
    loading: true,
    error: null,
    page: 0,
    startPage: ch.read ? 0 : (ch.lastPage || 0),
    mode: custom?.mode || S.defaults?.mode || "paged",
    rtl: custom ? custom.rtl : (S.defaults?.rtl || false),
    dual: custom ? custom.dual : (S.defaults?.dual !== false),
    custom: !!custom,
    fontSize: nd.fontSize || 19,
    lineHeight: nd.lineHeight || 1.75,
    width: nd.width || 720,
    lastVisible: 0,
    wide: new Map(),
    reqId: 0,
    fullscreen: prevFs,
  };
  showView("reader");
  loadReaderChapter(chapterIdx);
}
async function openPlayer(chapterIdx, pin = {}) {
  const m = S.manga;
  if (!m) return;
  const ch = S.chapters[chapterIdx];
  if (!ch) return;
  // Cold-open hygiene: a previous Esc/fullscreen close may have left the
  // fullscreen chrome classes on; never inherit them into a fresh open.
  if (!(S.reader && S.reader.kind === "anime")) {
    document.body.classList.remove("player-fullscreen");
    $("#view-reader")?.classList.remove("player-fullscreen");
  }
  const prev = S.reader && S.reader.kind === "anime" ? S.reader : null;
  S.reader = {
    mangaId: m.id, kind: "anime", chapters: S.chapters, idx: chapterIdx,
    // Preserve fullscreen across episode switches (Todo.md: next-episode in
    // fullscreen lost the flag, then Back raced the respawn and surfaced
    // "player IPC connect failed: os error 2").
    fullscreen: !!(prev && prev.fullscreen),
    pages: [], html: null, loading: true, error: null, page: 0, startPage: 0,
    mode: "paged", rtl: false, dual: false, custom: false, lastVisible: 0, wide: new Map(), reqId: 0,
    playerState: prev && prev.idx === chapterIdx ? prev.playerState : null,
    // Where the viewer left off when this episode was opened (seconds):
    // the player chrome's "Resume" button seeks back here. Preserved
    // across same-episode re-opens (quality switches keep the object).
    resumeSecs: (prev && prev.idx === chapterIdx && prev.resumeSecs) ? prev.resumeSecs : (!ch.read && (ch.progressSecs || 0) > 10 ? ch.progressSecs : 0),
    buffering: false,
    hosters: prev && prev.idx === chapterIdx ? prev.hosters || null : null,
    curHoster: pin.hosterName || (prev && prev.idx === chapterIdx ? prev.curHoster || null : null),
    curVideoUrl: pin.videoUrl || (prev && prev.idx === chapterIdx ? prev.curVideoUrl || null : null),
    timestamps: prev && prev.idx === chapterIdx ? prev.timestamps || [] : [],
  };
  showView("reader");
  const req = ++S.reader.reqId;
  renderReader();
  try {
    // Aniyomi flow: try the servers in order, silently — first one on
    // screen wins; if it fails (no playable video / player_open error),
    // try the next, until all servers are tried. Only when every server
    // fails do we tell the user the sources aren't working.
    let streams = S.reader.hosters ? { hosters: S.reader.hosters } : await invoke("get_episode_streams", { mangaId: m.id, chapterId: ch.id });
    if (!S.reader || S.reader.reqId !== req) return;
    const hosters = (streams && streams.hosters) || [];
    S.reader.hosters = hosters;
    if (!hosters.length) throw new Error("No playable streams for this episode — the sources aren't working right now");
    // A pinned hoster (or the one already playing) goes first; the rest
    // keep their on-screen order.
    const ordered = [...hosters];
    const pinnedIdx = ordered.findIndex((h) => h.name === (pin.hosterName || S.reader.curHoster));
    if (pinnedIdx > 0) ordered.unshift(ordered.splice(pinnedIdx, 1)[0]);
    let lastErr = null;
    for (const hoster of ordered) {
      if (!S.reader || S.reader.reqId !== req) return;
      try {
        await playHosterVideo(hoster, req, pin.startSecs);
        return;
      } catch (e) {
        if (!S.reader || S.reader.reqId !== req) return;
        lastErr = e;
      }
    }
    throw lastErr instanceof Error ? lastErr : new Error(String(lastErr || "No playable streams for this episode — the sources aren't working right now"));
  } catch (e) {
    if (!S.reader || S.reader.reqId !== req) return;
    S.reader.error = String(e && e.message ? e.message : e);
    S.reader.loading = false;
    renderReader();
  }
}
async function playHosterVideo(hoster, req, startSecs) {
  const rd = S.reader;
  if (!rd || !hoster) return;
  const ch = rd.chapters[rd.idx];
  let videos = hoster.videos;
  if (!videos || !videos.length || hoster.lazy) {
    videos = (await invoke("get_hoster_videos", { mangaId: rd.mangaId, hoster })) || [];
    hoster.videos = videos;
  }
  if (!S.reader || S.reader.reqId !== req) return;
  const playable = (videos || []).filter((v) => v && v.url);
  if (!playable.length) throw new Error(`Server “${hoster.name}” returned no playable video`);
  // Mirror the backend resolution: this series' Sub/Dub + quality overrides
  // (series page) win over the global defaults (Settings → Reader/Player).
  // AniWave-style hosters distinguish Sub/Dub only by videoTitle, and the old
  // preferred/resolution order silently picked whichever came first. A video
  // the user explicitly pinned (curVideoUrl, quality menu) still wins.
  const audioPref = (S.manga && S.manga.audioPref) || (S.engine && S.engine.audioPref) || (S.settings && S.settings.animeAudioPref) || "sub";
  const qualityPref = (S.manga && S.manga.qualityPref) || (S.engine && S.engine.qualityPref) || (S.settings && S.settings.animeQualityPref) || "1080";
  let video = playable.find((v) => v.url === rd.curVideoUrl)
    || pickVideoBoth(playable, audioPref, qualityPref);
  rd.curHoster = hoster.name;
  rd.curVideoUrl = video.url;
  rd.timestamps = video.timestamps || [];
  rd.loading = true;
  rd.buffering = false;
  rd._plStarted = false;
  rd._plFirstPos = null;
  renderReader();
  const curPos = rd.playerState && Number.isFinite(Number(rd.playerState.timePos)) ? Number(rd.playerState.timePos) : (ch && ch.progressSecs) || 0;
  await invoke("player_open", {
    mangaId: rd.mangaId, chapterId: ch.id,
    hosterName: hoster.name, videoUrl: video.url,
    startSecs: startSecs != null ? startSecs : (curPos > 0 && !ch.read ? curPos : 0),
  });
  if (!S.reader || S.reader.reqId !== req) return;
  // Phase 2: the player window is open but the stream may still be
  // connecting/buffering — show the labelled "Loading video…" overlay
  // (native video window hidden meanwhile) until playback actually
  // starts (plSetBuffering(false) from the progress/media events).
  S.reader.loading = false;
  // Unless playback already reported in during the open call.
  S.reader.buffering = !S.reader._plStarted;
  renderReader();
}
async function loadReaderChapter(idx, lastPage = false) {
  const rd = S.reader; if (!rd) return;
  const ch = rd.chapters[idx]; if (!ch) return;
  if (rd.kind === "anime") { openPlayer(idx); return; }
  rd.idx = idx; rd.loading = true; rd.error = null; rd.pages = []; rd.html = null; rd.page = 0; rd.lastVisible = 0;
  rd.startPage = lastPage ? Number.MAX_SAFE_INTEGER : (rd.idx === idx && !lastPage && ch.lastPage && !ch.read ? ch.lastPage : 0);
  rd.wide = new Map();
  const req = ++rd.reqId;
  renderReader();
  try {
    if (rd.kind === "novel") {
      const res = await invoke("get_novel_chapter", { mangaId: rd.mangaId, chapterId: ch.id });
      if (!S.reader || S.reader.reqId !== req) return;
      rd.html = (res && res.html) || "";
      rd.loading = false;
      if (!rd.html) { rd.error = "This chapter has no text"; renderReader(); return; }
      renderReader();
      // restore scroll from permille (lastPage holds 0..1000 for novels)
      const permille = ch.read ? 0 : Math.max(0, Math.min(1000, ch.lastPage || 0));
      requestAnimationFrame(() => {
        const stage = $("#rd-stage");
        if (stage) {
          const max = stage.scrollHeight - stage.clientHeight;
          stage.scrollTop = Math.round((permille / 1000) * Math.max(0, max));
        }
        onNovelScroll();
      });
      return;
    }
    const pages = (await invoke("get_reader_pages", { mangaId: rd.mangaId, chapterId: ch.id })) || [];
    if (!S.reader || S.reader.reqId !== req) return;
    if (!pages.length) { rd.error = "This chapter has no pages"; rd.loading = false; renderReader(); return; }
    rd.pages = pages; rd.loading = false;
    let start = Math.min(rd.startPage, pages.length - 1);
    if (rd.dual && rd.mode === "paged") start = clampCurF(pages.length, start, true);
    rd.page = start; rd.lastVisible = start;
    renderReader();
    saveReaderProgress();
    if (rd.mode === "webtoon") {
      requestAnimationFrame(() => {
        const el = $(".webtoon-col img[data-idx='" + start + "']");
        el?.scrollIntoView({ block: "start" });
      });
    }
  } catch (e) {
    if (!S.reader || S.reader.reqId !== req) return;
    rd.error = String(e); rd.loading = false; renderReader();
  }
}
function onNovelScroll(force = false) {
  const rd = S.reader; if (!rd || rd.kind !== "novel") return;
  const stage = $("#rd-stage"); if (!stage) return;
  const max = Math.max(1, stage.scrollHeight - stage.clientHeight);
  const permille = Math.round((stage.scrollTop / max) * 1000);
  rd.page = permille;
  const done = permille >= 980;
  rd.lastVisible = done ? 1 : 0;
  const ch = rd.chapters[rd.idx]; if (!ch) return;
  // Throttle the IPC/DB write during continuous scrolling (the bar/rd
  // updates above stay per-tick); explicit saves (close/chapter change)
  // pass force=true via readerSaveProgress.
  if (force || !rd._novelSaveAt || Date.now() - rd._novelSaveAt >= 2000) {
    rd._novelSaveAt = Date.now();
    invoke("set_chapter_progress", { chapterId: ch.id, page: permille, isRead: done, mangaId: rd.mangaId }).catch(() => {});
  }
  const bar = $(".reader-progressbar > div");
  if (bar) bar.style.width = `${Math.round((permille / 1000) * 100)}%`;
}
function persistNovelReader() {
  const rd = S.reader; if (!rd) return;
  invoke("set_novel_reader", { id: rd.mangaId, fontSize: rd.fontSize, lineHeight: rd.lineHeight, width: rd.width }).catch(() => {});
}
function currentSpread() {
  const rd = S.reader; if (!rd || !rd.pages.length) return [0, null];
  const n = rd.pages.length;
  const cur = Math.min(rd.page, n - 1);
  const dual = rd.dual && rd.mode === "paged";
  return spreadF(n, cur, dual, (i) => rd.wide.get(i) === true);
}
function readerSaveProgress(throttled = false) {
  const rd = S.reader; if (!rd) return;
  const ch = rd.chapters[rd.idx]; if (!ch) return;
  if (rd.kind === "novel") { onNovelScroll(!throttled); return; }
  if (rd.kind === "anime") return; // episode progress saves via player events
  if (throttled) {
    const now = Date.now();
    if (rd._progSaveAt && now - rd._progSaveAt < 2000) return;
    rd._progSaveAt = now;
  }
  const done = rd.pages.length > 0 && rd.lastVisible + 1 >= rd.pages.length;
  invoke("set_chapter_progress", {
    chapterId: ch.id, page: rd.page, isRead: done, mangaId: rd.mangaId,
  }).catch(() => {});
}
function saveReaderProgress(throttled = false) { readerSaveProgress(throttled); }
function gotoChapter(newIdx, lastPage = false) {
  const rd = S.reader; if (!rd) return;
  if (newIdx < 0 || newIdx >= rd.chapters.length) return;
  readerSaveProgress();
  loadReaderChapter(newIdx, lastPage);
}
let _closingReader = false;
async function closeReader() {
  if (_closingReader) return; // double-Back / Esc races
  _closingReader = true;
  try {
  readerSaveProgress();
  const wasAnime = !!(S.reader && S.reader.kind === "anime");
  const wasFs = !!(S.reader && S.reader.fullscreen);
  const wasReaderFs = !!(S.reader && S.reader.fullscreen && S.reader.kind !== "anime");
  hidePlayerThumb();
  closePlayerSettingsPop();
  if (wasReaderFs) {
    stopFsBar();
    S.reader.fullscreen = false;
    document.body.classList.remove("reader-fullscreen");
    const rv = $("#view-reader"); if (rv) rv.classList.remove("reader-fullscreen");
    try { await invoke("window_toggle_fullscreen"); } catch {}
  }
  if (wasAnime && wasFs) {
    // Exit window fullscreen FIRST and await it, before stopping mpv —
    // firing both concurrently raced the episode-switch respawn and
    // surfaced the stale-pipe IPC error on Back.
    stopFsBar();
    S.reader.fullscreen = false;
    document.body.classList.remove("player-fullscreen");
    const rv = $("#view-reader"); if (rv) rv.classList.remove("player-fullscreen");
    try { await invoke("player_toggle_fullscreen"); } catch {}
  }
  if (wasAnime) {
    // Webvideo: stop the <video> element explicitly (removing it from the
    // DOM on the next render is not guaranteed to pause every engine).
    const pv0 = $("#pl-video");
    if (pv0) { try { pv0.pause(); pv0.removeAttribute("src"); pv0.load(); } catch {} }
    // Hide the embedded video surface first so it never lingers over the
    // next view if the reader is reopened as manga/novel.
    if (inTauri()) await invoke("player_layout", { x: 0, y: 0, w: 0, h: 0, scale: 1, visible: false }).catch(() => {});
    await invoke("player_stop").catch(() => {});
  }
  S.reader = null;
  if (S.manga) {
    const id = S.manga.id;
    invoke("get_manga", { id }).then((p) => {
      if (p && S.manga?.id === id) { S.manga = p.manga; S.chapters = p.chapters; }
    }).catch(() => {});
    showView("manga"); renderManga();
  } else {
    gotoTab(S.tab);
  }
  } finally {
    _closingReader = false;
  }
}


/* Chapter options menu for inside the reader/player bars (the same
   actions as the series-page chapter "…" menu: mark read/unread,
   bookmark, delete download). Errors surface as toasts instead of
   silently doing nothing. */
function readerChapterMenuItems(rd, ch) {
  if (!ch) return [];
  // Episodes are watched, not read — same wording as the download menu.
  const readWord = rd.kind === "anime" ? "watched" : "read";
  const items = [
    { label: ch.read ? `Mark as un${readWord}` : `Mark as ${readWord}`, icon: "checkCircle", outline: ch.read, onClick: async () => {
        const was = ch.read;
        try {
          await invoke("mark_chapter_read", { chapterId: ch.id, read: !was });
          ch.read = !was;
          toast(ch.read ? `Marked as ${readWord}` : `Marked as un${readWord}`);
        } catch (err) { toast(String(err), { err: true }); }
      } },
    { label: ch.bookmark ? "Remove bookmark" : "Bookmark", icon: "bookmark", outline: !ch.bookmark, onClick: () => toggleReaderBookmark() },
  ];
  if (ch.downloaded) {
    items.push({ sep: true });
    items.push({ label: "Delete download", icon: "delete", danger: true, onClick: async () => {
        try {
          await invoke("delete_chapter_download", { mangaId: rd.mangaId, chapterId: ch.id });
          ch.downloaded = false;
          toast("Download deleted");
        } catch (err) { toast(String(err), { err: true }); }
      } });
  }
  return items;
}

function renderReader() {
  const root = $("#view-reader");
  const rd = S.reader;
  if (!rd) { root.innerHTML = ""; return; }
  if (rd.kind === "novel") return renderNovelReader(root, rd);
  if (rd.kind === "anime") return renderPlayerReader(root, rd);
  const m = S.manga || {};
  const ch = rd.chapters[rd.idx] || {};
  const [first, second] = currentSpread();
  const shown = second ? `${first + 1}-${second + 1}/${rd.pages.length}` : rd.pages.length ? `${first + 1}/${rd.pages.length}` : "";
  const pct = rd.pages.length ? Math.round(((second ?? first) + 1) / rd.pages.length * 100) : 0;
  const canPrev = rd.idx + 1 < rd.chapters.length;
  const canNext = rd.idx > 0;
  // In RTL the chapter arrows mirror: the left-pointing button jumps to the
  // next (newer) chapter and the right-pointing one to the previous (older).
  const prevBtn = `<button class="btn small" id="rd-prevch" ${canPrev ? "" : "disabled"} title="Previous chapter (older)" aria-label="Previous chapter">${icon(rd.rtl ? "skipNext" : "skipPrevious")}</button>`;
  const nextBtn = `<button class="btn small" id="rd-nextch" ${canNext ? "" : "disabled"} title="Next chapter (newer)" aria-label="Next chapter">${icon(rd.rtl ? "skipPrevious" : "skipNext")}</button>`;
  root.innerHTML = `
    <div class="reader-bar">
      <button class="btn small" id="rd-back">${icon("arrowBack")} Back</button>
      <div class="reader-center">
        ${rd.rtl
          ? `${nextBtn}<span class="reader-title">${esc(m.title || "")} — ${esc(ch.name || "")}${shown ? ` · <span class="reader-page-ind">${shown}</span>` : ""}</span>${prevBtn}`
          : `${prevBtn}<span class="reader-title">${esc(m.title || "")} — ${esc(ch.name || "")}${shown ? ` · <span class="reader-page-ind">${shown}</span>` : ""}</span>${nextBtn}`}
      </div>
      <div class="seg" id="rd-mode">
        <button class="${rd.mode === "paged" ? "active" : ""}" data-rmode="paged">Paged</button>
        <button class="${rd.mode === "webtoon" ? "active" : ""}" data-rmode="webtoon">Webtoon</button>
      </div>
      ${rd.mode === "paged" ? `
        <label class="chk" style="color:#c6cdde"><input type="checkbox" id="rd-rtl" ${rd.rtl ? "checked" : ""}> Right-to-left</label>
        <label class="chk" style="color:#c6cdde"><input type="checkbox" id="rd-dual" ${rd.dual ? "checked" : ""}> Two pages</label>` : ""}
      ${rd.custom ? `<button class="btn small ghost" id="rd-reset" title="Back to defaults for this series">Reset</button>` : ""}
      <button class="btn small ${ch.bookmark ? "on" : ""}" id="rd-bookmark" title="Bookmark this chapter (B)">${icon("bookmark", { outline: !ch.bookmark })} ${ch.bookmark ? "Bookmarked" : "Bookmark"}</button>
      <button class="btn small" id="rd-more" title="Chapter options" aria-label="Chapter options">${icon("moreHoriz")}</button>
      <button class="btn small" id="rd-fullscreen" title="Toggle fullscreen (F)">${icon(rd.fullscreen ? "fullscreenExit" : "fullscreen")}</button>
    </div>
    <div class="reader-progressbar${rd.rtl && rd.mode === "paged" ? " rtl" : ""}"><div style="width:${pct}%"></div></div>
    <div class="reader-stage ${rd.mode === "webtoon" ? "webtoon" : ""}" id="rd-stage">
      ${rd.loading && !rd.pages.length
        ? `<div class="reader-loading"><span class="spinner lg"></span><span>Loading chapter…</span></div>`
        : rd.error
          ? `<div class="reader-error"><div class="reader-error-ic">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><span>${esc(rd.error)}</span><button class="btn" id="rd-retry">${icon("refresh")} Retry</button></div>`
          : rd.mode === "webtoon"
            ? `<div class="webtoon-col" id="rd-webtoon">${rd.pages.map((p, i) => { const ar = _pageAspect.get(p); return `<img loading="lazy" data-idx="${i}" src="${esc(imgUrl(p))}"${ar ? ` style="aspect-ratio:${ar}"` : ""} alt="page ${i + 1}">`; }).join("")}
               <div style="margin-top:24px"><button class="btn" id="rd-next-btn" ${canNext ? "" : "disabled"}>Next chapter ${icon("play")}</button></div></div>`
            : `<div class="paged-wrap" id="rd-paged">
                 ${second
                   ? (rd.rtl
                     ? `<img class="side left-page" src="${esc(imgUrl(rd.pages[second]))}" alt="page ${second + 1}">
                        <img class="side right-page" src="${esc(imgUrl(rd.pages[first]))}" alt="page ${first + 1}">`
                     : `<img class="side left-page" src="${esc(imgUrl(rd.pages[first]))}" alt="page ${first + 1}">
                        <img class="side right-page" src="${esc(imgUrl(rd.pages[second]))}" alt="page ${second + 1}">`)
                   : `<img src="${esc(imgUrl(rd.pages[first]))}" alt="page ${first + 1}">`}
                 <div class="paged-zone left" id="rd-zone-l"></div>
                 <div class="paged-zone center"></div>
                 <div class="paged-zone right" id="rd-zone-r"></div>
               </div>`}
    </div>`;
  bindReaderChrome(first, second);
}


function bindReaderChrome(first, second) {
  const root = $("#view-reader");
  const rd = S.reader; if (!rd) return;
  $("#rd-back", root).onclick = closeReader;
  $("#rd-prevch", root)?.addEventListener("click", () => gotoChapter(rd.idx + 1, false));
  $("#rd-nextch", root)?.addEventListener("click", () => gotoChapter(rd.idx - 1, false));
  $("#rd-retry", root)?.addEventListener("click", () => loadReaderChapter(rd.idx));
  $("#rd-mode", root).addEventListener("click", (e) => {
    const b = e.target.closest("[data-rmode]"); if (!b) return;
    setReaderMode(b.dataset.rmode);
  });
  $("#rd-rtl", root)?.addEventListener("change", (e) => setReaderSetting({ rtl: e.target.checked }));
  $("#rd-dual", root)?.addEventListener("change", (e) => {
    const dual = e.target.checked;
    if (dual && rd.pages.length >= 2) rd.page = Math.min(rd.page, rd.pages.length - 2);
    setReaderSetting({ dual });
  });
  $("#rd-reset", root)?.addEventListener("click", async () => {
    const d = S.defaults || { mode: "paged", rtl: false, dual: true };
    rd.mode = d.mode; rd.rtl = d.rtl; rd.dual = d.dual; rd.custom = false;
    await invoke("clear_manga_reader", { id: rd.mangaId }).catch(() => {});
    renderReader(); saveReaderProgress();
  });
  $("#rd-bookmark", root).onclick = () => toggleReaderBookmark();
  $("#rd-more", root)?.addEventListener("click", (e) => openMenu(e.currentTarget, readerChapterMenuItems(rd, rd.chapters[rd.idx])));
  $("#rd-fullscreen", root)?.addEventListener("click", () => toggleReaderFullscreen());
  $("#rd-next-btn", root)?.addEventListener("click", () => gotoChapter(rd.idx - 1, false));
  const step = (dir) => {
    // _spreadStep is set only by the Ctrl+arrow key handler (below): in
    // two-page mode Ctrl+←/→ flips the whole spread, while plain ←/→,
    // clicks and the other page keys step a single page. Consumed here so a
    // later click never inherits it.
    const spread = rd._spreadStep === true && rd.dual && rd.mode === "paged";
    rd._spreadStep = false;
    const [f, s] = currentSpread();
    const viewLast = s ?? f;
    if (dir > 0) {
      // Spread step = first page not yet shown (viewLast + 1); that is +2
      // for a pair, +1 past a lone wide page, so no page is ever skipped.
      const target = spread ? viewLast + 1 : (viewLast + 1 < rd.pages.length ? rd.page + 1 : null);
      if (target !== null && target < rd.pages.length) {
        rd.page = target;
        const [, s2] = currentSpread();
        rd.lastVisible = s2 ?? rd.page;
        renderReader(); saveReaderProgress();
      } else gotoChapter(rd.idx - 1, false);
    } else if (rd.page > 0) {
      rd.page = spread ? prevSpreadStartF(rd.pages.length, rd.page, (i) => rd.wide.get(i) === true) : rd.page - 1;
      const [, s2] = currentSpread();
      rd.lastVisible = s2 ?? rd.page;
      renderReader(); saveReaderProgress();
    } else gotoChapter(rd.idx + 1, true);
  };
  $("#rd-zone-l", root)?.addEventListener("click", () => step(rd.rtl ? 1 : -1));
  $("#rd-zone-r", root)?.addEventListener("click", () => step(rd.rtl ? -1 : 1));
  root.querySelectorAll(".paged-wrap img").forEach((img) => {
    const idx = rd.rtl ? (second ?? first) : first;
    const mark = () => { if (img.naturalWidth > img.naturalHeight) rd.wide.set(idx, true); };
    if (img.complete && img.naturalWidth) mark();
    else img.addEventListener("load", mark);
  });
  const stage = $("#rd-stage", root);
  if (rd.mode === "webtoon" && stage) {
    // Learn/cache each page's aspect ratio as it loads (and apply the
    // reserved box immediately for already-cached pages) so scroll
    // positions stay stable while lazy images stream in.
    $$(".webtoon-col img[data-idx]", stage).forEach((img) => {
      const page = rd.pages[+img.dataset.idx];
      const applyAr = () => {
        if (img.naturalWidth > 0) {
          const ar = `${img.naturalWidth} / ${img.naturalHeight}`;
          _pageAspect.set(page, ar);
          img.style.aspectRatio = ar;
        }
      };
      if (img.complete && img.naturalWidth > 0) applyAr();
      else img.addEventListener("load", applyAr, { once: true });
    });
    stage.addEventListener("scroll", debounce(() => onWebtoonScroll(stage), 120), { passive: true });
    onWebtoonScroll(stage);
  }
  preloadAround();
}
function preloadAround() {
  const rd = S.reader; if (!rd || !rd.pages.length || rd.mode === "webtoon") return;
  const cur = rd.page;
  for (let k = 1; k < 6; k++) {
    const i = cur + k;
    if (i < rd.pages.length) { const im = new Image(); im.src = imgUrl(rd.pages[i]); }
  }
  for (let k = 1; k <= 2; k++) {
    const i = cur - k;
    if (i >= 0) { const im = new Image(); im.src = imgUrl(rd.pages[i]); }
  }
}
function onWebtoonScroll(stage) {
  const rd = S.reader; if (!rd || !rd.pages.length) return;
  const imgs = $$(".webtoon-col img[data-idx]", stage);
  const sr = stage.getBoundingClientRect();
  let firstVisible = null, lastVisible = null;
  for (const img of imgs) {
    const r = img.getBoundingClientRect();
    if (r.bottom > sr.top + 40 && r.top < sr.bottom - 40) {
      const i = +img.dataset.idx;
      if (firstVisible === null) firstVisible = i;
      lastVisible = i;
    }
    if (r.top > sr.bottom) break;
  }
  if (firstVisible !== null) {
    const changed = rd.page !== firstVisible || rd.lastVisible !== lastVisible;
    rd.page = firstVisible;
    rd.lastVisible = lastVisible ?? firstVisible;
    const bar = $(".reader-progressbar > div");
    if (bar) bar.style.width = `${Math.round(((rd.lastVisible + 1) / rd.pages.length) * 100)}%`;
    const ind = $(".reader-page-ind");
    if (ind) ind.textContent = `${rd.page + 1}/${rd.pages.length}`;
    if (changed) saveReaderProgress(true);
  }
  if (rd.lastVisible === rd.pages.length - 1 && rd.page !== rd.pages.length - 1) {
    rd.page = rd.pages.length - 1; saveReaderProgress();
  }
}
function setReaderMode(mode) {
  const rd = S.reader; if (!rd || rd.mode === mode) return;
  rd.mode = mode; rd.custom = true;
  invoke("set_manga_reader", { id: rd.mangaId, mode, rtl: rd.rtl, dual: rd.dual }).catch(() => {});
  renderReader(); saveReaderProgress();
}
function setReaderSetting(patch) {
  const rd = S.reader; if (!rd) return;
  Object.assign(rd, patch); rd.custom = true;
  invoke("set_manga_reader", { id: rd.mangaId, mode: rd.mode, rtl: rd.rtl, dual: rd.dual }).catch(() => {});
  renderReader(); saveReaderProgress();
}
async function toggleReaderBookmark() {
  const rd = S.reader; if (!rd) return;
  const ch = rd.chapters[rd.idx]; if (!ch) return;
  const now = !ch.bookmark;
  await invoke("set_chapter_bookmark", { chapterId: ch.id, bookmark: now }).catch(() => {});
  ch.bookmark = now;
  const mine = S.chapters.find((c) => c.id === ch.id);
  if (mine) mine.bookmark = now;
  toast(now ? "Chapter bookmarked" : "Bookmark removed");
  renderReader();
}


function renderNovelReader(root, rd) {
  const m = S.manga || {};
  const ch = rd.chapters[rd.idx] || {};
  const canPrev = rd.idx + 1 < rd.chapters.length;
  const canNext = rd.idx > 0;
  const pct = Math.min(100, Math.max(0, Math.round((rd.page || 0) / 10)));
  const shownPct = rd.html ? `${pct}%` : "";
  root.innerHTML = `
    <div class="reader-bar novel-bar">
      <button class="btn small" id="rd-back">${icon("arrowBack")} Back</button>
      <div class="reader-center">
        <button class="btn small" id="rd-prevch" ${canPrev ? "" : "disabled"} title="Previous chapter (older)" aria-label="Previous chapter">${icon("skipPrevious")}</button>
        <span class="reader-title">${esc(m.title || "")} — ${esc(ch.name || "")}${shownPct ? ` · <span class="reader-page-ind">${shownPct}</span>` : ""}</span>
        <button class="btn small" id="rd-nextch" ${canNext ? "" : "disabled"} title="Next chapter (newer)" aria-label="Next chapter">${icon("skipNext")}</button>
      </div>
      <label class="chk" style="color:#c6cdde">Font <input type="number" id="rd-n-font" min="14" max="28" value="${rd.fontSize}" style="width:56px"></label>
      <label class="chk" style="color:#c6cdde">Width <input type="number" id="rd-n-width" min="480" max="1000" step="20" value="${rd.width}" style="width:64px"></label>
      <button class="btn small ${ch.bookmark ? "on" : ""}" id="rd-bookmark" title="Bookmark this chapter (B)">${icon("bookmark", { outline: !ch.bookmark })} ${ch.bookmark ? "Bookmarked" : "Bookmark"}</button>
      <button class="btn small" id="rd-more" title="Chapter options" aria-label="Chapter options">${icon("moreHoriz")}</button>
      <button class="btn small" id="rd-fullscreen" title="Toggle fullscreen (F)">${icon(rd.fullscreen ? "fullscreenExit" : "fullscreen")}</button>
    </div>
    <div class="reader-progressbar"><div style="width:${pct}%"></div></div>
    <div class="reader-stage novel-stage" id="rd-stage">
      ${rd.loading && !rd.html
        ? `<div class="reader-loading"><span class="spinner lg"></span><span>Loading chapter…</span></div>`
        : rd.error
          ? `<div class="reader-error"><div class="reader-error-ic">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><span>${esc(rd.error)}</span><button class="btn" id="rd-retry">${icon("refresh")} Retry</button></div>`
          : `<article class="novel-text" id="rd-novel" style="max-width:${rd.width}px;font-size:${rd.fontSize}px;line-height:${rd.lineHeight}">${rd.html || ""}</article>
             <div style="text-align:center;padding:0 0 28px"><button class="btn" id="rd-next-btn" ${canNext ? "" : "disabled"}>Next chapter ${icon("play")}</button></div>`}
    </div>`;
  $("#rd-back", root).onclick = closeReader;
  $("#rd-prevch", root)?.addEventListener("click", () => gotoChapter(rd.idx + 1, false));
  $("#rd-nextch", root)?.addEventListener("click", () => gotoChapter(rd.idx - 1, false));
  $("#rd-retry", root)?.addEventListener("click", () => loadReaderChapter(rd.idx));
  $("#rd-next-btn", root)?.addEventListener("click", () => gotoChapter(rd.idx - 1, false));
  $("#rd-bookmark", root).onclick = () => toggleReaderBookmark();
  $("#rd-more", root)?.addEventListener("click", (e) => openMenu(e.currentTarget, readerChapterMenuItems(rd, rd.chapters[rd.idx])));
  $("#rd-fullscreen", root)?.addEventListener("click", () => toggleReaderFullscreen());
  const fontInp = $("#rd-n-font", root);
  const widthInp = $("#rd-n-width", root);
  const applyNovel = () => {
    rd.fontSize = Math.max(14, Math.min(28, parseInt(fontInp.value || "19", 10) || 19));
    rd.width = Math.max(480, Math.min(1000, parseInt(widthInp.value || "720", 10) || 720));
    const art = $("#rd-novel", root);
    if (art) art.style.cssText = `max-width:${rd.width}px;font-size:${rd.fontSize}px;line-height:${rd.lineHeight}`;
    persistNovelReader();
  };
  fontInp?.addEventListener("change", applyNovel);
  widthInp?.addEventListener("change", applyNovel);
  const stage = $("#rd-stage", root);
  if (stage) stage.addEventListener("scroll", debounce(() => onNovelScroll(), 120), { passive: true });
}

/* ---- Thumbfast seekbar previews (Todo.md) ----
   Hovering the seek slider asks the bridge (tachipi-bridge.lua) for a
   thumbnail at that time; mpv's Thumbfast subprocess renders it and the
   PNG comes back as a `player-thumb` event. The popup is positioned
   above the hovered point, clamped to the window. */
let _plThumbEl = null, _plThumbSecs = null, _plThumbTimer = null;
function hidePlayerThumb(clearNative = true) {
  _plThumbSecs = null;
  if (_plThumbTimer) { clearTimeout(_plThumbTimer); _plThumbTimer = null; }
  if (_plThumbEl) { _plThumbEl.remove(); _plThumbEl = null; }
  setPlayerPopupCutout(null);
  if (clearNative) invoke("player_thumbnail", { secs: 0, clear: true }).catch(() => {});
}
// Thumb previews work on every platform: the backend clips a hole out of
// the native video window for the popup (Windows HWND region / Linux X11
// shape) or minimizes the standalone player window around it (macOS /
// Linux without X11) — see player_overlay_cutout in commands.rs. The
// frontend just positions the popup; no platform gate needed.
function showPlayerThumb(secs, clientX, anchorEl) {
  const rd = S.reader;
  if (!rd || rd.kind !== "anime" || !anchorEl) return;
  // Never fight the settings popover for the same strip of screen.
  if ($("#player-settings-pop")) return;
  _plThumbSecs = secs;
  const r = anchorEl.getBoundingClientRect();
  const x = Math.max(90, Math.min(innerWidth - 90, clientX || (r.left + r.width / 2)));
  // The popup paints OVER the video (CSS z-index above playback): park
  // it just above the seekbar, clamped inside the window, and clip a
  // matching hole out of the native video window's region so the popup
  // shows through — playback size/position never changes (see
  // setPlayerPopupCutout).
  const POP_H = 188;
  const y = Math.max(8, Math.min(innerHeight - POP_H - 8, r.top - POP_H - 6));
  if (!_plThumbEl) {
    _plThumbEl = document.createElement("div");
    _plThumbEl.className = "pl-thumb";
    document.body.appendChild(_plThumbEl);
  }
  _plThumbEl.style.left = `${x}px`;
  _plThumbEl.style.top = `${y}px`;
  // Reserve the FULL popup size up front (image box + timestamp row):
  // sending the cutout while the popup still only holds the timestamp
  // — and re-sending it in the same synchronous tick the <img> is
  // inserted, before the image has laid out — clipped the bottom of
  // the thumbnail under the video. The placeholder box keeps the
  // popup at final size from the first frame; the cutout is re-sent
  // again after the image loads (player-thumb handler).
  if (!_plThumbEl.querySelector("img")) {
    _plThumbEl.innerHTML = `<div class="pl-thumb-box"></div><div class="pl-thumb-time">${fmtSecs(secs)}</div>`;
  } else {
    _plThumbEl.querySelector(".pl-thumb-time").textContent = fmtSecs(secs);
  }
  setPlayerPopupCutout(_plThumbEl);
  if (_plThumbTimer) clearTimeout(_plThumbTimer);
  _plThumbTimer = setTimeout(() => {
    if (_plThumbSecs === secs) invoke("player_thumbnail", { secs }).catch(() => {});
  }, 90);
}
function bindSeekThumb(slider) {
  if (!slider) return;
  const secsFromEvent = (e) => {
    const r = slider.getBoundingClientRect();
    if (!r.width) return null;
    const frac = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width));
    const max = Number(slider.max) || 0;
    return max > 0 ? frac * max : null;
  };
  slider.addEventListener("pointermove", (e) => {
    const s = secsFromEvent(e);
    if (s != null) showPlayerThumb(s, e.clientX, slider);
  });
  slider.addEventListener("pointerleave", () => hidePlayerThumb(true));
  slider.addEventListener("pointerdown", () => hidePlayerThumb(false));
}

/* Embedded mpv: the native video child window is a real Win32 child
   window raised above the WebView2 surface, so HTML cannot paint over
   it by z-index alone. The Thumbfast preview and the player-settings
   popover still stack ABOVE playback (CSS z-index 60/75): the backend
   clips a popup-shaped hole out of the video windows' regions
   (player_overlay_cutout — see WindowRegion in player.rs), so the
   popup shows through at that spot while the video keeps its exact
   size and position (no shifting/resizing). syncPlayerLayout is the
   single place that talks to player_layout.
   Report the video rect (CSS px + scale factor) after every player
   render and on resize; hide it when the host is gone. */
// The element whose rect is currently clipped out of the video
// windows (thumb popup or settings popover), or null.
let _playerPopupEl = null;
let _playerPopupCutoutSent = "";
/* Clip `el`'s rect out of the native video windows so the HTML popup
   (already z-indexed above the video) is visible/clickable there.
   No element (or an element outside the window) restores the full
   video surface. Deduped: hovers fire pointermove rapidly. */
function setPlayerPopupCutout(el) {
  _playerPopupEl = el || null;
  refreshPlayerPopupCutout();
}
function refreshPlayerPopupCutout() {
  if (!inTauri()) return;
  const sendClear = () => {
    if (_playerPopupCutoutSent === "clear") return;
    _playerPopupCutoutSent = "clear";
    invoke("player_overlay_cutout", { rects: [], scale: 1, visible: false }).catch(() => {});
  };
  // The backend clips ONE rect out of the video windows, so every
  // surface that must paint over the native video — the thumb/settings
  // popup, the fullscreen overlay bar, and toasts (which were
  // sometimes hidden under the player) - contributes its rect and the
  // each of those rects is clipped as its own hole (see below).
  // Wake/dim of the fs bar, popup open/close and
  // toast show/dismiss all funnel through here.
  const candidates = [];
  const pushEl = (el, prio) => {
    if (!el || !el.isConnected) return;
    const r = el.getBoundingClientRect();
    if (r.width > 0 && r.height > 0) candidates.push({ r, prio });
  };
  pushEl(_playerPopupEl, 1);
  const rd = S.reader;
  if (rd && rd.kind === "anime") {
    pushEl($("#modal-backdrop"), 0);
    pushEl($("#ctx-menu"), 2);
    const bar = $(".player-fs-bar");
    if (bar && rd.fullscreen && !bar.classList.contains("fs-dim")) pushEl(bar, 3);
    // EVERYTHING that must paint over the native video: both toast
    // stacks, context menus (chapter ⋯ menu, dropdowns), and modals
    // (full-screen backdrop — while one is open the video hides
    // behind its dim instead of shining through it).
    const toastRoot = $("#toast-root");
    if (toastRoot && toastRoot.querySelector(".toast")) pushEl(toastRoot, 4);
  }
  if (!candidates.length) { sendClear(); return; }
  // Send EVERY candidate rect (the backend punches each hole
  // individually): disjoint surfaces (seekbar thumb + fullscreen bar,
  // toast + menu) no longer merge into one giant rectangle over the
  // player. Pad each by a couple of px so edges/shadows aren't clipped.
  const scale = window.devicePixelRatio || 1;
  const rects = candidates.map((c) => {
    const r = c.r;
    return [Math.floor(r.left) - 2, Math.floor(r.top) - 2, Math.ceil(r.width) + 4, Math.ceil(r.height) + 4];
  });
  const key = rects.map((r) => r.join(",")).join(";") + "@" + scale;
  if (key === _playerPopupCutoutSent) return;
  _playerPopupCutoutSent = key;
  invoke("player_overlay_cutout", { rects, scale, visible: true }).catch(() => {});
}
let playerLayoutRO = null;
function syncPlayerLayout() {
  const el = $("#player-host");
  if (!el) {
    if (inTauri()) {
      invoke("player_layout", { x: 0, y: 0, w: 0, h: 0, scale: 1, visible: false }).catch(() => {});
      // No host -> no video windows to cut a hole in; forget the popup
      // so a stale cutout can't outlive the player.
      _playerPopupEl = null;
      refreshPlayerPopupCutout();
    }
    return;
  }
  const r = el.getBoundingClientRect();
  const scale = window.devicePixelRatio || 1;
  // Playback keeps its exact rect - popups overlay it via the region
  // cutout, never by resizing/moving the video. While the stream is
  // still loading (buffering phase) the native window stays HIDDEN so
  // the HTML "Loading video…" spinner shows instead of a black frame;
  // plSetBuffering(false) re-syncs with visible=true once it plays.
  const buffering = !!(S.reader && S.reader.buffering);
  if (inTauri()) invoke("player_layout", { x: r.x, y: r.y, w: r.width, h: r.height, scale, visible: r.width > 0 && r.height > 0 && !buffering }).catch(() => {});
  // The host moved/resized: the stored cutout is stale in host-local
  // terms (backend re-applies against new bounds, and we re-send the
  // popup rect from its current layout position).
  refreshPlayerPopupCutout();
}
function bindPlayerLayout() {
  // renderReader replaces #player-host on every render, so (re)observe the
  // CURRENT node each time; observing a detached node would go silent.
  const el = $("#player-host");
  if (!el) return;
  if (typeof ResizeObserver === "undefined") {
    if (!bindPlayerLayout._winBound) { bindPlayerLayout._winBound = true; window.addEventListener("resize", syncPlayerLayout); }
    return;
  }
  if (!playerLayoutRO) playerLayoutRO = new ResizeObserver(() => syncPlayerLayout());
  if (bindPlayerLayout._el !== el) {
    if (bindPlayerLayout._el) playerLayoutRO.unobserve(bindPlayerLayout._el);
    playerLayoutRO.observe(el);
    bindPlayerLayout._el = el;
  }
}
function fmtSecs(s) {
  s = Math.max(0, Math.floor(Number(s) || 0));
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const p = (n) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${p(m)}:${p(sec)}` : `${m}:${p(sec)}`;
}
/* In-place player progress update. NEVER re-render the player DOM on a
   progress tick: renderPlayerReader rebuilds every control, so a click,
   seek-drag or volume-drag landing between ticks was silently dropped
   (the "most controls don't work" bug). Patch only the text/bar/range
   values; a full render happens only on state-shape changes (paused flip,
   new tracks, skip-segment change, error/loading), with the scrub/volume
   ranges preserved across it. */
const PLAYER_SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2];
function playerTrackItems(rd, kind) {
  const ps = (rd && rd.playerState) || {};
  return ((ps.trackList || []).filter((t) => t.type === kind && t.id != null && t.id !== false));
}
function playerTrackLabel(t, kind) {
  const name = t.title || t.lang || `${kind} ${t.id}`;
  return t.lang && t.title ? `${name} (${esc(t.lang)})` : name;
}
/* Webvideo backend (macOS AVPlayer / Linux GStreamer): playback runs in a
   plain <video> element (no controls attribute — the HTML chrome is the
   only player UI, exactly like the mpv path on Windows). The backend
   pushes a `player-media` event (loopback-proxy src + subtitle tracks);
   these helpers drive the element directly instead of the Tauri player
   commands, which are no-ops for this backend. */
function isWebVideoPlayer() {
  const b = S.player?.backend;
  return !!b && b !== "mpv";
}
function plVideoEl() { return document.querySelector("#pl-video"); }
function plTogglePause() {
  if (isWebVideoPlayer()) {
    const v = plVideoEl();
    if (v) { if (v.paused) v.play().catch(() => {}); else v.pause(); }
    return Promise.resolve();
  }
  return invoke("player_pause");
}
function plSeek(secs) {
  secs = Math.max(0, Number(secs) || 0);
  if (isWebVideoPlayer()) {
    const v = plVideoEl();
    if (v) { try { v.currentTime = secs; } catch {} }
    return Promise.resolve();
  }
  return invoke("player_seek", { secs });
}
function plSetVolume(vol) {
  const v130 = Math.max(0, Math.min(130, Number(vol) || 0));
  if (isWebVideoPlayer()) {
    const v = plVideoEl();
    if (v) v.volume = Math.min(1, v130 / 130);
    return Promise.resolve();
  }
  return invoke("player_set_volume", { volume: v130 });
}
/* Buffering phase ("Loading video…"): patched in place (overlay +
   fs-bar hint) so playback events never rebuild the player DOM. While
   buffering, syncPlayerLayout keeps the native video window hidden so
   the HTML spinner shows instead of a black/endless frame; the first
   playing evidence clears it (and shows the resume toast if any). */
function plSetBuffering(rd, on) {
  if (!rd || rd.kind !== "anime") return;
  const was = !!rd.buffering;
  rd.buffering = !!on;
  const ov = $("#pl-buffering");
  if (ov) ov.style.display = on ? "flex" : "none";
  const fsSpin = $("#fs-buffering");
  if (fsSpin) fsSpin.style.display = on ? "inline-flex" : "none";
  if (!on) {
    rd._plStarted = true;
    if (was) {
      syncPlayerLayout();
      if (!rd._plNowToast) {
        rd._plNowToast = true;
        // Previously-started but unfinished episode: a bottom toast
        // button (10s, dismissible via its close button) offering to
        // jump back to where they left off.
        if (rd.resumeSecs > 10 && !rd._resumeToastShown) {
          rd._resumeToastShown = true;
          toast("", {
            actionLabel: `Resume where you left off — ${fmtSecs(rd.resumeSecs)}`,
            onAction: () => { plSeek(Number(rd.resumeSecs) || 0).catch(() => {}); },
            ms: 10000,
          });
        }
      }
    }
  }
}
/* Mute toggle (button next to each volume slider, and the M key):
   remembers the pre-mute volume and restores it on unmute. */
function plToggleMute(rd) {
  if (!rd) return;
  const ps = rd.playerState || (rd.playerState = {});
  const cur = Number(ps.volume ?? 100);
  if (cur > 0) {
    rd._plVolBeforeMute = cur;
    plSetVolume(0).catch(() => {});
    const el = $("#pl-vol"); if (el) el.value = 0;
    const fsEl = $("#fs-vol"); if (fsEl) fsEl.value = 0;
  } else {
    const back = rd._plVolBeforeMute > 0 ? rd._plVolBeforeMute : 100;
    plSetVolume(back).catch(() => {});
    const el = $("#pl-vol"); if (el) el.value = back;
    const fsEl = $("#fs-vol"); if (fsEl) fsEl.value = back;
  }
  // The backend volume event patches the real state in a moment; make
  // the button face match right now.
  ps.volume = cur > 0 ? 0 : (rd._plVolBeforeMute || 100);
  updateMuteButtons(rd);
}
function updateMuteButtons(rd) {
  const muted = Number((rd && rd.playerState && rd.playerState.volume) ?? 100) <= 0;
  $$(".pl-mute-btn").forEach((b) => {
    // Runs on every progress tick: only touch the DOM on a real flip.
    if (b.dataset.muted === String(muted)) return;
    b.dataset.muted = String(muted);
    b.innerHTML = icon(muted ? "volumeOff" : "volumeUp");
    b.title = muted ? "Unmute" : "Mute";
    b.setAttribute("aria-label", muted ? "Unmute" : "Mute");
  });
}
function plSetSpeed(speed) {
  if (isWebVideoPlayer()) {
    const v = plVideoEl();
    if (v) v.playbackRate = speed;
    return Promise.resolve();
  }
  return invoke("player_set_speed", { speed });
}
function plSetTrack(kind, id) {
  if (isWebVideoPlayer()) {
    applyWebVideoTrack(kind, id);
    return Promise.resolve();
  }
  return invoke("player_set_track", { kind, trackId: id });
}
function webVideoSubMap(v) {
  // Synthetic track ids: 1001.. external <track> files (payload order),
  // 2001.. tracks embedded in the stream, 3001.. embedded audio tracks.
  const ext = new Set((v._plExtTracks || []).map((t) => t.track).filter(Boolean));
  const embedded = [];
  for (let i = 0; i < v.textTracks.length; i++) {
    const t = v.textTracks[i];
    if (!ext.has(t)) embedded.push(t);
  }
  const map = new Map();
  (v._plExtTracks || []).forEach((e, i) => { if (e.track) map.set(1001 + i, e.track); });
  embedded.forEach((t, i) => map.set(2001 + i, t));
  return map;
}
function applyWebVideoTrack(kind, id) {
  const rd = S.reader; const v = plVideoEl();
  if (!v || !rd) return;
  rd.playerState = rd.playerState || {};
  if (kind === "sub") {
    const map = webVideoSubMap(v);
    const chosen = id >= 0 ? map.get(Number(id)) : null;
    for (const t of v.textTracks) { try { t.mode = (t === chosen) ? "showing" : "disabled"; } catch {} }
    rd.playerState.sid = chosen ? Number(id) : -1;
  } else if (kind === "audio" && v.audioTracks) {
    const idx = Number(id) - 3001;
    for (let i = 0; i < v.audioTracks.length; i++) v.audioTracks[i].enabled = (i === idx);
    rd.playerState.aid = Number(id);
  }
  rebuildWebVideoTrackList(rd, v);
  patchPlayerChrome(rd);
}
function rebuildWebVideoTrackList(rd, v) {
  const list = [];
  let embeddedCount = 0;
  for (let i = 0; i < v.textTracks.length; i++) {
    const t = v.textTracks[i];
    const extIdx = (v._plExtTracks || []).findIndex((e) => e.track === t);
    if (extIdx >= 0) {
      const meta = v._plExtTracks[extIdx] || {};
      list.push({ id: 1001 + extIdx, type: "sub", lang: meta.lang || t.language || "", title: meta.label || t.label || "", selected: t.mode === "showing" });
    } else {
      list.push({ id: 2001 + embeddedCount++, type: "sub", lang: t.language || "", title: t.label || t.language || "", selected: t.mode === "showing" });
    }
  }
  if (v.audioTracks) for (let i = 0; i < v.audioTracks.length; i++) {
    const t = v.audioTracks[i];
    list.push({ id: 3001 + i, type: "audio", lang: t.language || "", title: t.label || "", selected: !!t.enabled });
  }
  rd.playerState = { ...(rd.playerState || {}), trackList: list };
}
function bindWebVideoEvents(v) {
  if (v._plBound) return;
  v._plBound = true;
  const rdNow = () => { const r = S.reader; return r && r.kind === "anime" ? r : null; };
  const savePos = (rd, ended) => {
    const ch = rd.chapters[rd.idx];
    if (!ch) return;
    invoke("set_episode_progress", { chapterId: ch.id, secs: Math.floor(Number(v.currentTime) || 0), durationSecs: Math.floor(Number(v.duration) || Number(rd.playerState?.duration) || 0), ended: !!ended, mangaId: rd.mangaId }).catch(() => {});
  };
  v.addEventListener("loadedmetadata", () => {
    const rd = rdNow(); if (!rd) return;
    rd.playerState = { ...(rd.playerState || {}), duration: v.duration || 0 };
    const target = Number(v._plSeekTarget) || 0;
    if (target > 0.5) { try { v.currentTime = target; } catch {} }
    v._plSeekTarget = 0;
    rebuildWebVideoTrackList(rd, v);
    patchPlayerChrome(rd);
  });
  v.addEventListener("durationchange", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), duration: v.duration || 0 }; patchPlayerChrome(rd); } });
  v.addEventListener("timeupdate", () => {
    const rd = rdNow(); if (!rd) return;
    const pos = v.currentTime || 0;
    rd.playerState = { ...(rd.playerState || {}), timePos: pos };
    const nowSecs = Math.floor(pos);
    if (rd._plLastSaved == null || Math.abs(nowSecs - rd._plLastSaved) >= 2) { rd._plLastSaved = nowSecs; savePos(rd, false); }
    patchPlayerChrome(rd);
  });
  v.addEventListener("play", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), paused: false }; patchPlayerChrome(rd); } });
  // Buffering phases: startup wait and mid-playback rebuffers show the
  // labelled spinner; only "playing" (first frame actually rendering —
  // canplay fires earlier) hides it again.
  v.addEventListener("playing", () => { const rd = rdNow(); if (rd) plSetBuffering(rd, false); });
  const onStall = () => { const rd = rdNow(); if (rd && rd._plStarted && !v.paused) plSetBuffering(rd, true); };
  v.addEventListener("waiting", onStall);
  v.addEventListener("stalled", onStall);
  v.addEventListener("pause", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), paused: true, timePos: v.currentTime || 0 }; savePos(rd, false); patchPlayerChrome(rd); } });
  v.addEventListener("seeked", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), timePos: v.currentTime || 0 }; savePos(rd, false); patchPlayerChrome(rd); } });
  v.addEventListener("volumechange", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), volume: Math.round(v.volume * 130) }; patchPlayerChrome(rd); } });
  v.addEventListener("ratechange", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), speed: v.playbackRate || 1 }; patchPlayerChrome(rd); } });
  v.addEventListener("ended", () => { const rd = rdNow(); if (rd) { rd.playerState = { ...(rd.playerState || {}), ended: true, paused: true }; savePos(rd, true); patchPlayerChrome(rd); } });
  v.addEventListener("error", () => {
    const rd = rdNow();
    if (!rd || !v.src || v._plErrShown) return;
    v._plErrShown = true;
    rd.error = "Could not play this video — the system media engine (AVPlayer/GStreamer) does not support this stream's container or codec.";
    rd.loading = false;
    renderReader();
  });
  if (v.textTracks) v.textTracks.addEventListener("change", () => { const rd = rdNow(); if (rd) { rebuildWebVideoTrackList(rd, v); patchPlayerChrome(rd); } });
  if (v.audioTracks) v.audioTracks.addEventListener("change", () => { const rd = rdNow(); if (rd) { rebuildWebVideoTrackList(rd, v); patchPlayerChrome(rd); } });
  v.addEventListener("dblclick", () => { const rd = rdNow(); if (rd) togglePlayerFullscreen(rd); });
  // Right-click pauses (same as the mpv bridge); left click has no
  // action so double-click-to-fullscreen can never leak a pause.
  v.addEventListener("contextmenu", (e) => { const rd = rdNow(); if (!rd) return; e.preventDefault(); plTogglePause().catch(() => {}); });
}
function syncWebVideo(rd) {
  if (!isWebVideoPlayer() || !rd || rd.kind !== "anime") return;
  const media = rd._plMedia;
  const v = plVideoEl();
  if (!media || !v) return;
  const seq = String(rd._plMediaSeq || 0);
  if (v.dataset.plSeq === seq) return;
  const fresh = rd._plMediaAppliedSeq !== rd._plMediaSeq;
  const seekTarget = fresh ? (Number(media.startSecs) || 0) : (Number(rd.playerState?.timePos) || 0);
  v.querySelectorAll("track").forEach((t) => t.remove());
  v._plExtTracks = [];
  for (const s of media.subTracks || []) {
    const tr = document.createElement("track");
    tr.kind = "subtitles";
    tr.label = s.label || "Subtitle";
    tr.srclang = s.lang || "und";
    tr.src = s.url;
    v.appendChild(tr);
    v._plExtTracks.push({ track: tr.track || null, label: s.label || "", lang: s.lang || "" });
  }
  v.dataset.plSeq = seq;
  rd._plMediaAppliedSeq = rd._plMediaSeq;
  v._plSeekTarget = seekTarget;
  v._plErrShown = false;
  bindWebVideoEvents(v);
  v.removeAttribute("src");
  v.src = media.src;
  v.load();
  const pr = v.play();
  if (pr && pr.catch) pr.catch(() => {});
}
function fmtPlayerSpeed(speed) {
  const s = Number(speed);
  if (!Number.isFinite(s) || s <= 0) return "1×";
  return `${String(Math.round(s * 100) / 100)}×`;
}
function closePlayerSettingsPop() {
  if (!$("#player-settings-pop")) return;
  $("#player-settings-pop")?.remove();
  if (_playerPopupEl && _playerPopupEl.id === "player-settings-pop") setPlayerPopupCutout(null);
}
document.addEventListener("mousedown", (e) => {
  const pop = $("#player-settings-pop");
  if (pop && !pop.contains(e.target) && !e.target.closest?.("[data-player-settings]")) closePlayerSettingsPop();
});
function openPlayerSettingsMenu(anchor, rd) {
  const existing = $("#player-settings-pop");
  if (existing && existing.dataset.for === anchor.id) { closePlayerSettingsPop(); return; }
  closePlayerSettingsPop();
  const ps = rd.playerState || {};
  const hoster = (rd.hosters || []).find((h) => h.name === rd.curHoster);
  const videos = hoster ? (hoster.videos || []).filter((v) => v.url) : [];
  const subItems = playerTrackItems(rd, "sub");
  const audioItems = playerTrackItems(rd, "audio");
  const curSub = ps.sid == null || ps.sid === false ? -1 : Number(ps.sid);
  const curAud = ps.aid == null || ps.aid === false ? -1 : Number(ps.aid);
  const curSpeed = Number(ps.speed ?? 1) || 1;
  const seg = (label, inner) => `<div class="player-settings-label">${label}</div><div class="seg">${inner}</div>`;
  const none = `<button type="button" class="active">None</button>`;
  const qualitySeg = videos.length > 1
    ? seg("Quality", videos.map((v) => `<button type="button" class="${v.url === rd.curVideoUrl ? "active" : ""}" data-player-quality="${esc(v.url)}">${esc(v.title || (`${v.resolution || ""}p`.replace(/^p$/, "auto")))}${v.preferred ? " ★" : ""}</button>`).join(""))
    : `<div class="player-settings-label">Quality</div><div class="player-settings-empty">Only one quality is available for this episode.</div>`;
  const subSeg = seg("Subtitle", [none, ...subItems.map((t) => `<button type="button" class="${Number(t.id) === curSub ? "active" : ""}" data-player-track="sub" data-track-id="${esc(String(t.id))}">${esc(playerTrackLabel(t, "sub"))}</button>`)].join(""));
  const audioSeg = seg("Audio", [none, ...audioItems.map((t) => `<button type="button" class="${Number(t.id) === curAud ? "active" : ""}" data-player-track="audio" data-track-id="${esc(String(t.id))}">${esc(playerTrackLabel(t, "audio"))}</button>`)].join(""));
  const speedSeg = seg("Playback speed", PLAYER_SPEEDS.map((s) => `<button type="button" class="${Math.abs(s - curSpeed) < 0.01 ? "active" : ""}" data-player-speed="${s}">${fmtPlayerSpeed(s)}</button>`).join(""));
  const pop = document.createElement("div");
  pop.className = "player-settings-pop";
  pop.id = "player-settings-pop";
  pop.dataset.for = anchor.id;
  pop.innerHTML = `${qualitySeg}${subSeg}${audioSeg}${speedSeg}`;
  document.body.appendChild(pop);
  const r = anchor.getBoundingClientRect();
  const pw = pop.offsetWidth || 280;
  const ph = pop.offsetHeight || 260;
  pop.style.left = `${Math.max(8, Math.min(r.right - pw, innerWidth - pw - 8))}px`;
  let top = Math.max(8, Math.min(r.top - ph - 8, innerHeight - ph - 8));
  pop.style.top = `${top}px`;
  // The popover opens upward OVER the video (CSS z-index 75 above
  // playback): clip its rect out of the native video windows so it
  // paints/clicks on top — playback itself never moves/resizes.
  setPlayerPopupCutout(pop);
  pop.querySelectorAll("[data-player-quality]").forEach((b) => b.addEventListener("click", async () => {
    const h = (rd.hosters || []).find((x) => x.name === rd.curHoster);
    if (!h) return;
    const wasPos = rd.playerState && Number.isFinite(Number(rd.playerState.timePos)) ? Number(rd.playerState.timePos) : 0;
    rd.curVideoUrl = b.dataset.playerQuality;
    closePlayerSettingsPop();
    try { await playHosterVideo(h, rd.reqId, wasPos > 0 ? wasPos : undefined); }
    catch (err) { rd.error = String(err); rd.loading = false; renderReader(); }
  }));
  pop.querySelectorAll("[data-player-track]").forEach((b) => b.addEventListener("click", async () => {
    closePlayerSettingsPop();
    await plSetTrack(b.dataset.playerTrack, +b.dataset.trackId).catch((err) => toast(String(err), { err: true }));
  }));
  pop.querySelectorAll("[data-player-speed]").forEach((b) => b.addEventListener("click", async () => {
    const speed = Number(b.dataset.playerSpeed);
    closePlayerSettingsPop();
    rd.playerState = { ...(rd.playerState || {}), speed };
    await plSetSpeed(speed).catch((err) => toast(String(err), { err: true }));
  }));
}
function patchPlayerChrome(rd) {
  const ps = rd.playerState || {};
  const ch = rd.chapters[rd.idx] || {};
  const pos = Number(ps.timePos ?? ch.progressSecs ?? 0);
  const dur = Number(ps.duration ?? ch.durationSecs ?? 0);
  const seekEl = $("#pl-seek");
  if (seekEl && document.activeElement !== seekEl) {
    if (dur > 0 && +seekEl.max !== Math.round(dur)) seekEl.max = Math.max(1, Math.round(dur));
    seekEl.value = Math.round(pos);
  }
  const pct = dur > 0 ? Math.min(100, Math.round((pos / dur) * 100)) : 0;
  // No top progress bar in the anime player (Todo.md round 11: only the
  // bottom seek slider) — manga/novel readers keep theirs. The fullscreen
  // slim bar's sliver is patched below with the rest of the fs bar.
  const label = `${fmtSecs(pos)}${dur > 0 ? ` / ${fmtSecs(dur)}` : ""}`;
  $$(".player-time").forEach((el) => { if (el.textContent !== label) el.textContent = label; });
  const volEl = $("#pl-vol");
  if (volEl && document.activeElement !== volEl && ps.volume != null) volEl.value = Math.round(Number(ps.volume) || 100);
  const pp = $("#pl-playpause");
  if (pp && pp.dataset.paused !== String(!!ps.paused)) {
    pp.dataset.paused = String(!!ps.paused);
    pp.innerHTML = `${icon(ps.paused ? "play" : "pause")} ${ps.paused ? "Play" : "Pause"}`;
  }
  // Track/speed state is consumed by the settings popover when opened;
  // never rebuild the player DOM on property ticks.
  // Skip-segment button: toggle in place instead of re-rendering.
  const skipBtn = $("#pl-skip");
  const posNow = Number(ps.timePos ?? ch.progressSecs ?? 0);
  const activeTs = (rd.timestamps || []).find((t) => posNow >= Number(t.start || 0) && posNow < Number(t.end || 0));
  if (skipBtn && !activeTs) skipBtn.remove();
  else if (!skipBtn && activeTs) {
    const b = document.createElement("button");
    b.className = "btn small primary"; b.id = "pl-skip";
    b.title = `Skip to ${fmtSecs(activeTs.end)}`;
    b.innerHTML = `Skip ${esc(activeTs.name || activeTs.kind || "segment")} ${icon("skipNext")}`;
    b.addEventListener("click", () => plSeek(Number(activeTs.end || 0)).catch(() => {}));
    $(".player-chrome")?.before(b);
  }
  // Fullscreen slim bar: patch in place too (never a full re-render).
  const fsSeek = $("#fs-seek");
  if (fsSeek && document.activeElement !== fsSeek) {
    if (dur > 0 && +fsSeek.max !== Math.round(dur)) fsSeek.max = Math.max(1, Math.round(dur));
    fsSeek.value = Math.round(pos);
  }
  const fsVol = $("#fs-vol");
  if (fsVol && document.activeElement !== fsVol && ps.volume != null) fsVol.value = Math.round(Number(ps.volume) || 100);
  const fsPP = $("#fs-playpause");
  if (fsPP && fsPP.dataset.paused !== String(!!ps.paused)) {
    fsPP.dataset.paused = String(!!ps.paused);
    fsPP.innerHTML = `${icon(ps.paused ? "play" : "pause")} ${ps.paused ? "Play" : "Pause"}`;
  }
  // Mute buttons follow the volume state (backend volume events land here).
  updateMuteButtons(rd);
  // Buffering hint/overlay follow the buffering phase.
  const fsSpin = $("#fs-buffering");
  if (fsSpin) fsSpin.style.display = rd.buffering ? "inline-flex" : "none";
  const ov = $("#pl-buffering");
  if (ov) ov.style.display = rd.buffering ? "flex" : "none";
}
/* Manga / light-novel reader fullscreen (Todo.md): same window-fullscreen
   backend toggle as the player, with the app chrome hidden and the reader
   edge-to-edge. The reader bar stays visible (Back / Exit reachable);
   Esc exits fullscreen first (handled in the reader key listener). */
let _togglingReaderFs = false;
async function toggleReaderFullscreen() {
  const rd = S.reader;
  if (!rd || rd.kind === "anime" || _togglingReaderFs) return;
  _togglingReaderFs = true;
  try {
    const on = await invoke("window_toggle_fullscreen");
    rd.fullscreen = !!on;
    document.body.classList.toggle("reader-fullscreen", !!on);
    const root = $("#view-reader");
    if (root) root.classList.toggle("reader-fullscreen", !!on);
    const btn = $("#rd-fullscreen");
    if (btn) { btn.innerHTML = icon(on ? "fullscreenExit" : "fullscreen"); btn.title = on ? "Exit fullscreen (Esc/F)" : "Toggle fullscreen (F)"; }
  } catch (e) { toast(String(e), { err: true }); }
  finally { _togglingReaderFs = false; }
}
let _togglingFs = false;
async function togglePlayerFullscreen(rd) {
  if (_togglingFs) return; // rapid F-key / button double-toggles desync
  _togglingFs = true;
  try {
    const on = await invoke("player_toggle_fullscreen");
    if (rd) rd.fullscreen = !!on;
    // True fullscreen: hide the app chrome (titlebar + sidebar), zero the
    // reader padding, and let the video stage take the whole client area;
    // the control chrome overlays the bottom of the video instead of
    // reserving layout space. syncPlayerLayout then stretches the native
    // mpv host over the full-screen #player-host rect.
    document.body.classList.toggle("player-fullscreen", !!on);
    const root = $("#view-reader");
    if (root) root.classList.toggle("player-fullscreen", !!on);
    if (on) wakeFsBar(); else stopFsBar();
    const btn = $("#pl-fullscreen");
    if (btn) { btn.innerHTML = `${icon(on ? "fullscreenExit" : "fullscreen")} ${on ? "Exit fullscreen" : "Fullscreen"}`; btn.title = "Toggle fullscreen (F)"; }
    requestAnimationFrame(() => syncPlayerLayout());
    // Window resize settles over a few frames; re-sync to be safe.
    setTimeout(() => syncPlayerLayout(), 120);
    setTimeout(() => syncPlayerLayout(), 350);
  } catch (e) { toast(String(e), { err: true }); }
  finally { _togglingFs = false; }
}
/* Fullscreen slim bar (Todo.md: "no ui in fullscreen"): guaranteed HTML
   affordance that lives below the video stage in flow, so the native mpv
   HWND (raised HWND_TOP) can never cover it. Auto-dims to a progress
   sliver after inactivity; any mouse move wakes it. uosc inside mpv is
   flashed on entering fullscreen by the backend; this bar is the floor. */
let _fsDimTimer = null, _fsMouseBound = false;
/* The fullscreen bar is an overlay (no layout space, so the video never
   shifts): shown on demand, hidden again quickly. Pointer proximity to
   the BOTTOM edge wakes it — moving the mouse around mid-screen does
   not keep it alive. Explicit control interactions call wakeFsBar()
   directly. The bar's rect is clipped out of the native video window
   while visible (refreshPlayerPopupCutout) and restored when it dims. */
function wakeFsBar() {
  const bar = $(".player-fs-bar");
  if (!bar) return;
  bar.classList.remove("fs-dim");
  refreshPlayerPopupCutout();
  clearTimeout(_fsDimTimer);
  _fsDimTimer = setTimeout(() => {
    const b = $(".player-fs-bar");
    if (b) b.classList.add("fs-dim");
    refreshPlayerPopupCutout();
  }, 1600);
  if (!_fsMouseBound) {
    _fsMouseBound = true;
    document.addEventListener("mousemove", (e) => {
      if (S.reader && S.reader.kind === "anime" && S.reader.fullscreen && e.clientY >= innerHeight - 110) wakeFsBar();
    }, { passive: true });
  }
}
function stopFsBar() {
  clearTimeout(_fsDimTimer);
  const b = $(".player-fs-bar");
  if (b) b.classList.add("fs-dim");
  refreshPlayerPopupCutout();
}
/* Windows plays through mpv with uosc, which draws its own fullscreen
   controls; the HTML fullscreen bar would cover them. */
function uoscActive() { return /Windows/.test(navigator.userAgent || ""); }
function fsBarHtml(rd, ps, ch, pos, dur, pct) {
  // String concatenation, NOT a template literal: this is interpolated
  // inside renderPlayerReader's own nested template branch, where a
  // backtick would terminate the outer template early.
  // Round 12: Back | prev-ep | −10s | play/pause | +10s | next-ep | seek
  // | time | volume | Exit fullscreen. No separate progress sliver after
  // the toggle (the seek slider IS the progress display).
  const canPrev = rd.idx + 1 < rd.chapters.length;
  const canNext = rd.idx > 0;
  return '<div class="player-fs-bar" id="pl-fs-bar">'
    + '<div class="fs-bar-row">'
    + '<button class="btn small" id="fs-back" title="Back (Esc)">' + icon("arrowBack") + ' Back</button>'
    + '<button class="btn small" id="fs-prevch" title="Previous episode" aria-label="Previous episode" ' + (canPrev ? '' : 'disabled') + '>' + icon("skipPrevious") + '</button>'
    + '<button class="btn small" id="fs-back10" title="Back 10 seconds" aria-label="Back 10 seconds">−10s</button>'
    + '<button class="btn small" id="fs-playpause" data-paused="' + (!!ps.paused) + '" title="Play / pause (Space)">' + icon(ps.paused ? "play" : "pause") + ' ' + (ps.paused ? "Play" : "Pause") + '</button>'
    + '<button class="btn small" id="fs-fwd10" title="Forward 10 seconds" aria-label="Forward 10 seconds">+10s</button>'
    + '<button class="btn small" id="fs-nextch" title="Next episode" aria-label="Next episode" ' + (canNext ? '' : 'disabled') + '>' + icon("skipNext") + '</button>'
    + '<input type="range" class="fs-seek" id="fs-seek" min="0" max="' + Math.max(1, Math.round(dur)) + '" value="' + Math.round(pos) + '" aria-label="Seek">'
    + '<span class="fs-buffering" id="fs-buffering" style="display:none"><span class="spinner"></span> Loading…</span>'
    + '<span class="reader-page-ind player-time">' + fmtSecs(pos) + (dur > 0 ? ' / ' + fmtSecs(dur) : '') + '</span>'
    + '<label class="chk fs-vol">Vol <input type="range" id="fs-vol" min="0" max="130" value="' + Math.round(Number(ps.volume ?? 100) || 100) + '" aria-label="Volume"></label>'
    + '<button class="btn small pl-mute-btn" id="fs-mute" title="Mute" aria-label="Mute">' + icon(Number(ps.volume ?? 100) <= 0 ? "volumeOff" : "volumeUp") + '</button>'
    + '<button class="btn small player-settings-btn" id="fs-settings" data-player-settings title="Player settings: quality, subtitles, audio, speed" aria-label="Player settings">' + icon("settings") + '</button>'
    + '<button class="btn small" id="fs-exit" title="Exit fullscreen (Esc/F)">' + icon("fullscreenExit") + ' Exit fullscreen</button>'
    + '</div>'
    + '</div>';
}
function bindFsBar(root, rd) {
  $("#fs-back", root)?.addEventListener("click", () => closeReader());
  $("#fs-exit", root)?.addEventListener("click", () => togglePlayerFullscreen(rd));
  $("#fs-playpause", root)?.addEventListener("click", async () => { await plTogglePause().catch((e) => toast(String(e), { err: true })); wakeFsBar(); });
  $("#fs-prevch", root)?.addEventListener("click", () => { gotoChapter(rd.idx + 1, false); wakeFsBar(); });
  $("#fs-nextch", root)?.addEventListener("click", () => { gotoChapter(rd.idx - 1, false); wakeFsBar(); });
  const curFsPos = () => {
    const s = $("#fs-seek", root);
    const fromSlider = s && document.activeElement === s ? Number(s.value) : NaN;
    if (Number.isFinite(fromSlider)) return fromSlider;
    return Number(rd.playerState?.timePos ?? 0) || 0;
  };
  $("#fs-back10", root)?.addEventListener("click", async () => { await plSeek(Math.max(0, curFsPos() - 10)).catch(() => {}); wakeFsBar(); });
  $("#fs-fwd10", root)?.addEventListener("click", async () => { await plSeek(curFsPos() + 10).catch(() => {}); wakeFsBar(); });
  $("#fs-settings", root)?.addEventListener("click", (e) => { openPlayerSettingsMenu(e.currentTarget, rd); wakeFsBar(); });
  $("#fs-mute", root)?.addEventListener("click", () => { plToggleMute(rd); wakeFsBar(); });
  const volEl = $("#fs-vol", root);
  volEl?.addEventListener("input", (e) => { rd._plVolHold = +e.target.value; if (+e.target.value > 0) rd._plVolBeforeMute = +e.target.value; plSetVolume(+e.target.value).catch(() => {}); wakeFsBar(); });
  volEl?.addEventListener("change", async (e) => { rd._plVolHold = null; await plSetVolume(+e.target.value).catch(() => {}); wakeFsBar(); });
  const seekEl = $("#fs-seek", root);
  bindSeekThumb(seekEl);
  seekEl?.addEventListener("input", (e) => {
    rd._plSeekHold = +e.target.value;
    const dur = Number(seekEl.max || 0);
    $$(".player-time").forEach((el) => { el.textContent = `${fmtSecs(+e.target.value)}${dur > 0 ? ` / ${fmtSecs(dur)}` : ""}`; });
    wakeFsBar();
  });
  seekEl?.addEventListener("change", async (e) => { rd._plSeekHold = null; await plSeek(+e.target.value).catch(() => {}); wakeFsBar(); });
  wakeFsBar();
}
function renderPlayerReader(root, rd) {
  const m = S.manga || {};
  const ch = rd.chapters[rd.idx] || {};
  const canPrev = rd.idx + 1 < rd.chapters.length;
  const canNext = rd.idx > 0;
  // Webvideo: pause the outgoing <video> before its DOM is replaced (and
  // capture its position, so a re-render resumes where it left off).
  const oldV = $("#pl-video");
  if (oldV) { try { if (Number.isFinite(oldV.currentTime)) rd.playerState = { ...(rd.playerState || {}), timePos: oldV.currentTime }; oldV.pause(); } catch {} }
  const ps = rd.playerState || {};
  const pos = Number(ps.timePos ?? ch.progressSecs ?? 0);
  const dur = Number(ps.duration ?? ch.durationSecs ?? 0);
  const pct = dur > 0 ? Math.min(100, Math.round((pos / dur) * 100)) : 0;
  const installed = S.player?.installed;
  const installing = S.player?.state === "installing";
  // OP/ED skip markers for the current video. (No hoster picker anymore:
  // openPlayer silently tries the servers in order — see openPlayer.)
  const tsList = rd.timestamps || [];
  const activeTs = tsList.find((t) => pos >= Number(t.start || 0) && pos < Number(t.end || 0));
  const skipHtml = activeTs
    ? `<button class="btn small primary" id="pl-skip" title="Skip to ${fmtSecs(activeTs.end)}">Skip ${esc(activeTs.name || activeTs.kind || "segment")} ${icon("skipNext")}</button>`
    : "";
  root.innerHTML = `
    <div class="reader-bar player-bar">
      <button class="btn small" id="rd-back">${icon("arrowBack")} Back</button>
      <div class="reader-center">
        <button class="btn small" id="rd-prevch" ${canPrev ? "" : "disabled"} title="Previous episode (older)" aria-label="Previous episode">${icon("skipPrevious")}</button>
        <span class="reader-title">${esc(m.title || "")} — ${esc(ch.name || "")} · <span class="reader-page-ind player-time">${fmtSecs(pos)}${dur > 0 ? ` / ${fmtSecs(dur)}` : ""}</span></span>
        <button class="btn small" id="rd-nextch" ${canNext ? "" : "disabled"} title="Next episode (newer)" aria-label="Next episode">${icon("skipNext")}</button>
      </div>
      <button class="btn small ${ch.bookmark ? "on" : ""}" id="rd-bookmark" title="Bookmark this episode (B)">${icon("bookmark", { outline: !ch.bookmark })} ${ch.bookmark ? "Bookmarked" : "Bookmark"}</button>
      <button class="btn small" id="rd-more" title="Episode options" aria-label="Episode options">${icon("moreHoriz")}</button>
    </div>
    <div class="reader-stage player-stage" id="rd-stage">
      ${rd.error
        ? `<div class="reader-error"><div class="reader-error-ic">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><span>${esc(rd.error)}</span>
            ${installed ? `<button class="btn" id="rd-retry">${icon("refresh")} Retry</button>` : `<button class="btn primary" id="rd-player-install">${icon("download")} Install player</button>`}</div>`
        : rd.loading
          ? `<div class="reader-loading"><span class="spinner lg"></span><span>Starting player…</span></div>`
          : `<div class="player-host" id="player-host">${isWebVideoPlayer() ? `<video id="pl-video" playsinline preload="auto"></video>` : ""}</div>
             ${rd.buffering ? `<div class="player-buffering" id="pl-buffering"><span class="spinner lg"></span><span>Loading video…</span></div>` : ""}
             ${skipHtml}
             <div class="player-chrome">
               <button class="btn small" id="pl-playpause" data-paused="${!!ps.paused}" title="Play / pause (Space)">${icon(ps.paused ? "play" : "pause")} ${ps.paused ? "Play" : "Pause"}</button>
               <button class="btn small" id="pl-back10" title="Back 10 seconds">−10s</button>
               <button class="btn small" id="pl-fwd10" title="Forward 10 seconds">+10s</button>
               <input type="range" id="pl-seek" min="0" max="${Math.max(1, Math.round(dur))}" value="${Math.round(pos)}" style="flex:1" aria-label="Seek">
               <label class="chk">Volume <input type="range" id="pl-vol" min="0" max="130" value="${ps.volume ?? 100}" style="width:110px" aria-label="Volume"></label>
               <button class="btn small pl-mute-btn" id="pl-mute" title="Mute" aria-label="Mute">${icon(Number(ps.volume ?? 100) <= 0 ? "volumeOff" : "volumeUp")}</button>
               <span class="reader-page-ind player-time">${fmtSecs(pos)}${dur > 0 ? ` / ${fmtSecs(dur)}` : ""}</span>
               <button class="btn small player-settings-btn" id="pl-settings" data-player-settings title="Player settings: quality, subtitles, audio, speed" aria-label="Player settings">${icon("settings")}</button>
               <button class="btn small" id="pl-fullscreen" title="Toggle fullscreen (F)">${icon(rd.fullscreen ? "fullscreenExit" : "fullscreen")} ${rd.fullscreen ? "Exit fullscreen" : "Fullscreen"}</button>
             </div>
             ${installing ? `<div class="reader-loading"><span class="spinner lg"></span><span>${esc(S.player.message || "Installing player…")}</span></div>` : ""}`}</div>
    ${uoscActive() ? "" : fsBarHtml(rd, ps, ch, pos, dur, pct)}`;
  $("#rd-back", root).onclick = closeReader;
  $("#rd-prevch", root)?.addEventListener("click", () => gotoChapter(rd.idx + 1, false));
  $("#rd-nextch", root)?.addEventListener("click", () => gotoChapter(rd.idx - 1, false));
  $("#rd-retry", root)?.addEventListener("click", () => loadReaderChapter(rd.idx));
  $("#rd-player-install", root)?.addEventListener("click", async () => {
    try { await invoke("player_install"); toast("Installing the anime player…"); } catch (e) { toast(String(e), { err: true }); }
  });
  $("#rd-bookmark", root).onclick = () => toggleReaderBookmark();
  $("#rd-more", root)?.addEventListener("click", (e) => openMenu(e.currentTarget, readerChapterMenuItems(rd, rd.chapters[rd.idx])));
  const curPos = () => {
    const s = $("#pl-seek", root);
    const fromSlider = s && document.activeElement === s ? Number(s.value) : NaN;
    if (Number.isFinite(fromSlider)) return fromSlider;
    return Number(rd.playerState?.timePos ?? 0) || 0;
  };
  $("#pl-playpause", root)?.addEventListener("click", async () => { await plTogglePause().catch((e) => toast(String(e), { err: true })); });
  $("#pl-back10", root)?.addEventListener("click", async () => { await plSeek(Math.max(0, curPos() - 10)).catch(() => {}); });
  $("#pl-fwd10", root)?.addEventListener("click", async () => { await plSeek(curPos() + 10).catch(() => {}); });
  const seekEl = $("#pl-seek", root);
  bindSeekThumb(seekEl);
  seekEl?.addEventListener("input", (e) => {
    rd._plSeekHold = +e.target.value;
    const label = fmtSecs(+e.target.value) + (dur > 0 ? ` / ${fmtSecs(dur)}` : "");
    $$(".player-time").forEach((el) => { el.textContent = label; });
  });
  seekEl?.addEventListener("change", async (e) => { rd._plSeekHold = null; await plSeek(+e.target.value).catch(() => {}); });
  $("#pl-mute", root)?.addEventListener("click", () => plToggleMute(rd));
  const volEl = $("#pl-vol", root);
  volEl?.addEventListener("input", (e) => { rd._plVolHold = +e.target.value; if (+e.target.value > 0) rd._plVolBeforeMute = +e.target.value; plSetVolume(+e.target.value).catch(() => {}); });
  volEl?.addEventListener("change", async (e) => { rd._plVolHold = null; await plSetVolume(+e.target.value).catch(() => {}); });
  $("#pl-fullscreen", root)?.addEventListener("click", () => togglePlayerFullscreen(rd));
  $("#pl-settings", root)?.addEventListener("click", (e) => openPlayerSettingsMenu(e.currentTarget, rd));
  bindFsBar(root, rd);
  if (rd.fullscreen) wakeFsBar();
  // No in-mpv UI anymore (round 13: uosc removed) — the HTML bars above
  // (windowed chrome + fullscreen bar) are the only player controls.
  // Preserve a scrub/volume mid-gesture across a shape-change re-render
  // (the in-place patch path never rebuilds the DOM, so this is belt-and-braces).
  if (rd._plSeekHold != null && seekEl && document.activeElement !== seekEl) seekEl.value = rd._plSeekHold;
  if (rd._plVolHold != null && volEl && document.activeElement !== volEl) volEl.value = rd._plVolHold;

  $("#pl-skip", root)?.addEventListener("click", async () => {
    if (activeTs) await plSeek(Number(activeTs.end || 0)).catch(() => {});
  });
  // Position the native embedded-video window over #player-host (and keep
  // it tracking on window resizes). rAF: rect is valid after layout.
  bindPlayerLayout();
  requestAnimationFrame(() => syncPlayerLayout());
  // Webvideo: (re)attach the pending player-media payload to the fresh
  // <video> element (a no-op for the mpv backend / when already applied).
  syncWebVideo(rd);
  // Initial in-place state (mute faces, buffering hints) for this DOM.
  patchPlayerChrome(rd);
}

// (tracker tokens are rendered in Settings; see TRACKER_SVCS below)
const TRACKER_SVCS = [["anilist", "AniList"], ["mal", "MyAnimeList"], ["kitsu", "Kitsu"]];


/* ---- migration ---- */
function openMigrateModal() {
  const m = S.manga; if (!m) return;
  const back = openModal("Migrate series", `
    <p>Move “<strong style="color:var(--text)">${esc(m.title)}</strong>” to another source. Library membership, category, read progress, bookmarks, reader settings and tracker links carry over. Downloaded files stay under the old source folder.</p>
    <div class="field" style="margin-top:14px"><label style="min-width:auto">To source</label>
      ${selectBtnHtml("mg-src", S.sources.map((s) => [s.id, `${s.name} (${s.lang.toUpperCase()})`]), (S.sources.find((s) => s.id !== m.source) || S.sources[0] || {}).id || "", { style: "flex:1;max-width:320px", ariaLabel: "To source" })}</div>
    <div class="field"><label style="min-width:auto">Query</label>
      <input type="text" id="mg-q" placeholder="${esc(m.title)}" style="flex:1">
      <button class="btn small primary" id="mg-go">${icon("search")} Search</button>
      <span id="mg-spin"></span></div>
    <div id="mg-hits"></div>`);
  bindSelectBtn($("#mg-src", back), () => {});
  $("#mg-go", back).onclick = async () => {
    const sid = $("#mg-src", back)?.dataset.selectValue || "";
    const q = $("#mg-q", back).value.trim();
    $("#mg-spin", back).innerHTML = `<span class="spinner"></span>`;
    try {
      const hits = (await invoke("migrate_search", { mangaId: m.id, sourceId: sid, query: q })) || [];
      $("#mg-spin", back).innerHTML = "";
      $("#mg-hits", back).innerHTML = hits.length
        ? `<div class="list">${hits.map((h) => `
          <div class="row">
            ${h.cover ? `<img class="thumb" loading="lazy" src="${esc(imgUrl(h.cover))}" alt="">` : thumbFallbackHtml()}
            <div class="row-main"><strong>${esc(h.title)}</strong><div class="row-sub">${esc(h.status)} ${esc((h.genres || []).join(", "))}</div></div>
            <button class="btn small primary" data-mg-go="${esc(h.key)}">Migrate here</button>
          </div>`).join("")}</div>`
        : `<p class="faint" style="padding:10px">No hits on that source.</p>`;
      $("#mg-hits", back).querySelectorAll("[data-mg-go]").forEach((b) => b.onclick = async () => {
        try {
          const newId = await invoke("migrate_series", { mangaId: m.id, sourceId: sid, entryKey: b.dataset.mgGo });
          toast("Migrated — read progress carried over");
          closeModal();
          openManga(newId);
          refreshLibraryData();
        } catch (e) { toast(String(e), { err: true }); }
      });
    } catch (e) {
      $("#mg-spin", back).innerHTML = "";
      $("#mg-hits", back).innerHTML = `<p style="color:var(--bad);padding:10px">${esc(e)}</p>`;
    }
  };
}

/* ---- meta search prompt ---- */
function openMetaSearch(term, sourceId) {
  const back = openModal("Search", `
    <p>Search for “<strong style="color:var(--text)">${esc(term)}</strong>”</p>
    <div style="display:flex;flex-direction:column;gap:8px;margin-top:14px">
      <button class="btn" id="ms-lib">${icon("search")} Search in library</button>
      <button class="btn" id="ms-src">${icon("public")} Search on this source (${esc(sourceId === "mangadex" ? "MangaDex" : sourceId)})</button>
      <button class="btn" id="ms-global">${icon("public")} Global search (all sources)</button>
    </div>`);
  $("#ms-lib", back).onclick = () => {
    closeModal();
    S.libQuery = term; S.onlyUnread = false; S.libCat = 0; S.libSearchField = "title";
    S.tab = "library"; S.manga = null; S.reader = null;
    showView("library"); renderLibrary();
    toast(`Searching library for “${term}”`);
  };
  $("#ms-src", back).onclick = async () => {
    closeModal();
    await loadSources(true);
    const info = S.sources.find((s) => s.id === sourceId);
    if (!info) { toast(`Source "${sourceId}" is no longer installed. Library search still works.`, { err: true }); return; }
    S.tab = "browse"; S.manga = null; S.reader = null;
    S.curSource = info; S.browseMode = "search"; S.browseQuery = term;
    S.browsePage = 1; S.browseResults = [];
    showView("browse"); renderBrowse(); fetchListing(true);
  };
  $("#ms-global", back).onclick = () => { closeModal(); openGlobalSearch(term); };
}


/* ---- hidden ---- */
async function renderHidden() {
  const root = $("#view-hidden");
  // Hidden is a power-user feature: with power user features off the
  // section doesn't appear at all (no PIN forms, nothing to unlock).
  if (S.settings && !powerUserFeaturesEnabled()) {
    root.innerHTML = `
      <div class="empty">
        <div class="lock-icon">${navIcon("hidden", false, "ic ic-hero")}</div>
        <h3>Hidden is a power-user feature</h3>
        <p>Turn on <strong>Power user features</strong> in Settings, Advanced to use the Hidden section.</p>
        <button class="btn primary" id="hd-goto-settings" style="margin-top:14px">Open Settings</button>
      </div>`;
    $("#hd-goto-settings", root).onclick = () => gotoTab("settings");
    return;
  }
  // The Hidden gate. Once unlocked, Hidden is a MODE (enterHiddenMode):
  // the regular Library / Recents / Browse / Downloads views then render
  // the Hidden partition — its own library, shelves, sources, installed
  // extensions and downloads folder. This view only shows the lock screen.
  if (S.hiddenHasPin == null) {
    const st = await invoke("hidden_status").catch(() => ({ hasPin: false, unlocked: false }));
    S.hiddenHasPin = !!st.hasPin;
    S.hiddenUnlocked = !!st.unlocked;
  }
  if (!S.hiddenHasPin) {
    root.innerHTML = `
      <div class="view-head"><h1>Hidden</h1></div>
      <div class="banner"><div class="banner-ic">${icon("visibilityOff")}</div><div class="grow">
        <strong>Hidden is a locked second app.</strong>
        <div class="subtitle">It has its own Library, Recents, Browse (its own sources and extensions) and Downloads — downloads live in the sibling "hidden" folder, not your regular downloads folder. Hide a series (or move a whole source) from the main app and it moves here for real, downloads included. Set a PIN to lock this section; you'll enter it every time you open Hidden, and closing the app locks it again. There is no PIN recovery.</div>
      </div></div>
      <div class="set-section" style="max-width:520px">
        <div class="field"><label>PIN</label><input type="password" id="hd-pin1" placeholder="Choose a PIN/passphrase"></div>
        <div class="field"><label>Again</label><input type="password" id="hd-pin2" placeholder="Repeat it"></div>
        <div id="hd-err" style="color:var(--bad);min-height:18px;margin:6px 0"></div>
        <button class="btn primary" id="hd-set">Set PIN and enter Hidden</button>
      </div>`;
    $("#hd-set", root).onclick = async () => {
      const a = $("#hd-pin1", root).value, b = $("#hd-pin2", root).value;
      const err = (m) => { $("#hd-err", root).textContent = m; };
      if (!a.trim()) return err("PIN must not be empty.");
      if (a !== b) return err("PINs don't match.");
      await invoke("set_hidden_pin", { pin: a.trim() });
      S.hiddenUnlocked = true; S.hiddenHasPin = true;
      toast("Hidden section unlocked");
      await enterHiddenMode();
    };
    $("#hd-pin2", root).addEventListener("keydown", (e) => { if (e.key === "Enter") $("#hd-set", root).click(); });
    return;
  }
  if (!S.hiddenUnlocked) {
    root.innerHTML = `
      <div class="empty">
        <div class="lock-icon">${navIcon("hidden", false, "ic ic-hero")}</div>
        <h3>Hidden is locked</h3>
        <p>Enter your PIN to enter the Hidden section — its own library, sources and downloads.</p>
        <div style="display:flex;gap:8px;justify-content:center;margin-top:18px">
          <input type="password" id="hd-pin" placeholder="PIN" style="width:240px">
          <button class="btn primary" id="hd-unlock">Unlock</button>
        </div>
        <div id="hd-err" style="color:var(--bad);min-height:18px;margin-top:8px"></div>
        <p class="faint small" style="margin-top:10px">Closing the app locks this section again. There is no PIN recovery.</p>
      </div>`;
    const go = async () => {
      const v = $("#hd-pin", root).value;
      const ok = await invoke("verify_hidden_pin", { pin: v }).catch(() => false);
      if (ok) { S.hiddenUnlocked = true; toast("Hidden section unlocked"); await enterHiddenMode(); }
      else $("#hd-err", root).textContent = "Wrong PIN.";
    };
    $("#hd-unlock", root).onclick = go;
    $("#hd-pin", root).addEventListener("keydown", (e) => { if (e.key === "Enter") go(); });
    $("#hd-pin", root).focus();
    return;
  }
  // Already unlocked: straight into (or back to) the Hidden library.
  if (S.hiddenMode) { await gotoTab("library"); return; }
  await enterHiddenMode();
}

/* ---- settings ---- */
const SETTINGS_SECTIONS = [
  { id: "sidebar", label: "Sidebar" },
  { id: "server", label: "Extension servers" },
  { id: "cast", label: "Cast to TV" },
  { id: "browse", label: "Browse & search" },
  { id: "sync", label: "Sync" },
  { id: "downloads", label: "Downloads" },
  { id: "appearance", label: "Appearance" },
  { id: "reader", label: "Reader/Player defaults" },
  { id: "keybinds", label: "Keybinds" },
  { id: "advanced", label: "Advanced" },
  { id: "trackers", label: "Trackers" },
  { id: "about", label: "About" },
];
function settingsSectionsInDom(root) {
  return $$(".set-section[data-set-section]", root).map((el) => {
    const def = SETTINGS_SECTIONS.find((x) => x.id === el.dataset.setSection);
    const title = el.querySelector("h2")?.textContent.replace(/\s+/g, " ").trim() || def?.label || el.dataset.setSection;
    return { id: el.dataset.setSection, label: title, el };
  }).filter((x) => x.el);
}
function settingsSectionMatches(el, q) {
  if (!q) return true;
  const title = (el.querySelector("h2")?.textContent || "").toLowerCase();
  if (title.includes(q)) return true;
  // Whole-section text, including labels, hints and button captions.
  const text = (el.textContent || "").replace(/\s+/g, " ").toLowerCase();
  return text.split(q).length > 1 || text.includes(q);
}
/* Which settings section is at the top of the view right now, read from
   the LIVE DOM. The scroll handler used to consult a cache of section
   elements from the previous render: after navigating away and back,
   renderSettings replaced the DOM (spinner first, then the page), the
   detached cached elements all reported rect.top === 0, and the last
   section ("about") won the highlight while the view sat at the top —
   the "wrong section highlighted on return" bug. Reading live rects
   (and ignoring the spinner-only DOM) keeps highlight and scroll in
   agreement on every arrival. */
function currentSettingsSectionAtTop(view) {
  const secs = settingsSectionsInDom(view).filter((s) => !s.el.classList.contains("set-hidden"));
  if (!secs.length) return "";
  const top = view.getBoundingClientRect().top;
  let cur = secs[0].id;
  for (const sec of secs) {
    if (sec.el.getBoundingClientRect().top <= top + 90) cur = sec.id;
  }
  return cur;
}
function syncSettingsNavHighlight(root) {
  const view = $("#view-settings");
  if (!view) return;
  const cur = currentSettingsSectionAtTop(view);
  if (!cur) return;
  S.settingsSection = cur;
  $$(".settings-nav-item", root || view).forEach((b) => b.classList.toggle("active", b.dataset.setNav === cur));
}
function buildSettingsNav(root) {
  const nav = $("#settings-nav", root);
  if (!nav) return;
  const q = (S.settingsQuery || "").trim().toLowerCase();
  const sections = settingsSectionsInDom(root);
  const items = sections.map((sec) => {
    const match = settingsSectionMatches(sec.el, q);
    const n = q && match ? sec.el.querySelectorAll(".field").length : 0;
    return `<button class="settings-nav-item ${S.settingsSection === sec.id ? "active" : ""}" data-set-nav="${esc(sec.id)}" style="${match ? "" : "display:none"}">${iconForSection(sec.id) ? iconForSection(sec.id) : ""}${esc(sec.label)}${q && match ? `<span class="n">${n}</span>` : ""}</button>`;
  }).join("");
  const empty = q && !sections.some((sec) => settingsSectionMatches(sec.el, q))
    ? `<div class="settings-nav-empty">No settings match “${esc(S.settingsQuery)}”.</div>` : "";
  // Rebuilding the nav replaces the search input — preserve focus/caret so
  // typing a multi-word query (debounced rebuilds) doesn't drop focus.
  const prevSearch = $("#set-search", nav);
  const hadFocus = !!prevSearch && document.activeElement === prevSearch;
  const caret = hadFocus ? prevSearch.selectionStart : null;
  nav.innerHTML = `<div class="settings-nav-search"><input type="search" id="set-search" placeholder="Search settings…" value="${esc(S.settingsQuery || "")}" aria-label="Search settings"></div>${items}${empty}`;
  const search = $("#set-search", nav);
  if (search && hadFocus) {
    search.focus();
    try { search.setSelectionRange(caret, caret); } catch {}
  }
  if (search) {
    search.oninput = debounce(() => { S.settingsQuery = search.value; applySettingsQuery(root, false); }, 120);
  }
  nav.querySelectorAll("[data-set-nav]").forEach((b) => {
    b.addEventListener("click", () => scrollToSettingsSection(root, b.dataset.setNav));
  });
  if (!S._settingsScrollBound) {
    S._settingsScrollBound = true;
    const view = $("#view-settings");
    let ticking = false;
    view.addEventListener("scroll", () => {
      if (ticking) return;
      ticking = true;
      requestAnimationFrame(() => {
        ticking = false;
        if (S.tab !== "settings" || S.manga || S.reader) return;
        syncSettingsNavHighlight(view);
      });
    }, { passive: true });
  }
}
function iconForSection(id) {
  const map = {
    sidebar: "browse", server: "extension", cast: "cast", lightnovels: "menuBook", anime: "play", browse: "public", sync: "sync",
    downloads: "download", hidden: "visibilityOff", appearance: "palette",
    updates: "update", reader: "menuBook", keybinds: "keyboard", advanced: "extension", trackers: "label", about: "info",
  };
  const name = map[id];
  return name ? icon(name, id === "hidden" ? { outline: true } : {}) : "";
}
function applySettingsQuery(root, scrollFirst = true) {
  const q = (S.settingsQuery || "").trim().toLowerCase();
  const sections = settingsSectionsInDom(root);
  let firstMatch = null;
  for (const sec of sections) {
    const match = settingsSectionMatches(sec.el, q);
    sec.el.classList.toggle("set-hidden", !match);
    if (match && !firstMatch) firstMatch = sec;
  }
  buildSettingsNav(root);
  if (scrollFirst && firstMatch) scrollToSettingsSection(root, firstMatch.id);
  else if (firstMatch && !S.settingsSection) {
    S.settingsSection = firstMatch.id;
    $$(".settings-nav-item", root).forEach((b) => b.classList.toggle("active", b.dataset.setNav === firstMatch.id));
  }
}
function scrollToSettingsSection(root, id) {
  const el = $(`#set-sec-${id}`, root) || $(`[data-set-section="${id}"]`, root);
  if (!el) return;
  S.settingsSection = id;
  $$(".settings-nav-item", root).forEach((b) => b.classList.toggle("active", b.dataset.setNav === id));
  el.scrollIntoView({ behavior: "smooth", block: "start" });
  el.classList.add("set-flash");
  setTimeout(() => el.classList.remove("set-flash"), 1200);
}
async function renderSettings() {
  const root = $("#view-settings");
  root.innerHTML = `<div class="view-head"><h1>Settings</h1><div class="spacer"></div><span class="spin-row"><span class="spinner"></span> </span></div>`;
  // Settings always opens at the top — and the nav highlight must agree with
  // the view (stale S.settingsSection from last visit would point elsewhere).
  S.settingsSection = "";
  root.scrollTop = 0;
  // Paint from settings + local state immediately: the repo/store lists
  // (which query the extension server) lazy-load when the Extension
  // repositories dropdown is first opened — awaiting them here made
  // the tab crawl whenever the server was slow or down.
  const [settings, castSt] = await Promise.all([invoke("get_settings"), invoke("cast_status").catch(() => null)]);
  S.settings = settings || {};
  const s = S.settings;
  const navRows = S.navOrder.map((key, i) => {
    const t = TABS[key]; if (!t) return "";
    if (key === "hidden") return ""; // Hidden has no sidebar entry (see renderNav)
    if (key === "settings") return ""; // Settings is pinned to the sidebar bottom — not reorderable/hideable here.
    return `<div class="nav-row" data-navrow="${key}" draggable="true">
      <span class="nav-grip" title="Drag to reorder" aria-label="Drag to reorder">${icon("dragHandle")}</span>
      <div class="grow"><span class="nav-icon">${navIcon(key, S.tab === key)}</span><span>${esc(t.label)}</span></div>
      <label class="chk"><input type="checkbox" data-navshow="${key}" ${S.navHidden.has(key) ? "" : "checked"}> Show</label>
    </div>`;
  }).join("");
  const srv = S.server || {};
  const syn = S.sync || {};
  // Normalize the colour-scheme preference (legacy dark/light/system →
  // Default at that mode); the toggle in the sidebar then owns dark/light.
  {
    const norm = normalizeThemePref(s.theme || "default");
    if (s.theme !== norm.theme || (norm.defaultThemeMode && s.defaultThemeMode !== norm.defaultThemeMode)) {
      s.theme = norm.theme;
      if (norm.defaultThemeMode) { s.defaultThemeMode = norm.defaultThemeMode; S.defaultThemeMode = norm.defaultThemeMode; }
      invoke("set_setting", { key: "theme", value: norm.theme }).catch(() => {});
      if (norm.defaultThemeMode) invoke("set_setting", { key: "default_theme_mode", value: norm.defaultThemeMode }).catch(() => {});
    }
  }
  root.innerHTML = `
    <div class="view-head"><h1>Settings</h1></div>
    <div class="settings-layout">
      <nav class="settings-nav" id="settings-nav" aria-label="Settings sections"></nav>
      <div class="settings-main" id="settings-main">
    <div class="set-section" data-set-section="sidebar" id="set-sec-sidebar"><h2>${icon("browse", { cls: "ic" })} Sidebar</h2>
      <p class="hint">Choose which entries the sidebar shows and in which order. Settings always stays (so this page can always be reached again).</p>
      <div id="nav-rows">${navRows}</div>
      <button class="btn small ghost" id="nav-reset">Reset sidebar</button>
      <div class="field" style="margin-top:10px"><label>Collapsed by default</label>
        <label class="chk"><input type="checkbox" id="set-collapsed" ${S.collapsed ? "checked" : ""}> Start with the icon rail</label></div>
    </div>
    <div class="set-section" data-set-section="server" id="set-sec-server"><h2>${icon("extension")} Extension servers</h2>
      <p class="hint">Tachiyomi extensions are Android apps. This app runs them through Suwayomi-Server, which it can download and run for you in the background (hidden, reachable only from this computer). Anime extensions run on this same server (the managed TachiPi fork hosts Aniyomi APKs); light novels run on their own sidecar below.</p>
      <div class="field"><label>Mode</label>
        <div class="seg" id="set-manage">
          <button class="${s.manageServer ? "active" : ""}" data-manage="1">Built-in (managed by this app)</button>
          <button class="${!s.manageServer ? "active" : ""}" data-manage="0">My own Suwayomi server</button>
        </div></div>
      <div id="set-server-body">${serverSettingsHtml(srv, s)}</div>
      <div class="section-title" id="set-sec-lightnovels" style="margin-top:26px">${icon("menuBook")} Light novels</div>
      <div id="set-ln-body">${lnSettingsHtml(S.lnServer || {}, s)}</div>
      <div class="section-title" id="set-sec-anime" style="margin-top:26px">${icon("play")} Anime</div>
      <div class="field"><label>WebView extractors</label><label class="chk"><input type="checkbox" id="set-eng-webview" ${S.engine?.webviewOn ? "checked" : ""}> Allow sources to use a WebView</label></div>
      <div id="set-player-body">${playerSettingsHtml(S.player || {}, !!(s.powerUserFeatures && s.detailedSettings))}</div>
      <div class="section-title" style="margin-top:26px">Extension repositories
        <button class="btn small ghost" id="set-repos-toggle" aria-expanded="false">Show</button></div>
      <div id="set-repos-wrap" hidden>
        <div id="set-repos-spin" style="padding:14px"><span class="spinner"></span></div>
        <div class="field" style="margin-top:12px"><label>Comics</label></div>
        <div id="set-repos"></div>
        <div class="field" style="margin-top:12px"><label>Light novels</label></div>
        <div id="set-ln-repos"></div>
        <div class="field" style="margin-top:12px"><label>Anime</label><span class="faint small">Aniyomi APK repositories (index.min.json). Installs happen in Browse → Extensions.</span></div>
        <div id="set-anime-repos"></div>
      </div>
      <div class="field" style="margin-top:12px"><label style="min-width:auto">Index URL (comics)</label>
        <input type="text" id="store-url" placeholder="https://…/index.min.json" style="flex:1;max-width:460px">
        <button class="btn small primary" id="store-add">Add</button></div>
      <div class="field"><label style="min-width:auto">Index URL (light novels)</label>
        <input type="text" id="ln-repo-url" placeholder="https://…/plugins.min.json" style="flex:1;max-width:460px">
        <button class="btn small primary" id="ln-repo-add">Add</button></div>
      <div class="field"><label style="min-width:auto">Index URL (anime)</label>
        <input type="text" id="anime-repo-url" placeholder="https://…/index.min.json" style="flex:1;max-width:460px">
        <button class="btn small primary" id="anime-repo-add">Add</button></div>
    </div>
    <div class="set-section" data-set-section="cast" id="set-sec-cast"><h2>${icon("cast")} Cast to TV</h2>
      <p class="hint">Stream this app window live to a smart TV or phone on the same network — open the cast address in any browser there, or scan the QR code. The whole app mirrors exactly as you use it here.</p>
      <div id="set-cast-body">${castSettingsHtml(castSt)}</div>
    </div>
    <div class="set-section" data-set-section="browse" id="set-sec-browse"><h2>${icon("public")} Browse & search</h2>
      <p class="hint">Pin sources on the Browse page (pin icon) to keep them at the top of the source list. Turn this on to only show global-search results from pinned sources. “Hide series already in library” removes library series from Browse source listings and global search results.</p>
      <div class="field"><label class="chk"><input type="checkbox" id="set-only-pinned" ${S.onlyPinnedSearch ? "checked" : ""}> Only pinned sources in global search</label>
      <span class="faint small">${S.pinnedSources.size} pinned</span></div>
      <div class="field"><label class="chk"><input type="checkbox" id="set-sources-hide-lib" ${S.sourcesHideInLibrary ? "checked" : ""}> Hide series already in library in Browse</label>
      <span class="faint small">Applies to source listings and global search</span></div>
    </div>
    <div class="set-section" data-set-section="sync" id="set-sec-sync"><h2>${icon("sync")} Sync with other devices</h2>
      <p class="hint">TachiPi can run a built-in Syncthing engine in the background (downloaded once, about 15&nbsp;MB) and keep your downloads folder in sync with Android or another computer — no separate sync tool to install. It runs only while TachiPi is open, on this computer only. Sync is local-network only (TCP, no internet connections), so the other device must be on the same Wi-Fi/LAN.</p>
      <div class="field"><label class="chk"><input type="checkbox" id="set-sync-enabled" ${s.syncEnabled ? "checked" : ""}> Run the built-in sync engine</label></div>
      <div id="set-sync-body">${syncSettingsHtml(syn, s)}</div>
    </div>
    <div id="settings-tail"></div>
      </div>
    </div>`;
  $("#settings-tail", root).innerHTML = settingsTailHtml(s);
  applySettingsQuery(root, false);
  bindSettings(root);
  updateImportProgressUi();
  // Arriving on Settings always lands at the top: make the nav
  // highlight say so immediately (the scroll handler alone raced the
  // spinner-phase DOM and highlighted a stale section).
  root.scrollTop = 0;
  requestAnimationFrame(() => syncSettingsNavHighlight(root));
}


function settingsTailHtml(s) {
  return `
    <div class="set-section" data-set-section="downloads" id="set-sec-downloads"><h2>${icon("download")} Downloads</h2>
      <p class="hint">Chapters download to this folder (TachiyomiJ2K layout). Changing the folder imports whatever is already there. Covers are cached separately below.</p>
      <div class="field"><label>Folder</label>
        <input type="text" id="set-dldir" value="${esc(s.dlDir || "")}" style="flex:1;max-width:380px">
        <button class="btn small" id="set-dldir-choose">${icon("folderOpen")} Choose…</button></div>
      <div class="field"><label>Hidden folder</label>
        <input type="text" id="set-hiddendldir" value="${esc(s.hiddenDlDir || "")}" style="flex:1;max-width:380px">
        <button class="btn small" id="set-hiddendldir-choose">${icon("folderOpen")} Choose…</button></div>
      <p class="hint">Hidden-section downloads live in the Hidden folder (by default the sibling "hidden" folder next to your downloads folder) — never in the folder above. Changing the main folder re-points the Hidden folder alongside it unless you set this one explicitly.</p>
      <div class="field"><label class="chk chk-first"><input type="checkbox" id="set-cbz" ${s.dlCbz ? "checked" : ""}> Save chapters as .cbz</label></div>
      <div class="field"><label class="chk chk-first"><input type="checkbox" id="set-autodl" ${s.autoDownload ? "checked" : ""}> Auto-download new episodes/chapters (all library series, except any excluded on its series page)</label></div>
      <div class="field" style="margin-left:26px"><label class="chk chk-first"><input type="checkbox" id="set-autodl-unread" ${s.autoDlUnreadOnly ? "checked" : ""} ${s.autoDownload ? "" : "disabled"}> …unread only</label></div>
    </div>
    <div class="set-section" data-set-section="appearance" id="set-sec-appearance"><h2>${icon("palette")} Appearance</h2>
      <div class="field"><label>Theme</label>
        <button class="btn small" id="open-theme-screen">Choose theme…</button></div>
      <div class="field"><label>Auto-update library every</label>
        <div class="seg" id="set-schedule">
          ${[0, 1, 6, 12, 24].map((h) => `<button class="${(s.scheduleHours || 0) === h ? "active" : ""}" data-hours="${h}">${h === 0 ? "Off" : h + "h"}</button>`).join("")}
        </div></div>
      <p class="hint">Runs “Update library” automatically while the app is open. The first run is one interval after enabling.</p>
    </div>

    <div class="set-section" data-set-section="reader" id="set-sec-reader"><h2>${icon("menuBook")} Reader/Player defaults</h2>
      <p class="hint">Defaults for reading and playback. Changing the reader inside a series is remembered for that series only; an anime series can override the episode audio below on its series page.</p>
      <div class="section-title" style="margin-top:14px">${icon("menuBook")} Comics</div>
      <div class="field"><label>Default mode</label>
        <div class="seg" id="set-rmode">
          <button class="${s.mode !== "webtoon" ? "active" : ""}" data-rmode="paged">Paged</button>
          <button class="${s.mode === "webtoon" ? "active" : ""}" data-rmode="webtoon">Webtoon</button>
        </div></div>
      <div class="field">
        <label class="chk"><input type="checkbox" id="set-rtl" ${s.rtl ? "checked" : ""}> Right-to-left (paged)</label>
        <label class="chk"><input type="checkbox" id="set-dual" ${s.dual ? "checked" : ""}> Two pages at a time (paged)</label>
      </div>
      <div class="section-title" style="margin-top:18px">${icon("menuBook")} Light novels</div>
      <p class="hint">Novel text defaults (per-series overrides live in the reader).</p>
      <div class="field novel-fields">
        <span class="novel-field"><label>Font size</label><input type="number" id="set-novel-font" min="14" max="28" value="${esc(s.novelFontSize || 0)}" style="max-width:90px"><span class="faint small">0 = default (19)</span></span>
        <span class="novel-field"><label>Line height</label><input type="number" id="set-novel-lh" min="1" max="2.5" step="0.05" value="${esc(s.novelLineHeight || 0)}" style="max-width:90px"><span class="faint small">0 = default (1.75)</span></span>
        <span class="novel-field"><label>Text width</label><input type="number" id="set-novel-width" min="480" max="1000" step="20" value="${esc(s.novelWidth || 0)}" style="max-width:110px"><span class="faint small">px; 0 = default (720)</span></span>
      </div>
      <div class="section-title" style="margin-top:18px">${icon("play")} Anime</div>
      <div class="field"><label>Episode audio</label>
        <span class="seg" id="set-audiopref">${[["sub", "Sub"], ["dub", "Dub"], ["auto", "Auto"]].map(([v, l2]) => `<button class="btn small${(s.animeAudioPref || S.engine?.audioPref || "sub") === v ? " active" : ""}" data-playerpref="${v}">${l2}</button>`).join("")}</span>
        <span class="faint small" style="margin-left:8px">Which variant plays/downloads by default when a source offers both (e.g. AniWave Sub/Dub). Sub downloads include subtitle files.</span></div>
      <div class="field"><label>Default quality</label>
        <span class="seg" id="set-qualitypref">${[["2160", "4K"], ["1080", "1080p"], ["720", "720p"], ["480", "480p"], ["360", "360p"], ["auto", "Auto"]].map(([v, l2]) => `<button class="btn small${(s.animeQualityPref || S.engine?.qualityPref || "1080") === v ? " active" : ""}" data-qualitypref="${v}">${l2}</button>`).join("")}</span>
        <span class="faint small" style="margin-left:8px">Global default for streaming and downloads. Picks the closest quality at or below the chosen one when it's unavailable; Auto uses the source's own default. A series page can override this.</span></div>
    </div>
    <div class="set-section" data-set-section="keybinds" id="set-sec-keybinds"><h2>${icon("keyboard")} Keybinds</h2>
      <p class="hint">Click a binding, then press the new key (with Ctrl/Alt/⌘ as needed). Conflicting and reserved keys (e.g. Ctrl+W) are rejected. Escape cancels capture; Clear unbinds (reader chapter keys fall back to automatic advance).</p>
      <div id="keybind-rows">${KEYBIND_ACTIONS.map((a) => `
        <div class="field keybind-row">
          <label>${esc(a.label)}<span class="faint small" style="display:block;font-weight:400">${esc(a.hint)}</span></label>
          <button class="btn small${capturingKeybind === a.id ? " primary" : ""}" data-kb-capture="${esc(a.id)}">${esc(capturingKeybind === a.id ? "Press a key… (Esc cancels)" : formatBinding(keybinds[a.id]))}</button>
          <button class="btn small ghost" data-kb-clear="${esc(a.id)}" title="Unbind">Clear</button>
        </div>`).join("")}</div>
      <button class="btn small ghost" id="set-kb-reset">Reset keybinds</button>
    </div>
    <div class="set-section" data-set-section="advanced" id="set-sec-advanced"><h2>${icon("extension")} Advanced</h2>
      <p class="hint">Maintenance actions: refreshing library metadata (also imports already-downloaded chapters and prunes the cover cache), managing shelves, and the cover cache.</p>
      <div class="field"><label class="chk chk-first"><input type="checkbox" id="set-power-user" ${s.powerUserFeatures ? "checked" : ""}> Power user features</label>
        <span class="faint small">Press / anywhere outside the reader to open the command bar and run actions by name. Off by default - search stays on its own keybind (Ctrl+F, remappable in Keybinds). The Hidden section is also available only with this on.</span></div>
      ${s.powerUserFeatures ? `<div class="field"><label class="chk chk-first"><input type="checkbox" id="set-detailed" ${s.detailedSettings ? "checked" : ""}> Detailed settings</label>
        <span class="faint small">Show detailed rows (server version, data/log paths, plugins folder, player source) in Extension servers.</span></div>` : ""}
      ${s.powerUserFeatures ? `<div class="section-title" style="margin-top:18px">${icon("visibilityOff", { outline: true })} Hidden section</div>
      <p class="hint">Hidden is a locked section with its own Library, Recents, Browse (own sources/extensions) and Downloads. Hiding a series - or moving a whole source - physically moves its download folders into the Hidden folder (Settings, Downloads) and its recents/shelf with it; nothing hidden ever shows in the main app. It locks again whenever the app closes. Settings and theme are shared with the main app. Open it from the command bar (press /, type h).</p>
      <div id="set-hidden-pin">${hiddenPinSettingsHtml(s)}</div>` : ""}
      <div class="field"><label>Metadata</label>
        <button class="btn" id="set-lib-meta">${icon("refresh")} Refresh metadata & covers</button>
        <span id="set-import-progress" class="spin-row"></span>
        <span class="faint small">Re-fetches details and covers for every library series, imports already-downloaded chapters, and prunes the cover cache to library covers.</span></div>
      <div class="field"><label>Shelves</label>
        <button class="btn" id="set-lib-cats">${icon("label")} Manage shelves…</button>
        <span class="faint small">“Default comics” is built in; deleting a shelf moves its series back there.</span></div>
      <div class="field"><label>Cover cache</label>
        <button class="btn" id="set-clear-covers">${icon("photoLibrary")} Clear cover cache</button>
        <span class="faint small" id="set-covers-size">Size: ${((s.coversSize || 0) / 1048576).toFixed(1)} MB</span></div>
      <div class="field"><label></label><span class="code">${esc(s.coversDir || "")}</span></div>
      <div class="field"><label>Backup</label>
        <button class="btn" id="set-export">${icon("download")} Export backup…</button>
        <button class="btn" id="set-restore">Restore backup…</button>
        <span class="faint small">Whole library (series, chapters with progress, categories, reader settings, tracker links, settings and the cover cache) to one .zip. Downloaded chapter files aren't included — back up that folder separately. Backup files contain tracker tokens; keep them private.</span></div>
    </div>
    <div class="set-section" data-set-section="trackers" id="set-sec-trackers"><h2>${icon("label")} Trackers</h2>
      <p class="hint">Link AniList, MyAnimeList or Kitsu with an access token (created at the service's developer settings; the app never sees your password). Linked series report reading progress to the service automatically — never lowering the remote count. Press the service's Check button to verify a token.</p>
      ${TRACKER_SVCS.map(([svc, label]) => `<div class="field"><label>${label} token</label><input type="password" id="tok-${svc}" value="${esc((s.trackers && s.trackers[svc]) || "")}" placeholder="Access token" style="flex:1;max-width:380px"><button class="btn small" data-toktest="${svc}">Check</button></div>`).join("")}
    </div>
    <div class="set-section" data-set-section="about" id="set-sec-about"><h2>${icon("info")} About</h2>
      <div class="field"><label>TachiPi</label><span>${esc(S.meta?.version || "")}</span></div>
      <div class="field"><label class="chk"><input type="checkbox" id="set-check-updates" ${s.checkUpdatesOnStart ? "checked" : ""}> Check for app updates on startup (daily, GitHub)</label></div>
      <div class="field"><label>Updates</label>
        <button class="btn small" id="set-updates-check">Check for updates</button>
        <button class="btn small ghost" id="set-updates-releases">Releases page</button></div>
      <div id="set-updates-result"></div>
    </div>`;
}
function serverSettingsHtml(srv, s) {
  // Detailed rows (version/paths/logs) only for power users who opted in
  // via Settings -> Advanced -> Detailed settings.
  const det = !!(s && s.powerUserFeatures && s.detailedSettings);
  const st = { notInstalled: "Not installed", installing: srv.message || "Installing…", stopped: "Stopped", starting: "Starting…", running: "Running", failed: srv.message || "Failed" }[srv.state] || srv.state || "—";
  const color = srv.state === "running" ? "var(--good)" : srv.state === "failed" ? "var(--bad)" : ["installing","starting"].includes(srv.state) ? "var(--warn)" : "var(--muted)";
  if (s.manageServer) {
    return `<div class="field"><label>Status</label><span style="color:${color}">${esc(st)}</span>
      ${srv.state === "installing" ? `<div class="progress" style="flex:1;max-width:300px"><div style="width:${Math.round((srv.frac || 0) * 100)}%"></div></div>` : ""}</div>
      <div class="field"><label></label>
        ${srv.state === "notInstalled" ? `<button class="btn primary small" id="set-srv-install">Download and set up</button>` : ""}
        ${srv.state === "stopped" ? `<button class="btn small" id="set-srv-start">Start</button>` : ""}
        ${srv.state === "running" ? `<button class="btn small" id="set-srv-stop">Stop</button><button class="btn small" id="set-srv-restart">Restart</button>` : ""}
        ${srv.state === "failed" ? (srv.installed ? `<button class="btn small" id="set-srv-start">Start</button>` : `<button class="btn small primary" id="set-srv-install">Download and set up</button>`) : ""}
      </div>
      ${det ? `<div class="field"><label>Server version</label><span>${esc(srv.installedVersion || srv.pinnedVersion || "-")}${srv.pinnedVersion ? ` <span class="faint">(pinned ${esc(srv.pinnedVersion)})</span>` : ""}</span></div>` : ""}
      ${srv.updateAvailable ? `<div class="banner warn"><div class="grow"><strong>A newer server build is pinned.</strong><div class="subtitle">Updating replaces only the server files; your server data is kept.</div></div><button class="btn small primary" id="set-srv-update">Update server</button></div>` : ""}
      ${det ? `<div class="field"><label>Server data</label><span class="code">${esc(srv.dataDir || "")}</span></div>` : ""}
      ${det ? `<div class="field"><label>Log file</label><span class="code">${esc(srv.logPath || "")}</span></div>` : ""}`;
  }
  return `<div class="field"><label>Server URL</label>
    <input type="text" id="set-server-url" value="${esc(s.server || "http://127.0.0.1:4567")}" style="flex:1;max-width:380px">
    <button class="btn small primary" id="set-server-save">Save & reconnect</button></div>
    <p class="hint">Status: <span style="color:${color}">${esc(st)}</span> — your own Suwayomi-Server must be running at this URL.</p>`;
}
function syncSettingsHtml(sy, s) {
  const stTxt = { notInstalled: "Not installed", installing: sy.message || "Installing…", stopped: "Stopped", starting: "Starting…", running: "Running", failed: sy.message || "Failed" }[sy.state] || sy.state || "—";
  const color = sy.state === "running" ? "var(--good)" : sy.state === "failed" ? "var(--bad)" : ["installing", "starting"].includes(sy.state) ? "var(--warn)" : "var(--muted)";
  if (!s.syncEnabled) return `<p class="hint">Turn on “Run the built-in sync engine” above to set this up. On the other device, install the Syncthing app, then scan the QR code below (or paste that device's ID).</p>`;
  const remotes = (s.syncRemotes || "").split(",").map((x) => x.trim()).filter(Boolean);
  const live = sy.devices || [];
  const rows = remotes.map((id) => {
    const d = live.find((x) => x.id.toLowerCase() === id.toLowerCase());
    const seat = d && d.onFolder ? "Sharing sync data" : d ? "" : "";
    const files = d && d.onFiles ? " + chapter files" : "";
    return `<div class="field"><label>${esc(d?.name || "Remote device")}</label><span class="code" style="flex:1;max-width:420px;overflow:hidden;text-overflow:ellipsis">${esc(id)}</span><span class="faint small">${d ? (d.connected ? "Connected" : "Not connected") : sy.state === "running" ? "Not connected" : ""}${seat || files ? ` · ${esc(seat + files)}` : ""}</span><button class="btn small danger" data-sync-del="${esc(id)}" title="Remove this device">Remove</button></div>`;
  }).join("");
  const mode = s.syncScopeMode || "library";
  const extOpts = (sy.sourcesInLibrary || []).map(([id, name]) => [id, name]);
  const selNames = sy.selectedNames || [];
  const selList = selNames.length ? `<div class="field"><label>Selected series</label><span class="faint small">${selNames.map(([, n]) => esc(n)).join(", ")}</span></div>` : "";
  return `
    <div class="field"><label>Status</label><span style="color:${color}">${esc(stTxt)}</span>
      ${sy.state === "installing" ? `<div class="progress" style="flex:1;max-width:300px"><div style="width:${Math.round((sy.frac || 0) * 100)}%"></div></div>` : ""}</div>
    <div class="field"><label></label>
      ${sy.state === "notInstalled" ? `<button class="btn primary small" id="set-sync-install">Download and set up (about 15 MB)</button>` : ""}
      ${sy.state === "stopped" ? `<button class="btn small" id="set-sync-start">Start</button>` : ""}
      ${sy.state === "running" ? `<button class="btn small" id="set-sync-stop">Stop</button><button class="btn small" id="set-sync-restart">Restart</button>` : ""}
      ${sy.state === "failed" ? (sy.installed ? `<button class="btn small" id="set-sync-start">Start</button>` : `<button class="btn small primary" id="set-sync-install">Download and set up (about 15 MB)</button>`) : ""}
    </div>
    <div class="field"><label>This device</label><input type="text" id="set-sync-name" value="${esc(s.syncDeviceName || "")}" placeholder="This computer" style="max-width:220px">
      <button class="btn small" id="set-sync-name-save">Save name</button></div>
    <div class="field"><label>Device ID</label><span class="code" style="flex:1;max-width:460px;overflow-wrap:anywhere">${esc(sy.deviceId || "")}</span>
      <button class="btn small" id="set-sync-copy">Copy</button></div>
    ${sy.qrSvg ? `<div class="field"><label>Scan to pair</label><div class="sync-qr">${sy.qrSvg}</div><span class="faint small">In the Syncthing app on the other device: ⋮ → Add remote device → scan this.</span></div>` : ""}
    <p class="hint">Syncs library membership, read progress, bookmarks and which chapters are downloaded (last change wins) — chapter files themselves stay on each device unless you turn sharing on below. On the other device accept folder “tachipi-sync”.</p>
    <div class="field"><label>Share</label>
      <div class="seg" id="set-sync-scope">
        <button class="${mode === "library" ? "active" : ""}" data-scope="library">Whole library</button>
        <button class="${mode === "extension" ? "active" : ""}" data-scope="extension">One extension</button>
        <button class="${mode === "selected" ? "active" : ""}" data-scope="selected">Specific series</button>
      </div></div>
    ${mode === "extension" ? `<div class="field"><label>Extension</label>${selectBtnHtml("set-sync-ext", extOpts.length ? extOpts : [["", "(no library series yet)"]], s.syncScopeExtension || "", { style: "flex:1;max-width:380px", ariaLabel: "Extension" })}</div>` : ""}
    ${mode === "selected" ? `<div class="field"><label>Pick series</label><input type="search" id="set-sync-sel-q" placeholder="Filter library…" style="flex:1;max-width:300px"><button class="btn small" id="set-sync-sel-add-toggle">Add series…</button></div><div id="set-sync-sel-list"></div>${selList}` : ""}
    <div class="field"><label class="chk"><input type="checkbox" id="set-sync-files" ${s.syncShareFiles ? "checked" : ""}> Also sync downloaded chapter files (large!)</label></div>
    <div class="field"><label>Downloads folder</label><span class="code">${esc(sy.folderPath || s.dlDir || "")}</span><span class="faint small">${esc(sy.folderState || "")}</span></div>
    <div class="field"><label>Add device</label>
      <input type="text" id="set-sync-addid" placeholder="XXXXXXX-XXXXXXX-… (or scan the QR above)" style="flex:1;max-width:380px">
      <button class="btn small primary" id="set-sync-add">Pair device</button></div>
    ${rows}
    <div class="field"><label>Log file</label><span class="code">${esc(sy.logPath || "")}</span></div>`;
}
let _lastCastStatus = null;
let _castDevices = [];
function castSettingsHtml(st) {
  if (st) _lastCastStatus = st;
  const fps = st?.fps === 30 ? 30 : 60;
  const fpsField = `<div class="field"><label>Frame rate</label><span class="seg" id="set-cast-fps"><button class="${fps === 30 ? "active" : ""}" data-cast-fps="30">30 fps</button><button class="${fps === 60 ? "active" : ""}" data-cast-fps="60">60 fps</button></span><span class="faint small">60 is smoother; 30 uses less CPU/bandwidth.</span></div>`;
  if (!st || !st.running) {
    return `${fpsField}<div class="field"><label></label><button class="btn" id="set-cast-start">${icon("cast")} Start casting</button>
      <span class="faint small">Anyone on your network with the cast address can view while casting is on — stop it when you're done.</span></div>
      ${st && st.error ? `<p class="hint" style="color:var(--bad)">${esc(st.error)}</p>` : ""}`;
  }
  return `<div class="field"><label>Cast address</label><span class="code" style="flex:1;max-width:380px;overflow:hidden;text-overflow:ellipsis">${esc(st.url || "")}</span>
    <button class="btn small danger" id="set-cast-stop">Stop casting</button></div>
    ${fpsField}
    ${st.mdnsUrl ? `<div class="field"><label>Or on the TV directly</label><span class="code">${esc(st.mdnsUrl)}</span><span class="faint small">Type this in the TV's browser — no QR scan or token needed.</span></div>` : ""}
    ${st.qrSvg ? `<div class="field"><label>Scan with your phone / TV</label><div class="sync-qr">${st.qrSvg}</div></div>` : ""}
    ${st.audioError ? `<p class="hint" style="color:var(--bad)">${esc(st.audioError)} — sound stays on this computer.</p>` : st.audio ? `<p class="hint">Sound plays on the casting device; this computer is muted while someone is listening.</p>` : ""}
    <div class="field" style="margin-top:14px"><label>Devices on your network</label><button class="btn small" id="set-cast-discover">${icon("cast")} Find TVs</button></div>
    <div id="set-cast-devices"><p class="faint" style="padding:8px">Press “Find TVs” to list DLNA TVs on this network, then cast to one directly — nothing to open or type on the TV. (Sound plays on the TV too.)</p></div>
    ${st.error ? `<p class="hint" style="color:var(--bad)">${esc(st.error)}</p>` : ""}`;
}
function castBodyRefresh(root, st) {
  const host = $("#set-cast-body", root);
  if (host) { host.innerHTML = castSettingsHtml(st); bindCastButtons(root); }
}
function bindCastButtons(root) {
  $("#set-cast-start", root)?.addEventListener("click", async () => {
    try { const st = await invoke("cast_start"); castBodyRefresh(root, st); toast("Casting started"); }
    catch (e) { toast(String(e), { err: true }); castBodyRefresh(root, await invoke("cast_status").catch(() => null)); }
  });
  $("#set-cast-stop", root)?.addEventListener("click", async () => {
    castBodyRefresh(root, await invoke("cast_stop").catch(() => null));
  });
  $("#set-cast-fps", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-cast-fps]"); if (!b) return;
    const st = await invoke("cast_set_fps", { fps: +b.dataset.castFps }).catch(() => null);
    if (st) castBodyRefresh(root, st);
  });
  $("#set-cast-discover", root)?.addEventListener("click", async () => {
    const host = $("#set-cast-devices", root);
    if (host) host.innerHTML = `<span class="spin-row"><span class="spinner"></span> Searching…</span>`;
    try { _castDevices = (await invoke("cast_discover")) || []; }
    catch (e) { _castDevices = []; toast(String(e), { err: true }); }
    renderCastDevices(root);
  });
}
function renderCastDevices(root) {
  const host = $("#set-cast-devices", root);
  if (!host) return;
  if (!_castDevices.length) {
    host.innerHTML = `<p class="faint" style="padding:8px">No DLNA TVs found. Make sure the TV is on and on the same network — or open the cast address above in its browser instead.</p>`;
    return;
  }
  host.innerHTML = `<div class="list">${_castDevices.map((d, i) => `<div class="row"><div class="row-main"><strong>${esc(d.name)}</strong></div><button class="btn small primary" data-cast-dev="${i}">${icon("cast")} Cast</button></div>`).join("")}</div>`;
  host.querySelectorAll("[data-cast-dev]").forEach((b) => b.onclick = async () => {
    const dev = _castDevices[+b.dataset.castDev];
    const st = _lastCastStatus;
    if (!dev || !st?.url) return;
    b.disabled = true;
    try { await invoke("cast_to_device", { controlUrl: dev.controlUrl }); toast(`Casting to ${dev.name}`); }
    catch (e) { toast(String(e), { err: true }); }
    b.disabled = false;
  });
}
function lnSettingsHtml(ln, s) {
  const det = !!(s && s.powerUserFeatures && s.detailedSettings);
  const st = { notInstalled: "Not installed", installing: ln.message || "Installing…", stopped: "Stopped", starting: "Starting…", running: "Running", failed: ln.message || "Failed" }[ln.state] || ln.state || "—";
  const color = ln.state === "running" ? "var(--good)" : ln.state === "failed" ? "var(--bad)" : ["installing", "starting"].includes(ln.state) ? "var(--warn)" : "var(--muted)";
  return `<div class="field"><label>Status</label><span style="color:${color}">${esc(st)}</span>
      ${ln.state === "installing" ? `<div class="progress" style="flex:1;max-width:300px"><div style="width:${Math.round((ln.frac || 0) * 100)}%\"></div></div>` : ""}</div>
    <div class="field"><label></label>
      ${ln.state === "notInstalled" ? `<button class="btn primary small" id="set-ln-install">${icon("download")} Download and set up (about 30 MB)</button>` : ""}
      ${ln.state === "stopped" ? `<button class="btn small" id="set-ln-start">Start</button>` : ""}
      ${ln.state === "running" ? `<button class="btn small" id="set-ln-stop">Stop</button><button class="btn small" id="set-ln-restart">Restart</button>` : ""}
      ${ln.state === "failed" ? (ln.installed ? `<button class="btn small" id="set-ln-start">Start</button>` : `<button class="btn primary small" id="set-ln-install">${icon("download")} Download and set up (about 30 MB)</button>`) : ""}
    </div>
    ${det ? `<div class="field"><label>Plugins folder</label><span class="code">${esc(ln.pluginsDir || "")}</span></div>` : ""}
    ${det ? `<div class="field"><label>Log file</label><span class="code">${esc(ln.logPath || "")}</span></div>` : ""}`;
}

function playerSettingsHtml(pl, det) {
  const st = { notInstalled: "Not installed", installing: pl.message || "Installing…", ready: "Installed", failed: pl.message || "Failed" }[pl.state] || pl.state || "—";
  const color = pl.state === "ready" ? "var(--good)" : pl.state === "failed" ? "var(--bad)" : pl.state === "installing" ? "var(--warn)" : "var(--muted)";
  const backend = pl.backend || "mpv";
  const webvideo = backend !== "mpv";
  const source = pl.source || (backend === "avplayer" ? "AVPlayer (built into macOS) · ffmpeg downloaded in-app" : backend === "gstreamer" ? "GStreamer (system media engine) · ffmpeg downloaded in-app" : "pinned mpv + ffmpeg, downloaded in-app");
  const hint = pl.installHint || "";
  const ua = (typeof navigator !== "undefined" && navigator.userAgent) || "";
  const isLinux = ua.includes("Linux");
  const isMac = ua.includes("Mac");
  // canInstall comes from the backend (has_pinned_player): Windows
  // downloads the pinned mpv + ffmpeg bundle; macOS/Linux players are
  // built into the OS/webview (AVPlayer/GStreamer), so their Install
  // button fetches ffmpeg only. Either way every supported platform
  // gets the same Install button.
  // (Fallback when the payload lacks the flag: show the button — the
  // backend is the authority and always sends it.)
  const canInstall = pl.canInstall !== undefined ? !!pl.canInstall : true;
  let btnHtml = "";
  if (!(webvideo ? pl.ffmpegInstalled : pl.installed) && pl.state !== "installing") {
    if (canInstall) {
      // Download sizes differ by payload (mpv zip + BtbN ffmpeg zip on
      // Windows; ffmpeg only on macOS/Linux — their players are built in).
      const size = backend === "avplayer" ? "30" : backend === "gstreamer" ? "85" : isMac ? "75" : isLinux ? "95" : "240";
      btnHtml = `<button class="btn primary small" id="set-player-install">${icon("download")} Install player (about ${size} MB)</button>`
        + (hint ? ` <span class="faint small">${esc(hint)}</span>` : "");
    } else {
      btnHtml = `<span class="faint small">${esc(hint || (webvideo ? "ffmpeg not found - install with your package manager" : "mpv/ffmpeg not found - install with your package manager"))}</span>`;
    }
  }
  return `<div class="field"><label>Player</label><span style="color:${color}">${esc(st)}</span>
      ${pl.state === "installing" ? `<div class="progress" style="flex:1;max-width:300px"><div style="width:${Math.round((pl.frac || 0) * 100)}%\"></div></div>` : ""}</div>
    ${det ? `<div class="field"><label>Source</label><span class="faint small code">${esc(source)}</span></div>` : ""}
    <div class="field"><label></label>
      ${btnHtml}
      ${pl.state === "installing" ? `<span class="faint small">${webvideo ? "Downloading ffmpeg…" : "Downloading mpv + ffmpeg…"}</span>` : ""}
    </div>
    ${det ? `<div class="field"><label>Log file</label><span class="code">${esc(pl.logPath || "")}</span></div>` : ""}`;
}
function lnReposHtml() {
  const rows = dedupeRepos(S.lnRepos).map((r) => `
    <div class="row"><div class="row-main"><div class="row-sub code">${esc(r.url)}</div></div>
    <label class="chk"><input type="checkbox" data-ln-repo-enabled="${esc(r.url)}" ${r.enabled ? "checked" : ""}> Enabled</label>
    <button class="btn small danger" data-ln-repo-del="${esc(r.url)}">Remove</button></div>`).join("");
  return `<div class="list">${rows || `<p class="faint" style="padding:10px">No plugin repositories yet — add one below.</p>`}</div>`;
}
async function loadLnRepos() {
  try { S.lnRepos = (await invoke("ln_list_repositories")) || []; } catch { S.lnRepos = []; }
  return S.lnRepos;
}
async function loadLnPlugins() {
  if (S._lnPromise) return S._lnPromise;
  S.lnPluginsLoading = true;
  S._lnPromise = (async () => {
    try { S.lnPlugins = (await invoke("ln_list_available_plugins", { hiddenScope: !!S.hiddenMode })) || []; }
    catch (e) { toast(`Light-novel plugin list failed: ${e}`, { err: true }); S.lnPlugins = []; }
    S.lnPluginsLoading = false;
  })();
  try { await S._lnPromise; } finally { S._lnPromise = null; }
}
function lnPluginRowHtml(e) {
  return `
      <div class="row">
        ${e.iconUrl ? `<img class="thumb" loading="lazy" src="${esc(imgUrl(e.iconUrl))}" alt="">` : thumbFallbackHtml()}
        <span class="tag lang">${esc((e.lang || "en").toUpperCase())}</span>
        <div class="row-main"><strong>${esc(e.name)}</strong> <span class="faint">v${esc(e.version)}</span>
          ${(e.repoName || e.repoUrl) ? ` <span class="tag lang" title="${esc(e.repoUrl || "")}">${esc(e.repoName || e.repoUrl)}</span>` : ""}
          ${e.hasUpdate ? ` <span class="tag warn">update available</span>` : ""}</div>
        ${S.lnBusy.has(extBusyKey(e.id, e.repoUrl)) ? `<span class="spinner"></span>`
          : e.installed
            ? `${e.hasUpdate ? `<button class="btn small" data-ln="update" data-pid="${esc(e.id)}" data-repo="${esc(e.repoUrl || "")}">Update</button>` : ""}
              <button class="btn small danger" data-ln="uninstall" data-pid="${esc(e.id)}" data-repo="${esc(e.repoUrl || "")}">Uninstall</button>`
            : `<button class="btn small primary" data-ln="install" data-pid="${esc(e.id)}" data-repo="${esc(e.repoUrl || "")}">Install</button>`}
      </div>`;
}
async function loadAnimeRepos() {
  try { S.animeRepos = (await invoke("anime_list_repositories")) || []; } catch { S.animeRepos = []; }
  return S.animeRepos;
}
async function loadAnimeExts() {
  if (S._animeExtsPromise) return S._animeExtsPromise;
  S.animeExtsLoading = true;
  S._animeExtsPromise = (async () => {
    try { S.animeExts = (await invoke("anime_list_available_extensions", { hiddenScope: !!S.hiddenMode })) || []; }
    catch (e) { S.animeExtsLoading = false; S._animeExtsPromise = null; return false; } // keep previous list; caller decides how to report
    S.animeExtsLoading = false;
    S._animeExtsPromise = null;
    return true;
  })();
  return S._animeExtsPromise;
}
function animeExtRowHtml(e) {
  return `
      <div class="row">
        <span class="tag lang">${esc((e.lang || "all").toUpperCase())}</span>
        <div class="row-main"><strong>${esc(e.name)}</strong> <span class="faint">v${esc(e.version)}</span>
          ${(e.repoName || e.repoUrl) ? ` <span class="tag lang" title="${esc(e.repoUrl || "")}">${esc(e.repoName || e.repoUrl)}</span>` : ""}
          ${e.nsfw ? ` <span class="tag nsfw">18+</span>` : ""}${e.hasUpdate ? ` <span class="tag warn">update available</span>` : ""}
          <div class="row-sub">${esc((e.sources || []).map((s) => (typeof s === "string" ? s : (s && s.name) || "")).filter(Boolean).join(" · "))}</div></div>
        ${S.animeBusy.has(extBusyKey(e.pkg, e.repoUrl)) ? `<span class="spinner"></span>`
          : e.installed
            ? `${e.hasUpdate ? `<button class="btn small" data-anime="update" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}">Update</button>` : ""}
              <button class="btn small danger" data-anime="uninstall" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}">Uninstall</button>`
            : `<button class="btn small primary" data-anime="install" data-pkg="${esc(e.pkg)}" data-repo="${esc(e.repoUrl || "")}">Install</button>`}
      </div>`;
}
function animeReposHtml() {
  // User-added repositories only (nothing is seeded by default): only
  // ticked (enabled) repositories serve extensions in Browse → Extensions.
  // A URL matching a known catalog entry gets its name/note shown;
  // every row here was added by the user and can be removed freely.
  const rows = dedupeRepos(S.animeRepos).map((r) => `
    <div class="row"><div class="row-main"><strong>${esc(r.name || "Custom repository")}</strong>
      ${r.builtin ? ` <span class="tag lang">${r.url === "https://raw.githubusercontent.com/aniyomiorg/aniyomi-extensions/repo/index.min.json" ? "OFFICIAL" : "BUILT-IN"}</span>` : ""}
      ${r.note ? `<div class="row-sub">${esc(r.note)}</div>` : ""}
      <div class="row-sub code">${esc(r.url)}</div></div>
    <label class="chk"><input type="checkbox" data-anime-repo-enabled="${esc(r.url)}" ${r.enabled ? "checked" : ""}> Enabled</label>
    ${r.builtin ? "" : `<button class="btn small danger" data-anime-repo-del="${esc(r.url)}">Remove</button>`}</div>`).join("");
  return `<div class="list">${rows || `<p class="faint" style="padding:10px">No anime repositories yet — add one below.</p>`}</div>`;
}
function bindAnimeRepoButtons(root) {
  // Repo add/remove/toggle refreshes ONLY the repos host in Settings
  // (never the whole Settings page — that reset scroll/focus/inputs).
  const refresh = async () => {
    await loadAnimeRepos(); await loadAnimeExts();
    if (S.tab === "browse") renderBrowse();
    else {
      const host = $("#set-anime-repos", root);
      if (host) { host.innerHTML = animeReposHtml(); bindAnimeRepoButtons(root); }
    }
  };
  root.querySelectorAll("[data-anime-repo-del]").forEach((b) => bindOnce(b, "click", async () => {
    try { await invoke("anime_remove_repository", { url: b.dataset.animeRepoDel }); toast("Repository removed"); } catch (e) { toast(String(e), { err: true }); }
    await refresh();
  }, "anime-repo-del"));
  root.querySelectorAll("[data-anime-repo-enabled]").forEach((c) => bindOnce(c, "change", async () => {
    try { await invoke("anime_set_repository_enabled", { url: c.dataset.animeRepoEnabled, enabled: c.checked }); }
    catch (e) { toast(String(e), { err: true }); c.checked = !c.checked; return; }
    await refresh();
  }, "anime-repo-enabled"));
  bindOnce($("#anime-repo-add", root), "click", async () => {
    const url = $("#anime-repo-url", root)?.value.trim();
    if (!url) return;
    try { await invoke("anime_add_repository", { url }); toast("Repository added"); } catch (e) { toast(String(e), { err: true }); }
    await refresh();
  }, "anime-repo-add");
}
function bindAnimeButtons(root) {
  bindAnimeRepoButtons(root);
  root.querySelectorAll("[data-anime]").forEach((b) => bindOnce(b, "click", async () => {
    const action = b.dataset.anime, pkg = b.dataset.pkg;
    const busyKey = extBusyKey(pkg, b.dataset.repo);
    S.animeBusy.add(busyKey); renderBrowse();
    const verbs = { install: "installed", update: "updated", uninstall: "uninstalled" };
    try {
      await invoke(`anime_${action}_extension`, { pkg, repoUrl: b.dataset.repo || null, hiddenScope: !!S.hiddenMode });
      // Verify against reality: reload the list (one retry on transient
      // failure) and only claim success when the package's installed flag
      // actually matches. A backend that resolved but left no row (schema
      // drift, etc.) shows up here instead of a false "installed".
      let loaded = await loadAnimeExts();
      if (!loaded) loaded = await loadAnimeExts();
      if (loaded) {
        const now = (S.animeExts || []).find((x) => x.pkg === pkg && (!b.dataset.repo || x.repoUrl === b.dataset.repo));
        const wantInstalled = action !== "uninstall";
        if (wantInstalled && !now?.installed) throw new Error("the extension did not register as installed — check the logs / try again");
        if (!wantInstalled && now?.installed) throw new Error("the extension is still installed");
      }
      toast(`Extension ${verbs[action] || action + "ed"}`);
    }
    catch (e) { toast(plainExtensionError(e), { err: true }); }
    S.animeBusy.delete(busyKey);
    await loadAnimeExts(); await loadSources(true); renderBrowse();
  }, "anime-ext"));
}
function bindLnRepoButtons(root) {
  // Repo add/remove refreshes ONLY the repos host in Settings (never the
  // whole Settings page — that reset scroll/focus/inputs). The enabled
  // toggle needs no refresh in Settings (the checkbox already shows the
  // new state); in Browse it re-renders like before.
  const refresh = async () => {
    await loadLnRepos(); await loadLnPlugins();
    if (S.tab === "browse") renderBrowse();
    else {
      const host = $("#set-ln-repos", root);
      if (host) { host.innerHTML = lnReposHtml(); bindLnRepoButtons(root); }
    }
  };
  root.querySelectorAll("[data-ln-repo-del]").forEach((b) => bindOnce(b, "click", async () => {
    try { await invoke("ln_remove_repository", { url: b.dataset.lnRepoDel }); toast("Repository removed"); } catch (e) { toast(String(e), { err: true }); }
    await refresh();
  }, "ln-repo-del"));
  root.querySelectorAll("[data-ln-repo-enabled]").forEach((c) => bindOnce(c, "change", async () => {
    await invoke("ln_set_repository_enabled", { url: c.dataset.lnRepoEnabled, enabled: c.checked }).catch(() => {});
    await loadLnPlugins();
    if (S.tab === "browse") renderBrowse();
  }, "ln-repo-enabled"));
  bindOnce($("#ln-repo-add", root), "click", async () => {
    const url = $("#ln-repo-url", root)?.value.trim();
    if (!url) return;
    try { await invoke("ln_add_repository", { url }); toast("Repository added"); } catch (e) { toast(String(e), { err: true }); }
    await refresh();
  }, "ln-repo-add");
}
function bindLnButtons(root) {
  // bindOnce everywhere: watcher ticks re-run this binder while only ONE
  // settings body was replaced — controls on persistent nodes (novel
  // font/leading/width, repo hosts) stacked a duplicate handler per tick.
  const on = (sel, ev, key, fn) => bindOnce($(sel, root), ev, fn, key);
  on("#set-ln-install", "click", "ln-install", async () => { await invoke("ln_server_install"); toast("Setting up the light-novel server…"); });
  on("#set-ln-start", "click", "ln-start", async () => { await invoke("ln_server_start"); });
  on("#set-ln-stop", "click", "ln-stop", async () => { await invoke("ln_server_stop"); });
  on("#set-ln-restart", "click", "ln-restart", async () => { await invoke("ln_server_restart"); });
  on("#set-player-install", "click", "player-install", async () => { await invoke("player_install"); toast("Installing the anime player…"); });
  on("#set-eng-webview", "change", "eng-webview", async (e) => {
    await invoke("set_engine_webview", { on: e.target.checked }).catch(() => {});
    if (S.engine) S.engine.webviewOn = e.target.checked;
    toast(e.target.checked ? "WebView extractors allowed" : "WebView extractors off");
  });
  on("#set-novel-font", "change", "novel-font", (e) => invoke("set_setting", { key: "novel_font_size", value: e.target.value }).catch(() => {}));
  on("#set-novel-lh", "change", "novel-lh", (e) => invoke("set_setting", { key: "novel_line_height", value: e.target.value }).catch(() => {}));
  on("#set-novel-width", "change", "novel-width", (e) => invoke("set_setting", { key: "novel_width", value: e.target.value }).catch(() => {}));
  bindLnRepoButtons(root);
  root.querySelectorAll("[data-ln]").forEach((b) => bindOnce(b, "click", async () => {
    const action = b.dataset.ln, pid = b.dataset.pid;
    const busyKey = extBusyKey(pid, b.dataset.repo);
    S.lnBusy.add(busyKey); renderBrowse();
    try { await invoke(`ln_${action}_plugin`, { pluginId: pid, repoUrl: b.dataset.repo || null, hiddenScope: !!S.hiddenMode }); toast(`Plugin ${action}ed`); }
    catch (e) { toast(`Plugin action failed: ${e}`, { err: true }); }
    S.lnBusy.delete(busyKey);
    await loadLnPlugins(); await loadSources(true); renderBrowse();
  }, "ln-plugin"));
  bindAnimeButtons(root);
}
function hiddenPinSettingsHtml(s) {
  if (s.hasHiddenPin) {
    return `<p class="hint" style="margin-bottom:10px">A PIN is set. Change it, or remove it (removing unhides nothing by itself; hidden series stay hidden but the section can then be opened without a PIN until you set a new one).</p>
      <div class="field"><label>Current</label><input type="password" id="hp-cur" style="max-width:240px"></div>
      <div class="field"><label>New</label><input type="password" id="hp-new" style="max-width:240px">
        <label style="min-width:auto">Again</label><input type="password" id="hp-new2" style="max-width:240px"></div>
      <div id="hp-msg" style="min-height:18px;margin:6px 0"></div>
      <button class="btn small" id="hp-change">Change PIN</button>
      <button class="btn small danger" id="hp-remove" title="Requires the current PIN above">Remove PIN</button>`;
  }
  return `<p class="hint">No PIN set yet.</p><button class="btn small" id="hp-open">Open Hidden section</button>`;
}


async function saveNavAndRerender() {
  const fallback = await invoke("save_nav_settings", {
    order: S.navOrder, hidden: [...S.navHidden], current: S.tab,
  }).catch(() => null);
  if (fallback && S.navHidden.has(S.tab)) S.tab = fallback;
  renderNav();
  if (S.tab === "settings") renderSettings();
}
function bindSettings(root) {
  const set = (key, value) => invoke("set_setting", { key, value }).catch(() => {});
  const navRowsHost = $("#nav-rows", root);
  if (navRowsHost) {
    // Drag & drop reorder for the sidebar rows.
    //
    // The previous attempt armed `draggable` on grip-mousedown and drove
    // HTML5 drag events; in WebView2 the drag never starts reliably that
    // way (the attribute must already be set before the gesture, and the
    // grip is a <span> inside a draggable row). This version marks every
    // row draggable up-front and implements the reorder with pointer
    // events (mousedown on the grip → drag threshold → pointermove hit-test
    // → pointerup commits), which works identically in browsers and
    // WebView2 and keeps the Show checkbox clickable (drag only starts
    // from the grip, and only after moving ~4px).
    let dragKey = null;      // nav key being dragged (pointer path)
    let dragFrom = null;     // original index
    let dragRow = null;      // dragged row element
    let dragStartY = 0;
    let dragActive = false;
    const clearMarks = () => navRowsHost.querySelectorAll("[data-navrow]").forEach((x) => x.classList.remove("dragging", "drop-before", "drop-after"));
    function markDrop(clientY) {
      const rows = navRowsHost.querySelectorAll("[data-navrow]");
      let target = null, after = false;
      for (const r of rows) {
        if (r.dataset.navrow === dragKey) continue;
        const rect = r.getBoundingClientRect();
        if (clientY < rect.bottom) { target = r; after = clientY > rect.top + rect.height / 2; break; }
        target = r; after = true;
      }
      clearMarks();
      if (dragRow) dragRow.classList.add("dragging");
      if (target && target.dataset.navrow !== dragKey) target.classList.add(after ? "drop-after" : "drop-before");
      return { targetKey: target?.dataset.navrow || null, after };
    }
    async function commitDrop(targetKey, after) {
      clearMarks();
      if (!targetKey || targetKey === dragKey || dragFrom < 0) return;
      const [moved] = S.navOrder.splice(dragFrom, 1);
      const to = S.navOrder.indexOf(targetKey);
      if (to < 0) { S.navOrder.splice(dragFrom, 0, moved); return; }
      S.navOrder.splice(after ? to + 1 : to, 0, moved);
      await saveNavAndRerender();
    }
    navRowsHost.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      const grip = e.target.closest(".nav-grip");
      if (!grip) return; // checkbox / label area stays a normal click
      const row = grip.closest("[data-navrow]");
      if (!row) return;
      dragKey = row.dataset.navrow;
      dragFrom = S.navOrder.indexOf(dragKey);
      dragRow = row;
      dragStartY = e.clientY;
      dragActive = false;
    });
    navRowsHost.addEventListener("pointermove", (e) => {
      if (!dragKey || !dragRow) return;
      if (!dragActive && Math.abs(e.clientY - dragStartY) < 4) return;
      dragActive = true;
      markDrop(e.clientY);
    }, { passive: true });
    navRowsHost.addEventListener("pointerup", async (e) => {
      if (!dragKey) return;
      const wasActive = dragActive;
      const key = dragKey, from = dragFrom;
      dragKey = null; dragActive = false; dragFrom = null; dragRow = null;
      if (!wasActive) { clearMarks(); return; }
      const { targetKey, after } = markDrop(e.clientY);
      dragKey = key; dragFrom = from;
      await commitDrop(targetKey, after);
      dragKey = null; dragFrom = null; dragRow = null;
    });
    navRowsHost.addEventListener("pointercancel", () => {
      dragKey = null; dragActive = false; dragFrom = null; dragRow = null;
      clearMarks();
    });
    // Pointer capture keeps move/up flowing to the host even off-row.
    navRowsHost.addEventListener("pointerdown", (e) => {
      if (e.target.closest(".nav-grip") && e.pointerType !== "touch") {
        try { navRowsHost.setPointerCapture(e.pointerId); } catch {}
      }
    });
    // Keep HTML5 drag available too (rows are draggable from the grip),
    // but prevent the native drag image/selection interference in WebView2.
    navRowsHost.addEventListener("dragstart", (e) => { e.preventDefault(); });
    navRowsHost.addEventListener("selectstart", (e) => { if (dragKey) e.preventDefault(); });
  }
  $("#nav-rows", root)?.addEventListener("click", async (e) => {
    const show = e.target.closest("[data-navshow]");
    if (show) {
      const key = show.dataset.navshow;
      if (show.checked) S.navHidden.delete(key); else S.navHidden.add(key);
      await saveNavAndRerender();
    }
  });
  $("#nav-reset", root)?.addEventListener("click", async () => {
    S.navOrder = ["library", "recents", "browse", "downloads", "stats", "settings"];
    S.navHidden = new Set();
    await saveNavAndRerender();
    toast("Sidebar reset");
  });
  $("#set-collapsed", root)?.addEventListener("change", (e) => setCollapsed(e.target.checked));
  $("#set-sources-hide-lib", root)?.addEventListener("change", (e) => {
    S.sourcesHideInLibrary = e.target.checked;
    invoke("set_setting", { key: "sources_hide_in_library", value: S.sourcesHideInLibrary ? "1" : "0" }).catch(() => {});
    toast(S.sourcesHideInLibrary ? "Library series hidden in Browse" : "Library series shown in Browse");
  });
  $("#set-only-pinned", root)?.addEventListener("change", (e) => {
    S.onlyPinnedSearch = e.target.checked;
    persistPinnedSources();
    if (S.browseSearchHits) S.browseSearchHits = filteredGlobalHits(S.browseSearchHits);
    toast(S.onlyPinnedSearch ? "Global search limited to pinned sources" : "Global search uses all sources");
  });
  $("#set-manage", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-manage]"); if (!b) return;
    const on = b.dataset.manage === "1";
    await set("manage_server", on ? "1" : "0");
    if (S.settings) S.settings.manageServer = on;
    if (S.server) S.server.manageServer = on;
    renderServerPill();
    $("#set-manage", root).querySelectorAll("button").forEach((x) => x.classList.toggle("active", x === b));
    $("#set-server-body", root).innerHTML = serverSettingsHtml(S.server || {}, S.settings || {});
    bindServerButtons(root);
    await loadSources(true);
  });
  bindServerButtons(root);
  bindLnButtons(root);
  // Extension repositories lazy-load on first open (spinner while the
  // server-backed lists fetch); the add-URL forms stay at the section bottom.
  $("#set-repos-toggle", root)?.addEventListener("click", async () => {
    const wrap = $("#set-repos-wrap", root), tbtn = $("#set-repos-toggle", root);
    if (!wrap || !tbtn) return;
    const opening = wrap.hidden;
    wrap.hidden = !opening;
    tbtn.setAttribute("aria-expanded", String(opening));
    tbtn.textContent = opening ? "Hide" : "Show";
    if (opening && !wrap.dataset.loaded) {
      wrap.dataset.loaded = "1";
      try {
        await Promise.all([loadStores(), loadLnRepos(), loadAnimeRepos()]);
        const r1 = $("#set-repos", root); if (r1) r1.innerHTML = reposHtml();
        const r2 = $("#set-ln-repos", root); if (r2) r2.innerHTML = lnReposHtml();
        const r3 = $("#set-anime-repos", root); if (r3) r3.innerHTML = animeReposHtml();
        bindLnRepoButtons(root);
        bindAnimeRepoButtons(root);
      } catch (e) { toast(String(e), { err: true }); }
      $("#set-repos-spin", root)?.remove();
    }
  });
  $("#set-sec-server", root)?.addEventListener("click", async (e) => {
    const del = e.target.closest("[data-store-del]");
    if (del) {
      try { await invoke("remove_store", { url: del.dataset.storeDel }); toast("Repository removed"); }
      catch (err) { toast(String(err), { err: true }); }
      await loadStores(); await loadExts(); await loadSources(true);
      $("#set-repos", root).innerHTML = reposHtml();
      return;
    }
    if (e.target.id === "store-add") {
      const url = $("#store-url", root).value.trim();
      if (!url) return;
      try { await invoke("add_store", { url }); toast("Repository added"); }
      catch (err) { toast(String(err), { err: true }); }
      await loadStores(); await loadExts(); await loadSources(true);
      $("#set-repos", root).innerHTML = reposHtml();
      const u = $("#store-url", root); if (u) u.value = "";
    }
  });
  const dlDirInput = $("#set-dldir", root);
  if (dlDirInput) {
    dlDirInput.addEventListener("change", async () => {
      await set("dl_dir", dlDirInput.value);
      S.downloads.dlDir = dlDirInput.value;
      S.importing = true; updateImportProgressUi();
      try { toast(await invoke("import_downloaded")); } catch (e) { toast(String(e), { err: true }); }
      S.importing = false; updateImportProgressUi();
    });
  }
  $("#set-dldir-choose", root)?.addEventListener("click", async () => {
    const picked = await pickFolder(dlDirInput?.value || "").catch(() => null);
    if (picked) { dlDirInput.value = picked; dlDirInput.dispatchEvent(new Event("change")); }
  });
  const hiddenDlDirInput = $("#set-hiddendldir", root);
  if (hiddenDlDirInput) {
    hiddenDlDirInput.addEventListener("change", async () => {
      await set("hidden_dl_dir", hiddenDlDirInput.value);
      toast("Hidden downloads folder updated");
    });
  }
  $("#set-hiddendldir-choose", root)?.addEventListener("click", async () => {
    const picked = await pickFolder(hiddenDlDirInput?.value || "").catch(() => null);
    if (picked) { hiddenDlDirInput.value = picked; hiddenDlDirInput.dispatchEvent(new Event("change")); }
  });
  $("#set-sync-enabled", root)?.addEventListener("change", async (e) => {
    await set("sync_enabled", e.target.checked ? "1" : "0");
    if (S.settings) S.settings.syncEnabled = e.target.checked;
    // Section-only refresh (the checkbox itself stays put — no page reload).
    const body = $("#set-sync-body", root);
    if (body) { body.innerHTML = syncSettingsHtml(S.sync || {}, S.settings || {}); bindSyncButtons(root); }
  });
  bindSyncButtons(root);
  $("#set-cbz", root)?.addEventListener("change", (e) => set("dl_cbz", e.target.checked ? "1" : "0"));
  $("#set-autodl", root)?.addEventListener("change", (e) => {
    set("auto_download", e.target.checked ? "1" : "0");
    const u = $("#set-autodl-unread", root);
    if (u) u.disabled = !e.target.checked;
  });
  $("#set-autodl-unread", root)?.addEventListener("change", (e) => set("auto_dl_unread_only", e.target.checked ? "1" : "0"));

  bindCastButtons(root);
  bindSettingsTail(root, set);
}
async function syncApplyScope(mode, extension, selected) {
  const dto = await invoke("sync_set_scope", { mode, extension, selected });
  if (dto && S.sync) S.sync = dto;
  if (S.settings) {
    S.settings.syncScopeMode = mode;
    S.settings.syncScopeExtension = extension;
    S.settings.syncScopeSelected = selected.join(",");
  }
}
function refreshSyncSection(root) {
  const body = $("#set-sync-body", root);
  if (!body) { renderSettings(); return; }
  body.innerHTML = syncSettingsHtml(S.sync || {}, S.settings || {});
  bindSyncButtons(root);
}
function bindSyncButtons(root) {
  $("#set-sync-scope", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-scope]"); if (!b) return;
    const mode = b.dataset.scope;
    const ext = $("#set-sync-ext", root)?.dataset.selectValue || S.settings?.syncScopeExtension || "";
    const sel = (S.settings?.syncScopeSelected || "").split(",").map((x) => x.trim()).filter(Boolean);
    await syncApplyScope(mode, ext, sel);
    refreshSyncSection(root);
  });
  bindSelectBtn($("#set-sync-ext", root), async (v) => {
    const sel = (S.settings?.syncScopeSelected || "").split(",").map((x) => x.trim()).filter(Boolean);
    await syncApplyScope("extension", v, sel);
    toast("Sync scope updated");
  });
  const selToggle = $("#set-sync-sel-add-toggle", root);
  const selList = $("#set-sync-sel-list", root);
  if (selToggle && selList) {
    selToggle.addEventListener("click", async () => {
      if (selList.dataset.open === "1") { selList.innerHTML = ""; selList.dataset.open = ""; return; }
      selList.dataset.open = "1";
      const lib = S.library && S.library.length ? S.library : (await invoke("get_library").catch(() => [])) || [];
      const picked = new Set(((S.settings?.syncScopeSelected || "").split(",").map((x) => x.trim()).filter(Boolean)));
      const q = ($("#set-sync-sel-q", root)?.value || "").toLowerCase();
      selList.innerHTML = lib.filter((m) => !q || m.title.toLowerCase().includes(q)).slice(0, 60).map((m) => {
        const canon = `${(m.source || "").toLowerCase()}\u0001${m.title.toLowerCase()}`.replace("\u0001", ";");
        return `<label class="chk" style="display:block"><input type="checkbox" data-sync-sel="${esc(canon)}" ${picked.has(canon) ? "checked" : ""}> ${esc(m.title)}</label>`;
      }).join("") || `<p class="hint">No series match.</p>`;
    });
    $("#set-sync-sel-q", root)?.addEventListener("input", () => { selToggle.click(); });
    selList.addEventListener("change", async (e) => {
      const cb = e.target.closest("[data-sync-sel]"); if (!cb) return;
      const canon = cb.dataset.syncSel;
      const cur = new Set(((S.settings?.syncScopeSelected || "").split(",").map((x) => x.trim()).filter(Boolean)));
      if (cb.checked) cur.add(canon); else cur.delete(canon);
      await syncApplyScope("selected", S.settings?.syncScopeExtension || "", [...cur]);
    });
  }
  $("#set-sync-files", root)?.addEventListener("change", async (e) => {
    await invoke("sync_set_share_files", { on: e.target.checked });
    if (S.settings) S.settings.syncShareFiles = e.target.checked;
    toast(e.target.checked ? "Chapter files will sync too (in-scope series only)" : "Chapter files stay on this device");
    refreshSyncSection(root);
  });
  $("#set-sync-install", root)?.addEventListener("click", async () => { await invoke("sync_install"); toast("Setting up the sync engine…"); });
  $("#set-sync-start", root)?.addEventListener("click", async () => { await invoke("sync_start"); });
  $("#set-sync-stop", root)?.addEventListener("click", async () => { await invoke("sync_stop"); });
  $("#set-sync-restart", root)?.addEventListener("click", async () => { await invoke("sync_restart"); });
  $("#set-sync-copy", root)?.addEventListener("click", async () => {
    const id = S.sync?.deviceId || "";
    try { await navigator.clipboard.writeText(id); toast("Device ID copied"); }
    catch { toast(id, {}); }
  });
  $("#set-sync-name-save", root)?.addEventListener("click", async () => {
    const v = $("#set-sync-name", root)?.value.trim() || "";
    await invoke("set_setting", { key: "sync_device_name", value: v });
    if (S.settings) S.settings.syncDeviceName = v;
    toast("Device name saved");
  });
  $("#set-sync-add", root)?.addEventListener("click", async () => {
    const inp = $("#set-sync-addid", root);
    const id = (inp?.value || "").trim();
    if (!id) return;
    try {
      const canon = await invoke("sync_add_device", { deviceId: id });
      if (S.settings) {
        const cur = (S.settings.syncRemotes || "").split(",").map((x) => x.trim()).filter(Boolean);
        if (canon && !cur.some((x) => x.toLowerCase() === canon.toLowerCase())) cur.push(canon);
        S.settings.syncRemotes = cur.join(",");
      }
      if (inp) inp.value = "";
      toast("Device paired — accept this computer on the other device, then accept folder tachipi-sync there");
      refreshSyncSection(root);
    } catch (e) { toast(String(e), { err: true }); }
  });
  root.querySelectorAll("[data-sync-del]").forEach((btn) => btn.addEventListener("click", async () => {
    const id = btn.dataset.syncDel;
    try { await invoke("sync_remove_device", { deviceId: id }); toast("Device removed"); }
    catch (e) { toast(String(e), { err: true }); return; }
    if (S.settings) S.settings.syncRemotes = (S.settings.syncRemotes || "").split(",").map((x) => x.trim()).filter((x) => x.toLowerCase() !== id.toLowerCase()).join(",");
    refreshSyncSection(root);
  }));
}
function bindServerButtons(root) {
  $("#set-srv-install", root)?.addEventListener("click", async () => { try { await invoke("server_install"); toast("Setting up Suwayomi-Server…"); } catch (e) { toast(String(e), { err: true }); } });
  $("#set-srv-update", root)?.addEventListener("click", async () => { try { await invoke("server_update"); toast("Updating the extension server (your data is kept)…"); } catch (e) { toast(String(e), { err: true }); } });
  $("#set-srv-start", root)?.addEventListener("click", async () => { try { await invoke("server_start"); } catch (e) { toast(String(e), { err: true }); } });
  $("#set-srv-stop", root)?.addEventListener("click", async () => { try { await invoke("server_stop"); } catch (e) { toast(String(e), { err: true }); } });
  $("#set-srv-restart", root)?.addEventListener("click", async () => { try { await invoke("server_restart"); } catch (e) { toast(String(e), { err: true }); } });
}


function keybindRowsHtml() {
  return KEYBIND_ACTIONS.map((a) => `
        <div class="field keybind-row">
          <label>${esc(a.label)}<span class="faint small" style="display:block;font-weight:400">${esc(a.hint)}</span></label>
          <button class="btn small${capturingKeybind === a.id ? " primary" : ""}" data-kb-capture="${esc(a.id)}">${esc(capturingKeybind === a.id ? "Press a key… (Esc cancels)" : formatBinding(keybinds[a.id]))}</button>
          <button class="btn small ghost" data-kb-clear="${esc(a.id)}" title="Unbind">Clear</button>
        </div>`).join("");
}
function refreshKeybindRows(root) {
  const host = $("#keybind-rows", root);
  if (!host) { renderSettings(); return; }
  host.innerHTML = keybindRowsHtml();
  bindKeybindSettings(root);
}
function bindKeybindSettings(root) {
  capturingKeybind = capturingKeybind; // keep current capture across rebinds
  root.querySelectorAll("[data-kb-capture]").forEach((btn) => {
    bindOnce(btn, "click", () => {
      capturingKeybind = btn.dataset.kbCapture;
      refreshKeybindRows(root);
    }, "kb-capture");
  });
  root.querySelectorAll("[data-kb-clear]").forEach((btn) => {
    bindOnce(btn, "click", async () => {
      const id = btn.dataset.kbClear;
      keybinds[id] = { key: "", ctrl: false, alt: false, meta: false };
      await persistKeybinds();
      toast(`${KEYBIND_ACTIONS.find((a) => a.id === id)?.label || id} unbound`);
      refreshKeybindRows(root);
    }, "kb-clear");
  });
  bindOnce($("#set-kb-reset", root), "click", async () => {
    keybinds = JSON.parse(JSON.stringify(DEFAULT_KEYBINDS));
    await persistKeybinds();
    toast("Keybinds reset to defaults");
    refreshKeybindRows(root);
  }, "kb-reset");
}
function handleKeybindCapture(e) {
  if (!capturingKeybind) return false;
  e.preventDefault();
  e.stopPropagation();
  const actionId = capturingKeybind;
  capturingKeybind = null;
  if (e.key === "Escape") { refreshKeybindRows(document); return true; }
  const candidate = bindingFromEvent(e);
  if (!candidate) { toast("That key can't be used as a binding", { err: true }); refreshKeybindRows(document); return true; }
  if (candidate.key === "escape") { toast("Escape is reserved for closing dialogs", { err: true }); refreshKeybindRows(document); return true; }
  const conflict = keybindConflict(candidate, actionId);
  if (conflict) { toast(`Can't use ${formatBinding(candidate)} — already used by ${conflict}`, { err: true }); refreshKeybindRows(document); return true; }
  keybinds[actionId] = candidate;
  persistKeybinds().then(() => {
    toast(`${KEYBIND_ACTIONS.find((a) => a.id === actionId)?.label || actionId}: ${formatBinding(candidate)}`);
    refreshKeybindRows(document);
    updateKeybindTitles();
  });
  return true;
}
function updateKeybindTitles() {
  const t = $("#sidebar-toggle");
  if (t) t.title = `Toggle sidebar (${formatBinding(keybinds.toggleSidebar)})`;
  const bm = $("#rd-bookmark");
  if (bm) bm.title = `Bookmark this chapter (${formatBinding(keybinds.bookmarkChapter)})`;
}
function bindHiddenPinSettings(root) {
  bindOnce($("#hp-open", root), "click", () => gotoTab("hidden"), "hp-open");
  bindOnce($("#hp-change", root), "click", async () => {
    const cur = $("#hp-cur", root).value.trim();
    const nw = $("#hp-new", root).value.trim();
    const nw2 = $("#hp-new2", root).value.trim();
    const msg = $("#hp-msg", root);
    const err = (m) => { msg.textContent = m; msg.style.color = "var(--bad)"; };
    const ok = (m) => { msg.textContent = m; msg.style.color = "var(--good)"; };
    if (!(await invoke("verify_hidden_pin", { pin: cur }).catch(() => false))) return err("Current PIN is wrong.");
    if (!nw) return err("New PIN must not be empty.");
    if (nw !== nw2) return err("New PINs don't match.");
    await invoke("set_hidden_pin", { pin: nw });
    $("#hp-cur", root).value = ""; $("#hp-new", root).value = ""; $("#hp-new2", root).value = "";
    ok("PIN changed.");
    S.hiddenUnlocked = true;
  }, "hp-change");
  bindOnce($("#hp-remove", root), "click", async () => {
    const cur = $("#hp-cur", root).value.trim();
    const msg = $("#hp-msg", root);
    const removed = await invoke("clear_hidden_pin", { currentPin: cur }).catch(() => false);
    if (removed) {
      msg.textContent = "PIN removed — the Hidden section is now open until you set a new PIN.";
      msg.style.color = "var(--good)";
      await invoke("lock_hidden").catch(() => {});
      S.hiddenUnlocked = false; S.hiddenHasPin = false;
      const host = $("#set-hidden-pin", root);
      if (host) host.innerHTML = hiddenPinSettingsHtml(S.settings || {});
      bindHiddenPinSettings(root);
    } else {
      msg.textContent = "Current PIN is wrong.";
      msg.style.color = "var(--bad)";
    }
  }, "hp-remove");
}
// Shared by the manual "Check for updates" button and the About section's
// pre-filled state (S.updateAvailable, set by the startup check): shows the
// available version with in-app Download & install, plus Release notes,
// which opens the GitHub release page in the browser.
function renderUpdateBanner(host, rel) {
  if (!host || !rel) return;
  const hasAsset = rel.hasAsset !== false && !!rel.assetName;
  host.innerHTML = `<div class="banner" style="margin-top:12px"><div class="banner-ic">${icon("celebration")}</div>
    <div class="grow"><strong style="color:var(--good)">TachiPi ${esc(rel.version)} is available!</strong>
    <div class="subtitle">Released ${esc((rel.publishedAt || "").slice(0, 10))}</div>
    ${rel.body ? `<div class="desc" style="max-height:120px">${esc(rel.body)}</div>` : ""}</div>
    <div class="banner-actions">
      ${hasAsset ? `<button class="btn primary small" id="updates-install">Download &amp; install</button>` : ""}
      <button class="btn small" id="updates-open">Release notes</button>
    </div></div>
    <div id="updates-prog-wrap" style="display:none;margin-top:10px"><div class="progress" style="max-width:420px"><div id="updates-prog" style="width:0%"></div></div><div class="subtitle" id="updates-prog-text" style="margin-top:6px"></div></div>`;
  $("#updates-open", host).onclick = () => invoke("open_external", { url: rel.url });
  const installBtn = $("#updates-install", host);
  if (installBtn) installBtn.onclick = async () => {
    if (S._installingUpdate) { toast("Update is already installing\u2026"); return; }
    S._installingUpdate = true;
    installBtn.disabled = true;
    const wrap = $("#updates-prog-wrap", host), txt = $("#updates-prog-text", host);
    if (wrap) wrap.style.display = "";
    if (txt) txt.textContent = "Downloading the installer from GitHub\u2026";
    try {
      const msg = await invoke("download_and_install_update");
      toast(msg || "Installing the update\u2026");
      if (txt) txt.textContent = msg || "Installing\u2026 TachiPi will restart when the installer finishes.";
      S._installingUpdate = false;
    } catch (e) {
      S._installingUpdate = false;
      installBtn.disabled = false;
      installBtn.textContent = "Download & install";
      if (txt) txt.textContent = String(e);
      toast(String(e), { err: true });
    }
  };
}

function bindSettingsTail(root, set) {
  bindKeybindSettings(root);
  // Global anime Sub/Dub default (Settings → Reader/Player). Per-series
  // overrides on the series page take precedence over this.
  $("#set-audiopref", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-playerpref]"); if (!b) return;
    const v = b.dataset.playerpref;
    await invoke("set_setting", { key: "anime_audio_pref", value: v }).catch(() => {});
    if (S.engine) S.engine.audioPref = v;
    if (S.settings) S.settings.animeAudioPref = v;
    $$("#set-audiopref button", root).forEach((x) => x.classList.toggle("active", x === b));
    toast(v === "sub" ? "Episodes default to Subs" : v === "dub" ? "Episodes default to Dubs" : "Episode audio: Auto (source default)");
  });
  // Global default anime quality (Settings → Reader/Player → Anime).
  // Per-series overrides on the series page take precedence over this.
  $("#set-qualitypref", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-qualitypref]"); if (!b) return;
    const v = b.dataset.qualitypref;
    await invoke("set_setting", { key: "anime_quality_pref", value: v }).catch(() => {});
    if (S.engine) S.engine.qualityPref = v;
    if (S.settings) S.settings.animeQualityPref = v;
    $$("#set-qualitypref button", root).forEach((x) => x.classList.toggle("active", x === b));
    toast(v === "auto" ? "Episode quality: Auto (source default)" : `Episodes default to ${v === "2160" ? "4K" : v + "p"}`);
  });
  for (const [svc] of TRACKER_SVCS) {
    const inp = $(`#tok-${svc}`, root);
    if (inp) inp.addEventListener("change", () => set(`tracker_token_${svc}`, inp.value));
    const t = $(`[data-toktest="${svc}"]`, root);
    if (t) t.addEventListener("click", async () => {
      try { const name = await invoke("tracker_whoami", { service: svc, token: (inp?.value || "").trim() }); toast(`${svc} connected as ${name}`); }
      catch (e) { toast(`Tracker token check failed: ${e}`, { err: true }); }
    });
  }
  $("#set-export", root)?.addEventListener("click", async () => {
    const p = await saveFile("tachipi-backup.zip", [["TachiPi backup", ["zip"]]]).catch(() => null);
    if (!p) return;
    try { toast(await invoke("export_backup", { path: p })); } catch (e) { toast(String(e), { err: true }); }
  });
  $("#set-restore", root)?.addEventListener("click", async () => {
    const p = await pickFile([["TachiPi backup", ["zip"]]]).catch(() => null);
    if (!p) return;
    try { toast(await invoke("restore_backup", { path: p })); bootRefresh(); }
    catch (e) { toast(String(e), { err: true }); }
  });
  bindHiddenPinSettings(root);
  $("#open-theme-screen", root)?.addEventListener("click", openThemeScreen);
  $("#set-schedule", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-hours]"); if (!b) return;
    await set("schedule_hours", b.dataset.hours);
    $$("#set-schedule button", root).forEach((x) => x.classList.toggle("active", x === b));
  });
  $("#set-check-updates", root)?.addEventListener("change", (e) => set("check_updates_on_start", e.target.checked ? "1" : "0"));
  $("#set-rmode", root)?.addEventListener("click", async (e) => {
    const b = e.target.closest("[data-rmode]"); if (!b) return;
    await set("mode", b.dataset.rmode);
    $$("#set-rmode button", root).forEach((x) => x.classList.toggle("active", x === b));
  });
  $("#set-rtl", root)?.addEventListener("change", (e) => set("rtl", e.target.checked ? "1" : "0"));
  $("#set-dual", root)?.addEventListener("change", (e) => set("dual", e.target.checked ? "1" : "0"));
  $("#set-clear-covers", root)?.addEventListener("click", async (e) => {
    await invoke("clear_cover_cache").catch(() => {});
    toast("Cover cache cleared — covers re-download when online");
    // Update just the size text in place — no page reload.
    const size = await invoke("get_settings").catch(() => null);
    if (size && S.settings) S.settings.coversSize = size.coversSize;
    const hint = $("#set-covers-size", root);
    if (hint && S.settings) hint.textContent = `Size: ${((S.settings.coversSize || 0) / 1048576).toFixed(1)} MB`;
  });
  // About opens with the startup check's result already shown (if any), so
  // an available update offers Download & install without a manual re-check.
  const updHost0 = $("#set-updates-result", root);
  if (updHost0 && S.updateAvailable) renderUpdateBanner(updHost0, S.updateAvailable);
  $("#set-updates-check", root)?.addEventListener("click", async () => {
    const host = $("#set-updates-result", root);
    host.innerHTML = `<span class="spin-row"><span class="spinner"></span> Checking GitHub\u2026</span>`;
    try {
      const rel = await invoke("check_for_updates");
      if (rel) {
        S.updateAvailable = rel;
        renderUpdateBanner(host, rel);
      } else {
        S.updateAvailable = null;
        host.innerHTML = `<p class="muted" style="margin-top:10px">You're up to date (TachiPi ${esc(S.meta?.version || "")}).</p>`;
      }
    } catch (e) {
      host.innerHTML = `<p style="color:var(--bad);margin-top:10px">Update check failed: ${esc(e)}</p>`;
    }
  });
  $("#set-updates-releases", root)?.addEventListener("click", () => invoke("open_external", { url: "https://github.com/ReyIsAGod/TachiPi/releases" }));
  $("#set-power-user", root)?.addEventListener("change", async (e) => {
    const on = e.target.checked;
    await set("power_user_features", on ? "1" : "0");
    if (S.settings) S.settings.powerUserFeatures = on;
    if (S.meta) S.meta.powerUserFeatures = on;
    if ((S.settings?.theme || "default") === "custom") applyCustomScheme();
    toast(on ? "Power user features on - press / for the command bar" : "Power user features off");
    // Hidden is power-user-only: turning this off while inside Hidden
    // locks the section and exits to the regular view.
    if (!on && S.hiddenMode) { await exitHiddenMode(); return; }
    // The Advanced section gains/loses its Hidden block with the toggle.
    await renderSettings();
    scrollToSettingsSection($("#view-settings"), "advanced");
  });
  $("#set-detailed", root)?.addEventListener("change", async (e) => {
    const on = e.target.checked;
    await set("detailed_settings", on ? "1" : "0");
    if (S.settings) S.settings.detailedSettings = on;
    await renderSettings();
    scrollToSettingsSection($("#view-settings"), "advanced");
  });
  $("#set-lib-meta", root)?.addEventListener("click", async (e) => {
    const btn = e.currentTarget;
    btn.disabled = true; btn.textContent = "Refreshing…";
    S.importing = true; updateImportProgressUi();
    try { toast(await invoke("refresh_library_meta", { hiddenScope: !!S.hiddenMode })); } catch (err) { toast(String(err), { err: true }); }
    S.importing = false; updateImportProgressUi();
    btn.disabled = false; btn.innerHTML = `${icon("refresh")} Refresh metadata & covers`;
  });
  $("#set-lib-cats", root)?.addEventListener("click", () => openCategoriesModal());
}

/* ---- file pickers (backend rfd) ---- */
async function pickFolder(start = "") { return invoke("pick_folder", { start }); }
async function pickFile(filters, start) { return invoke("pick_file", { filters, start: start != null ? start : ((S.settings && S.settings.dlDir) || "") }); }
async function saveFile(defaultName, filters, start) { return invoke("save_file", { defaultName, filters, start: start != null ? start : ((S.settings && S.settings.dlDir) || "") }); }


/* ---- boot ---- */
async function bootRefresh() {
  // defaults so the shell always renders even if the first call fails
  if (!S.navOrder.length) {
    S.navOrder = ["library", "recents", "browse", "downloads", "stats", "settings"];
    S.navHidden = new Set();
  }
  const meta = await invoke("app_meta").catch(() => null);
  if (meta) {
    S.meta = meta;
    S.navOrder = meta.navOrder || [];
    S.navHidden = new Set(meta.navHidden || []);
    S.server = meta.server || null;
    // First launch: the backend auto-installs Suwayomi and the banner is
    // already in "installing" state — remember to thank the user for their
    // patience in it (and toast once when it lands).
    S._firstLaunchInstall = !!(meta.firstLaunchDone === false && meta.server && meta.server.state === "installing");
    S.lnServer = meta.lnServer || null;
    S.engine = meta.engine || null;
  // app_meta can't probe the anime GraphQL (sync); fetch the real engine
  // status so the card's host probe + state are accurate from first paint.
  invoke("get_engine_status").then((e) => { if (e) S.engine = e; }).catch(() => {});
    S.player = meta.player || null;
    S.sync = meta.sync || null;
    S.downloads.dlDir = meta.dlDir || "";
    S.hiddenDlDir = meta.hiddenDlDir || "";
    $("#tb-version").textContent = meta.version ? `v${meta.version}` : "";
    S.customColors = parseCustomColorsSetting(meta.customColors);
    if (meta.defaultThemeMode === "light" || meta.defaultThemeMode === "dark") S.defaultThemeMode = meta.defaultThemeMode;
    if (meta.theme === "dark" || meta.theme === "light") S.defaultThemeMode = meta.theme;
    applyTheme(meta.theme || "default");
    setCollapsed(!!meta.sidebarCollapsed, false);
    // Restore the remembered library sort (the keys are written on every
    // change; until now nothing read them back, so it always reset to Title).
    if (meta.librarySort && SORTS.some(([k]) => k === meta.librarySort)) {
      S.sort = meta.librarySort;
      S.sortAsc = meta.librarySortAscending !== false;
      S._sortRestored = true;
    }
    // Per-series chapter/episode sort (Todo.md): restore here so opening a
    // series during boot already applies it; get_settings later re-settles
    // without clobbering an in-flight toggle.
    if (meta.chapterSorts !== undefined) settleChapterSorts(meta.chapterSorts);
    renderServerPill();
    renderNav();
  }
  // First paint must not wait on library/downloads data: show the
  // shell (and first tab) as soon as app_meta lands. The library view
  // fetches its own data (and shows its loading block) meanwhile;
  // downloads state fills in concurrently in the background.
  const first = meta?.firstTab && meta.firstTab !== "hidden" ? meta.firstTab : "library";
  S.tab = TABS[first] ? first : "library";
  gotoTab(S.tab);
  const libP = refreshLibraryData().catch(() => {});
  const dlP = refreshDownloads().catch(() => {});
  Promise.allSettled([libP, dlP]).then(() => {
    // Downloads is the only boot tab that renders synchronously from
    // S.downloads (no self-fetch), so repaint it if it's on screen.
    // The library view already refetched itself via renderLibrary and
    // must NOT be re-rendered from a background completion (a typed
    // search would be lost).
    if (!S.manga && !S.reader && S.tab === "downloads") renderDownloads();
  });
}
async function boot() {
  const win = () => window.__TAURI__?.window?.getCurrentWindow();
  $("#sidebar-toggle").addEventListener("click", () => setCollapsed(!S.collapsed));
  $("#win-min")?.addEventListener("click", () => win()?.minimize());
  $("#win-max")?.addEventListener("click", async () => {
    const w = win(); if (!w) return;
    // The window opens maximized (windowed-full, taskbar stays visible);
    // this button toggles maximize/restore for the current session.
    if (await w.isMaximized()) w.unmaximize(); else w.maximize();
  });
  $("#win-close")?.addEventListener("click", () => win()?.close());
  // Match the app corners to the window's: maximized/fullscreen is square
  // (controls flush with the edges); windowed, the OS rounds the corners,
  // so round #app the same way or the close button's corner looks clipped
  // short of the edge.
  let winSyncTimer = null;
  const syncWinCorners = async () => {
    const w = win(); if (!w) return;
    try {
      const maxed = await w.isMaximized().catch(() => false);
      const full = w.isFullscreen ? await w.isFullscreen().catch(() => false) : false;
      document.body.classList.toggle("win-windowed", !maxed && !full);
    } catch { /* preview/non-Tauri: keep square */ }
  };
  syncWinCorners();
  const w0 = win();
  if (w0 && typeof w0.onResized === "function") w0.onResized(() => { clearTimeout(winSyncTimer); winSyncTimer = setTimeout(syncWinCorners, 80); });
  document.addEventListener("keydown", (e) => {
    if (handleKeybindCapture(e)) return;
    if (keybindMatches(e, "toggleSidebar")) {
      e.preventDefault();
      setCollapsed(!S.collapsed);
      return;
    }
    // Search focus is a remappable keybind (Ctrl+F by default). It fires
    // even from another field (the browser-find replacement), but not
    // inside a modal (its own fields own the key there) or the reader.
    if (!S.reader && !document.querySelector("#modal-backdrop") && keybindMatches(e, "focusSearch")) {
      e.preventDefault();
      focusSearch();
      return;
    }
    // "/" opens the command bar - power-user only (off by default; see
    // Settings -> Advanced). Never while typing, with modifiers, in a
    // modal/menu, or inside the reader.
    if (powerUserFeaturesEnabled() && !S.reader && e.key === "/" && !e.ctrlKey && !e.altKey && !e.metaKey
      && !isTypingTarget(e) && !document.querySelector("#modal-backdrop") && !document.querySelector("#ctx-menu")) {
      e.preventDefault();
      openCommandBar();
      return;
    }
    if (S.reader) return; // reader handles its own keys (registered separately below)
    if (e.key === "Escape") { closeModal(); closeMenu(); }
    if (isTypingTarget(e)) return;
    for (const tab of KEYBIND_TAB_ORDER) {
      const action = `tab${tab[0].toUpperCase()}${tab.slice(1)}`;
      // Hidden mode has its own fixed tabs, but visibility follows the
      // shared sidebar settings (Library always remains there).
      const tabOk = S.hiddenMode
        ? ["library", "recents", "browse", "downloads"].includes(tab) && (tab === "library" || !S.navHidden.has(tab))
        : !S.navHidden.has(tab);
      if (keybindMatches(e, action) && tabOk) { gotoTab(tab); return; }
    }
    if (S.manga && !S.reader) {
      if (keybindMatches(e, "addToLibrary")) {
        e.preventDefault();
        $("#m-fav")?.click();
        return;
      }
      if (keybindMatches(e, "toggleHide")) {
        e.preventDefault();
        const btn = S.manga.hidden ? $("#m-unhide") : $("#m-hide");
        if (btn && !btn.disabled) btn.click();
        else if (!S.manga.hidden) toast("Hiding needs Power user features on and a PIN set (Settings, Advanced)", { err: true });
        return;
      }
    }
  });
  // reader keyboard — separate listener so it also runs when focus is in the
  // reader chrome. Page binds come from Settings; the directional aliases
  // (arrows/Space/PageUp/PageDown) stay as fixed convenience keys on top.
  document.addEventListener("keydown", (e) => {
    if (capturingKeybind) return; // capture is handled by the global listener
    if (!S.reader) return;
    const rd = S.reader;
    if (isTypingTarget(e)) return;
    if (keybindMatches(e, "bookmarkChapter")) { e.preventDefault(); toggleReaderBookmark(); return; }
    if (e.key === "Escape") {
      e.preventDefault();
      // In fullscreen, Esc exits fullscreen ONLY — it must not close the
      // player (that path stopped mpv mid-session and stranded the next
      // open on "Starting player…"). Same for manga/LN readers (Todo.md).
      if (rd.kind === "anime" && rd.fullscreen) { togglePlayerFullscreen(rd); return; }
      if (rd.kind !== "anime" && rd.fullscreen) { toggleReaderFullscreen(); return; }
      closeReader(); return;
    }
    if (rd.kind !== "anime" && (e.key === "f" || e.key === "F") && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault(); toggleReaderFullscreen(); return;
    }
    if (keybindMatches(e, "nextChapter")) { e.preventDefault(); gotoChapter(rd.idx - 1, false); return; }
    if (keybindMatches(e, "prevChapter")) { e.preventDefault(); gotoChapter(rd.idx + 1, false); return; }
    if (rd.kind === "anime") {
      // Player keys: Space/K play-pause, arrows seek, M mute/volume, F fullscreen.
      // Escape toggles fullscreen off first (handled below via the generic Escape).
      // Modified chords are not player keys (Cmd/Ctrl+F/K/arrows must not
      // trigger pause/seek/fullscreen — on macOS those are app/OS chords).
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const seekBy = (d) => plSeek(Math.max(0, (Number(rd.playerState?.timePos || 0) || 0) + d)).catch(() => {});
      if (rd.fullscreen) wakeFsBar();
      if (e.key === " " || e.key.toLowerCase() === "k") { e.preventDefault(); plTogglePause().catch(() => {}); return; }
      if (e.key.toLowerCase() === "m") { e.preventDefault(); plToggleMute(rd); return; }
      if (e.key.toLowerCase() === "f") { e.preventDefault(); togglePlayerFullscreen(rd); return; }
      if (e.key === "ArrowLeft") { e.preventDefault(); seekBy(-10); return; }
      if (e.key === "ArrowRight") { e.preventDefault(); seekBy(10); return; }
      if (e.key === "ArrowUp") { e.preventDefault(); plSetVolume(Math.min(130, (Number(rd.playerState?.volume ?? 100) || 100) + 10)).catch(() => {}); return; }
      if (e.key === "ArrowDown") { e.preventDefault(); plSetVolume(Math.max(0, (Number(rd.playerState?.volume ?? 100) || 100) - 10)).catch(() => {}); return; }
      return;
    }
    if (rd.mode !== "paged") return;
    // RTL defaults: Left = forward, Right = back. The bound page keys step by
    // reading direction (forward/back), not by screen side; clicks go to the
    // zone whose handler steps that way (left zone = forward in RTL).
    const fwdZone = rd.rtl ? "#rd-zone-l" : "#rd-zone-r";
    const backZone = rd.rtl ? "#rd-zone-r" : "#rd-zone-l";
    // Physical left/right arrows always follow the reading direction: in
    // right-to-left mode Left turns forward (next page) and Right goes back,
    // mirroring the click zones above. This takes precedence over the
    // nextPage/prevPage bindings (whose defaults are →/←) so the arrows can
    // never both point one way in RTL; custom non-arrow binds still work.
    // In two-page mode Ctrl+arrow flips the whole spread (via the
    // _spreadStep flag the zone step consumes); a plain arrow flips one
    // page. Ctrl is Cmd on macOS, mirroring the keybind normalization.
    // Alt+arrow and non-macOS Meta+arrow are left alone.
    const ctrl = e.ctrlKey || (IS_MAC && e.metaKey);
    if (!e.altKey && (ctrl || !e.metaKey) && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
      e.preventDefault();
      const forward = rd.rtl ? e.key === "ArrowLeft" : e.key === "ArrowRight";
      if (ctrl && rd.dual) rd._spreadStep = true;
      $(forward ? fwdZone : backZone)?.click();
      rd._spreadStep = false;
      return;
    }
    if (keybindMatches(e, "nextPage") || e.key === " " || e.key === "PageDown" || e.key === "ArrowDown") {
      e.preventDefault(); $(fwdZone)?.click();
    } else if (keybindMatches(e, "prevPage") || e.key === "PageUp" || e.key === "ArrowUp") {
      e.preventDefault(); $(backZone)?.click();
    }
  });
  // RULE (enforced here): a background event NEVER re-renders the visible
  // page. Watchers update only their own section/banner/pill in place, and
  // only when the payload actually changed; anything typed elsewhere on the
  // page survives, and the next navigation/click re-renders fresh.
  let lastSrvSig = "", lastSyncSig = "", lastLnSig = "", lastPlSig = "";
  // Boot paint runs concurrently with listener registration: the shell
  // shouldn't wait on ~10 IPC round-trips just to subscribe. Handlers
  // only touch state bootRefresh establishes (or guard on it), so
  // registering them while app_meta is in flight is safe.
  const bootP = bootRefresh();
  await listen("lnserver-changed", (v) => {
    S.lnServer = v;
    const sig = JSON.stringify([v?.state, v?.message, Math.round((v?.frac || 0) * 100)]);
    if (sig === lastLnSig) return;
    lastLnSig = sig;
    const setBody = $("#set-ln-body");
    if (setBody && S.settings) {
      setBody.innerHTML = lnSettingsHtml(v || {}, S.settings);
      bindLnButtons($("#view-settings"));
    }
    // (The Extensions tab no longer carries setup blocks — Settings owns them.)
  });
  await listen("player-changed", (v) => {
    S.player = v;
    const sig = JSON.stringify([v?.state, v?.message, Math.round((v?.frac || 0) * 100)]);
    if (sig === lastPlSig) return;
    lastPlSig = sig;
    const setBody = $("#set-player-body");
    if (setBody) {
      setBody.innerHTML = playerSettingsHtml(v || {}, !!(S.settings?.powerUserFeatures && S.settings?.detailedSettings));
      bindLnButtons($("#view-settings"));
    }
    // Player setup lives in Settings only (removed from the Extensions tab).
    if (S.reader && S.reader.kind === "anime") renderReader();
  });
  // Double-click on the video surface (tachipi-bridge.lua) → fullscreen
  // toggle (Todo.md: double click = fullscreen, single = play/pause).
  await listen("player-fs-click", () => {
    const rd = S.reader;
    if (rd && rd.kind === "anime") togglePlayerFullscreen(rd);
  });
  // uosc's previous/next episode buttons (Windows). Episodes are listed
  // newest first, so "next" is the lower index.
  await listen("player-step", (p) => {
    const rd = S.reader;
    if (!rd || rd.kind !== "anime") return;
    const idx = p?.next ? rd.idx - 1 : rd.idx + 1;
    if (idx >= 0 && idx < rd.chapters.length) gotoChapter(idx, false);
  });
  // Mouse near the bottom of the mpv window (forwarded by the bridge):
  // in fullscreen the native video window covers the webview, so DOM
  // mousemove never fires there — this is the wake signal. Distances
  // are physical px; the DOM proximity wake stays for webvideo.
  await listen("player-mouse-pos", (p) => {
    const rd = S.reader;
    if (rd && rd.kind === "anime" && rd.fullscreen && Number.isFinite(Number(p?.dist)) && Number(p.dist) <= 110 * (window.devicePixelRatio || 1)) wakeFsBar();
  });
  // Esc pressed while the standalone mpv window has focus (macOS/Linux):
  // the bridge forwards it when windowed (fullscreen Esc arrives via
  // tachipi-fs above) — mirror the webview handler and close the player.
  await listen("player-esc", () => {
    if (S.reader && S.reader.kind === "anime") closeReader();
  });
  // Standalone player window (macOS, and Linux without X11 embedding):
  // dragging the app window fires no resize, so without this the separate
  // mpv window would be stranded where the app used to be. Re-report the
  // stage rect on move. Embedded platforms (Windows child HWND / Linux
  // X11 child window) follow the parent natively and need neither this
  // nor the extra layout traffic, so this stays Mac/Linux-only.
  if (/Mac|Linux/.test(navigator.userAgent || "")) {
    try { await win()?.onMoved(() => { if ($("#player-host")) syncPlayerLayout(); }); } catch {}
  }
  // Thumbfast render (Todo.md): PNG data URL for the hovered seekbar point.
  await listen("player-thumb", (data) => {
    if (!data || !data.png || _plThumbSecs == null) return;
    if (!_plThumbEl) return;
    _plThumbEl.innerHTML = `<img src="${data.png}" alt=""><div class="pl-thumb-time">${fmtSecs(_plThumbSecs)}</div>`;
    // Re-send the cutout once the image has actually laid out: reading
    // the rect synchronously right after innerHTML still measures the
    // placeholder height, which clipped the bottom of the thumbnail
    // under the video (Todo.md crop bug).
    const imgEl = _plThumbEl.querySelector("img");
    const resend = () => { if (_plThumbEl) setPlayerPopupCutout(_plThumbEl); };
    if (imgEl && imgEl.complete) requestAnimationFrame(resend);
    else if (imgEl) { imgEl.addEventListener("load", () => requestAnimationFrame(resend), { once: true }); requestAnimationFrame(resend); }
    else resend();
  });
  // Webvideo (macOS AVPlayer / Linux GStreamer): the backend resolved the
  // stream and registered it with the loopback proxy; point the <video>
  // element at it (applying any pending payload the render then picks up).
  await listen("player-media", (media) => {
    const rd = S.reader;
    if (!rd || rd.kind !== "anime" || !media?.src) return;
    rd._plMedia = media;
    rd._plMediaSeq = (rd._plMediaSeq || 0) + 1;
    syncWebVideo(rd);
  });
  await listen("player-progress", (ev) => {
    // NEVER let an event-handler exception kill control bindings: bulkhead
    // the whole handler. (A track-list render throw here was the
    // "controls dead after pausing" bug.)
    try {
    const rd = S.reader;
    if (!rd || rd.kind !== "anime") return;
    const ch = rd.chapters[rd.idx];
    if (!ch) return;
    const name = ev?.name || "";
    // mpv reports "no sub/audio track" as data:false (not null/-1).
    const normId = (v) => (v == null || v === false ? -1 : Number(v));
    if (name === "time-pos") rd.playerState = { ...(rd.playerState || {}), timePos: ev.data };
    if (name === "duration") rd.playerState = { ...(rd.playerState || {}), duration: ev.data };
    if (name === "pause") rd.playerState = { ...(rd.playerState || {}), paused: !!ev.data };
    if (name === "eof-reached" && ev.data === true) rd.playerState = { ...(rd.playerState || {}), ended: true };
    if (name === "volume") rd.playerState = { ...(rd.playerState || {}), volume: ev.data };
    if (name === "sid") rd.playerState = { ...(rd.playerState || {}), sid: normId(ev.data) };
    if (name === "aid") rd.playerState = { ...(rd.playerState || {}), aid: normId(ev.data) };
    if (name === "speed") rd.playerState = { ...(rd.playerState || {}), speed: Number(ev.data) || 1 };
    if (name === "track-list" && Array.isArray(ev.data)) {
      rd.playerState = { ...(rd.playerState || {}), trackList: ev.data };
      // Also reflect the selected flags mpv reports, so pickers show the
      // active tracks without needing sid/aid events.
      const selSub = ev.data.find((t) => t.type === "sub" && t.selected);
      const selAud = ev.data.find((t) => t.type === "audio" && t.selected);
      if (selSub) rd.playerState.sid = Number(selSub.id);
      if (selAud) rd.playerState.aid = Number(selAud.id);
    }
    // Progress persistence: throttle to ~2s (still on pause/eof/seek-ish jumps).
    const isPos = name === "time-pos";
    const nowSecs = isPos ? Math.floor(Number(ev.data) || 0) : null;
    const shouldSave = name === "eof-reached" || (isPos && (rd._plLastSaved == null || Math.abs(nowSecs - rd._plLastSaved) >= 2));
    if (shouldSave && ev?.data !== undefined) {
      rd._plLastSaved = nowSecs ?? rd._plLastSaved;
      invoke("set_episode_progress", { chapterId: ch.id, secs: Math.floor(Number(ev.data) || 0), durationSecs: Math.floor(Number(rd.playerState?.duration || ch.durationSecs || 0)), ended: name === "eof-reached" || !!ev.data?.ended, mangaId: rd.mangaId }).catch(() => {});
    }
    // In-place patch ONLY — property events (pause/track-list/volume/…)
    // must never trigger a full renderReader() during playback: that
    // rebuilds #player-host mid-gesture and drops every binding.
    // First REAL playback ends the "Loading video…" phase: the playhead
    // actually advancing. Duration/pause events fire as soon as mpv has
    // parsed the container — the stream can still be buffering for
    // seconds after that (black screen), which is exactly the gap the
    // spinner must cover. Also recorded when it beats the buffering
    // flag (event raced the open call), so the phase cannot stick.
    if (!rd._plStarted && !rd.loading && name === "time-pos") {
      const posEv = Number(ev.data) || 0;
      if (rd._plFirstPos == null) rd._plFirstPos = posEv;
      else if (posEv > rd._plFirstPos + 0.75) plSetBuffering(rd, false);
    }
    if (!rd.loading && !rd.error) patchPlayerChrome(rd);
    } catch (err) {
      console.error("[player-progress] handler error", err, ev);
    }
  });
  await listen("server-changed", (v) => {
    const prev = S.server;
    S.server = v;
    // Server just became ready: a sources list fetched while it was
    // still starting has no comics sources — refetch and re-render.
    if (prev?.state !== "running" && v?.state === "running" && S.sources.length) {
      loadSources(true).then(() => { if (S.tab === "browse" && !S.manga && !S.reader) renderBrowse(); });
    }
    // First-launch default install finished: thank the user for waiting.
    if (S._firstLaunchInstall && prev?.state === "installing" && v?.state !== "installing") {
      S._firstLaunchInstall = false;
      if (v?.state === "running" || v?.state === "stopped" || v?.state === "starting")
        toast("Suwayomi-Server is set up — thank you for your patience!");
    }
    renderServerPill();
    updateServerBannerInPlace(prev, v);
    const sig = JSON.stringify([v?.state, v?.message, Math.round((v?.frac || 0) * 100)]);
    if (sig !== lastSrvSig) {
      lastSrvSig = sig;
      const setBody = $("#set-server-body");
      if (setBody && S.settings) {
        setBody.innerHTML = serverSettingsHtml(v || {}, S.settings);
        bindServerButtons($("#view-settings"));
      }

    }
    bindServerBanner();
  });
  await listen("sync-changed", (v) => {
    S.sync = v;
    const sig = JSON.stringify(v);
    if (sig === lastSyncSig) return;
    lastSyncSig = sig;
    const setBody = $("#set-sync-body");
    if (setBody && S.settings) {
      setBody.innerHTML = syncSettingsHtml(v || {}, S.settings);
      bindSyncButtons($("#view-settings"));
    }
  });
  await listen("sync-merged", () => {
    // Background merge changed local data. RULE: no page ever re-renders
    // from a background event - the user sees fresh data on their next
    // navigation/click. Just refresh the cached library silently.
    S._hiddenLoaded = false;
    refreshLibraryData(true).catch(() => {});
  });
  let lastDlSig = "";
  let lastDlJobIds = new Set();
  await listen("downloads-changed", (jobs) => {
    // Speed sampling (Todo.md): EMA over bytesDone deltas between ticks.
    {
      const nowMs = Date.now();
      const seenIds = new Set();
      for (const j of (jobs || [])) {
        seenIds.add(j.id);
        const prevSamp = dlSpeedSamples.get(j.id);
        const bd = Number(j.bytesDone) || 0;
        if (prevSamp && j.state === "running") {
          const dt = (nowMs - prevSamp.t) / 1000;
          if (dt > 0.05) {
            const inst = Math.max(0, bd - prevSamp.bytes) / dt;
            const ema = prevSamp.ema > 0 ? prevSamp.ema * 0.7 + inst * 0.3 : inst;
            dlSpeedSamples.set(j.id, { bytes: bd, t: nowMs, ema });
          }
        } else {
          dlSpeedSamples.set(j.id, { bytes: bd, t: nowMs, ema: prevSamp?.ema || 0 });
        }
      }
      for (const k of [...dlSpeedSamples.keys()]) if (!seenIds.has(k)) dlSpeedSamples.delete(k);
    }
    S.downloads.jobs = jobs || [];
    // Badge only - never re-render #nav: replacing the nav buttons mid-click
    // swallowed clicks (Todo.md item 6). Update rows in place when possible.
    updateDownloadsBadge();
    // Pause-all/Resume-all visibility follows the job states on every
    // tick (individual pauses/resumes move them, not just full renders).
    updateDownloadsHeaderButtons();
    // Series page: patch the open episode/chapter rows in place from this
    // payload (smooth percent from `frac`, ~3 ticks/s) instead of leaving
    // the stale snapshot the user saw "jump" and never flip to Downloaded.
    // A job leaving the queue (finished/failed) triggers ONE chapter-list
    // refresh so the Downloaded badge lands immediately.
    if (S.manga && !S.reader) {
      const nowIds = new Set(S.downloads.jobs.map((j) => j.chapterId));
      const finished = [...lastDlJobIds].some((id) => !nowIds.has(id));
      lastDlJobIds = nowIds;
      if (finished) {
        refreshChapters();
      } else {
        patchChapterDlStates(S.downloads.jobs);
      }
    } else {
      lastDlJobIds = new Set(S.downloads.jobs.map((j) => j.chapterId));
    }
    // Progress ticks arrive ~3x/s while a chapter downloads. Re-rendering
    // the whole Downloads page each tick resets scroll/inputs and looks
    // like the page is refreshing — update the visible rows in place
    // instead, and only when the payload actually changed.
    const sig = JSON.stringify(S.downloads.jobs);
    if (sig === lastDlSig) return;
    lastDlSig = sig;
    if (S.tab === "downloads" && !S.manga && !S.reader) {
      if (!updateDownloadsInPlace()) {
        const body = $("#dl-body");
        if (body) {
          body.innerHTML = downloadsBodyHtml();
          bindDownloadsBody(body);
        }
      }
    }
  });
  // Background runtime backfill for downloaded episodes finished: reload
  // the open series page's chapter list so runtimes appear without a
  // manual refresh (never while the reader/player is open).
  await listen("update-progress", (p) => {
    // The command-bar update modal and the Settings→About banner use the
    // same progress element ids, and both can exist in the DOM at once
    // (hidden views stay mounted): prefer the open modal's elements so
    // progress lands where the user is looking.
    const modal = $("#modal-backdrop");
    const scope = (sel) => (modal ? $(sel, modal) : null) || $(sel);
    const wrap = scope("#updates-prog-wrap"), bar = scope("#updates-prog"), txt = scope("#updates-prog-text"), btn = scope("#updates-install");
    if (!wrap || !bar || !p) return;
    wrap.style.display = "";
    const total = Number(p.total) || 0, done = Number(p.downloaded) || 0;
    const frac = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
    bar.style.width = `${frac}%`;
    const mb = (n) => `${(n / 1048576).toFixed(1)} MB`;
    if (p.phase === "installing") {
      if (txt) txt.textContent = "Installing\u2026";
      if (btn) btn.textContent = "Installing\u2026";
    } else {
      if (txt) txt.textContent = total > 0 ? `Downloading\u2026 ${mb(done)} / ${mb(total)} (${frac}%)` : "Downloading\u2026";
      if (btn) btn.textContent = total > 0 ? `Downloading\u2026 ${frac}%` : "Downloading\u2026";
    }
  });
  await listen("episodes-updated", (p) => {
    if (S.manga && !S.reader && p && S.manga.id === p.mangaId) refreshChapters();
  });
  await listen("import-progress", (p) => {
    S.importing = true;
    S.importProgress = p;
    updateImportProgressUi();
    const el = $("#set-import-progress");
    if (el && p) el.innerHTML = `<span class="spinner"></span> ${p.done}/${p.total} ${esc(p.label || "")}`;
  });
  await listen("tracker-pushed", (p) => {
    if (p && !p.error) toast(`${p.service} updated: chapter ${p.chaptersRead}`);
    else if (p?.error) toast(`Tracker update failed: ${p.error}`, { err: true });
  });
  await bootP;
  const settings = await invoke("get_settings").catch(() => null);
  if (settings) {
    if (settings.keybinds) {
      try { keybinds = sanitizeKeybinds(typeof settings.keybinds === "string" ? JSON.parse(settings.keybinds) : settings.keybinds); }
      catch { keybinds = JSON.parse(JSON.stringify(DEFAULT_KEYBINDS)); }
      updateKeybindTitles();
    }
    S.settings = settings;
    if (typeof settings.pinnedSources === "string") {
      S.pinnedSources = new Set(settings.pinnedSources.split(",").map((x) => x.trim()).filter(Boolean));
    }
    S.onlyPinnedSearch = !!settings.onlyPinnedSearch;
    S.sourcesHideInLibrary = !!settings.sourcesHideInLibrary;
    S.customColors = parseCustomColorsSetting(settings.customColors);
    if (settings.defaultThemeMode === "light" || settings.defaultThemeMode === "dark") S.defaultThemeMode = settings.defaultThemeMode;
    if (settings.theme === "dark" || settings.theme === "light") S.defaultThemeMode = settings.theme;
    if (settings.customSchemePresets !== undefined) S.settings.customSchemePresets = settings.customSchemePresets;
    settleChapterSorts(settings.chapterSorts);
    applyTheme(settings.theme || "default");
    // Belt and braces: also honour the sort remembered via get_settings.
    if (settings.librarySort && !S._sortRestored) {
      if (SORTS.some(([k]) => k === settings.librarySort)) {
        S.sort = settings.librarySort;
        S.sortAsc = settings.librarySortAscending !== false;
      }
    }
    if (settings.checkUpdatesOnStart) {
      invoke("check_for_updates").then((rel) => {
        if (rel) { S.updateAvailable = rel; toast(`TachiPi ${rel.version} is available — see Settings → About`); }
      }).catch(() => {});
    }
  }
}
// Broken cover/page images (e.g. offline) → swap in a placeholder glyph.
document.addEventListener("error", (e) => {
  const t = e.target;
  if (t && t.tagName === "IMG" && !t.dataset.fallback) {
    t.dataset.fallback = "1";
    t.classList.add("cover-broken");
    t.removeAttribute("src");
    const wrap = t.parentElement;
    if (wrap && !wrap.querySelector(".cover-fallback")) {
      const fb = document.createElement("div");
      fb.className = "cover-fallback";
      fb.innerHTML = bookPlaceholder("ic ic-faint");
      wrap.appendChild(fb);
    }
  }
}, true);

document.addEventListener("DOMContentLoaded", () => {
  // Show a visible loading state immediately: without it, a hung boot
  // command (e.g. the app_meta DB deadlock — black window on startup)
  // left a silent black screen with no hint anything was wrong.
  const bootHost = $("#view-library");
  if (bootHost) {
    bootHost.innerHTML = `<div class="loading-block" id="boot-loading"><span class="spinner lg"></span><span>Starting TachiPi…</span></div>`;
    showView("library");
  }
  let booted = false;
  const watchdog = setTimeout(() => {
    if (booted) return;
    const host = $("#view-library");
    if (host) host.innerHTML = `<div class="empty"><div class="big">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><h3>Still starting…</h3><p>The app backend did not respond. Please restart TachiPi.</p></div>`;
    const pill = $("#server-pill");
    if (pill) pill.innerHTML = `<span class="server-dot failed"></span><span class="side-foot-text">Startup hung</span>`;
  }, 15000);
  boot().then(() => {
    booted = true;
    clearTimeout(watchdog);
    $("#boot-loading")?.remove();
  }).catch((e) => {
    booted = true;
    clearTimeout(watchdog);
    console.error(e);
    const host = $("#view-library");
    if (host) host.innerHTML = `<div class="empty"><div class="big">${icon("errorOutline", { outline: true, cls: "ic ic-hero" })}</div><h3>Startup error</h3><p>${esc(e)}</p></div>`;
    const pill = $("#server-pill");
    if (pill) pill.innerHTML = `<span class="server-dot failed"></span><span class="side-foot-text">Startup error</span>`;
    showView("library");
  });
});
