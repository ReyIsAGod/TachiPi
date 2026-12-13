<p align="center">
  <img src="src-tauri/icons/app-icon.png" alt="TachiPi icon" width="128" />
</p>

# TachiPi

[![Latest release](https://img.shields.io/github/v/release/ReyIsAGod/TachiPi)](https://github.com/ReyIsAGod/TachiPi/releases/latest)
[![License: MPL 2.0](https://img.shields.io/badge/License-MPL%202.0-brightgreen.svg)](LICENSE)
[![CI](https://github.com/ReyIsAGod/TachiPi/actions/workflows/ci.yml/badge.svg)](https://github.com/ReyIsAGod/TachiPi/actions/workflows/ci.yml)

A native desktop manga, light-novel and anime reader written in Rust for **Windows, Linux and macOS**, modelled on [TachiyomiJ2K](https://github.com/Jays2Kings/tachiyomiJ2K). UI: Tauri 2 (web frontend in `ui/` — vanilla HTML/CSS/JS, no bundler) over the same Rust core. Storage: SQLite. The sidebar is **collapsible** (expanded ↔ icon rail; toggle button or `Ctrl+B`, remembered across restarts).

## Download

Grab the latest installers from the [**v3.14.0 release**](https://github.com/ReyIsAGod/TachiPi/releases/tag/v3.14.0) (or the [releases page](https://github.com/ReyIsAGod/TachiPi/releases) for all versions):

- **Windows x64:** `TachiPi-3.14.0-windows-x64-setup.exe` (installer, with the optional first-launch Suwayomi setup) or the portable `TachiPi-3.14.0-windows-x64.zip`
- **Linux x64:** `TachiPi-3.14.0-linux-x64.deb` or the portable `TachiPi-3.14.0-linux-x64.tar.gz`
- **macOS:** `TachiPi-3.14.0-macos-arm64.dmg` (Apple silicon) or `TachiPi-3.14.0-macos-x64.dmg` (Intel) — drag `TachiPi.app` to `/Applications` (the `.tar.gz` archives contain the same app, ad-hoc signed but not notarized)

> **Platform support note:** the app builds and runs on all three platforms. Embedded anime playback (mpv) and episode-download transcoding (ffmpeg) currently ship a pinned player bundle for **Windows x64 only**; on Linux/macOS those two features report “not available on this platform” while everything else (library, reader, chapters, light novels, extensions, sync, backups) works as normal.

Builds are unsigned (macOS builds are ad-hoc signed): Windows SmartScreen will warn — use “More info → Run anyway”. On macOS, Gatekeeper may require right-click → Open the first time, or remove quarantine manually:

```
xattr -dr com.apple.quarantine /Applications/TachiPi.app
```

On Linux, the portable tarball needs WebKitGTK 4.1 (`libwebkit2gtk-4.1-0`) at runtime; the `.deb` declares it.

## Features

- **Library** – cover grid, unread badges (raised above the cover's top-right corner), a **field search** (title by default, or author/tags via the dropdown at the right of the search box), TachiyomiJ2K sorting (Title / Last read / Latest chapter / Unread / Total chapters / Date added / Date fetched, each ascending or descending and remembered, plus **Drag \& drop** manual ordering — drag covers in the Library grid to set your own order, saved per series), a pill-shaped **Unread only** toggle, an "Update library" button, a circular **continue-reading** button on covers with unread chapters (borderless, filled with the theme background), and **categories** (shelves): filter by shelf via the shelf **dropdown** (the built-in shelf is "Default comics"), and manage shelves (create / rename / reorder / delete) from Settings → **Advanced**, or any series page. Deleting a shelf moves its series back to "Default comics" — nothing leaves the library.
- **History** – recently read series.
- **Manga page** – details, add/remove from library, category picker, a sticky Back button that stays visible while scrolling, chapter list, read/unread marks, chapter **bookmarks** (🔖 toggle per chapter, plus a pill-shaped "Bookmarked only" filter), Resume button, **Migrate…** (move the series to another source, carrying library membership, category, read progress, bookmarks, reader settings and tracker links over), clickable authors/tags (search the library, or run the regular all-source Global Search).
- **Reader** – paged with two pages side by side shown as one seamless spread (LTR/RTL; one page per turn; wide double-page spreads are shown alone; click zones + arrow keys/space) and webtoon (continuous scroll) modes, prefetching, per-page progress saved, auto-advance to next/previous chapter. The toolbar keeps Back at the left and centres Previous chapter | “Title — Chapter · page” | Next chapter; in RTL the chapter arrows mirror (left = next chapter). Press **B** (or the toolbar button) to bookmark the current chapter.
- **Downloads** – per-chapter, bulk (next 1/5/10 unread, all unread, all) and queue screen with progress, pause/resume, cancel, retry. Downloaded chapters read offline. **Auto-download**: enable it in Settings → Downloads; during "Update library", chapters first seen since the last update are queued for every library series — exclude a series by unchecking Auto-download on its page. Turning it on never downloads the existing backlog (optional "unread only").
- **Browse** – Sources (Popular / Latest / Search, paginated; series already in your library carry an "✓ In library" badge on their cover), **global search** across every installed source at once, and Extensions (install / update / uninstall), plus **extension repository management** right there (list / add by URL / remove / refresh) — the same widget also lives in Settings.
- **Recents** – grouped cover-card grid: new chapters since the last library update, continue-reading, and recently added series. Each card shows its chapter and date directly below its cover/title.
- **Stats** – library totals (series, chapters read/total, unread, bookmarks, downloaded chapters on disk, categories, tracker links).
- **Sidebar** – the main entries lead the list; **Settings** and the **theme toggle** are icons-only buttons pinned to the bottom (expanded: theme left, Settings right; collapsed rail: theme above Settings), with the extension-server status ("Extensions ready"…) below them. Settings → **Sidebar** reorders the sidebar entries by **drag \& drop** (grip handle on the left) and shows/hides each one (Settings always stays, so hidden entries can be re-enabled); the choice is remembered across restarts.
- **Hidden** – a locked section that behaves exactly like the Library (field search, shelf dropdown, Unread-only pill, continue-reading) — the only difference is the lock. It has **no sidebar entry**: type `/hidden` in the Library search, or triple-click the "TachiPi" name in the titlebar, to open it. On any series page, 🙈 **Hide** moves a series there, out of the Library, History and Browse (hiding is flag-only — download folders, paths and filenames never change). Opening **Hidden** asks for the PIN/passphrase you set there (salted + hashed; change/remove it in Settings → Hidden section); closing the app locks it again. There is no PIN recovery — if you forget it, hidden series stay hidden, so choose something you'll remember. Unhide from the series page inside the section.
- **Trackers** – Settings holds an AniList, MyAnimeList and/or Kitsu access token (created at the service's developer settings; the app never sees your password), with a one-click token check that shows the connected username. Linked series report reading progress to the service automatically — never lowering the remote count.
- **Appearance \& scheduling** – Settings → **Appearance**: a single built-in **Default** scheme (light/dark owned solely by the sidebar theme toggle, which only appears in Default and remembers your last choice) or a flat-colour **custom scheme** with Hex/RGB/HSL fields labelled above the boxes, a Reset to defaults, and named colour presets you can save, apply and delete; the app opens with Default unless you explicitly pick Custom. Automatic library updates run on an interval (1h/6h/12h/24h while the app is open); the optional daily app-update check on startup lives in Settings → **Updates**. Settings → **Advanced** holds maintenance actions: Import downloaded, Refresh metadata \& covers, Manage shelves, and the cover cache. Removing a series from its page offers **Remove…** (keep files, with Undo) or delete its downloads too.
- **Sync** – Settings → Sync with other devices runs a built-in Syncthing engine in the background (downloaded once, \~15 MB, like Suwayomi; nothing to install by hand). Scan the QR code with the Syncthing app on Android (or paste device IDs), pick what to share — **whole library**, **one extension** (e.g. Weeb Central), or **specific series** — and TachiPi syncs library membership, read progress, bookmarks and which chapters are downloaded (last change wins). Chapter files stay on each device unless you opt in. See “Syncing with Android”.
- **Backup** – Settings → Backup exports the whole library (series, chapters with progress, categories, reader settings, tracker links, settings and the cover cache) to one `.zip`, and restores it elsewhere. Downloaded chapter files are not included (sync the downloads folder separately). Restore matches existing series instead of duplicating, and never downgrades read progress. Backup files contain tracker tokens — keep them private.
- **Updates** – Settings → **Updates** shows the running version, lets you check for app updates on startup (daily, GitHub), and **Check for updates** asks GitHub for the newest release and shows it (with notes and download link) when one exists.
- **Keybinds** – Settings → **Keybinds** lists every shortcut with a sensible default (Ctrl+F search, Ctrl+B sidebar, `1`–`6` tab switching, ←/→ page turns, `B` bookmark, Ctrl+L add-to-library, Ctrl+H hide/unhide). Click a binding and press a new key to remap it; bindings that are already used by another action — or reserved combinations such as Ctrl+W — are rejected. Clear unbinds (reader chapter keys then fall back to automatic advance at the chapter edge) and Reset restores all defaults. Remaps are remembered across restarts.

## Per-series reader settings

Mode (paged/webtoon), right-to-left and two-page are remembered per series as soon as you change them in the reader; a **Reset** button returns the series to the defaults set in Settings.

## Downloads and syncing with Android

Files are stored exactly like TachiyomiJ2K:

```
<downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>/001.jpg
<downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>.cbz   (optional)
```

Illegal characters become `_`, pages are numbered `001, 002, …`, a `.nomedia` file is created in the root, and unfinished chapters live in a `*_tmp` folder (an interrupted download resumes). Chapters already present in the folder (downloaded on Android, or as .cbz) are detected and readable. Series that already have downloaded chapters are added to the library automatically on startup (and when you change the downloads folder, or press **Import downloaded** in Settings → Advanced) — known series are favourited, and unknown ones are looked up on the same extension (resolved from the `<Source name (LANG)>` folder) by exact title and added if found. The import shows a progress bar while it runs. Chapters still downloading (`*_tmp`) don't count. On Windows with OneDrive-redirected Documents, the default folder also probes the OneDrive location. **Built-in sync (recommended):** Settings → **Sync with other devices** → turn on “Run the built-in sync engine”. TachiPi downloads a pinned Syncthing release (\~15 MB, once) and runs it hidden in the background (GUI/API on 127.0.0.1:8385 only — deliberately not Syncthing's usual 8384, which a user-run instance may already own). It starts/stops with the app when enabled. Sync is **metadata-first**: a small `tachipi-sync.json` in its own Syncthing folder (`tachipi-sync`) carries **which series are in your library, how many chapters you've read, which chapters are bookmarked, and which chapters are downloaded on each device** — every field timestamped, merged last-write-wins (a chapter downloaded or deleted most recently wins on every device). Chapter *files* do not travel by default; turn on “Also sync downloaded chapter files” to share them too (restricted by a generated `.stignore` to in-scope series only).

**What gets shared** is your choice under **Share**:

- **Whole library** – every library series (hidden series are never shared).
- **One extension** – only series from one source you pick (e.g. Weeb Central).
- **Specific series** – only the series you tick.

To pair: in the Syncthing app on Android, **Add remote device → scan the QR code** shown in Settings (or paste this computer's device ID), then accept folder `tachipi-sync` there. Or paste the Android device's ID into **Add device** here. The section shows each device's connection and whether sync data / chapter files are being shared.

Prefer your own sync tool for the files? It still works — leave the built-in engine off and point your tool at this folder and your Android downloads folder. Android only recognises a chapter if the series title, the source name/language and the chapter name match.

The managed engine lives in `src/sync.rs` (same pattern as `src/server.rs`; the scoped document/merge logic is in `src/syncdoc.rs`): its binary in `<app data>/TachiPi/syncthing-bin`, its identity/config in `<app data>/TachiPi/syncthing-home`, its sync data in `<app data>/TachiPi/sync-meta`, log in `<app data>/TachiPi/syncthing.log`. The Windows installer can also opt you in up front (“Enable built-in device sync on first launch”, off by default); TachiPi consumes that marker once at startup.

## Extensions

Tachiyomi extensions are Android APKs (Kotlin on ART) and cannot be loaded by a native Rust binary. This app mirrors Tachiyomi's `CatalogueSource` API as a Rust `Source` trait with two backends:

1. `source/mangadex.rs` – a built-in native source (works with no setup).
2. `source/suwayomi.rs` – a GraphQL client for [Suwayomi-Server](https://github.com/Suwayomi/Suwayomi-Server), which runs real Tachiyomi/Mihon extensions on a desktop JVM. `source/aniyomi.rs` is the matching client for the fork's anime GraphQL (`AnimeSource` APKs: hosters → videos).

**The app manages Suwayomi for you** (`src/server.rs`): Browse → "Download and set up extensions" downloads the pinned release (with its own Java runtime, \~330 MB, once), starts it hidden in the background bound to 127.0.0.1, and stops it when you close the app. The managed default is the **TachiPi fork** ([`ReyIsAGod/Suwayomi-Server`](https://github.com/ReyIsAGod/Suwayomi-Server), upstream `v2.4.2373` + Aniyomi anime host), SHA-256 pinned per platform and verified before unpacking; existing installs upgrade in place (data dir untouched) when the pin changes. The **Keiyoushi** extension repository is configured by default (added automatically on first start; remove it under Browse → Extensions → Extension repositories if you don't want it — it returns on the next launch). Add more by index URL under Browse → Extensions → Extension repositories (or Settings → Extension server); repositories you add are remembered and persist across restarts. Data lives in `<app data>/TachiPi/suwayomi-data`, the log in `<app data>/TachiPi/suwayomi.log`. The installers can also opt you in up front ("Set up Suwayomi-Server on first launch"); TachiPi consumes that marker once at startup and runs the same download. Prefer your own server? Settings → Extension server → "My own Suwayomi server" and enter its URL — upstream Suwayomi-Server still works for manga/comics, but only an anime-capable server (the fork) can run Aniyomi anime APKs; without one they are listed with the "needs server" badge. Anime repositories (Settings → Extension servers) seed a plug-and-play catalog: the official Aniyomi index plus verified community indexes, present but only ticked rows serve extensions — install/uninstall route through the managed server, which downloads and registers the APK itself. The native Jellyfin anime source is unchanged and needs no server.

Adding another native source = implement `Source` and register it in `App::source`.

## Build

Requires Rust + Node.js 20+ (for the Tauri CLI). Platform prerequisites: WebView2 (Windows); `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`, `libssl-dev` and `patchelf` (Linux); the Xcode command-line tools (macOS).

```
npm install               # once: installs the Tauri CLI
npm run tauri dev         # dev mode (hot reloads the web UI)
npm run tauri build       # release installers/bundles
# or plain cargo (no bundling):
cargo build --release --manifest-path src-tauri/Cargo.toml
```

Data lives in the OS data dir under `TachiPi/library.db` (unchanged from the egui build — existing libraries, covers and downloads carry over).

## Releases

The current release is **v3.14.0**. To cut a new one, either open **Actions → Release → Run workflow** and pick a bump (patch/minor) or type an explicit version — it bumps `Cargo.toml` + `Cargo.lock`, commits, tags `vX.Y.Z`, then builds on native Windows, Linux and macOS runners (each leg runs `cargo test` and verifies the built binary before packaging) and publishes everything on one GitHub Release. Major releases are cut by bumping the version files directly (`src-tauri/Cargo.toml`, lockfiles, `tauri.conf.json`, `package.json`) and pushing a matching `vX.Y.Z` tag — the workflow verifies the tag matches `Cargo.toml`:

- **Windows:** `TachiPi-<version>-windows-x64-setup.exe` (Inno Setup; optional “Set up Suwayomi-Server on first launch” component) and the portable `TachiPi-<version>-windows-x64.zip`.
- **Linux:** `TachiPi-<version>-linux-x64.deb` and the portable `TachiPi-<version>-linux-x64.tar.gz`.
- **macOS:** `TachiPi-<version>-macos-arm64.dmg` and `TachiPi-<version>-macos-x64.dmg` (ad-hoc signed app bundles; notarization is not performed).

Choosing the installer’s Suwayomi option only drops a one-shot marker; TachiPi then downloads Suwayomi-Server (\~330 MB) itself on first launch — the same download is always available later in Settings → Extension server. The Windows installer's optional “Enable built-in device sync on first launch” task works the same way (Settings → Sync with other devices afterwards). Unsigned builds: Windows SmartScreen will warn; use “More info → Run anyway”. Pushing a `v*` tag manually also works — the workflow verifies the tag matches `Cargo.toml` first (which holds a single `version = "..."` line, bumped by the automation).

## Tests

```
cargo test --manifest-path src-tauri/Cargo.toml
node --experimental-websocket tools/smoke-ui.cjs   # headless UI smoke test (system Edge via CDP)
tools/live_test.sh     # optional: real Suwayomi tests (download ~330 MB, need network)
```

The Rust build is expected to be warning-free (`cargo check --all-targets`).
A dead-code audit removed the unused sync/store helpers (`chapter_rel`,
`ScopeInfo`, `canonical_manga_id_from_canon`, `stores_to_remove`), the
unreachable `get_server_status`/`get_sync_status` and tracker
search/link/unlink commands (the UI uses `app_meta` + status events, and
`tracker_whoami` for token checks), and the now-unused tracker `search`
helper. Please keep it that way — if the compiler warns, the code is dead.

## License

TachiPi is open source under the [Mozilla Public License 2.0 (MPL-2.0)](LICENSE). Modifications to MPL-covered files must stay under the MPL-2.0 and keep the license notice, while your own larger works may use other terms.

This applies to TachiPi's own code and assets. Third-party components keep their own licenses (e.g. the Tachiyomi/Mihon extensions and the extension server downloaded at runtime, and the Rust/npm dependencies in Cargo.lock / package-lock.json).
