//! Downloads, starts and stops a private Suwayomi-Server so Tachiyomi extensions work without
//! the user running anything by hand. The server runs hidden, bound to 127.0.0.1 only.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The TachiPi-fork Suwayomi release this app was built and tested against
/// (slim candidate merged into master; its GraphQL API differs from
/// upstream, so this pin is load-bearing). This is the git *tag* the release
/// was published under — part of the download URL path.
pub const VERSION: &str = "v2.4.2373-tachipi.7";

/// Version string embedded in the release *asset filenames*. The bundler
/// names assets from the jar (`Suwayomi-Server-<getTachideskVersion()>-…`),
/// i.e. `v2.4.<commit-count>` of the built tree — which is NOT the tag name
/// since tachipi.6 (the merge changed the commit count). Keep in sync with
/// the published assets of [`VERSION`].
pub const ASSET_VERSION: &str = "v2.4.2565";

/// Local-dev staging opt-in (env only, never a compile-time default):
/// when `TACHIPI_LOCAL_SUWAYOMI=1`, `do_install` stages the newest local
/// shadow jar plus a local JRE instead of downloading the pinned release
/// (see `local_dev_source`). Env overrides: `TACHIPI_LOCAL_SUWAYOMI_JAR`,
/// `TACHIPI_LOCAL_SUWAYOMI_JRE`.
fn local_dev_suwayomi() -> bool {
    std::env::var_os("TACHIPI_LOCAL_SUWAYOMI").is_some_and(|v| v != "0" && !v.is_empty())
}
/// Optional explicit directories for local-dev staging. Set
/// `TACHIPI_LOCAL_SUWAYOMI_JAR_DIR` to the fork's `server/build` directory
/// and `TACHIPI_LOCAL_SUWAYOMI_JRE_FALLBACK` to a fallback JDK/JRE root.
/// The JRE shipped with an existing managed install is tried automatically.
fn local_suwayomi_jar_dir() -> Option<PathBuf> {
    std::env::var_os("TACHIPI_LOCAL_SUWAYOMI_JAR_DIR").map(PathBuf::from)
}
fn local_suwayomi_jre_fallback() -> Option<PathBuf> {
    std::env::var_os("TACHIPI_LOCAL_SUWAYOMI_JRE_FALLBACK").map(PathBuf::from)
}

/// Repository publishing the managed server archives.
pub const RELEASE_REPO: &str = "ReyIsAGod/Suwayomi-Server";

/// Pinned SHA-256 (lowercase hex) of the fork release archive for each
/// supported platform. Only platforms with a published, hashed artifact are
/// pinned; unpinned platforms fail the managed install loudly (see
/// `do_install`) instead of downloading unverified. An explicit
/// `TACHIPI_SUWAYOMI_URL` dev override skips verification because a local or
/// fork build has its own digest.
fn pinned_sha256_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        // Built 2026-12-13 from tag v2.4.2373-tachipi.7 on merged master
        // (shadow jar + Zulu JRE 25, bin/ + jre/ only — no Electron/launcher).
        // tachipi.7 = slim candidate merged into upstream master: extensions-
        // lib 14 support (RxJava source API, lib-14 Video compat) alongside
        // lib 16, anime lateinit-url tolerance, and the slim debloats
        // (non-§2 GraphQL/REST/subscriptions/schedulers removed, dead
        // backup/updater/SyncYomi/KOReader/download-queue impls and
        // tray/cron/JTE deps deleted) preserved. Supersedes tachipi.6,
        // which crashed on boot: its shadow jar contained stub copies of
        // android classes that shadowed AndroidCompat's real impls.
        ("windows", "x86_64") => Some("1742841abf350352471bc6887fec11ed93b5893bbe8dfe8dff733c3b4eae5e21"),
        ("linux", "x86_64") => Some("587e7cab1b6fbc21ff6d2d9a28e231ce2f5dd042d11d88cdf86a7d70f94ccf0c"),
        ("macos", "aarch64") => Some("1606bc1eb61a000bf8d4a7754254cbe6ffefd52ef2dc302bacf0708498ddc7c9"),
        ("macos", "x86_64") => Some("774c680c4d182f55e6639ed5c5c5c4e87777b7ad2b862ddd77474037bdfc42bc"),
        _ => None,
    }
}

fn pinned_sha256() -> Option<&'static str> {
    if std::env::var_os("TACHIPI_SUWAYOMI_URL").is_some() {
        return None;
    }
    pinned_sha256_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub const PORT: u16 = 4567;
/// Marker dropped by the optional installer component ("Set up Suwayomi on first
/// launch"). Its trimmed contents act as a one-shot request key: the app consumes
/// it once, remembers the key in settings, and starts the normal download.
pub const INSTALLER_FLAG: &str = "setup-suwayomi.flag";

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Stopped,
    Starting,
    Running,
    Failed(String),
}

pub struct ServerManager {
    status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    stop_requested: Arc<AtomicBool>,
    root: PathBuf,
    // Binary/version resolution caches, keyed by status snapshot + 10s TTL:
    // DTO builds (every watcher tick, every app_meta) used to re-walk the
    // install tree (find_java) and re-read the version marker each time.
    // A status change (Installing -> Stopped/Running) invalidates.
    java_cache: Arc<Mutex<Option<(Status, Instant, Option<PathBuf>)>>>,
    version_cache: Arc<Mutex<Option<(Status, Instant, Option<String>)>>>,
    /// Fork CEF WebView switch (`server.kcefEnabled`), applied at spawn.
    webview_enabled: Arc<AtomicBool>,
}

fn set(status: &Arc<Mutex<Status>>, s: Status) {
    *status.lock().unwrap() = s;
}

fn find_java(install: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) { "java.exe" } else { "java" };
    let direct = install.join("jre").join("bin").join(name);
    if direct.exists() {
        return Some(direct);
    }
    // macOS bundles nest the JRE one or two folders deeper
    fn walk(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
        if depth == 0 {
            return None;
        }
        for e in fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().map(|n| n == "bin").unwrap_or(false) && p.join(name).exists() {
                    return Some(p.join(name));
                }
                if let Some(f) = walk(&p, name, depth - 1) {
                    return Some(f);
                }
            }
        }
        None
    }
    walk(&install.join("jre"), name, 6)
}

/// Does this download URL point at a .zip (query/fragment ignored)?
/// The one format test all three managed-download installers share, so a
/// dev-override URL is routed to the same extractor on every platform.
pub(crate) fn url_is_zip(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_lowercase().ends_with(".zip")
}

pub fn asset_suffix() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("windows-x64.zip"),
        ("linux", "x86_64") => Ok("linux-x64.tar.gz"),
        ("macos", "aarch64") => Ok("macOS-arm64.tar.gz"),
        ("macos", "x86_64") => Ok("macOS-x64.tar.gz"),
        (o, a) => Err(anyhow!("there is no downloadable Suwayomi build for {o}/{a}; run your own server and choose \"My own server\" in Settings")),
    }
}

pub fn is_up(base: &str) -> bool {
    static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    let c = C.get_or_init(|| reqwest::blocking::Client::builder().timeout(Duration::from_secs(2)).build().expect("http client"));
    c.post(format!("{base}/api/graphql"))
        .json(&serde_json::json!({ "query": "{ __typename }" }))
        .send()
        .and_then(|r| r.text())
        .map(|t| t.contains("Query"))
        .unwrap_or(false)
}

struct CountingReader<R> {
    inner: R,
    count: u64,
    total: u64,
    last: Instant,
    status: Arc<Mutex<Status>>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count += n as u64;
        if self.last.elapsed() > Duration::from_millis(250) {
            self.last = Instant::now();
            let f = if self.total > 0 { self.count as f32 / self.total as f32 } else { 0.0 };
            set(&self.status, Status::Installing { msg: "Unpacking…".into(), frac: 0.8 + 0.2 * f });
        }
        Ok(n)
    }
}

impl ServerManager {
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
            java_cache: Arc::new(Mutex::new(None)),
            version_cache: Arc::new(Mutex::new(None)),
            webview_enabled: Arc::new(AtomicBool::new(true)),
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Stopped;
        }
        m
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{PORT}")
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("suwayomi")
    }
    pub fn data_dir(&self) -> PathBuf {
        self.root.join("suwayomi-data")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("suwayomi.log")
    }
    fn java_cached(&self) -> Option<PathBuf> {
        let st = self.status();
        if let Some((s, at, v)) = &*self.java_cache.lock().unwrap() {
            if *s == st && at.elapsed() < Duration::from_secs(10) {
                return v.clone();
            }
        }
        let v = find_java(&self.install_dir());
        // Only positive results are cached: a binary/marker appearing
        // externally must be seen immediately, not after the TTL.
        if v.is_some() {
            *self.java_cache.lock().unwrap() = Some((st, Instant::now(), v.clone()));
        }
        v
    }

    pub fn installed(&self) -> bool {
        let d = self.install_dir();
        self.java_cached().is_some() && d.join("bin").join("Suwayomi-Server.jar").exists()
    }

    /// Version recorded by `do_install` in `<install>/.version`, trimmed.
    /// `None` for a missing/legacy install that predates the marker.
    pub fn installed_version(&self) -> Option<String> {
        let st = self.status();
        if let Some((s, at, v)) = &*self.version_cache.lock().unwrap() {
            if *s == st && at.elapsed() < Duration::from_secs(10) {
                return v.clone();
            }
        }
        let v = installed_version_at(&self.install_dir());
        if v.is_some() {
            *self.version_cache.lock().unwrap() = Some((st, Instant::now(), v.clone()));
        }
        v
    }

    /// Whether the installed managed server differs from the pinned release
    /// this build expects. A missing marker counts as a mismatch when files
    /// are installed, so Settings can offer a clean reinstall.
    pub fn update_available(&self) -> bool {
        self.installed() && self.installed_version().as_deref() != Some(VERSION)
    }

    /// Marker paths system-wide installers may drop (per-user path first).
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

    /// The installer's one-shot setup request key, if any marker is present.
    pub fn installer_setup_request(&self) -> Option<String> {
        self.installer_flag_candidates()
            .into_iter()
            .find_map(|p| fs::read_to_string(p).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Best-effort removal of every installer marker (system ones may be
    /// read-only for the user; the consumed key in settings prevents repeats).
    pub fn clear_installer_setup_requests(&self) {
        for p in self.installer_flag_candidates() {
            let _ = fs::remove_file(p);
        }
    }

    /// Notices a server that died on its own.
    pub fn check(&self) {
        let mut slot = self.child.lock().unwrap();
        if let Some(c) = slot.as_mut() {
            if let Ok(Some(code)) = c.try_wait() {
                *slot = None;
                if *self.status.lock().unwrap() == Status::Running {
                    set(&self.status, Status::Failed(format!("The extension server stopped unexpectedly ({code}). See {}", self.log_path().display())));
                }
            }
        }
    }

    pub fn install(&self) -> Result<()> {
        self.install_inner(false)
    }

    /// Replace only the install directory with the pinned release, then start
    /// it again. `suwayomi-data` is a sibling directory and is deliberately
    /// never removed or modified by the install/upgrade path.
    pub fn update(&self) -> Result<()> {
        self.install_inner(true)
    }

    fn install_inner(&self, restart_after: bool) -> Result<()> {
        // Busy must be loud: a silent return here is what made "Update
        // server" look dead — the frontend only ever saw the success toast.
        if matches!(self.status(), Status::Installing { .. } | Status::Starting) {
            return Err(anyhow!("the extension server is already busy (installing or starting) — try again in a moment"));
        }
        if !restart_after && matches!(self.status(), Status::Running) {
            return Err(anyhow!("the extension server is already running — stop it first, or use Update server"));
        }
        set(&self.status, Status::Installing { msg: "Preparing…".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        let mgr = self.clone_handle();
        let base = self.base_url();
        std::thread::spawn(move || {
            // Never touch the install dir while a server process may still
            // hold its files open (Windows: rename/delete then fails with
            // "Access is denied" and can strand a half-deleted install).
            // Wait, bounded, for the port to go quiet first. stop() runs HERE,
            // on this dedicated thread — never on the caller's thread: stop
            // (and the wait below) use reqwest::blocking, and creating then
            // dropping a blocking client inside a Tokio async context panics
            // ("Cannot drop a runtime in a context where blocking is not
            // allowed"), which used to kill the update command before it
            // ever set Installing — the click appeared to do nothing.
            if restart_after {
                mgr.stop();
                let deadline = Instant::now() + Duration::from_secs(20);
                while is_up(&base) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(500));
                }
                if is_up(&base) {
                    set(&status, Status::Failed("Install failed: the running server did not stop — close it and try again".into()));
                    return;
                }
            }
            match do_install(&root, &status) {
                Ok(()) => {
                    set(&status, Status::Stopped);
                    if restart_after {
                        mgr.start();
                    }
                }
                Err(e) => {
                    // do_install only swaps after download+verify succeed, so
                    // the previous install is still intact here; clean only
                    // scratch artifacts, never the install dir itself.
                    let _ = fs::remove_dir_all(root.join("extract-tmp"));
                    let _ = fs::remove_file(root.join("download.part"));
                    set(&status, Status::Failed(format!("Install failed: {e}")));
                }
            }
        });
        Ok(())
    }

    fn clone_handle(&self) -> Self {
        Self {
            status: self.status.clone(),
            child: self.child.clone(),
            stop_requested: self.stop_requested.clone(),
            root: self.root.clone(),
            java_cache: self.java_cache.clone(),
            version_cache: self.version_cache.clone(),
            webview_enabled: self.webview_enabled.clone(),
        }
    }

    /// Starts the server (or attaches to one that is already answering on the port).
    pub fn start(&self) {
        if matches!(self.status(), Status::Installing { .. } | Status::Starting | Status::Running) {
            return;
        }
        if !self.installed() {
            set(&self.status, Status::NotInstalled);
            return;
        }
        self.stop_requested.store(false, Ordering::SeqCst);
        set(&self.status, Status::Starting);
        let (status, child, stop) = (self.status.clone(), self.child.clone(), self.stop_requested.clone());
        let (install, data, log, webview) = (self.install_dir(), self.data_dir(), self.log_path(), self.webview_enabled());
        let base = self.base_url();
        std::thread::spawn(move || {
            if is_up(&base) {
                // Attach case: another already-running server owns the port.
                // MUST flip Starting -> Running here; previously a variant of
                // this path left the cached status on Starting forever while
                // the server served fine (Settings showed "Starting…").
                set(&status, Status::Running);
                return;
            }
            match spawn_server(&install, &data, &log, webview) {
                Err(e) => set(&status, Status::Failed(format!("Could not start the server: {e}"))),
                Ok(c) => {
                    *child.lock().unwrap() = Some(c);
                    let started = Instant::now();
                    loop {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        if is_up(&base) {
                            set(&status, Status::Running);
                            return;
                        }
                        if let Some(c) = child.lock().unwrap().as_mut() {
                            if let Ok(Some(code)) = c.try_wait() {
                                let tail = log_tail(&log);
                                set(&status, Status::Failed(format!("The server exited ({code}). {tail}")));
                                return;
                            }
                        }
                        if started.elapsed() > Duration::from_secs(240) {
                            set(&status, Status::Failed(format!("The server did not start within 4 minutes. See {}", log.display())));
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        });
    }

    pub fn webview_enabled(&self) -> bool {
        self.webview_enabled.load(Ordering::SeqCst)
    }

    pub fn set_webview_enabled(&self, on: bool) {
        self.webview_enabled.store(on, Ordering::SeqCst);
    }

    pub fn restart(&self) {
        self.stop();
        self.start();
    }

    pub fn stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        let mut killed_owned = false;
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
            killed_owned = true;
        }
        // Attached-running case: start() found a server already answering on
        // the port and took no ownership (child is None), yet that process
        // still locks the install files. Killing only the owned child left
        // it alive, so the updater then failed mid-swap with
        // "Access is denied" after deleting the old install. Terminate the
        // listening process on our port instead. Deliberately NO is_up()
        // HTTP probe guarding this: is_up builds a reqwest::blocking client,
        // and dropping one on a Tokio async worker panics (see install_inner).
        // kill_port_listener verifies the listener's exe lives under our
        // install dir itself, so calling it unconditionally is safe — when
        // nothing is listening it simply finds no pid and does nothing.
        if !killed_owned {
            kill_port_listener(PORT, &self.install_dir());
        }
        let s = if self.installed() { Status::Stopped } else { Status::NotInstalled };
        if !matches!(self.status(), Status::Installing { .. }) {
            set(&self.status, s);
        }
    }
}

/// Terminate whatever process listens on `port` — but only when its exe
/// lives under our install dir (never kill an unrelated program that merely
/// shares the port). Best-effort: any failure is silent; the caller's
/// bounded wait-until-quiet then decides whether to proceed. Shared with
/// the LN host manager (same verified-kill contract, its own port/dir).
pub(crate) fn kill_port_listener(port: u16, install_dir: &Path) {
    // Only ever kill a process verified to run from our install dir. If the
    // listener's exe cannot be confirmed as ours, do nothing — the caller's
    // bounded wait then fails the update loudly instead of touching anything.
    #[cfg(windows)]
    {
        let needle = install_dir.to_string_lossy().replace('\\', "/").to_lowercase();
        if let Some(pid) = windows_pid_of(&needle, port) {
            let _ = hidden_command("taskkill").args(["/PID", &pid, "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
    #[cfg(unix)]
    {
        let needle = install_dir.to_string_lossy().to_string();
        let needle_lower = needle.to_lowercase();
        for pid in unix_listening_pids(port) {
            let Some(exe) = unix_exe_path(&pid) else { continue };
            if !exe.starts_with(&needle) && !exe.to_lowercase().starts_with(&needle_lower) {
                continue;
            }
            // Tree kill like taskkill /T: the listener plus its descendants,
            // TERM first, then KILL whatever is still alive.
            let mut targets = vec![pid.clone()];
            targets.extend(unix_descendants(&pid));
            for t in &targets {
                let _ = Command::new("kill").args(["-TERM", t]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
            std::thread::sleep(Duration::from_millis(300));
            for t in &targets {
                let alive = Command::new("kill").args(["-0", t]).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
                if alive {
                    let _ = Command::new("kill").args(["-KILL", t]).stdout(Stdio::null()).stderr(Stdio::null()).status();
                }
            }
        }
    }
}

#[cfg(windows)]
fn hidden_command(prog: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new(prog);
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

#[cfg(windows)]
fn windows_pid_of(needle: &str, port: u16) -> Option<String> {
    // netstat lists the listener pid; the needle only matches our tree.
    let out = hidden_command("netstat").args(["-ano", "-p", "tcp"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if !line.contains(&format!(":{port} ")) && !line.contains(&format!(":{port}\t")) {
            continue;
        }
        if !line.to_uppercase().contains("LISTENING") {
            continue;
        }
        let pid = line.split_whitespace().last()?.to_string();
        // Confirm the exe is ours before killing anything.
        let q = hidden_command("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!("(Get-CimInstance Win32_Process -Filter \"ProcessId={pid}\" -ErrorAction SilentlyContinue).ExecutablePath"),
            ])
            .output()
            .ok()?;
        let exe = String::from_utf8_lossy(&q.stdout).trim().replace('\\', "/").to_lowercase();
        if exe.starts_with(needle) {
            return Some(pid);
        }
    }
    None
}

/// PIDs listening on `port`: `lsof` (stock on macOS, common on Linux),
/// falling back to `ss` (iproute2, Linux).
#[cfg(unix)]
fn unix_listening_pids(port: u16) -> Vec<String> {
    fn push(pids: &mut Vec<String>, p: String) {
        if !p.is_empty() && !pids.contains(&p) {
            pids.push(p);
        }
    }
    let mut pids: Vec<String> = Vec::new();
    if let Ok(out) = Command::new("lsof").args(["-tiTCP", "-sTCP:LISTEN", &format!("tcp:{port}")]).output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                push(&mut pids, line.trim().to_string());
            }
        }
    }
    if pids.is_empty() {
        if let Ok(out) = Command::new("ss").args(["-tlnp", &format!("sport = :{port}")]).output() {
            let text = String::from_utf8_lossy(&out.stdout);
            // Skip fragment 0 (everything before the first "pid=").
            for part in text.split("pid=").skip(1) {
                let num: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !num.is_empty() {
                    push(&mut pids, num);
                }
            }
        }
    }
    pids
}

/// Executable path of `pid`: /proc on Linux, the txt segment via lsof on
/// macOS (there is no /proc there).
#[cfg(unix)]
fn unix_exe_path(pid: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = Command::new("lsof").args(["-a", "-p", pid, "-d", "txt", "-Fn"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(p) = line.strip_prefix('n') {
                if !p.is_empty() {
                    return Some(p.to_string());
                }
            }
        }
        None
    }
}

/// Descendant pids of `pid` (BFS via `pgrep -P`; procps on Linux, stock
/// pgrep on macOS). Best-effort: no pgrep ⇒ no descendants.
#[cfg(unix)]
fn unix_descendants(pid: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut queue = vec![pid.to_string()];
    while let Some(cur) = queue.pop() {
        if let Ok(o) = Command::new("pgrep").args(["-P", &cur]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let c = line.trim().to_string();
                if !c.is_empty() && c != pid && !out.contains(&c) {
                    out.push(c.clone());
                    queue.push(c);
                }
            }
        }
    }
    out
}

fn installed_version_at(install: &Path) -> Option<String> {
    let text = fs::read_to_string(install.join(".version")).ok()?;
    let version = text.trim().to_string();
    (!version.is_empty()).then_some(version)
}

fn log_tail(log: &Path) -> String {
    let t = fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = t.lines().rev().take(4).collect();
    format!("Log: {}", lines.into_iter().rev().collect::<Vec<_>>().join(" | "))
}

fn spawn_server(install: &Path, data: &Path, log: &Path, webview: bool) -> Result<Child> {
    let java = find_java(install).ok_or_else(|| anyhow!("Java runtime not found in {}", install.display()))?;
    fs::create_dir_all(data)?;
    let out = File::create(log)?;
    let err = out.try_clone()?;
    let p = |k: &str, v: &str| format!("-Dsuwayomi.tachidesk.config.server.{k}={v}");
    let mut cmd = Command::new(java);
    cmd.current_dir(install)
        .arg(p("rootDir", &data.to_string_lossy()))
        .arg(p("ip", "127.0.0.1"))
        .arg(p("port", &PORT.to_string()))
        .arg(p("initialOpenInBrowserEnabled", "false"))
        .arg(p("systemTrayEnabled", "false"))
        .arg(p("webUIEnabled", "false"))
        .arg(p("kcefEnabled", if webview { "true" } else { "false" }));
    // Advanced: extra JVM options, e.g. a custom trust store behind a corporate proxy.
    if let Ok(extra) = std::env::var("TACHIPI_JAVA_OPTS") {
        cmd.args(extra.split_whitespace());
    }
    cmd.args(["-jar", "bin/Suwayomi-Server.jar"]).stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
    #[cfg(target_os = "linux")]
    {
        let so = install.join("bin").join("catch_abort.so");
        if so.exists() {
            cmd.env("LD_PRELOAD", so);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // Same crash-guard preload as Linux, macOS spelling (the bundle
        // ships the .dylib when it ships the guard at all; absent = no-op).
        let dylib = install.join("bin").join("catch_abort.dylib");
        if dylib.exists() {
            cmd.env("DYLD_INSERT_LIBRARIES", dylib);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(cmd.spawn()?)
}

/// Resolve local-dev Suwayomi sources: the newest shadow jar in the fork's
/// build dir (`TACHIPI_LOCAL_SUWAYOMI_JAR`, or `TACHIPI_LOCAL_SUWAYOMI_JAR_DIR`)
/// plus a local JRE (`TACHIPI_LOCAL_SUWAYOMI_JRE`, the JRE from an existing
/// managed install, or `TACHIPI_LOCAL_SUWAYOMI_JRE_FALLBACK`).
fn local_dev_source() -> Result<(PathBuf, PathBuf)> {
    let jar = std::env::var_os("TACHIPI_LOCAL_SUWAYOMI_JAR")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            let dir = local_suwayomi_jar_dir()?;
            fs::read_dir(dir)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().map(|e| e == "jar").unwrap_or(false)
                        && p.file_name().map(|n| n.to_string_lossy().starts_with("Suwayomi-Server-")).unwrap_or(false)
                })
                .max_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH))
        })
        .ok_or_else(|| anyhow!("local Suwayomi jar not found — set TACHIPI_LOCAL_SUWAYOMI_JAR or TACHIPI_LOCAL_SUWAYOMI_JAR_DIR (run :server:shadowJar in Suwayomi-Server first)"))?;
    // A usable JRE root has java.exe under bin/ (plain JRE/JDK layout) —
    // find_java() instead expects an *install* dir with jre/bin beneath it.
    let has_java = |p: &Path| {
        let name = if cfg!(windows) { "java.exe" } else { "java" };
        p.join("bin").join(name).exists() || find_java(p).is_some()
    };
    let installed_jre = dirs::data_dir().unwrap_or_default().join("TachiPi").join("suwayomi").join("jre");
    let jre = std::env::var_os("TACHIPI_LOCAL_SUWAYOMI_JRE")
        .map(PathBuf::from)
        .filter(|p| has_java(p))
        .or_else(|| has_java(&installed_jre).then_some(installed_jre))
        .or_else(|| local_suwayomi_jre_fallback().filter(|p| has_java(p)))
        .ok_or_else(|| anyhow!("local JRE not found — set TACHIPI_LOCAL_SUWAYOMI_JRE"))?;
    Ok((jar, jre))
}

/// Stage a local Suwayomi build (jar + JRE) into
/// `extract-tmp`, verify the layout, then swap it into `<root>/suwayomi`
/// using the same rename dance as the release path. The live install is
/// only touched after staging + verification succeed.
fn do_install_local_dev(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let (jar, jre) = local_dev_source()?;
    fs::create_dir_all(root)?;
    let tmp = root.join("extract-tmp");
    let install = root.join("suwayomi");
    let old_install = root.join("suwayomi-old");
    let top = tmp.join("Suwayomi-Server");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&old_install);
    fs::create_dir_all(top.join("bin"))?;
    set(status, Status::Installing { msg: format!("Staging local server {} …", jar.display()), frac: 0.4 });
    fs::copy(&jar, top.join("bin").join("Suwayomi-Server.jar"))?;
    set(status, Status::Installing { msg: "Staging local JRE …".into(), frac: 0.6 });
    copy_tree(&jre, &top.join("jre"), status)?;
    if find_java(&top).is_none() || !top.join("bin").join("Suwayomi-Server.jar").exists() {
        return Err(anyhow!("the local Suwayomi build has an unexpected layout (jar: {})", jar.display()));
    }
    let had_old = install.exists();
    if had_old {
        fs::rename(&install, &old_install)?;
    }
    if let Err(e) = fs::rename(&top, &install) {
        if had_old {
            let _ = fs::rename(&old_install, &install);
        }
        return Err(anyhow!("installing the local server failed: {e}"));
    }
    let _ = fs::remove_dir_all(&tmp);
    fs::write(install.join(".version"), VERSION)?;
    let _ = fs::remove_dir_all(&old_install);
    Ok(())
}

/// Recursively copy `src` to `dst` with progress ticks (used by the dev
/// local install for the JRE tree).
fn copy_tree(src: &Path, dst: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    fs::create_dir_all(dst)?;
    let mut total = 0u64;
    let mut count = 0u64;
    let mut stack = vec![src.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d)?.flatten() {
            let p = e.path();
            if p.is_dir() {
                let rel = p.strip_prefix(src).unwrap_or(&p).to_path_buf();
                fs::create_dir_all(dst.join(&rel))?;
                stack.push(p);
            } else {
                total += 1;
            }
        }
    }
    let mut stack = vec![src.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d)?.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(src).unwrap_or(&p).to_path_buf();
                if let Some(par) = dst.join(&rel).parent() {
                    fs::create_dir_all(par)?;
                }
                fs::copy(&p, dst.join(&rel))?;
                count += 1;
                if count % 100 == 0 && total > 0 {
                    set(status, Status::Installing { msg: "Staging local JRE …".into(), frac: 0.6 + 0.35 * (count as f32 / total as f32) });
                }
            }
        }
    }
    Ok(())
}

fn do_install(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    // Local-dev opt-in (TACHIPI_LOCAL_SUWAYOMI=1): stage the local
    // Suwayomi build; skip the GitHub release download, SHA pin and
    // asset-suffix checks entirely.
    if local_dev_suwayomi() {
        return do_install_local_dev(root, status);
    }
    // The dev override is consulted FIRST: on a platform with no pinned
    // asset (e.g. linux/aarch64) a TACHIPI_SUWAYOMI_URL build must still be
    // installable — asset_suffix() erroring first made the override's
    // error-message remedy unreachable there.
    let dev_override = std::env::var_os("TACHIPI_SUWAYOMI_URL").is_some();
    let url = match std::env::var("TACHIPI_SUWAYOMI_URL") {
        Ok(u) => u,
        Err(_) => {
            let suffix = asset_suffix()?;
            format!("https://github.com/{RELEASE_REPO}/releases/download/{VERSION}/Suwayomi-Server-{ASSET_VERSION}-{suffix}")
        }
    };
    if !dev_override && pinned_sha256_for(std::env::consts::OS, std::env::consts::ARCH).is_none() {
        return Err(anyhow!(
            "there is no pinned TachiPi-fork server artifact for {}/{arch} yet (release {VERSION}); \
             run your own server and choose \"My own server\" in Settings, or set TACHIPI_SUWAYOMI_URL for a dev build",
            std::env::consts::OS,
            arch = std::env::consts::ARCH
        ));
    }
    fs::create_dir_all(root)?;
    let archive = root.join("download.part");
    let tmp = root.join("extract-tmp");
    let install = root.join("suwayomi");
    let old_install = root.join("suwayomi-old");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&old_install);
    // NOTE: the live install dir is deliberately NOT removed up front. It is
    // swapped only after download + SHA check + layout verification succeed,
    // so any failure leaves the previous working install intact.

    // download (0% - 80%), hashing incrementally so the ~330 MB archive is
    // verified before extraction without ever being held in memory.
    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(&url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let want_sha = pinned_sha256();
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
            return Err(anyhow!("downloaded Suwayomi archive failed its SHA-256 check (expected {want}, got {got}) — please try again"));
        }
    }

    // unpack into a temp folder, then move the single top-level folder into place (80% - 100%)
    fs::create_dir_all(&tmp)?;
    set(status, Status::Installing { msg: "Unpacking…".into(), frac: 0.8 });
    if url_is_zip(&url) {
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
        let rd = CountingReader { total: f.metadata()?.len(), inner: f, count: 0, last: Instant::now(), status: status.clone() };
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(rd));
        ar.set_preserve_permissions(true);
        ar.unpack(&tmp)?;
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&tmp)?.flatten().map(|e| e.path()).collect();
    let top = if dirs.len() == 1 && dirs[0].is_dir() { dirs.remove(0) } else { tmp.clone() };
    // Verify the new package layout BEFORE touching the live install.
    if find_java(&top).is_none() || !top.join("bin").join("Suwayomi-Server.jar").exists() {
        return Err(anyhow!("the downloaded package has an unexpected layout"));
    }
    // Swap: old install aside, new install in, old deleted. A rename failure
    // at this point is reported with the old install restored best-effort.
    let had_old = install.exists();
    if had_old {
        fs::rename(&install, &old_install)?;
    }
    if let Err(e) = fs::rename(&top, &install) {
        if had_old {
            let _ = fs::rename(&old_install, &install);
        }
        return Err(anyhow!("installing the downloaded server failed: {e}"));
    }
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_file(&archive);
    fs::write(install.join(".version"), VERSION)?;
    let _ = fs::remove_dir_all(&old_install);
    // Archive modes are not always preserved (zip without unix_mode
    // entries, dev-override URLs): make the launcher executable anyway,
    // the same post-install rescue sync.rs applies to its engine binary.
    #[cfg(unix)]
    if let Some(java) = find_java(&install) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&java, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn pinned_sha256_matches_fork_tachipi_7_digests() {
        assert_eq!(pinned_sha256_for("windows", "x86_64"), Some("1742841abf350352471bc6887fec11ed93b5893bbe8dfe8dff733c3b4eae5e21"));
        assert_eq!(pinned_sha256_for("linux", "x86_64"), Some("587e7cab1b6fbc21ff6d2d9a28e231ce2f5dd042d11d88cdf86a7d70f94ccf0c"));
        assert_eq!(pinned_sha256_for("macos", "aarch64"), Some("1606bc1eb61a000bf8d4a7754254cbe6ffefd52ef2dc302bacf0708498ddc7c9"));
        assert_eq!(pinned_sha256_for("macos", "x86_64"), Some("774c680c4d182f55e6639ed5c5c5c4e87777b7ad2b862ddd77474037bdfc42bc"));
        assert_eq!(pinned_sha256_for("windows", "aarch64"), None);
    }

    #[test]
    fn installed_version_reads_marker_and_detects_mismatch() {
        let root = std::env::temp_dir().join(format!("tachipi-version-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let install = root.join("suwayomi");
        fs::create_dir_all(install.join("bin")).unwrap();
        let m = ServerManager::with_root(root.clone());
        assert_eq!(m.installed_version(), None);
        fs::write(install.join(".version"), format!("{VERSION}\n")).unwrap();
        assert_eq!(m.installed_version().as_deref(), Some(VERSION));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn installer_flag_roundtrip() {
        let root = std::env::temp_dir().join(format!("tachipi-flag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let m = ServerManager::with_root(root.clone());
        // Only assert absence when no system marker leaked in from a real install.
        if m.installer_setup_request().is_none() {
            fs::create_dir_all(&root).unwrap();
            fs::write(m.root.join(INSTALLER_FLAG), "windows:0.4.3:123\n").unwrap();
            assert_eq!(m.installer_setup_request().as_deref(), Some("windows:0.4.3:123"));
            m.clear_installer_setup_requests();
            assert!(!m.root.join(INSTALLER_FLAG).exists());
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// Verifies the Windows .zip package unpacks to the layout the launcher expects (runs on any OS).
    #[test]
    #[ignore]
    fn windows_zip_layout() {
        let root = std::env::temp_dir().join(format!("tachipi-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        std::env::set_var("TACHIPI_SUWAYOMI_URL", format!("https://github.com/{RELEASE_REPO}/releases/download/{VERSION}/Suwayomi-Server-{ASSET_VERSION}-windows-x64.zip"));
        let status = Arc::new(Mutex::new(Status::NotInstalled));
        let r = do_install(&root, &status);
        let inst = root.join("suwayomi");
        // On non-Windows hosts the final java lookup (java vs java.exe) is expected to complain.
        if cfg!(windows) { r.unwrap(); } else { assert!(r.is_err()); }
        assert!(inst.join("jre/bin/java.exe").exists(), "missing java.exe");
        assert!(inst.join("jre/bin/javaw.exe").exists());
        assert!(inst.join("bin/Suwayomi-Server.jar").exists(), "missing server jar");
        let _ = fs::remove_dir_all(&root);
    }
}
