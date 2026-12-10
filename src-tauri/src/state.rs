//! App state + the chapter-download engine. Long-running work runs on
//! blocking threads; progress reaches the frontend as Tauri events
//! (`downloads-changed`, `import-progress`, `server-changed`).

use crate::db::{self, Db};
use crate::downloads::{self, Progress};
use crate::server::{ServerManager, Status as SrvStatus};
use crate::source::{mangadex::MangaDex, suwayomi::{self, Suwayomi}, Source, SourceInfo};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AO};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

pub struct DlJob {
    pub id: u64,
    pub chapter_id: i64,
    pub manga_title: String,
    pub chapter_name: String,
    pub src: Arc<dyn Source>,
    pub mkey: String,
    pub ckey: String,
    pub mdir: PathBuf,
    pub dirname: String,
    pub cbz: bool,
    pub prog: Arc<Progress>,
    pub state: String, // queued | running | failed
    pub error: String,
}

pub struct AppState {
    pub dbtx: Arc<Mutex<Db>>,
    pub srv: ServerManager,
    pub sources: Mutex<Vec<SourceInfo>>,
    pub dl_dir: Mutex<String>,
    pub server_url: Mutex<String>,
    pub manage_server: AtomicBool,
    pub dl_queue: Mutex<Vec<DlJob>>,
    pub dl_paused: AtomicBool,
    pub dl_next_id: AtomicU64,
    pub hidden_unlocked: AtomicBool,
    pub app: AppHandle,
    /// Base URL (`http://127.0.0.1:<port>`) of the app's own loopback image
    /// server. Empty until it starts. WebView2 doesn't reliably deliver
    /// custom-scheme (`tachipi://`) <img> requests to the Rust handler, so
    /// covers/pages are served over plain loopback HTTP instead.
    pub image_base: Mutex<String>,
}

pub fn default_downloads_dir() -> PathBuf {
    let mut candidates: Vec<PathBuf> = vec![];
    if let Some(d) = dirs::document_dir() {
        candidates.push(d.join("TachiyomiJ2K").join("downloads"));
    }
    if let Ok(od) = std::env::var("OneDrive") {
        candidates.push(PathBuf::from(od).join("Documents").join("TachiyomiJ2K").join("downloads"));
    }
    if let Some(h) = dirs::home_dir() {
        candidates.push(h.join("OneDrive").join("Documents").join("TachiyomiJ2K").join("downloads"));
    }
    for c in &candidates {
        if downloads::scan_downloaded_series(c).iter().any(|s| s.chapters > 0) {
            return c.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_else(|| PathBuf::from(".").join("TachiyomiJ2K").join("downloads"))
}

impl AppState {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let db = Db::open().expect("open database");
        let server_url = db.setting("server").unwrap_or_else(|| "http://127.0.0.1:4567".into());
        let dl_dir = db.setting("dl_dir").unwrap_or_else(|| default_downloads_dir().to_string_lossy().to_string());
        let manage = db.setting("manage_server").as_deref() != Some("0");
        let srv = ServerManager::new();
        let state = Arc::new(Self {
            dbtx: Arc::new(Mutex::new(db)),
            srv,
            sources: Mutex::new(Vec::new()),
            dl_dir: Mutex::new(dl_dir),
            server_url: Mutex::new(server_url),
            manage_server: AtomicBool::new(manage),
            dl_queue: Mutex::new(Vec::new()),
            dl_paused: AtomicBool::new(false),
            dl_next_id: AtomicU64::new(0),
            hidden_unlocked: AtomicBool::new(false),
            app,
            image_base: Mutex::new(String::new()),
        });
        state.spawn_image_server();
        // one-shot installer setup request (same contract as the egui build)
        if manage && !state.srv.installed() {
            if let Some(key) = state.srv.installer_setup_request() {
                let already = {
                    let db = state.dbtx.lock().unwrap();
                    db.setting("installer_suwayomi_key").as_deref() == Some(key.as_str())
                };
                if !already {
                    state.dbtx.lock().unwrap().set_setting("installer_suwayomi_key", &key);
                    state.srv.install();
                }
                state.srv.clear_installer_setup_requests();
            }
        }
        if manage && state.srv.installed() {
            state.srv.start();
        }
        state.spawn_server_watcher();
        state
    }

    pub fn db(&self) -> std::sync::MutexGuard<'_, Db> {
        self.dbtx.lock().unwrap()
    }

    pub fn dl_dir(&self) -> String {
        self.dl_dir.lock().unwrap().clone()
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

    pub fn source(&self, id: &str) -> Option<Arc<dyn Source>> {
        make_source(id, &self.base())
    }

    pub fn builtin_sources() -> Vec<SourceInfo> {
        vec![SourceInfo { id: "mangadex".into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false }]
    }

    pub fn load_sources_blocking(&self) -> Vec<SourceInfo> {
        let mut v = Self::builtin_sources();
        if self.server_ready() {
            if let Ok(s) = suwayomi::list_sources(&self.base()) {
                v.extend(s);
            }
        }
        self.db().save_sources(&v);
        *self.sources.lock().unwrap() = v.clone();
        v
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
        live.or_else(|| self.db().source_info(id).map(|(name, lang)| SourceInfo { id: id.into(), name, lang, latest: true, nsfw: false }))
            .or_else(|| {
                if id == "mangadex" {
                    Some(SourceInfo { id: id.into(), name: "MangaDex".into(), lang: "en".into(), latest: true, nsfw: false })
                } else {
                    None
                }
            })
    }

    pub fn source_display_name_with(&self, db: &Db, id: &str) -> String {
        let live = self.sources.lock().unwrap().clone();
        resolve_source_name(&live, db, id)
    }

    pub fn source_dir_name(&self, id: &str) -> Option<String> {
        if id == "mangadex" {
            return Some("MangaDex (EN)".into());
        }
        let s = self.source_info(id)?;
        Some(format!("{} ({})", s.name, s.lang.to_uppercase()))
    }

    pub fn manga_dl_dir(&self, m: &db::Manga) -> Option<PathBuf> {
        Some(downloads::manga_dir(&PathBuf::from(&self.dl_dir()), &self.source_dir_name(&m.source)?, &m.title))
    }

    pub fn chapter_path(&self, m: &db::Manga, ch: &db::Chapter) -> Option<PathBuf> {
        downloads::find_chapter(&self.manga_dl_dir(m)?, &ch.scanlator, &ch.name)
    }

    pub fn downloaded_ids(&self, manga_id: i64) -> HashSet<i64> {
        let (m, chs) = {
            let db = self.db();
            let Some(m) = db.manga(manga_id) else { return HashSet::new() };
            let chs = db.chapters(manga_id);
            (m, chs)
        };
        // manga_dl_dir may lock the db again (via source_info) — never while held.
        let Some(dir) = self.manga_dl_dir(&m) else { return HashSet::new() };
        let list: Vec<(i64, String, String)> = chs.iter().map(|c| (c.id, c.scanlator.clone(), c.name.clone())).collect();
        downloads::downloaded_set(&dir, &list)
    }
}

/// Queue snapshot for `get_downloads` (mirrors the `downloads-changed` payload).
pub fn snapshot_jobs(state: &AppState) -> Vec<serde_json::Value> {
    let q = state.dl_queue.lock().unwrap();
    q.iter()
        .map(|j| {
            let (done, total) = (j.prog.done.load(AO::SeqCst), j.prog.total.load(AO::SeqCst));
            serde_json::json!({
                "id": j.id,
                "chapterId": j.chapter_id,
                "mangaTitle": j.manga_title,
                "chapterName": j.chapter_name,
                "state": j.state,
                "error": j.error,
                "done": done,
                "total": total,
                "frac": if total == 0 { 0.0 } else { done as f64 / total as f64 },
                "paused": state.dl_paused.load(AO::SeqCst),
            })
        })
        .collect()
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

pub fn make_source(id: &str, base: &str) -> Option<Arc<dyn Source>> {
    if id == "mangadex" {
        return Some(Arc::new(MangaDex));
    }
    id.strip_prefix("tachidesk:").map(|sid| Arc::new(Suwayomi::new(base, sid)) as Arc<dyn Source>)
}

pub fn emit_jobs(app: &AppHandle, state: &AppState) {
    use tauri::Emitter;
    let q = state.dl_queue.lock().unwrap();
    let jobs: Vec<serde_json::Value> = q
        .iter()
        .map(|j| {
            let (done, total) = (j.prog.done.load(AO::SeqCst), j.prog.total.load(AO::SeqCst));
            serde_json::json!({
                "id": j.id,
                "chapterId": j.chapter_id,
                "mangaTitle": j.manga_title,
                "chapterName": j.chapter_name,
                "state": j.state,
                "error": j.error,
                "done": done,
                "total": total,
                "frac": if total == 0 { 0.0 } else { done as f64 / total as f64 },
                "paused": state.dl_paused.load(AO::SeqCst),
            })
        })
        .collect();
    let _ = app.emit("downloads-changed", jobs);
}


// ---------- downloads engine ----------

pub fn pump_downloads(state: Arc<AppState>) {
    if state.dl_paused.load(AO::SeqCst) {
        return;
    }
    let job = {
        let mut q = state.dl_queue.lock().unwrap();
        let Some(j) = q.iter_mut().find(|j| j.state == "queued") else { return };
        j.state = "running".into();
        (j.id, j.src.clone(), j.mkey.clone(), j.ckey.clone(), j.mdir.clone(), j.dirname.clone(), j.cbz, j.prog.clone())
    };
    let (id, src, mk, ck, dir, name, cbz, prog) = job;
    // progress ticker: push snapshots while this job runs
    {
        let st = state.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let still_running = {
                let q = st.dl_queue.lock().unwrap();
                q.iter().any(|j| j.id == id && j.state == "running")
            };
            if !still_running {
                break;
            }
            emit_jobs(&st.app, &st);
        });
    }
    let st = state.clone();
    std::thread::spawn(move || {
        let r = downloads::download_chapter(&*src, &mk, &ck, &dir, &name, cbz, &prog);
        finish_download(&st, id, r);
    });
    emit_jobs(&state.app, &state);
}

pub fn finish_download(state: &Arc<AppState>, id: u64, r: anyhow::Result<()>) {
    {
        let mut q = state.dl_queue.lock().unwrap();
        if let Some(pos) = q.iter().position(|j| j.id == id) {
            let cancelled = q[pos].prog.cancel.load(AO::SeqCst);
            match r {
                Ok(()) => {
                    q.remove(pos);
                }
                Err(_) if cancelled && state.dl_paused.load(AO::SeqCst) => {
                    q[pos].prog = Arc::new(Progress::default());
                    q[pos].state = "queued".into();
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

/// Reconciles the managed server's extension repositories with the user's own
/// choices (`user_stores` table): removes a stock-seeded Keiyoushi store the
/// user never added, and re-adds repositories the user installed by hand that
/// are missing (server-data reset, fresh server install). Never suggests or
/// auto-adds anything — Keiyoushi included — on its own initiative. Best
/// effort: failures are logged by the caller via the next status poll.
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
    for url in suwayomi::stores_to_remove(&present, &user_added) {
        let _ = suwayomi::remove_store(&base, &url);
    }
    for url in suwayomi::stores_to_add(&user_added, &present) {
        let _ = suwayomi::add_store(&base, &url);
    }
}

// ---------- server watcher ----------

impl AppState {
    /// Polls the managed Suwayomi status and pushes changes to the frontend.
    /// `Installing` completion auto-starts the server (same as the egui build).
    pub fn spawn_server_watcher(self: &Arc<Self>) {
        let st = self.clone();
        std::thread::spawn(move || {
            let mut last = st.srv.status();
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
                // repositories: TachiPi ships with none configured, so a
                // stock Keiyoushi store seeded by the server package is
                // removed (unless the user added it by hand), and any
                // user-added repository missing from the server is re-added
                // so an installed repository persists across restarts/resets.
                if state_changed && cur == SrvStatus::Running {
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
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let st2 = st.clone();
                std::thread::spawn(move || handle_image_request(&mut s, &st2));
            }
        });
    }

    pub fn image_base(&self) -> String {
        self.image_base.lock().unwrap().clone()
    }
}

fn handle_image_request(s: &mut std::net::TcpStream, _state: &Arc<AppState>) {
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
    match crate::commands::serve_image_path(encoded) {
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


