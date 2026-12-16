<p align="center"><img src="src-tauri/icons/app-icon.png" alt="TachiPi icon" width="128" height="128"></p>

# TachiPi

[Latest release](https://github.com/ReyIsAGod/TachiPi/releases/latest) [License: MPL 2.0](LICENSE) [CI](https://github.com/ReyIsAGod/TachiPi/actions/workflows/ci.yml)

A native desktop manga, light-novel reader and anime player written in Rust for **Windows, Linux and macOS**, modelled on [TachiyomiJ2K](https://github.com/Jays2Kings/tachiyomiJ2K). UI: Tauri 2 (web frontend in `ui/` — vanilla HTML/CSS/JS, no bundler) over the same Rust core. Storage: SQLite.

## Download

Grab the latest installers from the [**latest release**](https://github.com/ReyIsAGod/TachiPi/releases/latest) (v3.14.12 at the time of writing; see the [releases page](https://github.com/ReyIsAGod/TachiPi/releases) for all versions):

- **Windows x64:** `TachiPi-3.14.12-windows-x64-setup.exe` (installer, with the optional first-launch Suwayomi setup) or the portable `TachiPi-3.14.12-windows-x64.zip`
- **Linux:** `TachiPi-3.14.12-linux-x64.deb` / `TachiPi-3.14.12-linux-arm64.deb` (and the portable `.tar.gz` archives)
- **macOS:** `TachiPi-3.14.12-macos-arm64.dmg` (Apple silicon) or `TachiPi-3.14.12-macos-x64.dmg` (Intel) — drag `TachiPi.app` to `/Applications` (the `.tar.gz` archives contain the same app, ad-hoc signed but not notarized)

> **Platform support note:** the app builds and runs on all three platforms, and anime playback works everywhere. Windows downloads a pinned mpv + ffmpeg bundle in-app and embeds mpv in a child window (a system mpv/ffmpeg on `PATH` is also detected as a fallback). macOS plays through AVPlayer and Linux through GStreamer — the system media engines behind the webview's `<video>` element, so there is no player download on those platforms and the video is ordinary DOM (identical HTML chrome, no native controls, works the same on Wayland and X11); their in-app Install button fetches the pinned ffmpeg used for thumbnails and episode downloads. Managed downloads (Suwayomi, Syncthing, Node, ffmpeg) are SHA-256-pinned and verified on every platform.

Builds are unsigned (macOS builds are ad-hoc signed): Windows SmartScreen will warn — use “More info → Run anyway”. On macOS, Gatekeeper may require right-click → Open the first time, or remove quarantine manually:

```
xattr -dr com.apple.quarantine /Applications/TachiPi.app
```

On Linux, the portable tarball needs WebKitGTK 4.1 (`libwebkit2gtk-4.1-0`) at runtime; the `.deb` declares it.

## Features

- **Library** – cover grid, unread badges, a **field search**, sorting (Title / Last read / Latest chapter / Unread / Total chapters / Date added / Date fetched, each ascending or descending, plus **Drag \& drop** manual ordering — drag covers in the Library grid to set your own order), an **Unread only** toggle, an "Update library" button, **continue-reading** button on covers with unread chapters, and **categories** (shelves): filter by shelf via the shelf **dropdown**, and manage shelves (create / rename / reorder / delete) from Settings → **Advanced**, or any series page. Deleting a shelf moves its series back to "Default comics" — nothing leaves the library.
- **Manga page** – details, add/remove from library, category picker, chapter list, read/unread marks, chapter **bookmarks** (🔖 toggle per chapter, plus a "Bookmarked only" filter), Resume button, **Migrate…** (move the series to another source, carrying library membership, category, read progress, bookmarks, reader settings and tracker links over), clickable authors/tags (search the library, or run the regular all-source Global Search).
- **Reader** – paged with two pages side by side shown as one seamless spread (LTR/RTL; one page per turn (in two-page mode Ctrl+arrow flips a whole spread, plain arrow keys flip one page); wide double-page spreads are shown alone; click zones + arrow keys/space) and webtoon (continuous scroll) modes, prefetching, per-page progress saved, auto-advance to next/previous chapter. Press **B** (or the toolbar button) to bookmark the current chapter.
- **Downloads** – per-chapter, bulk (next 1/5/10 unread, all unread, all) and queue screen with progress, per-episode pause/resume (resuming one episode works even while the whole queue is paused), cancel, retry. Downloaded chapters read offline and show their page count on the series page; episodes show runtimes (learned on play/download, and backfilled automatically for downloaded episodes). **Auto-download**: enable it in Settings → Downloads; during "Update library", chapters first seen since the last update are queued for every library series — exclude a series by unchecking Auto-download on its page. Turning it on never downloads the existing backlog (optional "unread only").
- **Browse** – Sources (Popular / Latest / Search, paginated; series already in your library carry an "✓ In library" badge on their cover — or hide them entirely with the Settings → Browse & search toggle, including in search results), **global search** across every installed source at once, and Extensions (install / update / uninstall; the Comics / Light novels / Anime groups load lazily when you expand them, with per-group loading states).
- **Recents** – grouped cover-card grid: new chapters since the last library update, continue-reading, recently added series, and recently read series (the former History tab, merged in). Each card shows its chapter and date directly below its cover/title.
- **Stats** – library totals (series, chapters read/total, unread, bookmarks, downloaded chapters on disk, categories, tracker links).
- **Sidebar** – the main entries lead the list; **Settings** and the **theme toggle** are icons-only buttons pinned to the bottom (expanded: theme left, Settings right; collapsed rail: theme above Settings), with the extension-server status ("Extensions ready"…) below them. Settings → **Sidebar** reorders the sidebar entries by **drag \& drop** (grip handle on the left) and shows/hides each one; Settings itself is pinned to the sidebar bottom and isn't listed there, so this page can always be reached again. The choice is remembered across restarts.
- **Hidden** – a locked mini-app inside the app, available only with **Power user features** on (Settings → Advanced). It has **no sidebar entry**: open it from the command bar (type `h` or `hidden`; typing it again inside locks and exits), then enter the PIN/passphrase you set there (salted + hashed; change/remove it in Settings → Advanced → Hidden section); closing the app locks it again. There is no PIN recovery — if you forget it, hidden series stay hidden, so choose something you'll remember. Inside, Hidden behaves like the whole app with its **own Library** (own shelves, search, sorting, unread filter, continue-reading), **Recents**, **Browse** (its **own sources and installed extensions** — nothing installed in the main app shows here, and vice versa) and **Downloads** tabs; the titlebar grows a gold "Hidden" chip and the sidebar is replaced by the section's four tabs plus a 🔒 lock-and-exit button. Only **settings and theme are shared** with the main app. 🙈 **Hide** on any series page **moves** the series for real — its download folders move from `…/TachiPi/downloads` to the sibling `…/TachiPi/hidden` folder (Settings → Downloads → Hidden folder), its shelf is mirrored by name onto Hidden's own shelves, and its recents/read progress/bookmarks travel with it. Browse rows get a **Move to Hidden** button that moves a whole **source** the same way (every series from it, downloads included). Series added from Hidden Browse are born Hidden and download into the hidden folder; Hidden series never appear in the main Library/Recents/Browse/Downloads, never sync to other devices, and never report progress to trackers. Unhide / Move to main reverses the move from inside the section.
- **Trackers** – Settings holds an AniList, MyAnimeList and/or Kitsu access token (created at the service's developer settings; the app never sees your password), with a one-click token check that shows the connected username. Linked series report reading progress to the service automatically — never lowering the remote count.
- **Appearance \& scheduling** – Settings → **Appearance**: a single built-in **Default** scheme (light/dark owned solely by the sidebar theme toggle, which only appears in Default and remembers your last choice) or a flat-colour **custom scheme** with Hex/RGB/HSL fields labelled above the boxes, a Reset to defaults, and named colour presets you can save, apply and delete; the app opens with Default unless you explicitly pick Custom. Automatic library updates run on an interval (1h/6h/12h/24h while the app is open); the optional daily app-update check on startup lives in Settings → **Updates**. Settings → **Advanced** holds maintenance actions: Import downloaded, Refresh metadata \& covers, Manage shelves, and the cover cache. Removing a series from its page offers **Remove…** (keep files, with Undo) or delete its downloads too.
- **Sync** – Settings → Sync with other devices runs a built-in Syncthing engine in the background (downloaded once, \~15 MB, like Suwayomi; nothing to install by hand). Scan the QR code with the Syncthing app on Android (or paste device IDs), pick what to share — **whole library**, **one extension** (e.g. Weeb Central), or **specific series** — and TachiPi syncs library membership, read progress, bookmarks and which chapters are downloaded (last change wins). Chapter files stay on each device unless you opt in. Sync is local-network only (TCP — no QUIC, relays or internet discovery), so both devices must be on the same LAN. See “Syncing with Android”.
- **Cast to TV** – Settings → Cast to TV mirrors the whole app window live to a smart TV or phone on your network (30 or 60 fps). Open the shown address in the TV's browser, scan the QR code, type `tachipi-cast.local` on the TV, or press **Find TVs** and cast directly to a DLNA TV — sound plays on the casting device while this computer stays muted (Windows/macOS capture; on Linux casting isn't available yet).
- **Backup** – Settings → Advanced → Backup exports the whole library (series, chapters with progress, categories, reader settings, tracker links, settings and the cover cache — including the Hidden partition's series, shelves and source/extension marks) to one `.zip`, and restores it elsewhere. Downloaded chapter files are not included (sync the downloads folder separately). Restore matches existing series instead of duplicating, and never downgrades read progress. Backup files contain tracker tokens — keep them private.
- **Updates** – Settings → **Updates** shows the running version, lets you check for app updates on startup (daily, GitHub), and **Check for updates** asks GitHub for the newest release and shows it (with notes and download link) when one exists.
- **Keybinds** – Settings → **Keybinds** lists every shortcut with a sensible default (`/` search, Ctrl+B sidebar, `1`-`5` tab switching, ←/→ page turns, `B` bookmark, Ctrl+L add-to-library, Ctrl+H hide/unhide). Click a binding and press a new key to remap it; bindings that are already used by another action — or reserved combinations such as Ctrl+W — are rejected. Clear unbinds (reader chapter keys then fall back to automatic advance at the chapter edge) and Reset restores all defaults. Remaps are remembered across restarts.

## Per-series reader settings

Mode (paged/webtoon), right-to-left and two-page are remembered per series as soon as you change them in the reader; a **Reset** button returns the series to the defaults set in Settings.

## Downloads and syncing with Android

Files are stored exactly like TachiyomiJ2K:

```
<downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>/001.jpg
<downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>.cbz   (optional)
```

Illegal characters become `_`, pages are numbered `001, 002, …`, a `.nomedia` file is created in the root, and unfinished chapters live in a `*_tmp` folder (an interrupted download resumes). Hidden-section series use the identical layout under the sibling **hidden** folder (`<downloads folder's parent>/hidden/…`, or the folder picked in Settings → Downloads → Hidden folder) — moving a series between sections moves its folder with it. Chapters already present in the folder (downloaded on Android, or as .cbz) are detected and readable. Series that already have downloaded chapters are added to the library automatically on startup (and when you change the downloads folder, or press **Import downloaded** in Settings → Advanced) — known series are favourited, and unknown ones are looked up on the same extension (resolved from the `<Source name (LANG)>` folder) by exact title and added if found. The import shows a progress bar while it runs. Chapters still downloading (`*_tmp`) don't count. On Windows with OneDrive-redirected Documents, the default folder also probes the OneDrive location. **Built-in sync (recommended):** Settings → **Sync with other devices** → turn on “Run the built-in sync engine”. TachiPi downloads a pinned Syncthing release (\~15 MB, once) and runs it hidden in the background (GUI/API on 127.0.0.1:8385 only — deliberately not Syncthing's usual 8384, which a user-run instance may already own). It starts/stops with the app when enabled. The managed engine is pinned to **local-network TCP only** — QUIC, relays, global discovery and NAT traversal (UPnP) are disabled and paired devices are restricted to private/LAN addresses, so the other device must be reachable on your local network; syncing over the internet is not possible. Sync is **metadata-first**: a small `tachipi-sync.json` in its own Syncthing folder (`tachipi-sync`) carries **which series are in your library, how many chapters you've read, which chapters are bookmarked, and which chapters are downloaded on each device** — every field timestamped, merged last-write-wins (a chapter downloaded or deleted most recently wins on every device). Chapter *files* do not travel by default; turn on “Also sync downloaded chapter files” to share them too (restricted by a generated `.stignore` to in-scope series only).

**What gets shared** is your choice under **Share**:

- **Whole library** – every library series (hidden series are never shared).
- **One extension** – only series from one source you pick (e.g. Weeb Central).
- **Specific series** – only the series you tick.

To pair: in the Syncthing app on Android, **Add remote device → scan the QR code** shown in Settings (or paste this computer's device ID), then accept folder `tachipi-sync` there. Or paste the Android device's ID into **Add device** here. The section shows each device's connection and whether sync data / chapter files are being shared.

Prefer your own sync tool for the files? It still works — leave the built-in engine off and point your tool at this folder and your Android downloads folder. Android only recognises a chapter if the series title, the source name/language and the chapter name match.

The managed engine lives in `src-tauri/src/sync.rs` (same pattern as `src-tauri/src/server.rs`; the scoped document/merge logic is in `src-tauri/src/syncdoc.rs`): its binary in `<app data>/TachiPi/syncthing-bin`, its identity/config in `<app data>/TachiPi/syncthing-home`, its sync data in `<app data>/TachiPi/sync-meta`, log in `<app data>/TachiPi/syncthing.log`. The Windows installer can also opt you in up front (“Enable built-in device sync on first launch”, off by default); TachiPi consumes that marker once at startup.

## Extensions

Tachiyomi extensions are Android APKs (Kotlin on ART) and cannot be loaded by a native Rust binary. This app mirrors Tachiyomi's `CatalogueSource` API as a Rust `Source` trait with two backends:

1. `src-tauri/src/source/mangadex.rs` – a built-in native source (works with no setup).
2. `src-tauri/src/source/suwayomi.rs` – a GraphQL client for [Suwayomi-Server](https://github.com/Suwayomi/Suwayomi-Server), which runs real Tachiyomi/Mihon extensions on a desktop JVM. `src-tauri/src/source/aniyomi.rs` is the matching client for the fork's anime GraphQL (`AnimeSource` APKs: hosters → videos).

**The app manages Suwayomi for you** (`src/server.rs`): Browse → "Download and set up extensions" downloads the pinned release (with its own Java runtime, once; the exact download size is calculated and shown when the download starts), starts it hidden in the background bound to 127.0.0.1, and stops it when you close the app. The managed default is the **TachiPi fork** ([`ReyIsAGod/Suwayomi-Server`](https://github.com/ReyIsAGod/Suwayomi-Server), upstream `v2.4.2373` + Aniyomi anime host), SHA-256 pinned per platform and verified before unpacking; existing installs upgrade in place (data dir untouched) when the pin changes. No extension repository is added by default - add one by index URL under Settings > Extension servers if you want extensions (the well-known Keiyoushi repository can be added there by hand). Add repositories by index URL under Settings > Extension servers; repositories you add are remembered and persist across restarts. Data lives in `<app data>/TachiPi/suwayomi-data`, the log in `<app data>/TachiPi/suwayomi.log`. The installers can also opt you in up front ("Set up Suwayomi-Server on first launch"); TachiPi consumes that marker once at startup and runs the same download. Prefer your own server? Settings → Extension server → "My own Suwayomi server" and enter its URL — upstream Suwayomi-Server still works for manga/comics, but only an anime-capable server (the fork) can run Aniyomi anime APKs; without one they are listed with the "needs server" badge. Anime repositories (Settings > Extension servers) are added by the user by index URL; only ticked (enabled) rows serve extensions — install/uninstall route through the managed server, which downloads and registers the APK itself.

Adding another native source = implement `Source` and register it in `make_source` (`src-tauri/src/state.rs`).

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

The current release is **v3.14.12**. To cut a new one, either open **Actions → Release → Run workflow** and pick a bump (patch/minor) or type an explicit version — it bumps the version in `Cargo.toml`, `Cargo.lock`, `tauri.conf.json` and `package.json`, commits, tags `vX.Y.Z`, then builds on native Windows, Linux and macOS runners (each leg runs `cargo test` and verifies the built binary before packaging) and publishes everything on one GitHub Release. Locally, `.elease.ps1` prompts for a version number and dispatches the same workflow with it (`gh workflow run release.yml -f version=x.y.z`). Commit and push everything first — the workflow builds from the pushed `master`, and its bump commit lands there too, so pull (rebase) before your next local commit afterwards. Major releases are cut by bumping the version files directly (`src-tauri/Cargo.toml`, lockfiles, `tauri.conf.json`, `package.json`) and pushing a matching `vX.Y.Z` tag — the workflow verifies the tag matches `Cargo.toml`:

- **Windows:** `TachiPi-<version>-windows-x64-setup.exe` (Inno Setup; optional “Set up Suwayomi-Server on first launch” component) and the portable `TachiPi-<version>-windows-x64.zip`.
- **Linux:** `TachiPi-<version>-linux-x64.deb` and the portable `TachiPi-<version>-linux-x64.tar.gz`.
- **macOS:** `TachiPi-<version>-macos-arm64.dmg` and `TachiPi-<version>-macos-x64.dmg` (ad-hoc signed app bundles; notarization is not performed).

Choosing the installer’s Suwayomi option only drops a one-shot marker; TachiPi then downloads Suwayomi-Server (size calculated at download time) itself on first launch — the same download is always available later in Settings → Extension server. The Windows installer's optional “Enable built-in device sync on first launch” task works the same way (Settings → Sync with other devices afterwards). Unsigned builds: Windows SmartScreen will warn; use “More info → Run anyway”. Pushing a `v*` tag manually also works — the workflow verifies the tag matches `Cargo.toml` first (which holds a single `version = "..."` line, bumped by the automation).

## Tests

```
cargo test --manifest-path src-tauri/Cargo.toml
node --experimental-websocket tools/smoke-ui.cjs   # headless UI smoke test (system Edge via CDP)
npm test --prefix ln-host                          # light-novel sidecar tests
```

The Rust build is expected to be warning-free (`cargo check --all-targets`). A dead-code audit removed the unused sync/store helpers (`chapter_rel`, `ScopeInfo`, `canonical_manga_id_from_canon`, `stores_to_remove`), the unreachable `get_server_status`/`get_sync_status` and tracker search/link/unlink commands (the UI uses `app_meta` + status events, and `tracker_whoami` for token checks), and the now-unused tracker `search` helper. Please keep it that way — if the compiler warns, the code is dead.

## License

TachiPi is open source under the [Mozilla Public License 2.0 (MPL-2.0)](LICENSE). Modifications to MPL-covered files must stay under the MPL-2.0 and keep the license notice, while your own larger works may use other terms.

This applies to TachiPi's own code and assets. Third-party components keep their own licenses (e.g. the Tachiyomi/Mihon extensions and the extension server downloaded at runtime, and the Rust/npm dependencies in Cargo.lock / package-lock.json).
