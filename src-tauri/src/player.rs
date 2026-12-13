//! Anime playback via a pinned mpv build downloaded ONLY through the
//! in-app Install button (like Suwayomi/Syncthing â€” nothing bundled).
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
/// Pinned ffmpeg (BtbN `latest` tag build; rolling â€” SHA verified at install).
pub const FFMPEG_SHA_WIN64: &str = "57a5e49acc6388a2316baeef5ff964c9145e917c71cdc652802b2dec0038f5f0";
pub const FFMPEG_ASSET_WIN64: &str = "ffmpeg-master-latest-win64-gpl.zip";
// NOTE: uosc (the in-mpv proximity UI) was removed in round 13 â€” it
// showed on pause but its mouse zones never received input over the
// embedded child HWND, and it kept popping up as a nuisance in both
// windowed and fullscreen. The app's own HTML chrome (windowed bar +
// fullscreen bar) is now the only player UI; mpv is spawned --no-config
// with --osc=no so no in-mpv UI can appear at all.
//
// Thumbfast (po5/thumbfast, Todo.md) is loaded explicitly via --script
// alongside tachipi-bridge.lua (clicks + header forwarding + thumbnail
// relay). Thumbfast spawns its own thumbnailer mpv subprocess; the
// bridge forwards the stream's HTTP headers to it so header-gated CDNs
// still produce previews. The HTML seekbar hover asks for a thumbnail
// over IPC and renders the returned PNG â€” no in-mpv UI is involved.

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
    /// Last physical bounds (parent client coords) passed to
    /// `layout_video_host`. Window regions are in window-local coords,
    /// so the popup cutout must be recomputed against these whenever
    /// the host moves/resizes.
    last_bounds: Arc<Mutex<(i32, i32, i32, i32)>>,
    /// Popup cutout rect (parent client coords, physical px) clipped out
    /// of the embedded video windows' regions while a Thumbfast preview
    /// / player-settings popup is open, so the HTML popup paints over
    /// playback (its CSS z-index is above the video) without the video
    /// window moving or resizing. None = no cutout.
    overlay_cutout: Arc<Mutex<Option<(i32, i32, i32, i32)>>>,
    /// IPC write lock (no persistent connection held here anymore).
    ///
    /// DESIGN (proven by probe against the real mpv binary, Todo round 7):
    /// mpv's IPC pipe is single-instance and its per-client thread services
    /// a connection reliably only until the first pause; after that, writes
    /// on the long-lived duplex connection block forever (pipe buffer full,
    /// mpv stopped reading that client) â€” pause permanently wedged every
    /// control, and unpausing was impossible. A FRESH short-lived
    /// connection per command works instantly even after pause (17 ms
    /// reply). So: the observer keeps one long-lived connection purely for
    /// draining property events, and EVERY command (`command()`) opens a
    /// fresh duplex connection, writes, reads the reply, closes. Replies
    /// are per-connection in mpv, which is exactly why the fresh
    /// connection must read its own reply â€” and it does.
    ipc_writer: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    /// Playback session counter, bumped on every open/stop. Observers from
    /// a previous episode must not emit (or save progress) once a new
    /// episode has started â€” their events would seek/progress the wrong video.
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
            last_bounds: Arc::new(Mutex::new((0, 0, 0, 0))),
            overlay_cutout: Arc::new(Mutex::new(None)),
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
    /// Remove any leftover uosc bundle from older player installs
    /// (`<player>/portable_config/scripts/uosc`). Called on spawn (and
    /// the dir is never passed as --config-dir anymore), so a pre-round-13
    /// install cleans itself up on first playback.
    fn remove_stale_uosc(&self) {
        let d = self.install_dir().join("portable_config").join("scripts").join("uosc");
        if d.exists() {
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// `<root>/player/scripts/` â€” where the bundled Thumbfast + bridge
    /// scripts live (written at player install, refreshed from the
    /// embedded copies at spawn when stale).
    pub fn scripts_dir(&self) -> PathBuf {
        self.install_dir().join("scripts")
    }

    /// Ensure the Thumbfast + bridge scripts exist in the player dir,
    /// refreshed from the embedded copies when their content differs.
    /// Returns the script paths to pass as `--script=` (empty when the
    /// embedded copies are unavailable â€” playback then runs scriptless,
    /// exactly as before).
    pub fn ensure_scripts(&self) -> Vec<PathBuf> {
        const THUMBFAST_LUA: &str = include_str!("../resources/thumbfast.lua");
        const BRIDGE_LUA: &str = include_str!("../resources/tachipi-bridge.lua");
        let dir = self.scripts_dir();
        let _ = fs::create_dir_all(&dir);
        let mut ok = true;
        for (name, body) in [("thumbfast.lua", THUMBFAST_LUA), ("tachipi-bridge.lua", BRIDGE_LUA)] {
            let dest = dir.join(name);
            let stale = fs::read_to_string(&dest).map(|s| s != body).unwrap_or(true);
            if stale && fs::write(&dest, body).is_err() {
                ok = false;
            }
        }
        if ok {
            vec![dir.join("thumbfast.lua"), dir.join("tachipi-bridge.lua")]
        } else {
            vec![]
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
        set(&self.status, Status::Installing { msg: "Preparingâ€¦".into(), frac: 0.0 });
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
    /// next `open()` (episode switch) reuses it â€” `open()` calls this first,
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
        // open a dead pipe ("player IPC connect failed: â€¦ os error 2")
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
    /// `ensure_video_host`, this never creates a window â€” `open()` calls it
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
        *self.last_bounds.lock().unwrap() = bounds;
        #[cfg(windows)]
        layout_video_host_impl(&self.video_hwnd, parent_hwnd, bounds);
        #[cfg(not(windows))]
        let _ = (parent_hwnd, bounds);
        // A resize/move invalidates the popup cutout's host-local coords:
        // re-apply against the new bounds (window regions are local).
        self.apply_overlay_cutout(parent_hwnd);
    }

    /// Clip a popup-shaped hole out of the embedded video windows'
    /// regions (parent client coords, physical px) so the HTML popup
    /// paints over playback at that spot — playback itself never moves
    /// or resizes. `None` restores the full video surface.
    pub fn set_overlay_cutout(&self, parent_hwnd: isize, rect: Option<(i32, i32, i32, i32)>) {
        *self.overlay_cutout.lock().unwrap() = rect;
        self.apply_overlay_cutout(parent_hwnd);
    }

    fn apply_overlay_cutout(&self, _parent_hwnd: isize) {
        #[cfg(windows)]
        apply_overlay_cutout_impl(&self.video_hwnd, &self.last_bounds, &self.overlay_cutout);
    }

    fn destroy_video_host(&self) {
        *self.overlay_cutout.lock().unwrap() = None;
        *self.last_bounds.lock().unwrap() = (0, 0, 0, 0);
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
            set(status, Status::Installing { msg: format!("Downloadingâ€¦ {} / {} MB", done >> 20, total >> 20), frac });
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
        return Err(anyhow!("downloaded mpv package failed its SHA-256 check â€” please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking mpvâ€¦".into(), frac: 0.35 });
    let mpv_tmp = tmp.join("mpv");
    unpack_zip(&mpv_zip, &mpv_tmp)?;
    // flatten single top folder if present
    let mpv_top = single_top(&mpv_tmp);
    let mpv_name = if cfg!(windows) { "mpv.exe" } else { "mpv" };
    for name in [mpv_name, "mpv.com"] {
        let src = find_file(&mpv_top, name).unwrap_or_else(|| mpv_top.join(name));
        if src.exists() {
            let _ = fs::copy(&src, install.join(name));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(install.join(name), fs::Permissions::from_mode(0o755));
            }
        }
    }
    if !install.join(mpv_name).exists() {
        return Err(anyhow!("the downloaded mpv package has an unexpected layout"));
    }

    // ffmpeg (SHA-256 verified when the pin matches this platform build)
    set(status, Status::Installing { msg: "Downloading ffmpegâ€¦".into(), frac: 0.45 });
    let ff_zip = tmp.join("ffmpeg.zip");
    download(&ffmpeg_url, &ff_zip, status, 0.45, 0.9)?;
    let got = sha256_file(&ff_zip)?;
    if cfg!(all(windows, target_arch = "x86_64")) && got != FFMPEG_SHA_WIN64 {
        return Err(anyhow!("downloaded ffmpeg package failed its SHA-256 check â€” please try again"));
    }
    set(status, Status::Installing { msg: "Unpacking ffmpegâ€¦".into(), frac: 0.92 });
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
        }
    }
    // No in-mpv UI script is installed anymore (round 13: uosc removed;
    // the app's HTML chrome is the only player UI).
    //
    // Thumbfast (Todo.md): fetch the upstream script at install time
    // (best-effort â€” the embedded copy is the fallback, and spawn-time
    // `ensure_scripts` refreshes from it). Also stage the bridge script.
    {
        let scripts = install.join("scripts");
        let _ = fs::create_dir_all(&scripts);
        let _ = fs::write(scripts.join("tachipi-bridge.lua"), BRIDGE_LUA);
        let thumb_url = std::env::var("TACHIPI_THUMBFAST_URL")
            .unwrap_or_else(|_| "https://raw.githubusercontent.com/po5/thumbfast/master/thumbfast.lua".into());
        let got: Option<String> = (|| {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(30))
                .user_agent("TachiPi/0.1")
                .build()
                .ok()?;
            let text = client.get(&thumb_url).send().ok()?.error_for_status().ok()?.text().ok()?;
            if text.contains("register_script_message") && text.len() > 1024 {
                Some(text)
            } else {
                None
            }
        })();
        let body = got.map(|t| thumbfast_with_headers(&t)).unwrap_or_else(|| THUMBFAST_LUA.to_string());
        let _ = fs::write(scripts.join("thumbfast.lua"), body);
    }
    let _ = fs::remove_dir_all(&tmp);
    set(status, Status::Installing { msg: "Almost doneâ€¦".into(), frac: 1.0 });
    Ok(())
}

const THUMBFAST_LUA: &str = include_str!("../resources/thumbfast.lua");
const BRIDGE_LUA: &str = include_str!("../resources/tachipi-bridge.lua");

/// Apply the TachiPi patches to a freshly downloaded Thumbfast copy:
/// forward headers from `user-data/tachipi/http-headers`, and have
/// custom-renderer renders report the validated `.bgra` file. Skip
/// each replacement when its marker is already present.
fn thumbfast_with_headers(src: &str) -> String {
    let mut out = src.to_string();
    if !out.contains("user-data/tachipi/http-headers") {
        out = out.replacen(
            "    if os_name == \"windows\" or pre_0_33_0 then\n        table.insert(args, \"--input-ipc-server=\"..options.socket)",
            "    local user_headers = mp.get_property(\"user-data/tachipi/http-headers\") or options.user_headers\n    if user_headers ~= nil and user_headers ~= \"\" then\n        table.insert(args, \"--http-header-fields=\"..user_headers)\n    end\n\n    if os_name == \"windows\" or pre_0_33_0 then\n        table.insert(args, \"--input-ipc-server=\"..options.socket)",
            1,
        );
    }
    if !out.contains("thumbnail=options.thumbnail..\".bgra\"") {
        out = out.replacen(
            "thumbnail=options.thumbnail, overlay_id=options.overlay_id})",
            "thumbnail=options.thumbnail..\".bgra\", overlay_id=options.overlay_id})",
            1,
        );
    }
    out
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
    /// `mpv_args` are extension-supplied (Aniyomi `Video.mpvArgs`) â€” callers
    /// must pass them through `source::filter_mpv_args` first. `sub_tracks` /
    /// `audio_tracks` are external track URLs added on load.
    pub fn open(&self, url: &str, headers: &[(String, String)], mpv_args: &[(String, String)], sub_tracks: &[String], audio_tracks: &[String], start_secs: f64, parent_hwnd: Option<isize>, bounds: Option<(i32, i32, i32, i32)>) -> Result<()> {
        let bin = self.mpv_binary().ok_or_else(|| anyhow!("mpv player is not installed â€” install it from Settings â†’ Anime"))?;
        // Kill the previous mpv but KEEP the host window (see stop_child).
        self.stop_child();
        // Fresh session + fresh pipe name per spawn (Todo.md: after an
        // Esc-killed fullscreen session the next open sat on "Starting
        // playerâ€¦" forever). A wedged previous mpv could still own the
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
        let log = File::create(self.log_path()).ok().or_else(|| File::create(if cfg!(windows) { "nul" } else { "/dev/null" }).ok());
        // Clean up any uosc bundle left by a pre-round-13 install, then
        // spawn bare: --no-config + --osc=no below means mpv loads NO UI
        // scripts of its own â€” the app's HTML chrome (windowed bar +
        // fullscreen bar) is the only player UI, in both modes.
        self.remove_stale_uosc();
        let mut cmd = Command::new(&bin);
        cmd.arg("--idle=yes")
            .arg("--keep-open=yes")
            .arg("--no-config")
            .arg("--input-terminal=no")
            .arg("--input-default-bindings=no")
            .arg(format!("--input-ipc-server={ipc}"));
        cmd.arg("--script-opts=osdbar=no")
            .arg("--osd-bar=no")
            .arg("--osc=no");
        // Thumbfast seekbar previews + bridge (Todo.md): explicit --script
        // loads survive --no-config. Thumbfast needs network + its own mpv
        // binary path (it spawns a thumbnailer subprocess from `mpv_path`).
        let scripts = self.ensure_scripts();
        if scripts.len() == 2 {
            for s in &scripts {
                cmd.arg(format!("--script={}", s.display()));
            }
            if let Some(mpv_bin) = self.mpv_binary() {
                cmd.arg(format!("--script-opts=thumbfast:network=yes,thumbfast:mpv_path={}", mpv_bin.display()));
            } else {
                cmd.arg("--script-opts=thumbfast:network=yes");
            }
        }
        // Embedded playback: render into our child host window (--wid).
        // FALLBACK: when no parent HWND is available or host creation
        // failed, mpv opens its own window (still IPC-driven) â€” embedding
        // into the top-level Tauri HWND was the old bug (video hidden
        // under WebView2; see ensure_video_host_impl).
        // NOTE: read-only here â€” the host window must be CREATED on the UI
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
        // passing it made mpv exit fatally before rendering anything â€”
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
            // Embedding outcome into the same log mpv writes to â€” makes a
            // silent standalone fallback diagnosable after the fact.
            let _ = writeln!(f, "[tachipi] mpv embedded={} parent_hwnd={} host={}", embedded, host_hwnd, self.video_hwnd.lock().unwrap());
            let err = f.try_clone().unwrap_or_else(|_| File::create(if cfg!(windows) { "nul" } else { "/dev/null" }).unwrap());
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
        // data is already available-ish â€” a blocking read here is fine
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

    /// (Removed: commands no longer share the observer's connection â€”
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
    pub fn set_speed(&self, speed: f64) -> Result<()> {
        anyhow::ensure!(speed.is_finite() && (0.25..=4.0).contains(&speed), "speed must be between 0.25 and 4.0");
        self.command(&[serde_json::json!("set_property"), serde_json::json!("speed"), serde_json::json!(speed)])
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
    /// asks mpv to fullscreen the *host child window* â€” which the desktop
    /// compositor cannot do for a child, so it is a no-op visually; the
    /// frontend instead fullscreens the Tauri window and re-layouts the
    /// host (see `player_toggle_fullscreen`). This IPC toggle covers the
    /// standalone-mpv fallback window.
    pub fn toggle_fullscreen(&self) -> Result<()> {
        self.command(&[serde_json::json!("cycle"), serde_json::json!("fullscreen")])
    }

    /// Ask the bridge for a Thumbfast preview at `secs` (seekbar hover,
    /// Todo.md). The render JSON comes back via the observer as a
    /// `tachipi-thumb-render` script message (see commands.rs).
    pub fn thumbnail(&self, secs: f64) -> Result<()> {
        // mpv normalizes script names by turning "-" into "_" (the bridge
        // script loads as "tachipi_bridge"); addressing "tachipi-bridge"
        // silently drops the message.
        self.command(&[
            serde_json::json!("script-message-to"),
            serde_json::json!("tachipi_bridge"),
            serde_json::json!("thumb-at"),
            // mpv script-message args are strings-only: a JSON number is
            // rejected with "argument 3 has incompatible type" (seen in
            // player.log on every hover) and the bridge never fires.
            serde_json::json!(format!("{secs}")),
        ])
    }

}

/// Convert a Thumbfast raw-BGRA thumbnail file to a PNG data URL.
/// Returns None when the file is missing/mismatched (the thumbnailer
/// may still be writing it).
pub fn bgra_file_to_png_data_url(path: &str, w: u32, h: u32) -> Option<String> {
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return None;
        }
        let raw = std::fs::read(path).ok()?;
        let expect = (w as usize) * (h as usize) * 4;
        if raw.len() < expect {
            return None;
        }
        // Raw BGRA -> RGBA swap.
        let mut rgba = Vec::with_capacity(expect);
        for px in raw[..expect].chunks_exact(4) {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        let img = image::RgbaImage::from_raw(w, h, rgba)?;
        let mut png: Vec<u8> = Vec::new();
        {
            use std::io::Cursor;
            img.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
        }
        let b64 = (|| {
            const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::with_capacity(png.len() * 4 / 3 + 4);
            for ch in png.chunks(3) {
                let b0 = ch[0] as u32;
                let b1 = *ch.get(1).unwrap_or(&0) as u32;
                let b2 = *ch.get(2).unwrap_or(&0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                s.push(T[(n >> 18) as usize & 63] as char);
                s.push(T[(n >> 12) as usize & 63] as char);
                s.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
                s.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
            }
            s
        })();
        Some(format!("data:image/png;base64,{b64}"))
}

impl PlayerManager {
    /// Clear the current Thumbfast preview (hover ended).
    pub fn thumbnail_clear(&self) -> Result<()> {
        self.command(&[
            serde_json::json!("script-message-to"),
            serde_json::json!("thumbfast"),
            serde_json::json!("clear"),
        ])
    }

    // (flash_uosc_ui / set_uosc_min_visibility / probe_scripts removed
    // with uosc in round 13.)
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

// (ipc_address removed: per-spawn unique names supersede the fixed one â€”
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


/// Observe mpv properties on a worker thread; `on_event` receives raw IPC
/// event objects (already filtered to events/property changes).
/// Keeps ONE long-lived connection purely for draining events; commands go
/// through `command()`'s fresh connections (see ipc_writer docs â€” proven
/// necessary: the long-lived connection wedges after the first pause).
/// Subscriptions are issued on THIS connection (mpv ties them to the
/// subscribing connection â€” a closed fresh connection would take its
/// subscription with it); only the observer writes on it, so it never
/// wedges the way command traffic did.
pub fn spawn_observer<F>(mgr: std::sync::Weak<PlayerManager>, mut on_event: F)
where
    F: FnMut(serde_json::Value) + Send + 'static,
{
    std::thread::spawn(move || {
        let Some(mgr) = mgr.upgrade() else { return };
        // Session captured at spawn: once a new episode opens (or playback
        // stops) this observer must go silent â€” otherwise a late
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
                    for (id, prop) in [(1, "time-pos"), (2, "duration"), (3, "pause"), (4, "track-list"), (5, "eof-reached"), (6, "volume"), (7, "sid"), (8, "aid"), (9, "speed")] {
                        let line = serde_json::json!({ "command": ["observe_property", id, prop] }).to_string();
                        let _ = w.write_all(line.as_bytes()).and_then(|_| w.write_all(b"\n"));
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
            let _ = &last_err;
            return;
        };
        let reader = BufReader::new(stream);
        let mut lines_seen = 0u64;
        for line in reader.lines() {
            if !alive(&mgr) {
                break;
            }
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if line.trim().is_empty() {
                continue;
            }
            lines_seen += 1;
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if v.get("event").is_some() || v.get("name").is_some() {
                    on_event(v);
                }
            }
        }
        let _ = lines_seen;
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
    // surface, so forward pointer/keyboard messages to mpv's child window
    // when one exists. Child lookup is by walking GW_CHILD â€” cheap enough
    // at input-event rates.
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
    // what mpv's VO input needs; SetFocus is not in the enabled windows
    // crate features.)
    unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(windows)]
fn register_video_host_class() -> bool {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::UI::WindowsAndMessaging::{RegisterClassW, WNDCLASSW};
    use windows::core::PCWSTR;
    // Register ONCE per process: a second RegisterClassW for the same name
    // fails (ERROR_CLASS_ALREADY_EXISTS) â€” previously that silently flipped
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
        // by stop_process, or parent recreated) must not be handed to mpv â€”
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
        // host visible at its last rect â€” with the old full-window initial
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


/// Apply the popup cutout: clip a hole out of the embedded video
/// windows' regions (the host window AND mpv's render child inside it —
/// mpv paints into the child, so a host-only region would be ignored)
/// so the HTML popup (CSS z-index above the video) shows through at
/// that spot. Playback size/position never changes. Restores full
/// regions when no cutout is set. Region handles are owned by the
/// window after a successful SetWindowRgn — never delete them.
#[cfg(windows)]
fn apply_overlay_cutout_impl(
    slot: &Arc<Mutex<isize>>,
    last_bounds: &Arc<Mutex<(i32, i32, i32, i32)>>,
    cutout: &Arc<Mutex<Option<(i32, i32, i32, i32)>>>,
) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, SetWindowRgn, RGN_DIFF,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowRect, GW_CHILD, GW_HWNDNEXT, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, IsWindow,
    };
    let host_val = *slot.lock().unwrap();
    if host_val == 0 {
        return;
    }
    let host = HWND(host_val as *mut core::ffi::c_void);
    let (hx, hy, hw, hh) = *last_bounds.lock().unwrap();
    let cut = *cutout.lock().unwrap();
    if hw <= 0 || hh <= 0 {
        return;
    }
    // Windows to clip: the host itself plus every descendant (mpv's
    // render child fills the host; its region is what actually gates
    // painting/hit-testing).
    let mut targets: Vec<HWND> = vec![host];
    unsafe {
        let mut child = GetWindow(host, GW_CHILD).unwrap_or_default();
        let mut guard = 0;
        while child != HWND::default() && guard < 16 {
            targets.push(child);
            child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
            guard += 1;
        }
    }
    // Host window rect in screen coords (borderless child: client ==
    // window rect). Descendant offsets are relative to it.
    let mut host_rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        let _ = GetWindowRect(host, &mut host_rect);
    }
    for win in targets {
        unsafe {
            let mut wr = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(win, &mut wr).is_err() {
                continue;
            }
            let ww = wr.right - wr.left;
            let wh = wr.bottom - wr.top;
            if ww <= 0 || wh <= 0 {
                continue;
            }
            // This window's client origin in MAIN-WINDOW client coords.
            // Host: (hx,hy) by construction. mpv's render child: its
            // offset inside the host (letterbox inset) + host origin.
            let (base_x, base_y) = if win == host {
                (hx, hy)
            } else {
                (hx + (wr.left - host_rect.left), hy + (wr.top - host_rect.top))
            };
            let full = CreateRectRgn(0, 0, ww, wh);
            let region = match cut {
                Some((cx, cy, cw, ch)) if cw > 0 && ch > 0 => {
                    let lx = cx - base_x;
                    let ly = cy - base_y;
                    let hole = CreateRectRgn(lx, ly, lx + cw, ly + ch);
                    let comb = CreateRectRgn(0, 0, 0, 0);
                    let _ = CombineRgn(Some(comb), Some(full), Some(hole), RGN_DIFF);
                    let _ = DeleteObject(hole.into());
                    comb
                }
                _ => full,
            };
            let hr = if IsWindow(Some(win)).as_bool() { SetWindowRgn(win, Some(region), true) } else { 0 };
            if hr == 0 {
                let _ = DeleteObject(region.into());
            }
            let _ = SetWindowPos(win, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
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
