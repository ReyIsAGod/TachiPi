//! App state + the chapter-download engine. Long-running work runs on
//! blocking threads; progress reaches the frontend as Tauri events
//! (`downloads-changed`, `import-progress`, `server-changed`).

use crate::db::{self, Db};
use crate::downloads::{self, Progress};
use crate::lnserver::{LnServerManager, Status as LnStatus};
use crate::player::{PlayerManager, Status as PlayerStatus};
use crate::server::{ServerManager, Status as SrvStatus};
use crate::sync::{Status as SyncStatus, SyncManager};
use crate::source::{aniyomi::Aniyomi, lnreader::LnReader, mangadex::MangaDex, suwayomi::{self, Suwayomi}, Source, SourceInfo};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AO};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

pub struct DlJob {
    pub id: u64,
    pub chapter_id: i64,
    pub manga_id: i64,
    pub manga_title: String,
    pub chapter_name: String,
    pub src: Arc<dyn Source>,
    pub mkey: String,
    pub ckey: String,
    pub mdir: PathBuf,
    pub dirname: String,
    pub cbz: bool,
    pub prog: Arc<Progress>,
    pub state: String, // queued | running | paused | failed
    pub error: String,
    /// Per-job pause (Todo.md: each download its own pause button) —
    /// independent of the global `dl_paused` queue pause.
    pub user_paused: bool,
    /// This job was explicitly resumed while the GLOBAL pause is on: the
    /// pump may run it despite `dl_paused`. Cleared when a global pause
    /// cancels it back to queued, and on global unpause/retry.
    pub override_pause: bool,
    /// Worker generation: bumped whenever a job is (re)started outside
    /// the pump (resume/retry/unpause-restart). A worker captures the
    /// gen at spawn; finish_download ignores completions whose gen no
    /// longer matches — otherwise pausing then quickly resuming (while
    /// the cancelled worker is still dying) let the stale worker's
    /// finish remove/transition the freshly resumed job.
    pub gen: u64,
    /// Partition the job belongs to (series was Hidden when queued):
    /// downloads tabs/events filter on it so Hidden jobs never surface in
    /// the main app's Downloads tab (and vice versa).
    pub hidden: bool,
}

pub struct AppState {
    pub dbtx: Arc<Mutex<Db>>,
    pub srv: ServerManager,
    pub ln_srv: Arc<LnServerManager>,
    pub player: Arc<PlayerManager>,
    pub sources: Mutex<Vec<SourceInfo>>,
    pub dl_dir: Mutex<String>,
    /// Hidden section's downloads root (sibling of `dl_dir`, e.g.
    /// `...\TachiPi\hidden` next to `...\TachiPi\downloads`), unless the
    /// user picked a custom one (setting `hidden_dl_dir`).
    pub hidden_dl_dir: Mutex<String>,
    pub server_url: Mutex<String>,
    pub manage_server: AtomicBool,
    pub sync_m: SyncManager,
    pub sync_enabled: AtomicBool,
    pub dl_queue: Mutex<Vec<DlJob>>,
    pub dl_paused: AtomicBool,
    pub dl_next_id: AtomicU64,
    /// A single progress-ticker thread serves the whole queue while any
    /// job runs (claimed via CAS by pump_downloads; see ensure_dl_ticker).
    pub dl_ticker_active: AtomicBool,
    pub hidden_unlocked: AtomicBool,
    pub app: AppHandle,
    /// Base URL (`http://127.0.0.1:<port>`) of the app's own loopback image
    /// server. Empty until it starts. WebView2 doesn't reliably deliver
    /// custom-scheme (`tachipi://`) <img> requests to the Rust handler, so
    /// covers/pages are served over plain loopback HTTP instead.
    pub image_base: Mutex<String>,
    /// Downloaded-chapter page counts by path -> ((len, mtime), count).
    /// Series-page DTOs ask for every downloaded chapter's count on every
    /// `get_manga`/`get_chapters` call (several per open, plus one per
    /// finished download); re-listing every chapter folder (or re-opening
    /// every .cbz) each time is what made those calls take seconds on a
    /// heavily-downloaded series. A stat validates the entry: a folder's
    /// mtime changes when entries are added/removed/renamed (the only
    /// events that change its image count), a .cbz's len+mtime change on
    /// any rewrite. In-memory only, so a stale count never outlives a run.
    pub page_count_cache: Mutex<std::collections::HashMap<PathBuf, ((u64, Option<std::time::SystemTime>), usize)>>,
    /// Manga ids with a downloaded-episode duration backfill currently
    /// running (see spawn_duration_backfill).
    pub duration_backfill_inflight: Mutex<HashSet<i64>>,
    /// anime sid -> owning APK pkg (+ the lone installed pkg), TTL-cached:
    /// resolution used to open a fresh DB connection and parse every
    /// extension's sources JSON on every call.
    pub ext_pkg_cache: Mutex<Option<(std::time::Instant, std::collections::HashMap<String, String>, Option<String>)>>,
    /// LAN screencast session state (see cast.rs).
    pub cast: crate::cast::CastManager,
}

pub fn default_downloads_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Some(d) = dirs::document_dir() {
        candidates.push(d.join("TachiPi").join("downloads"));
    }
    if let Ok(od) = std::env::var("OneDrive") {
        candidates.push(PathBuf::from(od).join("Documents").join("TachiPi").join("downloads"));
    }
    if let Some(h) = dirs::home_dir() {
        candidates.push(h.join("OneDrive").join("Documents").join("TachiPi").join("downloads"));
    }
    for c in &candidates {
        if downloads::scan_downloaded_series(c).iter().any(|s| s.chapters > 0) {
            return c.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_else(|| {
        // Last resort: under the home dir, NOT the process CWD — "." here
        // landed in different places per OS/launch method (shortcut
        // Start-in on Windows, "/" from LaunchServices on macOS, session
        // cwd on Linux) when neither Documents nor HOME resolved.
        dirs::home_dir()
            .map(|h| h.join("TachiPi").join("downloads"))
            .unwrap_or_else(|| PathBuf::from(".").join("TachiPi").join("downloads"))
    })
}

impl AppState {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let db = Db::open().expect("open database");
        // WebView-captured per-host cookies (shared with image/LN fetches).
        crate::webview::init_from_db(&db);
        let server_url = db.setting("server").unwrap_or_else(|| "http://127.0.0.1:4567".into());
        let dl_dir = db.setting("dl_dir").unwrap_or_else(|| default_downloads_dir().to_string_lossy().to_string());
        let hidden_dl_dir = db
            .setting("hidden_dl_dir")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| downloads::hidden_root_for(std::path::Path::new(&dl_dir)).to_string_lossy().to_string());
        let manage = db.setting("manage_server").as_deref() != Some("0");
        let srv = ServerManager::new();
        srv.set_webview_enabled(db.setting("anime_webview").as_deref() != Some("0"));
        let sync_on = db.setting("sync_enabled").as_deref() == Some("1");
        let sync_m = SyncManager::new();
        sync_m.configure(
            PathBuf::from(&dl_dir),
            db.setting("sync_remotes").as_deref().unwrap_or("").split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
            db.setting("sync_device_name").unwrap_or_default(),
        );
        sync_m.set_share_files(db.setting("sync_share_files").as_deref() == Some("1"));
        let state = Arc::new(Self {
            dbtx: Arc::new(Mutex::new(db)),
            srv,
            ln_srv: Arc::new(LnServerManager::new()),
            player: Arc::new(PlayerManager::new()),
            sources: Mutex::new(Vec::new()),
            dl_dir: Mutex::new(dl_dir),
            hidden_dl_dir: Mutex::new(hidden_dl_dir),
            server_url: Mutex::new(server_url),
            manage_server: AtomicBool::new(manage),
            sync_m,
            sync_enabled: AtomicBool::new(sync_on),
            dl_queue: Mutex::new(Vec::new()),
            dl_paused: AtomicBool::new(false),
            dl_next_id: AtomicU64::new(0),
            dl_ticker_active: AtomicBool::new(false),
            hidden_unlocked: AtomicBool::new(false),
            app,
            image_base: Mutex::new(String::new()),
            page_count_cache: Mutex::new(std::collections::HashMap::new()),
            duration_backfill_inflight: Mutex::new(HashSet::new()),
            ext_pkg_cache: Mutex::new(None),
            cast: crate::cast::CastManager::new(),
        });
        // Unix: the Hidden root became a dot-folder (`.hidden`) so it stays
        // out of plain `ls`/Finder. Rename a pre-existing plain `hidden`
        // sibling once (derived roots only — a custom Hidden folder the
        // user picked is never touched).
        #[cfg(unix)]
        {
            let derived = state.db().setting("hidden_dl_dir").map(|s| s.trim().is_empty()).unwrap_or(true);
            if derived {
                let legacy = downloads::legacy_hidden_root_for(&PathBuf::from(state.dl_dir()));
                let current = state.dl_root_for(true);
                if legacy != current && legacy.exists() && !current.exists() {
                    let _ = downloads::move_dir_merge(&legacy, &current);
                }
            }
        }
        // Legacy Hidden series (flagged before partitions existed) still
        // have their downloads under the MAIN downloads root: move each
        // folder into the Hidden root once, so reads/writes all land in
        // the right partition from now on. Best effort — a folder that
        // can't move stays readable via the cross-partition read fallback.
        {
            let hidden_rows: Vec<db::Manga> = state.db().all_manga().into_iter().filter(|m| m.hidden).collect();
            for m in &hidden_rows {
                let from = state.manga_dir_for(&m.source, &m.title, false);
                let to = state.manga_dir_for(&m.source, &m.title, true);
                if let (Some(from), Some(to)) = (from, to) {
                    if from.exists() && !to.exists() {
                        let _ = downloads::move_dir_merge(&from, &to);
                    }
                }
            }
        }
        // Create the Hidden root up front and keep it hidden at the OS
        // level (Windows hidden attribute; Unix dot-folder name).
        let _ = downloads::ensure_hidden_root(&state.dl_root_for(true));
        state.spawn_image_server();
        state.spawn_webview_bridge();
        // Very first launch ever (no setting recorded, no library yet, server
        // not installed): install Suwayomi by default. The existing banner
        // shows the download progress (the server status already carries
        // "Downloading… X / Y MB") and thanks the user for their patience.
        // `first_launch_done` is stamped before kicking off so a failed or
        // interrupted download never re-fires this on every launch — the
        // banner's retry button covers recovery. Users who run their own
        // server (manage_server off) are left alone.
        let first_launch = {
            let db = state.dbtx.lock().unwrap();
            db.setting("first_launch_done").as_deref() != Some("1")
                && db.all_manga().is_empty()
                && !state.srv.installed()
        };
        if first_launch {
            state.dbtx.lock().unwrap().set_setting("first_launch_done", "1");
            if manage {
                if let Err(e) = state.srv.install() {
                    eprintln!("first-launch Suwayomi install failed to start: {e}");
                }
            }
        }
        // one-shot installer setup request (same contract as the egui build)
        if manage && !state.srv.installed() {
            if let Some(key) = state.srv.installer_setup_request() {
                let already = {
                    let db = state.dbtx.lock().unwrap();
                    db.setting("installer_suwayomi_key").as_deref() == Some(key.as_str())
                };
                if !already {
                    state.dbtx.lock().unwrap().set_setting("installer_suwayomi_key", &key);
                    let _ = state.srv.install();
                }
                state.srv.clear_installer_setup_requests();
            }
        }
        if manage && state.srv.installed() {
            state.srv.start();
        }
        state.spawn_server_watcher();
        // Managed sync engine: only when the user enabled it in Settings.
        // The installer may also opt in up front ("Enable built-in device
        // sync on first launch"); consume that one-shot marker the same way.
        let mut sync_now = sync_on;
        if !state.sync_m.installed() {
            if let Some(key) = state.sync_m.installer_setup_request() {
                let already = {
                    let db = state.dbtx.lock().unwrap();
                    db.setting("installer_syncthing_key").as_deref() == Some(key.as_str())
                };
                if !already {
                    state.dbtx.lock().unwrap().set_setting("installer_syncthing_key", &key);
                    state.dbtx.lock().unwrap().set_setting("sync_enabled", "1");
                    state.sync_enabled.store(true, AO::SeqCst);
                    sync_now = true;
                    state.sync_m.install();
                }
                state.sync_m.clear_installer_setup_requests();
            }
        }
        if sync_now && state.sync_m.installed() {
            state.sync_m.start();
        }
        state.spawn_sync_watcher();
        // Light-novel sidecar: autostart only if already installed (never auto-download).
        if state.ln_srv.installed() {
            state.ln_srv.start();
        }
        state.spawn_ln_watcher();
        state.spawn_player_watcher();
        state
    }

    pub fn db(&self) -> std::sync::MutexGuard<'_, Db> {
        self.dbtx.lock().unwrap()
    }

    pub fn dl_dir(&self) -> String {
        self.dl_dir.lock().unwrap().clone()
    }

    pub fn hidden_dl_dir(&self) -> String {
        self.hidden_dl_dir.lock().unwrap().clone()
    }

    /// Downloads root for a partition (false = main, true = Hidden section).
    pub fn dl_root_for(&self, hidden: bool) -> PathBuf {
        PathBuf::from(if hidden { self.hidden_dl_dir() } else { self.dl_dir() })
    }

    /// Recompute the Hidden root from a new main downloads folder, unless
    /// the user explicitly picked a Hidden folder (setting present).
    pub fn refresh_hidden_dl_dir(&self) {
        let custom = self.db().setting("hidden_dl_dir").filter(|s| !s.trim().is_empty());
        if custom.is_none() {
            let next = downloads::hidden_root_for(&PathBuf::from(self.dl_dir()));
            *self.hidden_dl_dir.lock().unwrap() = next.to_string_lossy().to_string();
            let _ = downloads::ensure_hidden_root(&next);
        }
    }

    pub fn base(&self) -> String {
        if self.manage_server.load(AO::SeqCst) {
            self.srv.base_url()
        } else {
            self.server_url.lock().unwrap().clone()
        }
    }

    pub fn server_ready(&self) -> bool {
        !self.manage_server.load(AO::SeqCst) || self.srv.status() == SrvStatus::Running
    }

    /// Starts the managed extension server (if needed) and waits until it
    /// answers, so anime playback/downloads don't die with a raw
    /// connection-refused error when the server was stopped or crashed.
    /// Custom (unmanaged) servers are the user's own lifecycle: pass.
    pub fn ensure_server_running(&self) -> anyhow::Result<()> {
        if !self.manage_server.load(AO::SeqCst) {
            return Ok(());
        }
        if self.srv.status() == SrvStatus::Running {
            return Ok(());
        }
        self.srv.start();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            match self.srv.status() {
                SrvStatus::Running => return Ok(()),
                SrvStatus::NotInstalled => {
                    anyhow::bail!("the extension server is not installed yet — set it up in Settings → Extension servers")
                }
                SrvStatus::Failed(m) => {
                    anyhow::bail!("the extension server failed to start: {m}")
                }
                _ if std::time::Instant::now() >= deadline => {
                    anyhow::bail!("the extension server is taking too long to start — check Settings → Extension servers")
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(400)),
            }
        }
    }

    pub fn source(&self, id: &str) -> Option<Arc<dyn Source>> {
        make_source(id, &self.base(), &self.ln_srv)
    }

    pub fn ln_ready(&self) -> bool {
        self.ln_srv.status() == LnStatus::Running
    }

    pub fn builtin_sources() -> Vec<SourceInfo> {
        // Todo.md: MangaDex is no longer installed by default. The native
        // client stays (existing library series keep working via
        // `make_source`'s id fallback) but it no longer appears in Browse
        // unless a MangaDex source arrives from an extension server.
        vec![]
    }

    pub fn load_sources_blocking(&self) -> Vec<SourceInfo> {
        let mut v = Self::builtin_sources();
        if self.server_ready() {
            if let Ok(s) = suwayomi::list_sources(&self.base()) {
                v.extend(s);
            }
        }
        // Installed LN plugins become sources (`lnreader:<pluginId>`).
        if self.ln_ready() {
            let db = self.db();
            for (id, name, site, lang, _ver, _url, _icon, _repo) in db.ln_plugins() {
                let lang = if lang.trim().is_empty() { "en".to_string() } else { lang };
                v.push(SourceInfo { id: format!("lnreader:{id}"), name, lang, latest: true, nsfw: false, ext_pkg: id, needs_server: false, site_url: site });
            }
        }
        // Installed Aniyomi APK extensions become `anime:<sid>` sources. One
        // SourceInfo per APK source (from the index `sources[]` we recorded at
        // install time). They are ALWAYS listed when installed — hiding them
        // when the server can't answer anime GraphQL made installs look lost
        // (Todo.md: "anime extensions not showing up in sources tab"). When
        // no anime host answers (`host_available` false — upstream Suwayomi
        // is manga-only), each is flagged `needs_server` so the UI badges it
        // and explains instead of erroring on click; the flag clears itself
        // once an anime-capable server runs. (Existing library rows and
        // delete-downloads resolve names via the saved `sources` table.)
        // ONE anime-sources query for both the `anime_host` flag below and
        // the server-sources merge at the end (was: host_available probe +
        // a second identical list_server_sources call).
        let (server_sources, anime_host) = if self.server_ready() {
            match Aniyomi::list_server_sources(&self.base()) {
                Ok(s) => (s, true),
                Err(_) => (Vec::new(), false),
            }
        } else {
            (Vec::new(), false)
        };
        {
            let db = self.db();
            for (pkg, _name, lang, _ver, _code, _apk, nsfw, _repo, sources_json) in db.anime_extensions() {
                let lang = if lang.trim().is_empty() { "en".to_string() } else { lang };
                let parsed: Vec<serde_json::Value> = serde_json::from_str(&sources_json).unwrap_or_default();
                if parsed.is_empty() {
                    // No recorded sources (shouldn't happen): surface the APK itself.
                    v.push(SourceInfo { id: format!("anime:{pkg}"), name: pkg.rsplit('.').next().unwrap_or(&pkg).to_string(), lang, latest: true, nsfw, ext_pkg: pkg.clone(), needs_server: !anime_host, site_url: String::new() });
                } else {
                    for s in &parsed {
                        let sid = s["id"].as_str().unwrap_or("").trim();
                        let sname = s["name"].as_str().unwrap_or("").trim();
                        if sid.is_empty() {
                            continue;
                        }
                        let slang = s["lang"].as_str().filter(|x| !x.trim().is_empty()).unwrap_or(&lang).to_string();
                        v.push(SourceInfo {
                            id: format!("anime:{sid}"),
                            name: if sname.is_empty() { sid.to_string() } else { sname.to_string() },
                            lang: slang,
                            latest: true,
                            nsfw,
                            ext_pkg: pkg.clone(),
                            needs_server: !anime_host,
                            site_url: String::new(),
                        });
                    }
                }
            }
        }
        // Anime sources the server itself reports (a forked Suwayomi with an
        // AnimeSource host): merged in when the anime GraphQL answers. The
        // server is authoritative for `anime:<sid>` keys: the fork registers
        // whatever id the APK computes (generateId(name, lang, versionId)),
        // which can differ from the repo-index id recorded at install time.
        // Dedupe by package — a server row replaces any local row for the
        // same pkg, keeping exactly the keys the server will accept.
        if !server_sources.is_empty() {
            let server_pkgs: HashSet<&str> = server_sources.iter().map(|i| i.ext_pkg.as_str()).filter(|p| !p.is_empty()).collect();
            if !server_pkgs.is_empty() {
                v.retain(|x| !(x.id.starts_with("anime:") && server_pkgs.contains(x.ext_pkg.as_str())));
            }
            for info in server_sources {
                if !v.iter().any(|x| x.id == info.id) {
                    v.push(info);
                }
            }
        }
        // Comics sources come back with ext_pkg="" (the server source list
        // has no package field): refill from the persisted pkg→source
        // mappings learned at install/move time, so partition logic and
        // per-source uninstall can find the owning package.
        {
            let persisted = self.db().source_ext_pkgs();
            if !persisted.is_empty() {
                for s in v.iter_mut() {
                    if s.ext_pkg.is_empty() {
                        if let Some(p) = persisted.get(&s.id) {
                            s.ext_pkg = p.clone();
                        }
                    }
                }
            }
        }
        self.db().save_sources(&v);
        *self.sources.lock().unwrap() = v.clone();
        v
    }
}


/// Current sync scope from the settings store (library / one extension /
/// picked series). Selected ids are `source\u{1}title` canonical keys —
/// the \u{1} separator can't appear in a downloaded-folder name, so it is
/// safe inside the comma-joined setting.
pub fn sync_scope(db: &Db) -> crate::syncdoc::Scope {
    match db.setting("sync_scope_mode").as_deref().unwrap_or("library") {
        "selected" => crate::syncdoc::Scope::Selected(crate::syncdoc::decode_selected(db.setting("sync_scope_selected").as_deref().unwrap_or(""))),
        "extension" => crate::syncdoc::Scope::Extension(db.setting("sync_scope_extension").unwrap_or_default()),
        _ => crate::syncdoc::Scope::Library,
    }
}

/// Scope view for the SyncDto (picker data for the Settings page).
pub fn sync_scope_view(state: &AppState) -> crate::models::SyncScopeView {
    let db = state.db();
    let scope = sync_scope(&db);
    let mut sources: Vec<(String, String)> = vec![];
    for m in db.all_manga() {
        if m.favorite && !m.hidden && !sources.iter().any(|(s, _)| *s == m.source) {
            // Prefer the live sources list, then the saved table.
            let name = state
                .sources
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.id == m.source)
                .map(|s| s.name.clone())
                .or_else(|| db.source_info(&m.source).map(|(n, _)| n))
                .unwrap_or_else(|| m.source.clone());
            sources.push((m.source.clone(), name));
        }
    }
    let selected_names = scope
        .selected()
        .iter()
        .filter_map(|canon| {
            let (src, title) = canon.split_once('\u{1}')?;
            Some((canon.clone(), format!("{title} ({src})")))
        })
        .collect();
    crate::models::SyncScopeView {
        sources,
        selected_names,
    }
}

impl AppState {
    pub fn source_info(&self, id: &str) -> Option<SourceInfo> {
        // NOTE: never hold the sources guard (or a caller's db guard) across
        // the db fallback — std Mutex is not reentrant and this deadlocks.
        let live = {
            let guard = self.sources.lock().unwrap();
            guard.iter().find(|s| s.id == id).cloned()
        };
        live.or_else(|| self.db().source_info(id).map(|(name, lang)| SourceInfo { id: id.into(), name, lang, latest: true, nsfw: false, ext_pkg: self.ext_pkg_for_source(id), needs_server: id.starts_with("anime:"), site_url: String::new() }))
            .or_else(|| {
                if id == "mangadex" {
                    Some(SourceInfo { id: id.into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false, ext_pkg: String::new(), needs_server: false, site_url: "https://mangadex.org/".into() })
                } else {
                    None
                }
            })
    }

    pub fn source_display_name_with(&self, db: &Db, id: &str) -> String {
        // Clone at most the ONE matching entry (was: whole sources Vec per
        // call, per get_manga). The scoped guard drops before resolve runs
        // its db fallback, same as source_info above.
        let live_one = {
            let guard = self.sources.lock().unwrap();
            guard.iter().find(|s| s.id == id).cloned().map(|s| vec![s])
        };
        match live_one {
            Some(v) => resolve_source_name(&v, db, id),
            None => resolve_source_name(&[], db, id),
        }
    }

    /// Source-id → downloads-folder-name map, built WITHOUT holding the db
    /// guard (brief locks only) so sync closures can use it while a caller
    /// holds `db` — `source_dir_name` re-locks db on fallback and would
    /// deadlock there (std Mutex is not reentrant).
    pub fn source_dir_names_map(&self) -> std::collections::HashMap<String, String> {
        use std::collections::HashMap;
        let mut map: HashMap<String, String> = HashMap::new();
        {
            let db = self.db();
            for (id, name, lang) in db.all_sources() {
                map.insert(id, format!("{} ({})", name, lang.to_uppercase()));
            }
        }
        for s in self.sources.lock().unwrap().iter() {
            map.insert(s.id.clone(), format!("{} ({})", s.name, s.lang.to_uppercase()));
        }
        map.insert("mangadex".into(), "MangaDex (EN)".into());
        map
    }

    pub fn source_dir_name(&self, id: &str) -> Option<String> {
        if id == "mangadex" {
            return Some("MangaDex (EN)".into());
        }
        let s = self.source_info(id)?;
        Some(format!("{} ({})", s.name, s.lang.to_uppercase()))
    }

    /// Series folder under an explicit partition's root.
    pub fn manga_dir_for(&self, source: &str, title: &str, hidden: bool) -> Option<PathBuf> {
        Some(downloads::manga_dir(&self.dl_root_for(hidden), &self.source_dir_name(source)?, title))
    }

    /// The series' folder in ITS partition (writes go here).
    pub fn manga_dl_dir(&self, m: &db::Manga) -> Option<PathBuf> {
        self.manga_dir_for(&m.source, &m.title, m.hidden)
    }

    /// Read-side folder: the series' own partition, falling back to the
    /// other partition's folder when only that one exists on disk (legacy
    /// Hidden downloads that predate the partition move, or a failed
    /// folder move). Never used for writing new downloads.
    pub fn manga_dl_dir_any(&self, m: &db::Manga) -> Option<PathBuf> {
        let own = self.manga_dl_dir(m)?;
        if own.exists() {
            return Some(own);
        }
        if let Some(other) = self.manga_dir_for(&m.source, &m.title, !m.hidden) {
            if other.exists() {
                return Some(other);
            }
        }
        Some(own)
    }

    pub fn chapter_path(&self, m: &db::Manga, ch: &db::Chapter) -> Option<PathBuf> {
        downloads::find_chapter(&self.manga_dl_dir_any(m)?, &ch.scanlator, &ch.name)
    }

    pub fn downloaded_ids(&self, manga_id: i64) -> HashSet<i64> {
        let (m, chs) = {
            let db = self.db();
            let Some(m) = db.manga(manga_id) else { return HashSet::new() };
            let chs = db.chapters(manga_id);
            (m, chs)
        };
        // manga_dl_dir may lock the db again (via source_info) — never while held.
        let Some(dir) = self.manga_dl_dir_any(&m) else { return HashSet::new() };
        let list: Vec<(i64, String, String)> = chs.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
        downloads::downloaded_set(&dir, &list)
    }

    /// Page count for a downloaded chapter path, served from
    /// `page_count_cache` when the path's (len, mtime) is unchanged. The
    /// cache lock is never held across the filesystem scan itself.
    pub fn page_count_cached(&self, path: &std::path::Path) -> usize {
        let Ok(md) = std::fs::metadata(path) else {
            self.page_count_cache.lock().unwrap().remove(path);
            return 0;
        };
        let key = (md.len(), md.modified().ok());
        if let Some((cached_key, n)) = self.page_count_cache.lock().unwrap().get(path) {
            if *cached_key == key {
                return *n;
            }
        }
        let n = downloads::page_count(path);
        {
            let mut cache = self.page_count_cache.lock().unwrap();
            // Bound the cache: a long session browsing many series would
            // otherwise accumulate an entry per chapter path forever.
            if cache.len() > 8192 {
                cache.clear();
            }
            cache.insert(path.to_path_buf(), (key, n));
        }
        n
    }
}

/// Backfill runtimes for DOWNLOADED episodes that have none stamped yet
/// (downloaded by older builds, or synced from Android): probe each local
/// video file's container header with ffmpeg and stamp `duration_secs`.
/// Runs on its own thread (deduped per manga) so opening the series page
/// never waits on it; emits `episodes-updated` when it stamped anything so
/// the open series page re-renders with the runtimes. Streamed-only
/// episodes are untouched — the source API carries no duration for them,
/// so theirs is stamped by mpv the first time each is opened.
pub fn spawn_duration_backfill(state: Arc<AppState>, manga_id: i64) {
    {
        let mut inflight = state.duration_backfill_inflight.lock().unwrap();
        if !inflight.insert(manga_id) {
            return;
        }
    }
    std::thread::spawn(move || {
        let done = |st: &AppState| {
            st.duration_backfill_inflight.lock().unwrap().remove(&manga_id);
        };
        let Some(ffmpeg) = state.player.ffmpeg_binary() else { done(&state); return };
        let (manga, chs) = {
            let db = state.db();
            (db.manga(manga_id), db.chapters(manga_id))
        };
        let Some(m) = manga else { done(&state); return };
        let Some(dir) = state.manga_dl_dir_any(&m) else { done(&state); return };
        let missing: Vec<&db::Chapter> = chs.iter().filter(|c| c.duration_secs <= 0).collect();
        if missing.is_empty() {
            done(&state);
            return;
        }
        let list: Vec<(i64, String, String)> = missing.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
        let paths = downloads::downloaded_map(&dir, &list);
        // Collect first, stamp in batches (one tx per chunk instead of a
        // DB lock + UPDATE per episode).
        let mut found: Vec<(i64, i64)> = Vec::new();
        for c in &missing {
            let Some(p) = paths.get(&c.id) else { continue };
            let file = if p.is_dir() {
                crate::downloads::local_video(p)
            } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| crate::downloads::VIDEO_EXTS.iter().any(|x| e.eq_ignore_ascii_case(x))) {
                Some(p.clone())
            } else {
                None
            };
            let Some(file) = file else { continue };
            if let Some(secs) = crate::downloads::probe_duration(&ffmpeg, &file) {
                if secs > 0.0 {
                    found.push((c.id, secs.round() as i64));
                }
            }
        }
        let stamped = found.len();
        if stamped > 0 {
            let db = state.db();
            for chunk in found.chunks(64) {
                db.stamp_durations(chunk);
            }
        }
        done(&state);
        if stamped > 0 {
            use tauri::Emitter;
            let _ = state.app.emit("episodes-updated", serde_json::json!({ "mangaId": manga_id }));
        }
    });
}

/// One job as the frontend sees it (Downloads tab + series-page rows):
/// page/percent counters for the bar, byte counters for the MB label.
fn job_json(state: &AppState, j: &DlJob) -> serde_json::Value {
    let (done, total) = (j.prog.done.load(AO::SeqCst), j.prog.total.load(AO::SeqCst));
    let (bytes_done, bytes_total) = (j.prog.bytes_done.load(AO::SeqCst), j.prog.bytes_total.load(AO::SeqCst));
    serde_json::json!({
        "id": j.id,
        "chapterId": j.chapter_id,
        "mangaId": j.manga_id,
        "mangaTitle": j.manga_title,
        "chapterName": j.chapter_name,
        "state": j.state,
        "error": j.error,
        "done": done,
        "total": total,
        "frac": if total == 0 { 0.0 } else { done as f64 / total as f64 },
        "bytesDone": bytes_done,
        "bytesTotal": bytes_total,
        "bytesFrac": if bytes_total == 0 { 0.0 } else { bytes_done as f64 / bytes_total as f64 },
        "kind": if j.src.is_video() { "video" } else if j.src.is_text() { "text" } else { "pages" },
        "paused": j.user_paused || (state.dl_paused.load(AO::SeqCst) && !j.override_pause),
        "hidden": j.hidden,
    })
}

/// Queue snapshot for `get_downloads` (mirrors the `downloads-changed` payload).
pub fn snapshot_jobs(state: &AppState) -> Vec<serde_json::Value> {
    let q = state.dl_queue.lock().unwrap();
    q.iter().map(|j| job_json(state, j)).collect()
}

/// Owning extension package for a source id (offline fallback): LN plugin id
/// for `lnreader:<id>`; the APK pkg whose recorded sources contain an
/// `anime:<sid>`; "" otherwise. The sid->pkg map is TTL-cached on AppState
/// (30s); cache misses still use a fresh connection like before, so this
/// stays safe to call while the shared Db guard is held by the caller.
impl AppState {
    pub fn ext_pkg_for_source(&self, id: &str) -> String {
        if let Some(pid) = id.strip_prefix("lnreader:") {
            return pid.to_string();
        }
        let Some(sid) = id.strip_prefix("anime:") else { return String::new() };
        let fresh = self.ext_pkg_cache.lock().unwrap().as_ref().is_some_and(|(at, _, _)| at.elapsed() < std::time::Duration::from_secs(30));
        if !fresh {
            let mut map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
            let mut single: Option<String> = None;
            if let Ok(db) = Db::open_existing() {
                let rows = db.anime_extensions();
                if rows.len() == 1 {
                    single = Some(rows[0].0.clone());
                }
                for (pkg, _n, _l, _v, _c, _a, _ns, _r, sources_json) in &rows {
                    let parsed: Vec<serde_json::Value> = serde_json::from_str(sources_json).unwrap_or_default();
                    for s in &parsed {
                        if let Some(src_id) = s["id"].as_str().map(str::trim).filter(|x| !x.is_empty()) {
                            map.entry(src_id.to_string()).or_insert_with(|| pkg.clone());
                        }
                    }
                }
            }
            *self.ext_pkg_cache.lock().unwrap() = Some((std::time::Instant::now(), map, single));
        }
        let guard = self.ext_pkg_cache.lock().unwrap();
        let (_, map, single) = guard.as_ref().unwrap();
        if let Some(pkg) = map.get(sid.trim()) {
            return pkg.clone();
        }
        // The fork computes source ids itself (generateId(name, lang,
        // versionId)), so a server-reported `anime:<sid>` may not match
        // the repo-index id recorded at install time — that mismatch
        // returned "" here and the Sources-tab Uninstall button failed
        // with "cannot be uninstalled from here". When exactly one
        // anime APK is installed, it is unambiguously the owner.
        single.clone().unwrap_or_default()
    }
}

/// Display name for a source id: live list first, then the saved sources
/// table (via the caller's db guard — never re-lock), then the id itself.
pub fn resolve_source_name(live: &[SourceInfo], db: &Db, id: &str) -> String {
    if let Some(s) = live.iter().find(|s| s.id == id) {
        return s.name.clone();
    }
    if let Some((name, _)) = db.source_info(id) {
        return name;
    }
    if id == "mangadex" {
        return "MangaDex".to_string();
    }
    id.to_string()
}

pub fn make_source(id: &str, base: &str, ln: &Arc<LnServerManager>) -> Option<Arc<dyn Source>> {
    if id == "mangadex" {
        return Some(Arc::new(MangaDex));
    }
    if let Some(sid) = id.strip_prefix("tachidesk:") {
        return Some(Arc::new(Suwayomi::new(base, sid)));
    }
    if let Some(plugin_id) = id.strip_prefix("lnreader:") {
        // Site base comes from the installed-plugin row (saved at install time).
        let site = ln_site_for_plugin(ln, plugin_id);
        return Some(LnReader::new(&ln.base_url(), &ln.token(), plugin_id, &site));
    }
    if let Some(sid) = id.strip_prefix("anime:") {
        // Aniyomi APK extension source, hosted by the Suwayomi server's anime
        // GraphQL (see source/aniyomi.rs — upstream Suwayomi is manga-only,
        // so these calls error clearly until an anime-host server exists).
        if sid.trim().is_empty() {
            return None;
        }
        return Some(Arc::new(Aniyomi::new(base, sid)));
    }
    None
}

/// Plugin `site` is persisted in the sources table only as (name, lang); the
/// authoritative site is read from `ln_plugins` via a fresh DB connection.
fn ln_site_for_plugin(ln: &LnServerManager, plugin_id: &str) -> String {
    ln.plugin_site(plugin_id)
}

/// Snapshot of every Hidden-partition ownership mark (sources + extension
/// packages per kind), taken under ONE db lock.
pub struct PartitionSets {
    pub sources: HashSet<String>,
    pub comics: HashSet<String>,
    pub ln: HashSet<String>,
    pub anime: HashSet<String>,
}

pub fn partition_sets(state: &AppState) -> PartitionSets {
    let db = state.db();
    PartitionSets {
        sources: db.hidden_source_ids(),
        comics: db.hidden_extension_pkgs("comics"),
        ln: db.hidden_extension_pkgs("ln"),
        anime: db.hidden_extension_pkgs("anime"),
    }
}

/// (kind, owning package) for a source id: "ln" packages are plugin ids,
/// "anime"/"comics" packages come from the caller-supplied ext_pkg.
pub fn source_kind_pkg(source_id: &str, ext_pkg: &str) -> (&'static str, String) {
    if let Some(pid) = source_id.strip_prefix("lnreader:") {
        ("ln", pid.to_string())
    } else if source_id.starts_with("anime:") {
        ("anime", ext_pkg.to_string())
    } else {
        ("comics", ext_pkg.to_string())
    }
}

/// Effective partition of a source: Hidden when its source id is marked, or
/// when its whole extension package is Hidden-owned. Everything else is main.
pub fn source_is_hidden(info: &SourceInfo, sets: &PartitionSets) -> bool {
    if sets.sources.contains(&info.id) {
        return true;
    }
    let (kind, pkg) = source_kind_pkg(&info.id, &info.ext_pkg);
    if pkg.is_empty() {
        return false;
    }
    match kind {
        "ln" => sets.ln.contains(&pkg),
        "anime" => sets.anime.contains(&pkg),
        _ => sets.comics.contains(&pkg),
    }
}

/// Effective partition of a source id without a live SourceInfo (ext_pkg
/// resolved from the saved sources table / fallbacks).
pub fn source_id_is_hidden(state: &AppState, source_id: &str, sets: &PartitionSets) -> bool {
    if sets.sources.contains(source_id) {
        return true;
    }
    let (kind, pkg) = source_kind_pkg(source_id, &state.db().source_ext_pkg(source_id));
    if pkg.is_empty() {
        return false;
    }
    match kind {
        "ln" => sets.ln.contains(&pkg),
        "anime" => sets.anime.contains(&pkg),
        _ => sets.comics.contains(&pkg),
    }
}

/// Stamps an extension package (and, for Hidden, every live source it owns)
/// with a partition. The caller reloads sources first so the live list
/// carries the freshly installed package's source ids. `extra_sources` are
/// source ids the caller learned belong to this package (comics: the
/// server's Extension.sources, or the install-time source diff) — comics
/// sources carry no ext_pkg in the live list until these are recorded.
pub fn mark_extension_scope(state: &AppState, pkg: &str, kind: &str, hidden: bool, extra_sources: &[String]) {
    // Persist the learned mapping + reflect it in the live list first, so
    // the ownership scan below (and every later partition check) sees it.
    if !extra_sources.is_empty() {
        let db = state.db();
        for id in extra_sources {
            db.set_source_ext_pkg(id, pkg);
        }
        drop(db);
        let mut live = state.sources.lock().unwrap();
        for s in live.iter_mut() {
            if extra_sources.iter().any(|x| x == &s.id) {
                s.ext_pkg = pkg.to_string();
            }
        }
        drop(live);
    }
    let db = state.db();
    db.set_extension_partition(pkg, kind, hidden);
    if hidden {
        let own: Vec<String> = state
            .sources
            .lock()
            .unwrap()
            .iter()
            .filter(|s| {
                let (k, p) = source_kind_pkg(&s.id, &s.ext_pkg);
                k == kind && p == pkg
            })
            .map(|s| s.id.clone())
            .collect();
        for id in own.into_iter().chain(extra_sources.iter().cloned()) {
            db.set_source_partition(&id, pkg, true);
        }
    } else {
        // Explicitly unmark learned ids too (older marks may carry an empty
        // ext_pkg, which the by-package delete above cannot reach).
        for id in extra_sources {
            db.set_source_partition(id, pkg, false);
        }
    }
    // Un-marking: set_extension_partition(false) already dropped the
    // package's recorded sources.
}

pub fn emit_jobs(app: &AppHandle, state: &AppState) {
    use tauri::Emitter;
    let jobs = snapshot_jobs(state);
    let _ = app.emit("downloads-changed", jobs);
}


// ---------- downloads engine ----------

/// One queued job handed to a worker thread:
/// (id, source, manga key, chapter key, manga dir, chapter dirname, cbz,
/// progress, chapter id, hidden partition, worker generation).
type DlJobRun = (u64, Arc<dyn Source>, String, String, PathBuf, String, bool, Arc<Progress>, i64, bool, u64);

/// The single progress-ticker thread for the whole queue: push snapshots
/// while any job is running, but only when something actually changed
/// (a paused job used to re-serialize and emit the whole queue every
/// 300ms forever). Claimed via CAS so concurrent jobs share one ticker
/// instead of one thread (and one event burst) per job.
fn ensure_dl_ticker(state: Arc<AppState>) {
    if state.dl_ticker_active.compare_exchange(false, true, AO::SeqCst, AO::SeqCst).is_err() {
        return;
    }
    std::thread::spawn(move || {
        let mut last_sig = String::new();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let (sig, still_active) = {
                let q = state.dl_queue.lock().unwrap();
                let sig = q
                    .iter()
                    .map(|j| {
                        format!(
                            "{}:{}:{}:{}:{}:{}:{}:{}",
                            j.id,
                            j.state,
                            j.prog.done.load(AO::SeqCst),
                            j.prog.total.load(AO::SeqCst),
                            j.prog.bytes_done.load(AO::SeqCst),
                            j.prog.bytes_total.load(AO::SeqCst),
                            j.user_paused,
                            j.override_pause
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                // Only RUNNING jobs have progress to report; paused-only
                // queues don't need a ticker waking every 300ms (state
                // changes there are emitted by the commands directly).
                (sig, q.iter().any(|j| j.state == "running"))
            };
            if sig != last_sig {
                last_sig = sig;
                emit_jobs(&state.app, &state);
            }
            if !still_active {
                // Release the claim, then re-check: a pump that raced us
                // (its CAS failed while we still held the claim) must not
                // be left without a ticker for the job it just started.
                state.dl_ticker_active.store(false, AO::SeqCst);
                let still2 = state.dl_queue.lock().unwrap().iter().any(|j| j.state == "running");
                if still2 && !state.dl_ticker_active.swap(true, AO::SeqCst) {
                    continue;
                }
                break;
            }
        }
    });
}

/// Jobs allowed to run at once. Unlimited starts made a bulk download open
/// hundreds of connections, which sources answer with throttling/errors.
const MAX_RUNNING_DOWNLOADS: usize = 4;

pub fn pump_downloads(state: Arc<AppState>) {
    let global_paused = state.dl_paused.load(AO::SeqCst);
    // Fill every free slot; finish_download pumps again as jobs end.
    let jobs: Vec<DlJobRun> = {
        let mut q = state.dl_queue.lock().unwrap();
        let mut v = Vec::new();
        let running = q.iter().filter(|j| j.state == "running").count();
        let free = MAX_RUNNING_DOWNLOADS.saturating_sub(running);
        for j in q.iter_mut() {
            if v.len() >= free {
                break;
            }
            if j.state == "queued" && !j.user_paused && (!global_paused || j.override_pause) {
                j.state = "running".into();
                v.push((j.id, j.src.clone(), j.mkey.clone(), j.ckey.clone(), j.mdir.clone(), j.dirname.clone(), j.cbz, j.prog.clone(), j.chapter_id, j.hidden, j.gen));
            }
        }
        v
    };
    if jobs.is_empty() {
        return;
    }
    ensure_dl_ticker(state.clone());
    for job in jobs {
        spawn_download_job(state.clone(), job);
    }
    emit_jobs(&state.app, &state);
}

fn spawn_download_job(state: Arc<AppState>, job: DlJobRun) {
    let (id, src, mk, ck, dir, name, cbz, prog, chapter_id, job_hidden, gen) = job;
    let st = state.clone();
    std::thread::spawn(move || {
        // Hidden jobs write under the Hidden root: make sure it exists and
        // stays hidden at the OS level (it may have been deleted/recreated
        // since startup).
        if job_hidden {
            if let Some(root) = dir.parent().and_then(|p| p.parent()) {
                let _ = downloads::ensure_hidden_root(root);
            }
        }
        let r = if src.is_text() {
            match src.chapter_text(&mk, &ck) {
                Ok(raw) => {
                    let clean = crate::noveltext::sanitize(&raw, &src.site_base(), &st.image_base());
                    downloads::download_text_chapter(&clean, &dir, &name, &prog)
                }
                Err(e) => Err(e),
            }
        } else if src.is_video() {
            // Aniyomi flow: hosters → videos, pick preferred/best fresh at
            // queue time (stream URLs expire — never resolved at browse time).
            let ffmpeg = st.player.ffmpeg_binary();
            let (audio_pref, quality_pref) = {
                let db = st.db();
                (
                    anime_audio_pref_for_chapter(&db, chapter_id),
                    anime_quality_pref_for_chapter(&db, chapter_id),
                )
            };
            let resolved = (|| -> anyhow::Result<crate::source::VideoEntry> {
                st.ensure_server_running()?;
                let hosters = src.hosters(&mk, &ck)?;
                let mut last_err: Option<anyhow::Error> = None;
                // Try every server in order until one yields a playable
                // video; only fail when all of them have been tried.
                for h in &hosters {
                    match src.videos(h) {
                        Ok(vids) => {
                            if let Some(v) = crate::source::pick_video_both(&vids, &audio_pref, &quality_pref) {
                                return Ok(v.clone());
                            }
                            last_err = Some(anyhow::anyhow!("server \"{}\" returned no playable video", h.name));
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                match last_err {
                    Some(e) => Err(e),
                    None => anyhow::bail!("no playable video for this episode"),
                }
            })();
            match (ffmpeg, resolved) {
                (Some(ff), Ok(video)) => {
                    // Stamp the runtime ffmpeg reported, so the series
                    // page shows it without opening the episode first.
                    let stamp_duration = |dur: Option<f64>| {
                        if let Some(secs) = dur {
                            if secs > 0.0 {
                                st.db().set_episode_progress(chapter_id, 0, secs.round() as i64, false);
                            }
                        }
                    };
                    let first = downloads::download_episode(&ff, &video, &dir, &name, &prog);
                    match first {
                        Ok(dur) => {
                            stamp_duration(dur);
                            Ok(())
                        }
                        Err(e1) => {
                            if prog.cancel.load(AO::SeqCst) {
                                Err(e1)
                            } else {
                                // The resolved URL/headers may have died during the
                                // (minutes-long) first attempt — signed proxy tokens
                                // expire, and the extension's local proxy session can
                                // rotate. Re-resolve FRESH and retry the whole
                                // download once with the new URL before failing.
                                match src.hosters(&mk, &ck) {
                                    Ok(hosters) => {
                                        let mut second: Option<crate::source::VideoEntry> = None;
                                        for h in &hosters {
                                            if let Ok(vids) = src.videos(h) {
                                                if let Some(v) = crate::source::pick_video_both(&vids, &audio_pref, &quality_pref) {
                                                    second = Some(v.clone());
                                                    break;
                                                }
                                            }
                                        }
                                        match second {
                                            Some(v2) => match downloads::download_episode(&ff, &v2, &dir, &name, &prog) {
                                                Ok(dur) => {
                                                    stamp_duration(dur);
                                                    Ok(())
                                                }
                                                Err(e2) => Err(anyhow::anyhow!("download failed twice (first: {e1}; after re-resolving the stream: {e2})")),
                                            },
                                            None => Err(e1),
                                        }
                                    }
                                    Err(_) => Err(e1),
                                }
                            }
                        }
                    }
                }
                (None, _) => Err(anyhow::anyhow!("ffmpeg is not installed — install the anime player from Settings → Anime")),
                (_, Err(e)) => Err(e),
            }
        } else {
            downloads::download_chapter(&*src, &mk, &ck, &dir, &name, cbz, &prog)
        };
        finish_download(&st, id, gen, r);
    });
}

/// User's anime Sub/Dub preference ("sub" | "dub" | "auto"; default "sub"
/// for downloads/playback so Sub variants win over Dub when both exist).
/// This is the global default (Settings → Reader/Player).
pub fn anime_audio_pref(db: &Db) -> String {
    match db.setting("anime_audio_pref").as_deref() {
        Some("dub") => "dub".into(),
        Some("auto") => "auto".into(),
        _ => "sub".into(),
    }
}

/// Effective Sub/Dub preference for one series: its per-series override
/// (anime series page) wins over the global default.
pub fn anime_audio_pref_for(db: &Db, manga_id: i64) -> String {
    db.manga_audio_pref(manga_id).unwrap_or_else(|| anime_audio_pref(db))
}

/// Global default video quality ("1080" unless the user picked another in
/// Settings → Reader/Player; "auto" = source default). Heights are strings
/// ("2160" | "1080" | "720" | "480" | "360" | "auto").
pub fn anime_quality_pref(db: &Db) -> String {
    match db.setting("anime_quality_pref").as_deref() {
        Some(v) if crate::source::valid_quality_pref(v) => v.trim().to_lowercase(),
        _ => "1080".to_string(),
    }
}

/// Effective quality for one series: its per-series override (anime series
/// page) wins over the global default.
pub fn anime_quality_pref_for(db: &Db, manga_id: i64) -> String {
    db.manga_quality_pref(manga_id).unwrap_or_else(|| anime_quality_pref(db))
}

/// Effective quality for a chapter's series (download jobs carry the
/// chapter id, not the series id).
pub fn anime_quality_pref_for_chapter(db: &Db, chapter_id: i64) -> String {
    let manga_id = db
        .0
        .query_row("SELECT manga_id FROM chapter WHERE id=?", [chapter_id], |r| r.get::<_, i64>(0))
        .ok();
    match manga_id {
        Some(id) => anime_quality_pref_for(db, id),
        None => anime_quality_pref(db),
    }
}

/// Effective preference for a chapter's series (download jobs carry the
/// chapter id, not the series id).
pub fn anime_audio_pref_for_chapter(db: &Db, chapter_id: i64) -> String {
    let manga_id = db
        .0
        .query_row("SELECT manga_id FROM chapter WHERE id=?", [chapter_id], |r| r.get::<_, i64>(0))
        .ok();
    match manga_id {
        Some(id) => anime_audio_pref_for(db, id),
        None => anime_audio_pref(db),
    }
}

pub fn finish_download(state: &Arc<AppState>, id: u64, gen: u64, r: anyhow::Result<()>) {
    {
        let mut q = state.dl_queue.lock().unwrap();
        // Stale worker (job was restarted under it — gen bumped by
        // resume/retry/unpause): its result must not transition or
        // remove the fresh run. The fresh worker owns the job now.
        if let Some(pos) = q.iter().position(|j| j.id == id && j.gen == gen) {
            let cancelled = q[pos].prog.cancel.load(AO::SeqCst);
            match r {
                Ok(()) => {
                    let chid = q[pos].chapter_id;
                    q.remove(pos);
                    // Downloaded-marker sync: stamp before releasing the queue lock path below.
                    drop(q);
                    state.db().sync_mark_downloaded(chid, true);
                    // Emit the removal NOW: the per-job ticker only fires
                    // while its job is "running", and pump_downloads emits
                    // nothing when the queue is empty — without this the
                    // Downloads tab froze on the last tick (99%) forever.
                    emit_jobs(&state.app, state);
                    pump_downloads(state.clone());
                    return;
                }
                Err(_) if cancelled && (state.dl_paused.load(AO::SeqCst) || q[pos].user_paused) => {
                    // Fresh Progress (cancel cleared) but keep the byte counts
                    // so the paused row still shows how far it got.
                    let (bd, bt) = (q[pos].prog.bytes_done.load(AO::SeqCst), q[pos].prog.bytes_total.load(AO::SeqCst));
                    q[pos].prog = Arc::new(Progress::default());
                    q[pos].prog.bytes_done.store(bd, AO::SeqCst);
                    q[pos].prog.bytes_total.store(bt, AO::SeqCst);
                    // Per-job pause keeps its "paused" state (Resume button);
                    // a global pause re-queues for the next pump. A
                    // global-pause cancel also drops any resume override,
                    // so the job waits again until explicitly resumed.
                    if state.dl_paused.load(AO::SeqCst) && !q[pos].user_paused {
                        q[pos].override_pause = false;
                    }
                    q[pos].state = if q[pos].user_paused { "paused".into() } else { "queued".into() };
                    q[pos].error.clear();
                }
                Err(_) if cancelled => {
                    q.remove(pos);
                }
                Err(e) => {
                    q[pos].state = "failed".into();
                    q[pos].error = e.to_string();
                }
            }
        }
    }
    emit_jobs(&state.app, state);
    pump_downloads(state.clone());
}

// (After a background merge changes the DB, the sync watcher itself
// emits the refresh the frontend needs — see sync.rs.)

/// Queues the given chapters of one series (skipping on-disk/queued ones).
pub fn queue_chapter_rows(state: &AppState, m: &db::Manga, chs: Vec<db::Chapter>) -> anyhow::Result<usize> {
    let src = state.source(&m.source).ok_or_else(|| anyhow::anyhow!("source not available"))?;
    let mdir = state.manga_dl_dir(m).ok_or_else(|| anyhow::anyhow!("Unknown source folder name — open Browse once so source names load."))?;
    let on_disk = state.downloaded_ids(m.id);
    let cbz = state.db().setting("dl_cbz").as_deref() == Some("1");
    let mut added = 0;
    {
        let mut q = state.dl_queue.lock().unwrap();
        for c in &chs {
            if on_disk.contains(&c.id) || q.iter().any(|j| j.chapter_id == c.id) {
                continue;
            }
            let id = state.dl_next_id.fetch_add(1, AO::SeqCst) + 1;
            q.push(DlJob {
                id,
                chapter_id: c.id,
                manga_id: m.id,
                manga_title: m.title.clone(),
                chapter_name: c.name.clone(),
                src: src.clone(),
                mkey: m.key.clone(),
                ckey: c.key.clone(),
                mdir: mdir.clone(),
                dirname: downloads::chapter_dir_name(&c.scanlator, &c.name, false),
                cbz,
                prog: Arc::new(Progress::default()),
                state: "queued".into(),
                error: String::new(),
                user_paused: false,
                override_pause: false,
                gen: 0,
                hidden: m.hidden,
            });
            added += 1;
        }
    }
    Ok(added)
}


/// Queues chapters first seen after `since` for one series, when the global
/// switch is on and the series is not excluded (per-series opt-out). Returns
/// how many were queued.
pub fn queue_auto_downloads(state: &AppState, manga_id: i64, since: i64) -> usize {
    let global_on = state.db().setting("auto_download").as_deref() == Some("1");
    if !global_on {
        return 0;
    }
    let (m, news) = {
        let db = state.db();
        if !db.manga_auto_download(manga_id) {
            return 0;
        }
        let Some(m) = db.manga(manga_id) else { return 0 };
        let news = db.new_chapters_since(manga_id, since);
        (m, news)
    };
    if news.is_empty() {
        return 0;
    }
    let unread_only = state.db().setting("auto_dl_unread_only").as_deref() == Some("1");
    let news: Vec<db::Chapter> = news.into_iter().filter(|c| !(unread_only && c.read)).collect();
    queue_chapter_rows(state, &m, news).unwrap_or(0)
}

/// Reports read progress to every tracker linked for a series. Never lowers the
/// remote count (read first, push only when strictly higher).
pub fn push_tracker_progress(state: &Arc<AppState>, manga_id: i64) {
    use tauri::Emitter;
    // Hidden series never report to trackers: reading progress inside the
    // locked section stays inside it.
    {
        let db = state.db();
        if db.manga(manga_id).map(|m| m.hidden).unwrap_or(false) {
            return;
        }
    }
    let (local, links) = {
        let db = state.db();
        let local = db.read_chapter_count(manga_id);
        let mut v = vec![];
        for (svc, _) in crate::trackers::services() {
            if let (Some(token), Some((remote_id, _))) = (db.tracker_token(svc), db.tracker_link(manga_id, svc)) {
                v.push((svc.to_string(), token, remote_id));
            }
        }
        (local, v)
    };
    for (svc, token, remote_id) in links {
        let app = state.app.clone();
        std::thread::spawn(move || {
            let r = crate::trackers::read_progress(&svc, &token, &remote_id).and_then(|cur| {
                if local > cur.chapters_read {
                    crate::trackers::push_progress(&svc, &token, &remote_id, local, "")?;
                    crate::trackers::read_progress(&svc, &token, &remote_id)
                } else {
                    Ok(cur)
                }
            });
            match r {
                Ok(p) => {
                    let _ = app.emit(
                        "tracker-pushed",
                        serde_json::json!({ "service": svc, "mangaId": manga_id, "chaptersRead": p.chapters_read }),
                    );
                }
                Err(e) => {
                    let _ = app.emit(
                        "tracker-pushed",
                        serde_json::json!({ "service": svc, "mangaId": manga_id, "error": e.to_string() }),
                    );
                }
            }
        });
    }
}

/// Reconciles the managed server's extension repositories on startup:
/// re-adds repositories the user installed by hand that are missing
/// (server-data reset, fresh server install). TachiPi adds NO repository
/// by default — a fresh install has no stores until the user adds one
/// in Settings → Extension servers, and removing one there sticks.
/// Best effort: failures surface via the next status poll.
pub fn reconcile_user_stores(state: &AppState) {
    if !state.manage_server.load(AO::SeqCst) {
        return;
    }
    let base = state.base();
    let user_added = state.db().user_stores();
    let present = match suwayomi::list_stores(&base) {
        Ok(v) => v,
        Err(_) => return,
    };
    for url in suwayomi::stores_to_add(&user_added, &present) {
        let _ = suwayomi::add_store(&base, &url);
    }
    migrate_anime_extensions(state, &base);
}

/// One-time (idempotent) migration of pre-fork anime installs to the fork:
/// installs made before the anime-host server existed live only as local
/// `anime_extensions` rows, so the fork has no stores/sources for them and
/// every anime click fails with "source not found". When an anime-capable
/// fork answers: mirror every *enabled* anime repo into its stores, trigger
/// a store fetch, then install any locally-known package the server reports
/// no sources for. Packages whose recorded version is not lib 14 or 16 are
/// skipped (the fork only hosts lib-14/lib-16 APKs).
/// Best effort throughout — failures are retried on the next launch and
/// never block startup.
fn migrate_anime_extensions(state: &AppState, base: &str) {
    if !state.server_ready() || !Aniyomi::host_available(base) {
        return;
    }
    let local: Vec<(String, String, String)> = {
        let db = state.db();
        db.anime_extensions()
            .into_iter()
            .map(|(pkg, _n, _l, ver, _c, _a, _ns, _r, _s)| (pkg, ver, String::new()))
            .collect()
    };
    let server_pkgs: HashSet<String> = Aniyomi::list_server_sources(base)
        .map(|v| v.into_iter().map(|s| s.ext_pkg).filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    // Reverse leg: packages the server already hosts but this build has no
    // local cache row for (server data survived an app-data reset, or the
    // rows were removed while the server kept the installs). Record them
    // through the normal install path (idempotent on the fork) so Browse,
    // offline listing, and uninstall all see a consistent state.
    let local_pkgs: HashSet<&str> = local.iter().map(|(p, _, _)| p.as_str()).collect();
    for pkg in server_pkgs.iter().filter(|p| !local_pkgs.contains(p.as_str())) {
        let _ = crate::commands::anime_install_extension_blocking(state, pkg);
    }
    let missing: Vec<String> = local
        .iter()
        .filter(|(pkg, ver, _)| !server_pkgs.contains(pkg) && anime_lib_is_supported(ver))
        .map(|(pkg, _, _)| pkg.clone())
        .collect();
    if missing.is_empty() {
        return;
    }
    // Mirror enabled anime repos, then refresh the fork's store indexes so
    // the packages exist server-side before installing them.
    let enabled_repos: Vec<String> = state
        .db()
        .anime_repositories()
        .into_iter()
        .filter(|(_, e)| *e)
        .map(|(u, _)| u)
        .collect();
    for url in &enabled_repos {
        let _ = suwayomi::add_store(base, url);
    }
    let _ = crate::source::suwayomi::gql(base, "mutation { fetchExtensions(input: {}) { extensions { pkgName } } }", serde_json::json!({}));
    for pkg in &missing {
        let _ = suwayomi::extension_action(base, pkg, "install", None);
    }
}

/// Does this recorded extension version target extensions-lib 14 or 16 (the
/// generations the anime-host fork installs)? Index versions look like
/// "16.10"/"14.15"; other generations are rejected server-side, so skip
/// them quietly here.
fn anime_lib_is_supported(version: &str) -> bool {
    let v = version.trim();
    let gen = v.split('.').next().unwrap_or("");
    gen == "14" || gen == "16"
}

// ---------- server watcher ----------

impl AppState {
    /// Polls the managed Suwayomi status and pushes changes to the frontend.
    /// `Installing` completion auto-starts the server (same as the egui build).
    pub fn spawn_server_watcher(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let mut last = st.srv.status();
            let mut reconciled_once = false;
            let mut last_install_emit = std::time::Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                st.srv.check();
                let cur = st.srv.status();
                let manage = st.manage_server.load(AO::SeqCst);
                if manage && matches!(last, SrvStatus::Installing { .. }) && cur == SrvStatus::Stopped {
                    st.srv.start();
                }
                // Installing emits every 500ms drove a full view re-render on
                // every tick (the visible "page refreshing" while Suwayomi
                // downloaded). Throttle progress ticks to ~1s and emit
                // immediately on real state changes.
                let state_changed = cur != last;
                // On a fresh transition to Running, reconcile extension
                // repositories: ensure the default Keiyoushi store is present,
                // and re-add any user-added repository missing from the server
                // so installed repositories persist across restarts/resets.
                // Also reconcile on the FIRST observation of Running (watcher
                // starts after the server may already be up — e.g. users whose
                // default Keiyoushi store was stripped by older builds must
                // get it back on upgrade, not just on a later restart).
                if (state_changed && cur == SrvStatus::Running) || (last == cur && cur == SrvStatus::Running && !reconciled_once) {
                    reconciled_once = true;
                    reconcile_user_stores(&st);
                }
                let progress_tick = matches!(cur, SrvStatus::Installing { .. } | SrvStatus::Starting)
                    && last_install_emit.elapsed() >= std::time::Duration::from_millis(1000);
                if state_changed || progress_tick {
                    use tauri::Emitter;
                    let dto = crate::models::ServerDto::from_manager(&st.srv, manage);
                    let _ = st.app.emit("server-changed", serde_json::to_value(&dto).unwrap_or(serde_json::Value::Null));
                    last_install_emit = std::time::Instant::now();
                }
                last = cur;
            }
        });
    }
}

// ---------- ln-host watcher ----------

impl AppState {
    /// Polls the LN sidecar like the server watcher: emits `lnserver-changed`
    /// (throttled while installing), auto-starts after a fresh install.
    pub fn spawn_ln_watcher(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let mut last = st.ln_srv.status();
            let mut last_emit = std::time::Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                st.ln_srv.check();
                let cur = st.ln_srv.status();
                if matches!(last, LnStatus::Installing { .. }) && cur == LnStatus::Stopped {
                    st.ln_srv.start();
                }
                let state_changed = cur != last;
                let progress_tick = matches!(cur, LnStatus::Installing { .. } | LnStatus::Starting) && last_emit.elapsed() >= std::time::Duration::from_millis(1000);
                if state_changed || progress_tick {
                    use tauri::Emitter;
                    let dto = crate::models::LnServerDto::from_manager(&st.ln_srv);
                    let _ = st.app.emit("lnserver-changed", serde_json::to_value(&dto).unwrap_or(serde_json::Value::Null));
                    last_emit = std::time::Instant::now();
                }
                last = cur;
            }
        });
    }
}

// ---------- player watcher ----------

impl AppState {
    /// Polls the anime player install status: emits `player-changed`.
    pub fn spawn_player_watcher(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let mut last = st.player.status();
            let mut last_emit = std::time::Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let cur = st.player.status();
                let state_changed = cur != last;
                let progress_tick = matches!(cur, PlayerStatus::Installing { .. }) && last_emit.elapsed() >= std::time::Duration::from_millis(1000);
                if state_changed || progress_tick {
                    use tauri::Emitter;
                    let dto = crate::models::PlayerDto::from_manager(&st.player);
                    let _ = st.app.emit("player-changed", serde_json::to_value(&dto).unwrap_or(serde_json::Value::Null));
                    last_emit = std::time::Instant::now();
                }
                last = cur;
            }
        });
    }
}

// ---------- sync watcher ----------

impl AppState {
    /// Polls the managed sync engine like the server watcher: emits
    /// `sync-changed` (throttled while installing), auto-starts after a
    /// fresh install when sync is enabled.
    pub fn spawn_sync_watcher(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let mut last = st.sync_m.status();
            let mut last_emit = std::time::Instant::now();
            let mut last_cycle = std::time::Instant::now() - std::time::Duration::from_secs(60);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                st.sync_m.check();
                let cur = st.sync_m.status();
                let enabled = st.sync_enabled.load(AO::SeqCst);
                if enabled && matches!(last, SyncStatus::Installing { .. }) && cur == SyncStatus::Stopped {
                    st.sync_m.start();
                }
                // Metadata merge cycle (throttled): import the synced doc,
                // merge last-write-wins, re-export our scoped view.
                let mut merged = false;
                // File-only cycle: also runs while the engine is down/failed
                // (e.g. GUI port taken by a user-run Syncthing), so the
                // document exists and stays current either way.
                if enabled && last_cycle.elapsed() >= std::time::Duration::from_secs(2) {
                    last_cycle = std::time::Instant::now();
                    let (scope, dl_root) = {
                        let db = st.db();
                        (sync_scope(&db), PathBuf::from(st.dl_dir()))
                    };
                    let names = st.source_dir_names_map();
                    let src_name = |sid: &str| -> String { names.get(sid).cloned().unwrap_or_else(|| sid.to_string()) };
                    let db = st.db();
                    match st.sync_m.sync_cycle(&db, &scope, &dl_root, src_name) {
                        Ok(changed) => merged = changed,
                        Err(_) => {}
                    }
                    if merged {
                        use tauri::Emitter;
                        let _ = st.app.emit("sync-merged", serde_json::json!({ "ok": true }));
                    }
                }
                let state_changed = cur != last;
                let progress_tick = matches!(cur, SyncStatus::Installing { .. } | SyncStatus::Starting)
                    && last_emit.elapsed() >= std::time::Duration::from_millis(1000);
                if state_changed || progress_tick {
                    use tauri::Emitter;
                    let dto = crate::models::SyncDto::from_manager(&st.sync_m, enabled, &sync_scope_view(&st));
                    let _ = st.app.emit("sync-changed", serde_json::to_value(&dto).unwrap_or(serde_json::Value::Null));
                    last_emit = std::time::Instant::now();
                }
                last = cur;
            }
        });
    }
}

// ---------- loopback image server ----------

impl AppState {
    /// Serves covers/pages on an ephemeral loopback port so the webview can
    /// load them with plain <img src="http://127.0.0.1:<port>/img/<encoded>">.
    /// Std-only HTTP/1.1; binds 127.0.0.1:0 (OS-assigned port).
    pub fn spawn_image_server(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let listener = match std::net::TcpListener::bind("127.0.0.1:0") {
                Ok(l) => l,
                Err(_) => return,
            };
            let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
            if port == 0 {
                return;
            }
            *st.image_base.lock().unwrap() = format!("http://127.0.0.1:{port}");
            // Fixed worker pool instead of a thread per connection: a
            // library scroll bursts hundreds of cover requests, and
            // thread spawn + stack churn dominated those tiny responses.
            let (tx, rx) = std::sync::mpsc::sync_channel::<std::net::TcpStream>(64);
            let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
            for _ in 0..8 {
                let rx = rx.clone();
                let st2 = st.clone();
                std::thread::spawn(move || loop {
                    let stream = {
                        let guard = rx.lock().unwrap();
                        match guard.recv() {
                            Ok(s) => s,
                            Err(_) => return,
                        }
                    };
                    let mut s = stream;
                    handle_image_request(&mut s, &st2);
                });
            }
            for stream in listener.incoming() {
                let Ok(s) = stream else { continue };
                if tx.send(s).is_err() {
                    break;
                }
            }
        });
    }

    pub fn image_base(&self) -> String {
        self.image_base.lock().unwrap().clone()
    }
}

fn handle_image_request(s: &mut std::net::TcpStream, state: &Arc<AppState>) {
    use std::io::{Read, Write};
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(30)));
    let mut buf = vec![0u8; 8192];
    let n = match s.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        respond(s, 400, "text/plain", b"bad request");
        return;
    }
    if method != "GET" && method != "HEAD" {
        respond(s, 405, "text/plain", b"method not allowed");
        return;
    }
    // target is the raw request-target, e.g. /img/http%3A%2F%2F...
    let path = target.split('?').next().unwrap_or(target);
    let Some(encoded) = path.strip_prefix("/img/") else {
        respond(s, 404, "text/plain", b"not found");
        return;
    };
    match crate::commands::serve_image_path(encoded, Some(state.as_ref())) {
        Ok((bytes, mime)) => {
            let head_out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: public, max-age=86400\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = s.write_all(head_out.as_bytes());
            if method == "GET" {
                let _ = s.write_all(&bytes);
            }
            let _ = s.flush();
        }
        Err(e) => respond(s, 404, "text/plain", e.as_bytes()),
    }
}

fn respond(s: &mut std::net::TcpStream, code: u16, mime: &str, body: &[u8]) {
    use std::io::Write;
    let reason = match code {
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
    let _ = s.flush();
}


