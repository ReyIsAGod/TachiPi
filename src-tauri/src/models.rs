//! DTOs exchanged with the web frontend. Plain camelCase JSON; the frontend
//! never touches the database or the network directly except via the image
//! protocol (covered covers/pages) and these commands.

use crate::db::{Category, Chapter, HistoryRow, LibManga, LibStats, Manga, RecentRow};
use crate::source::{MangaEntry, SourceInfo};
use crate::source::suwayomi::{ExtInfo, StoreInfo};
use crate::server::Status as SrvStatus;
use crate::sync::Status as SyncStatus;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibMangaDto {
    pub id: i64,
    pub title: String,
    pub cover: String,
    pub author: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub unread: i64,
    pub total: i64,
    pub last_read: i64,
    pub added: i64,
    pub latest_chapter: i64,
    pub date_fetched: i64,
    pub lib_order: i64,
    pub category_id: i64,
    /// Series kind: manga | novel | anime (drives the Library kind pills).
    pub kind: String,
}

impl From<&LibManga> for LibMangaDto {
    fn from(m: &LibManga) -> Self {
        Self {
            id: m.id,
            title: m.title.clone(),
            cover: m.cover.clone().unwrap_or_default(),
            author: m.author.clone(),
            artist: m.artist.clone(),
            genres: crate::logic::genre_tags(&m.genres),
            unread: m.unread,
            total: m.total,
            last_read: m.last_read,
            added: m.added,
            latest_chapter: m.latest_chapter,
            date_fetched: m.date_fetched,
            lib_order: m.lib_order,
            category_id: 0, // filled by the caller (needs the db)
            kind: m.kind.clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MangaDto {
    pub id: i64,
    pub source: String,
    pub source_name: String,
    pub key: String,
    pub title: String,
    pub cover: String,
    pub description: String,
    pub author: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub status: String,
    pub related: Vec<String>,
    pub favorite: bool,
    pub hidden: bool,
    pub category_id: i64,
    pub auto_download: bool,
    pub reader: Option<ReaderDto>,
    /// Series kind: manga | novel | anime.
    pub kind: String,
    /// Novel text-reader settings for this series (novels only).
    pub novel_reader: Option<NovelReaderDto>,
    /// Per-series anime Sub/Dub override ("sub"|"dub"|"auto"); None = follow
    /// the global default (Settings → Reader/Player). Anime series only.
    pub audio_pref: Option<String>,
    /// Per-series anime quality override ("2160"|"1080"|"720"|"480"|"360"|
    /// "auto"); None = follow the global default. Anime series only.
    pub quality_pref: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NovelReaderDto {
    pub font_size: i64,
    pub line_height: f64,
    pub width: i64,
}

impl From<&Manga> for MangaDto {
    fn from(m: &Manga) -> Self {
        Self {
            id: m.id,
            source: m.source.clone(),
            source_name: String::new(), // filled by the caller
            key: m.key.clone(),
            title: m.title.clone(),
            cover: m.cover.clone().unwrap_or_default(),
            // The series page renders related titles as clickable links, so
            // drop the raw "Related Series:" text section from the displayed
            // description (the stored copy is untouched) to avoid showing it twice.
            description: if m.related.trim().is_empty() {
                m.description.clone()
            } else {
                crate::logic::description_without_related(&m.description)
            },
            author: m.author.clone(),
            artist: m.artist.clone(),
            genres: crate::logic::genre_tags(&m.genres),
            status: m.status.clone(),
            related: crate::logic::genre_tags(&m.related),
            favorite: m.favorite,
            hidden: m.hidden,
            category_id: 0,
            auto_download: false,
            reader: None,
            kind: crate::source::kind_of(&m.source).to_string(),
            novel_reader: None,
            audio_pref: None,
            quality_pref: None,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ReaderDto {
    pub mode: String,
    pub rtl: bool,
    pub dual: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterDto {
    pub id: i64,
    pub name: String,
    pub number: f64,
    pub scanlator: String,
    pub date: i64,
    pub read: bool,
    pub last_page: i64,
    pub bookmark: bool,
    pub downloaded: bool,
    pub queued: Option<String>, // "queued" | "failed" | "paused"
    /// Download job id for this chapter, when one is queued/running/
    /// paused (lets the series page offer a working Resume button).
    pub dl_job_id: Option<u64>,
    pub progress: Option<String>, // "done/total" while running
    /// Anime watched position (seconds) / runtime; 0 = unknown.
    pub progress_secs: i64,
    pub duration_secs: i64,
    /// Downloaded manga chapter page count (images on disk / in the
    /// .cbz); 0 = unknown (not downloaded, or text/video chapter).
    pub page_count: i64,
    /// Aniyomi filler-episode mark.
    pub filler: bool,
    /// Aniyomi episode preview thumbnail URL; "" = none.
    pub preview_url: String,
}

impl From<&Chapter> for ChapterDto {
    fn from(c: &Chapter) -> Self {
        Self {
            id: c.id,
            name: c.name.clone(),
            // Chapter rows don't store the parsed number; recover it from the
            // name (same logic as migration matching) so the series page can
            // search by number ("12", "12.5", "ch 12") as well as by name.
            number: crate::db::chapter_number_from_name(&c.name),
            scanlator: c.scanlator.clone(),
            date: c.date,
            read: c.read,
            last_page: c.last_page,
            bookmark: c.bookmark,
            downloaded: false,
            queued: None,
            dl_job_id: None,
            progress: None,
            progress_secs: c.progress_secs,
            duration_secs: c.duration_secs,
            page_count: 0,
            filler: c.filler,
            preview_url: c.preview_url.clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryDto {
    pub id: i64,
    pub name: String,
    pub count: i64,
    /// Partition: false = main app shelf, true = Hidden-section shelf.
    pub hidden: bool,
}

impl From<&Category> for CategoryDto {
    fn from(c: &Category) -> Self {
        Self { id: c.id, name: c.name.clone(), count: 0, hidden: c.hidden }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryDto {
    pub key: String,
    pub title: String,
    pub cover: String,
    pub description: String,
    pub author: String,
    pub artist: String,
    pub genres: Vec<String>,
    pub status: String,
    pub related: Vec<String>,
    pub in_library: bool,
}

impl From<&MangaEntry> for EntryDto {
    fn from(e: &MangaEntry) -> Self {
        Self {
            key: e.key.clone(),
            title: e.title.clone(),
            cover: e.cover.clone().unwrap_or_default(),
            description: e.description.clone(),
            author: e.author.clone(),
            artist: e.artist.clone(),
            genres: e.genres.clone(),
            status: e.status.clone(),
            related: e.related.clone(),
            in_library: false,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDto {
    pub id: String,
    pub name: String,
    pub lang: String,
    pub latest: bool,
    pub nsfw: bool,
    /// Owning extension package ("" for built-ins): per-source uninstall.
    pub ext_pkg: String,
    /// Anime only: installed, but the server has no anime host yet.
    pub needs_server: bool,
    /// Source site base URL when known (drives the WebView button's
    /// no-prompt path); "" = unknown, the UI asks once.
    pub site_url: String,
    /// Partition: true when this source belongs to the Hidden section
    /// (filled by list_sources; false everywhere else).
    pub hidden: bool,
}

impl From<&SourceInfo> for SourceDto {
    fn from(s: &SourceInfo) -> Self {
        Self { id: s.id.clone(), name: s.name.clone(), lang: s.lang.clone(), latest: s.latest, nsfw: s.nsfw, ext_pkg: s.ext_pkg.clone(), needs_server: s.needs_server, site_url: s.site_url.clone(), hidden: false }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListingDto {
    pub entries: Vec<EntryDto>,
    pub has_next: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtDto {
    pub name: String,
    pub pkg: String,
    pub lang: String,
    pub version: String,
    pub installed: bool,
    pub has_update: bool,
    pub obsolete: bool,
    pub nsfw: bool,
    /// Repository this extension came from (Todo.md). "" = server build
    /// without store fields.
    pub repo_url: String,
    pub repo_name: String,
    /// Publisher APK URL for this exact store entry — sent back on
    /// install/update so duplicate packages resolve to the clicked row.
    pub apk_url: String,
}

impl From<&ExtInfo> for ExtDto {
    fn from(e: &ExtInfo) -> Self {
        Self {
            name: e.name.clone(), pkg: e.pkg.clone(), lang: e.lang.clone(), version: e.version.clone(),
            installed: e.installed, has_update: e.has_update, obsolete: e.obsolete, nsfw: e.nsfw,
            repo_url: e.repo_url.clone(), repo_name: e.repo_name.clone(),
            apk_url: e.apk_url.clone(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreDto {
    pub name: String,
    pub url: String,
}

impl From<&StoreInfo> for StoreDto {
    fn from(s: &StoreInfo) -> Self {
        Self { name: s.name.clone(), url: s.url.clone() }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentDto {
    pub manga_id: i64,
    pub title: String,
    pub cover: String,
    pub kind: String,
    pub label: String,
    pub when: i64,
}

impl From<&RecentRow> for RecentDto {
    fn from(r: &RecentRow) -> Self {
        Self { manga_id: r.manga_id, title: r.title.clone(), cover: r.cover.clone().unwrap_or_default(), kind: r.kind.clone(), label: r.label.clone(), when: r.when }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryDto {
    pub manga_id: i64,
    pub title: String,
    pub cover: String,
    pub chapter: String,
    pub read_at: i64,
}

impl From<&HistoryRow> for HistoryDto {
    fn from(r: &HistoryRow) -> Self {
        Self { manga_id: r.manga_id, title: r.title.clone(), cover: r.cover.clone().unwrap_or_default(), chapter: r.chapter.clone(), read_at: r.read_at }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsDto {
    pub series: i64,
    pub chapters_read: i64,
    pub chapters_total: i64,
    pub unread: i64,
    pub bookmarks: i64,
    pub downloaded_chapters: i64,
    pub categories: i64,
    pub trackers_linked: i64,
}

impl From<&LibStats> for StatsDto {
    fn from(s: &LibStats) -> Self {
        Self {
            series: s.series, chapters_read: s.chapters_read, chapters_total: s.chapters_total,
            unread: s.unread, bookmarks: s.bookmarks, downloaded_chapters: s.downloaded_chapters,
            categories: s.categories, trackers_linked: s.trackers_linked,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDto {
    pub state: String, // notInstalled | installing | stopped | starting | running | failed
    pub message: String,
    pub frac: f32,
    pub installed: bool,
    pub installed_version: String,
    pub pinned_version: String,
    pub update_available: bool,
    pub manage_server: bool,
    pub base_url: String,
    pub data_dir: String,
    pub log_path: String,
}

impl ServerDto {
    pub fn from_manager(mgr: &crate::server::ServerManager, manage: bool) -> Self {
        // Reconcile with reality for DISPLAY: if the cached status says
        // Starting but the port already answers GraphQL, the server is up
        // (installs/browse/playback work) — report Running. (The underlying
        // Starting state is also healed in ServerManager::start's thread.)
        if mgr.status() == SrvStatus::Starting && crate::server::is_up(&mgr.base_url()) {
            let log_path = mgr.log_path().to_string_lossy().to_string();
            return Self {
                state: "running".to_string(),
                message: String::new(),
                frac: 0.0,
                installed: mgr.installed(),
                installed_version: mgr.installed_version().unwrap_or_default(),
                pinned_version: crate::server::VERSION.to_string(),
                update_available: mgr.update_available(),
                manage_server: manage,
                base_url: mgr.base_url(),
                data_dir: mgr.data_dir().to_string_lossy().to_string(),
                log_path,
            };
        }
        let (state, message, frac) = match mgr.status() {
            SrvStatus::NotInstalled => ("notInstalled".to_string(), String::new(), 0.0),
            SrvStatus::Installing { msg, frac } => ("installing".to_string(), msg, frac),
            SrvStatus::Stopped => ("stopped".to_string(), String::new(), 0.0),
            SrvStatus::Starting => ("starting".to_string(), "Starting…".to_string(), 0.0),
            SrvStatus::Running => ("running".to_string(), String::new(), 0.0),
            SrvStatus::Failed(e) => ("failed".to_string(), e, 0.0),
        };
        Self {
            state,
            message,
            frac,
            installed: mgr.installed(),
            installed_version: mgr.installed_version().unwrap_or_default(),
            pinned_version: crate::server::VERSION.to_string(),
            update_available: mgr.update_available(),
            manage_server: manage,
            base_url: mgr.base_url(),
            data_dir: mgr.data_dir().to_string_lossy().to_string(),
            log_path: mgr.log_path().to_string_lossy().to_string(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncDeviceDto {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub on_folder: bool,
    pub on_files: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncDto {
    pub state: String, // notInstalled | installing | stopped | starting | running | failed
    pub message: String,
    pub frac: f32,
    pub installed: bool,
    pub enabled: bool,
    pub base_url: String,
    pub log_path: String,
    pub device_id: String,
    pub folder_path: String,
    pub folder_state: String,
    pub devices: Vec<SyncDeviceDto>,
    pub qr_svg: String,
    pub sources_in_library: Vec<(String, String)>,
    pub selected_names: Vec<(String, String)>,
}

impl SyncDto {
    pub fn from_manager(mgr: &crate::sync::SyncManager, enabled: bool, scope: &SyncScopeView) -> Self {
        let (state, message, frac) = match mgr.status() {
            SyncStatus::NotInstalled => ("notInstalled".to_string(), String::new(), 0.0),
            SyncStatus::Installing { msg, frac } => ("installing".to_string(), msg, frac),
            SyncStatus::Stopped => ("stopped".to_string(), String::new(), 0.0),
            SyncStatus::Starting => ("starting".to_string(), "Starting…".to_string(), 0.0),
            SyncStatus::Running => ("running".to_string(), String::new(), 0.0),
            SyncStatus::Failed(e) => ("failed".to_string(), e, 0.0),
        };
        let info = mgr.info();
        Self {
            state,
            message,
            frac,
            installed: mgr.installed(),
            enabled,
            base_url: mgr.base_url(),
            log_path: mgr.log_path().to_string_lossy().to_string(),
            device_id: if info.device_id.is_empty() { mgr.device_id() } else { info.device_id },
            folder_path: mgr.folder_path().to_string_lossy().to_string(),
            folder_state: info.folder_state,
            devices: info
                .devices
                .into_iter()
                .map(|d| SyncDeviceDto { id: d.id, name: d.name, connected: d.connected, on_folder: d.on_folder, on_files: d.on_files })
                .collect(),
            qr_svg: mgr.device_qr_svg(),
            sources_in_library: scope.sources.clone(),
            selected_names: scope.selected_names.clone(),
        }
    }
}

use crate::lnserver::Status as LnStatus;
use crate::player::Status as PlayerStatus;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnServerDto {
    pub state: String,
    pub message: String,
    pub frac: f32,
    pub installed: bool,
    pub base_url: String,
    pub log_path: String,
    pub plugins_dir: String,
}

impl LnServerDto {
    pub fn from_manager(mgr: &crate::lnserver::LnServerManager) -> Self {
        let (state, message, frac) = match mgr.status() {
            LnStatus::NotInstalled => ("notInstalled".to_string(), String::new(), 0.0),
            LnStatus::Installing { msg, frac } => ("installing".to_string(), msg, frac),
            LnStatus::Stopped => ("stopped".to_string(), String::new(), 0.0),
            LnStatus::Starting => ("starting".to_string(), "Starting…".to_string(), 0.0),
            LnStatus::Running => ("running".to_string(), String::new(), 0.0),
            LnStatus::Failed(e) => ("failed".to_string(), e, 0.0),
        };
        Self {
            state,
            message,
            frac,
            installed: mgr.installed(),
            base_url: mgr.base_url(),
            log_path: mgr.log_path().to_string_lossy().to_string(),
            plugins_dir: mgr.plugins_dir().to_string_lossy().to_string(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDto {
    pub state: String,
    pub message: String,
    pub frac: f32,
    pub installed: bool,
    pub log_path: String,
    /// Human-readable source of the player binaries for this platform.
    pub source: String,
    /// Platform-specific install hint when not installed.
    pub install_hint: String,
    /// Whether this OS/arch has a pinned download the in-app Install
    /// button can fetch (mpv+ffmpeg on Windows, ffmpeg only on
    /// macOS/Linux whose players are built into the OS/webview).
    pub can_install: bool,
    /// Player backend for this OS: "mpv" (Windows), "avplayer" (macOS),
    /// "gstreamer" (Linux).
    pub backend: String,
    /// Whether ffmpeg is available. On macOS/Linux this (not `installed`)
    /// gates the Install button, which fetches ffmpeg only.
    pub ffmpeg_installed: bool,
}

impl PlayerDto {
    pub fn from_manager(mgr: &crate::player::PlayerManager) -> Self {
        let (state, message, frac) = match mgr.status() {
            PlayerStatus::NotInstalled => ("notInstalled".to_string(), String::new(), 0.0),
            PlayerStatus::Installing { msg, frac } => ("installing".to_string(), msg, frac),
            PlayerStatus::Ready => ("ready".to_string(), String::new(), 0.0),
            PlayerStatus::Failed(e) => ("failed".to_string(), e, 0.0),
        };
        let os = std::env::consts::OS;
        let backend = crate::player::backend_for_os(os).to_string();
        let installed = mgr.installed();
        let ffmpeg_installed = mgr.ffmpeg_installed();
        let can_install = crate::player::has_pinned_player(os, std::env::consts::ARCH);
        let source = crate::player::player_source_hint().to_string();
        // The Install button downloads the pinned bundle on every
        // supported platform (mpv+ffmpeg on Windows, ffmpeg only on
        // macOS/Linux), so no system-binary hint is needed when it can
        // install. Only platforms without a pinned build point at the
        // package manager.
        let install_hint = if backend == "mpv" {
            if installed || can_install { String::new() } else { crate::player::system_binary_hint(os, "mpv") }
        } else if ffmpeg_installed || can_install {
            String::new()
        } else {
            crate::player::system_binary_hint(os, "ffmpeg")
        };
        Self { state, message, frac, installed, log_path: mgr.log_path().to_string_lossy().to_string(), source, install_hint, can_install, backend, ffmpeg_installed }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnPluginDto {
    pub id: String,
    pub name: String,
    pub site: String,
    pub lang: String,
    pub version: String,
    pub url: String,
    pub icon_url: String,
    pub repo_url: String,
    pub repo_name: String,
    pub installed: bool,
    pub has_update: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnRepoDto {
    pub url: String,
    pub enabled: bool,
}

/// One Aniyomi `index.min.json` entry merged across repositories, with the
/// installed state folded in (mirrors `LnPluginDto`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimeExtDto {
    pub pkg: String,
    pub name: String,
    pub lang: String,
    pub version: String,
    pub code: i64,
    pub apk: String,
    pub nsfw: bool,
    pub repo_url: String,
    pub repo_name: String,
    /// Source names this APK provides (from the index `sources[]`).
    pub sources: Vec<String>,
    pub installed: bool,
    pub has_update: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnimeRepoDto {
    pub url: String,
    pub enabled: bool,
    /// Built-in catalog display name, or "Custom repository" for user-added URLs.
    pub name: String,
    /// One-line catalog note (empty for custom repositories).
    pub note: String,
    /// True when this URL is part of the built-in catalog (`ANIME_REPO_CATALOG`).
    pub builtin: bool,
}

/// Anime-host ("engine") status for Settings → Anime: whether the extension
/// server can host Aniyomi APKs. Upstream Suwayomi is manga-only, so this is
/// `notInstalled`/`stopped`/`running` for the server plus an `animeHost`
/// probe (true only when the server answers the anime GraphQL).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineDto {
    pub state: String,
    pub message: String,
    pub frac: f32,
    pub installed: bool,
    pub anime_host: bool,
    pub webview_on: bool,
    pub audio_pref: String,
    /// Global default video quality ("1080" by default; "auto" = source default).
    pub quality_pref: String,
    pub apks_dir: String,
    pub log_path: String,
}

/// Scope as the Settings page needs it (filled from the settings store).
pub struct SyncScopeView {
    pub sources: Vec<(String, String)>,
    pub selected_names: Vec<(String, String)>,
}

