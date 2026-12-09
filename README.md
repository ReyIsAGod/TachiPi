# TachiPi

A native desktop (Windows / macOS / Linux) manga reader written in Rust, modelled on
[TachiyomiJ2K](https://github.com/Jays2Kings/tachiyomiJ2K). UI: egui/eframe. Storage: SQLite.

## Features
- **Library** – cover grid, unread badges, search, sort (title / unread / last read / date added), unread-only filter, "Update library".
- **History** – recently read series.
- **Manga page** – details, add/remove from library, chapter list, read/unread marks, chapter **bookmarks** (🔖 toggle per chapter, plus a "Bookmarked only" filter), Resume button.
- **Reader** – paged with two pages side by side (LTR/RTL; one page per turn; wide double-page spreads are shown alone; click zones + arrow keys/space) and webtoon (continuous scroll) modes, prefetching, per-page progress saved, auto-advance to next/previous chapter. Press **B** (or the toolbar button) to bookmark the current chapter.
- **Downloads** – per-chapter, bulk (next 1/5/10 unread, all unread, all) and queue screen with progress, pause/resume, cancel, retry. Downloaded chapters read offline.
- **Browse** – Sources (Popular / Latest / Search, paginated) and Extensions (install / update / uninstall).
- **Sidebar** – Settings → **Sidebar** reorders the sidebar entries (↑/↓) and shows/hides each one (Settings always stays, so hidden entries can be re-enabled); the choice is remembered across restarts.

## Per-series reader settings
Mode (paged/webtoon), right-to-left and two-page are remembered per series as soon as you change them in the reader; a **Reset** button returns the series to the defaults set in Settings.

## Downloads and syncing with Android
Files are stored exactly like TachiyomiJ2K:

    <downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>/001.jpg
    <downloads folder>/<Source name (LANG)>/<Series title>/<[Scanlator_]Chapter name>.cbz   (optional)

Illegal characters become `_`, pages are numbered `001, 002, …`, a `.nomedia` file is created in the root,
and unfinished chapters live in a `*_tmp` folder (an interrupted download resumes). Chapters already
present in the folder (downloaded on Android, or as .cbz) are detected and readable.
Series that already have downloaded chapters are added to the library automatically on startup
(and when you change the downloads folder, or press **Import downloaded** in the Library or
Settings → Downloads) — known series are favourited, and unknown ones are looked up on the
same extension (resolved from the `<Source name (LANG)>` folder) by exact title and added if
found. The import shows a progress bar while it runs. Chapters still downloading (`*_tmp`)
don't count. On Windows with OneDrive-redirected Documents, the default folder also probes
the OneDrive location.
Point both devices' sync tool (e.g. Syncthing) at this folder and your Android downloads folder.
Android only recognises a chapter if the series title, the source name/language and the chapter name match.

## Extensions
Tachiyomi extensions are Android APKs (Kotlin on ART) and cannot be loaded by a native Rust binary.
This app mirrors Tachiyomi's `CatalogueSource` API as a Rust `Source` trait with two backends:

1. `source/mangadex.rs` – a built-in native source (works with no setup).
2. `source/suwayomi.rs` – a GraphQL client for [Suwayomi-Server](https://github.com/Suwayomi/Suwayomi-Server),
   which runs real Tachiyomi/Mihon extensions on a desktop JVM.

**The app manages Suwayomi for you** (`src/server.rs`): Browse → "Download and set up extensions" downloads the
pinned Suwayomi release (with its own Java runtime, ~330 MB, once), starts it hidden in the background bound to
127.0.0.1, adds the Keiyoushi extension repository, and stops it when you close the app. Data lives in
`<app data>/TachiPi/suwayomi-data`, the log in `<app data>/TachiPi/suwayomi.log`.
Prefer your own server? Settings → Extension server → "My own Suwayomi server" and enter its URL.

Adding another native source = implement `Source` and register it in `App::source`.

## Build
    cargo run --release
Data lives in the OS data dir under `TachiPi/library.db`.

## Releases
Pushing a `v*` tag (e.g. `v0.2.0`) builds the Windows release binary and publishes it as a
GitHub Release asset (`TachiPi-<version>-windows-x64.zip`, containing `TachiPi.exe`).
The version comes from `Cargo.toml`, so bump it there before tagging.

## Tests
    cargo test
    tools/live_test.sh     # optional: real Suwayomi tests (download ~330 MB, need network)

## Not ported (yet)
Categories, auto-download of new chapters, trackers, backups, migration, per-series reader settings, extension repo management UI.
