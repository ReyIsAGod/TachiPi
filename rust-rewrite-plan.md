# TachiPi: staged, performance-first rewrite to a Rust UI

## 1. Summary

- **Goal:** the same UI and behaviour, no Tauri, and screens that appear immediately.
- **Framework:** Dioxus Native (Blitz) on winit with the Vello renderer, adopted only if it meets the speed targets in Stage 0. Fallback: iced.
- **Delivery:** screen by screen. The app stays usable and releasable after every stage.
- **Speed:** a new UI toolkit alone will not do it. Some of the slowness is in the Rust backend and would survive a UI rewrite unchanged.

## 2. The app today

| Piece | Size | Fate |
| --- | --- | --- |
| `ui/app.js` | 6,000 lines, about 209 `invoke` calls | Port screen by screen |
| `ui/styles.css`, `ui/index.html` | 780 + 69 lines | Port CSS; HTML becomes the root component |
| `commands.rs` | 3,939 lines, 129 commands | Keep logic, remove Tauri wrapper |
| `player.rs` | 2,445 lines | Keep; change how it gets the window handle |
| Other core modules | db, downloads, sync, sources and more | Keep, with the fixes in section 3 |
| `tools/smoke-ui.cjs` | 1,001 lines | Replace with Rust tests |

One cleanup: the player installer also downloads the latest `thumbfast.lua` from GitHub, unpinned. `ensure_scripts` then overwrites it with the bundled copy at playback, so the download does nothing useful. Drop it.

## 3. Why screens are slow, and the fix for each

### 3.1 Series page with many downloads (the One Piece item in `Todo.md`)

`get_manga` calls `chapter_dtos`, which for **every downloaded chapter**:

1. Lists the whole series folder again (`find_chapter`).
2. Lists that chapter’s folder, or opens its `.cbz`, to count pages (`local_pages`).
3. Searches the download queue from the start.

It holds the single database lock throughout, so other commands wait too. Opening the page then runs `get_manga` a second time after the background refresh.

The folder scan alone, measured on Linux with warm cache and 18 empty pages per chapter:

| Downloaded chapters | Current method | One listing, no page count |
| --- | --- | --- |
| 100 | 3.3 ms | 0.04 ms |
| 500 | 68 ms | 0.2 ms |
| 1,100 | 342 ms | 0.5 ms |

Time grows with the square of the chapter count. This excludes `.cbz` reading, the database and drawing the rows. Windows with antivirus scanning is likely slower, but I have not measured it.

**Fix:** store download state, path and page count in the database. Update them on download, delete and import, and reconcile in the background. Index the queue by chapter ID. Never hold the database lock during file access.

**Also check:** `chapter_dtos` calls `manga_dl_dir` while holding that lock. If the source is not yet in the live list, `source_info` tries to lock again, which its own comment says deadlocks. Found by reading; not reproduced.

### 3.2 Other causes

| Cause | Where | Design in the rewrite |
| --- | --- | --- |
| Screens wait for all data before drawing | Settings waits for settings, stores and both repository lists | Draw from local data first; fill network results in later |
| One database lock serialises everything | `state.db()` | Separate read connections (WAL is already on); short write lock |
| Library runs several subqueries per series, and shelf counts load the library again | `db.library`, `lib_items`, `get_categories` | One grouped query; one snapshot for cards and counts |
| Every row and card is built at once | Chapter list, library, lists | Virtualise: build only what is visible |
| Whole views are rebuilt on changes | `render*` functions | Fine-grained signals; a download tick redraws one row |
| Cover files are served at source size | `serve_image_path` | Cached thumbnails at card size, decoded off the UI thread |

These fixes live in the shared Rust core, so they are made once, in Stage 1.

## 4. Speed targets

Proposed; adjust to taste. Measure on your slowest real machine, with your real library, in release builds.

| Action | Target |
| --- | --- |
| Switch screens (content visible) | under 100 ms |
| Open a series with 1,100 downloaded chapters | under 100 ms |
| Library of 1,000 series, first draw | under 150 ms |
| Scrolling | 95% of frames under 16.7 ms |
| Turn to a preloaded page | under 16 ms |
| Cold start to usable Library | no slower than today |
| Any click | visible response on the next frame |

Before porting, record the same timings in the current app as the baseline. Each stage ships only if its screens meet the targets.

## 5. Framework

**Dioxus Native (Blitz)** renders HTML and CSS in Rust with no webview or JavaScript. Most of `styles.css` and the markup structure carry over, and the novel reader can display its sanitised HTML directly.

**It is not yet proven for this.** It is alpha/beta software (`dioxus-native` `0.8.0-alpha.4`, 27 November 2026). I found no published test of its speed with long lists. A [third-party Windows benchmark](https://github.com/kkRelation/rust-ui-benchmark-windows) of a small two-window app put its memory use at about 190 MB, among the highest tested.

So Stage 0 builds the two heaviest screens in Blitz, checks them against section 4, and does the same in **iced** if Blitz misses. iced is all Rust and more established, but every style and the novel HTML view would be hand-built.

Not chosen: Dioxus Desktop (still a webview), Slint (separate UI language), egui and GPUI (styling rebuilt by hand, no HTML view), Freya (renders through C++ Skia).

**External pieces that stay:** mpv and its Lua scripts, ffmpeg, SQLite, Syncthing, the Node light-novel host and Suwayomi (Java).

### Known Blitz gaps

From its [CSS](https://blitz.is/status/css), [element](https://blitz.is/status/elements) and [event](https://blitz.is/status/events) status pages.

| Gap | Workaround |
| --- | --- |
| No `overflow: auto` | `overflow: scroll` |
| `position: sticky` in progress | Keep headers outside the scroll area |
| No CSS styling of SVG `fill`/`stroke` | `Icon` component writes theme colours into the SVG |
| No in-page drag and drop | Build on pointer events |
| `text-overflow` in progress, no `line-clamp` | Clip or truncate in Rust |
| No `<select>`, password or colour inputs; range and number not listed | Custom controls |
| No `change`, `load` or `error` events | Commit on blur/Enter; detect image size and failure in Rust |
| No clipboard or IME composition events | Test early; `arboard` for copying |
| No `appearance`, `accent-color`, `-webkit-text-fill-color` | Draw controls; gold text as SVG |
| Tooltips not listed | `Tooltip` component |

## 6. Staged migration

### How the app stays usable

From Stage 1 a **Rust window replaces Tauri**. Screens not yet ported run the existing `ui/` files in a child webview inside that window, using `wry`. As each screen is ported, Rust draws it natively and hides the webview.

This webview is **temporary scaffolding** and is deleted in the last stage. `wry` supports [child webviews](https://docs.rs/wry) on Windows, macOS and Linux under X11.

Rules while both exist:

- **One router, in Rust.** It tells the webview which unported screen to show; the webview asks Rust to open native ones.
- **One core.** A small `window.__TAURI__` shim sends old `invoke` calls to the same Rust functions native screens use, and passes events back.
- **One owner of the content area.** Menus, modals and toasts belong to whichever side is showing, because neither can draw over the other.
- **Shared keybinds and theme.** Both sides forward shortcuts to the router and apply the same tokens.
- **No double work.** Once a screen is native, delete its JavaScript.
- **Player offset.** While the player is still in the webview, add the webview’s position when placing the mpv window.

Linux needs extra care: GTK events must be pumped beside winit, and X11 or XWayland is required while the webview exists. The app already prefers X11 for mpv embedding, but the `TACHIPI_DISABLE_X11_EMBED` Wayland option cannot work until the final stage.

### Stages

| Stage | Work | What users get | Weeks |
| --- | --- | --- | --- |
| 0 | Spike and baseline timings (not shipped) | Go/no-go decision | 2 |
| 1 | Core split, Tauri removed, Rust window + webview, IPC shim, backend fixes from section 3 | Same UI, much faster data loading | 3–4 |
| 2 | Theme, shared components, titlebar, sidebar, Library, shelves | Native main screen | 3 |
| 3 | Series page, chapter list, migration and author/tag modals | Long series open quickly | 2 |
| 4 | Browse, source listings, global search, Extensions | Lazy groups with loading states | 2 |
| 5 | Recents, Downloads, Stats | Smooth download updates | 1–2 |
| 6 | Settings, Hidden, remaining modals | Settings draws immediately | 2 |
| 7 | Paged, webtoon and novel readers | Native reading | 2–3 |
| 8 | Anime player | Native controls | 2 |
| 9 | Remove `wry` and `ui/`, packaging, parity pass | Pure Rust UI | 1–2 |

About **20–24 weeks** for one developer who knows Rust. This is a rough estimate, longer than a single big rewrite because of the bridge.

Stages 2–8 can be reordered. This order puts the screens you browse most first and the hardest native-window work last.

### Stage 0 gates

1. Library (1,000 covers) and series page (1,100 chapters) meet section 4.
2. The real CSS looks right in dark, light and custom themes.
3. A child webview and native surface coexist: resize, focus, keyboard, high DPI.
4. mpv plays in a child window with no flicker, including the popup cutout, on Windows and Linux X11.
5. A 100-page webtoon scrolls smoothly, including very tall pages.
6. Japanese and Chinese IME input, selection and paste work.
7. Sanitised novel HTML renders; scroll position can be read and set.
8. Frameless window: drag, edge resize, maximise, fullscreen.

## 7. Architecture

```
crates/tachipi-core/     db, models, sources, downloads, sync, player, state
  src/api/               former commands.rs, split by area
crates/tachipi-app/
  src/shell/             window, router, platform code
  src/bridge/            temporary webview + IPC shim (deleted in Stage 9)
  src/store/             signals
  src/ui/components/     shared widgets
  src/ui/views/          one module per screen
  assets/                styles.css, icons
```

- Tauri commands become plain functions returning model structs.
- `AppHandle::emit` becomes a Rust broadcast channel carrying the nine current events.
- The UI thread never does database, file, network or image-decode work.
- Keep the data folder, settings keys and keybind format, so users can roll back. Schema changes are additive only.

## 8. Screen-by-screen notes

**Window and titlebar (Stage 1–2).** 1280×820, minimum 900×600, maximised, undecorated. Recreate drag, double-click maximise and edge resizing. Stop sync, the LN server and mpv on close.

**Theme (2).** Port the colour maths and token derivation as tested functions.

**Components (2).** Icon, buttons, checkbox, pill toggle, dropdown, search box, fields, slider, modal, toast, spinner-only loading block, tooltip, colour picker, sortable list.

**Sidebar and keyboard (2).** Collapse, custom order, status pill. Keys `1`–`5` switch tabs, `/` searches, `Ctrl+B` toggles the sidebar; Cmd stands in for Ctrl on macOS. Keep rebinding rules and reserved combinations.

**Library (2).** Kind pills, shelves, field search, `/hidden`, all sorts with tie-breaks, unread filter, drag ordering, continue-reading button. Virtualised rows.

**Series page (3).** Draw from the database at once, then merge refresh results without rebuilding the page. Virtualised chapters with read, bookmark, download state, page count and duration. Note: episode duration is only known after opening an episode, which is an open `Todo.md` item, not solved by the port.

**Browse and Extensions (4).** Sources and Extensions with separate remembered scroll positions, whole-row click, pinning, language filter, paging, grouped global search. Each extension group loads on first open with its own loading state; repository fetches stay concurrent.

**Recents, Downloads, Stats (5).** Four Recents groups including Recently read, with per-card dismiss. Download rows open their series; rows are keyed by job ID.

**Settings and Hidden (6).** Sections: Sidebar, Extension server, Browse, Sync, Downloads, Hidden, Appearance, Reader/Player (including novel font size, line height, width), Keybinds, Advanced, About/updates. Updating one repository list must not reset scroll or focus. Settings search needs keyword lists. Hidden reuses Library components.

**Paged and webtoon reader (7).** Two-page spreads, RTL mirroring, click zones, preload, progress, bookmarks, fullscreen. Webtoon mounts only nearby pages, reserves their height and tiles oversized images.

**Novel reader (7).** Keep the sanitiser allow-list. Open links externally. Save position as today.

**Player (8).** Keep the JSON IPC and Lua scripts. Get the HWND or X11 window ID from winit. Keep Windows region and X11 shape cutouts, and the macOS standalone window that follows the app. Keep controls, server fallback, OP/ED skip, resume and fullscreen bar.

## 9. Proving each stage

- Compare screenshots with v3.14.1 at 1280×820 and 900×600, in three themes.
- Run the section 4 timings and record them in the release notes.
- Unit-test sorting, spreads, colour tokens, keybinds and video selection.
- Turn each `README.md` feature into a checklist item for Windows, Linux and macOS.
- Keep `smoke-ui.cjs` running against webview screens on Windows until Rust tests replace each one.
- Keep the previous release downloadable for rollback.

## 10. Packaging and risks

The release workflow already uses plain `cargo build`. Replace `tauri_build` with a Windows icon and manifest step, update version bumping (`tauri.conf.json`, `package.json`) and paths, and keep WebKitGTK as a Linux dependency until Stage 9.

| Risk | Response |
| --- | --- |
| Blitz misses speed targets | Decide in Stage 0, before porting |
| Webview and native surface conflict | Stage 0 gates 3 and 4 |
| Alpha dependencies break | Pin versions; keep core independent of the UI |
| CJK input incomplete | Blocker; test in Stage 0 |
| Features added to old screens during the port | Add new features to native screens only, where possible |
| GPU-less or remote-desktop machines | Test a CPU rendering fallback before Stage 2 ships |
