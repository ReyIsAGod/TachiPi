//! Tauri commands: thin wrappers over the core. Network/DB-heavy work runs via
//! `spawn_blocking`; simple ones run inline. Arg names are snake_case on the
//! Rust side; Tauri maps camelCase JS args to them automatically.

use crate::covers;
use crate::db::{self, Db};
use crate::downloads;
use crate::logic;
use crate::models::*;
use crate::source::suwayomi::{self};
use crate::source::{MangaEntry, Source, SourceInfo};
use crate::state::{self, AppState};
use anyhow::{Context, Result};
use serde::Deserialize;
use state::AppState as S;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering as AO;
use std::sync::Arc;
use tauri::State;

pub type CmdResult<T> = Result<T, String>;

async fn run_blocking<T, F>(f: F) -> CmdResult<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// ---- hidden-partition scoping ----
// Most list/browse commands take an optional `hidden_scope` (JS
// `hiddenScope`): absent/false = main app, true = Hidden section. Hidden
// scope always requires the section to be unlocked. Series-scoped commands
// derive the partition from the series row itself.

fn scope_of(hidden_scope: Option<bool>) -> bool {
    hidden_scope.unwrap_or(false)
}

fn guard_scope(st: &AppState, hidden: bool) -> Result<()> {
    if hidden && !st.hidden_unlocked.load(AO::SeqCst) {
        anyhow::bail!("Hidden section is locked");
    }
    Ok(())
}

/// Loads a series and refuses Hidden ones while the section is locked (a
/// locked Hidden series must not be readable/queueable by id).
fn guard_series_visible(st: &AppState, manga_id: i64) -> Result<db::Manga> {
    let m = st.db().manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
    if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
        anyhow::bail!("Hidden section is locked");
    }
    Ok(m)
}

/// Effective partition of a source id (live list first, saved table next).
fn effective_source_hidden(st: &AppState, source_id: &str, sets: &state::PartitionSets) -> bool {
    if let Some(info) = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).cloned() {
        return state::source_is_hidden(&info, sets);
    }
    state::source_id_is_hidden(st, source_id, sets)
}

fn guard_source_scope(st: &AppState, source_id: &str, hidden: bool) -> Result<()> {
    let sets = state::partition_sets(st);
    if effective_source_hidden(st, source_id, &sets) != hidden {
        anyhow::bail!("source \"{source_id}\" belongs to the {} section", if hidden { "main app" } else { "Hidden" });
    }
    Ok(())
}

/// Moves one series between partitions for real: queued/running downloads
/// for it are cancelled and dropped (their folders/paths belong to the old
/// partition), its downloads folder is moved/merged under the other
/// partition's root, its shelf is mirrored by name, then the flag flips.
/// Recents/dismissals/bookmarks/progress ride along on the same row.
fn move_series_partition(st: &Arc<AppState>, m: &db::Manga, to_hidden: bool) -> Result<()> {
    if m.hidden == to_hidden {
        return Ok(());
    }
    {
        let q = st.dl_queue.lock().unwrap();
        for j in q.iter().filter(|j| j.manga_id == m.id) {
            j.prog.cancel.store(true, AO::SeqCst);
        }
    }
    // Wait (briefly) for a running job to notice the cancel and settle, so
    // the folder rename below doesn't race a writer inside it.
    for _ in 0..20 {
        let running = {
            let q = st.dl_queue.lock().unwrap();
            q.iter().any(|j| j.manga_id == m.id && j.state == "running")
        };
        if !running {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    {
        // Drop every queued/paused/failed job for this series: each holds a
        // snapshot path in the OLD partition root.
        let mut q = st.dl_queue.lock().unwrap();
        q.retain(|j| j.manga_id != m.id);
    }
    let from = st.manga_dir_for(&m.source, &m.title, m.hidden);
    let to = st.manga_dir_for(&m.source, &m.title, to_hidden);
    if let (Some(from), Some(to)) = (from, to) {
        if from.exists() {
            if to_hidden {
                downloads::ensure_hidden_root(&st.dl_root_for(true))?;
            } else {
                downloads::ensure_root(&st.dl_root_for(false))?;
            }
            downloads::move_dir_merge(&from, &to)
                .map_err(|e| anyhow::anyhow!("moving \"{}\" downloads to the {} folder failed: {e}", m.title, if to_hidden { "hidden" } else { "main" }))?;
        }
    }
    let cat = st.db().partition_category_for(m.id, to_hidden);
    st.db().move_to_partition(m.id, to_hidden, cat);
    state::emit_jobs(&st.app, st);
    Ok(())
}

// ---- meta / bootstrap ----

#[tauri::command]
pub async fn app_meta(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    // On the blocking pool like every other command: this builds DTOs
    // that walk the filesystem (installed-version probes, cover sizes)
    // and make short HTTP probes (sync info) — none of that belongs on
    // the async runtime.
    let st = state.inner().clone();
    run_blocking(move || {
    let (nav_order, nav_hidden) = {
        let db = st.db();
        logic::parse_nav_order(db.setting("nav_order").as_deref(), db.setting("nav_hidden").as_deref())
    };
    // Hoisted out of the EngineDto literal below: two `st.db()` guards in
    // one struct-literal expression deadlock (the first temporary lives
    // until the end of the statement; std Mutex is not reentrant — this
    // wedged app_meta forever, blank window on startup). Same family as the
    // remove_from_library note below.
    let (engine_webview_on, engine_audio_pref, engine_quality_pref) = {
        let db = st.db();
        (
            db.setting("anime_webview").as_deref() != Some("0"),
            crate::state::anime_audio_pref(&db),
            crate::state::anime_quality_pref(&db),
        )
    };
    // Engine = the same managed server (reconciled DTO, so a cached
    // "starting" can't strand it while the port answers). anime_host is
    // probed by get_engine_status (sync GraphQL), not app_meta. Built
    // outside json! (block values aren't accepted there).
    let srv_dto = ServerDto::from_manager(&st.srv, st.manage_server.load(AO::SeqCst));
    let engine_dto = EngineDto {
        state: srv_dto.state.clone(),
        message: srv_dto.message.clone(),
        frac: srv_dto.frac,
        installed: srv_dto.installed,
        anime_host: false,
        webview_on: engine_webview_on,
        audio_pref: engine_audio_pref,
        quality_pref: engine_quality_pref,
        apks_dir: anime_ext_dir().to_string_lossy().to_string(),
        log_path: srv_dto.log_path.clone(),
    };
    // First-launch detection for the frontend banner/toast: true until the
    // backend stamps `first_launch_done` (set on the very first launch,
    // before the default Suwayomi install kicks off).
    let (first_launch_done, theme, custom_colors, default_theme_mode, sidebar_collapsed, library_sort, library_sort_ascending, chapter_sorts, power_user_features) = {
        let db = st.db();
        (
            db.setting("first_launch_done").as_deref() == Some("1") || db.has_any_manga(),
            db.setting("theme").unwrap_or_else(|| "default".into()),
            db.setting("custom_colors"),
            db.setting("default_theme_mode").unwrap_or_else(|| "dark".into()),
            db.setting("sidebar_collapsed").as_deref() == Some("1"),
            db.setting("library_sort"),
            db.setting("library_sort_ascending").as_deref() != Some("0"),
            db.setting("chapter_sorts").unwrap_or_else(|| "{}".into()),
            db.setting("power_user_features").as_deref() == Some("1"),
        )
    };
    // Built BEFORE the json! below for the same reason: SyncDto needs the
    // sync scope view, which locks the DB itself — calling it inside the
    // json! statement (as before) is fine only because no db guard is held
    // across it anymore, but computing it here keeps the statement itself
    // free of ANY st.db() temporaries (blank-window-on-startup class).
    let sync_dto = SyncDto::from_manager(&st.sync_m, st.sync_enabled.load(AO::SeqCst), &state::sync_scope_view(&st));
    let ln_dto = LnServerDto::from_manager(&st.ln_srv);
    let player_dto = PlayerDto::from_manager(&st.player);
    Ok(serde_json::json!({
        "firstLaunchDone": first_launch_done,
        "version": crate::updates::current_version(),
        "navOrder": nav_order,
        "navHidden": nav_hidden.iter().cloned().collect::<Vec<_>>(),
        "firstTab": logic::first_visible_tab(&nav_order, &nav_hidden),
        "theme": theme,
        "customColors": custom_colors,
        "powerUserFeatures": power_user_features,
        "defaultThemeMode": default_theme_mode,
        "sidebarCollapsed": sidebar_collapsed,
        "librarySort": library_sort,
        "librarySortAscending": library_sort_ascending,
        "chapterSorts": chapter_sorts,
        "server": srv_dto,
        "lnServer": ln_dto,
        "player": player_dto,
        "engine": engine_dto,
        "sync": sync_dto,
        "dlDir": st.dl_dir(),
        "hiddenDlDir": st.hidden_dl_dir(),
        "imageBase": st.image_base(),
    }))
    })
    .await
}

// ---- library ----

pub fn lib_items(state: &AppState, hidden: bool) -> Vec<LibMangaDto> {
    let db = state.db();
    // library() selects `hidden` now (was a second all_manga() scan just
    // for hidden ids), and shelves come from one bulk map.
    let cats = db.manga_categories();
    db.library()
        .iter()
        .filter(|m| m.hidden == hidden)
        .map(|m| {
            let mut d = LibMangaDto::from(m);
            d.category_id = *cats.get(&m.id).unwrap_or(&0);
            d
        })
        .collect()
}

#[tauri::command]
pub async fn get_library(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<LibMangaDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        Ok(lib_items(&st, hidden))
    })
    .await
}

#[tauri::command]
pub async fn get_categories(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<CategoryDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let db = st.db();
        let cats = db.manga_categories();
        let counts: HashMap<i64, i64> = db.library().iter().filter(|m| m.hidden == hidden).fold(HashMap::new(), |mut acc, m| {
            *acc.entry(*cats.get(&m.id).unwrap_or(&0)).or_insert(0) += 1;
            acc
        });
        Ok(db
            .categories_in(hidden)
            .iter()
            .map(|c| {
                let mut d = CategoryDto::from(c);
                d.count = *counts.get(&c.id).unwrap_or(&0);
                d
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn create_category(state: State<'_, Arc<S>>, name: String, hidden_scope: Option<bool>) -> CmdResult<i64> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        st.db().create_category_scoped(&name, hidden)
    })
    .await
}

fn guard_category_scope(st: &AppState, id: i64) -> Result<()> {
    if let Some(c) = st.db().category_by_id(id) {
        guard_scope(st, c.hidden)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn rename_category(state: State<'_, Arc<S>>, id: i64, name: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        guard_category_scope(&st, id)?;
        st.db().rename_category(id, &name)
    })
    .await
}

#[tauri::command]
pub async fn delete_category(state: State<'_, Arc<S>>, id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        guard_category_scope(&st, id)?;
        st.db().delete_category(id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn move_category(state: State<'_, Arc<S>>, id: i64, delta: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        guard_category_scope(&st, id)?;
        st.db().move_category(id, delta);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_library_order(state: State<'_, Arc<S>>, ids: Vec<i64>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_library_order(&ids);
        Ok(())
    })
    .await
}

// ---- manga page ----

pub fn manga_dto(state: &AppState, db: &Db, m: &db::Manga) -> MangaDto {
    let mut d = MangaDto::from(m);
    d.category_id = db.manga_category(m.id);
    d.auto_download = db.manga_auto_download(m.id);
    d.reader = db.manga_reader(m.id).map(|(mode, rtl, dual)| ReaderDto { mode, rtl, dual });
    if d.kind == "novel" {
        d.novel_reader = db.novel_reader(m.id).map(|(font_size, line_height, width)| NovelReaderDto { font_size, line_height, width });
    }
    if d.kind == "anime" {
        d.audio_pref = db.manga_audio_pref(m.id);
        d.quality_pref = db.manga_quality_pref(m.id);
    }
    d.source_name = state.source_display_name_with(db, &m.source);
    d
}

/// Global novel defaults from settings (0 = built-in frontend default).
pub fn novel_defaults(db: &Db) -> NovelReaderDto {
    NovelReaderDto {
        font_size: db.setting("novel_font_size").and_then(|v| v.parse().ok()).unwrap_or(0),
        line_height: db.setting("novel_line_height").and_then(|v| v.parse().ok()).unwrap_or(0.0),
        width: db.setting("novel_width").and_then(|v| v.parse().ok()).unwrap_or(0),
    }
}

pub fn chapter_dtos(state: &AppState, manga_id: i64) -> Vec<ChapterDto> {
    // Order matters for speed (and deadlock-freedom): take the DB rows and
    // a queue snapshot under BRIEF locks, drop both guards, and only then
    // touch the filesystem. The previous version held the Db mutex AND the
    // dl_queue mutex for the whole mapping while re-listing the series
    // folder and every downloaded chapter folder/.cbz once per chapter —
    // every other app command (library, read markers, save_chapters from
    // the background refresh) queued behind it for seconds on a series
    // with many downloads.
    let (chs, manga) = {
        let db = state.db();
        (db.chapters(manga_id), db.manga(manga_id))
    };
    // job id, state, done, total, bytes_done, bytes_total, is_video_or_text, override_pause
    #[allow(clippy::type_complexity)]
    let queue_by_chapter: HashMap<i64, (u64, String, usize, usize, u64, u64, bool, bool)> = {
        let q = state.dl_queue.lock().unwrap();
        q.iter()
            .map(|j| {
                (
                    j.chapter_id,
                    (
                        j.id,
                        j.state.clone(),
                        j.prog.done.load(AO::SeqCst),
                        j.prog.total.load(AO::SeqCst),
                        j.prog.bytes_done.load(AO::SeqCst),
                        j.prog.bytes_total.load(AO::SeqCst),
                        j.src.is_video() || j.src.is_text(),
                        j.override_pause,
                    ),
                )
            })
            .collect()
    };
    let global_paused = state.dl_paused.load(AO::SeqCst);
    // One listing of the series folder resolves every downloaded chapter
    // (no locks held: manga_dl_dir may re-lock the Db on its fallback).
    // Page counts (shown next to the chapter number; text/video yield 0)
    // come from the stat-validated cache — see AppState::page_count_cached.
    let downloaded_paths: HashMap<i64, PathBuf> = manga
        .and_then(|m| state.manga_dl_dir_any(&m))
        .map(|dir| {
            let list: Vec<(i64, String, String)> = chs.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
            downloads::downloaded_map(&dir, &list)
        })
        .unwrap_or_default();
    chs.iter()
        .map(|c| {
            let mut d = ChapterDto::from(c);
            if let Some(p) = downloaded_paths.get(&c.id) {
                d.downloaded = true;
                d.page_count = state.page_count_cached(p) as i64;
            }
            if let Some((job_id, jstate, done, total, bd, bt, media, override_pause)) = queue_by_chapter.get(&c.id) {
                d.dl_job_id = Some(*job_id);
                match jstate.as_str() {
                    "failed" => d.queued = Some("failed".into()),
                    // Effectively paused: per-job paused, or queued while
                    // the global pause is on (without a resume override) —
                    // the row offers Resume for this chapter either way.
                    "paused" => d.queued = Some("paused".into()),
                    "queued" if global_paused && !*override_pause => d.queued = Some("paused".into()),
                    "running" => {
                        // Anime + novels show MB; manga shows page counts.
                        d.progress = Some(if *media {
                            if *bd > 0 || *bt > 0 {
                                downloads::format_mb_progress(*bd, *bt)
                            } else {
                                "Preparing…".into()
                            }
                        } else if *total > 0 {
                            format!("{done}/{total}")
                        } else {
                            "Fetching pages…".into()
                        });
                    }
                    _ => d.queued = Some("queued".into()),
                }
            }
            d
        })
        .collect()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaPageDto {
    pub manga: MangaDto,
    pub chapters: Vec<ChapterDto>,
    pub defaults: ReaderDto,
    /// Global novel defaults (font size px, line height, measure px).
    pub novel_defaults: NovelReaderDto,
}

pub fn reader_defaults(db: &Db) -> ReaderDto {
    ReaderDto {
        mode: if db.setting("mode").as_deref() == Some("webtoon") { "webtoon".into() } else { "paged".into() },
        rtl: db.setting("rtl").as_deref() == Some("1"),
        dual: db.setting("dual").as_deref() != Some("0"),
    }
}

#[tauri::command]
pub async fn get_manga(state: State<'_, Arc<S>>, id: i64) -> CmdResult<MangaPageDto> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        let m = db.manga(id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        let dto = manga_dto(&st, &db, &m);
        let defaults = reader_defaults(&db);
        let ndefaults = novel_defaults(&db);
        drop(db);
        let chapters = chapter_dtos(&st, id);
        // Anime: backfill missing runtimes for downloaded episodes in the
        // background (deduped per series; emits `episodes-updated`).
        if m.source.starts_with("anime:") {
            state::spawn_duration_backfill(st.clone(), id);
        }
        Ok(MangaPageDto { manga: dto, chapters, defaults, novel_defaults: ndefaults })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryInput {
    pub key: String,
    pub title: String,
    pub cover: Option<String>,
    pub description: String,
    pub author: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub related: Vec<String>,
}

impl EntryInput {
    fn into_entry(self) -> MangaEntry {
        MangaEntry {
            key: self.key,
            title: self.title,
            cover: self.cover.filter(|s| !s.is_empty()),
            description: self.description,
            author: self.author,
            artist: self.artist,
            genres: self.genres,
            status: self.status,
            related: self.related,
            season_number: -1.0,
        }
    }
}

#[tauri::command]
pub async fn open_entry(state: State<'_, Arc<S>>, source_id: String, entry: EntryInput, hidden_scope: Option<bool>) -> CmdResult<i64> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        guard_source_scope(&st, &source_id, hidden)?;
        let e = entry.into_entry();
        st.db().upsert_manga_scoped(&source_id, &e, hidden)
    })
    .await
}

pub fn apply_details(state: &AppState, id: i64, e: &MangaEntry) -> Result<()> {
    let old = state.db().manga(id);
    // Rename the downloads folder BEFORE updating the title row: on
    // Windows the rename can fail transiently (Explorer/AV holding a
    // file), and failing loudly with the DB unchanged beats silently
    // diverging folder vs. title (the old `let _ =` swallowed it).
    if let Some(o) = &old {
        if !e.title.is_empty() && o.title != e.title {
            let mut renamed = o.clone();
            renamed.title = e.title.clone();
            if let (Some(from), Some(to)) = (state.manga_dl_dir(o), state.manga_dl_dir(&renamed)) {
                if from.exists() && !to.exists() {
                    std::fs::rename(&from, &to).map_err(|err| anyhow::anyhow!("renaming the downloads folder for \"{}\" failed: {err}", o.title))?;
                }
            }
        }
    }
    state.db().update_details(id, e);
    Ok(())
}


#[tauri::command]
pub async fn refresh_manga(state: State<'_, Arc<S>>, id: i64, with_cover: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = st.db().manga(id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        // Heal a dead/crashing key by title on both paths (the cover
        // download inside refresh_meta_title is best-effort).
        let (e, _) = logic::refresh_meta_title(&*src, &m.key, &m.title, m.cover.clone())?;
        apply_details(&st, id, &e)?;
        // Refresh chapters too (details refresh in the old app fetched
        // both) — best-effort: a crashing episode fetch (e.g. extension
        // "lateinit url" bug) must not fail the whole refresh or leave
        // the series page stuck; keep whatever episodes are already saved.
        // NOTE: frontend callers must NOT also call `fetch_chapters` for
        // the same refresh — that doubled the network round-trip and the
        // save_chapters merge on every series open (the healed-key path
        // above also needs THIS fetch: a parallel fetch_chapters would
        // still be using the dead key).
        //
        // Throttle: the server's fetchEpisodes mutation ALWAYS re-scrapes
        // the full episode list from the extension (no server-side TTL),
        // so a background refresh (with_cover=false, i.e. every series
        // open) within 10 minutes of the last fetch would re-parse a
        // 1,100-episode list for nothing. The manual Refresh button
        // passes with_cover=true and always forces the fetch.
        const CHAPTERS_MIN_REFETCH_SECS: i64 = 600;
        let fetched_at = st.db().chapters_fetched_at(id);
        let fresh = !with_cover && fetched_at > 0 && db::now() - fetched_at < CHAPTERS_MIN_REFETCH_SECS;
        if !fresh {
            match src.chapters(&e.key) {
                Ok(chs) => {
                    let _ = st.db().save_chapters(id, &chs);
                }
                Err(_) => {}
            }
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_favorite(state: State<'_, Arc<S>>, id: i64, favorite: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_favorite(id, favorite);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn remove_from_library(state: State<'_, Arc<S>>, id: i64, delete_downloads: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        // NOTE: never write `if let Some(m) = st.db().manga(id)` here and call
        // `st.db()` inside the block: in Rust 2021 the MutexGuard from the
        // scrutinee lives for the whole `if let` body, and `Db` sits behind a
        // non-reentrant std Mutex — the inner `st.db()` self-deadlocks, the
        // remove hangs forever, and with the DB mutex poisoned-held every
        // later library call (pills included) hangs too. Take the guard in a
        // plain binding, drop it, then do the rest.
        let (m, chapter_ids) = {
            let db = st.db();
            (db.manga(id), db.chapters(id).into_iter().map(|c| c.id).collect::<Vec<_>>())
        };
        if let Some(m) = &m {
            if delete_downloads {
                // The series leaves the library entirely: delete its folder
                // in its own partition (and a legacy copy in the other root
                // if one is somehow still there).
                let dirs = [st.manga_dl_dir(m), st.manga_dir_for(&m.source, &m.title, !m.hidden)].into_iter().flatten();
                for dir in dirs {
                    // Surface failures instead of silently orphaning the
                    // folder while the DB/sync tombstone says "removed"
                    // (on Windows a locked file made this a silent no-op;
                    // POSIX unlink rarely fails, hence the asymmetry).
                    if dir.exists() {
                        std::fs::remove_dir_all(&dir).map_err(|e| anyhow::anyhow!("could not delete the downloads folder {}: {e}", dir.display()))?;
                    }
                }
            }
            // Latest change wins everywhere: deleting downloads is a sync event too.
            let db = st.db();
            for cid in &chapter_ids {
                db.sync_mark_downloaded(*cid, false);
            }
            drop(db);
        }
        st.db().set_favorite(id, false);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_manga_category(state: State<'_, Arc<S>>, id: i64, category_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_manga_category(id, category_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_manga_auto_download(state: State<'_, Arc<S>>, id: i64, on: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_manga_auto_download(id, on);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_hidden(state: State<'_, Arc<S>>, id: i64, hidden: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = st.db().manga(id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        if m.hidden == hidden {
            return Ok(());
        }
        if hidden {
            // Moving INTO Hidden works from the main app (the series page's
            // Hide button) as long as a PIN exists; the section itself
            // stays locked until unlocked there.
            if !st.db().has_hidden_pin() {
                anyhow::bail!("Set a PIN for the Hidden section first (open Hidden once and choose one), then hide this series");
            }
        } else {
            guard_scope(&st, true)?;
        }
        move_series_partition(&st, &m, hidden)
    })
    .await
}

/// Recomputes a package's Extensions-tab Hidden mark after one of its
/// sources moved partitions: the package mark is set only when EVERY known
/// source of the package is Hidden-marked (mixed packages stay visible as
/// installed in both sections). Also learns the pkg→source mapping from
/// the server's Extension.sources when the owning package is still unknown
/// (comics sources carry no ext_pkg in the source list).
fn recompute_extension_mark(st: &Arc<AppState>, source_id: &str) {
    let sets = state::partition_sets(st);
    let live_pkg = {
        let live = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).map(|s| s.ext_pkg.clone()).unwrap_or_default();
        if !live.is_empty() { live } else { st.db().source_ext_pkg(source_id) }
    };
    let (kind, mut pkg) = state::source_kind_pkg(source_id, &live_pkg);
    let mut learned_ids: Vec<String> = vec![];
    if pkg.is_empty() && kind == "comics" && st.server_ready() {
        if let Ok(exts) = suwayomi::list_extensions(&st.base()) {
            if let Some(e) = exts.iter().find(|x| x.source_ids.iter().any(|sid| sid == source_id)) {
                pkg = e.pkg.clone();
                learned_ids = e.source_ids.clone();
                let db = st.db();
                for sid in &learned_ids {
                    db.set_source_ext_pkg(sid, &pkg);
                }
            } else {
                // Older server build without Extension.sources: fall back to
                // a UNIQUE name+lang match between this source and an
                // extension package (display bookkeeping only — a wrong
                // guess is corrected by installing in either section).
                let (sname, slang) = {
                    let live = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).map(|s| (s.name.clone(), s.lang.clone()));
                    live.or_else(|| st.db().source_info(source_id)).unwrap_or_default()
                };
                if !sname.is_empty() {
                    let mut pkgs: Vec<String> = vec![];
                    for x in &exts {
                        if x.name.eq_ignore_ascii_case(sname.trim()) && x.lang.eq_ignore_ascii_case(slang.trim()) && !pkgs.contains(&x.pkg) {
                            pkgs.push(x.pkg.clone());
                        }
                    }
                    if pkgs.len() == 1 {
                        pkg = pkgs[0].clone();
                        st.db().set_source_ext_pkg(source_id, &pkg);
                    }
                }
            }
        }
    }
    if pkg.is_empty() {
        return;
    }
    let mut known: Vec<String> = learned_ids;
    {
        let live = st.sources.lock().unwrap();
        for s in live.iter() {
            if s.ext_pkg == pkg && !known.contains(&s.id) {
                known.push(s.id.clone());
            }
        }
    }
    if known.is_empty() {
        known.push(source_id.to_string());
    }
    let all_hidden = known.iter().all(|id| sets.sources.contains(id));
    st.db().set_extension_mark_only(&pkg, kind, all_hidden);
}

/// Moves a whole SOURCE between partitions: the source itself, every
/// series row from it (library or not — downloads folders and shelves move
/// with them), and its listing surface. Returns how many series moved.
#[tauri::command]
pub async fn set_source_hidden(state: State<'_, Arc<S>>, source_id: String, hidden: bool) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
        let sets = state::partition_sets(&st);
        let current = effective_source_hidden(&st, &source_id, &sets);
        if current == hidden {
            return Ok(serde_json::json!({ "sourceId": source_id, "hidden": hidden, "movedSeries": 0 }));
        }
        if hidden {
            if !st.db().has_hidden_pin() {
                anyhow::bail!("Set a PIN for the Hidden section first (open Hidden once and choose one), then move this source");
            }
        } else {
            guard_scope(&st, true)?;
        }
        let ext_pkg = {
            let live = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).map(|s| s.ext_pkg.clone()).unwrap_or_default();
            if !live.is_empty() { live } else { st.db().source_ext_pkg(&source_id) }
        };
        // Series first (a folder-move failure leaves the source mark
        // untouched and the command safely retryable), the mark last.
        let rows: Vec<db::Manga> = st.db().all_manga().into_iter().filter(|m| m.source == source_id && m.hidden != hidden).collect();
        let moved = rows.len();
        for m in &rows {
            move_series_partition(&st, m, hidden)?;
        }
        st.db().set_source_partition(&source_id, &ext_pkg, hidden);
        recompute_extension_mark(&st, &source_id);
        Ok(serde_json::json!({ "sourceId": source_id, "hidden": hidden, "movedSeries": moved }))
    })
    .await
}

#[tauri::command]
pub async fn mark_all_read(state: State<'_, Arc<S>>, id: i64, read: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().mark_all(id, read);
        Ok(())
    })
    .await
}

// ---- chapters / reader ----

#[tauri::command]
pub async fn get_chapters(state: State<'_, Arc<S>>, manga_id: i64) -> CmdResult<Vec<ChapterDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        guard_series_visible(&st, manga_id)?;
        Ok(chapter_dtos(&st, manga_id))
    })
    .await
}

#[tauri::command]
pub async fn fetch_chapters(state: State<'_, Arc<S>>, manga_id: i64) -> CmdResult<Vec<ChapterDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = guard_series_visible(&st, manga_id)?;
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let chs = src.chapters(&m.key)?;
        st.db().save_chapters(manga_id, &chs)?;
        Ok(chapter_dtos(&st, manga_id))
    })
    .await
}

#[tauri::command]
pub async fn mark_chapter_read(state: State<'_, Arc<S>>, chapter_id: i64, read: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().mark_read(chapter_id, read);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn mark_previous(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64, read: bool) -> CmdResult<usize> {
    let st = state.inner().clone();
    run_blocking(move || {
        // Resolve by ID, not list index: the frontend's rendered index
        // can lag a background refresh, and an off-by-one there marked
        // the wrong range (or nothing).
        let chs = st.db().chapters(manga_id);
        let idx = chs.iter().position(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
        let ids = logic::previous_ids(&chs, idx);
        let n = ids.len();
        st.db().mark_ids(&ids, read);
        Ok(n)
    })
    .await
}

#[tauri::command]
pub async fn set_chapter_bookmark(state: State<'_, Arc<S>>, chapter_id: i64, bookmark: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_bookmark(chapter_id, bookmark);
        Ok(())
    })
    .await
}


#[tauri::command]
pub async fn get_reader_pages(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<Vec<String>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        // downloaded chapter reads offline (same as the egui build)
        if let Some(p) = st.chapter_path(&m, &ch) {
            if let Ok(v) = downloads::local_pages(&p) {
                if !v.is_empty() {
                    return Ok(v);
                }
            }
        }
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        src.pages(&m.key, &ch.key)
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NovelChapterDto {
    pub html: String,
}

/// Novel chapter text: downloaded `chapter.html` wins offline, else the
/// source's `parseChapter` output sanitised through the allowlist.
#[tauri::command]
pub async fn get_novel_chapter(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<NovelChapterDto> {
    let st = state.inner().clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(html) = downloads::local_text(&p) {
                return Ok(NovelChapterDto { html });
            }
        }
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        if !src.is_text() {
            anyhow::bail!("not a novel series");
        }
        let raw = src.chapter_text(&m.key, &ch.key)?;
        let clean = crate::noveltext::sanitize(&raw, &src.site_base(), &st.image_base());
        Ok(NovelChapterDto { html: clean })
    })
    .await
}

fn video_json(v: &crate::source::VideoEntry) -> serde_json::Value {
    serde_json::json!({
        "url": v.url,
        "title": v.title,
        "resolution": v.resolution,
        "preferred": v.preferred,
        "headers": v.headers,
        "subtitleTracks": v.subtitle_tracks.iter().map(|t| serde_json::json!({ "url": t.url, "lang": t.lang, "title": t.title })).collect::<Vec<_>>(),
        "audioTracks": v.audio_tracks.iter().map(|t| serde_json::json!({ "url": t.url, "lang": t.lang, "title": t.title })).collect::<Vec<_>>(),
        "timestamps": v.timestamps.iter().map(|t| serde_json::json!({ "start": t.start, "end": t.end, "name": t.name, "kind": t.kind })).collect::<Vec<_>>(),
        // mpv/ffmpeg args are filtered at use time (player/download), never trusted raw.
        "mpvArgs": v.mpv_args,
        "ffmpegArgs": v.ffmpeg_args,
    })
}

fn hoster_json(h: &crate::source::HosterEntry) -> serde_json::Value {
    serde_json::json!({
        "url": h.url,
        "name": h.name,
        "internalData": h.internal_data,
        "lazy": h.lazy,
        "videos": h.videos.as_ref().map(|vs| vs.iter().map(video_json).collect::<Vec<_>>()),
    })
}

/// Aniyomi step 1: list an episode's hosters (lazy ones carry no videos yet).
/// Downloaded episodes short-circuit to a single local pseudo-hoster.
#[tauri::command]
pub async fn get_episode_streams(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(v) = downloads::local_video(&p) {
                let local = crate::source::VideoEntry {
                    url: v.to_string_lossy().to_string(),
                    title: ch.name.clone(),
                    preferred: true,
                    subtitle_tracks: downloads::local_subtitles(&p)
                        .into_iter()
                        .map(|s| crate::source::TrackEntry { url: s.to_string_lossy().to_string(), lang: String::new(), title: String::new() })
                        .collect(),
                    ..Default::default()
                };
                return Ok(serde_json::json!({
                    "hosters": [hoster_json(&crate::source::HosterEntry { name: "Downloaded".into(), lazy: false, videos: Some(vec![local]), ..Default::default() })],
                    "downloaded": true,
                    "progressSecs": ch.progress_secs,
                }));
            }
        }
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        if !src.is_video() {
            anyhow::bail!("not an anime series");
        }
        st.ensure_server_running()?;
        let hosters = src.hosters(&m.key, &ch.key).context("couldn't reach the extension server — is it running? (Settings → Extension servers)")?;
        Ok(serde_json::json!({
            "hosters": hosters.iter().map(hoster_json).collect::<Vec<_>>(),
            "downloaded": false,
            "progressSecs": ch.progress_secs,
        }))
    })
    .await
}

/// Aniyomi step 2: resolve one hoster's videos on demand. The hoster JSON
/// round-trips opaquely through the frontend (its `internalData` is
/// extension state we never interpret).
#[tauri::command]
pub async fn get_hoster_videos(state: State<'_, Arc<S>>, manga_id: i64, hoster: serde_json::Value) -> CmdResult<Vec<serde_json::Value>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = st.db().manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        if !src.is_video() {
            anyhow::bail!("not an anime series");
        }
        let pair_list = |v: &serde_json::Value| -> Vec<(String, String)> {
            v.as_array()
                .map(|a| a.iter().filter_map(|x| x.as_array().and_then(|p| Some((p.first()?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string())))).collect())
                .unwrap_or_default()
        };
        let track_list = |v: &serde_json::Value| -> Vec<crate::source::TrackEntry> {
            v.as_array()
                .map(|a| a.iter().map(|t| crate::source::TrackEntry { url: t["url"].as_str().unwrap_or("").into(), lang: t["lang"].as_str().unwrap_or("").into(), title: t["title"].as_str().unwrap_or("").into() }).collect())
                .unwrap_or_default()
        };
        let h = crate::source::HosterEntry {
            url: hoster["url"].as_str().unwrap_or("").to_string(),
            name: hoster["name"].as_str().unwrap_or("").to_string(),
            internal_data: hoster["internalData"].as_str().unwrap_or("").to_string(),
            lazy: hoster["lazy"].as_bool().unwrap_or(false),
            videos: hoster["videos"].as_array().map(|arr| {
                arr.iter()
                    .map(|v| crate::source::VideoEntry {
                        url: v["url"].as_str().unwrap_or("").to_string(),
                        title: v["title"].as_str().unwrap_or("").to_string(),
                        resolution: v["resolution"].as_i64().unwrap_or(0),
                        headers: pair_list(&v["headers"]),
                        preferred: v["preferred"].as_bool().unwrap_or(false),
                        subtitle_tracks: track_list(&v["subtitleTracks"]),
                        audio_tracks: track_list(&v["audioTracks"]),
                        timestamps: v["timestamps"]
                            .as_array()
                            .map(|a| a.iter().map(|t| crate::source::TsEntry { start: t["start"].as_i64().unwrap_or(0), end: t["end"].as_i64().unwrap_or(0), name: t["name"].as_str().unwrap_or("").into(), kind: t["kind"].as_str().unwrap_or("").into() }).collect())
                            .unwrap_or_default(),
                        mpv_args: pair_list(&v["mpvArgs"]),
                        ffmpeg_args: pair_list(&v["ffmpegArgs"]),
                    })
                    .collect()
            }),
        };
        let videos = src.videos(&h)?;
        Ok(videos.iter().map(video_json).collect())
    })
    .await
}

#[tauri::command]
pub async fn set_episode_progress(state: State<'_, Arc<S>>, chapter_id: i64, secs: i64, duration_secs: i64, ended: bool, manga_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_episode_progress(chapter_id, secs, duration_secs, ended);
        // Episodes read to the end count toward trackers like chapters.
        let read_hit = ended || (duration_secs > 0 && secs * 10 >= duration_secs * 9);
        if read_hit {
            state::push_tracker_progress(&st, manga_id);
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_novel_reader(state: State<'_, Arc<S>>, id: i64, font_size: i64, line_height: f64, width: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_novel_reader(id, font_size, line_height, width);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_chapter_progress(state: State<'_, Arc<S>>, chapter_id: i64, page: i64, is_read: bool, manga_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_progress(chapter_id, page, is_read);
        if is_read {
            state::push_tracker_progress(&st, manga_id);
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_manga_reader(state: State<'_, Arc<S>>, id: i64, mode: String, rtl: bool, dual: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_manga_reader(id, &mode, rtl, dual);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn clear_manga_reader(state: State<'_, Arc<S>>, id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().clear_manga_reader(id);
        Ok(())
    })
    .await
}

/// Per-series anime Sub/Dub override: "sub" | "dub" | "auto" sets it,
/// "" (or anything else) clears it back to the global default.
#[tauri::command]
pub async fn set_manga_audio_pref(state: State<'_, Arc<S>>, id: i64, pref: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        match pref.trim().to_lowercase().as_str() {
            "sub" | "dub" | "auto" => db.set_manga_audio_pref(id, pref.trim().to_lowercase().as_str()),
            _ => db.clear_manga_audio_pref(id),
        }
        Ok(())
    })
    .await
}

/// Per-series anime quality override ("2160" | "1080" | "720" | "480" |
/// "360" | "auto"); "" (or anything else) clears it back to the global
/// default (Settings → Reader/Player).
#[tauri::command]
pub async fn set_manga_quality_pref(state: State<'_, Arc<S>>, id: i64, pref: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        let v = pref.trim().to_lowercase();
        if crate::source::valid_quality_pref(&v) {
            db.set_manga_quality_pref(id, &v);
        } else {
            db.clear_manga_quality_pref(id);
        }
        Ok(())
    })
    .await
}

// ---- downloads ----

#[tauri::command]
pub async fn queue_chapter_download(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<usize> {
    let st = state.inner().clone();
    let st2 = st.clone();
    let added = run_blocking(move || {
        let st = st2;
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        state::queue_chapter_rows(&st, &m, vec![ch])
    })
    .await?;
    state::pump_downloads(st.clone());
    Ok(added)
}

#[tauri::command]
pub async fn delete_chapter_download(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        // Delete from the series' own partition folder (and the legacy
        // other-partition folder if a copy is somehow still there).
        let own = st.manga_dl_dir(&m);
        let other = st.manga_dir_for(&m.source, &m.title, !m.hidden);
        for dir in [own, other].into_iter().flatten() {
            downloads::delete_chapter(&dir, &ch.scanlator, &ch.name)?;
        }
        st.db().sync_mark_downloaded(ch.id, false);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn bulk_download(state: State<'_, Arc<S>>, manga_id: i64, mode: String) -> CmdResult<usize> {
    let st = state.inner().clone();
    let st2 = st.clone();
    let added = run_blocking(move || {
        let st = st2;
        let (m, chs) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let all = db.chapters(manga_id); // newest first
            let pick: Vec<db::Chapter> = match mode.as_str() {
                "next1" => all.iter().rev().filter(|c| !c.read).take(1).cloned().collect(),
                "next5" => all.iter().rev().filter(|c| !c.read).take(5).cloned().collect(),
                "next10" => all.iter().rev().filter(|c| !c.read).take(10).cloned().collect(),
                "unread" => all.iter().rev().filter(|c| !c.read).cloned().collect(),
                _ => all.iter().rev().cloned().collect(),
            };
            (m, pick)
        };
        if m.hidden && !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        state::queue_chapter_rows(&st, &m, chs)
    })
    .await?;
    state::pump_downloads(st.clone());
    Ok(added)
}


#[tauri::command]
pub async fn get_downloads(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    guard_scope(&st, hidden).map_err(|e| e.to_string())?;
    let all = state::snapshot_jobs(&st);
    let jobs: Vec<_> = all.into_iter().filter(|j| j["hidden"].as_bool().unwrap_or(false) == hidden).collect();
    // Pause state per scope: main follows the global queue pause; Hidden
    // has no global switch of its own, so report "paused" when every
    // Hidden job is paused (the tab's Pause/Resume button derives from it).
    let paused = if hidden {
        !jobs.is_empty() && jobs.iter().all(|j| j["paused"].as_bool().unwrap_or(false))
    } else {
        st.dl_paused.load(AO::SeqCst)
    };
    Ok(serde_json::json!({
        "jobs": jobs,
        "paused": paused,
        "dlDir": st.dl_root_for(hidden).to_string_lossy().to_string(),
        "mainDlDir": st.dl_dir(),
        "hiddenDlDir": st.hidden_dl_dir(),
    }))
}

/// Restart a job outside the pump (resume / retry / unpause): bump its
/// worker generation so a still-dying previous worker's finish is
/// ignored (see DlJob::gen), swap in a fresh Progress (cancel cleared,
/// byte counts preserved for the display until the worker reseeds
/// them), and re-queue it for the pump.
fn restart_download_job(j: &mut state::DlJob) {
    let (bd, bt) = (j.prog.bytes_done.load(AO::SeqCst), j.prog.bytes_total.load(AO::SeqCst));
    j.gen += 1;
    j.prog = Arc::new(crate::downloads::Progress::default());
    j.prog.bytes_done.store(bd, AO::SeqCst);
    j.prog.bytes_total.store(bt, AO::SeqCst);
    j.error.clear();
    j.state = "queued".into();
}

#[tauri::command]
pub async fn set_downloads_paused(state: State<'_, Arc<S>>, paused: bool, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    guard_scope(&st, hidden).map_err(|e| e.to_string())?;
    if hidden {
        // Hidden scope pauses/resumes ONLY Hidden jobs (per-job pause); the
        // main app's global pause flag is untouched.
        let mut q = st.dl_queue.lock().unwrap();
        for j in q.iter_mut().filter(|j| j.hidden) {
            if paused {
                j.user_paused = true;
                j.override_pause = false;
                if j.state == "running" {
                    j.prog.cancel.store(true, AO::SeqCst);
                    j.state = "paused".into();
                } else if j.state == "queued" {
                    j.state = "paused".into();
                }
            } else {
                j.user_paused = false;
                j.override_pause = false;
                if j.state == "paused" || j.prog.cancel.load(AO::SeqCst) {
                    restart_download_job(j);
                }
            }
        }
        drop(q);
        if !paused {
            state::pump_downloads(st.clone());
        }
        state::emit_jobs(&st.app, &st);
        return Ok(());
    }
    st.dl_paused.store(paused, AO::SeqCst);
    if paused {
        let q = st.dl_queue.lock().unwrap();
        for j in q.iter().filter(|j| j.state == "running") {
            j.prog.cancel.store(true, AO::SeqCst);
        }
    } else {
        // Global unpause: per-episode resume overrides are moot now, and
        // Resume-all also clears per-job pauses in this scope (the header
        // button promises to resume everything paused here — including
        // downloads paused individually).
        for j in st.dl_queue.lock().unwrap().iter_mut() {
            j.override_pause = false;
            if !j.hidden {
                j.user_paused = false;
                if j.state == "paused" || j.prog.cancel.load(AO::SeqCst) {
                    restart_download_job(j);
                }
            }
        }
        state::pump_downloads(st.clone());
    }
    state::emit_jobs(&st.app, &st);
    Ok(())
}

// ---- LAN screencast (cast.rs) ----

#[tauri::command]
pub async fn cast_start(state: State<'_, Arc<S>>) -> CmdResult<crate::cast::CastStatus> {
    let st = state.inner().clone();
    crate::cast::start(&st).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn cast_stop(state: State<'_, Arc<S>>) -> CmdResult<crate::cast::CastStatus> {
    let st = state.inner().clone();
    Ok(crate::cast::stop(&st))
}

#[tauri::command]
pub async fn cast_status(state: State<'_, Arc<S>>) -> CmdResult<crate::cast::CastStatus> {
    Ok(state.cast.status())
}

#[tauri::command]
pub async fn cast_set_fps(state: State<'_, Arc<S>>, fps: u32) -> CmdResult<crate::cast::CastStatus> {
    let st = state.inner().clone();
    Ok(crate::cast::set_fps(&st, fps))
}

/// Find DLNA/UPnP MediaRenderer TVs on the LAN (SSDP, ~3.5s scan).
#[tauri::command]
pub async fn cast_discover() -> CmdResult<Vec<crate::cast::DiscoveredDevice>> {
    run_blocking(crate::cast::discover).await
}

/// Push the live cast stream URL to a discovered TV (DLNA AVTransport).
#[tauri::command]
pub async fn cast_to_device(state: State<'_, Arc<S>>, control_url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || crate::cast::push_to_device(&st, &control_url)).await
}

#[tauri::command]
pub async fn cancel_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(pos) = q.iter().position(|j| j.id == id) {
            // Cancel is immediate and final on the FIRST click: flag the
            // worker to stop at its next checkpoint AND drop the job from
            // the queue right away. The old flow only set the flag for
            // running jobs and left removal to finish_download — which
            // resurrects the job as "paused"/"queued" whenever the global
            // pause or a stale per-job pause is on, so one Cancel click
            // read as "it only paused" and needed a second click. A
            // worker whose job is already gone finishes as a no-op in
            // finish_download (its partial _tmp folder stays for a later
            // re-download/resume).
            q[pos].prog.cancel.store(true, AO::SeqCst);
            q.remove(pos);
        }
    }
    state::emit_jobs(&st.app, &st);
    state::pump_downloads(st.clone());
    Ok(())
}

#[tauri::command]
pub async fn cancel_all_downloads(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    guard_scope(&st, hidden).map_err(|e| e.to_string())?;
    {
        let mut q = st.dl_queue.lock().unwrap();
        // Same immediate-cancel semantics as cancel_download: flag the
        // running workers to stop, then drop every job in this scope
        // (running ones finish as no-ops in finish_download).
        for j in q.iter().filter(|j| j.state == "running" && j.hidden == hidden) {
            j.prog.cancel.store(true, AO::SeqCst);
        }
        q.retain(|j| j.hidden != hidden);
    }
    state::emit_jobs(&st.app, &st);
    state::pump_downloads(st.clone());
    Ok(())
}

#[tauri::command]
pub async fn retry_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(j) = q.iter_mut().find(|j| j.id == id) {
            j.user_paused = false;
            j.override_pause = false;
            restart_download_job(j);
        }
    }
    state::pump_downloads(st.clone());
    Ok(())
}

/// Pause ONE download (Todo.md): a running job is cancelled back to the
/// paused-waiting state (its _tmp partials resume on Resume); a queued job
/// simply stops being pumped until resumed.
#[tauri::command]
pub async fn pause_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(j) = q.iter_mut().find(|j| j.id == id) {
            j.user_paused = true;
            j.override_pause = false;
            if j.state == "running" {
                j.prog.cancel.store(true, AO::SeqCst);
                j.state = "paused".into();
            } else if j.state == "queued" {
                j.state = "paused".into();
            }
        }
    }
    state::emit_jobs(&st.app, &st);
    Ok(())
}

#[tauri::command]
pub async fn resume_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(j) = q.iter_mut().find(|j| j.id == id) {
            j.user_paused = false;
            // Resuming THIS episode works even while the global pause is
            // on: the pump may run override jobs despite dl_paused.
            j.override_pause = true;
            // Restart under a fresh generation when paused or dying
            // (cancel requested but worker not yet exited): the stale
            // worker's finish must not remove this resumed run.
            if j.state == "paused" || j.prog.cancel.load(AO::SeqCst) {
                restart_download_job(j);
            }
        }
    }
    state::pump_downloads(st.clone());
    state::emit_jobs(&st.app, &st);
    Ok(())
}

/// Reorder this section's jobs in the queue (Downloads-tab drag & drop):
/// `ids` is the section's job ids in their new priority order. Queue
/// order is the start order the pump uses, so earlier = downloads first.
/// Only this partition's slots in the shared queue are permuted (the
/// other section's jobs keep their exact positions); ids that are gone
/// or unknown are skipped, and jobs missing from `ids` (queued by a
/// race) keep their relative order after the listed ones.
#[tauri::command]
pub async fn reorder_downloads(state: State<'_, Arc<S>>, ids: Vec<u64>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    guard_scope(&st, hidden).map_err(|e| e.to_string())?;
    {
        let mut q = st.dl_queue.lock().unwrap();
        let slots: Vec<usize> = q
            .iter()
            .enumerate()
            .filter(|(_, j)| j.hidden == hidden)
            .map(|(i, _)| i)
            .collect();
        let mut cur: Vec<u64> = slots.iter().map(|&i| q[i].id).collect();
        for (k, want) in ids.iter().enumerate() {
            if k >= slots.len() {
                break;
            }
            if cur[k] == *want {
                continue;
            }
            if let Some(pos) = cur[k..].iter().position(|x| x == want) {
                q.swap(slots[k], slots[k + pos]);
                cur.swap(k, k + pos);
            }
        }
    }
    state::emit_jobs(&st.app, &st);
    state::pump_downloads(st.clone());
    Ok(())
}


// ---- import downloaded ----

#[tauri::command]
pub async fn import_downloaded(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<String> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let r = import_downloaded_blocking(&st, hidden);
        if let Ok(_) = &r {
            // Files that just appeared count as fresh download events.
            let root = st.dl_root_for(hidden);
            let db = st.db();
            for m in db.all_manga() {
                let Some(dir) = st.manga_dl_dir_any(&m) else { continue };
                let chs = db.chapters(m.id);
                let list: Vec<(i64, String, String)> = chs.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
                let on_disk = downloads::downloaded_set(&dir, &list);
                for c in chs {
                    if on_disk.contains(&c.id) && db.sync_dl_ts(m.id, c.id).is_none() {
                        db.sync_mark_downloaded(c.id, true);
                    }
                }
            }
            let _ = root;
        }
        r
    })
    .await
}

pub fn import_downloaded_blocking(state: &Arc<AppState>, hidden: bool) -> anyhow::Result<String> {
    use tauri::Emitter;
    let app = state.app.clone();
    let root = state.dl_root_for(hidden);
    let emit = |done: usize, total: usize, label: &str| {
        let _ = app.emit(
            "import-progress",
            serde_json::json!({ "done": done, "total": total, "label": label }),
        );
    };
    emit(0, 0, "Scanning downloads…");
    let found = downloads::scan_downloaded_series(&root);
    let total = found.len();
    // Partition-scoped: a folder under the Hidden root only ever matches /
    // creates Hidden rows (and vice versa for the main root).
    let known: Vec<(String, String, bool, String)> = state
        .db()
        .all_manga()
        .into_iter()
        .filter(|m| m.hidden == hidden)
        .map(|m| (m.source.clone(), downloads::valid_filename(&m.title).to_lowercase(), m.favorite, m.title.clone()))
        .collect();
    let saved_map: Vec<(String, String)> = state
        .db()
        .all_sources()
        .into_iter()
        .map(|(id, name, lang)| (format!("{} ({})", name, lang.to_uppercase()).to_lowercase(), id))
        .collect();
    let live_map: Vec<(String, String)> = state
        .sources
        .lock()
        .unwrap()
        .iter()
        .filter_map(|s| state.source_dir_name(&s.id).map(|d| (d.to_lowercase(), s.id.clone())))
        .collect();
    let mut src_cache: HashMap<String, Option<Arc<dyn Source>>> = HashMap::new();
    for dir in live_map.iter().chain(saved_map.iter()) {
        src_cache.entry(dir.0.clone()).or_insert_with(|| state.source(&dir.1));
    }
    src_cache.entry("mangadex (en)".into()).or_insert_with(|| state.source("mangadex"));
    let mut added: Vec<String> = vec![];
    let mut unresolved: Vec<String> = vec![];
    for (i, s) in found.iter().enumerate() {
        emit(i, total, &format!("{} — {}", s.source_dir, s.title_dir));
        let src_key = s.source_dir.to_lowercase();
        let want_id = live_map.iter().chain(saved_map.iter()).find(|(d, _)| *d == src_key).map(|(_, id)| id.clone());
        let matches: Vec<&(String, String, bool, String)> = known
            .iter()
            .filter(|(src, ttl, _, _)| ttl == &s.title_dir.to_lowercase() && want_id.as_deref() == Some(src.as_str()))
            .collect();
        if let Some((_, _, favorite, title)) = matches.iter().find(|m| m.2).or_else(|| matches.first()) {
            if !favorite {
                added.push(title.clone());
            }
            continue;
        }
        let Some(src) = src_cache.get(&src_key).cloned().flatten() else {
            unresolved.push(s.title_dir.clone());
            continue;
        };
        match src.resolve_by_title(&s.title_dir) {
            Ok(Some(entry)) => {
                let stored = want_id.as_ref().and_then(|sid| {
                    // Use the app's own guarded connection: opening a second
                    // SQLite connection here deadlocks/hangs against the
                    // main one (the "keeps loading forever" import bug).
                    let db = state.db();
                    let id = db.upsert_manga_scoped(sid, &entry, hidden).ok()?;
                    db.set_favorite(id, true);
                    db.update_details(id, &entry);
                    Some(entry.title.clone())
                });
                match stored {
                    Some(t) => added.push(t),
                    None => unresolved.push(s.title_dir.clone()),
                }
            }
            _ => unresolved.push(s.title_dir.clone()),
        }
    }
    emit(total, total, "");

    if total == 0 {
        return Ok(format!("No downloaded chapters found in {} (check Settings → Downloads → Folder).", root.display()));
    }
    {
        let db = state.db();
        let live = db.all_manga();
        let by_title: std::collections::HashMap<&str, i64> =
            live.iter().filter(|m| !m.favorite && m.hidden == hidden).map(|m| (m.title.as_str(), m.id)).collect();
        for title in &added {
            if let Some(id) = by_title.get(title.as_str()) {
                db.set_favorite(*id, true);
            }
        }
    }
    let mut parts: Vec<String> = vec![];
    if !added.is_empty() {
        parts.push(format!("Added {} series to your library: {}", added.len(), added.join(", ")));
    }
    if !unresolved.is_empty() {
        parts.push(format!("{} folder(s) had no exact match on their extension: {}", unresolved.len(), unresolved.join(", ")));
    }
    Ok(if parts.is_empty() {
        format!("Checked {total} downloaded series — all already in your library.")
    } else {
        parts.join(" · ")
    })
}

// ---- recents / history / stats ----

/// Recents "new chapters since" baseline for a partition. Hidden falls
/// back to the main baseline until its own first library update stamps one
/// (avoids treating the whole Hidden backlog as brand-new).
fn recents_since(db: &Db, hidden: bool) -> i64 {
    let key = if hidden { "last_library_update_hidden" } else { "last_library_update" };
    db.setting(key)
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| if hidden { db.setting("last_library_update").and_then(|s| s.parse::<i64>().ok()) } else { None })
        .unwrap_or(0)
}

#[tauri::command]
pub async fn get_recents(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<RecentDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let db = st.db();
        let since = recents_since(&db, hidden);
        Ok(db.recents_scoped(since, hidden).iter().map(RecentDto::from).collect())
    })
    .await
}

#[tauri::command]
pub async fn get_history(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<HistoryDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        Ok(st.db().history_scoped(hidden).iter().map(HistoryDto::from).collect())
    })
    .await
}

/// Dismiss one Recents entry (the card's × button): hides that exact
/// entry (keyed by its timestamp) until the series has newer activity.
#[tauri::command]
pub async fn recents_dismiss(state: State<'_, Arc<S>>, manga_id: i64, when: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().dismiss_recent(manga_id, when);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn get_stats(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<StatsDto> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let mut s = st.db().stats_scoped(hidden);
        let root = st.dl_root_for(hidden);
        s.downloaded_chapters = downloads::scan_downloaded_series(&root).iter().map(|x| x.chapters as i64).sum();
        Ok(StatsDto::from(&s))
    })
    .await
}

// ---- hidden ----



#[tauri::command]
pub async fn hidden_status(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    Ok(serde_json::json!({
        "hasPin": st.db().has_hidden_pin(),
        "unlocked": st.hidden_unlocked.load(AO::SeqCst),
    }))
}

#[tauri::command]
pub async fn set_hidden_pin(state: State<'_, Arc<S>>, pin: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        if pin.trim().is_empty() {
            anyhow::bail!("PIN must not be empty.");
        }
        st.db().set_hidden_pin(pin.trim());
        st.hidden_unlocked.store(true, AO::SeqCst);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn verify_hidden_pin(state: State<'_, Arc<S>>, pin: String) -> CmdResult<bool> {
    let st = state.inner().clone();
    run_blocking(move || {
        let ok = st.db().verify_hidden_pin(pin.trim());
        if ok {
            st.hidden_unlocked.store(true, AO::SeqCst);
        }
        Ok(ok)
    })
    .await
}

#[tauri::command]
pub async fn lock_hidden(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.hidden_unlocked.store(false, AO::SeqCst);
    Ok(())
}

#[tauri::command]
pub async fn clear_hidden_pin(state: State<'_, Arc<S>>, current_pin: String) -> CmdResult<bool> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        if !db.verify_hidden_pin(current_pin.trim()) {
            return Ok(false);
        }
        db.clear_hidden_pin();
        st.hidden_unlocked.store(false, AO::SeqCst);
        Ok(true)
    })
    .await
}


// ---- library-wide updates ----

#[tauri::command]
pub async fn update_library(state: State<'_, Arc<S>>, hidden_scope: Option<bool>, kind: Option<String>) -> CmdResult<String> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let base = recents_since(&st.db(), hidden);
        let stamp_key = if hidden { "last_library_update_hidden" } else { "last_library_update" };
        // Each kind keeps its own "last updated" stamp (falls back to the
        // shared baseline), so updating one never skips another's new items.
        let stamp_of = |k: &str| {
            st.db().setting(&format!("{stamp_key}_{k}")).and_then(|s| s.parse::<i64>().ok()).unwrap_or(base)
        };
        let mut updated = 0usize;
        let mut queued = 0usize;
        // Partition-scoped: the main app's Update never touches Hidden
        // series (not even their chapter fetches), and vice versa.
        let all: Vec<_> = st.db().library().into_iter().filter(|m| m.hidden == hidden).collect();
        let lib: Vec<_> = all.iter().filter(|m| kind.as_deref().map_or(true, |k| m.kind == k)).collect();
        // Snapshot fetch tasks (brief DB reads), scrape ALL series'
        // chapter lists concurrently (bounded), then save sequentially.
        let mut tasks: Vec<(i64, Arc<dyn Source>, String)> = vec![];
        for m in &lib {
            let Some(full) = st.db().manga(m.id) else { continue };
            let Some(src) = st.source(&full.source) else { continue };
            tasks.push((m.id, src, full.key.clone()));
        }
        let scraped = parallel_map_bounded(&tasks, 6, |(_, src, key)| src.chapters(key).ok());
        for ((id, _, _), chs) in tasks.iter().zip(scraped) {
            if let Some(chs) = chs {
                let _ = st.db().save_chapters(*id, &chs);
                updated += 1;
            }
        }
        for m in &lib {
            queued += state::queue_auto_downloads(&st, m.id, stamp_of(&m.kind));
        }
        let now = db::now();
        for k in ["manga", "novel", "anime"] {
            if kind.as_deref().map_or(true, |x| x == k) {
                st.db().set_setting(&format!("{stamp_key}_{k}"), &now.to_string());
            }
        }
        // Recents' "new since" baseline: the oldest stamp among the kinds
        // actually in the library.
        let oldest = all.iter().map(|m| stamp_of(&m.kind)).min().unwrap_or(now);
        st.db().set_setting(stamp_key, &oldest.to_string());
        if queued > 0 {
            state::pump_downloads(st.clone());
        }
        Ok(format!(
            "Library updated · {} titles checked{}",
            updated,
            if queued > 0 { format!(" · auto-downloaded {queued} new chapter(s)") } else { String::new() }
        ))
    })
    .await
}

#[tauri::command]
pub async fn refresh_library_meta(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<String> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let mut ok = 0usize;
        let mut failed = 0usize;
        let lib: Vec<_> = st.db().library().into_iter().filter(|m| m.hidden == hidden).collect();
        // Fetch phase in parallel (details + cover per series); the
        // apply phase (folder rename + DB write) stays sequential.
        let mut tasks: Vec<(i64, Arc<dyn Source>, db::Manga)> = vec![];
        for m in &lib {
            let (full, src) = {
                let db = st.db();
                let Some(full) = db.manga(m.id) else { failed += 1; continue };
                let Some(src) = st.source(&full.source) else { failed += 1; continue };
                (full, src)
            };
            tasks.push((m.id, src, full));
        }
        let fetched = parallel_map_bounded(&tasks, 6, |(_, src, full)| {
            logic::refresh_meta_title(&**src, &full.key, &full.title, full.cover.clone()).ok().map(|(e, _)| e)
        });
        for ((id, _, _), entry) in tasks.iter().zip(fetched) {
            match entry {
                Some(e) => {
                    // A failed folder rename counts as failed (details
                    // were NOT applied — apply_details renames first).
                    match apply_details(&st, *id, &e) {
                        Ok(()) => ok += 1,
                        Err(_) => failed += 1,
                    }
                }
                None => failed += 1,
            }
        }
        // Importing already-downloaded files rides along with the refresh
        // (the standalone Import button is gone), then the cover cache is
        // pruned to library covers only.
        let import_note: String;
        match import_downloaded_blocking(&st, hidden) {
            Ok(msg) => {
                let db = st.db();
                for m in db.all_manga() {
                    let Some(dir) = st.manga_dl_dir_any(&m) else { continue };
                    let chs = db.chapters(m.id);
                    let list: Vec<(i64, String, String)> = chs
                        .iter()
                        .map(|c| (c.id, c.scanlator.clone(), c.name.clone()))
                        .collect();
                    let on_disk = downloads::downloaded_set(&dir, &list);
                    for c in chs {
                        if on_disk.contains(&c.id) && db.sync_dl_ts(m.id, c.id).is_none() {
                            db.sync_mark_downloaded(c.id, true);
                        }
                    }
                }
                import_note = format!("; {msg}");
            }
            Err(e) => import_note = format!("; import failed: {e}"),
        }
        crate::covers::prune(&st.db().library_cover_urls());
        Ok(if failed == 0 {
            format!("Refreshed {ok} titles{import_note}")
        } else {
            format!("Refreshed {ok} of {} titles ({failed} failed — offline or source error){import_note}", ok + failed)
        })
    })
    .await
}

// ---- browse ----

fn entries_dto(state: &AppState, source_id: &str, items: Vec<MangaEntry>, hidden_scope: bool) -> Vec<EntryDto> {
    let (lib_keys, hidden) = {
        let db = state.db();
        db.library_and_hidden_keys()
    };
    entries_dto_with_keys(source_id, items, &lib_keys, &hidden, hidden_scope)
}

fn entries_dto_with_keys(source_id: &str, items: Vec<MangaEntry>, lib_keys: &HashSet<(String, String)>, hidden: &HashSet<(String, String)>, hidden_scope: bool) -> Vec<EntryDto> {
    // Entries belonging to the OTHER partition are filtered out (a series
    // that lives in Hidden never surfaces in main Browse, and vice versa);
    // "in library" is judged against the caller's own partition.
    let (own, other) = if hidden_scope { (hidden, lib_keys) } else { (lib_keys, hidden) };
    items
        .into_iter()
        .filter(|e| !other.contains(&db::canonical_key(source_id, &e.title)))
        .map(|e| {
            let mut d = EntryDto::from(&e);
            d.in_library = own.contains(&db::canonical_key(source_id, &e.title));
            d
        })
        .collect()
}

#[tauri::command]
pub async fn list_sources(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<SourceDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        let sets = state::partition_sets(&st);
        Ok(st
            .load_sources_blocking()
            .iter()
            .filter(|s| state::source_is_hidden(s, &sets) == hidden)
            .map(|s| {
                let mut d = SourceDto::from(s);
                d.hidden = state::source_is_hidden(s, &sets);
                d
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn browse_listing(state: State<'_, Arc<S>>, source_id: String, mode: String, query: String, page: u32, hidden_scope: Option<bool>) -> CmdResult<ListingDto> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        guard_source_scope(&st, &source_id, hidden)?;
        let src = st.source(&source_id).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let (items, has_next) = match mode.as_str() {
            "latest" => src.latest(page)?,
            "search" => src.search(&query, page)?,
            _ => src.popular(page)?,
        };
        Ok(ListingDto { entries: entries_dto(&st, &source_id, items, hidden), has_next })
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalHit {
    pub source_name: String,
    pub source_id: String,
    pub entry: EntryDto,
}

#[tauri::command]
pub async fn global_search(state: State<'_, Arc<S>>, query: String, hidden_scope: Option<bool>) -> CmdResult<Vec<GlobalHit>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        // Todo.md: MangaDex is no longer searched by default — global
        // search covers the installed sources only. Partition-scoped: a
        // Hidden search never queries (or surfaces results from) main
        // sources, and vice versa.
        let sets = state::partition_sets(&st);
        let jobs: Vec<SourceInfo> = st
            .sources
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.id != "mangadex" && state::source_is_hidden(s, &sets) == hidden)
            .cloned()
            .collect();
        // Key sets computed ONCE for the whole search (was 2 full manga
        // scans per source via entries_dto).
        let (lib_keys, hidden_keys) = {
            let db = st.db();
            db.library_and_hidden_keys()
        };
        let per_source = parallel_map_bounded(&jobs, 6, |s| -> Vec<GlobalHit> {
            let Some(src) = st.source(&s.id) else { return vec![] };
            let items = src.search(&query, 1).map(|(items, _)| items).unwrap_or_default();
            entries_dto_with_keys(&s.id, items, &lib_keys, &hidden_keys, hidden)
                .into_iter()
                .map(|e| GlobalHit { source_name: s.name.clone(), source_id: s.id.clone(), entry: e })
                .collect()
        });
        Ok(per_source.into_iter().flatten().collect())
    })
    .await
}


// ---- extensions / stores ----

#[tauri::command]
pub async fn list_extensions(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<ExtDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        // Refresh the live source list first: package→partition ownership
        // is derived from its sources. Installed state is PER SECTION: a
        // package installed in the other section (the server install itself
        // is shared plumbing) reads as NOT installed here — the row stays
        // with an Install button, and installing claims it for this section.
        let all_sources = st.load_sources_blocking();
        let sets = state::partition_sets(&st);
        // One row per package: the latest version across all stores
        // (Todo.md) — older duplicates are filtered out.
        let mut e = suwayomi::dedupe_latest_exts(suwayomi::list_extensions(&st.base())?);
        // Opportunistically persist the server's pkg→source mapping (only
        // ids not learned yet) so later source loads carry ext_pkg, and heal
        // package marks for sources moved before mapping existed: a package
        // whose every known source is Hidden-marked gets the Hidden mark
        // (and loses it again once any source is back in main).
        {
            let known = st.db().source_ext_pkgs();
            let db = st.db();
            for x in &e {
                for sid in &x.source_ids {
                    if !known.contains_key(sid) {
                        db.set_source_ext_pkg(sid, &x.pkg);
                    }
                }
                if !x.source_ids.is_empty() {
                    let any_hidden = x.source_ids.iter().any(|sid| sets.sources.contains(sid));
                    let all_hidden = x.source_ids.iter().all(|sid| sets.sources.contains(sid));
                    let marked = sets.comics.contains(&x.pkg);
                    // Partial knowledge (some ids marked, some not) leaves
                    // the existing mark untouched — it may be an install-time
                    // claim whose per-source marks were never all learned.
                    if all_hidden && !marked {
                        db.set_extension_mark_only(&x.pkg, "comics", true);
                    } else if !any_hidden && marked {
                        db.set_extension_mark_only(&x.pkg, "comics", false);
                    }
                }
            }
        }
        for x in e.iter_mut() {
            if !x.installed {
                continue;
            }
            // Sources this package provides: server-reported if probed,
            // else the live list (ext_pkg filled from persisted mappings).
            let mut ids: Vec<String> = x.source_ids.clone();
            if ids.is_empty() {
                ids = all_sources.iter().filter(|s| s.ext_pkg == x.pkg).map(|s| s.id.clone()).collect();
            }
            let owned_here = if ids.is_empty() {
                sets.comics.contains(&x.pkg) == hidden
            } else {
                ids.iter().any(|id| (sets.sources.contains(id) || sets.comics.contains(&x.pkg)) == hidden)
            };
            if !owned_here {
                x.installed = false;
                x.has_update = false;
            }
        }
        e.sort_by(|a, b| b.installed.cmp(&a.installed).then(a.lang.cmp(&b.lang)).then(a.name.cmp(&b.name)));
        Ok(e.iter().map(ExtDto::from).collect())
    })
    .await
}

#[tauri::command]
pub async fn extension_action(state: State<'_, Arc<S>>, pkg: String, action: String, apk_url: Option<String>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        // Snapshot live comics source ids before install/update: ids that
        // appear afterwards belong to this package (the install-time diff —
        // needed because server source lists carry no ext_pkg).
        let mut before: HashSet<String> = if action == "uninstall" {
            HashSet::new()
        } else {
            st.sources.lock().unwrap().iter().filter(|s| s.id.starts_with("tachidesk:")).map(|s| s.id.clone()).collect()
        };
        if before.is_empty() && action != "uninstall" {
            // Live list never loaded (or server had no comics sources yet):
            // snapshot the server's current set so the diff below can't
            // misattribute pre-existing sources to this package.
            before = st.load_sources_blocking().into_iter().filter(|s| s.id.starts_with("tachidesk:")).map(|s| s.id).collect();
        }
        suwayomi::extension_action(&st.base(), &pkg, &action, apk_url.as_deref().filter(|s| !s.trim().is_empty()))?;
        // Record which section the package now belongs to (the server
        // install itself is shared infrastructure; the partition mark is
        // what keeps it separate per section).
        if action == "uninstall" {
            st.db().clear_hidden_marks_for_pkg(&pkg, "comics");
        } else {
            let after = st.load_sources_blocking();
            // Learn this package's source ids: server-reported mapping
            // first, install-time diff as fallback.
            let mut learned: Vec<String> = suwayomi::list_extensions(&st.base())
                .ok()
                .and_then(|exts| exts.into_iter().find(|x| x.pkg == pkg).map(|x| x.source_ids))
                .unwrap_or_default();
            if learned.is_empty() {
                learned = after.iter().map(|s| s.id.clone()).filter(|id| id.starts_with("tachidesk:") && !before.contains(id)).collect();
            }
            state::mark_extension_scope(&st, &pkg, "comics", hidden, &learned);
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn list_stores(state: State<'_, Arc<S>>) -> CmdResult<Vec<StoreDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        if !st.server_ready() {
            return Ok(vec![]);
        }
        Ok(suwayomi::list_stores(&st.base())?.iter().map(StoreDto::from).collect())
    })
    .await
}

#[tauri::command]
pub async fn add_store(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    let url = url.trim().to_string();
    run_blocking(move || {
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        suwayomi::add_store(&st.base(), &url)?;
        // Remember it as the user's own choice so it persists across restarts.
        st.db().add_user_store(&url);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn remove_store(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    let url = url.trim().to_string();
    run_blocking(move || {
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        suwayomi::remove_store(&st.base(), &url)?;
        st.db().remove_user_store(&url);
        Ok(())
    })
    .await
}

// ---- server management ----

#[tauri::command]
pub async fn server_install(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    // Propagate the busy error: silently returning Ok made the click look
    // dead (success toast, but nothing ever installed).
    st.srv.install().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn server_update(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    if !st.srv.installed() {
        return Err("the extension server is not installed yet — download and set it up first".into());
    }
    // run_blocking: update→stop used reqwest::blocking inline on this async
    // task; dropping that client panics ("Cannot drop a runtime…") and the
    // invoke never settles — the click appeared to do nothing.
    run_blocking(move || {
        st.srv.update()?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn server_start(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    if !st.srv.installed() {
        return Err("the extension server is not installed yet — download and set it up first".into());
    }
    st.srv.start();
    Ok(())
}

#[tauri::command]
pub async fn server_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    // run_blocking: stop() probes/kills via blocking calls — must not run
    // on the async runtime (see server_update).
    run_blocking(move || {
        st.srv.stop();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn server_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.srv.stop();
        st.srv.start();
        Ok(())
    })
    .await
}

// ---- sync (managed Syncthing) management ----

#[tauri::command]
pub async fn sync_set_scope(state: State<'_, Arc<S>>, mode: String, extension: String, selected: Vec<String>) -> CmdResult<SyncDto> {
    let st = state.inner().clone();
    let mode = mode.trim().to_string();
    let extension = extension.trim().to_string();
    run_blocking(move || {
        {
            let db = st.db();
            db.set_setting("sync_scope_mode", &mode);
            db.set_setting("sync_scope_extension", &extension);
            db.set_setting("sync_scope_selected", &crate::syncdoc::encode_selected(&selected));
        }
        // Restrict the opt-in files folder to the new scope.
        if st.sync_m.share_files() {
            let scope = {
                let db = st.db();
                state::sync_scope(&db)
            };
            let names = st.source_dir_names_map();
            let db = st.db();
            st.sync_m.write_stignore(&db, &scope, |sid| names.get(sid).cloned().unwrap_or_else(|| sid.to_string()));
        }
        Ok(SyncDto::from_manager(&st.sync_m, st.sync_enabled.load(AO::SeqCst), &state::sync_scope_view(&st)))
    })
    .await
}

#[tauri::command]
pub async fn sync_set_share_files(state: State<'_, Arc<S>>, on: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_setting("sync_share_files", if on { "1" } else { "0" });
        if on {
            let scope = {
                let db = st.db();
                state::sync_scope(&db)
            };
            let names = st.source_dir_names_map();
            let db = st.db();
            st.sync_m.write_stignore(&db, &scope, |sid| names.get(sid).cloned().unwrap_or_else(|| sid.to_string()));
        }
        st.sync_m.set_share_files_now(on)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn sync_install(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.sync_m.install();
    Ok(())
}

#[tauri::command]
pub async fn sync_start(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.sync_m.start();
    Ok(())
}

#[tauri::command]
pub async fn sync_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    // run_blocking: stop() polls is_up via reqwest::blocking — same
    // async-runtime drop panic as server_stop if run inline here.
    run_blocking(move || {
        st.sync_m.stop();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn sync_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.sync_m.stop();
        st.sync_m.start();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn sync_add_device(state: State<'_, Arc<S>>, device_id: String) -> CmdResult<String> {
    let st = state.inner().clone();
    let id = device_id.trim().to_string();
    run_blocking(move || {
        let canon = crate::sync::validate_device_id(&id)?;
        st.sync_m.add_remote(&canon)?;
        let joined = st.sync_m.remotes().join(",");
        st.db().set_setting("sync_remotes", &joined);
        Ok(canon)
    })
    .await
}

#[tauri::command]
pub async fn sync_remove_device(state: State<'_, Arc<S>>, device_id: String) -> CmdResult<()> {
    let st = state.inner().clone();
    let id = device_id.trim().to_string();
    run_blocking(move || {
        st.sync_m.remove_remote(&id)?;
        let joined = st.sync_m.remotes().join(",");
        st.db().set_setting("sync_remotes", &joined);
        Ok(())
    })
    .await
}


// ---- light-novel host / plugins ----

pub const DEFAULT_LN_REPO: &str = "https://raw.githubusercontent.com/LNReader/lnreader-plugins/plugins/v3.0.0/.dist/plugins.min.json";

fn ln_http() -> Result<reqwest::blocking::Client> {
    // One shared client (connection pooling reused across repo fetches)
    // instead of rebuilding TLS state per call; 20s is ample for the
    // small index files and bounds how long one dead repo artifact can
    // stall a list (fetches now run in parallel regardless).
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let c = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(20)).user_agent("TachiPi/0.1").build()?;
    let _ = CLIENT.set(c.clone());
    Ok(c)
}

/// Fetch every repo index CONCURRENTLY: each fetch is a network
/// round-trip, so serially N repos cost N latencies (and one dead repo
/// stalled the whole list for its full timeout). Results come back in
/// exact input order, so merge/dedupe behaviour is unchanged; a failed
/// repo becomes None (callers skip it, and the fetch fns already fall
/// back to their DB cache on error). Repo counts are user-scale
/// (a handful), so one scoped thread per repo is fine.
fn fetch_parallel<T: Send>(urls: &[String], fetch: impl Fn(&str) -> Result<T> + Sync) -> Vec<Option<T>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = urls.iter().map(|u| scope.spawn(|| fetch(u).ok())).collect();
        handles.into_iter().map(|h| h.join().unwrap_or(None)).collect()
    })
}

/// Bounded-concurrency map preserving input order (for the per-series
/// network scrapes in library-wide operations: wall-clock was the SUM
/// of every source latency, and one dead source stalled the batch).
/// Small inputs run sequentially — thread spawn isn't worth it there.
fn parallel_map_bounded<T: Send + Sync, R: Send + Default>(items: &[T], workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() < 8 {
        return items.iter().map(&f).collect();
    }
    use std::sync::atomic::{AtomicUsize, Ordering as AO2};
    use std::sync::Mutex;
    let next = AtomicUsize::new(0);
    let slots: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, AO2::SeqCst);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                slots.lock().unwrap()[i] = Some(r);
            });
        }
    });
    slots
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|s| s.unwrap_or_default())
        .collect()
}

#[derive(serde::Deserialize, serde::Serialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct LnIndexItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    site: String,
    #[serde(default)]
    lang: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    icon_url: String,
    #[serde(default)]
    custom_js: Option<String>,
    #[serde(default)]
    custom_css: Option<String>,
}

fn ln_fetch_index(url: &str) -> Result<Vec<LnIndexItem>> {
    // Self-contained (own DB connection for the cache): callable from
    // the parallel fetch threads, which can't share the caller's
    // mutex-guarded Db connection.
    match ln_http()?.get(url).send().and_then(|r| r.error_for_status()).and_then(|r| r.json::<Vec<LnIndexItem>>()) {
        Ok(items) => {
            if let (Ok(db), Ok(json)) = (Db::open_existing(), serde_json::to_string(&items)) {
                db.set_ln_repo_cache(url, &json);
            }
            Ok(items)
        }
        Err(e) => match Db::open_existing().ok().and_then(|db| db.ln_repo_cached(url)) {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Err(e.into()),
        },
    }
}

fn ln_semver_newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<i64> { s.split('.').map(|p| p.parse::<i64>().unwrap_or(0)).collect() };
    let (x, y) = (parse(a), parse(b));
    for i in 0..x.len().max(y.len()) {
        let (u, v) = (x.get(i).copied().unwrap_or(0), y.get(i).copied().unwrap_or(0));
        if u > v {
            return true;
        }
        if u < v {
            return false;
        }
    }
    false
}

// No default LN repository: ln_repositories starts empty and only grows
// when the user adds a URL in Settings. (DEFAULT_LN_REPO above survives
// purely as the well-known URL recognized for badging a user-added
// official repo.)

#[tauri::command]
pub async fn ln_server_install(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.ln_srv.install();
    Ok(())
}

#[tauri::command]
pub async fn ln_server_start(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.ln_srv.start();
    Ok(())
}

#[tauri::command]
pub async fn ln_server_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.ln_srv.stop();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_server_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.ln_srv.stop();
        st.ln_srv.start();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_list_repositories(state: State<'_, Arc<S>>) -> CmdResult<Vec<LnRepoDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        Ok(db.ln_repositories().into_iter().map(|(url, enabled)| LnRepoDto { url, enabled }).collect())
    })
    .await
}

#[tauri::command]
pub async fn ln_add_repository(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    let url = url.trim().to_string();
    run_blocking(move || {
        anyhow::ensure!(!url.is_empty(), "repository URL is empty");
        st.db().add_ln_repository(&url);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_remove_repository(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().remove_ln_repository(&url);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_set_repository_enabled(state: State<'_, Arc<S>>, url: String, enabled: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_ln_repository_enabled(&url, enabled);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_list_available_plugins(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<LnPluginDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        // Brief DB snapshot only — the guard must NOT be held across the
        // repo index fetches below (ln_fetch_index uses its own connection
        // for cache writes).
        let (installed, repos) = {
            let db = st.db();
            let hidden_sources = db.hidden_source_ids();
            let hidden_pkgs = db.hidden_extension_pkgs("ln");
            let plugin_hidden = |id: &str| hidden_sources.contains(&format!("lnreader:{id}")) || hidden_pkgs.contains(id);
            // Max installed version per id (duplicate rows from a previous
            // multi-repo install must not mask a newer build). Only plugins
            // owned by THIS section count as installed here.
            let mut installed: HashMap<String, String> = HashMap::new();
            for (id, _n, _s, _l, v, _u, _i, _r) in db.ln_plugins() {
                if plugin_hidden(&id) != hidden {
                    continue;
                }
                let e = installed.entry(id).or_insert_with(|| v.clone());
                if ln_semver_newer(&v, e) { *e = v; }
            }
            let repos: Vec<String> = db.ln_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u).collect();
            (installed, repos)
        };
        let mut merged: Vec<LnPluginDto> = vec![];
        // Duplicate plugins across enabled repos (Todo.md): only the
        // LATEST version is displayed — older duplicates are filtered
        // out below, before sorting.
        let rev_repos: Vec<String> = repos.iter().rev().cloned().collect();
        let fetched = fetch_parallel(&rev_repos, ln_fetch_index);
        for (url, items) in rev_repos.iter().zip(fetched.iter()) {
            let Some(items) = items else { continue };
            for it in items {
                if it.id.trim().is_empty() {
                    continue;
                }
                let inst = installed.get(&it.id);
                merged.push(LnPluginDto {
                    id: it.id.clone(),
                    name: it.name.clone(),
                    site: it.site.clone(),
                    lang: it.lang.clone(),
                    version: it.version.clone(),
                    url: it.url.clone(),
                    icon_url: it.icon_url.clone(),
                    repo_url: url.clone(),
                    repo_name: repo_display_name(url),
                    installed: inst.is_some(),
                    has_update: inst.map(|v| ln_semver_newer(&it.version, v)).unwrap_or(false),
                });
            }
        }
        merged = dedupe_latest_ln(merged);
        merged.sort_by(|a, b| a.lang.cmp(&b.lang).then(a.name.cmp(&b.name)));
        Ok(merged)
    })
    .await
}

/// Keep only the latest build per plugin id (Todo.md), comparing
/// versions with the same semver logic used for updates.
fn dedupe_latest_ln(list: Vec<LnPluginDto>) -> Vec<LnPluginDto> {
    let mut best: HashMap<String, usize> = HashMap::new();
    for (i, e) in list.iter().enumerate() {
        match best.get(&e.id) {
            None => {
                best.insert(e.id.clone(), i);
            }
            Some(&j) => {
                let cur = &list[j];
                let wins = ln_semver_newer(&e.version, &cur.version)
                    || (e.version == cur.version && e.installed && !cur.installed);
                if wins {
                    best.insert(e.id.clone(), i);
                }
            }
        }
    }
    let keep: HashSet<usize> = best.into_values().collect();
    list.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, e)| e).collect()
}

/// Short display name for a repository URL (Todo.md: extensions show
/// which repo they came from). Catalog names win; otherwise the host /
/// path tail of the URL.
fn repo_display_name(url: &str) -> String {
    if let Some((n, _)) = anime_catalog_meta(url) {
        return n.to_string();
    }
    if url == DEFAULT_LN_REPO || url.contains("LNReader/lnreader-plugins") {
        return "LNReader plugins".into();
    }
    let u = url.trim().trim_end_matches('/');
    if let Some(idx) = u.rfind('/') {
        let tail = &u[idx + 1..];
        if !tail.is_empty() && tail != "index.min.json" && tail != "repo.json" && tail != "index.pb" && tail != "plugins.min.json" {
            return tail.to_string();
        }
        let parent = &u[..idx];
        if let Some(pidx) = parent.rfind('/') {
            return parent[pidx + 1..].to_string();
        }
    }
    u.to_string()
}

fn ln_validate_id(id: &str) -> Result<()> {
    anyhow::ensure!(
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
        "invalid plugin id"
    );
    Ok(())
}

fn ln_sidecar_reload(state: &AppState) -> Result<serde_json::Value> {
    let client = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(30)).build()?;
    let mut req = client.post(format!("{}/plugins/reload", state.ln_srv.base_url()));
    let token = state.ln_srv.token();
    if !token.is_empty() {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    Ok(req.send()?.error_for_status()?.json()?)
}

fn ln_install_plugin_blocking(state: &AppState, plugin_id: &str, repo_url: Option<&str>) -> Result<()> {
    ln_validate_id(plugin_id)?;
    let mut found: Option<LnIndexItem> = None;
    let mut repo_url = repo_url.unwrap_or("").to_string();
    // Brief snapshot only — no DB guard across the index fetches/downloads.
    let repos: Vec<String> = {
        let db = state.db();
        db.ln_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u).collect()
    };
    for url in &repos {
        if !repo_url.is_empty() && *url != repo_url {
            continue;
        }
        if let Ok(items) = ln_fetch_index(url) {
            if let Some(it) = items.into_iter().find(|i| i.id == plugin_id) {
                found = Some(it);
                repo_url = url.clone();
                break;
            }
        }
    }
    let item = found.ok_or_else(|| anyhow::anyhow!("plugin \"{plugin_id}\" not found in any enabled repository"))?;
    if item.url.trim().is_empty() {
        anyhow::bail!("plugin \"{plugin_id}\" has no download URL");
    }
    let dir = state.ln_srv.plugins_dir().join(plugin_id);
    std::fs::create_dir_all(&dir)?;
    let download = |url: &str, dest: &std::path::Path| -> Result<()> {
        let bytes = crate::source::client().get(url).send()?.error_for_status()?.bytes()?;
        let part = dest.with_extension("part");
        std::fs::write(&part, &bytes)?;
        std::fs::rename(&part, dest)?;
        Ok(())
    };
    download(&item.url, &dir.join("index.js"))?;
    if let Some(u) = item.custom_js.as_ref().filter(|s| !s.trim().is_empty()) {
        let _ = download(u, &dir.join("custom.js"));
    }
    if let Some(u) = item.custom_css.as_ref().filter(|s| !s.trim().is_empty()) {
        let _ = download(u, &dir.join("custom.css"));
    }
    if state.ln_ready() {
        let res = ln_sidecar_reload(state)?;
        let loaded = res["loaded"].as_array().map(|a| a.iter().any(|v| v.as_str() == Some(plugin_id))).unwrap_or(false);
        if !loaded {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = ln_sidecar_reload(state);
            anyhow::bail!("the light-novel server could not load plugin \"{plugin_id}\"");
        }
    }
    state.db().upsert_ln_plugin(&item.id, &item.name, &item.site, &item.lang, &item.version, &item.url, &item.icon_url, item.custom_js.as_deref().unwrap_or(""), item.custom_css.as_deref().unwrap_or(""), &repo_url);
    Ok(())
}

/// Stamps a just-installed/updated LN plugin with the calling section's
/// partition (installing in a section claims the plugin for that section).
fn mark_ln_plugin_scope(st: &AppState, plugin_id: &str, hidden: bool) {
    let db = st.db();
    db.set_extension_partition(plugin_id, "ln", hidden);
    if hidden {
        db.set_source_partition(&format!("lnreader:{plugin_id}"), plugin_id, true);
    }
    // set_extension_partition(false) already cleared hidden_sources rows
    // recorded with this plugin's id as ext_pkg.
}

#[tauri::command]
pub async fn ln_install_plugin(state: State<'_, Arc<S>>, plugin_id: String, repo_url: Option<String>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        ln_install_plugin_blocking(&st, &plugin_id, repo_url.as_deref())?;
        mark_ln_plugin_scope(&st, &plugin_id, hidden);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_update_plugin(state: State<'_, Arc<S>>, plugin_id: String, repo_url: Option<String>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        ln_install_plugin_blocking(&st, &plugin_id, repo_url.as_deref())?;
        mark_ln_plugin_scope(&st, &plugin_id, hidden);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn ln_uninstall_plugin(state: State<'_, Arc<S>>, plugin_id: String, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        ln_validate_id(&plugin_id)?;
        {
            let db = st.db();
            let is_hidden = db.hidden_source_ids().contains(&format!("lnreader:{plugin_id}")) || db.hidden_extension_pkgs("ln").contains(&plugin_id);
            if is_hidden != hidden {
                anyhow::bail!("plugin \"{plugin_id}\" belongs to the {} section", if hidden { "main app" } else { "Hidden" });
            }
        }
        let dir = st.ln_srv.plugins_dir().join(&plugin_id);
        let _ = std::fs::remove_dir_all(&dir);
        let db = st.db();
        db.delete_ln_plugin(&plugin_id);
        db.clear_hidden_marks_for_pkg(&plugin_id, "ln");
        drop(db);
        if st.ln_ready() {
            let _ = ln_sidecar_reload(&st);
        }
        Ok(())
    })
    .await
}

// ---- anime (Aniyomi) repositories / extensions ----
// Aniyomi-compatible extension repositories: Tachiyomi `index.min.json`
// format. Installing downloads the APK into <data>/TachiPi/anime-extensions/
// and records it in anime_extensions; its sources then appear in Browse as
// `anime:<sid>` and route to the server's anime host (source/aniyomi.rs).

pub const DEFAULT_ANIME_REPO: &str = "https://raw.githubusercontent.com/aniyomiorg/aniyomi-extensions/repo/index.min.json";

/// Known anime extension repositories, kept as reference metadata ONLY:
/// nothing here is seeded or added by default. A repository exists in
/// the app only after the user adds its index URL in Settings
/// (anime_repositories rows are all user-added now); when a user-added
/// URL matches a catalog entry, its name/note are shown via
/// anime_catalog_meta. Enabled rows serve extensions in Browse ->
/// Extensions (listing/install filter on enabled); installed APKs still
/// surface when their repo is disabled. Counts/dates were verified live
/// against each index on 2026-12-12; re-verify before trusting them.
/// Tuple: (display name, index URL, one-line note, legacy fresh-install
/// enabled flag — retained for the data only, no longer applied).
pub const ANIME_REPO_CATALOG: &[(&str, &str, &str, bool)] = &[
    (
        "Official Aniyomi",
        DEFAULT_ANIME_REPO,
        "Archived official repo — 3 self-hosted-media APKs only (Google Drive, GoogleDriveIndex, Jellyfin).",
        true,
    ),
    (
        "Yūzōnō",
        "https://raw.githubusercontent.com/yuzono/anime-repo/repo/index.min.json",
        "Community successor to the official catalog — 234 extensions (57 English). For Anikku/Animiru & forks.",
        false,
    ),
    (
        "Salmanbappi",
        "https://raw.githubusercontent.com/salmanbappi/extensions-repo/repo/index.min.json",
        "English-heavy community catalog — 100 extensions (60 English): AllAnime, AnimePahe, Gogoanime, HiAnime…",
        true,
    ),
    (
        "Aniyomi Revived (Blackyfi)",
        "https://raw.githubusercontent.com/Blackyfi/aniyomi-revived-anime-extensions/repo/index.min.json",
        "Largest catalog — 263 extensions (55 English). Self-signed fork of Yūzōnō; updates won't cross between signers.",
        false,
    ),
    (
        "Ruuberth",
        "https://raw.githubusercontent.com/ruuuberth/anime-repo/repo/index.min.json",
        "Community catalog — 100 extensions (20 English, 54 Spanish).",
        false,
    ),
    (
        "Stenly Anime",
        "https://raw.githubusercontent.com/stenlysayd/anime-repo/repo/index.min.json",
        "Signed community catalog — 112 extensions (27 English, 55 Indonesian).",
        false,
    ),
    (
        "Goddivor (aniyomi-addons)",
        "https://raw.githubusercontent.com/aniyomi-addons/anime-extensions-repo/repo/index.min.json",
        "French-focused community catalog — 16 extensions; main English entry is AnimeKai.",
        false,
    ),
    (
        "aniyomi-addons (curated)",
        "https://raw.githubusercontent.com/aniyomi-addons/anime-extensions-select/repo/index.min.json",
        "Curated single-source pick from aniyomi-addons (VoirAnime, French).",
        false,
    ),
    (
        "Cursedyomi",
        "https://raw.githubusercontent.com/Claudemirovsky/cursedyomi-extensions/repo/index.min.json",
        "Portuguese/Turkish sources — 31 extensions. Stale (last push Jan 2025).",
        false,
    ),
    (
        "bubz727 (anime-repo-id)",
        "https://raw.githubusercontent.com/bubz727/anime-repo-id/repo/index.min.json",
        "Indonesian sources — 32 extensions.",
        false,
    ),
    (
        "Xun2202",
        "https://raw.githubusercontent.com/Xun2202/xun-anime-extensions/repo/index.min.json",
        "Personal catalog — 10 extensions, mostly 18+ (1 SFW Jellyfin).",
        false,
    ),
    (
        "rentaroarvin",
        "https://raw.githubusercontent.com/rentaroarvin/rentaro-repo/repo/index.min.json",
        "Personal catalog — 7 English extensions (Arvin-* mirrors + Rentaro).",
        false,
    ),
    (
        "Shiawase",
        "https://raw.githubusercontent.com/fluxxex90etc/shiawase-anime-repo/repo/index.min.json",
        "Catalog for the Shiawase/Ryukomik app — 12 extensions (2 English, 10 Indonesian).",
        false,
    ),
    (
        "AnimeTV",
        "https://raw.githubusercontent.com/TyranitarTar/AnimeTV-Aniyomi-Repo/repo/index.min.json",
        "Personal catalog — 3 extensions (2 English, 1 French).",
        false,
    ),
    (
        "BCAMLOARD builder",
        "https://bcamloard.github.io/aniyomi-repo/anime/index.min.json",
        "Repo builder, not a catalog — 1 generated sample extension (archive.org) you extend via its dashboard.",
        false,
    ),
];

#[derive(serde::Deserialize, serde::Serialize, Clone, Default)]
struct AnimeIndexSource {
    #[serde(default)]
    name: String,
    #[serde(default)]
    lang: String,
    #[serde(default)]
    id: String,
    #[serde(default, rename = "baseUrl")]
    base_url: String,
}

#[derive(serde::Deserialize, serde::Serialize, Clone, Default)]
struct AnimeIndexItem {
    /// Repo this row came from (stamped when the index is fetched for
    /// install resolution; not part of the upstream index JSON or the
    /// repo cache round-trip).
    #[serde(default, skip)]
    repo_url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    pkg: String,
    #[serde(default)]
    apk: String,
    #[serde(default)]
    lang: String,
    #[serde(default)]
    code: i64,
    #[serde(default)]
    version: String,
    #[serde(default)]
    nsfw: i64,
    #[serde(default)]
    sources: Vec<AnimeIndexSource>,
}

fn anime_fetch_index(url: &str) -> Result<Vec<AnimeIndexItem>> {
    // Self-contained (own DB connection for the cache), like ln_fetch_index:
    // callers must not hold the shared Db guard across this network fetch.
    let fetched = (|| -> Result<Vec<AnimeIndexItem>> {
        let text = ln_http()?.get(url).send()?.error_for_status()?.text()?;
        parse_anime_index(&text)
    })();
    match fetched {
        Ok(items) => {
            if let (Ok(db), Ok(json)) = (Db::open_existing(), serde_json::to_string(&items)) {
                db.set_anime_repo_cache(url, &json);
            }
            Ok(items)
        }
        Err(e) => match Db::open_existing().ok().and_then(|db| db.anime_repo_cached(url)) {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Err(e),
        },
    }
}

/// Built-in catalog metadata for a URL, if it is part of `ANIME_REPO_CATALOG`.
fn anime_catalog_meta(url: &str) -> Option<(&'static str, &'static str)> {
    ANIME_REPO_CATALOG
        .iter()
        .find(|(_, u, _, _)| *u == url)
        .map(|(n, _, note, _)| (*n, *note))
}


fn anime_ext_dir() -> PathBuf {
    crate::db::data_dir().join("anime-extensions")
}

#[tauri::command]
pub async fn anime_list_repositories(state: State<'_, Arc<S>>) -> CmdResult<Vec<AnimeRepoDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        Ok(db
            .anime_repositories()
            .into_iter()
            .map(|(url, enabled)| {
                // Every row is user-added now (nothing is seeded), so
                // `builtin` is always false: known catalog URLs the user
                // added themselves still get their display name/note via
                // the catalog metadata, and can be removed freely.
                let (name, note) = match anime_catalog_meta(&url) {
                    Some((n, note)) => (n.to_string(), note.to_string()),
                    None => ("Custom repository".to_string(), String::new()),
                };
                AnimeRepoDto { url, enabled, name, note, builtin: false }
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn anime_add_repository(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    let url = url.trim().to_string();
    run_blocking(move || {
        anyhow::ensure!(!url.is_empty(), "repository URL is empty");
        st.db().add_anime_repository(&url);
        // Custom repos count as enabled on add: mirror to the fork (F4).
        anime_mirror_store(&st, &url, true);
        Ok(())
    })
    .await
}

/// Strip the redundant leading "Aniyomi:" every anime repo index puts on
/// extension names ("Aniyomi: HiAnime"). Browse → Extensions already groups
/// these under "Anime", so the prefix is noise there. Only the first prefix
/// goes ("Aniyomi: Re:ANIME" → "Re:ANIME"); names without it — and a bare
/// "Aniyomi:" with nothing after it — come back trimmed and unchanged.
fn clean_anime_ext_name(name: &str) -> String {
    let trimmed = name.trim();
    match trimmed.get(.."aniyomi:".len()) {
        Some(head) if head.eq_ignore_ascii_case("aniyomi:") => {
            let rest = trimmed["aniyomi:".len()..].trim();
            if rest.is_empty() {
                trimmed.to_string()
            } else {
                rest.to_string()
            }
        }
        _ => trimmed.to_string(),
    }
}

/// Parse one Aniyomi `index.min.json` payload (Tachiyomi repo format).
/// Pure function so the canned official-index shape is unit-tested below.
fn parse_anime_index(json: &str) -> Result<Vec<AnimeIndexItem>> {
    let mut items: Vec<AnimeIndexItem> = serde_json::from_str(json)?;
    for it in &mut items {
        it.name = clean_anime_ext_name(&it.name);
    }
    Ok(items)
}

#[tauri::command]
pub async fn anime_remove_repository(state: State<'_, Arc<S>>, url: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().remove_anime_repository(&url);
        anime_mirror_store(&st, &url, false);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn anime_set_repository_enabled(state: State<'_, Arc<S>>, url: String, enabled: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_anime_repository_enabled(&url, enabled);
        // Only ticked catalogs mirror to the fork (F4): enabling adds the
        // store, disabling removes it; disabled rows stay purely local.
        anime_mirror_store(&st, &url, enabled);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn anime_list_available_extensions(state: State<'_, Arc<S>>, hidden_scope: Option<bool>) -> CmdResult<Vec<AnimeExtDto>> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        // Brief DB snapshot only — the guard must NOT be held across the
        // fork probe or the repo index fetches below.
        let (installed_rows, repos, hidden_sources, hidden_pkgs) = {
            let db = st.db();
            let rows = db.anime_extensions();
            let repos: Vec<String> = db.anime_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u).collect();
            (rows, repos, db.hidden_source_ids(), db.hidden_extension_pkgs("anime"))
        };
        // Server-reported anime sources (fork ids can differ from the repo
        // index ids recorded in sources_json, so ownership must consult
        // both) — fetched once, before the ownership checks below.
        let server_sources: Vec<crate::source::SourceInfo> = if anime_fork_present(&st) {
            crate::source::aniyomi::Aniyomi::list_server_sources(&st.base()).unwrap_or_default()
        } else {
            Vec::new()
        };
        // A pkg is Hidden-owned when marked directly or when any of its
        // recorded/server-reported sources is marked (per-source moves).
        let pkg_hidden = |pkg: &str, sources_json: &str| -> bool {
            if hidden_pkgs.contains(pkg) {
                return true;
            }
            if server_sources.iter().any(|s| s.ext_pkg == pkg && hidden_sources.contains(&s.id)) {
                return true;
            }
            let parsed: Vec<serde_json::Value> = serde_json::from_str(sources_json).unwrap_or_default();
            parsed.iter().any(|s| {
                let sid = s["id"].as_str().unwrap_or("").trim();
                !sid.is_empty() && hidden_sources.contains(&format!("anime:{sid}"))
            })
        };
        let installed: HashMap<String, i64> = installed_rows
            .iter()
            .filter(|(pkg, _n, _l, _v, _code, _a, _ns, _r, sources_json)| pkg_hidden(pkg, sources_json) == hidden)
            .map(|(pkg, _n, _l, _v, code, _a, _ns, _r, _s)| (pkg.clone(), *code))
            .collect();
        // F4 reconcile: when an anime-capable fork answers, pkgs it reports
        // sources for count as installed even before the local cache row is
        // written (server is truth; the row is only an offline cache).
        let server_installed_pkgs: HashSet<String> = server_sources
            .iter()
            .map(|s| s.ext_pkg.clone())
            .filter(|p| !p.is_empty() && pkg_hidden(p, "") == hidden)
            .collect();
        let mut merged: Vec<AnimeExtDto> = vec![];
        // Duplicate packages across enabled repos (Todo.md): only the
        // LATEST version is displayed (highest code, then version name) —
        // older duplicates are filtered out below, before sorting.
        let mut seen: HashSet<String> = HashSet::new();
        let rev_repos: Vec<String> = repos.iter().rev().cloned().collect();
        let fetched = fetch_parallel(&rev_repos, anime_fetch_index);
        for (url, items) in rev_repos.iter().zip(fetched.iter()) {
            let Some(items) = items else { continue };
            for it in items {
                if it.pkg.trim().is_empty() {
                    continue;
                }
                seen.insert(it.pkg.clone());
                let inst_code = installed.get(&it.pkg);
                merged.push(AnimeExtDto {
                    pkg: it.pkg.clone(),
                    // Idempotent re-clean: also covers items served from the
                    // pre-fix repo cache, which bypasses parse_anime_index.
                    name: clean_anime_ext_name(&it.name),
                    lang: it.lang.clone(),
                    version: it.version.clone(),
                    code: it.code,
                    apk: it.apk.clone(),
                    nsfw: it.nsfw != 0,
                    repo_url: url.clone(),
                    repo_name: repo_display_name(url),
                    sources: it.sources.iter().map(|s| s.name.clone()).filter(|s| !s.trim().is_empty()).collect(),
                    installed: inst_code.is_some() || server_installed_pkgs.contains(&it.pkg),
                    has_update: inst_code.map(|c| it.code > *c).unwrap_or(false),
                });
            }
        }
        // Installed APKs whose repo index failed to load (or no longer lists
        // them) must still surface as installed — otherwise the UI reads a
        // successful install as not-registered whenever the network blips.
        for (pkg, name, lang, version, code, apk, nsfw, repo_url, sources_json) in &installed_rows {
            if !seen.contains(pkg) && pkg_hidden(pkg, sources_json) == hidden {
                let parsed: Vec<serde_json::Value> = serde_json::from_str(sources_json).unwrap_or_default();
                merged.push(AnimeExtDto {
                    pkg: pkg.clone(),
                    // Rows installed before the name cleanup still carry the
                    // "Aniyomi:" prefix in the DB; strip it for display.
                    name: clean_anime_ext_name(name),
                    lang: lang.clone(),
                    version: version.clone(),
                    code: *code,
                    apk: apk.clone(),
                    nsfw: *nsfw,
                    repo_url: repo_url.clone(),
                    repo_name: repo_display_name(repo_url),
                    sources: parsed.iter().filter_map(|s| s["name"].as_str().map(|n| n.to_string())).filter(|s| !s.trim().is_empty()).collect(),
                    installed: true,
                    has_update: false,
                });
            }
        }
        merged = dedupe_latest_anime(merged);
        merged.sort_by(|a, b| a.lang.cmp(&b.lang).then(a.name.cmp(&b.name)));
        Ok(merged)
    })
    .await
}

/// Keep only the latest build per package (Todo.md): highest version
/// code, then version name, then an installed entry. Stable for ties.
fn dedupe_latest_anime(list: Vec<AnimeExtDto>) -> Vec<AnimeExtDto> {
    let mut best: HashMap<String, usize> = HashMap::new();
    for (i, e) in list.iter().enumerate() {
        match best.get(&e.pkg) {
            None => {
                best.insert(e.pkg.clone(), i);
            }
            Some(&j) => {
                let cur = &list[j];
                let wins = (e.code, e.version.as_str(), e.installed)
                    > (cur.code, cur.version.as_str(), cur.installed);
                if wins {
                    best.insert(e.pkg.clone(), i);
                }
            }
        }
    }
    let keep: HashSet<usize> = best.into_values().collect();
    list.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, e)| e).collect()
}

/// Pick the index item an install/update click refers to when the same
/// package is published by several enabled repos (duplicate names): the
/// row's own repo wins, then the highest version code — never just the
/// first repo that happens to list the package.
fn pick_anime_index_item<'a>(items: &'a [AnimeIndexItem], pkg: &str, want_repo: &str) -> Option<&'a AnimeIndexItem> {
    let mut cands: Vec<&AnimeIndexItem> = items.iter().filter(|i| i.pkg == pkg).collect();
    if cands.is_empty() {
        return None;
    }
    if !want_repo.is_empty() {
        if let Some(it) = cands.iter().find(|i| i.repo_url == want_repo) {
            return Some(it);
        }
    }
    // No repo hint / repo mismatch: highest code wins (stable for ties).
    cands.sort_by_key(|i| std::cmp::Reverse(i.code));
    cands.into_iter().next()
}

/// Does the server already report this exact build (package + version
/// code) as installed? Duplicates in the server's list are fine — any
/// match counts, and a hit on an OLDER code must not count as updated.
fn server_has_build(server: &[(String, i64)], pkg: &str, code: i64) -> bool {
    server.iter().any(|(p, c)| p == pkg && *c == code)
}

fn anime_validate_pkg(pkg: &str) -> Result<()> {
    anyhow::ensure!(
        !pkg.is_empty() && pkg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
        "invalid extension package"
    );
    Ok(())
}

/// Does the configured server answer the fork's anime GraphQL? When it does
/// (managed fork or a BYO fork), the server is the source of truth for anime
/// extension installs (F4); upstream Suwayomi answers false and installs keep
/// the legacy local-download behavior so BYO-upstream badge UX is unchanged.
fn anime_fork_present(state: &AppState) -> bool {
    state.server_ready() && crate::source::aniyomi::Aniyomi::host_available(&state.base())
}

/// Mirror an enabled anime repo into the fork's extension stores (best
/// effort: local DB remains truth for listing; a dead/unreachable fork must
/// never block repo management). Only called for enabled catalogs.
fn anime_mirror_store(state: &AppState, url: &str, add: bool) {
    if !anime_fork_present(state) {
        return;
    }
    let base = state.base();
    let _ = if add {
        crate::source::suwayomi::add_store(&base, url)
    } else {
        crate::source::suwayomi::remove_store(&base, url)
    };
}

pub(crate) fn anime_install_extension_blocking(state: &AppState, pkg: &str) -> Result<()> {
    anime_install_extension_inner(state, pkg, false, None)
}

fn anime_install_extension_inner(state: &AppState, pkg: &str, is_update: bool, repo_url: Option<&str>) -> Result<()> {
    anime_validate_pkg(pkg)?;
    // An APK only becomes a usable source once the engine (extension server)
    // is running — installing while it's stopped must fail loudly instead of
    // writing a DB row the UI then reports as "installed".
    if !state.server_ready() {
        anyhow::bail!("the anime engine (extension server) is not running — start it first (Settings → Extension servers), then install");
    }
    // Brief snapshot only — no DB guard across the index fetches, fork
    // probes, or APK download below.
    let repos: Vec<String> = {
        let db = state.db();
        db.anime_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u).collect()
    };
    // Duplicate packages (same pkg in several enabled repos): resolve
    // against the clicked row's repo first, then the highest version
    // code — never just the first repo that lists the package.
    let want_repo = repo_url.unwrap_or("").to_string();
    let mut all: Vec<AnimeIndexItem> = vec![];
    for url in repos {
        if let Ok(items) = anime_fetch_index(&url) {
            for mut it in items {
                it.repo_url = url.clone();
                all.push(it);
            }
        }
    }
    let item = pick_anime_index_item(&all, pkg, &want_repo)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("extension \"{pkg}\" not found in any enabled repository"))?;
    let repo_url = item.repo_url.clone();
    // APKs are published next to the index (.min.json) file.
    let repo_base = repo_url.rsplit_once('/').map(|(b, _)| b.to_string()).unwrap_or_default();

    // F4 server-as-truth path: when an anime-capable fork answers, it must
    // download + register the APK itself (updateExtension by pkg). The local
    // row is an offline cache written ONLY after server success — a failed
    // server install leaves no row and no local APK (rollback semantics).
    if anime_fork_present(state) {
        // Pre-flight generation check (fork path only): the fork hosts
        // extensions-lib 14 and 16. Installing an unsupported-generation
        // APK used to fail deep in the JVM with a raw "Unsupported anime
        // extension generation …" stack — say so up front instead (index
        // versions look like "16.10"/"14.15", i.e. generation = major version).
        {
            let v = item.version.trim();
            let gen = v.split('.').next().unwrap_or("");
            if !(gen == "14" || gen == "16") {
                let gen = if gen.is_empty() { "?" } else { gen };
                anyhow::bail!("\"{pkg}\" targets Aniyomi format generation {gen} (version {v}) — the extension server supports extensions-lib 14 and 16 only, so this extension can't be installed. Look for a newer build of it in the repository.");
            }
        }
        let base = state.base();
        anime_mirror_store(state, &repo_url, true);
        let action = if is_update || state.db().anime_extensions().iter().any(|(p, ..)| p == pkg) { "update" } else { "install" };
        match crate::source::suwayomi::extension_action(&base, pkg, action, None) {
            Ok(()) => {}
            // Idempotent install: the fork already has it (e.g. startup
            // reconcile or a previous app run installed it server-side
            // while this build has no local row). Server is truth — fall
            // through and record the local cache row instead of erroring.
            // BUT an "already installed" refusal on an UPDATE where the
            // server still holds an older build means the update never
            // landed (duplicate-name case): uninstall + reinstall so the
            // new build actually replaces the old one.
            Err(e) if is_update
                && (crate::source::suwayomi::is_same_version_refusal(&e.to_string())
                    || (e.to_string().contains("already installed")
                        && crate::source::suwayomi::list_extension_builds(&base)
                            .map(|b| !server_has_build(&b, pkg, item.code))
                            .unwrap_or(false))) => {
                let _ = crate::source::suwayomi::extension_action(&base, pkg, "uninstall", None);
                crate::source::suwayomi::extension_action(&base, pkg, "install", None)
                    .map_err(|e| anyhow::anyhow!("the extension server failed to install \"{pkg}\" after removing the older build: {e}"))?;
            }
            Err(e) if e.to_string().contains("already installed") => {}
            Err(e) => {
                let detail = e.to_string();
                // gql() already mapped known fork errors to plain language;
                // don't double-prefix with a second "failed to install".
                if detail.starts_with("This extension") || detail.starts_with("The source's site") {
                    return Err(anyhow::anyhow!("\"{pkg}\": {detail}"));
                }
                return Err(anyhow::anyhow!("the extension server failed to {action} \"{pkg}\": {detail}"));
            }
        }
        let sources_json = serde_json::to_string(&item.sources).unwrap_or_else(|_| "[]".into());
        state.db().upsert_anime_extension(&item.pkg, &item.name, &item.lang, &item.version, item.code, &item.apk, item.nsfw != 0, &repo_url, &sources_json)
            .context("recording the installed extension failed")?;
        return Ok(());
    }
    anyhow::ensure!(!item.apk.trim().is_empty(), "extension \"{pkg}\" has no APK file in the index");
    anyhow::ensure!(!item.apk.contains('/') && !item.apk.contains('\\'), "invalid APK name in index");
    // APKs publish next to the index: Aniyomi's repo puts them in `apk/`
    // subfolder of the branch root; other repos may sit at the root. Try
    // `apk/` first, then fall back to the index directory.
    let apk_candidates: Vec<String> = if item.apk.starts_with("http") {
        vec![item.apk.clone()]
    } else if repo_base.is_empty() {
        vec![format!("apk/{}", item.apk), item.apk.clone()]
    } else {
        vec![
            format!("{}/apk/{}", repo_base.trim_end_matches('/'), item.apk),
            format!("{}/{}", repo_base.trim_end_matches('/'), item.apk),
        ]
    };
    let dir = anime_ext_dir().join(pkg);
    std::fs::create_dir_all(&dir)?;
    let mut fetched: Option<Vec<u8>> = None;
    let mut last_err: Option<anyhow::Error> = None;
    for url in &apk_candidates {
        match crate::source::client().get(url).send() {
            Ok(resp) => match resp.error_for_status() {
                Ok(r) => match r.bytes() {
                    Ok(b) => {
                        fetched = Some(b.to_vec());
                        break;
                    }
                    Err(e) => last_err = Some(e.into()),
                },
                Err(e) => last_err = Some(e.into()),
            },
            Err(e) => last_err = Some(e.into()),
        }
    }
    let bytes = match fetched {
        Some(b) => b,
        None => {
            // Roll back: a failed download must not leave a stale dir/row
            // that later reads as "installed".
            let _ = std::fs::remove_dir_all(&dir);
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("APK download failed")));
        }
    };
    anyhow::ensure!(!bytes.is_empty(), "downloaded APK is empty");
    // An APK is a zip: a PK header check catches HTML error pages cheaply.
    anyhow::ensure!(bytes.starts_with(b"PK"), "downloaded file is not an APK (bad zip header)");
    let part = dir.join("extension.apk.part");
    std::fs::write(&part, &bytes)?;
    std::fs::rename(&part, dir.join("extension.apk"))?;
    let sources_json = serde_json::to_string(&item.sources).unwrap_or_else(|_| "[]".into());
    // If the DB write fails, the install did NOT happen: roll back the APK so
    // no orphan file lingers, and surface the real error (never a false
    // "installed" toast).
    if let Err(e) = state.db().upsert_anime_extension(&item.pkg, &item.name, &item.lang, &item.version, item.code, &item.apk, item.nsfw != 0, &repo_url, &sources_json) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e).context("recording the installed extension failed");
    }
    Ok(())
}

#[tauri::command]
pub async fn anime_install_extension(state: State<'_, Arc<S>>, pkg: String, repo_url: Option<String>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        anime_install_extension_inner(&st, &pkg, false, repo_url.as_deref())?;
        let _ = st.load_sources_blocking();
        state::mark_extension_scope(&st, &pkg, "anime", hidden, &[]);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn anime_update_extension(state: State<'_, Arc<S>>, pkg: String, repo_url: Option<String>, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        anime_install_extension_inner(&st, &pkg, true, repo_url.as_deref())?;
        let _ = st.load_sources_blocking();
        state::mark_extension_scope(&st, &pkg, "anime", hidden, &[]);
        Ok(())
    })
    .await
}

fn engine_dto_blocking(state: &AppState) -> EngineDto {
    let srv = ServerDto::from_manager(&state.srv, state.manage_server.load(AO::SeqCst));
    let anime_host = state.server_ready() && crate::source::aniyomi::Aniyomi::list_server_sources(&state.base()).is_ok();
    // One lock for both fields (see app_meta note: two state.db() temporaries
    // in one struct literal self-deadlock).
    let (webview_on, audio_pref, quality_pref) = {
        let db = state.db();
        (
            db.setting("anime_webview").as_deref() != Some("0"),
            crate::state::anime_audio_pref(&db),
            crate::state::anime_quality_pref(&db),
        )
    };
    EngineDto {
        state: srv.state,
        message: srv.message,
        frac: srv.frac,
        installed: srv.installed,
        anime_host,
        webview_on,
        audio_pref,
        quality_pref,
        apks_dir: anime_ext_dir().to_string_lossy().to_string(),
        log_path: srv.log_path,
    }
}

#[tauri::command]
pub async fn get_engine_status(state: State<'_, Arc<S>>) -> CmdResult<EngineDto> {
    let st = state.inner().clone();
    run_blocking(move || Ok(engine_dto_blocking(&st))).await
}

#[tauri::command]
pub async fn set_engine_webview(state: State<'_, Arc<S>>, on: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().set_setting("anime_webview", if on { "1" } else { "0" });
        // The fork reads kcefEnabled only at spawn: push the flag into the
        // manager and restart a running managed server so it takes effect.
        st.srv.set_webview_enabled(on);
        if st.manage_server.load(AO::SeqCst) && st.srv.status() == crate::server::Status::Running {
            st.srv.restart();
        }
        Ok(())
    })
    .await
}

/// Uninstall whatever extension/plugin owns a source id (Browse → Sources
/// per-source button): LN plugins, Aniyomi APKs and Suwayomi comics
/// extensions (via the learned pkg→source mapping).
#[tauri::command]
pub async fn uninstall_source(state: State<'_, Arc<S>>, source_id: String, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        guard_source_scope(&st, &source_id, hidden)?;
        if let Some(pid) = source_id.strip_prefix("lnreader:") {
            ln_validate_id(pid)?;
            let _ = std::fs::remove_dir_all(st.ln_srv.plugins_dir().join(pid));
            let db = st.db();
            db.delete_ln_plugin(pid);
            db.clear_hidden_marks_for_pkg(pid, "ln");
            drop(db);
            if st.ln_ready() {
                let _ = ln_sidecar_reload(&st);
            }
            return Ok(());
        }
        if let Some(_sid) = source_id.strip_prefix("tachidesk:") {
            // Comics: the package comes from the learned mapping (live list
            // filled from persisted mappings, else the sources table).
            let pkg = {
                let live = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).map(|s| s.ext_pkg.clone()).unwrap_or_default();
                if !live.is_empty() { live } else { st.db().source_ext_pkg(&source_id) }
            };
            anyhow::ensure!(!pkg.is_empty(), "source \"{source_id}\" cannot be uninstalled from here — its extension package could not be determined (try uninstalling it from the Extensions tab)");
            anime_validate_pkg(&pkg)?;
            if !st.server_ready() {
                anyhow::bail!("extension server not running");
            }
            suwayomi::extension_action(&st.base(), &pkg, "uninstall", None)?;
            st.db().clear_hidden_marks_for_pkg(&pkg, "comics");
            let _ = st.load_sources_blocking();
            return Ok(());
        }
        // Prefer the live sources list: its SourceInfo carries the owning
        // package even when the server-computed sid differs from the
        // repo-index id (the `anime:1358…` "cannot be uninstalled" bug).
        let pkg = {
            let live = st.sources.lock().unwrap().iter().find(|s| s.id == source_id).map(|s| s.ext_pkg.clone()).unwrap_or_default();
            if !live.is_empty() { live } else { st.ext_pkg_for_source(&source_id) }
        };
        anyhow::ensure!(!pkg.is_empty() && source_id.starts_with("anime:"), "source \"{source_id}\" cannot be uninstalled from here — its extension package could not be determined (try uninstalling it from the Extensions tab)");
        anime_validate_pkg(&pkg)?;
        anime_uninstall_one(&st, &pkg);
        Ok(())
    })
    .await
}

#[tauri::command]
/// Uninstall one anime extension: server first when an anime-capable fork
/// answers (F4 server-as-truth), then local cache row + APK dir. Server
/// failures are swallowed here because local removal is the user's intent —
/// a stopped server must not strand an uninstall.
fn anime_uninstall_one(state: &AppState, pkg: &str) {
    if anime_fork_present(state) {
        let _ = crate::source::suwayomi::extension_action(&state.base(), pkg, "uninstall", None);
    }
    let _ = std::fs::remove_dir_all(anime_ext_dir().join(pkg));
    let db = state.db();
    db.delete_anime_extension(pkg);
    db.clear_hidden_marks_for_pkg(pkg, "anime");
}

#[tauri::command]
pub async fn anime_uninstall_extension(state: State<'_, Arc<S>>, pkg: String, hidden_scope: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    let hidden = scope_of(hidden_scope);
    run_blocking(move || {
        guard_scope(&st, hidden)?;
        anime_validate_pkg(&pkg)?;
        // Only the owning section may uninstall a package (a package with
        // sources in both sections can be uninstalled from either — the
        // extension itself is shared server plumbing either way).
        {
            let sets = state::partition_sets(&st);
            let db = st.db();
            let sources_json = db.anime_extensions().into_iter().find(|r| r.0 == pkg).map(|r| r.8).unwrap_or_default();
            drop(db);
            let parsed: Vec<serde_json::Value> = serde_json::from_str(&sources_json).unwrap_or_default();
            let any_hidden = sets.anime.contains(&pkg)
                || parsed.iter().any(|s| {
                    let sid = s["id"].as_str().unwrap_or("").trim();
                    !sid.is_empty() && sets.sources.contains(&format!("anime:{sid}"))
                });
            if any_hidden != hidden && parsed.iter().any(|s| !s["id"].as_str().unwrap_or("").trim().is_empty()) {
                anyhow::bail!("extension \"{pkg}\" belongs to the {} section", if hidden { "main app" } else { "Hidden" });
            }
        }
        anime_uninstall_one(&st, &pkg);
        st.db().clear_hidden_marks_for_pkg(&pkg, "anime");
        Ok(())
    })
    .await
}

// ---- anime player ----

/// Resolve the video to play for an episode: hosters → videos, with an
/// optional hoster/video pin from the player picker. Default: first hoster
/// with a playable video, then preferred/highest-resolution (Aniyomi order).
fn resolve_episode_video(
    st: &AppState,
    m: &db::Manga,
    ch: &db::Chapter,
    hoster_name: Option<&str>,
    video_url: Option<&str>,
) -> anyhow::Result<crate::source::VideoEntry> {
    let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
    if !src.is_video() {
        anyhow::bail!("not an anime series");
    }
    st.ensure_server_running()?;
    let hosters = src.hosters(&m.key, &ch.key).context("couldn't reach the extension server — is it running? (Settings → Extension servers)")?;
    let mut candidates: Vec<&crate::source::HosterEntry> = hosters.iter().collect();
    if let Some(name) = hoster_name.filter(|s| !s.trim().is_empty()) {
        candidates.sort_by_key(|h| if h.name == name { 0 } else { 1 });
    }
    let (audio_pref, quality_pref) = {
        let db = st.db();
        (
            crate::state::anime_audio_pref_for(&db, m.id),
            crate::state::anime_quality_pref_for(&db, m.id),
        )
    };
    let mut last_err: Option<anyhow::Error> = None;
    // Try every server in order until one yields a playable video (the
    // frontend picker used to stop at the first hoster — now the backend
    // resolver is the safety net for direct player_open calls too).
    for h in candidates {
        let vids = match src.videos(h) {
            Ok(v) => v,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        if let Some(want) = video_url.filter(|s| !s.trim().is_empty()) {
            if let Some(v) = vids.iter().find(|v| v.url == want) {
                return Ok(v.clone());
            }
            last_err = Some(anyhow::anyhow!("server \"{}\" has no video at the requested URL", h.name));
            continue;
        }
        if let Some(v) = crate::source::pick_video_both(&vids, &audio_pref, &quality_pref) {
            return Ok(v.clone());
        }
        last_err = Some(anyhow::anyhow!("server \"{}\" returned no playable video", h.name));
    }
    match last_err {
        Some(e) => Err(e),
        None => anyhow::bail!("no playable video for this episode"),
    }
}

#[tauri::command]
pub async fn player_install(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.player.install();
    Ok(())
}

#[tauri::command]
pub async fn player_open(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64, hoster_name: Option<String>, video_url: Option<String>, start_secs: Option<f64>) -> CmdResult<()> {
    let st = state.inner().clone();
    let app = st.app.clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapter(chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        let mut start = ch.progress_secs as f64;
        if ch.read {
            start = 0.0;
        }
        if let Some(s) = start_secs {
            if s > 0.0 {
                start = s;
            }
        }
        // Resolve Aniyomi hosters → videos fresh (URLs expire). A caller may
        // pin a specific hoster/video (picker); otherwise preferred/best wins.
        let video: crate::source::VideoEntry = if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(v) = downloads::local_video(&p) {
                crate::source::VideoEntry {
                    url: v.to_string_lossy().to_string(),
                    title: ch.name.clone(),
                    preferred: true,
                    subtitle_tracks: downloads::local_subtitles(&p)
                        .into_iter()
                        .map(|s| crate::source::TrackEntry { url: s.to_string_lossy().to_string(), lang: String::new(), title: String::new() })
                        .collect(),
                    ..Default::default()
                }
            } else {
                resolve_episode_video(&st, &m, &ch, hoster_name.as_deref(), video_url.as_deref())?
            }
        } else {
            resolve_episode_video(&st, &m, &ch, hoster_name.as_deref(), video_url.as_deref())?
        };
        let sub_urls: Vec<String> = video.subtitle_tracks.iter().map(|t| t.url.clone()).filter(|u| !u.trim().is_empty()).collect();
        let audio_urls: Vec<String> = video.audio_tracks.iter().map(|t| t.url.clone()).filter(|u| !u.trim().is_empty()).collect();
        let mpv_args = crate::source::filter_mpv_args(&video.mpv_args);
        let hwnd = main_window_hwnd(&app);
        // Create the embedded-video child window on the MAIN thread and WAIT
        // for the handshake before spawning mpv. run_on_main_thread only
        // queues the closure: without waiting, open() raced it, read an
        // empty host slot and mpv fell back to its own window — and the
        // queued closure then still created/laid-out a visible black child
        // (at the old whole-window rect: the "app is black" bug). The host
        // starts 1x1; the frontend's first player_layout right after the
        // player render carries the real #player-host rect and shows it.
        // (Webvideo — macOS/Linux AVPlayer/GStreamer — has no native host
        // window: the <video> element is plain DOM inside #player-host.)
        if st.player.backend() == "mpv" {
            if let Some(parent) = hwnd {
            let player = st.player.clone();
            let (tx, rx) = std::sync::mpsc::channel::<isize>();
            let _ = app.run_on_main_thread(move || {
                let _ = tx.send(player.ensure_video_host(parent));
            });
            let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
            }
        }
        st.player.open(&video.url, &video.headers, &mpv_args, &sub_urls, &audio_urls, start, hwnd, None)?;
        if st.player.backend() != "mpv" {
            // Webvideo (macOS AVPlayer / Linux GStreamer): no mpv observer —
            // hand the frontend its media payload (loopback-proxy src +
            // subtitle tracks + start position) and route ffmpeg seek
            // thumbnails (player.thumbnail_web) to `player-thumb` events.
            use tauri::Emitter;
            let app3 = app.clone();
            st.player.set_event_sink(std::sync::Arc::new(move |v| {
                let _ = app3.emit("player-thumb", v);
            }));
            if let Some(info) = st.player.take_web_open_info() {
                let _ = app.emit(
                    "player-media",
                    serde_json::json!({
                        "src": info.src,
                        "startSecs": info.start_secs,
                        "backend": st.player.backend(),
                        "subTracks": info.sub_tracks.iter().map(|t| serde_json::json!({ "url": t.url, "label": t.label })).collect::<Vec<_>>(),
                    }),
                );
            }
        }
        let mgr = st.player.clone();
        let app2 = st.app.clone();
        let dbtx = st.dbtx.clone();
        let cid = chapter_id;
        // Throttle progress DB writes: time-pos fires ~1+/s during
        // playback; persist at most every 5s of position (duration/eof
        // always save). The UI emit above stays per-tick for smoothness.
        let last_save = std::sync::Arc::new(std::sync::Mutex::new((std::time::Instant::now(), -60i64)));
        crate::player::spawn_observer(std::sync::Arc::downgrade(&mgr), move |ev| {
            let last_save = last_save.clone();
            use tauri::Emitter;
            let _ = app2.emit("player-progress", ev.clone());
            let name = ev["name"].as_str().unwrap_or("");
            // mpv wraps observed properties as
            // {event:"property-change", name, id, data}; plain events such
            // as end-file carry `event` instead.
            let evt = ev["event"].as_str().unwrap_or("");
            if name == "time-pos" || name == "eof-reached" || name == "duration" {
                let secs = ev["data"].as_f64().unwrap_or(0.0) as i64;
                let ended = name == "eof-reached" && ev["data"].as_bool().unwrap_or(false);
                if name == "time-pos" && !ended {
                    let mut last = last_save.lock().unwrap();
                    if secs.abs_diff(last.1) < 5 {
                        return;
                    }
                    *last = (std::time::Instant::now(), secs);
                }
                if let Ok(db) = dbtx.lock() {
                    if name == "duration" {
                        db.set_episode_progress(cid, 0, secs, false);
                    } else {
                        db.set_episode_progress(cid, secs, 0, ended);
                    }
                }
            } else if evt == "end-file" && ev["reason"].as_str() == Some("eof") {
                if let Ok(db) = dbtx.lock() {
                    db.set_episode_progress(cid, 0, 0, true);
                }
            } else if evt == "client-message" {
                // tachipi-bridge.lua messages (script-message): double-click
                // fullscreen toggle + Thumbfast render handoff (Todo.md).
                let name = ev["args"][0].as_str().unwrap_or("");
                if name == "tachipi-fs" {
                    let _ = app2.emit("player-fs-click", serde_json::json!({}));
                } else if name == "tachipi-esc" {
                    let _ = app2.emit("player-esc", serde_json::json!({}));
                } else if name == "tachipi-prev" || name == "tachipi-next" {
                    let _ = app2.emit("player-step", serde_json::json!({ "next": name == "tachipi-next" }));
                } else if name == "tachipi-mouse-pos" {
                    // Distance from the mpv window's bottom edge (physical
                    // px) — the fullscreen-bar wake signal while the
                    // native window covers the webview (no DOM mousemove).
                    let dist = ev["args"][1].as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::MAX);
                    let _ = app2.emit("player-mouse-pos", serde_json::json!({ "dist": dist }));
                } else if name == "tachipi-thumb-render" {
                    let raw = ev["args"][1].as_str().unwrap_or("");
                    if let Ok(mut data) = serde_json::from_str::<serde_json::Value>(raw) {
                        if let Some(p) = data["thumbnail"].as_str().map(|s| s.to_string()) {
                            // Thumbfast writes raw BGRA; convert to PNG data URL
                            // (in this observer thread — small frames, cheap).
                            if let Some(url) = crate::player::bgra_file_to_png_data_url(&p, data["width"].as_i64().unwrap_or(0) as u32, data["height"].as_i64().unwrap_or(0) as u32) {
                                data["png"] = serde_json::json!(url);
                                let _ = app2.emit("player-thumb", data);
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_pause(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.pause_toggle()?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_seek(state: State<'_, Arc<S>>, secs: f64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.seek(secs)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_set_volume(state: State<'_, Arc<S>>, volume: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.set_volume(volume)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_set_speed(state: State<'_, Arc<S>>, speed: f64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.set_speed(speed)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_set_track(state: State<'_, Arc<S>>, kind: String, track_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.set_track(&kind, track_id)?;
        Ok(())
    })
    .await
}

/// Fullscreen for the anime player: toggles the Tauri window's fullscreen
/// (the embedded mpv host is a child HWND and re-layouts over the enlarged
/// client area via the frontend's player_layout ResizeObserver) and, for
/// the standalone-mpv fallback, mpv's own fullscreen. Returns the new
/// fullscreen state so the button label can update.
#[tauri::command]
pub async fn player_toggle_fullscreen(state: State<'_, Arc<S>>) -> CmdResult<bool> {
    let st = state.inner().clone();
    let app = st.app.clone();
    run_blocking(move || {
        use tauri::Manager;
        let mut now = false;
        if let Some(win) = app.get_webview_window("main") {
            now = win.is_fullscreen().unwrap_or(false);
            // Report the state the OS actually reached, not the intent:
            // set_fullscreen can be rejected (e.g. another Space active).
            if win.set_fullscreen(!now).is_ok() {
                now = !now;
            }
        }
        // mpv's own fullscreen only applies to its standalone fallback
        // window (no embedded host); toggling it while embedded would
        // fullscreen the child HWND — invisible no-op that can desync.
        // macOS/Linux deliberately skip this: on macOS the player window
        // is a borderless always-on-top window that `player_layout`
        // positions over the (now fullscreen) app stage (fullscreening
        // that separate window would cover the app's own fullscreen
        // control bar), and on Linux with the embedded X11 host (like
        // Windows embedded) the Tauri window fullscreen + host re-layout
        // is the whole story. Linux standalone (no X11) behaves as macOS.
        // Never let this best-effort IPC call surface an error (it raced
        // episode-switch respawns and produced the "player IPC connect
        // failed: os error 2" toast on Back).
        #[cfg(windows)]
        if !st.player.ipc_name().is_empty() && st.player.video_host() == 0 {
            let _ = st.player.toggle_fullscreen().map_err(|e| {
                let _ = e;
            }).ok();
        }
        // The app's HTML fullscreen bar is the only fullscreen chrome
        // (uosc removed in round 13) — nothing mpv-side to drive here.
        Ok(now)
    })
    .await
}

/// Thumbfast seekbar preview (Todo.md): ask the bridge for a thumbnail at
/// `secs`; the render arrives async as the `player-thumb` event. Clearing
/// is `clear=true`.
#[tauri::command]
pub async fn player_thumbnail(state: State<'_, Arc<S>>, secs: f64, clear: Option<bool>) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        if clear.unwrap_or(false) {
            let _ = st.player.thumbnail_clear();
        } else {
            st.player.thumbnail(secs)?;
        }
        Ok(())
    })
    .await
}

/// Generic window fullscreen toggle (manga/LN reader fullscreen, Todo.md):
/// toggles the Tauri window only — no mpv involvement. Returns the new state.
#[tauri::command]
pub async fn window_toggle_fullscreen(state: State<'_, Arc<S>>) -> CmdResult<bool> {
    let app = state.inner().app.clone();
    run_blocking(move || {
        use tauri::Manager;
        let mut now = false;
        if let Some(win) = app.get_webview_window("main") {
            now = win.is_fullscreen().unwrap_or(false);
            if win.set_fullscreen(!now).is_ok() {
                now = !now;
            }
        }
        Ok(now)
    })
    .await
}

#[tauri::command]
pub async fn player_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.player.stop_process();
    Ok(())
}

/// Position the embedded mpv video window over the reader's `#player-host`
/// element. The frontend reports the element's bounding rect + the window
/// scale factor; `visible=false` hides the host (reader closed / navigated
/// away) without stopping playback. No-ops when mpv runs standalone.
#[tauri::command]
pub async fn player_layout(state: State<'_, Arc<S>>, x: f64, y: f64, w: f64, h: f64, scale: f64, visible: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    let app = st.app.clone();
    // Windows: move/resize the embedded child HWND (must run on the UI
    // thread). macOS/Linux webvideo (AVPlayer/GStreamer): the <video>
    // element is laid out by the DOM, so layout_standalone below no-ops.
    // The standalone-mpv fallback there translates the webview-relative
    // rect into screen physical px and drives mpv's runtime `geometry`
    // property off the main thread (IPC may block while mpv starts, and
    // that must never freeze the UI).
    #[cfg(windows)]
    {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(parent) = main_window_hwnd(&app2) else { return };
            if !visible || w <= 0.0 || h <= 0.0 {
                st.player.layout_video_host(parent, (0, 0, 0, 0));
                return;
            }
            let s = if scale > 0.0 { scale } else { 1.0 };
            st.player.layout_video_host(
                parent,
                (
                    (x * s).round() as i32,
                    (y * s).round() as i32,
                    (w * s).round() as i32,
                    (h * s).round() as i32,
                ),
            );
        });
    }
    #[cfg(target_os = "linux")]
    if st.player.video_host() != 0 {
        // Embedded X11 host window: same window-local physical rects as
        // the Windows child HWND, laid out on the UI thread. (Falls
        // through to the standalone path below when embedding is
        // unavailable, e.g. a pure-Wayland session without XWayland.)
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(parent) = main_window_hwnd(&app2) else { return };
            if !visible || w <= 0.0 || h <= 0.0 {
                st.player.layout_video_host(parent, (0, 0, 0, 0));
                return;
            }
            let s = if scale > 0.0 { scale } else { 1.0 };
            st.player.layout_video_host(
                parent,
                (
                    (x * s).round() as i32,
                    (y * s).round() as i32,
                    (w * s).round() as i32,
                    (h * s).round() as i32,
                ),
            );
        });
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        run_blocking(move || {
            use tauri::Manager;
            let Some(win) = app.get_webview_window("main") else { return Ok(()) };
            let bounds = if !visible || w <= 0.0 || h <= 0.0 {
                None
            } else {
                let s = if scale > 0.0 { scale } else { 1.0 };
                let bw = (w * s).round() as i32;
                let bh = (h * s).round() as i32;
                // Webview rect -> screen physical px. inner_position() is
                // the client-area origin, matching getBoundingClientRect's
                // viewport origin (decorations excluded).
                let (ox, oy) = win
                    .inner_position()
                    .map(|p| (p.x, p.y))
                    .unwrap_or((0, 0));
                let px = ox + (x * s).round() as i32;
                #[allow(unused_mut)]
                let mut py = oy + (y * s).round() as i32;
                // mpv's --geometry uses a bottom-left origin on macOS.
                #[cfg(target_os = "macos")]
                {
                    if let Ok(Some(mon)) = win.primary_monitor() {
                        let mh = mon.size().height as i32;
                        py = mh - (py + bh);
                    }
                }
                Some((px, py, bw, bh))
            };
            st.player.layout_standalone(bounds)?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// Clip a popup-shaped hole out of the embedded video windows so the
/// Thumbfast preview / player-settings popup (HTML, CSS z-index above
/// the video) paints over playback at that rect — playback itself never
/// moves or resizes. The frontend reports the popup's rect (CSS px +
/// scale factor); `visible=false` (or an empty rect list) restores the full video
/// surface. Must run on the main thread (window regions).
#[tauri::command]
pub async fn player_overlay_cutout(state: State<'_, Arc<S>>, rects: Vec<(f64, f64, f64, f64)>, scale: f64, visible: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    let _hide_popup = visible && !rects.is_empty();
    // `scale` only feeds the Windows/Linux hole-punching below; the
    // macOS/standalone path (popup hide) does not need it.
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = scale;
    // Windows: clip holes out of the embedded child HWNDs (must run on the
    // main thread because window regions are UI-thread state).
    #[cfg(windows)]
    {
        let app = st.app.clone();
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(parent) = main_window_hwnd(&app2) else { return };
            let s = if scale > 0.0 { scale } else { 1.0 };
            let phys: Vec<(i32, i32, i32, i32)> = if visible {
                rects.iter().filter(|r| r.2 > 0.0 && r.3 > 0.0).map(|(rx, ry, rw, rh)| ((rx * s).round() as i32, (ry * s).round() as i32, (rw * s).round() as i32, (rh * s).round() as i32)).collect()
            } else {
                Vec::new()
            };
            st.player.set_overlay_cutout(parent, phys);
        });
    }
    // Linux embedded (X11 host): shape a popup-shaped hole out of the host
    // and mpv's child window (XShape), on the UI thread like Windows.
    #[cfg(target_os = "linux")]
    if st.player.video_host() != 0 {
        let app = st.app.clone();
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(parent) = main_window_hwnd(&app2) else { return };
            let s = if scale > 0.0 { scale } else { 1.0 };
            let phys: Vec<(i32, i32, i32, i32)> = if visible {
                rects.iter().filter(|r| r.2 > 0.0 && r.3 > 0.0).map(|(rx, ry, rw, rh)| ((rx * s).round() as i32, (ry * s).round() as i32, (rw * s).round() as i32, (rh * s).round() as i32)).collect()
            } else {
                Vec::new()
            };
            st.player.set_overlay_cutout(parent, phys);
        });
        return Ok(());
    }
    // macOS (and Linux standalone fallback): the player is a separate
    // top-level window that cannot be hole-punched, so a popup over the
    // video (player-settings popover) minimizes it for as long as it is
    // open. Off the UI thread: IPC may block while mpv starts. (Webvideo
    // backends no-op in set_popup_hidden: popups are plain DOM there.)
    #[cfg(not(windows))]
    {
        run_blocking(move || {
            st.player.set_popup_hidden(_hide_popup);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[cfg(windows)]
fn main_window_hwnd(app: &tauri::AppHandle) -> Option<isize> {
    use tauri::Manager;
    let win = app.get_webview_window("main")?;
    use raw_window_handle::HasWindowHandle;
    let handle = win.window_handle().ok()?;
    match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get() as isize),
        _ => None,
    }
}
#[cfg(target_os = "linux")]
fn main_window_hwnd(app: &tauri::AppHandle) -> Option<isize> {
    use tauri::Manager;
    let win = app.get_webview_window("main")?;
    use raw_window_handle::HasWindowHandle;
    let handle = win.window_handle().ok()?;
    // Xlib handle (X11/XWayland session): the XID is the parent window the
    // embedded mpv host is created under. A Wayland handle has no XID —
    // embedding is impossible there and playback uses the standalone path.
    match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Xlib(h) => Some(h.window as isize),
        _ => None,
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
fn main_window_hwnd(_app: &tauri::AppHandle) -> Option<isize> {
    None
}

// (Removed player_bounds: it returned outer_position + inner_size — screen
// coordinates at full-window size — which the old open path used as the
// embedded host's initial rect, covering the whole app in black until the
// frontend's first real layout arrived. The host now starts 1x1 and is
// sized/shown exclusively by player_layout with the #player-host rect.)

// ---- settings ----

#[tauri::command]
pub async fn get_settings(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
        // FS walk OUTSIDE the DB guard (covers::size stats every cover file).
        let covers_size = covers::size();
        let covers_dir = covers::dir().to_string_lossy().into_owned();
        let db = st.db();
        let get = |k: &str, d: &str| -> String { db.setting(k).unwrap_or_else(|| d.to_string()) };
        let mut trackers = serde_json::Map::new();
        for (svc, _) in crate::trackers::services() {
            trackers.insert(svc.to_string(), serde_json::Value::String(db.tracker_token(svc).unwrap_or_default()));
        }
        Ok(serde_json::json!({
            "theme": get("theme", "default"),
            "sidebarCollapsed": get("sidebar_collapsed", "0") == "1",
            "librarySort": get("library_sort", "title"),
            "librarySortAscending": get("library_sort_ascending", "1") == "1",
            "server": st.server_url.lock().unwrap().clone(),
            "manageServer": st.manage_server.load(AO::SeqCst),
            "dlDir": st.dl_dir(),
            "hiddenDlDir": st.hidden_dl_dir(),
            "syncEnabled": st.sync_enabled.load(AO::SeqCst),
            "syncDeviceName": get("sync_device_name", ""),
            "syncRemotes": get("sync_remotes", ""),
            "syncShareFiles": get("sync_share_files", "0") == "1",
            "syncScopeMode": get("sync_scope_mode", "library"),
            "syncScopeExtension": get("sync_scope_extension", ""),
            "syncScopeSelected": get("sync_scope_selected", ""),
            "dlCbz": get("dl_cbz", "0") == "1",
            "autoDownload": get("auto_download", "0") == "1",
            "autoDlUnreadOnly": get("auto_dl_unread_only", "0") == "1",
            "srcLang": get("src_lang", "en"),
            "pinnedSources": get("pinned_sources", ""),
            "onlyPinnedSearch": get("only_pinned_search", "0") == "1",
            "sourcesHideInLibrary": get("sources_hide_in_library", "0") == "1",
            "mode": get("mode", "paged"),
            "rtl": get("rtl", "0") == "1",
            "dual": get("dual", "1") == "1",
            "scheduleHours": get("schedule_hours", "0").parse::<i64>().unwrap_or(0),
            "checkUpdatesOnStart": get("check_updates_on_start", "0") == "1",
            "powerUserFeatures": get("power_user_features", "0") == "1",
            "detailedSettings": get("detailed_settings", "0") == "1",
            "trackers": trackers,
            "hasHiddenPin": db.has_hidden_pin(),
            "coversSize": covers_size,
            "coversDir": covers_dir,
            "keybinds": get("keybinds", ""),
            "customColors": get("custom_colors", ""),
            "defaultThemeMode": get("default_theme_mode", "dark"),
            "customSchemePresets": get("custom_scheme_presets", ""),
            "novelFontSize": get("novel_font_size", "0"),
            "novelLineHeight": get("novel_line_height", "0"),
            "novelWidth": get("novel_width", "0"),
            "chapterSorts": get("chapter_sorts", "{}"),
            "animeAudioPref": crate::state::anime_audio_pref(&db),
            "animeQualityPref": crate::state::anime_quality_pref(&db),
        }))
    })
    .await
}

#[tauri::command]
pub async fn set_setting(state: State<'_, Arc<S>>, key: String, value: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        // No long-lived db guard: arms that start/stop processes must not
        // hold it across those calls (sync stop alone polls up to ~5s).
        match key.as_str() {
            "manage_server" => {
                let on = value == "1" || value == "true";
                st.manage_server.store(on, AO::SeqCst);
                st.db().set_setting("manage_server", if on { "1" } else { "0" });
                if on {
                    if st.srv.installed() {
                        st.srv.start();
                    }
                } else {
                    st.srv.stop();
                }
                // sources reload happens via the next list_sources call
            }
            "server" => {
                let v = suwayomi::norm(&value);
                *st.server_url.lock().unwrap() = v.clone();
                st.db().set_setting("server", &v);
            }
            "dl_dir" => {
                *st.dl_dir.lock().unwrap() = value.clone();
                st.db().set_setting("dl_dir", &value);
                // The Hidden root follows the new main folder (sibling
                // `hidden`) unless the user picked a custom one.
                st.refresh_hidden_dl_dir();
                // Repoint the managed sync folder at the new downloads folder.
                let _ = st.sync_m.set_folder(&PathBuf::from(&value));
            }
            "hidden_dl_dir" => {
                *st.hidden_dl_dir.lock().unwrap() = value.clone();
                st.db().set_setting("hidden_dl_dir", &value);
                let _ = downloads::ensure_hidden_root(&PathBuf::from(&value));
            }
            "sync_enabled" => {
                let on = value == "1" || value == "true";
                st.sync_enabled.store(on, AO::SeqCst);
                st.db().set_setting("sync_enabled", if on { "1" } else { "0" });
                if on {
                    if st.sync_m.installed() {
                        st.sync_m.start();
                    } else {
                        st.sync_m.install();
                    }
                } else {
                    st.sync_m.stop();
                }
            }
            "sync_device_name" => {
                st.db().set_setting("sync_device_name", value.trim());
                let folder = st.sync_m.folder_path();
                let remotes = st.sync_m.remotes();
                st.sync_m.configure(folder, remotes, value.trim().to_string());
            }
            "sync_remotes" => {
                st.db().set_setting("sync_remotes", value.trim());
            }
            "schedule_hours" => {
                let db = st.db();
                db.set_setting("schedule_hours", &value);
                if value != "0" && db.setting("last_auto_update").is_none() {
                    db.set_setting("last_auto_update", &db::now().to_string());
                }
            }
            _ => {
                if let Some(svc) = key.strip_prefix("tracker_token_") {
                    st.db().set_tracker_token(svc, &value);
                } else {
                    st.db().set_setting(&key, &value);
                }
            }
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn save_nav_settings(state: State<'_, Arc<S>>, order: Vec<String>, hidden: Vec<String>, current: String) -> CmdResult<Option<String>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let hidden_set: HashSet<String> = hidden.into_iter().collect();
        Ok(logic::save_nav_settings(&st.db(), &order, &hidden_set, &current))
    })
    .await
}


// ---- trackers ----
// Only token validation is exposed: series↔tracker linking happens outside
// the UI (links, if any, arrive via restored backups), and progress is
// pushed automatically by `state::push_tracker_progress`.

#[tauri::command]
pub async fn tracker_whoami(_state: State<'_, Arc<S>>, service: String, token: String) -> CmdResult<String> {
    run_blocking(move || crate::trackers::whoami(&service, token.trim())).await
}

// ---- migration ----

#[tauri::command]
pub async fn migrate_search(state: State<'_, Arc<S>>, manga_id: i64, source_id: String, query: String) -> CmdResult<Vec<EntryDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        // Migration stays inside the series' own partition.
        let m = guard_series_visible(&st, manga_id)?;
        guard_source_scope(&st, &source_id, m.hidden)?;
        let src = st.source(&source_id).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let q = if query.trim().is_empty() { m.title.clone() } else { query };
        let (items, _) = src.search(&q, 1)?;
        Ok(entries_dto(&st, &source_id, items, m.hidden))
    })
    .await
}

#[tauri::command]
pub async fn migrate_series(state: State<'_, Arc<S>>, manga_id: i64, source_id: String, entry_key: String) -> CmdResult<i64> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = guard_series_visible(&st, manga_id)?;
        guard_source_scope(&st, &source_id, m.hidden)?;
        let snapshot = st.db().chapters(manga_id);
        let new_id = st.db().migrate_manga(manga_id, &source_id, &entry_key)?;
        let (mk, src) = {
            let m = st.db().manga(new_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
            (m.key.clone(), src)
        };
        if let Ok(chs) = src.chapters(&mk) {
            let _ = st.db().save_chapters(new_id, &chs);
            let news = st.db().chapters(new_id);
            st.db().apply_migration_progress(new_id, &snapshot, &news);
        }
        Ok(new_id)
    })
    .await
}


/// Show a native file dialog on the UI thread, parented to the main
/// window (Windows/macOS): parented = modal to our window instead of
/// opening behind it, and macOS panels are main-thread-affine (the sync
/// API off the AppKit main thread is unsafe). Outer `None` = the
/// main-thread dispatch itself failed (caller falls back to the
/// blocking-pool dialog); `Some(None)` = user cancelled.
/// Linux keeps the xdg-portal dialog on the blocking pool (the portal
/// parents windows itself and needs no main-thread hop).
#[cfg(any(windows, target_os = "macos"))]
fn dialog_on_main<F>(app: &tauri::AppHandle, build: F) -> Option<Option<PathBuf>>
where
    F: FnOnce(rfd::FileDialog) -> Option<PathBuf> + Send + 'static,
{
    use tauri::Manager;
    let (tx, rx) = std::sync::mpsc::channel::<Option<PathBuf>>();
    let app2 = app.clone();
    if app
        .run_on_main_thread(move || {
            let result = app2.get_webview_window("main").and_then(|win| build(rfd::FileDialog::new().set_parent(&win)));
            let _ = tx.send(result);
        })
        .is_err()
    {
        return None;
    }
    rx.recv().ok()
}

#[tauri::command]
pub async fn pick_folder(state: State<'_, Arc<S>>, start: String) -> CmdResult<Option<String>> {
    let app = state.inner().app.clone();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = &app;
    run_blocking(move || {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let start = start.clone();
            if let Some(p) = dialog_on_main(&app, move |d| {
                let mut d = d;
                if !start.is_empty() {
                    d = d.set_directory(&start);
                }
                d.pick_folder()
            }) {
                return Ok(p.map(|p| p.to_string_lossy().to_string()));
            }
        }
        let mut d = rfd::FileDialog::new();
        if !start.is_empty() {
            d = d.set_directory(&start);
        }
        Ok(d.pick_folder().map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

#[tauri::command]
pub async fn pick_file(state: State<'_, Arc<S>>, filters: Vec<(String, Vec<String>)>, start: String) -> CmdResult<Option<String>> {
    let app = state.inner().app.clone();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = &app;
    run_blocking(move || {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let filters = filters.clone();
            let start = start.clone();
            if let Some(p) = dialog_on_main(&app, move |d| {
                let mut d = d;
                if !start.is_empty() {
                    d = d.set_directory(&start);
                }
                for (name, exts) in &filters {
                    d = d.add_filter(name, exts);
                }
                d.pick_file()
            }) {
                return Ok(p.map(|p| p.to_string_lossy().to_string()));
            }
        }
        let mut d = rfd::FileDialog::new();
        if !start.is_empty() {
            d = d.set_directory(&start);
        }
        for (name, exts) in &filters {
            d = d.add_filter(name, exts);
        }
        Ok(d.pick_file().map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

#[tauri::command]
pub async fn save_file(state: State<'_, Arc<S>>, default_name: String, filters: Vec<(String, Vec<String>)>, start: String) -> CmdResult<Option<String>> {
    let app = state.inner().app.clone();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = &app;
    run_blocking(move || {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let filters = filters.clone();
            let start = start.clone();
            let default_name = default_name.clone();
            if let Some(p) = dialog_on_main(&app, move |d| {
                let mut d = d.set_file_name(&default_name);
                if !start.is_empty() {
                    d = d.set_directory(&start);
                }
                for (name, exts) in &filters {
                    d = d.add_filter(name, exts);
                }
                d.save_file()
            }) {
                return Ok(p.map(|p| p.to_string_lossy().to_string()));
            }
        }
        let mut d = rfd::FileDialog::new().set_file_name(&default_name);
        if !start.is_empty() {
            d = d.set_directory(&start);
        }
        for (name, exts) in &filters {
            d = d.add_filter(name, exts);
        }
        Ok(d.save_file().map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

// ---- backup / updates / misc ----

#[tauri::command]
pub async fn export_backup(path: String) -> CmdResult<String> {
    run_blocking(move || {
        let p = PathBuf::from(&path);
        crate::backup::export_backup(&p)?;
        Ok(format!("Backup written to {}", p.display()))
    })
    .await
}

#[tauri::command]
pub async fn restore_backup(path: String) -> CmdResult<String> {
    run_blocking(move || crate::backup::restore_backup(&PathBuf::from(&path))).await
}

#[tauri::command]
pub async fn clear_cover_cache() -> CmdResult<()> {
    run_blocking(move || {
        covers::clear();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn check_for_updates() -> CmdResult<Option<serde_json::Value>> {
    run_blocking(move || {
        let rel = crate::updates::fetch_latest()?;
        if crate::updates::is_newer(&rel.tag, crate::updates::current_version()) {
            Ok(Some(serde_json::json!({
                "version": rel.version,
                "url": rel.url,
                "body": rel.body,
                "publishedAt": rel.published_at,
                "assetName": rel.asset_name,
                "assetSize": rel.asset_size,
                "hasAsset": !rel.asset_url.is_empty(),
            })))
        } else {
            Ok(None)
        }
    })
    .await
}

#[tauri::command]
pub async fn download_and_install_update(app: tauri::AppHandle) -> CmdResult<String> {
    run_blocking(move || crate::updates::download_and_install(&app)).await
}

#[tauri::command]
pub async fn open_external(url: String) -> CmdResult<()> {
    open_url(&url).map_err(|e| e.to_string())
}

/// Opens the source's site in its own WebView window (persistent profile
/// per site: logins and Cloudflare checks survive restarts, and cookies
/// captured from it are shared with the app's own fetches). When no site
/// is known for the source, returns `{ needsUrl: true }` so the UI asks
/// for the site URL once (`set_source_webview_site` remembers it).
#[tauri::command]
pub async fn open_source_webview(state: State<'_, Arc<S>>, app: tauri::AppHandle, source_id: String) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
        let Some(url) = crate::webview::site_url_for(&st, &source_id) else {
            return Ok(serde_json::json!({ "needsUrl": true }));
        };
        let name = st.source_info(&source_id).map(|i| i.name).unwrap_or_default();
        crate::webview::open_for_source(&app, &source_id, &url, &name).map_err(|e| anyhow::anyhow!(e))?;
        let has_cookies = crate::webview::host_of(&url).is_some_and(|h| crate::webview::has_cookies_for_host(&h));
        Ok(serde_json::json!({ "needsUrl": false, "url": url, "hasCookies": has_cookies }))
    })
    .await
}

/// Remembers a source's site URL (entered in the WebView prompt when the
/// extension server doesn't expose one) and returns the normalized URL.
#[tauri::command]
pub async fn set_source_webview_site(state: State<'_, Arc<S>>, source_id: String, url: String) -> CmdResult<String> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        crate::webview::save_site_url(&db, &source_id, &url)
            .ok_or_else(|| anyhow::anyhow!("That doesn't look like a website address — try e.g. https://example.com"))
    })
    .await
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // xdg-open is not guaranteed on minimal Linux installs (and
        // spawn failure there used to surface as a bare NotFound while
        // Windows/macOS essentially cannot fail this way). Fall back to
        // `gio open` (glib2, present wherever GTK is), then report both.
        match std::process::Command::new("xdg-open").arg(url).spawn() {
            Ok(_) => Ok(()),
            Err(xdg_err) => match std::process::Command::new("gio").args(["open", url]).spawn() {
                Ok(_) => Ok(()),
                Err(_) => Err(std::io::Error::new(
                    xdg_err.kind(),
                    format!("could not open the link (no working xdg-open or gio found): {xdg_err}"),
                )),
            },
        }
    }
}

// ---- image serving (loopback HTTP + custom protocol fallback) ----

/// Extracts the encoded target URL from a full request URI
/// (`tachipi://img/<enc>`, `http://tachipi.localhost/img/<enc>`, ...).
pub fn serve_image(uri: String, state: Option<&AppState>) -> Result<(Vec<u8>, &'static str), String> {
    let raw = uri
        .split_once("/img/")
        .map(|(_, rest)| rest)
        .or_else(|| uri.strip_prefix("tachipi://img/"))
        .ok_or("bad image uri")?;
    serve_image_path(raw, state)
}

/// Serves cover/page bytes for the percent-encoded target URL taken from the
/// `/img/<encoded>` path segment: local `file:`/`cbz:` pages via the downloads
/// helpers, remote covers through the on-disk cover cache (same as egui).
pub fn serve_image_path(encoded: &str, state: Option<&AppState>) -> Result<(Vec<u8>, &'static str), String> {
    let url = {
        let d = percent_decode(encoded);
        // double-encoded payloads (e.g. %252F) — decode until stable, max 3x
        let mut cur = d;
        for _ in 0..2 {
            let n = percent_decode(&cur);
            if n == cur { break; }
            cur = n;
        }
        cur
    };
    let bytes = if url.starts_with("file:") || url.starts_with("cbz:") {
        downloads::read_local(&url).map_err(|e| e.to_string())?
    } else if let Some(b) = covers::read(&url) {
        b
    } else {
        let mut req = crate::source::client().get(&url);
        // Cookies solved/logged in via the source's WebView window gate
        // some cover/page CDNs just like they gate the site itself.
        if let Some(cookie) = crate::webview::cookies_for_url(&url) {
            req = req.header("Cookie", cookie);
        }
        let b = req
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .bytes()
            .map_err(|e| e.to_string())?
            .to_vec();
        // Only library covers are cached: browse/search covers and reader
        // page images (same proxy) must not fill the cover cache forever.
        let keep = state.map(|st| st.db().cover_in_library(&url)).unwrap_or(false);
        if !b.is_empty() && keep {
            covers::write(&url, &b);
        }
        b
    };
    let mime = guess_mime(&bytes);
    Ok((bytes, mime))
}

fn guess_mime(b: &[u8]) -> &'static str {
    if b.starts_with(b"\x89PNG") {
        "image/png"
    } else if b.starts_with(b"\xff\xd8") {
        "image/jpeg"
    } else if b.starts_with(b"GIF8") {
        "image/gif"
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::source::MangaEntry;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Regression: `get_manga` held the Db mutex while `manga_dto` resolved
    /// the source display name — with an empty live-sources list that fell
    /// back to `state.db()`, re-locking the same non-reentrant mutex and
    /// hanging forever on “Loading…”. Both halves are pinned here.
    #[test]
    fn manga_dto_builds_under_held_guard() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let db = Db::open_in_memory_for_test();
            let id = db
                .upsert_manga("tachidesk:2131019126180322627", &MangaEntry { key: "33".into(), title: "Frieren".into(), ..Default::default() })
                .unwrap();
            db.set_favorite(id, true);
            // saved source row so the db fallback path is exercised
            let _ = db.0.execute(
                "INSERT INTO sources(id,name,lang) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name, lang=excluded.lang",
                rusqlite::params!["tachidesk:2131019126180322627", "Weeb Central", "en"],
            );
            let m = db.manga(id).unwrap();
            // Empty live-sources list, exactly the state that triggered the
            // hang (Browse never visited); the guard stays held throughout.
            let dto = {
                let guard = &db;
                let mut d = MangaDto::from(&m);
                d.category_id = guard.manga_category(m.id);
                d.auto_download = guard.manga_auto_download(m.id);
                d.reader = guard.manga_reader(m.id).map(|(mode, rtl, dual)| ReaderDto { mode, rtl, dual });
                d.source_name = crate::state::resolve_source_name(&[], guard, &m.source);
                d
            };
            let defaults = reader_defaults(&db);
            let _ = tx.send((dto.title, dto.source_name, defaults.mode));
        });
        let (title, source_name, mode) = rx.recv_timeout(Duration::from_secs(10)).expect("get_manga helpers deadlocked");
        assert_eq!(title, "Frieren");
        assert_eq!(source_name, "Weeb Central");
        assert_eq!(mode, "paged");
    }

    /// Regression (black-window-on-startup): `EngineDto` was built with two
    /// `state.db()` temporaries in ONE struct literal (`webview_on` +
    /// `audio_pref`). Struct-literal temporaries live until the end of the
    /// statement, so the second lock self-deadlocked — `app_meta` never
    /// returned and the window stayed empty. The fix takes ONE guard for
    /// both fields; pin that pattern (and the pref semantics) here.
    #[test]
    fn engine_pref_fields_share_one_db_guard() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let db = Db::open_in_memory_for_test();
            db.set_setting("anime_webview", "1");
            db.set_setting("anime_audio_pref", "dub");
            // The fixed pattern from app_meta / engine_dto_blocking:
            let (webview_on, audio_pref) = {
                let guard = &db;
                (guard.setting("anime_webview").as_deref() == Some("1"), crate::state::anime_audio_pref(guard))
            };
            let _ = tx.send((webview_on, audio_pref));
        });
        let (webview_on, audio_pref) = rx.recv_timeout(Duration::from_secs(10)).expect("engine pref fields deadlocked");
        assert!(webview_on);
        assert_eq!(audio_pref, "dub");
        // Defaults on a bare DB: webview on (matches the fork's CEF
        // default), audio pref subs.
        let db = Db::open_in_memory_for_test();
        let (webview_on, audio_pref) = {
            let guard = &db;
            (guard.setting("anime_webview").as_deref() != Some("0"), crate::state::anime_audio_pref(guard))
        };
        assert!(webview_on);
        assert_eq!(audio_pref, "sub");
    }

    /// The official Aniyomi index shape must parse (Tachiyomi repo format).
    #[test]
    fn aniyomi_index_parses() {
        let json = r#"[
          {"name":"Aniyomi: Google Drive","pkg":"eu.kanade.tachiyomi.animeextension.all.googledrive","apk":"aniyomi-all.googledrive-v14.15.apk","lang":"all","code":15,"version":"14.15","nsfw":0,"sources":[{"name":"Google Drive","lang":"all","id":"4222017068256633289","baseUrl":"https://drive.google.com"}]},
          {"name":"Aniyomi: Jellyfin","pkg":"eu.kanade.tachiyomi.animeextension.all.jellyfin","apk":"aniyomi-all.jellyfin-v14.17.apk","lang":"all","code":17,"version":"14.17","nsfw":0,"sources":[{"name":"Jellyfin (1)","lang":"all","id":"1100359934660540567","baseUrl":""},{"name":"Jellyfin (2)","lang":"all","id":"5716273013801838310","baseUrl":""}]}
        ]"#;
        let items = parse_anime_index(json).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].pkg, "eu.kanade.tachiyomi.animeextension.all.googledrive");
        // Display names lose the redundant "Aniyomi:" repo prefix at parse.
        assert_eq!(items[0].name, "Google Drive");
        assert_eq!(items[1].name, "Jellyfin");
        assert_eq!(items[0].code, 15);
        assert_eq!(items[0].sources[0].id, "4222017068256633289");
        assert_eq!(items[1].sources.len(), 2);
        // A malformed payload is an error, not a panic (callers fall back to cache).
        assert!(parse_anime_index("not json").is_err());
        assert!(parse_anime_index("{}").is_err());
    }

    #[test]
    fn clean_anime_ext_name_strips_aniyomi_prefix() {
        assert_eq!(clean_anime_ext_name("Aniyomi: HiAnime"), "HiAnime");
        // Case-insensitive, space after the colon optional, ends trimmed.
        assert_eq!(clean_anime_ext_name("aniyomi:Jellyfin"), "Jellyfin");
        assert_eq!(clean_anime_ext_name("  Aniyomi:  Google Drive  "), "Google Drive");
        // Only the first prefix goes; later colons are part of the name.
        assert_eq!(clean_anime_ext_name("Aniyomi: Re:ANIME"), "Re:ANIME");
        // No prefix / nothing after it / empty: unchanged (trimmed).
        assert_eq!(clean_anime_ext_name("HiAnime"), "HiAnime");
        assert_eq!(clean_anime_ext_name("NotAniyomi: Foo"), "NotAniyomi: Foo");
        assert_eq!(clean_anime_ext_name("Aniyomi"), "Aniyomi");
        assert_eq!(clean_anime_ext_name("Aniyomi: "), "Aniyomi:");
        assert_eq!(clean_anime_ext_name(""), "");
        // Multi-byte leading char must not panic on the prefix slice.
        assert_eq!(clean_anime_ext_name("Éclair: Foo"), "Éclair: Foo");
    }

    #[test]
    fn anime_repositories_roundtrip() {
        let db = Db::open_in_memory_for_test();
        assert!(db.anime_repositories().is_empty());
        db.add_anime_repository(DEFAULT_ANIME_REPO);
        db.add_anime_repository(DEFAULT_ANIME_REPO); // idempotent
        assert_eq!(db.anime_repositories().len(), 1);
        db.set_anime_repository_enabled(DEFAULT_ANIME_REPO, false);
        assert_eq!(db.anime_repositories()[0].1, false);
        db.upsert_anime_extension(
            "eu.kanade.tachiyomi.animeextension.all.jellyfin",
            "Aniyomi: Jellyfin",
            "all",
            "14.17",
            17,
            "aniyomi-all.jellyfin-v14.17.apk",
            false,
            DEFAULT_ANIME_REPO,
            r#"[{"name":"Jellyfin (1)","lang":"all","id":"1100359934660540567","baseUrl":""}]"#,
        ).unwrap();
        let exts = db.anime_extensions();
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].4, 17);
        db.delete_anime_extension("eu.kanade.tachiyomi.animeextension.all.jellyfin");
        assert!(db.anime_extensions().is_empty());
        db.remove_anime_repository(DEFAULT_ANIME_REPO);
        assert!(db.anime_repositories().is_empty());
        // Package validation rejects traversal-y ids used as folder names.
        assert!(anime_validate_pkg("../evil").is_err());
        assert!(anime_validate_pkg("eu.kanade.tachiyomi.animeextension.en.site").is_ok());
    }

    /// Duplicate packages across repos (Todo.md): the clicked repo wins,
    /// otherwise the highest version code — never the first repo listed.
    #[test]
    fn anime_duplicate_pkg_resolution() {
        let mk = |name: &str, pkg: &str, code: i64, repo: &str| AnimeIndexItem {
            repo_url: repo.to_string(), name: name.to_string(), pkg: pkg.to_string(),
            code, ..Default::default()
        };
        let items = vec![
            mk("Site", "eu.test.site", 5, "https://a.example/index.min.json"),
            mk("Site", "eu.test.site", 9, "https://b.example/index.min.json"),
            mk("Site", "eu.test.site", 7, "https://c.example/index.min.json"),
            mk("Other", "eu.test.other", 1, "https://a.example/index.min.json"),
        ];
        assert_eq!(pick_anime_index_item(&items, "eu.test.site", "https://b.example/index.min.json").unwrap().code, 9);
        assert_eq!(pick_anime_index_item(&items, "eu.test.site", "https://a.example/index.min.json").unwrap().code, 5);
        assert_eq!(pick_anime_index_item(&items, "eu.test.site", "").unwrap().code, 9);
        assert_eq!(pick_anime_index_item(&items, "eu.test.site", "https://gone.example/index.min.json").unwrap().code, 9);
        assert!(pick_anime_index_item(&items, "eu.test.missing", "").is_none());
        assert!(!server_has_build(&[("eu.test.site".into(), 8)], "eu.test.site", 9));
        assert!(server_has_build(&[("eu.test.site".into(), 8), ("eu.test.site".into(), 9)], "eu.test.site", 9));
    }

    /// Display dedupe (Todo.md): the same package in several repos shows
    /// only its LATEST version (the Anikage 14.10/code10 vs 16.11/code11
    /// shape), regardless of list order.
    #[test]
    fn dedupe_keeps_latest_anime_and_ln() {
        let dto = |pkg: &str, version: &str, code: i64, repo: &str| AnimeExtDto {
            pkg: pkg.into(), name: "Site".into(), lang: "en".into(), version: version.into(),
            code, apk: "x.apk".into(), nsfw: false, repo_url: repo.into(), repo_name: repo.into(),
            sources: vec![], installed: false, has_update: false,
        };
        let a = vec![
            dto("eu.test.site", "14.10", 10, "https://yuzono.example/index.min.json"),
            dto("eu.test.site", "16.11", 11, "https://salman.example/index.min.json"),
            dto("eu.test.other", "1.0", 1, "https://a.example/index.min.json"),
        ];
        let out = dedupe_latest_anime(a);
        assert_eq!(out.len(), 2);
        let site = out.iter().find(|e| e.pkg == "eu.test.site").unwrap();
        assert_eq!(site.version, "16.11");
        assert_eq!(site.code, 11);
        let rev = dedupe_latest_anime(vec![
            dto("eu.test.site", "16.11", 11, "https://salman.example/index.min.json"),
            dto("eu.test.site", "14.10", 10, "https://yuzono.example/index.min.json"),
        ]);
        assert_eq!(rev.len(), 1);
        assert_eq!(rev[0].version, "16.11");

        let ln = |id: &str, version: &str, repo: &str| LnPluginDto {
            id: id.into(), name: "P".into(), site: "".into(), lang: "en".into(),
            version: version.into(), url: "".into(), icon_url: "".into(),
            repo_url: repo.into(), repo_name: repo.into(), installed: false, has_update: false,
        };
        let out = dedupe_latest_ln(vec![
            ln("p1", "1.9", "https://a.example/ln.json"),
            ln("p1", "1.10", "https://b.example/ln.json"),
            ln("p2", "2.0", "https://a.example/ln.json"),
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out.iter().find(|e| e.id == "p1").unwrap().version, "1.10");
    }

    #[test]
    fn anime_catalog_meta_labels_known_urls_only() {
        // No catalog seeding anymore: the metadata lookup only labels
        // URLs the user added themselves, and the repository list
        // starts empty on a fresh install.
        let db = Db::open_in_memory_for_test();
        assert!(db.anime_repositories().is_empty());
        assert!(anime_catalog_meta(DEFAULT_ANIME_REPO).is_some());
        assert!(anime_catalog_meta("https://example.com/custom/index.min.json").is_none());
        assert!(ANIME_REPO_CATALOG.iter().all(|(_, u, _, _)| anime_catalog_meta(u).is_some()));
    }

}


