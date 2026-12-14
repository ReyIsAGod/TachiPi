//! Managed Syncthing component: downloads a pinned Syncthing release (the
//! same "sync thing" the README used to tell users to run by hand), keeps its
//! identity/config under `<app data>/TachiPi/syncthing-home`, runs it hidden
//! in the background bound to loopback, and stops it when the app closes —
//! exactly like the Suwayomi server manager (`server.rs`).
//!
//! Syncthing is MPL-2.0, the same license as TachiPi, so it can be combined
//! freely; the binary itself is downloaded on first enable (like Suwayomi),
//! not baked into the installer. One folder (`tachipi-downloads`) is kept in
//! sync with the chapter downloads folder, so Android (Syncthing app) and
//! this PC converge on the TachiyomiJ2K layout without manual plumbing. The
//! GUI/API listens on 127.0.0.1 only, authenticated by the API key Syncthing
//! generates into its own config.xml.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The Syncthing release this app was built and tested against.
pub const VERSION: &str = "v2.2.0";
/// Loopback GUI/API port. Deliberately NOT Syncthing's default 8384 (which
/// a user-run Syncthing/SyncTrayzor on the same machine already owns); the
/// listen/discovery ports for sync itself are unaffected. A collision here
/// still surfaces as a failed start with the log tail.
pub const GUI_PORT: u16 = 8385;
pub const FOLDER_ID: &str = "tachipi-downloads";
pub const META_FOLDER_ID: &str = "tachipi-sync";
/// Marker dropped by the optional installer component ("Enable built-in
/// device sync on first launch"); contents are a one-shot request key.
pub const INSTALLER_FLAG: &str = "setup-syncthing.flag";
pub const FOLDER_LABEL: &str = "TachiPi downloads";

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Stopped,
    Starting,
    Running,
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct SyncInfo {
    pub device_id: String,
    pub devices: Vec<SyncDeviceInfo>,
    pub folder_state: String,
}

#[derive(Clone, Debug, Default)]
pub struct SyncDeviceInfo {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub on_folder: bool,
    pub on_files: bool,
}

pub struct SyncManager {
    status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    stop_requested: Arc<AtomicBool>,
    root: PathBuf,
    folder_path: Arc<Mutex<PathBuf>>,
    remotes: Arc<Mutex<Vec<String>>>,
    device_name: Arc<Mutex<String>>,
    share_files: Arc<AtomicBool>,
    /// Last on-disk document hash seen by the merge loop + last write time,
    /// so an unchanged file never triggers a re-merge/re-export churn.
    doc_hash: Arc<Mutex<String>>,
    doc_last_write: Arc<Mutex<Option<Instant>>>,
    /// QR SVG cache keyed by device id.
    qr_cache: Arc<Mutex<(String, String)>>,
}

fn set(status: &Arc<Mutex<Status>>, s: Status) {
    *status.lock().unwrap() = s;
}

/// Release asset file name for a platform, e.g. `syncthing-windows-amd64-v2.2.0.zip`.
pub fn asset_name(os: &str, arch: &str) -> Option<String> {
    let (platform, ext) = match (os, arch) {
        ("windows", "x86_64") => ("windows-amd64", "zip"),
        ("windows", "aarch64") => ("windows-arm64", "zip"),
        ("linux", "x86_64") => ("linux-amd64", "tar.gz"),
        ("linux", "aarch64") => ("linux-arm64", "tar.gz"),
        ("macos", "x86_64") => ("macos-amd64", "zip"),
        ("macos", "aarch64") => ("macos-arm64", "zip"),
        _ => return None,
    };
    Some(format!("syncthing-{platform}-{VERSION}.{ext}"))
}

/// Pinned SHA-256 of each `asset_name` archive, from the official signed
/// `sha256sum.txt.asc` of [`VERSION`] — the same verify-before-unpack
/// contract the Suwayomi/LN installers already had. A
/// `TACHIPI_SYNCTHING_URL` override skips the pin (dev builds differ).
fn asset_sha256(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("b1d231de3656f3f0160f0cac88c6652da8e568827971a7b418b2c07de3184315"),
        ("windows", "aarch64") => Some("d33583e0184a0fbbd0756985f8c521fb488c0a3edacebc0b54ae1e9d0a3e7647"),
        ("linux", "x86_64") => Some("7482a95771c7ac7adf1b59dd1c471ca11ab54387c35557a209d09a7b363dcda4"),
        ("linux", "aarch64") => Some("b318c3e4952685cc339587a5039a704e5f6c74fe39dd734b5623306f83ae4a36"),
        ("macos", "x86_64") => Some("dbeed9ad6030fa4c1fbc8dd4871dd212711846346193e3ba8ff639575f60962f"),
        ("macos", "aarch64") => Some("03b1a6e64ee32d953d3f4739e6e5134eb8ad6595045a55c1961427e47f3b73c4"),
        _ => None,
    }
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "syncthing.exe" } else { "syncthing" }
}

fn rest_error(resp: reqwest::blocking::Response) -> String {
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| body.trim().to_string());
    if msg.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {msg}") }
}
impl SyncManager {
    pub fn new() -> Self {
        let root = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        Self::with_root(root)
    }

    pub fn with_root(root: PathBuf) -> Self {
        let m = Self {
            status: Arc::new(Mutex::new(Status::NotInstalled)),
            child: Arc::new(Mutex::new(None)),
            stop_requested: Arc::new(AtomicBool::new(false)),
            root,
            folder_path: Arc::new(Mutex::new(PathBuf::new())),
            remotes: Arc::new(Mutex::new(Vec::new())),
            device_name: Arc::new(Mutex::new(String::new())),
            share_files: Arc::new(AtomicBool::new(false)),
            doc_hash: Arc::new(Mutex::new(String::new())),
            doc_last_write: Arc::new(Mutex::new(None)),
            qr_cache: Arc::new(Mutex::new((String::new(), String::new()))),
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Stopped;
        }
        m
    }

    /// Folder/remote/name settings, seeded from the settings store at boot.
    pub fn configure(&self, folder: PathBuf, remotes: Vec<String>, device_name: String) {
        *self.folder_path.lock().unwrap() = folder;
        *self.remotes.lock().unwrap() = remotes;
        *self.device_name.lock().unwrap() = device_name;
    }

    pub fn set_share_files(&self, on: bool) {
        self.share_files.store(on, Ordering::SeqCst);
    }
    pub fn share_files(&self) -> bool {
        self.share_files.load(Ordering::SeqCst)
    }
    /// Folder where the metadata document lives (its own Syncthing folder,
    /// shared with paired devices; never the downloads folder).
    pub fn meta_dir(&self) -> PathBuf {
        self.root.join("sync-meta")
    }
    /// Scannable QR (SVG) encoding this device's ID, for Android pairing.
    pub fn device_qr_svg(&self) -> String {
        let id = self.device_id();
        if id.is_empty() {
            return String::new();
        }
        let mut cache = self.qr_cache.lock().unwrap();
        if cache.0 != id {
            cache.1 = crate::syncdoc::device_qr_svg(&id);
            cache.0 = id;
        }
        cache.1.clone()
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{GUI_PORT}")
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("syncthing-bin")
    }
    pub fn home_dir(&self) -> PathBuf {
        self.root.join("syncthing-home")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("syncthing.log")
    }
    pub fn folder_path(&self) -> PathBuf {
        self.folder_path.lock().unwrap().clone()
    }
    pub fn remotes(&self) -> Vec<String> {
        self.remotes.lock().unwrap().clone()
    }
    pub fn device_name(&self) -> String {
        self.device_name.lock().unwrap().clone()
    }
    pub fn exe_path(&self) -> Option<PathBuf> {
        find_exe(&self.install_dir())
    }
    pub fn installed(&self) -> bool {
        self.exe_path().is_some()
    }
    fn config_path(&self) -> PathBuf {
        self.home_dir().join("config.xml")
    }
    fn api_key(&self) -> Option<String> {
        fs::read_to_string(self.config_path()).ok().and_then(|x| parse_api_key(&x))
    }
    /// This device's Syncthing ID from config.xml (works while stopped too).
    pub fn device_id(&self) -> String {
        fs::read_to_string(self.config_path()).ok().and_then(|x| parse_first_device_id(&x)).unwrap_or_default()
    }
    fn client(&self) -> &'static reqwest::blocking::Client {
        static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
        C.get_or_init(|| reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().expect("http client"))
    }
    fn authed(&self, c: &reqwest::blocking::Client, method: reqwest::Method, path: &str) -> reqwest::blocking::RequestBuilder {
        let mut b = c.request(method, format!("{}{path}", self.base_url()));
        if let Some(k) = self.api_key() {
            b = b.header("X-API-Key", k);
        }
        b
    }
    /// Something answering the Syncthing REST API (with our key) is listening.
    pub fn is_up(&self) -> bool {
        let c = self.client();
        self.authed(c, reqwest::Method::GET, "/rest/system/status")
            .send()
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }
    /// The installer's one-shot setup request key, if any marker is present
    /// (per-user path first; system-wide paths best-effort).
    pub fn installer_setup_request(&self) -> Option<String> {
        self.installer_flag_candidates()
            .into_iter()
            .find_map(|p| fs::read_to_string(p).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Best-effort removal of every installer marker (system ones may be
    /// read-only; the consumed key in settings prevents repeats).
    pub fn clear_installer_setup_requests(&self) {
        for p in self.installer_flag_candidates() {
            let _ = fs::remove_file(p);
        }
    }

    fn installer_flag_candidates(&self) -> Vec<PathBuf> {
        #[allow(unused_mut)]
        let mut v = vec![self.root.join(INSTALLER_FLAG)];
        #[cfg(target_os = "linux")]
        v.push(PathBuf::from("/etc/tachipi").join(INSTALLER_FLAG));
        #[cfg(target_os = "macos")]
        v.push(PathBuf::from("/Library/Application Support/TachiPi").join(INSTALLER_FLAG));
        // The Windows installer drops the flag under %LOCALAPPDATA% (not
        // the Roaming dir dirs::data_dir() resolves to) — without this
        // candidate the first-launch setup request was never seen there.
        #[cfg(windows)]
        if let Ok(la) = std::env::var("LOCALAPPDATA") {
            if !la.is_empty() {
                v.push(PathBuf::from(la).join("TachiPi").join(INSTALLER_FLAG));
            }
        }
        v
    }

    /// Notices an engine that died on its own.
    pub fn check(&self) {
        let mut slot = self.child.lock().unwrap();
        if let Some(c) = slot.as_mut() {
            if let Ok(Some(code)) = c.try_wait() {
                *slot = None;
                if *self.status.lock().unwrap() == Status::Running {
                    set(&self.status, Status::Failed(format!("The sync engine stopped unexpectedly ({code}). See {}", self.log_path().display())));
                }
            }
        }
    }

    pub fn install(&self) {
        if matches!(self.status(), Status::Installing { .. } | Status::Starting | Status::Running) {
            return;
        }
        set(&self.status, Status::Installing { msg: "Preparing…".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        std::thread::spawn(move || {
            match do_install_sync(&root, &status) {
                Ok(()) => set(&status, Status::Stopped),
                Err(e) => {
                    // do_install_sync swaps only after download+verify+
                    // layout succeed, so a failure leaves any previous
                    // install intact; clean only scratch artifacts.
                    let _ = fs::remove_dir_all(root.join("syncthing-extract-tmp"));
                    let _ = fs::remove_file(root.join("syncthing-download.part"));
                    set(&status, Status::Failed(format!("Install failed: {e}")));
                }
            }
        });
    }

    /// Starts the engine (or attaches to ours already answering on the port).
    /// A config.xml is generated on first start, and the downloads folder +
    /// paired devices are reconciled before every launch.
    pub fn start(&self) {
        if matches!(self.status(), Status::Installing { .. } | Status::Starting | Status::Running) {
            return;
        }
        let Some(exe) = self.exe_path() else {
            set(&self.status, Status::NotInstalled);
            return;
        };
        let folder = self.folder_path();
        let remotes = self.remotes();
        let name = self.device_name();
        let meta = self.meta_dir();
        let share_files = self.share_files();
        self.stop_requested.store(false, Ordering::SeqCst);
        set(&self.status, Status::Starting);
        let (status, child, stop) = (self.status.clone(), self.child.clone(), self.stop_requested.clone());
        let (home, log, base) = (self.home_dir(), self.log_path(), self.base_url());
        std::thread::spawn(move || {
            if let Err(e) = ensure_config(&exe, &home, &meta, &folder, share_files, &remotes, &name) {
                set(&status, Status::Failed(format!("Sync configuration failed: {e}")));
                return;
            }
            if rest_up(&base, &home) {
                set(&status, Status::Running);
                return;
            }
            match spawn_engine(&exe, &home, &log) {
                Err(e) => set(&status, Status::Failed(format!("Could not start the sync engine: {e}"))),
                Ok(c) => {
                    *child.lock().unwrap() = Some(c);
                    let started = Instant::now();
                    loop {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        if rest_up(&base, &home) {
                            set(&status, Status::Running);
                            return;
                        }
                        if let Some(c) = child.lock().unwrap().as_mut() {
                            if let Ok(Some(code)) = c.try_wait() {
                                let tail = log_tail(&log);
                                set(&status, Status::Failed(format!("The sync engine exited ({code}). {tail}")));
                                return;
                            }
                        }
                        if started.elapsed() > Duration::from_secs(90) {
                            set(&status, Status::Failed(format!("The sync engine did not start within 90 seconds. See {}", log.display())));
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        });
    }
    pub fn stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        // Ask nicely first (REST + CLI shutdown flush the index/db); force-kill
        // only if it does not answer by itself.
        if self.is_up() {
            let _ = self.cli(&["cli", "operations", "shutdown"]);
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(250));
                if !self.is_up() {
                    break;
                }
            }
        }
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let s = if self.installed() { Status::Stopped } else { Status::NotInstalled };
        if !matches!(self.status(), Status::Installing { .. }) {
            set(&self.status, s);
        }
    }

    /// Pairs a remote device ID and shares the downloads folder with it.
    /// Works whether the engine is running (REST) or stopped (config.xml).
    pub fn add_remote(&self, id: &str) -> Result<()> {
        let id = validate_device_id(id)?;
        let folder = self.folder_path();
        let meta = self.meta_dir();
        let name = self.device_name();
        let share_files = self.share_files();
        let mut remotes = self.remotes();
        if !remotes.iter().any(|r| r.eq_ignore_ascii_case(&id)) {
            remotes.push(id.clone());
        }
        let exe = self.exe_path().ok_or_else(|| anyhow!("sync engine is not installed yet"))?;
        if self.status() == Status::Running {
            self.rest_add_device(&id)?;
            self.rest_share_folder(&id, META_FOLDER_ID)?;
            if share_files {
                self.rest_share_folder(&id, FOLDER_ID)?;
            }
        } else {
            ensure_config(&exe, &self.home_dir(), &meta, &folder, share_files, &remotes, &name)?;
        }
        *self.remotes.lock().unwrap() = remotes;
        Ok(())
    }

    /// Removes a paired device (and its folder share).
    pub fn remove_remote(&self, id: &str) -> Result<()> {
        let id = id.trim().to_string();
        let folder = self.folder_path();
        let meta = self.meta_dir();
        let name = self.device_name();
        let share_files = self.share_files();
        let remotes: Vec<String> = self.remotes().into_iter().filter(|r| !r.eq_ignore_ascii_case(&id)).collect();
        let exe = self.exe_path().ok_or_else(|| anyhow!("sync engine is not installed yet"))?;
        if self.status() == Status::Running {
            let _ = self.rest_unshare_folder(&id, META_FOLDER_ID);
            let _ = self.rest_unshare_folder(&id, FOLDER_ID);
            let _ = self.rest_delete_device(&id);
        } else {
            ensure_config(&exe, &self.home_dir(), &meta, &folder, share_files, &remotes, &name)?;
        }
        *self.remotes.lock().unwrap() = remotes;
        Ok(())
    }

    /// Live detail for the DTO: device ID, connections, folder state.
    pub fn info(&self) -> SyncInfo {
        let mut info = SyncInfo { device_id: self.device_id(), ..Default::default() };
        let xml = fs::read_to_string(self.config_path()).unwrap_or_default();
        let configured: Vec<(String, String)> = parse_devices(&xml);
        let shared = folder_device_ids(&xml, META_FOLDER_ID);
        // Paired devices stay listed while stopped (from sync_remotes).
        let mut seen: Vec<String> = vec![];
        info.devices = self
            .remotes()
            .into_iter()
            .filter(|id| {
                if seen.iter().any(|s| s.eq_ignore_ascii_case(id)) {
                    false
                } else {
                    seen.push(id.clone());
                    true
                }
            })
            .map(|id| {
                let name = configured
                    .iter()
                    .find(|(cid, _)| cid.eq_ignore_ascii_case(&id))
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default();
                let on_folder = shared.iter().any(|s| s.eq_ignore_ascii_case(&id));
                SyncDeviceInfo { id, name, connected: false, on_folder, on_files: false }
            })
            .collect();
        if self.status() != Status::Running {
            return info;
        }
        let connected: std::collections::HashMap<String, bool> = {
            let c = self.client();
            match self.authed(c, reqwest::Method::GET, "/rest/system/connections").send() {
                Ok(r) if r.status().is_success() => r
                    .json::<serde_json::Value>()
                    .ok()
                    .and_then(|v| v.get("connections").and_then(|x| x.as_object()).cloned())
                    .map(|m| m.iter().map(|(k, c)| (k.clone(), c.get("connected").and_then(|x| x.as_bool()).unwrap_or(false))).collect())
                    .unwrap_or_default(),
                _ => Default::default(),
            }
        };
        for d in info.devices.iter_mut() {
            if let Some(c) = connected.get(&d.id) {
                d.connected = *c;
            }
        }
        // Devices paired another way (e.g. accepted in Syncthing's own GUI)
        // also show up while running.
        for (id, name) in configured {
            if id.eq_ignore_ascii_case(&info.device_id) {
                continue;
            }
            if !info.devices.iter().any(|d| d.id.eq_ignore_ascii_case(&id)) {
                info.devices.push(SyncDeviceInfo {
                    connected: connected.get(&id).copied().unwrap_or(false),
                    on_folder: shared.iter().any(|s| s.eq_ignore_ascii_case(&id)),
                    on_files: folder_device_ids(&xml, FOLDER_ID).iter().any(|s| s.eq_ignore_ascii_case(&id)),
                    id,
                    name,
                });
            }
        }
        {
            let c = self.client();
            if let Ok(r) = self.authed(c, reqwest::Method::GET, &format!("/rest/db/status?folder={META_FOLDER_ID}")).send() {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<serde_json::Value>() {
                        info.folder_state = v.get("state").and_then(|s| s.as_str()).unwrap_or_default().to_string();
                    }
                }
            }
        }
        info
    }

    /// One merge cycle: load the synced document, merge it into the DB,
    /// then re-export our scoped view. Returns true if anything changed.
    pub fn sync_cycle(&self, db: &crate::db::Db, scope: &crate::syncdoc::Scope, dl_root: &Path, source_name: impl Fn(&str) -> String) -> Result<bool> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let meta = self.meta_dir();
        let _ = std::fs::create_dir_all(&meta);
        let path = crate::syncdoc::doc_path(&meta);
        let bytes = std::fs::read(&path).unwrap_or_default();
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let hash = format!("{:x}", hasher.finish());
        let changed = *self.doc_hash.lock().unwrap() != hash;
        let last_write_due = self.doc_last_write.lock().unwrap().map(|t| t.elapsed() > Duration::from_secs(20)).unwrap_or(true);
        if !changed && !last_write_due {
            return Ok(false);
        }
        let mut applied = false;
        let mut prev_ts = 0;
        if let Some(doc) = crate::syncdoc::load_doc(&meta) {
            prev_ts = doc.generated_at;
            let stats = crate::syncdoc::merge_into_db(db, &doc, scope, dl_root, &source_name)?;
            applied = stats.series_added > 0 || stats.chapters_updated > 0 || stats.removed > 0;
        }
        // Export with a STABLE generated_at (the timestamp of the last
        // actual write): re-exports with a fresh wall-clock stamp would
        // differ on every cycle, rewrite the file forever, churn Syncthing,
        // and falsely report "merged" — which used to re-render the visible
        // page every ~20s. Compare bodies ignoring generated_at.
        let export = crate::syncdoc::build_export_at(db, scope, dl_root, &source_name, &self.device_id(), prev_ts);
        let text = serde_json::to_string_pretty(&export).unwrap_or_default();
        let cur: String = std::fs::read_to_string(&path).unwrap_or_default();
        if text != cur {
            let mut fresh = export.clone();
            fresh.generated_at = crate::db::now();
            crate::syncdoc::save_doc(&meta, &fresh)?;
        }
        *self.doc_hash.lock().unwrap() = {
            let b = std::fs::read(&path).unwrap_or_default();
            let mut h = DefaultHasher::new();
            b.hash(&mut h);
            format!("{:x}", h.finish())
        };
        // Stamp EVERY completed cycle, not only writes: otherwise a stable
        // doc (no write) leaves last_write_due true forever and the full
        // merge+export re-runs on every 2s watcher tick indefinitely.
        *self.doc_last_write.lock().unwrap() = Some(Instant::now());
        // Only a remote-side change matters to the UI; our own re-export
        // never re-renders anything.
        Ok(applied)
    }

    /// Writes `.stignore` into the downloads folder restricting the opt-in
    /// chapter-files folder to the in-scope series' folders.
    pub fn write_stignore(&self, db: &crate::db::Db, scope: &crate::syncdoc::Scope, source_name: impl Fn(&str) -> String) {
        let root = self.folder_path();
        if root.as_os_str().is_empty() {
            return;
        }
        let mut keep: Vec<String> = vec![];
        for m in db.all_manga() {
            if scope.includes(&m) {
                let dir = crate::downloads::manga_dir(&root, &source_name(&m.source), &m.title);
                if let Ok(rel) = dir.strip_prefix(&root) {
                    keep.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        keep.sort();
        keep.dedup();
        let _ = std::fs::create_dir_all(&root);
        let _ = std::fs::write(root.join(".stignore"), crate::syncdoc::stignore_content(&keep));
    }

    /// Downloads-folder change: repoint the (opt-in) chapter-files folder.
    pub fn set_folder(&self, folder: &Path) -> Result<()> {
        let folder = folder.to_path_buf();
        *self.folder_path.lock().unwrap() = folder.clone();
        if self.status() != Status::Running {
            return Ok(());
        }
        let exe = self.exe_path().ok_or_else(|| anyhow!("sync engine is not installed yet"))?;
        let remotes = self.remotes();
        let name = self.device_name();
        let meta = self.meta_dir();
        ensure_config(&exe, &self.home_dir(), &meta, &folder, self.share_files(), &remotes, &name)
    }

    /// Turns chapter-file sharing on/off: re-shares (or unshares) the
    /// downloads folder with every paired device.
    pub fn set_share_files_now(&self, on: bool) -> Result<()> {
        self.share_files.store(on, Ordering::SeqCst);
        if self.status() != Status::Running {
            return Ok(());
        }
        for id in self.remotes() {
            if on {
                self.rest_share_folder(&id, FOLDER_ID)?;
            } else {
                let _ = self.rest_unshare_folder(&id, FOLDER_ID);
            }
        }
        Ok(())
    }
    // ---- REST + CLI plumbing ----

    fn cli(&self, args: &[&str]) -> Result<String> {
        let exe = self.exe_path().ok_or_else(|| anyhow!("sync engine is not installed yet"))?;
        let mut cmd = Command::new(&exe);
        cmd.args(["-H"]).arg(self.home_dir()).args(args.iter()).stdin(Stdio::null())
            .stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let out = cmd.output()?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        if out.status.success() {
            Ok(stdout)
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(anyhow!("{}", if err.is_empty() { stdout.trim().to_string() } else { err }))
        }
    }

    fn rest_get(&self, path: &str) -> Result<serde_json::Value> {
        let c = self.client();
        let r = self.authed(c, reqwest::Method::GET, path).send()?;
        if r.status().is_success() {
            Ok(r.json()?)
        } else {
            Err(anyhow!("{}", rest_error(r)))
        }
    }

    fn rest_put(&self, path: &str, body: &serde_json::Value) -> Result<()> {
        let c = self.client();
        let r = self.authed(c, reqwest::Method::PUT, path).json(body).send()?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(anyhow!("{}", rest_error(r)))
        }
    }

    fn rest_delete(&self, path: &str) -> Result<()> {
        let c = self.client();
        let r = self.authed(c, reqwest::Method::DELETE, path).send()?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(anyhow!("{}", rest_error(r)))
        }
    }

    fn rest_add_device(&self, id: &str) -> Result<()> {
        let existing = self.rest_get("/rest/config/devices").unwrap_or(serde_json::json!([]));
        let arr = existing.as_array().cloned().unwrap_or_default();
        if arr.iter().any(|d| d.get("deviceID").and_then(|v| v.as_str()).map(|x| x.eq_ignore_ascii_case(id)).unwrap_or(false)) {
            return Ok(());
        }
        self.rest_put(&format!("/rest/config/devices/{id}"), &serde_json::json!({
            "deviceID": id, "name": "Remote device", "addresses": ["dynamic"],
            "compression": "metadata", "introducer": false, "autoAcceptFolders": false,
        }))
    }

    fn rest_delete_device(&self, id: &str) -> Result<()> {
        self.rest_delete(&format!("/rest/config/devices/{id}"))
    }

    fn rest_share_folder(&self, id: &str, folder_id: &str) -> Result<()> {
        let mut cfg = self.rest_get("/rest/config/folders")?;
        let Some(arr) = cfg.as_array_mut() else { return Err(anyhow!("unexpected folder config")) };
        let Some(fa) = arr.iter_mut().find(|f| f.get("id").and_then(|v| v.as_str()) == Some(folder_id)) else {
            return Err(anyhow!("{folder_id} folder is not configured yet — start the sync engine first"));
        };
        if let Some(devs) = fa.get_mut("devices").and_then(|d| d.as_array_mut()) {
            if !devs.iter().any(|d| d.get("deviceID").and_then(|v| v.as_str()).map(|x| x.eq_ignore_ascii_case(id)).unwrap_or(false)) {
                devs.push(serde_json::json!({ "deviceID": id, "encryptionPassword": "" }));
            }
        }
        self.rest_put(&format!("/rest/config/folders/{folder_id}"), fa)
    }

    fn rest_unshare_folder(&self, id: &str, folder_id: &str) -> Result<()> {
        let cfg = self.rest_get("/rest/config/folders").unwrap_or(serde_json::json!([]));
        let Some(arr) = cfg.as_array() else { return Ok(()) };
        let Some(fa) = arr.iter().find(|f| f.get("id").and_then(|v| v.as_str()) == Some(folder_id)) else { return Ok(()) };
        let mut devices: Vec<serde_json::Value> = fa
            .get("devices")
            .and_then(|d| d.as_array())
            .map(|a| a.iter().filter(|d| !d.get("deviceID").and_then(|v| v.as_str()).map(|x| x.eq_ignore_ascii_case(id)).unwrap_or(false)).cloned().collect())
            .unwrap_or_default();
        let self_id = self.device_id();
        let keep: Vec<serde_json::Value> = devices
            .drain(..)
            .filter(|d| !d.get("deviceID").and_then(|v| v.as_str()).map(|x| x.eq_ignore_ascii_case(&self_id)).unwrap_or(false))
            .collect();
        let mut keep = keep;
        if !keep.iter().any(|d| d.get("deviceID").and_then(|v| v.as_str()).map(|x| x.eq_ignore_ascii_case(&self_id)).unwrap_or(false)) {
            keep.push(serde_json::json!({ "deviceID": self_id, "encryptionPassword": "" }));
        }
        let mut updated = fa.clone();
        updated["devices"] = serde_json::json!(keep);
        self.rest_put(&format!("/rest/config/folders/{folder_id}"), &updated)
    }
}

/// Finds the engine binary under the install dir (direct, or one level down
/// inside the release folder `syncthing-<platform>-<version>/`).
fn find_exe(install: &Path) -> Option<PathBuf> {
    let direct = install.join(exe_name());
    if direct.exists() {
        return Some(direct);
    }
    let entries: Vec<PathBuf> = fs::read_dir(install).ok()?.flatten().map(|e| e.path()).collect();
    for e in &entries {
        let cand = e.join(exe_name());
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn log_tail(log: &Path) -> String {
    let t = fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = t.lines().rev().take(4).collect();
    format!("Log: {}", lines.into_iter().rev().collect::<Vec<_>>().join(" | "))
}

/// Is our engine answering? (API key read from its config.xml.)
fn rest_up(base: &str, home: &Path) -> bool {
    let Ok(key) = fs::read_to_string(home.join("config.xml")).map(|x| parse_api_key(&x).unwrap_or_default()) else { return false };
    let Ok(c) = reqwest::blocking::Client::builder().timeout(Duration::from_secs(2)).build() else { return false };
    c.get(format!("{base}/rest/system/status")).header("X-API-Key", key).send().map(|r| r.status().is_success()).unwrap_or(false)
}

fn spawn_engine(exe: &Path, home: &Path, log: &Path) -> Result<Child> {
    fs::create_dir_all(home)?;
    let out = File::create(log)?;
    let err = out.try_clone()?;
    let mut cmd = Command::new(exe);
    cmd.args(["-H"]).arg(home).args(["serve", "--no-browser"])
        .stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(cmd.spawn()?)
}

/// Generates config on first run, then reconciles the managed folder (id,
/// label, path, device shares) and this device's name with the settings.
/// A running engine picks up config.xml edits on its own — Syncthing watches
/// the file — while a stopped one just reads it at launch.
fn ensure_config(exe: &Path, home: &Path, meta: &Path, dl_folder: &Path, share_files: bool, remotes: &[String], name: &str) -> Result<()> {
    fs::create_dir_all(home)?;
    let cfg = home.join("config.xml");
    if !cfg.exists() {
        let mut cmd = Command::new(exe);
        cmd.args(["-H"]).arg(home).args(["generate"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(anyhow!("syncthing generate failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    let mut xml = fs::read_to_string(&cfg)?;
    let Some(device_id) = parse_first_device_id(&xml) else {
        return Err(anyhow!("could not read this device's ID from {}", cfg.display()));
    };
    if !name.trim().is_empty() {
        xml = set_device_name(&xml, &device_id, name.trim());
    }
    xml = ensure_folder_xml(&xml, META_FOLDER_ID, "TachiPi sync data", &device_id, meta, remotes);
    xml = ensure_folder_xml(&xml, FOLDER_ID, FOLDER_LABEL, &device_id, dl_folder, if share_files { remotes } else { &[] });
    xml = set_gui_address(&xml);
    fs::write(&cfg, xml)?;
    // Best effort: Syncthing needs the marker to treat each folder as ready.
    for dir in [meta, dl_folder] {
        if !dir.as_os_str().is_empty() {
            let _ = fs::create_dir_all(dir);
            let marker = dir.join(".stfolder");
            if !marker.exists() {
                let _ = File::create(&marker);
            }
        }
    }
    Ok(())
}
fn do_install_sync(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    // Override first (like the Suwayomi installer): a dev URL must work
    // even on a platform with no pinned asset.
    let override_url = std::env::var("TACHIPI_SYNCTHING_URL").ok();
    let url = match &override_url {
        Some(u) => u.clone(),
        None => {
            let Some(asset) = asset_name(std::env::consts::OS, std::env::consts::ARCH) else {
                return Err(anyhow!(
                    "there is no Syncthing build for {}/{}. Run Syncthing yourself and point both devices at the downloads folder.",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ));
            };
            format!("https://github.com/syncthing/syncthing/releases/download/{VERSION}/{asset}")
        }
    };
    let want_sha = if override_url.is_some() {
        None
    } else {
        asset_sha256(std::env::consts::OS, std::env::consts::ARCH)
    };
    fs::create_dir_all(root)?;
    let archive = root.join("syncthing-download.part");
    let tmp = root.join("syncthing-extract-tmp");
    let install = root.join("syncthing-bin");
    let old_install = root.join("syncthing-bin-old");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&old_install);
    // NOTE: the live install dir is deliberately NOT removed up front
    // (the Suwayomi pattern): it is swapped only after download + SHA
    // check + layout verification succeed, so any failure — and a
    // running engine locking its own exe on Windows — leaves the
    // previous working install intact instead of stranding a partial
    // one. The upfront deletion used to silently no-op under a running
    // engine on Windows and then fail the rename with a raw OS error.

    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(&url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut hasher = crate::sha256::Sha256Stream::new();
    {
        let mut f = File::create(&archive)?;
        let mut buf = vec![0u8; 256 * 1024];
        let (mut done, mut last) = (0u64, Instant::now());
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
            if want_sha.is_some() {
                hasher.update(&buf[..n]);
            }
            done += n as u64;
            if last.elapsed() > Duration::from_millis(250) {
                last = Instant::now();
                let frac = if total > 0 { done as f32 / total as f32 * 0.8 } else { 0.0 };
                set(status, Status::Installing { msg: format!("Downloading… {} / {} MB", done >> 20, total >> 20), frac });
            }
        }
        if total > 0 && done < total {
            return Err(anyhow!("download was cut short"));
        }
    }
    if let Some(want) = want_sha {
        let got = hasher.finish_hex();
        if got != want {
            return Err(anyhow!("downloaded Syncthing archive failed its SHA-256 check (expected {want}, got {got}) — please try again"));
        }
    }

    fs::create_dir_all(&tmp)?;
    set(status, Status::Installing { msg: "Unpacking…".into(), frac: 0.8 });
    if crate::server::url_is_zip(&url) {
        let mut ar = zip::ZipArchive::new(File::open(&archive)?)?;
        let n = ar.len();
        for i in 0..n {
            let mut f = ar.by_index(i)?;
            let Some(rel) = f.enclosed_name() else { continue };
            let out = tmp.join(rel);
            if f.is_dir() {
                fs::create_dir_all(&out)?;
            } else {
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p)?;
                }
                std::io::copy(&mut f, &mut File::create(&out)?)?;
                #[cfg(unix)]
                if let Some(m) = f.unix_mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&out, fs::Permissions::from_mode(m));
                }
            }
            if i % 100 == 0 {
                set(status, Status::Installing { msg: "Unpacking…".into(), frac: 0.8 + 0.2 * (i as f32 / n as f32) });
            }
        }
    } else {
        let f = File::open(&archive)?;
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
        ar.set_preserve_permissions(true);
        ar.unpack(&tmp)?;
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&tmp)?.flatten().map(|e| e.path()).collect();
    let top = if dirs.len() == 1 && dirs[0].is_dir() { dirs.remove(0) } else { tmp.clone() };
    // Verify the new package layout BEFORE touching the live install
    // (the old code renamed first and checked after, so a bad-layout
    // package briefly became the install).
    if find_exe(&top).is_none() {
        return Err(anyhow!("the downloaded package has an unexpected layout"));
    }
    // Stop a running engine before swapping files under it: ask nicely
    // via the OLD binary's CLI shutdown, then the shared verified
    // port-kill (kills only a listener whose exe lives in our install
    // dir), then wait (bounded) for the GUI port to go quiet. On
    // Windows a still-running engine would lock syncthing.exe and fail
    // the rename; on unix the swap would succeed but orphan the engine.
    {
        let home = root.join("syncthing-home");
        if let Some(old_exe) = find_exe(&install) {
            let mut cmd = Command::new(&old_exe);
            cmd.args(["-H"]).arg(&home).args(["cli", "operations", "shutdown"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let _ = cmd.status();
        }
        crate::server::kill_port_listener(GUI_PORT, &install);
        let base = format!("http://127.0.0.1:{GUI_PORT}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while rest_up(&base, &home) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
        }
        if rest_up(&base, &home) {
            return Err(anyhow!("the running sync engine did not stop — stop syncing and try again"));
        }
    }
    // Swap: old install aside, new install in, old deleted. A rename
    // failure restores the old install best-effort (Suwayomi pattern).
    let had_old = install.exists();
    if had_old {
        fs::rename(&install, &old_install)?;
    }
    if let Err(e) = fs::rename(&top, &install) {
        if had_old {
            let _ = fs::rename(&old_install, &install);
        }
        return Err(anyhow!("installing the downloaded sync engine failed: {e}"));
    }
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_file(&archive);
    #[cfg(unix)]
    if let Some(exe) = find_exe(&install) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&exe, fs::Permissions::from_mode(0o755));
    }
    let _ = fs::remove_dir_all(&old_install);
    Ok(())
}
// ---- config.xml helpers (scoped string surgery; see module notes) ----

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn attr_value<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let key = format!("{attr}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

pub fn parse_first_device_id(xml: &str) -> Option<String> {
    parse_devices(xml).first().map(|(id, _)| id.clone())
}

/// Pins the GUI listen address to loopback:`GUI_PORT` (a fresh
/// `syncthing generate` picks a random free port, which we don't want).
pub fn set_gui_address(xml: &str) -> String {
    let want = format!("127.0.0.1:{GUI_PORT}");
    let Some(gui) = xml.find("<gui") else { return xml.to_string() };
    let Some(rel) = xml[gui..].find("<address>") else { return xml.to_string() };
    let s = gui + rel + "<address>".len();
    let Some(e_rel) = xml[s..].find("</address>") else { return xml.to_string() };
    let e = s + e_rel;
    if &xml[s..e] == want {
        xml.to_string()
    } else {
        format!("{}{}{}", &xml[..s], want, &xml[e..])
    }
}

pub fn parse_api_key(xml: &str) -> Option<String> {
    let open = "<apikey>";
    let close = "</apikey>";
    let start = xml.find(open)? + open.len();
    let end = xml[start..].find(close)? + start;
    Some(xml[start..end].trim().to_string()).filter(|s| !s.is_empty())
}

/// Every configuration-level `<device …>`: (id, name attr). Folder device
/// refs (`<device …><encryptionPassword>`) are excluded — a config-level
/// device always carries an `<address>` child. Results are de-duplicated.
pub fn parse_devices(xml: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut from = 0;
    while let Some(rel) = xml[from..].find("<device") {
        let at = from + rel;
        let Some(gt_rel) = xml[at..].find('>') else { break };
        let gt = at + gt_rel;
        let close = xml[gt..].find("</device>").map(|c| gt + c).unwrap_or(gt);
        if xml[gt..close].contains("<address>") {
            if let Some(id) = attr_value(&xml[at..gt], "id") {
                if !out.iter().any(|(d, _)| d.eq_ignore_ascii_case(id)) {
                    out.push((id.to_string(), attr_value(&xml[at..gt], "name").unwrap_or_default().to_string()));
                }
            }
        }
        from = gt + 1;
    }
    out
}

fn set_device_name(xml: &str, id: &str, name: &str) -> String {
    // Target the configuration-level device (the one with an <address>
    // child), not a folder ref that happens to share the id.
    let needle = format!("id=\"{id}\"");
    let Some(at) = (0..)
        .filter_map(|i| xml.match_indices(&needle).nth(i).map(|(p, _)| p))
        .find(|&p| {
            let start = xml[..p].rfind("<device").unwrap_or(p);
            let gt = xml[start..].find('>').map(|g| start + g).unwrap_or(start);
            let close = xml[gt..].find("</device>").map(|c| gt + c).unwrap_or(gt);
            xml[gt..close].contains("<address>")
        })
    else {
        return xml.to_string();
    };
    let start = xml[..at].rfind("<device").unwrap_or(at);
    let Some(gt_rel) = xml[start..].find('>') else { return xml.to_string() };
    let gt = start + gt_rel;
    let tag = &xml[start..gt];
    let escaped = xml_escape(name);
    let new_tag = if tag.contains("name=\"") {
        let ns = tag.find("name=\"").unwrap() + 6;
        let ne = ns + tag[ns..].find('"').unwrap_or(0);
        format!("{}name=\"{}\"{}", &tag[..ns], escaped, &tag[ne..])
    } else {
        format!("{} name=\"{}\"", tag.trim_end(), escaped)
    };
    format!("{}{}{}", &xml[..start], new_tag, &xml[gt..])
}

/// Device ids shared on configuration-level folder `folder_id` (self included).
pub fn folder_device_ids(xml: &str, folder_id: &str) -> Vec<String> {
    let Some((fs_, fe)) = find_folder(xml, folder_id) else { return vec![] };
    device_refs(&xml[fs_..fe])
}

/// `<device id="…" …>` refs inside a folder body.
fn device_refs(body: &str) -> Vec<String> {
    let mut out = vec![];
    let mut from = body.find('>').map(|g| g + 1).unwrap_or(0); // skip open tag
    while let Some(r) = body[from..].find("<device") {
        let at = from + r;
        let Some(gt_rel) = body[at..].find('>') else { break };
        let gt = at + gt_rel;
        if let Some(id) = attr_value(&body[at..gt], "id") {
            if !id.is_empty() {
                out.push(id.to_string());
            }
        }
        from = gt + 1;
    }
    out
}

/// Locates the configuration-level `<folder id="…">…</folder>` span.
fn find_folder(xml: &str, folder_id: &str) -> Option<(usize, usize)> {
    let head_end = xml.find("<gui").unwrap_or(xml.len());
    let head = &xml[..head_end];
    let mut from = 0;
    while let Some(r) = head[from..].find("<folder") {
        let at = from + r;
        let Some(gt_rel) = head[at..].find('>') else { break };
        let gt = at + gt_rel;
        if attr_value(&head[at..gt], "id") == Some(folder_id) {
            let close = head[gt..].find("</folder>")? + gt + "</folder>".len();
            return Some((at, close));
        }
        from = gt + 1;
    }
    None
}

/// Span of the first `<tag>…</tag>` element (open tag start .. close end).
fn find_tag_span(xml: &str, tag: &str) -> Option<(usize, usize)> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let close = format!("</{tag}>");
    let gt = xml[start..].find('>')? + start;
    if xml[start..gt].ends_with('/') {
        return Some((start, gt + 1));
    }
    let end = xml[gt..].find(&close)? + gt + close.len();
    Some((start, end))
}

/// Replaces the inner text of the first `<tag>…</tag>` (keeping the tags).
fn replace_tag_inner(xml: &str, tag: &str, inner: &str) -> String {
    let Some((s, e)) = find_tag_span(xml, tag) else { return xml.to_string() };
    let Some(gt_rel) = xml[s..e].find('>') else { return xml.to_string() };
    let gt = s + gt_rel;
    if xml[s..=gt].ends_with("/>") {
        let open = &xml[s..gt - 1];
        return format!("{}{}>{}</{}{}", &xml[..s], open, inner, tag, &xml[e..]);
    }
    let close_len = tag.len() + 3;
    format!("{}{}{}{}", &xml[..=gt], inner, &xml[e - close_len..e], &xml[e..])
}

/// Sets attribute `attr` on the first opening tag in `xml`. Matches the
/// *whole* attribute name (preceded by whitespace) so `path` never hits a
/// longer attribute, and the value must be quoted.
fn set_attr(xml: &str, attr: &str, value: &str) -> String {
    let Some(lt) = xml.find('<') else { return xml.to_string() };
    let Some(gt_rel) = xml[lt..].find('>') else { return xml.to_string() };
    let gt = lt + gt_rel;
    let tag = &xml[lt..gt];
    let escaped = xml_escape(value);
    let needle = format!(" {attr}=\"");
    let new_tag = if let Some(ns_rel) = tag.find(&needle) {
        let ns = ns_rel + needle.len(); // after the opening quote
        let ne = ns + tag[ns..].find('"').unwrap_or(0);
        let mut s = String::with_capacity(tag.len() + escaped.len());
        s.push_str(&tag[..ns]);
        s.push_str(&escaped);
        s.push_str(&tag[ne..]);
        s
    } else if tag.ends_with('/') {
        format!("{} {attr}=\"{}\"", tag[..tag.len() - 1].trim_end(), escaped)
    } else {
        format!("{} {attr}=\"{}\"", tag.trim_end(), escaped)
    };
    format!("{}{}{}", &xml[..lt], new_tag, &xml[gt..])
}

fn device_block(id: &str, name: &str, is_self: bool) -> String {
    let name = xml_escape(if name.trim().is_empty() { if is_self { "This computer" } else { "Remote device" } } else { name.trim() });
    format!(
        "    <device id=\"{}\" name=\"{}\" compression=\"metadata\" introducer=\"false\" skipIntroductionRemovals=\"false\" introducedBy=\"\">\n        <address>dynamic</address>\n        <paused>false</paused>\n        <autoAcceptFolders>false</autoAcceptFolders>\n        <maxSendKbps>0</maxSendKbps>\n        <maxRecvKbps>0</maxRecvKbps>\n        <maxRequestKiB>0</maxRequestKiB>\n        <untrusted>false</untrusted>\n        <remoteGUIPort>0</remoteGUIPort>\n        <numConnections>0</numConnections>\n    </device>\n",
        xml_escape(id), name
    )
}

/// Ensures the managed folder exists in config.xml, pointed at `folder` and
/// shared with every id in `remotes` (plus this device). Existing folder
/// settings and other folders are preserved untouched.
fn ensure_folder_xml(xml: &str, folder_id: &str, label: &str, self_id: &str, folder: &Path, remotes: &[String]) -> String {
    // Forward slashes in config.xml on every OS (the .stignore treatment):
    // Windows accepts them in paths, and the XML stays identical in shape
    // regardless of which OS generated it.
    let path_str = folder.to_string_lossy().replace('\\', "/");
    let mut ids: Vec<String> = vec![self_id.to_string()];
    for r in remotes {
        let r = r.trim();
        if !r.is_empty() && !ids.iter().any(|x| x.eq_ignore_ascii_case(r)) {
            ids.push(r.to_string());
        }
    }
    let existing_devices = parse_devices(xml);
    let mut out = xml.to_string();
    for id in &ids {
        if !existing_devices.iter().any(|(d, _)| d.eq_ignore_ascii_case(id)) {
            // Freshly generated configs have no <folders> yet, but later
            // configs keep devices before <gui> — insert there either way.
            let block = device_block(id, "", id == self_id);
            if let Some(gui) = out.find("<gui") {
                out.insert_str(gui, &block);
            } else {
                out.push_str(&block);
            }
        }
    }
    let share = |ids: &[String]| -> String {
        ids.iter()
            .map(|id| format!("            <device id=\"{}\" introducedBy=\"\">\n                <encryptionPassword></encryptionPassword>\n            </device>\n", xml_escape(id)))
            .collect()
    };
    if let Some((fs_, fe)) = find_folder(&out, folder_id) {
        let block = out[fs_..fe].to_string();
        let mut new_block = block;
        if !path_str.is_empty() {
            new_block = set_attr(&new_block, "path", &path_str);
        }
        new_block = set_attr(&new_block, "label", label);
        if let Some((ds, de)) = find_tag_span(&new_block, "devices") {
            let inner = new_block[ds..de].to_string();
            let mut preserved = String::new();
            let mut from = 0;
            while let Some(r) = inner[from..].find("<device") {
                let at = from + r;
                let Some(gt_rel) = inner[at..].find("></device>") else { break };
                let span_end = at + gt_rel + 9;
                let entry = &inner[at..span_end];
                if let Some(eid) = attr_value(entry.split('>').next().unwrap_or(entry), "id") {
                    if !ids.iter().any(|x| x.eq_ignore_ascii_case(eid)) && !eid.eq_ignore_ascii_case(self_id) {
                        preserved.push_str(entry);
                        preserved.push('\n');
                    }
                }
                from = span_end;
            }
            new_block = replace_tag_inner(&new_block, "devices", &format!("{}{}", share(&ids), preserved));
        }
        out.replace_range(fs_..fe, &new_block);
    } else {
        let folder_block = format!(
            "    <folder id=\"{}\" label=\"{}\" path=\"{}\" type=\"sendreceive\" rescanIntervalS=\"3600\" fsWatcherEnabled=\"true\" fsWatcherDelayS=\"1\" fsWatcherTimeoutS=\"0\" ignorePerms=\"false\" autoNormalize=\"true\">\n        <filesystemType>basic</filesystemType>\n        <devices>\n{}        </devices>\n        <minDiskFree unit=\"%\">1</minDiskFree>\n        <versioning>\n            <cleanupIntervalS>3600</cleanupIntervalS>\n            <fsPath></fsPath>\n            <fsType>basic</fsType>\n        </versioning>\n        <copiers>0</copiers>\n        <pullerMaxPendingKiB>0</pullerMaxPendingKiB>\n        <hashers>0</hashers>\n        <order>random</order>\n        <ignoreDelete>false</ignoreDelete>\n        <scanProgressIntervalS>0</scanProgressIntervalS>\n        <pullerPauseS>0</pullerPauseS>\n        <pullerDelayS>1</pullerDelayS>\n        <maxConflicts>10</maxConflicts>\n        <disableSparseFiles>false</disableSparseFiles>\n        <paused>false</paused>\n        <markerName>.stfolder</markerName>\n        <copyOwnershipFromParent>false</copyOwnershipFromParent>\n        <modTimeWindowS>0</modTimeWindowS>\n        <maxConcurrentWrites>16</maxConcurrentWrites>\n        <disableFsync>false</disableFsync>\n        <blockPullOrder>standard</blockPullOrder>\n        <copyRangeMethod>standard</copyRangeMethod>\n        <caseSensitiveFS>false</caseSensitiveFS>\n        <junctionsAsDirs>false</junctionsAsDirs>\n        <syncOwnership>false</syncOwnership>\n        <sendOwnership>false</sendOwnership>\n        <syncXattrs>false</syncXattrs>\n        <sendXattrs>false</sendXattrs>\n        <blockIndexing>true</blockIndexing>\n        <xattrFilter>\n            <maxSingleEntrySize>1024</maxSingleEntrySize>\n            <maxTotalSize>4096</maxTotalSize>\n        </xattrFilter>\n    </folder>\n",
            folder_id,
            xml_escape(label),
            xml_escape(&path_str),
            share(&ids)
        );
        if let Some(folders_open) = out.find("<folders>") {
            let at = folders_open + "<folders>".len();
            out.insert_str(at, &format!("\n{folder_block}"));
        } else if let Some(gui) = out.find("<gui") {
            out.insert_str(gui, &format!("    <folders>\n{folder_block}    </folders>\n"));
        }
    }
    out
}
/// Accepts a device ID in canonical form (`XXXXXXX-…`, 8 groups) or the
/// compact 56-char base32 form users paste from the Android app.
pub fn validate_device_id(raw: &str) -> Result<String> {
    let compact: String = raw.chars().filter(|c| *c != '-').collect();
    let upper = compact.to_ascii_uppercase();
    let ok_chars = upper.chars().all(|c| matches!(c, 'A'..='Z' | '2'..='7'));
    if upper.len() != 56 || !ok_chars {
        return Err(anyhow!("That doesn't look like a Syncthing device ID (56 characters, 8 groups of 7). Copy it from the other device's Syncthing app."));
    }
    Ok((0..8).map(|i| &upper[i * 7..i * 7 + 7]).collect::<Vec<_>>().join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_xml() -> String {
        "<configuration version=\"52\">\n    <device id=\"SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID\" name=\"REY\" compression=\"metadata\" introducer=\"false\" skipIntroductionRemovals=\"false\" introducedBy=\"\">\n        <address>dynamic</address>\n        <paused>false</paused>\n    </device>\n    <gui enabled=\"true\" tls=\"false\">\n        <address>127.0.0.1:8384</address>\n        <apikey>SECRETKEY123</apikey>\n    </gui>\n    <defaults>\n        <folder id=\"\" label=\"\" path=\"\" type=\"sendreceive\">\n            <device id=\"SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID\" introducedBy=\"\">\n                <encryptionPassword></encryptionPassword>\n            </device>\n        </folder>\n    </defaults>\n</configuration>\n".to_string()
    }

    #[test]
    fn parses_key_and_devices() {
        let xml = sample_xml();
        assert_eq!(parse_api_key(&xml).as_deref(), Some("SECRETKEY123"));
        assert_eq!(parse_first_device_id(&xml).as_deref(), Some("SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID"));
        let devs = parse_devices(&xml);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].1, "REY");
    }

    #[test]
    fn folder_inserted_once_with_remotes() {
        let xml = sample_xml();
        let folder = Path::new(r"C:\Users\me\Documents\TachiyomiJ2K\downloads");
        let remote = "AAAAAAA-BBBBBBB-CCCCCCC-DDDDDDD-EEEEEEE-FFFFFFF-GGGGGGG-HHHHHHH";
        let out = ensure_folder_xml(&xml, FOLDER_ID, FOLDER_LABEL, "SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID", folder, &[remote.to_string()]);
        assert_eq!(out.matches(FOLDER_ID).count(), 1, "folder inserted exactly once");
        assert!(out.contains(&format!("path=\"{}\"", xml_escape(&folder.to_string_lossy().replace('\\', "/")))));
        assert!(out.contains(remote), "remote gets a config-level device entry");
        let refs = folder_device_ids(&out, FOLDER_ID);
        assert_eq!(refs.len(), 2, "folder shared with self + remote, got {refs:?}");
        // defaults folder untouched
        assert!(out.contains("<folder id=\"\""));
        // idempotent: running again changes nothing structural
        let out2 = ensure_folder_xml(&out, FOLDER_ID, FOLDER_LABEL, "SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID", folder, &[remote.to_string()]);
        assert_eq!(out2.matches(FOLDER_ID).count(), 1);
        assert_eq!(folder_device_ids(&out2, FOLDER_ID).len(), 2);
        // path repointed
        let other = Path::new(r"D:\elsewhere\downloads");
        let out3 = ensure_folder_xml(&out2, FOLDER_ID, FOLDER_LABEL, "SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID", other, &[remote.to_string()]);
        assert!(out3.contains(&format!("path=\"{}\"", xml_escape(&other.to_string_lossy().replace('\\', "/")))));
    }
    #[test]
    fn validate_device_ids() {
        let canon = "XA365UB-XN3CHVQ-RH75U2J-2QUIYWY-R7QCEIN-ONY35ZS-6JC5PSH-IKXPIQA";
        assert_eq!(validate_device_id(canon).unwrap(), canon);
        assert_eq!(validate_device_id(&canon.replace('-', "")).unwrap(), canon);
        assert_eq!(validate_device_id(&canon.to_lowercase()).unwrap(), canon);
        assert!(validate_device_id("nonsense").is_err());
        assert!(validate_device_id("XA365UBXN3CHVQRH75U2J2QUIWYR7QCEINONY35ZS6JC5PSHIKXPIQA!").is_err());
    }

    #[test]
    fn asset_names_cover_platforms() {
        assert_eq!(asset_name("windows", "x86_64").as_deref(), Some("syncthing-windows-amd64-v2.2.0.zip"));
        assert_eq!(asset_name("linux", "x86_64").as_deref(), Some("syncthing-linux-amd64-v2.2.0.tar.gz"));
        assert_eq!(asset_name("macos", "aarch64").as_deref(), Some("syncthing-macos-arm64-v2.2.0.zip"));
        assert!(asset_name("freebsd", "x86_64").is_none());
        // Every downloadable asset has a pinned digest (same tuples).
        for (os, arch) in [("windows", "x86_64"), ("windows", "aarch64"), ("linux", "x86_64"), ("linux", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64")] {
            assert!(asset_sha256(os, arch).map(|s| s.len() == 64).unwrap_or(false), "{os}/{arch}");
            assert!(asset_name(os, arch).is_some(), "{os}/{arch}");
        }
        assert!(asset_sha256("freebsd", "x86_64").is_none());
    }

    #[test]
    fn gui_address_pinned_and_folder_refs_not_devices() {
        // A freshly generated config has a random GUI port (53721 here) and
        // folder device refs must never be mistaken for config devices.
        let mut xml = sample_xml().replace("127.0.0.1:8384", "127.0.0.1:53721");
        xml = set_gui_address(&xml);
        assert!(xml.contains(&format!("<address>127.0.0.1:{GUI_PORT}</address>")), "{xml}");
        assert_eq!(parse_devices(&xml).len(), 1, "defaults folder ref is not a device");
        assert_eq!(parse_first_device_id(&xml).as_deref(), Some("SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID"));
    }

    #[test]
    fn device_name_rewrite() {
        let xml = sample_xml();
        let out = set_device_name(&xml, "SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID-SELFID", "My PC & <Co>");
        assert!(out.contains("name=\"My PC &amp; &lt;Co&gt;\""), "{out}");
        assert!(out.contains("<device id=\"SELFID"), "id attr untouched");
    }
}