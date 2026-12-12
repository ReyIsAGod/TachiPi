//! Anime playback via a pinned mpv build downloaded ONLY through the
//! in-app Install button (like Suwayomi/Syncthing — nothing bundled).
//! Windows: embedded via `--wid` child HWND. Other platforms: own window,
//! still driven over IPC. Drive mpv with JSON IPC over a named pipe
//! (Windows) / unix socket; emit `player-changed` events to the frontend.
use anyhow::{anyhow, Result};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Pinned mpv (official first-party CI build, `git-release` tag rolling).
#[allow(dead_code)]
pub const MPV_VERSION: &str = "v0.42.0-dev-g97f1d5071-47133079861";
const MPV_SHA_WIN64: &str = "14db374263824eb7dd3a3e475750d70cb715f7b91c1f9005a882b6246fae3305";
/// Pinned ffmpeg (BtbN `latest` tag build; rolling — SHA verified at install).
pub const FFMPEG_SHA_WIN64: &str = "57a5e49acc6388a2316baeef5ff964c9145e917c71cdc652802b2dec0038f5f0";
pub const FFMPEG_ASSET_WIN64: &str = "ffmpeg-master-latest-win64-gpl.zip";
/// uosc 5.13.0 (tomasklaen/uosc, MIT) — proximity-based mpv UI, used in
/// fullscreen. Pinned by SHA-256 of the release zip; unpacked into
/// `<player>/portable_config/` at install time (scripts/uosc + fonts),
/// with a TachiPi `script-opts/uosc.conf`. Requires mpv ≥ 0.33 (we pin
/// a 0.42-dev build). Only loaded when the dir exists (older installs
/// without it spawn mpv exactly as before).
#[allow(dead_code)]
pub const UOSC_VERSION: &str = "5.13.0";
pub const UOSC_SHA256: &str = "4be9da3289285300fa374496c3f1bfd7bb20ac08e890d25bd5a06b28eebe4882";
pub const UOSC_URL: &str = "https://github.com/tomasklaen/uosc/releases/download/5.13.0/uosc.zip";

/// TachiPi-tuned uosc config (script-opts/uosc.conf). The embedded player
/// never sets mpv's own `fullscreen` property (the Tauri window goes
/// fullscreen and the host child HWND follows), so uosc is configured for
/// the windowed surface it actually renders on: generous proximity zones
/// plus `*_persistency` so the timeline/controls/top bar stay visible
/// while paused and flash on file load — the UI must never be purely
/// cursor-proximity or a mid-screen cursor leaves bare video with no
/// controls (the "no ui in fullscreen" report). `autohide=yes` lets mpv
/// hide the cursor together with the UI after inactivity.
pub const UOSC_CONF: &str = r#"# TachiPi — uosc config (proximity UI for the embedded player)
proximity_in=80
proximity_out=200
animation_duration=120
# Keep chrome visible while paused (scrubbing); a minimized progress
# line remains otherwise. (Keys verified against uosc 5.13.0 defaults —
# unknown keys are ignored with a log warning.)
timeline_persistency=paused
controls_persistency=paused
volume_persistency=paused
top_bar_persistency=paused
timeline_size=44
timeline_step=5
progress=fullscreen
progress_size=3
# Slim controls above the timeline; space pushes fullscreen button right.
controls=menu,gap,<video,audio>subtitles,<has_many_audio>audio,gap,space,prev,play-pause,next,gap,speed,space,fullscreen
controls_size=34
controls_margin=10
controls_spacing=4
volume_size=44
top_bar=no-border
top_bar_size=36
top_bar_title=yes
top_bar_controls=right
autohide=yes
pause_indicator=flash
adjust_osd_margins=yes
"#;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    NotInstalled,
    Installing { msg: String, frac: f32 },
    Ready,
    Failed(String),
}

fn set(s: &Arc<Mutex<Status>>, v: Status) {
    *s.lock().unwrap() = v;
}

pub struct PlayerManager {
    pub status: Arc<Mutex<Status>>,
    child: Arc<Mutex<Option<Child>>>,
    root: PathBuf,
    ipc_name: Arc<Mutex<String>>,
    stop_requested: Arc<AtomicBool>,
    /// Embedded-video child HWND (as isize; 0 = none). Windows only.
    video_hwnd: Arc<Mutex<isize>>,
    /// IPC write lock (no persistent connection held here anymore).
    ///
    /// DESIGN (proven by probe against the real mpv binary, Todo round 7):
    /// mpv's IPC pipe is single-instance and its per-client thread services
    /// a connection reliably only until the first pause; after that, writes
    /// on the long-lived duplex connection block forever (pipe buffer full,
    /// mpv stopped reading that client) — pause permanently wedged every
    /// control, and unpausing was impossible. A FRESH short-lived
    /// connection per command works instantly even after pause (17 ms
    /// reply). So: the observer keeps one long-lived connection purely for
    /// draining property events, and EVERY command (`command()`) opens a
    /// fresh duplex connection, writes, reads the reply, closes. Replies
    /// are per-connection in mpv, which is exactly why the fresh
    /// connection must read its own reply — and it does.
    ipc_writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    /// Playback session counter, bumped on every open/stop. Observers from
    /// a previous episode must not emit (or save progress) once a new
    /// episode has started — their events would seek/progress the wrong video.
    session: Arc<std::sync::atomic::AtomicU64>,
}

impl PlayerManager {
    pub fn new() -> Self {
        let root = dirs::data_dir().unwrap_or_else(|| ".".into()).join("TachiPi");
        Self::with_root(root)
    }
    pub fn with_root(root: PathBuf) -> Self {
        let m = Self {
            status: Arc::new(Mutex::new(Status::NotInstalled)),
            child: Arc::new(Mutex::new(None)),
            root,
            ipc_name: Arc::new(Mutex::new(String::new())),
            stop_requested: Arc::new(AtomicBool::new(false)),
            video_hwnd: Arc::new(Mutex::new(0)),
            ipc_writer: Arc::new(Mutex::new(None)),
            session: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        };
        if m.installed() {
            *m.status.lock().unwrap() = Status::Ready;
        }
        m
    }
    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    pub fn install_dir(&self) -> PathBuf {
        self.root.join("player")
    }
    pub fn log_path(&self) -> PathBuf {
        self.root.join("player.log")
    }
    pub fn mpv_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
        let d = self.install_dir();
        for cand in [d.join(name), d.join("mpv").join(name)] {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path().join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        None
    }
    /// mpv config dir carrying uosc (scripts/uosc + script-opts), if the
    /// installer unpacked it. Present ⇒ spawn with --config-dir so uosc
    /// autoloads; absent ⇒ legacy spawn (no config dir change).
    pub fn uosc_config_dir(&self) -> Option<PathBuf> {
        let d = self.install_dir().join("portable_config");
        if d.join("scripts").join("uosc").join("main.lua").exists() {
            // Self-heal the tuned conf for installs unpacked before the
            // persistency/flash options existed: without them a stale
            // proximity-only conf leaves fullscreen with no visible UI.
            // Cheap existence+content check on the spawn path; write only
            // when the on-disk conf differs from the pinned one.
            let opts = d.join("script-opts").join("uosc.conf");
            let stale = fs::read_to_string(&opts).map(|c| c != UOSC_CONF).unwrap_or(true);
            if stale {
                let _ = fs::create_dir_all(opts.parent().unwrap_or(&d));
                let _ = fs::write(&opts, UOSC_CONF);
            }
            Some(d)
        } else {
            None
        }
    }

    pub fn ffmpeg_binary(&self) -> Option<PathBuf> {
        let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let d = self.install_dir();
        for cand in [d.join(name), d.join("ffmpeg").join("bin").join(name), d.join("bin").join(name)] {
            if cand.exists() {
                return Some(cand);
            }
        }
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                for cand in [e.path().join("bin").join(name), e.path().join(name)] {
                    if cand.exists() {
                        return Some(cand);
                    }
                }
            }
        }
        None
    }
    pub fn installed(&self) -> bool {
        self.mpv_binary().is_some()
    }

    pub fn install(&self) {
        if matches!(self.status(), Status::Installing { .. }) {
            return;
        }
        set(&self.status, Status::Installing { msg: "Preparing…".into(), frac: 0.0 });
        let (status, root) = (self.status.clone(), self.root.clone());
        std::thread::spawn(move || match do_install(&root, &status) {
            Ok(()) => set(&status, Status::Ready),
            Err(e) => {
                let _ = fs::remove_dir_all(root.join("player"));
                set(&status, Status::Failed(format!("Install failed: {e}")));
            }
        });
    }

    /// Kill the mpv child only. The embedded host window SURVIVES so the
    /// next `open()` (episode switch) reuses it — `open()` calls this first,
    /// and destroying the host there raced the caller-side UI-thread
    /// creation that feeds `--wid` (mpv then found a dead HWND and opened
    /// its own window).
    fn stop_child(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.session.fetch_add(1, Ordering::SeqCst);
        // Drop the persistent IPC writer first: it holds the pipe open, and
        // shutting it down promptly unblocks the observer read loop.
        *self.ipc_writer.lock().unwrap() = None;
        // Clear the pipe name too: a stale name made the next command()
        // open a dead pipe ("player IPC connect failed: … os error 2")
        // instead of reporting "player is not running".
        *self.ipc_name.lock().unwrap() = String::new();
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Current playback session (see `session` field). Observers capture it
    /// at spawn and go silent once it changes.
    pub fn session(&self) -> u64 {
        self.session.load(Ordering::SeqCst)
    }

    pub fn stop_process(&self) {
        self.stop_child();
        self.destroy_video_host();
    }

    /// Create (once) the child HWND mpv renders into, parented to the main
    /// window. Must be called on the UI thread; returns the HWND, or 0 when
    /// hosting is unavailable (mpv then opens its own window).
    #[cfg(windows)]
    pub fn ensure_video_host(&self, parent_hwnd: isize) -> isize {
        ensure_video_host_impl(self, parent_hwnd)
    }
    #[cfg(not(windows))]
    pub fn ensure_video_host(&self, _parent_hwnd: isize) -> isize {
        0
    }

    /// Current embedded-video host HWND (0 = none). Read-only: unlike
    /// `ensure_video_host`, this never creates a window — `open()` calls it
    /// from a blocking-pool thread, and a window created there belongs to a
    /// thread with no message loop, so mpv renders to a surface that never
    /// paints (the "mpv opens its own window" bug). Creation happens on the
    /// UI thread via `ensure_video_host` before `open()` is called.
    pub fn video_host(&self) -> isize {
        *self.video_hwnd.lock().unwrap()
    }

    /// Move/resize the embedded video window to `bounds` (client coords of
    /// the main window). No-op when no host exists (standalone mpv).
    pub fn layout_video_host(&self, parent_hwnd: isize, bounds: (i32, i32, i32, i32)) {
        #[cfg(windows)]
        layout_video_host_impl(&self.video_hwnd, parent_hwnd, bounds);
        #[cfg(not(windows))]
        let _ = (parent_hwnd, bounds);
    }

    fn destroy_video_host(&self) {
        #[cfg(windows)]
        destroy_video_host_impl(&self.video_hwnd);
    }

    pub fn ipc_name(&self) -> String {
        self.ipc_name.lock().unwrap().clone()
    }
    fn set_ipc(&self, v: String) {
        *self.ipc_name.lock().unwrap() = v;
    }
}

fn mpv_asset() -> Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok((
            "mpv-v0.42.0-dev-g97f1d5071-47133079861-x86_64-pc-windows-msvc.zip",
            MPV_SHA_WIN64,
        )),
        (o, a) => Err(anyhow!(
            "the pinned mpv player build is Windows x64 only for now ({o}/{a}); anime playback is unavailable on this platform"
        )),
    }
}

fn download(url: &str, dest: &Path, status: &Arc<Mutex<Status>>, lo: f32, hi: f32) -> Result<()> {
    let client = reqwest::blocking::Client::builder().connect_timeout(Duration::from_secs(30)).timeout(None).user_agent("TachiPi/0.1").build()?;
    let mut resp = client.get(url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut f = File::create(dest)?;
    let mut buf = vec![0u8; 256 * 1024];
    let (mut done, mut last) = (0u64, Instant::now());
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            let frac = if total > 0 { lo + (hi - lo) * (done as f32 / total as f32) } else { lo };
            set(status, Status::Installing { msg: format!("Downloading… {} / {} MB", done >> 20, total >> 20), frac });
        }
    }
    if total > 0 && done < total {
        return Err(anyhow!("download was cut short"));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(crate::sha256::hex(&bytes))
}

fn unpack_zip(archive: &Path, tmp: &Path) -> Result<()> {
    fs::create_dir_all(tmp)?;
    let mut ar = zip::ZipArchive::new(File::open(archive)?)?;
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
        }
        let _ = n;
    }
    Ok(())
}

fn do_install(root: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let (mpv_file, mpv_sha) = mpv_asset()?;
    let mpv_url = std::env::var("TACHIPI_MPV_URL").unwrap_or_else(|_| {
        format!("https://github.com/mpv-player/mpv/releases/download/git-release/{mpv_file}")
    });
    let ffmpeg_url = std::env::var("TACHIPI_FFMPEG_URL")
        .unwrap_or_else(|_| format!("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/{FFMPEG_ASSET_WIN64}"));
    fs::create_dir_all(root)?;
    let install = root.join("player");
    let tmp = root.join("player-tmp");
    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&install);
    fs::create_dir_all(&tmp)?;
    fs::create_dir_all(&install)?;

    // mpv (pinned, SHA-256 verified)
    let mpv_zip = tmp.join("mpv.zip");
    download(&mpv_url, &mpv_zip, status, 0.0, 0.35)?;
    if sha256_file(&mpv_zip)? != mpv_sha {
        return Err(anyhow!("downloaded mpv package failed its SHA-256 check — please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking mpv…".into(), frac: 0.35 });
    let mpv_tmp = tmp.join("mpv");
    unpack_zip(&mpv_zip, &mpv_tmp)?;
    // flatten single top folder if present
    let mpv_top = single_top(&mpv_tmp);
    let mpv_name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
    for name in [mpv_name, "mpv.com"] {
        let src = find_file(&mpv_top, name).unwrap_or_else(|| mpv_top.join(name));
        if src.exists() {
            let _ = fs::copy(&src, install.join(name));
        }
    }
    if !install.join(mpv_name).exists() {
        return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
    }

    // ffmpeg (SHA-256 verified when the pin matches this platform build)
    set(status, Status::Installing { msg: "Downloading ffmpeg…".into(), frac: 0.45 });
    let ff_zip = tmp.join("ffmpeg.zip");
    download(&ffmpeg_url, &ff_zip, status, 0.45, 0.9)?;
    let got = sha256_file(&ff_zip)?;
    if cfg!(all(windows, target_arch = "x86_64")) && got != FFMPEG_SHA_WIN64 {
        return Err(anyhow!("downloaded ffmpeg package failed its SHA-256 check — please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking ffmpeg…".into(), frac: 0.92 });
    let ff_tmp = tmp.join("ffmpeg");
    unpack_zip(&ff_zip, &ff_tmp)?;
    let ff_top = single_top(&ff_tmp);
    let ff_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(src) = find_file(&ff_top, ff_name) {
        let dest = install.join("ffmpeg").join("bin").join(ff_name);
        if let Some(p) = dest.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = fs::copy(&src, &dest);
    }
    // uosc (proximity UI for fullscreen) — best-effort: a failed uosc
    // download must not fail the whole player install.
    set(status, Status::Installing { msg: "Installing uosc UI…".into(), frac: 0.93 });
    match install_uosc(root, &install, status) {
        Ok(()) => {}
        Err(e) => {
            let _ = writeln_log(root, &format!("uosc install skipped: {e}"));
        }
    }
    let _ = fs::remove_dir_all(&tmp);
    set(status, Status::Installing { msg: "Almost done…".into(), frac: 1.0 });
    Ok(())
}

fn writeln_log(root: &Path, msg: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(root.join("player.log"))?;
    writeln!(f, "[tachipi] {msg}")
}

/// Download + verify + unpack uosc into `<install>/portable_config/`
/// (scripts/uosc, fonts) and write the TachiPi script-opts/uosc.conf.
/// Idempotent-ish: re-running replaces the script tree; env override
/// `TACHIPI_UOSC_URL` skips the SHA pin (dev builds).
fn install_uosc(root: &Path, install: &Path, status: &Arc<Mutex<Status>>) -> Result<()> {
    let _ = root;
    let url = std::env::var("TACHIPI_UOSC_URL").unwrap_or_else(|_| UOSC_URL.to_string());
    let dev_override = std::env::var_os("TACHIPI_UOSC_URL").is_some();
    let tmpz = install.join("uosc.zip.part");
    download(&url, &tmpz, status, 0.93, 0.97)?;
    if !dev_override && sha256_file(&tmpz)? != UOSC_SHA256 {
        let _ = fs::remove_file(&tmpz);
        return Err(anyhow!("uosc package failed its SHA-256 check"));
    }
    let cfg = install.join("portable_config");
    let xtmp = install.join("uosc-tmp");
    let _ = fs::remove_dir_all(&xtmp);
    unpack_zip(&tmpz, &xtmp)?;
    // Zip roots: scripts/uosc/…, fonts/…
    for sub in ["scripts", "fonts"] {
        let src = xtmp.join(sub);
        if src.exists() {
            let dst = cfg.join(sub);
            let _ = fs::remove_dir_all(&dst);
            if let Some(p) = dst.parent() {
                let _ = fs::create_dir_all(p);
            }
            copy_dir(&src, &dst)?;
        }
    }
    let _ = fs::remove_dir_all(&xtmp);
    let _ = fs::remove_file(&tmpz);
    let opts = cfg.join("script-opts");
    fs::create_dir_all(&opts)?;
    fs::write(opts.join("uosc.conf"), UOSC_CONF)?;
    if !cfg.join("scripts").join("uosc").join("main.lua").exists() {
        return Err(anyhow!("uosc package has an unexpected layout (no scripts/uosc/main.lua)"));
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)?.flatten() {
        let p = e.path();
        let d = dst.join(e.file_name());
        if p.is_dir() {
            copy_dir(&p, &d)?;
        } else {
            fs::copy(&p, &d)?;
        }
    }
    Ok(())
}

fn single_top(dir: &Path) -> PathBuf {
    if let Ok(rd) = fs::read_dir(dir) {
        let entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        if entries.len() == 1 && entries[0].is_dir() {
            return entries[0].clone();
        }
    }
    dir.to_path_buf()
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = find_file(&p, name) {
                    return Some(f);
                }
            }
        }
    }
    None
}


// ---------- mpv process control (JSON IPC) ----------

impl PlayerManager {
    /// Spawn mpv embedded in `parent_hwnd` (Windows) or as its own window.
    /// `mpv_args` are extension-supplied (Aniyomi `Video.mpvArgs`) — callers
    /// must pass them through `source::filter_mpv_args` first. `sub_tracks` /
    /// `audio_tracks` are external track URLs added on load.
    pub fn open(&self, url: &str, headers: &[(String, String)], mpv_args: &[(String, String)], sub_tracks: &[String], audio_tracks: &[String], start_secs: f64, parent_hwnd: Option<isize>, bounds: Option<(i32, i32, i32, i32)>) -> Result<()> {
        let bin = self.mpv_binary().ok_or_else(|| anyhow!("mpv player is not installed — install it from Settings → Anime"))?;
        // Kill the previous mpv but KEEP the host window (see stop_child).
        self.stop_child();
        // Fresh session + fresh pipe name per spawn (Todo.md: after an
        // Esc-killed fullscreen session the next open sat on "Starting
        // player…" forever). A wedged previous mpv could still own the
        // old pipe name, and the old observer could still hold its read
        // half; a unique name + cleared writer guarantees the new duplex
        // connects to THIS instance.
        self.stop_requested.store(false, Ordering::SeqCst);
        *self.ipc_writer.lock().unwrap() = None;
        let ipc = ipc_address_unique();
        self.set_ipc(ipc.clone());
        if let Some(p) = self.log_path().parent() {
            let _ = fs::create_dir_all(p);
        }
        let log = File::create(self.log_path()).ok();
        let mut cmd = Command::new(&bin);
        cmd.arg("--idle=yes")
            .arg("--keep-open=yes");
        // --no-config is only for legacy installs without uosc. PROBE-PROVEN
        // (against the pinned mpv + this install's logs): --no-config makes
        // mpv silently skip ALL scripts — including the explicit
        // --config-dir/--script uosc load below — so fullscreen had no UI
        // at all. With a portable_config present we must NOT pass it: mpv
        // autoloads scripts/uosc + script-opts from the config dir.
        let has_uosc_cfg = self.uosc_config_dir().is_some();
        if !has_uosc_cfg {
            cmd.arg("--no-config");
        }
        cmd.arg("--input-terminal=no")
            // uosc registers its mouse zones as `force` key-binding groups
            // (mbtn_left/wheel via mp.set_key_bindings(..., 'force')) —
            // script bindings that work independently of default bindings.
            // Defaults stay OFF so plain clicks/wheel never fight the HTML
            // chrome or the zones; --input-vo-keyboard=yes (the default,
            // stated explicitly) is what delivers VO-window mouse/keyboard
            // events to those groups at all.
            .arg("--input-default-bindings=no")
            .arg("--input-vo-keyboard=yes")
            .arg(format!("--input-ipc-server={ipc}"));
        // uosc proximity UI (fullscreen): loaded via the portable config
        // dir when the installer unpacked it. mpv's built-in OSC is always
        // disabled — uosc replaces it; without uosc the HTML chrome drives.
        // Lazy uosc install for pre-uosc player installs: fetch once in the
        // background; this spawn proceeds without it if absent.
        if self.uosc_config_dir().is_none() {
            let root = self.root.clone();
            let install = self.install_dir();
            std::thread::spawn(move || {
                let status = Arc::new(Mutex::new(Status::Ready));
                if let Err(e) = install_uosc(&root, &install, &status) {
                    let _ = writeln_log(&root, &format!("uosc lazy install skipped: {e}"));
                } else {
                    let _ = writeln_log(&root, "uosc installed (lazy)");
                }
            });
        }
        if let Some(cfgdir) = self.uosc_config_dir() {
            // --config-dir alone autoloads scripts/uosc (+ script-opts)
            // when --no-config is absent (probe-proven; with --no-config
            // mpv skips every script silently). The explicit directory-form
            // --script is kept as belt-and-braces: the file form
            // (scripts/uosc/main.lua) dies on `require("lib/std")` resolving
            // against the exe dir (probe-proven in round 9).
            cmd.arg(format!("--config-dir={}", cfgdir.display()))
                .arg(format!("--script={}", cfgdir.join("scripts").join("uosc").display()));
        }
        cmd.arg("--script-opts=osdbar=no")
            .arg("--osd-bar=no")
            .arg("--osc=no");
        // Embedded playback: render into our child host window (--wid).
        // FALLBACK: when no parent HWND is available or host creation
        // failed, mpv opens its own window (still IPC-driven) — embedding
        // into the top-level Tauri HWND was the old bug (video hidden
        // under WebView2; see ensure_video_host_impl).
        // NOTE: read-only here — the host window must be CREATED on the UI
        // thread by the caller (see video_host()); creating it on this
        // blocking thread produced orphan windows mpv silently abandoned.
        let host_hwnd = parent_hwnd.unwrap_or(0);
        let embedded = host_hwnd != 0 && self.video_host() != 0;
        if embedded {
            if let Some(b) = bounds {
                self.layout_video_host(host_hwnd, b);
            }
            cmd.arg(format!("--wid={}", self.video_hwnd.lock().unwrap()));
        } else {
            cmd.arg("--geometry=960x540");
        }
        if !headers.is_empty() {
            let joined = headers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join(",");
            cmd.arg(format!("--http-header-fields={joined}"));
        }
        // Extension mpv options (pre-filtered): `--key=value` before the URL.
        for (k, v) in mpv_args {
            let k = k.trim().trim_start_matches('-');
            if k.is_empty() {
                continue;
            }
            if v.is_empty() {
                cmd.arg(format!("--{k}"));
            } else {
                cmd.arg(format!("--{k}={v}"));
            }
        }
        // NOTE: --sub-add is NOT a valid mpv option (it's an IPC command);
        // passing it made mpv exit fatally before rendering anything —
        // every episode with subtitle tracks (streamed or downloaded)
        // failed to play. The CLI list options are --sub-files-append /
        // --audio-files-append. A bogus track URL then fails soft (track
        // skipped) instead of killing playback.
        for u in sub_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--sub-files-append={u}"));
            }
        }
        for u in audio_tracks {
            if !u.trim().is_empty() {
                cmd.arg(format!("--audio-files-append={u}"));
            }
        }
        if start_secs > 0.5 {
            cmd.arg(format!("--start={:.1}", start_secs));
        }
        cmd.arg(url);
        cmd.stdin(Stdio::null());
        if let Some(mut f) = log {
            // Embedding outcome into the same log mpv writes to — makes a
            // silent standalone fallback diagnosable after the fact.
            let _ = writeln!(f, "[tachipi] mpv embedded={} parent_hwnd={} host={}", embedded, host_hwnd, self.video_hwnd.lock().unwrap());
            let err = f.try_clone().unwrap_or_else(|_| File::create("nul").unwrap());
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(err));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let child = cmd.spawn()?;
        *self.child.lock().unwrap() = Some(child);
        Ok(())
    }

    pub fn command(&self, cmd: &[serde_json::Value]) -> Result<()> {
        let ipc = self.ipc_name();
        if ipc.is_empty() {
            return Err(anyhow!("player is not running"));
        }
        let line = serde_json::json!({ "command": cmd }).to_string() + "\n";
        // Fresh short-lived connection per command (see ipc_writer docs):
        // connect -> write -> read reply -> close. A wedged long-lived
        // connection can never take controls down with it. Serialised by
        // the lock so concurrent commands don't interleave.
        let _guard = self.ipc_writer.lock().map_err(|_| anyhow!("player IPC lock poisoned"))?;
        // Bounded connect retry: right after spawn (episode switch) the
        // pipe may not exist yet ("os error 2"). Retry ~2.5s before giving up.
        let (mut rd, mut wr) = {
            let deadline = Instant::now() + Duration::from_millis(2500);
            let mut last_err: Option<anyhow::Error> = None;
            let mut conn = None;
            while Instant::now() < deadline {
                match connect_ipc_duplex(&ipc) {
                    Ok(c) => { conn = Some(c); break; }
                    Err(e) => { last_err = Some(e); std::thread::sleep(Duration::from_millis(50)); }
                }
            }
            match conn {
                Some(c) => c,
                None => return Err(anyhow!("player IPC connect failed: {}", last_err.map(|e| e.to_string()).as_deref().unwrap_or("pipe not found"))),
            }
        };
        wr.write_all(line.as_bytes()).map_err(|e| anyhow!("player IPC write failed: {e}"))?;
        // Drain the reply (best-effort, short): mpv replies with one JSON
        // line per command. Reading it also proves liveness and frees
        // mpv's writer. Bounded: read at most one line, and only while
        // data is already available-ish — a blocking read here is fine
        // because every mpv command replies; if it never does, the
        // session is dead anyway and the caller surfaces an error via
        // the next command. Use a short manual poll via read() retries.
        let mut buf = vec![0u8; 4096];
        let mut acc = String::new();
        for _ in 0..40 {
            match rd.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if acc.contains('\n') {
                        if let Some(first) = acc.lines().next() {
                            if first.contains("\"error\"") && !first.contains("\"success\"") {
                                return Err(anyhow!("mpv command failed: {first}"));
                            }
                        }
                        break;
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(anyhow!("player IPC read failed: {e}")),
            }
        }
        Ok(())
    }

    /// (Removed: commands no longer share the observer's connection —
    /// see ipc_writer docs. Kept the lock field serialising fresh
    /// per-command connections.)

    pub fn pause_toggle(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("pause")])
    }
    #[allow(dead_code)]
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("pause"), serde_json::json!(paused)])
    }
    pub fn seek(&self, secs: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(secs), serde_json::json!("absolute")])
    }
    #[allow(dead_code)]
    pub fn seek_relative(&self, delta: f64) -> Result<()> {
        self.command(&[serde_json::json!("seek"), serde_json::json!(delta), serde_json::json!("relative")])
    }
    pub fn set_volume(&self, vol: i64) -> Result<()> {
        self.command(&[serde_json::json!("set_property"), serde_json::json!("volume"), serde_json::json!(vol.clamp(0, 130))])
    }
    pub fn set_track(&self, kind: &str, track_id: i64) -> Result<()> {
        let prop = match kind {
            "sub" => "sid",
            "audio" => "aid",
            _ => return Err(anyhow!("unknown track kind")),
        };
        // track_id -1 = "None/off" (mpv wants the literal string "no").
        let value = if track_id < 0 {
            serde_json::json!("no")
        } else {
            serde_json::json!(track_id)
        };
        self.command(&[serde_json::json!("set_property"), serde_json::json!(prop), value])
    }

    /// Toggle mpv's own fullscreen. With embedded (`--wid`) playback this
    /// asks mpv to fullscreen the *host child window* — which the desktop
    /// compositor cannot do for a child, so it is a no-op visually; the
    /// frontend instead fullscreens the Tauri window and re-layouts the
    /// host (see `player_toggle_fullscreen`). This IPC toggle covers the
    /// standalone-mpv fallback window.
    pub fn toggle_fullscreen(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("fullscreen")])
    }

    /// Ask uosc to flash its chrome (timeline/controls/volume/top bar) so
    /// the fullscreen surface shows controls without a cursor-edge hover.
    /// Best-effort: a missing uosc simply errors and the caller falls back
    /// to the HTML fullscreen affordance.
    pub fn flash_uosc_ui(&self) -> Result<()> {
        self.command(&[
            serde_json::json!("script-message"),
            serde_json::json!("uosc"),
            serde_json::json!("flash-elements"),
            serde_json::json!("timeline,controls,volume,top_bar"),
        ])
    }

    /// Force uosc's chrome visible (min-visibility 1) or restore normal
    /// proximity behavior (0). Embedded playback needs this: uosc's
    /// proximity path keys off mpv's `mouse-pos`, which never updates for
    /// mouse moves over the embedded child HWND (the WebView2 surface owns
    /// input), so elements stay at visibility 0 no matter where the cursor
    /// goes — only persistency (pause) or a flash ever showed them. The
    /// min-visibility floor bypasses proximity entirely. Best-effort.
    pub fn set_uosc_min_visibility(&self, visible: bool) -> Result<()> {
        self.command(&[
            serde_json::json!("script-message"),
            serde_json::json!("uosc"),
            serde_json::json!("set-min-visibility"),
            serde_json::json!(if visible { "1" } else { "0" }),
            serde_json::json!("timeline,controls,volume,top_bar"),
        ])
    }

    /// Probe the running mpv for uosc: uosc publishes `user-data/uosc`
    /// (probe-verified against the pinned build: `get_property script-list`
    /// does not exist there, and the `script-list` command rejects our
    /// params — user-data is the reliable signal). Returns the script
    /// names we could gather (for diagnostics) + whether uosc answered.
    pub fn probe_scripts(&self) -> Result<(Vec<String>, bool)> {
        let ipc = self.ipc_name();
        if ipc.is_empty() {
            return Err(anyhow!("player is not running"));
        }
        let _guard = self.ipc_writer.lock().map_err(|_| anyhow!("player IPC lock poisoned"))?;
        let (mut rd, mut wr) = {
            let deadline = Instant::now() + Duration::from_millis(2500);
            let mut last_err: Option<anyhow::Error> = None;
            let mut conn = None;
            while Instant::now() < deadline {
                match connect_ipc_duplex(&ipc) {
                    Ok(c) => { conn = Some(c); break; }
                    Err(e) => { last_err = Some(e); std::thread::sleep(Duration::from_millis(50)); }
                }
            }
            match conn {
                Some(c) => c,
                None => return Err(anyhow!("player IPC connect failed: {}", last_err.map(|e| e.to_string()).as_deref().unwrap_or("pipe not found"))),
            }
        };
        // One fresh connection, two questions answered on it:
        //  1. get_property user-data/osc/margins — uosc sets this property
        //     (its Lua does set_property_native) whenever it is loaded and
        //     rendering; user-data/uosc and script-list do not exist on the
        //     pinned build (probe-proven).
        //  2. (best-effort) get_property script-binding — names for the log.
        let ask = |wr: &mut Box<dyn Write + Send>, rd: &mut Box<dyn Read + Send>, cmd: serde_json::Value| -> Option<serde_json::Value> {
            let line = serde_json::json!({ "command": cmd }).to_string() + "\n";
            wr.write_all(line.as_bytes()).ok()?;
            let mut buf = vec![0u8; 8192];
            let mut acc = String::new();
            for _ in 0..60 {
                match rd.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if acc.contains('\n') { break; }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
            acc.lines().next().and_then(|l| serde_json::from_str(l).ok())
        };
        let ud = ask(&mut wr, &mut rd, serde_json::json!(["get_property", "user-data/osc/margins"]));
        let has_uosc = ud.as_ref().map(|v| v.get("error").and_then(|e| e.as_str()) == Some("success")).unwrap_or(false);
        let bind = ask(&mut wr, &mut rd, serde_json::json!(["get_property", "script-binding"]));
        let names: Vec<String> = bind.as_ref()
            .and_then(|v| v.get("data"))
            .and_then(|d| d.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect())
            .unwrap_or_default();
        let mut names = names;
        if has_uosc && !names.iter().any(|n| n.to_ascii_lowercase().contains("uosc")) {
            names.push("uosc".to_string());
        }
        Ok((names, has_uosc))
    }
}

/// Unique per-spawn IPC address: a fixed name lets a wedged previous mpv
/// (e.g. after Esc closed the reader mid-fullscreen) keep owning the pipe,
/// so the new observer connects to a zombie and playback never starts.
fn ipc_address_unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\tachipi-mpv-{}-{}", std::process::id(), n)
    }
    #[cfg(not(windows))]
    {
        let dir = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
        dir.join(format!("tachipi-mpv-{}-{}.sock", std::process::id(), n)).to_string_lossy().to_string()
    }
}

// (ipc_address removed: per-spawn unique names supersede the fixed one —
// see ipc_address_unique.)

/// Open a duplex IPC connection (read+write, synchronous), read half with
/// a short read timeout so bounded reply-drains can't hang forever.
/// Used both for the observer's long-lived event connection and for fresh
/// per-command connections (see ipc_writer docs for why both exist).
#[cfg(windows)]
fn connect_ipc_duplex(ipc: &str) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    let f = fs::OpenOptions::new().read(true).write(true).open(ipc)?;
    // Synchronous handles (overlapped reads fail instantly under Rust std);
    // reply-drain bounds are enforced by callers' capped loops.
    let w = f.try_clone()?;
    Ok((Box::new(f), Box::new(w)))
}

#[cfg(not(windows))]
fn connect_ipc_duplex(ipc: &str) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    use std::os::unix::net::UnixStream;
    let s = UnixStream::connect(ipc)?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    let w = s.try_clone()?;
    Ok((Box::new(s), Box::new(w)))
}


fn log_line(mgr: &PlayerManager, msg: &str) {
    use std::io::Write as _;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(mgr.log_path()) {
        let _ = writeln!(f, "[tachipi-ipc] {msg}");
    }
}

/// Observe mpv properties on a worker thread; `on_event` receives raw IPC
/// event objects (already filtered to events/property changes).
/// Keeps ONE long-lived connection purely for draining events; commands go
/// through `command()`'s fresh connections (see ipc_writer docs — proven
/// necessary: the long-lived connection wedges after the first pause).
/// Subscriptions are issued on THIS connection (mpv ties them to the
/// subscribing connection — a closed fresh connection would take its
/// subscription with it); only the observer writes on it, so it never
/// wedges the way command traffic did. Every step is logged.
pub fn spawn_observer<F>(mgr: std::sync::Weak<PlayerManager>, mut on_event: F)
where
    F: FnMut(serde_json::Value) + Send + 'static,
{
    std::thread::spawn(move || {
        let Some(mgr) = mgr.upgrade() else { return };
        // Session captured at spawn: once a new episode opens (or playback
        // stops) this observer must go silent — otherwise a late
        // time-pos/eof from the OLD episode seeks/saves the NEW one.
        let session = mgr.session();
        let alive = |m: &PlayerManager| !m.stop_requested.load(Ordering::SeqCst) && m.session() == session;
        let mut stream: Option<Box<dyn Read + Send>> = None;
        let started = Instant::now();
        let ipc = mgr.ipc_name();
        let mut last_err = String::new();
        while started.elapsed() < Duration::from_secs(15) {
            if !alive(&mgr) {
                return;
            }
            match connect_ipc_duplex(&ipc) {
                Ok((r, mut w)) => {
                    // Subscribe on THIS connection (see docs), then drain.
                    use std::io::Write as _;
                    for (id, prop) in [(1, "time-pos"), (2, "duration"), (3, "pause"), (4, "track-list"), (5, "eof-reached"), (6, "volume"), (7, "sid"), (8, "aid")] {
                        let line = serde_json::json!({ "command": ["observe_property", id, prop] }).to_string();
                        if let Err(e) = w.write_all(line.as_bytes()).and_then(|_| w.write_all(b"\n")) {
                            log_line(&mgr, &format!("observer: subscribe {prop} write failed: {e}"));
                        }
                    }
                    drop(w);
                    stream = Some(r);
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
        let Some(stream) = stream else {
            log_line(&mgr, &format!("observer: connect failed after 15s ({last_err}) ipc={ipc}"));
            return;
        };
        log_line(&mgr, "observer: duplex connected, subscribed, reading");
        let reader = BufReader::new(stream);
        let mut lines_seen = 0u64;
        for line in reader.lines() {
            if !alive(&mgr) {
                break;
            }
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    log_line(&mgr, &format!("observer: read error after {lines_seen} lines: {e}"));
                    break;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            lines_seen += 1;
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if v.get("event").is_some() || v.get("name").is_some() {
                    if lines_seen <= 20 {
                        log_line(&mgr, &format!("observer <= {line}"));
                    }
                    on_event(v);
                }
            } else if lines_seen <= 20 {
                log_line(&mgr, &format!("observer <= (unparsed) {line}"));
            }
        }
        log_line(&mgr, &format!("observer: loop ended after {lines_seen} lines alive={}", alive(&mgr)));
    });
}

// ---------- embedded video host window (Windows) ----------
//
// mpv renders into a child HWND passed via --wid. The host must be a
// CHILD of the main window (not the main window itself: the WebView2
// surface covers the client area, so --wid=<main> hid the video).
// The class is registered once per process; the instance is created
// lazily on first playback, positioned by layout_video_host_impl, and
// destroyed when playback stops.

#[cfg(windows)]
const VIDEO_HOST_CLASS: &str = "TachiPiMpvVideoHost";

#[cfg(windows)]
unsafe extern "system" fn host_window_proc(hwnd: windows::Win32::Foundation::HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::HWND as WHWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_CHILD, GetWindow, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MBUTTONDOWN, WM_MBUTTONUP,
        WM_RBUTTONDOWN, WM_RBUTTONUP,
    };
    // mpv renders into a child window it creates inside this host (--wid).
    // Pure DefWindowProc on the host swallows clicks aimed at the video
    // surface (uosc's mouse zones never fire), so forward pointer/keyboard
    // messages to mpv's child window when one exists. Child lookup is by
    // walking GW_CHILD — cheap enough at input-event rates.
    const FORWARD: &[u32] = &[
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOUSEHWHEEL,
        WM_KEYDOWN, WM_KEYUP,
    ];
    if FORWARD.contains(&msg) {
        // Find mpv's render child (skip ourselves; the host's only child
        // in practice is mpv's).
        let child = unsafe { GetWindow(hwnd, GW_CHILD) };
        if let Ok(child) = child {
            if child != WHWND::default() && child != hwnd {
                // Host and child share the same client origin when mpv
                // fills the host; forward lparam unchanged.
                unsafe {
                    return windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                        child, msg, Some(wparam), Some(lparam));
                }
            }
        }
    }
    // (Focus forwarding omitted: the forwarded input messages above are
    // what uosc's zones need; SetFocus is not in the enabled windows
    // crate features.)
    unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(windows)]
fn register_video_host_class() -> bool {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::UI::WindowsAndMessaging::{RegisterClassW, WNDCLASSW};
    use windows::core::PCWSTR;
    // Register ONCE per process: a second RegisterClassW for the same name
    // fails (ERROR_CLASS_ALREADY_EXISTS) — previously that silently flipped
    // every later open() to the standalone-window fallback.
    static ONCE: std::sync::Once = std::sync::Once::new();
    static OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    ONCE.call_once(|| {
        let name: Vec<u16> = VIDEO_HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
        let hinstance = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }
            .map(|h| HINSTANCE(h.0))
            .unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_window_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        let atom = unsafe { RegisterClassW(&wc) };
        OK.store(atom != 0, std::sync::atomic::Ordering::SeqCst);
    });
    OK.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(windows)]
fn ensure_video_host_impl(mgr: &PlayerManager, parent_hwnd: isize) -> isize {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE};
    use windows::core::PCWSTR;
    if parent_hwnd == 0 {
        return 0;
    }
    let mut slot = mgr.video_hwnd.lock().unwrap();
    if *slot != 0 {
        // Revalidate: a destroyed/stale handle (host destroyed cross-thread
        // by stop_process, or parent recreated) must not be handed to mpv —
        // it would fail to render there and open its own window instead.
        use windows::Win32::UI::WindowsAndMessaging::{GetParent, IsWindow, SetParent};
        let existing = HWND(*slot as *mut core::ffi::c_void);
        if unsafe { IsWindow(Some(existing)) }.as_bool() {
            let parent = HWND(parent_hwnd as *mut core::ffi::c_void);
            if unsafe { GetParent(existing) } != Ok(parent) {
                let _ = unsafe { SetParent(existing, Some(parent)) };
            }
            return *slot;
        }
        *slot = 0;
    }
    if !register_video_host_class() {
        return 0;
    }
    let name: Vec<u16> = VIDEO_HOST_CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            // Start 1x1 in the corner: the real #player-host rect arrives via
            // player_layout right after the player render. Any larger initial
            // rect paints a black box over the app until (unless) it comes.
            0,
            0,
            1,
            1,
            Some(HWND(parent_hwnd as *mut core::ffi::c_void)),
            None,
            None,
            None,
        )
    };
    let Ok(hwnd) = hwnd else { return 0 };
    *slot = hwnd.0 as isize;
    hwnd.0 as isize
}

#[cfg(windows)]
fn layout_video_host_impl(slot: &Arc<Mutex<isize>>, parent_hwnd: isize, bounds: (i32, i32, i32, i32)) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, SetParent, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE};
    let hwnd_val = *slot.lock().unwrap();
    if hwnd_val == 0 || parent_hwnd == 0 {
        return;
    }
    let (x, y, w, h) = bounds;
    let hwnd = HWND(hwnd_val as *mut core::ffi::c_void);
    let parent = HWND(parent_hwnd as *mut core::ffi::c_void);
    unsafe {
        // Zero bounds (reader closed, or #player-host not laid out yet) must
        // HIDE the native child. Previously this returned early leaving the
        // host visible at its last rect — with the old full-window initial
        // rect that painted a black box over the entire app.
        if w <= 0 || h <= 0 {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        }
        if GetParent(hwnd) != Ok(parent) {
            let _ = SetParent(hwnd, Some(parent));
        }
        // Insert-after = HWND_TOP (null handle) keeps the video above the
        // WebView2 child surface when the webview re-raises itself on resize.
        let _ = SetWindowPos(hwnd, Some(HWND(std::ptr::null_mut())), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

/// Live Win32 check (needs an interactive desktop): create a parent
/// window, host the video child in it, verify parenting + layout, destroy.
/// Run manually: `cargo test --lib -- --ignored player_host`
#[cfg(all(windows, test))]
#[test]
#[ignore]
fn player_host_child_window_roundtrip() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, GetParent, IsWindowVisible, WS_OVERLAPPEDWINDOW};
    use windows::core::PCWSTR;

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
        unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, w, l) }
    }
    let class: Vec<u16> = "TachiPiHostProbe\0".encode_utf16().collect();
    let wc = windows::Win32::UI::WindowsAndMessaging::WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }.map(|h| windows::Win32::Foundation::HINSTANCE(h.0)).unwrap_or_default(),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    assert!(unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterClassW(&wc) } != 0);
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_OVERLAPPEDWINDOW,
            50,
            50,
            960,
            620,
            None,
            None,
            None,
            None,
        )
    }
    .expect("parent window");
    assert!(unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindow(parent, windows::Win32::UI::WindowsAndMessaging::SW_SHOW) }.0 != 0 || true);

    let mgr = PlayerManager::with_root(std::env::temp_dir().join("tachipi-host-probe"));
    let child = mgr.ensure_video_host(parent.0 as isize);
    assert_ne!(child, 0, "child host window must be created");
    let child_hwnd = HWND(child as *mut core::ffi::c_void);
    unsafe {
        assert_eq!(GetParent(child_hwnd), Ok(parent), "host must be a CHILD of the main window");
        assert!(IsWindowVisible(child_hwnd).as_bool(), "host must be visible");
    }
    mgr.layout_video_host(parent.0 as isize, (10, 20, 800, 450));
    unsafe {
        assert!(IsWindowVisible(child_hwnd).as_bool(), "host shown at positive bounds");
    }
    // Zero bounds must HIDE the host (reader closed / no #player-host yet) —
    // leaving it visible was the "whole app is a black box" bug.
    mgr.layout_video_host(parent.0 as isize, (0, 0, 0, 0));
    unsafe {
        assert!(!IsWindowVisible(child_hwnd).as_bool(), "host hidden at zero bounds");
    }
    mgr.stop_process(); // destroys the host child
    assert_eq!(*mgr.video_hwnd.lock().unwrap(), 0, "host slot cleared after stop");
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent);
    }
}

#[cfg(windows)]
fn destroy_video_host_impl(slot: &Arc<Mutex<isize>>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
    let mut guard = slot.lock().unwrap();
    if *guard != 0 {
        let hwnd = HWND(*guard as *mut core::ffi::c_void);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        *guard = 0;
    }
}
#[cfg(not(windows))]
fn connect_ipc(ipc: &str) -> Result<Box<dyn Read + Send>> {
    use std::os::unix::net::UnixStream;
    Ok(Box::new(UnixStream::connect(ipc)?))
}
