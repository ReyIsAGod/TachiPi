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
use anyhow::Result;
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

// ---- meta / bootstrap ----

#[tauri::command]
pub async fn app_meta(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    let (nav_order, nav_hidden) = {
        let db = state.db();
        logic::parse_nav_order(db.setting("nav_order").as_deref(), db.setting("nav_hidden").as_deref())
    };
    Ok(serde_json::json!({
        "version": crate::updates::current_version(),
        "tabs": logic::visible_tabs(&nav_order, &nav_hidden),
        "navOrder": nav_order,
        "navHidden": nav_hidden.iter().cloned().collect::<Vec<_>>(),
        "firstTab": logic::first_visible_tab(&nav_order, &nav_hidden),
        "theme": state.db().setting("theme").unwrap_or_else(|| "default".into()),
        "customColors": state.db().setting("custom_colors"),
        "defaultThemeMode": state.db().setting("default_theme_mode").unwrap_or_else(|| "dark".into()),
        "sidebarCollapsed": state.db().setting("sidebar_collapsed").as_deref() == Some("1"),
        "librarySort": state.db().setting("library_sort"),
        "librarySortAscending": state.db().setting("library_sort_ascending").as_deref() != Some("0"),
        "server": ServerDto::from_manager(&state.srv, state.manage_server.load(AO::SeqCst)),
        "lnServer": LnServerDto::from_manager(&state.ln_srv),
        "player": PlayerDto::from_manager(&state.player),
        "sync": SyncDto::from_manager(&state.sync_m, state.sync_enabled.load(AO::SeqCst), &state::sync_scope_view(&state)),
        "dlDir": state.dl_dir(),
        "downloadsRoot": state.dl_dir(),
        "coversDir": covers::dir().to_string_lossy(),
        "coversSize": covers::size(),
        "dataDir": db::data_dir().to_string_lossy(),
        "imageBase": state.image_base(),
    }))
}

// ---- library ----

pub fn lib_items(state: &AppState) -> Vec<LibMangaDto> {
    let db = state.db();
    let hidden: HashSet<i64> = db.all_manga().into_iter().filter(|m| m.hidden).map(|m| m.id).collect();
    db.library()
        .iter()
        .filter(|m| !hidden.contains(&m.id))
        .map(|m| {
            let mut d = LibMangaDto::from(m);
            d.category_id = db.manga_category(m.id);
            d
        })
        .collect()
}

#[tauri::command]
pub async fn get_library(state: State<'_, Arc<S>>) -> CmdResult<Vec<LibMangaDto>> {
    let st = state.inner().clone();
    run_blocking(move || Ok(lib_items(&st))).await
}

#[tauri::command]
pub async fn get_categories(state: State<'_, Arc<S>>) -> CmdResult<Vec<CategoryDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        let counts: HashMap<i64, i64> = db.library().iter().fold(HashMap::new(), |mut acc, m| {
            *acc.entry(db.manga_category(m.id)).or_insert(0) += 1;
            acc
        });
        Ok(db
            .categories()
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
pub async fn create_category(state: State<'_, Arc<S>>, name: String) -> CmdResult<i64> {
    let st = state.inner().clone();
    run_blocking(move || st.db().create_category(&name)).await
}

#[tauri::command]
pub async fn rename_category(state: State<'_, Arc<S>>, id: i64, name: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || st.db().rename_category(id, &name)).await
}

#[tauri::command]
pub async fn delete_category(state: State<'_, Arc<S>>, id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.db().delete_category(id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn move_category(state: State<'_, Arc<S>>, id: i64, delta: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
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

pub fn chapter_dtos(state: &AppState, manga_id: i64, downloaded: &HashSet<i64>) -> Vec<ChapterDto> {
    let db = state.db();
    let chs = db.chapters(manga_id);
    let queue = state.dl_queue.lock().unwrap();
    chs.iter()
        .map(|c| {
            let mut d = ChapterDto::from(c);
            d.downloaded = downloaded.contains(&c.id);
            if let Some(j) = queue.iter().find(|j| j.chapter_id == c.id) {
                match j.state.as_str() {
                    "failed" => d.queued = Some("failed".into()),
                    "running" => {
                        d.progress = Some(format!(
                            "{}/{}",
                            j.prog.done.load(AO::SeqCst),
                            j.prog.total.load(AO::SeqCst)
                        ));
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
        let dto = manga_dto(&st, &db, &m);
        let defaults = reader_defaults(&db);
        let ndefaults = novel_defaults(&db);
        drop(db);
        let downloaded = st.downloaded_ids(id);
        let chapters = chapter_dtos(&st, id, &downloaded);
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
        }
    }
}

#[tauri::command]
pub async fn open_entry(state: State<'_, Arc<S>>, source_id: String, entry: EntryInput) -> CmdResult<i64> {
    let st = state.inner().clone();
    run_blocking(move || {
        let e = entry.into_entry();
        st.db().upsert_manga(&source_id, &e)
    })
    .await
}

pub fn apply_details(state: &AppState, id: i64, e: &MangaEntry) {
    let old = state.db().manga(id);
    state.db().update_details(id, e);
    if let Some(o) = old {
        if !e.title.is_empty() && o.title != e.title {
            let mut renamed = o.clone();
            renamed.title = e.title.clone();
            if let (Some(from), Some(to)) = (state.manga_dl_dir(&o), state.manga_dl_dir(&renamed)) {
                if from.exists() && !to.exists() {
                    let _ = std::fs::rename(from, to);
                }
            }
        }
    }
}


#[tauri::command]
pub async fn refresh_manga(state: State<'_, Arc<S>>, id: i64, with_cover: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = st.db().manga(id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let (e, _) = if with_cover {
            logic::refresh_meta_title(&*src, &m.key, &m.title, m.cover.clone())?
        } else {
            (src.details(&m.key)?, false)
        };
        apply_details(&st, id, &e);
        // refresh chapters too (details refresh in the old app fetched both)
        let chs = src.chapters(&e.key)?;
        let _ = st.db().save_chapters(id, &chs);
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
        if let Some(m) = st.db().manga(id) {
            if delete_downloads {
                if let Some(dir) = st.manga_dl_dir(&m) {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
            // Latest change wins everywhere: deleting downloads is a sync event too.
            for c in st.db().chapters(id) {
                st.db().sync_mark_downloaded(c.id, false);
            }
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
        st.db().set_hidden(id, hidden);
        Ok(())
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
        let downloaded = st.downloaded_ids(manga_id);
        Ok(chapter_dtos(&st, manga_id, &downloaded))
    })
    .await
}

#[tauri::command]
pub async fn fetch_chapters(state: State<'_, Arc<S>>, manga_id: i64) -> CmdResult<Vec<ChapterDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let m = st.db().manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let chs = src.chapters(&m.key)?;
        st.db().save_chapters(manga_id, &chs)?;
        let downloaded = st.downloaded_ids(manga_id);
        Ok(chapter_dtos(&st, manga_id, &downloaded))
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
pub async fn mark_previous(state: State<'_, Arc<S>>, manga_id: i64, chapter_index: usize, read: bool) -> CmdResult<usize> {
    let st = state.inner().clone();
    run_blocking(move || {
        let chs = st.db().chapters(manga_id);
        let ids = logic::previous_ids(&chs, chapter_index);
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
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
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
    pub downloaded: bool,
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
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(html) = downloads::local_text(&p) {
                return Ok(NovelChapterDto { html, downloaded: true });
            }
        }
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        if !src.is_text() {
            anyhow::bail!("not a novel series");
        }
        let raw = src.chapter_text(&m.key, &ch.key)?;
        let clean = crate::noveltext::sanitize(&raw, &src.site_base(), &st.image_base());
        Ok(NovelChapterDto { html: clean, downloaded: false })
    })
    .await
}

/// Anime episode stream (freshly resolved; never persisted). Downloaded
/// episodes short-circuit to their local file.
#[tauri::command]
pub async fn get_episode_stream(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(v) = downloads::local_video(&p) {
                return Ok(serde_json::json!({
                    "url": v.to_string_lossy(),
                    "title": ch.name,
                    "headers": [],
                    "subtitleTracks": [],
                    "audioTracks": [],
                    "downloaded": true,
                    "progressSecs": ch.progress_secs,
                }));
            }
        }
        let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        if !src.is_video() {
            anyhow::bail!("not an anime series");
        }
        let v = src.episode_stream(&m.key, &ch.key)?;
        Ok(serde_json::json!({
            "url": v.url,
            "title": v.title,
            "headers": v.headers,
            "subtitleTracks": v.subtitle_tracks.iter().map(|t| serde_json::json!({"url": t.url, "lang": t.lang, "title": t.title})).collect::<Vec<_>>(),
            "audioTracks": v.audio_tracks.iter().map(|t| serde_json::json!({"url": t.url, "lang": t.lang, "title": t.title})).collect::<Vec<_>>(),
            "downloaded": false,
            "progressSecs": ch.progress_secs,
        }))
    })
    .await
}

/// Save watched position for an anime episode (seconds). Read-marking at
/// ≥90% / end-of-file happens in `Db::set_episode_progress`.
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
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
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
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        if let Some(dir) = st.manga_dl_dir(&m) {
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
        state::queue_chapter_rows(&st, &m, chs)
    })
    .await?;
    state::pump_downloads(st.clone());
    Ok(added)
}


#[tauri::command]
pub async fn get_downloads(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    let jobs = state::snapshot_jobs(&st);
    Ok(serde_json::json!({ "jobs": jobs, "paused": st.dl_paused.load(AO::SeqCst), "dlDir": st.dl_dir() }))
}

#[tauri::command]
pub async fn set_downloads_paused(state: State<'_, Arc<S>>, paused: bool) -> CmdResult<()> {
    let st = state.inner().clone();
    st.dl_paused.store(paused, AO::SeqCst);
    if paused {
        let q = st.dl_queue.lock().unwrap();
        for j in q.iter().filter(|j| j.state == "running") {
            j.prog.cancel.store(true, AO::SeqCst);
        }
    } else {
        state::pump_downloads(st.clone());
    }
    state::emit_jobs(&st.app, &st);
    Ok(())
}

#[tauri::command]
pub async fn cancel_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(pos) = q.iter().position(|j| j.id == id) {
            if q[pos].state == "running" {
                q[pos].prog.cancel.store(true, AO::SeqCst);
            } else {
                q.remove(pos);
            }
        }
    }
    state::emit_jobs(&st.app, &st);
    Ok(())
}

#[tauri::command]
pub async fn cancel_all_downloads(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    let ids: Vec<u64> = st.dl_queue.lock().unwrap().iter().map(|j| j.id).collect();
    for id in ids {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(pos) = q.iter().position(|j| j.id == id) {
            if q[pos].state == "running" {
                q[pos].prog.cancel.store(true, AO::SeqCst);
            } else {
                q.remove(pos);
            }
        }
    }
    state::emit_jobs(&st.app, &st);
    Ok(())
}

#[tauri::command]
pub async fn retry_download(state: State<'_, Arc<S>>, id: u64) -> CmdResult<()> {
    let st = state.inner().clone();
    {
        let mut q = st.dl_queue.lock().unwrap();
        if let Some(j) = q.iter_mut().find(|j| j.id == id) {
            j.state = "queued".into();
            j.error.clear();
            j.prog = Arc::new(downloads::Progress::default());
        }
    }
    state::pump_downloads(st.clone());
    Ok(())
}


// ---- import downloaded ----

#[tauri::command]
pub async fn import_downloaded(state: State<'_, Arc<S>>) -> CmdResult<String> {
    let st = state.inner().clone();
    run_blocking(move || {
        let r = import_downloaded_blocking(&st);
        if let Ok(_) = &r {
            // Files that just appeared count as fresh download events.
            let root = PathBuf::from(st.dl_dir());
            let db = st.db();
            for m in db.all_manga() {
                let Some(dir) = st.manga_dl_dir(&m) else { continue };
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

pub fn import_downloaded_blocking(state: &Arc<AppState>) -> anyhow::Result<String> {
    use tauri::Emitter;
    let app = state.app.clone();
    let root = PathBuf::from(state.dl_dir());
    let emit = |done: usize, total: usize, label: &str| {
        let _ = app.emit(
            "import-progress",
            serde_json::json!({ "done": done, "total": total, "label": label }),
        );
    };
    emit(0, 0, "Scanning downloads…");
    let found = downloads::scan_downloaded_series(&root);
    let total = found.len();
    let known: Vec<(String, String, bool, String)> = state
        .db()
        .all_manga()
        .into_iter()
        .filter(|m| !m.hidden)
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
                    let id = db.upsert_manga(sid, &entry).ok()?;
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
        return Ok(format!("No downloaded chapters found in {} (check Settings → Downloads → Folder).", state.dl_dir()));
    }
    {
        let db = state.db();
        let known2 = db.all_manga();
        for title in &added {
            if let Some(m) = known2.iter().find(|m| !m.favorite && &m.title == title) {
                db.set_favorite(m.id, true);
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

#[tauri::command]
pub async fn get_recents(state: State<'_, Arc<S>>) -> CmdResult<Vec<RecentDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        let since = db.setting("last_library_update").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        Ok(db.recents(since).iter().map(RecentDto::from).collect())
    })
    .await
}

#[tauri::command]
pub async fn get_history(state: State<'_, Arc<S>>) -> CmdResult<Vec<HistoryDto>> {
    let st = state.inner().clone();
    run_blocking(move || Ok(st.db().history().iter().map(HistoryDto::from).collect())).await
}

#[tauri::command]
pub async fn get_stats(state: State<'_, Arc<S>>) -> CmdResult<StatsDto> {
    let st = state.inner().clone();
    run_blocking(move || {
        let mut s = st.db().stats();
        let root = PathBuf::from(st.dl_dir());
        s.downloaded_chapters = downloads::scan_downloaded_series(&root).iter().map(|x| x.chapters as i64).sum();
        Ok(StatsDto::from(&s))
    })
    .await
}

// ---- hidden ----

#[tauri::command]
pub async fn get_hidden(state: State<'_, Arc<S>>) -> CmdResult<Vec<LibMangaDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        if !st.hidden_unlocked.load(AO::SeqCst) {
            anyhow::bail!("Hidden section is locked");
        }
        let db = st.db();
        Ok(db
            .hidden_library()
            .iter()
            .map(|m| {
                let mut d = LibMangaDto::from(m);
                d.category_id = db.manga_category(m.id);
                d
            })
            .collect())
    })
    .await
}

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
pub async fn update_library(state: State<'_, Arc<S>>) -> CmdResult<String> {
    let st = state.inner().clone();
    run_blocking(move || {
        let before = st.db().setting("last_library_update").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        let mut updated = 0usize;
        let mut queued = 0usize;
        let lib = st.db().library();
        for m in &lib {
            let Some(full) = st.db().manga(m.id) else { continue };
            let Some(src) = st.source(&full.source) else { continue };
            if let Ok(chs) = src.chapters(&full.key) {
                let _ = st.db().save_chapters(m.id, &chs);
                updated += 1;
            }
        }
        for m in &lib {
            queued += state::queue_auto_downloads(&st, m.id, before);
        }
        st.db().set_setting("last_library_update", &db::now().to_string());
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
pub async fn refresh_library_meta(state: State<'_, Arc<S>>) -> CmdResult<String> {
    let st = state.inner().clone();
    run_blocking(move || {
        let mut ok = 0usize;
        let mut failed = 0usize;
        let lib = st.db().library();
        for m in &lib {
            let (full, src) = {
                let db = st.db();
                let Some(full) = db.manga(m.id) else { continue };
                let Some(src) = st.source(&full.source) else { continue };
                (full, src)
            };
            match logic::refresh_meta_title(&*src, &full.key, &full.title, full.cover.clone()) {
                Ok((e, _)) => {
                    apply_details(&st, m.id, &e);
                    ok += 1;
                }
                Err(_) => failed += 1,
            }
        }
        Ok(if failed == 0 {
            format!("Refreshed {ok} titles")
        } else {
            format!("Refreshed {ok} of {} titles ({failed} failed — offline or source error)", ok + failed)
        })
    })
    .await
}

// ---- browse ----

fn entries_dto(state: &AppState, source_id: &str, items: Vec<MangaEntry>) -> Vec<EntryDto> {
    let db = state.db();
    let lib_keys = db.library_keys();
    let hidden = db.hidden_keys();
    items
        .into_iter()
        .filter(|e| !hidden.contains(&db::canonical_key(source_id, &e.title)))
        .map(|e| {
            let mut d = EntryDto::from(&e);
            d.in_library = lib_keys.contains(&db::canonical_key(source_id, &e.title));
            d
        })
        .collect()
}

#[tauri::command]
pub async fn list_sources(state: State<'_, Arc<S>>) -> CmdResult<Vec<SourceDto>> {
    let st = state.inner().clone();
    run_blocking(move || Ok(st.load_sources_blocking().iter().map(SourceDto::from).collect())).await
}

#[tauri::command]
pub async fn browse_listing(state: State<'_, Arc<S>>, source_id: String, mode: String, query: String, page: u32) -> CmdResult<ListingDto> {
    let st = state.inner().clone();
    run_blocking(move || {
        let src = st.source(&source_id).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let (items, has_next) = match mode.as_str() {
            "latest" => src.latest(page)?,
            "search" => src.search(&query, page)?,
            _ => src.popular(page)?,
        };
        Ok(ListingDto { entries: entries_dto(&st, &source_id, items), has_next })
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
pub async fn global_search(state: State<'_, Arc<S>>, query: String) -> CmdResult<Vec<GlobalHit>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let jobs: Vec<SourceInfo> = {
            let mut v: Vec<SourceInfo> = st.sources.lock().unwrap().iter().filter(|s| s.id != "mangadex").cloned().collect();
            v.push(SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false });
            v
        };
        let mut out = vec![];
        for s in &jobs {
            let Some(src) = st.source(&s.id) else { continue };
            let items = src.search(&query, 1).map(|(items, _)| items).unwrap_or_default();
            for e in entries_dto(&st, &s.id, items) {
                out.push(GlobalHit { source_name: s.name.clone(), source_id: s.id.clone(), entry: e });
            }
        }
        Ok(out)
    })
    .await
}


// ---- extensions / stores ----

#[tauri::command]
pub async fn list_extensions(state: State<'_, Arc<S>>) -> CmdResult<Vec<ExtDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        let mut e = suwayomi::list_extensions(&st.base())?;
        e.sort_by(|a, b| b.installed.cmp(&a.installed).then(a.lang.cmp(&b.lang)).then(a.name.cmp(&b.name)));
        Ok(e.iter().map(ExtDto::from).collect())
    })
    .await
}

#[tauri::command]
pub async fn extension_action(state: State<'_, Arc<S>>, pkg: String, action: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        if !st.server_ready() {
            anyhow::bail!("extension server not running");
        }
        suwayomi::extension_action(&st.base(), &pkg, &action)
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
    st.srv.install();
    Ok(())
}

#[tauri::command]
pub async fn server_start(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.srv.start();
    Ok(())
}

#[tauri::command]
pub async fn server_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.srv.stop();
    Ok(())
}

#[tauri::command]
pub async fn server_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.srv.stop();
    st.srv.start();
    Ok(())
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
    st.sync_m.stop();
    Ok(())
}

#[tauri::command]
pub async fn sync_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.sync_m.stop();
    st.sync_m.start();
    Ok(())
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
    Ok(reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(60)).user_agent("TachiPi/0.1").build()?)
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

fn ln_fetch_index(db: &Db, url: &str) -> Result<Vec<LnIndexItem>> {
    match ln_http()?.get(url).send().and_then(|r| r.error_for_status()).and_then(|r| r.json::<Vec<LnIndexItem>>()) {
        Ok(items) => {
            if let Ok(json) = serde_json::to_string(&items) {
                db.set_ln_repo_cache(url, &json);
            }
            Ok(items)
        }
        Err(e) => match db.ln_repo_cached(url) {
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

fn ln_ensure_default_repo(db: &Db) {
    if db.ln_repositories().is_empty() && db.setting("ln_default_repo_done").is_none() {
        db.add_ln_repository(DEFAULT_LN_REPO);
        db.set_setting("ln_default_repo_done", "1");
    }
}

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
    st.ln_srv.stop();
    Ok(())
}

#[tauri::command]
pub async fn ln_server_restart(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.ln_srv.stop();
    st.ln_srv.start();
    Ok(())
}

#[tauri::command]
pub async fn ln_list_repositories(state: State<'_, Arc<S>>) -> CmdResult<Vec<LnRepoDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        ln_ensure_default_repo(&db);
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
pub async fn ln_list_available_plugins(state: State<'_, Arc<S>>) -> CmdResult<Vec<LnPluginDto>> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        ln_ensure_default_repo(&db);
        let installed: HashMap<String, String> = db.ln_plugins().into_iter().map(|(id, _n, _s, _l, v, _u, _i, _r)| (id, v)).collect();
        let mut merged: Vec<LnPluginDto> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        let repos: Vec<String> = db.ln_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u).collect();
        for url in repos.iter().rev() {
            let Ok(items) = ln_fetch_index(&db, url) else { continue };
            for it in items {
                if it.id.trim().is_empty() || !seen.insert(it.id.clone()) {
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
                    installed: inst.is_some(),
                    has_update: inst.map(|v| ln_semver_newer(&it.version, v)).unwrap_or(false),
                });
            }
        }
        merged.sort_by(|a, b| a.lang.cmp(&b.lang).then(a.name.cmp(&b.name)));
        Ok(merged)
    })
    .await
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

fn ln_install_plugin_blocking(state: &AppState, plugin_id: &str) -> Result<()> {
    ln_validate_id(plugin_id)?;
    let db = state.db();
    let mut found: Option<LnIndexItem> = None;
    let mut repo_url = String::new();
    for url in db.ln_repositories().into_iter().filter(|(_, e)| *e).map(|(u, _)| u) {
        if let Ok(items) = ln_fetch_index(&db, &url) {
            if let Some(it) = items.into_iter().find(|i| i.id == plugin_id) {
                found = Some(it);
                repo_url = url;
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
    db.upsert_ln_plugin(&item.id, &item.name, &item.site, &item.lang, &item.version, &item.url, &item.icon_url, item.custom_js.as_deref().unwrap_or(""), item.custom_css.as_deref().unwrap_or(""), &repo_url);
    Ok(())
}

#[tauri::command]
pub async fn ln_install_plugin(state: State<'_, Arc<S>>, plugin_id: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || ln_install_plugin_blocking(&st, &plugin_id)).await
}

#[tauri::command]
pub async fn ln_update_plugin(state: State<'_, Arc<S>>, plugin_id: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || ln_install_plugin_blocking(&st, &plugin_id)).await
}

#[tauri::command]
pub async fn ln_uninstall_plugin(state: State<'_, Arc<S>>, plugin_id: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        ln_validate_id(&plugin_id)?;
        let dir = st.ln_srv.plugins_dir().join(&plugin_id);
        let _ = std::fs::remove_dir_all(&dir);
        st.db().delete_ln_plugin(&plugin_id);
        if st.ln_ready() {
            let _ = ln_sidecar_reload(&st);
        }
        Ok(())
    })
    .await
}

// ---- anime player ----

#[tauri::command]
pub async fn player_install(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.player.install();
    Ok(())
}

#[tauri::command]
pub async fn player_open(state: State<'_, Arc<S>>, manga_id: i64, chapter_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    let app = st.app.clone();
    run_blocking(move || {
        let (m, ch) = {
            let db = st.db();
            let m = db.manga(manga_id).ok_or_else(|| anyhow::anyhow!("series not found"))?;
            let ch = db.chapters(manga_id).into_iter().find(|c| c.id == chapter_id).ok_or_else(|| anyhow::anyhow!("chapter not found"))?;
            (m, ch)
        };
        let (url, headers) = if let Some(p) = st.chapter_path(&m, &ch) {
            if let Some(v) = downloads::local_video(&p) {
                (v.to_string_lossy().to_string(), vec![])
            } else {
                let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
                let v = src.episode_stream(&m.key, &ch.key)?;
                (v.url, v.headers)
            }
        } else {
            let src = st.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
            let v = src.episode_stream(&m.key, &ch.key)?;
            (v.url, v.headers)
        };
        let hwnd = main_window_hwnd(&app);
        let bounds = player_bounds(&app);
        st.player.open(&url, &headers, ch.progress_secs as f64, hwnd, bounds)?;
        let mgr = st.player.clone();
        let app2 = st.app.clone();
        let dbtx = st.dbtx.clone();
        let cid = chapter_id;
        crate::player::spawn_observer(std::sync::Arc::downgrade(&mgr), move |ev| {
            use tauri::Emitter;
            let _ = app2.emit("player-progress", ev.clone());
            let name = ev["name"].as_str().unwrap_or("");
            if name == "time-pos" || name == "eof-reached" {
                let secs = ev["data"].as_f64().unwrap_or(0.0) as i64;
                let ended = name == "eof-reached" || ev["data"].as_bool().unwrap_or(false);
                if let Ok(db) = dbtx.lock() {
                    db.set_episode_progress(cid, secs, 0, ended);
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
pub async fn player_set_track(state: State<'_, Arc<S>>, kind: String, track_id: i64) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        st.player.set_track(&kind, track_id)?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn player_stop(state: State<'_, Arc<S>>) -> CmdResult<()> {
    let st = state.inner().clone();
    st.player.stop_process();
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
#[cfg(not(windows))]
fn main_window_hwnd(_app: &tauri::AppHandle) -> Option<isize> {
    None
}

fn player_bounds(app: &tauri::AppHandle) -> Option<(i32, i32, i32, i32)> {
    use tauri::Manager;
    let win = app.get_webview_window("main")?;
    let pos = win.outer_position().ok()?;
    let size = win.inner_size().ok()?;
    Some((pos.x, pos.y, size.width as i32, size.height as i32))
}

// ---- settings ----

#[tauri::command]
pub async fn get_settings(state: State<'_, Arc<S>>) -> CmdResult<serde_json::Value> {
    let st = state.inner().clone();
    run_blocking(move || {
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
            "mode": get("mode", "paged"),
            "rtl": get("rtl", "0") == "1",
            "dual": get("dual", "1") == "1",
            "scheduleHours": get("schedule_hours", "0").parse::<i64>().unwrap_or(0),
            "checkUpdatesOnStart": get("check_updates_on_start", "0") == "1",
            "trackers": trackers,
            "hasHiddenPin": db.has_hidden_pin(),
            "coversSize": covers::size(),
            "coversDir": covers::dir().to_string_lossy(),
            "defaultStoreDone": get("default_store_done", "0") == "1",
            "keybinds": get("keybinds", ""),
            "customColors": get("custom_colors", ""),
            "defaultThemeMode": get("default_theme_mode", "dark"),
            "customSchemePresets": get("custom_scheme_presets", ""),
            "jellyfinUrl": get("jellyfin_url", ""),
            "jellyfinApiKey": get("jellyfin_api_key", ""),
            "jellyfinUserId": get("jellyfin_user_id", ""),
            "novelFontSize": get("novel_font_size", "0"),
            "novelLineHeight": get("novel_line_height", "0"),
            "novelWidth": get("novel_width", "0"),
        }))
    })
    .await
}

#[tauri::command]
pub async fn set_setting(state: State<'_, Arc<S>>, key: String, value: String) -> CmdResult<()> {
    let st = state.inner().clone();
    run_blocking(move || {
        let db = st.db();
        match key.as_str() {
            "manage_server" => {
                let on = value == "1" || value == "true";
                st.manage_server.store(on, AO::SeqCst);
                db.set_setting("manage_server", if on { "1" } else { "0" });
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
                db.set_setting("server", &v);
            }
            "dl_dir" => {
                *st.dl_dir.lock().unwrap() = value.clone();
                db.set_setting("dl_dir", &value);
                // Repoint the managed sync folder at the new downloads folder.
                let _ = st.sync_m.set_folder(&PathBuf::from(&value));
            }
            "sync_enabled" => {
                let on = value == "1" || value == "true";
                st.sync_enabled.store(on, AO::SeqCst);
                db.set_setting("sync_enabled", if on { "1" } else { "0" });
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
                db.set_setting("sync_device_name", value.trim());
                let folder = st.sync_m.folder_path();
                let remotes = st.sync_m.remotes();
                st.sync_m.configure(folder, remotes, value.trim().to_string());
            }
            "sync_remotes" => {
                db.set_setting("sync_remotes", value.trim());
            }
            "schedule_hours" => {
                db.set_setting("schedule_hours", &value);
                if value != "0" && db.setting("last_auto_update").is_none() {
                    db.set_setting("last_auto_update", &db::now().to_string());
                }
            }
            _ => {
                if let Some(svc) = key.strip_prefix("tracker_token_") {
                    db.set_tracker_token(svc, &value);
                } else {
                    db.set_setting(&key, &value);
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
        let src = st.source(&source_id).ok_or_else(|| anyhow::anyhow!("source not available"))?;
        let default_q = st.db().manga(manga_id).map(|m| m.title).unwrap_or_default();
        let q = if query.trim().is_empty() { default_q } else { query };
        let (items, _) = src.search(&q, 1)?;
        Ok(entries_dto(&st, &source_id, items))
    })
    .await
}

#[tauri::command]
pub async fn migrate_series(state: State<'_, Arc<S>>, manga_id: i64, source_id: String, entry_key: String) -> CmdResult<i64> {
    let st = state.inner().clone();
    run_blocking(move || {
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


#[tauri::command]
pub async fn pick_folder(start: String) -> CmdResult<Option<String>> {
    run_blocking(move || {
        let mut d = rfd::FileDialog::new();
        if !start.is_empty() {
            d = d.set_directory(&start);
        }
        Ok(d.pick_folder().map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

#[tauri::command]
pub async fn pick_file(filters: Vec<(String, Vec<String>)>) -> CmdResult<Option<String>> {
    run_blocking(move || {
        let mut d = rfd::FileDialog::new();
        for (name, exts) in &filters {
            d = d.add_filter(name, exts);
        }
        Ok(d.pick_file().map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

#[tauri::command]
pub async fn save_file(default_name: String, filters: Vec<(String, Vec<String>)>) -> CmdResult<Option<String>> {
    run_blocking(move || {
        let mut d = rfd::FileDialog::new().set_file_name(&default_name);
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
                "tag": rel.tag,
                "url": rel.url,
                "body": rel.body,
                "assetUrl": rel.asset_url,
                "publishedAt": rel.published_at,
            })))
        } else {
            Ok(None)
        }
    })
    .await
}

#[tauri::command]
pub async fn open_external(url: String) -> CmdResult<()> {
    open_url(&url).map_err(|e| e.to_string())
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
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

// ---- image serving (loopback HTTP + custom protocol fallback) ----

/// Extracts the encoded target URL from a full request URI
/// (`tachipi://img/<enc>`, `http://tachipi.localhost/img/<enc>`, ...).
pub fn serve_image(uri: String) -> Result<(Vec<u8>, &'static str), String> {
    let raw = uri
        .split_once("/img/")
        .map(|(_, rest)| rest)
        .or_else(|| uri.strip_prefix("tachipi://img/"))
        .ok_or("bad image uri")?;
    serve_image_path(raw)
}

/// Serves cover/page bytes for the percent-encoded target URL taken from the
/// `/img/<encoded>` path segment: local `file:`/`cbz:` pages via the downloads
/// helpers, remote covers through the on-disk cover cache (same as egui).
pub fn serve_image_path(encoded: &str) -> Result<(Vec<u8>, &'static str), String> {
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
        let b = crate::source::client()
            .get(&url)
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .bytes()
            .map_err(|e| e.to_string())?
            .to_vec();
        if !b.is_empty() {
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
}


